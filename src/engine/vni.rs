use crate::config::ToneStyle;
use crate::engine::phonology::{
    validate_final, validate_partial, Letter, Tone, VowelShape,
};
use crate::engine::{diff_words_to_output, DisableReason, InputEngine, SoftInvalidSnapshot};
use crate::input::emitter::OutputItem;
use std::collections::VecDeque;

pub const MAX_HISTORY_ENTRIES: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransformOutcome {
    Applied,
    Undone,
    NoMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyllableState {
    letters: Vec<Letter>,
    raw_keys: Vec<char>,
    rendered: String,
    disable_reason: DisableReason,
    soft_invalid_snapshot: Option<SoftInvalidSnapshot>,
}

impl SyllableState {
    fn new() -> Self {
        Self {
            letters: Vec::with_capacity(16),
            raw_keys: Vec::with_capacity(24),
            rendered: String::with_capacity(32),
            disable_reason: DisableReason::None,
            soft_invalid_snapshot: None,
        }
    }

    fn is_disabled(&self) -> bool {
        self.disable_reason != DisableReason::None
    }

    fn render_buffer(&self) -> String {
        self.letters.iter().map(Letter::render).collect()
    }

    fn raw_string(&self) -> String {
        self.raw_keys.iter().collect()
    }

    fn has_any_diacritic(&self) -> bool {
        self.letters
            .iter()
            .any(|l| l.shape != VowelShape::Plain || l.tone != Tone::None || l.d_bar)
    }

    pub fn restore_to_raw(&mut self, reason: DisableReason) -> Option<Vec<OutputItem>> {
        let raw_str = self.raw_string();
        self.disable_reason = reason;
        self.soft_invalid_snapshot = None;
        if self.rendered == raw_str {
            return None;
        }
        let old_rendered = std::mem::replace(&mut self.rendered, raw_str.clone());
        self.letters = self.raw_keys.iter().copied().map(Letter::from_ascii).collect();
        Some(diff_words_to_output(&old_rendered, &raw_str))
    }

    fn nucleus_vowel_indices(&self) -> Vec<usize> {
        let mut raw: Vec<usize> = self
            .letters
            .iter()
            .enumerate()
            .filter_map(|(i, l)| if l.is_vowel() { Some(i) } else { None })
            .collect();

        if raw.len() >= 2 {
            let first = raw[0];
            if first > 0
                && self.letters[first - 1].base == 'q'
                && self.letters[first].base == 'u'
            {
                raw.remove(0);
            } else if first > 0
                && self.letters[first - 1].base == 'g'
                && self.letters[first].base == 'i'
                && !self.letters[first].d_bar
            {
                raw.remove(0);
            }
        }
        raw
    }

    fn has_coda(&self, vowels: &[usize]) -> bool {
        vowels
            .last()
            .map_or(false, |&last_v| last_v + 1 < self.letters.len())
    }

    fn pick_tone_target(&self, tone_style: ToneStyle) -> Option<usize> {
        let vowels = self.nucleus_vowel_indices();
        if vowels.is_empty() {
            return None;
        }
        if vowels.len() == 1 {
            return Some(vowels[0]);
        }

        let shaped: Vec<usize> = vowels
            .iter()
            .copied()
            .filter(|&i| self.letters[i].shape != VowelShape::Plain)
            .collect();
        if !shaped.is_empty() {
            return Some(*shaped.last().unwrap());
        }

        let has_coda = self.has_coda(&vowels);
        if vowels.len() >= 3 {
            return Some(vowels[1]);
        }

        let v0 = vowels[0];
        let v1 = vowels[1];
        if has_coda {
            return Some(v1);
        }

        match (self.letters[v0].base, self.letters[v1].base) {
            ('o', 'a') | ('o', 'e') | ('u', 'y') => match tone_style {
                ToneStyle::New => Some(v1),
                ToneStyle::Old => Some(v0),
            },
            _ => Some(v0),
        }
    }

    fn current_tone(&self) -> Tone {
        self.letters
            .iter()
            .find_map(|l| if l.tone != Tone::None { Some(l.tone) } else { None })
            .unwrap_or(Tone::None)
    }

    fn clear_all_tones(&mut self) {
        for l in &mut self.letters {
            l.tone = Tone::None;
        }
    }

    fn reposition_existing_tone(&mut self, tone_style: ToneStyle) {
        let tone = self.current_tone();
        if tone == Tone::None {
            return;
        }
        self.clear_all_tones();
        if let Some(idx) = self.pick_tone_target(tone_style) {
            self.letters[idx].tone = tone;
        }
    }

    fn apply_tone(&mut self, tone: Tone, tone_style: ToneStyle) -> TransformOutcome {
        let Some(target) = self.pick_tone_target(tone_style) else {
            return TransformOutcome::NoMatch;
        };
        if self.current_tone() == tone {
            self.clear_all_tones();
            self.disable_reason = DisableReason::ExplicitUndo;
            return TransformOutcome::Undone;
        }
        self.clear_all_tones();
        self.letters[target].tone = tone;
        TransformOutcome::Applied
    }

    fn remove_tone(&mut self) -> TransformOutcome {
        if self.current_tone() == Tone::None {
            return TransformOutcome::NoMatch;
        }
        self.clear_all_tones();
        TransformOutcome::Applied
    }

    fn apply_d_bar(&mut self) -> TransformOutcome {
        for l in self.letters.iter_mut().rev() {
            if l.base == 'd' {
                if l.d_bar {
                    l.d_bar = false;
                    self.disable_reason = DisableReason::ExplicitUndo;
                    return TransformOutcome::Undone;
                }
                l.d_bar = true;
                return TransformOutcome::Applied;
            }
        }
        TransformOutcome::NoMatch
    }

    fn apply_circumflex(&mut self, tone_style: ToneStyle) -> TransformOutcome {
        for i in (0..self.letters.len()).rev() {
            if matches!(self.letters[i].base, 'a' | 'e' | 'o') {
                if self.letters[i].shape == VowelShape::Circumflex {
                    self.letters[i].shape = VowelShape::Plain;
                    self.reposition_existing_tone(tone_style);
                    self.disable_reason = DisableReason::ExplicitUndo;
                    return TransformOutcome::Undone;
                }
                if self.letters[i].base == 'o'
                    && i > 0
                    && self.letters[i - 1].base == 'u'
                    && self.letters[i - 1].shape == VowelShape::Horn
                {
                    self.letters[i - 1].shape = VowelShape::Plain;
                }
                self.letters[i].shape = VowelShape::Circumflex;
                self.reposition_existing_tone(tone_style);
                return TransformOutcome::Applied;
            }
        }
        TransformOutcome::NoMatch
    }

    fn apply_horn(&mut self, tone_style: ToneStyle) -> TransformOutcome {
        let len = self.letters.len();

        if len >= 2 {
            for i in (0..len - 1).rev() {
                if self.letters[i].base == 'u' && self.letters[i + 1].base == 'o' {
                    let is_qu = i > 0 && self.letters[i - 1].base == 'q';
                    if is_qu {
                        if self.letters[i + 1].shape == VowelShape::Horn {
                            self.letters[i + 1].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformOutcome::Undone;
                        }
                        self.letters[i + 1].shape = VowelShape::Horn;
                        self.reposition_existing_tone(tone_style);
                        return TransformOutcome::Applied;
                    }

                    let has_trailing = i + 2 < len;
                    if has_trailing {
                        if self.letters[i].shape == VowelShape::Horn
                            && self.letters[i + 1].shape == VowelShape::Horn
                        {
                            self.letters[i].shape = VowelShape::Plain;
                            self.letters[i + 1].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformOutcome::Undone;
                        }
                        self.letters[i].shape = VowelShape::Horn;
                        self.letters[i + 1].shape = VowelShape::Horn;
                        self.reposition_existing_tone(tone_style);
                        return TransformOutcome::Applied;
                    } else {
                        if self.letters[i + 1].shape == VowelShape::Horn {
                            self.letters[i].shape = VowelShape::Plain;
                            self.letters[i + 1].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformOutcome::Undone;
                        }
                        self.letters[i + 1].shape = VowelShape::Horn;
                        self.reposition_existing_tone(tone_style);
                        return TransformOutcome::Applied;
                    }
                }
            }
        }

        for i in (0..len).rev() {
            if matches!(self.letters[i].base, 'o' | 'u') {
                if self.letters[i].base == 'u'
                    && i > 0
                    && self.letters[i - 1].base == 'q'
                    && i + 1 < len
                    && self.letters[i + 1].is_vowel()
                {
                    continue;
                }
                if self.letters[i].shape == VowelShape::Horn {
                    self.letters[i].shape = VowelShape::Plain;
                    self.reposition_existing_tone(tone_style);
                    self.disable_reason = DisableReason::ExplicitUndo;
                    return TransformOutcome::Undone;
                }
                self.letters[i].shape = VowelShape::Horn;
                self.reposition_existing_tone(tone_style);
                return TransformOutcome::Applied;
            }
        }

        TransformOutcome::NoMatch
    }

    fn apply_breve(&mut self, tone_style: ToneStyle) -> TransformOutcome {
        for i in (0..self.letters.len()).rev() {
            if self.letters[i].base == 'a' {
                if self.letters[i].shape == VowelShape::Breve {
                    self.letters[i].shape = VowelShape::Plain;
                    self.reposition_existing_tone(tone_style);
                    self.disable_reason = DisableReason::ExplicitUndo;
                    return TransformOutcome::Undone;
                }
                self.letters[i].shape = VowelShape::Breve;
                self.reposition_existing_tone(tone_style);
                return TransformOutcome::Applied;
            }
        }
        TransformOutcome::NoMatch
    }

    fn try_vni_digit(&mut self, c: char, tone_style: ToneStyle) -> TransformOutcome {
        if self.is_disabled() || self.letters.is_empty() {
            return TransformOutcome::NoMatch;
        }
        match c {
            '1' => self.apply_tone(Tone::Acute, tone_style),
            '2' => self.apply_tone(Tone::Grave, tone_style),
            '3' => self.apply_tone(Tone::HookAbove, tone_style),
            '4' => self.apply_tone(Tone::Tilde, tone_style),
            '5' => self.apply_tone(Tone::DotBelow, tone_style),
            '0' => self.remove_tone(),
            '6' => self.apply_circumflex(tone_style),
            '7' => self.apply_horn(tone_style),
            '8' => self.apply_breve(tone_style),
            '9' => self.apply_d_bar(),
            _ => TransformOutcome::NoMatch,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEntry {
    Word(SyllableState),
    Separator(char),
}

pub struct VniEngine {
    tone_style: ToneStyle,
    auto_restore_non_vn: bool,
    active_word: Option<SyllableState>,
    history: VecDeque<HistoryEntry>,
}

impl VniEngine {
    pub fn new(tone_style: ToneStyle) -> Self {
        Self {
            tone_style,
            auto_restore_non_vn: true,
            active_word: None,
            history: VecDeque::with_capacity(MAX_HISTORY_ENTRIES),
        }
    }

    pub fn set_auto_restore_non_vn(&mut self, enabled: bool) {
        self.auto_restore_non_vn = enabled;
    }

    #[allow(dead_code)]
    pub fn set_tone_style(&mut self, tone_style: ToneStyle) {
        self.tone_style = tone_style;
        if let Some(word) = &mut self.active_word {
            word.reposition_existing_tone(tone_style);
            word.rendered = word.render_buffer();
        }
    }

    #[allow(dead_code)]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    fn push_history(&mut self, entry: HistoryEntry) {
        while self.history.len() >= MAX_HISTORY_ENTRIES {
            self.history.pop_front();
        }
        self.history.push_back(entry);
    }
}

impl InputEngine for VniEngine {
    fn process_char(&mut self, c: char) -> Option<Vec<OutputItem>> {
        if matches!(c, '0'..='9') {
            let tone_style = self.tone_style;
            let Some(word) = self.active_word.as_mut() else {
                self.clear_all();
                return None;
            };
            let old_rendered = word.rendered.clone();

            // Stage 2: typing a digit after soft-invalid confirms non-Vietnamese raw keys.
            if word.soft_invalid_snapshot.is_some() {
                word.soft_invalid_snapshot = None;
                word.raw_keys.push(c);
                let batch = word
                    .restore_to_raw(DisableReason::PhonologyInvalid)
                    .unwrap_or_else(|| diff_words_to_output(&old_rendered, &word.rendered));
                return Some(batch);
            }

            match word.try_vni_digit(c, tone_style) {
                TransformOutcome::Applied => {
                    word.raw_keys.push(c);
                    let new_rendered = word.render_buffer();
                    word.rendered = new_rendered.clone();
                    return Some(diff_words_to_output(&old_rendered, &new_rendered));
                }
                TransformOutcome::Undone => {
                    let new_rendered = word.render_buffer();
                    let mut batch = diff_words_to_output(&old_rendered, &new_rendered);
                    batch.push(OutputItem::AsciiChar(c));
                    self.clear_all();
                    return Some(batch);
                }
                TransformOutcome::NoMatch => {
                    self.clear_all();
                    return None;
                }
            }
        }

        if !c.is_ascii_alphabetic() {
            if let Some(mut batch) = self.process_separator(c) {
                batch.push(OutputItem::AsciiChar(c));
                return Some(batch);
            }
            return None;
        }

        let tone_style = self.tone_style;
        let auto_restore = self.auto_restore_non_vn;
        let word = self.active_word.get_or_insert_with(SyllableState::new);
        let old_rendered = word.rendered.clone();

        // Stage 2: second key after soft-invalid confirms non-Vietnamese word -> restore raw keys.
        if word.soft_invalid_snapshot.is_some() {
            word.soft_invalid_snapshot = None;
            word.raw_keys.push(c);
            let batch = word
                .restore_to_raw(DisableReason::PhonologyInvalid)
                .unwrap_or_else(|| diff_words_to_output(&old_rendered, &word.rendered));
            return Some(batch);
        }

        let prev_letters =
            (auto_restore && !word.is_disabled() && word.has_any_diacritic())
                .then(|| word.letters.clone());

        word.raw_keys.push(c);
        word.letters.push(Letter::from_ascii(c));

        if !word.is_disabled() {
            let len = word.letters.len();
            if len >= 3 {
                if word.letters[len - 3].base == 'u'
                    && word.letters[len - 3].shape == VowelShape::Horn
                    && word.letters[len - 2].base == 'o'
                    && word.letters[len - 2].shape == VowelShape::Plain
                {
                    word.letters[len - 2].shape = VowelShape::Horn;
                }
                let is_qu = len >= 4 && word.letters[len - 4].base == 'q';
                if !is_qu
                    && word.letters[len - 3].base == 'u'
                    && word.letters[len - 3].shape == VowelShape::Plain
                    && word.letters[len - 2].base == 'o'
                    && word.letters[len - 2].shape == VowelShape::Horn
                {
                    word.letters[len - 3].shape = VowelShape::Horn;
                }
            }
            word.reposition_existing_tone(tone_style);

            if auto_restore && !validate_partial(&word.letters) {
                if let Some(snap_letters) = prev_letters {
                    // Stage 1: strip diacritics temporarily while keeping raw_keys & snapshot.
                    word.soft_invalid_snapshot = Some(SoftInvalidSnapshot {
                        letters: snap_letters,
                        tone_pos: None,
                        shape_pos: None,
                        d_bar_pos: None,
                    });
                    for l in &mut word.letters {
                        l.shape = VowelShape::Plain;
                        l.tone = Tone::None;
                        l.d_bar = false;
                    }
                } else {
                    let batch = word
                        .restore_to_raw(DisableReason::PhonologyInvalid)
                        .unwrap_or_else(|| diff_words_to_output(&old_rendered, &word.rendered));
                    return Some(batch);
                }
            }
        }

        let new_rendered = word.render_buffer();
        word.rendered = new_rendered.clone();
        Some(diff_words_to_output(&old_rendered, &new_rendered))
    }

    fn process_separator(&mut self, sep: char) -> Option<Vec<OutputItem>> {
        let mut restore_batch = None;
        if let Some(mut word) = self.active_word.take() {
            if !word.letters.is_empty() {
                let needs_restore = self.auto_restore_non_vn
                    && (word.soft_invalid_snapshot.is_some()
                        || (!word.is_disabled() && !validate_final(&word.letters)));
                if needs_restore {
                    restore_batch = word.restore_to_raw(DisableReason::PhonologyInvalid);
                }
                if sep == ' ' {
                    self.push_history(HistoryEntry::Word(word));
                }
            }
        }
        if sep == ' ' {
            self.push_history(HistoryEntry::Separator(sep));
        } else {
            self.history.clear();
        }
        restore_batch
    }

    fn process_backspace(&mut self) -> Option<Vec<OutputItem>> {
        if let Some(mut word) = self.active_word.take() {
            let old_rendered = word.rendered.clone();

            // Undo Stage-1 soft invalidation: restore exact pre-error syllable and diacritics.
            if let Some(snap) = word.soft_invalid_snapshot.take() {
                word.raw_keys.pop();
                word.letters = snap.letters;
                word.disable_reason = DisableReason::None;
                let new_rendered = word.render_buffer();
                word.rendered = new_rendered.clone();
                self.active_word = Some(word);
                return Some(diff_words_to_output(&old_rendered, &new_rendered));
            }

            let mut expected_if_raw_bs = old_rendered.clone();
            expected_if_raw_bs.pop();
            let popped = word.letters.pop();

            if word.letters.is_empty() {
                return None;
            }

            if word.is_disabled() {
                word.raw_keys.pop();
            } else if !word.has_any_diacritic() {
                word.raw_keys = word.letters.iter().map(Letter::render).collect();
            } else if let Some(popped_letter) = popped {
                if let Some(pos) = word
                    .raw_keys
                    .iter()
                    .rposition(|ch| ch.to_ascii_lowercase() == popped_letter.base)
                {
                    word.raw_keys.remove(pos);
                }
            }

            if word.disable_reason == DisableReason::PhonologyInvalid
                && validate_partial(&word.letters)
            {
                word.disable_reason = DisableReason::None;
                word.raw_keys = word.letters.iter().map(Letter::render).collect();
            }

            if !word.is_disabled() {
                word.reposition_existing_tone(self.tone_style);
            }
            let new_rendered = word.render_buffer();
            word.rendered = new_rendered.clone();
            self.active_word = Some(word);

            if new_rendered == expected_if_raw_bs {
                return None;
            }
            return Some(diff_words_to_output(&old_rendered, &new_rendered));
        }

        if let Some(HistoryEntry::Separator(_)) = self.history.pop_back() {
            if matches!(self.history.back(), Some(HistoryEntry::Word(_))) {
                if let Some(HistoryEntry::Word(restored)) = self.history.pop_back() {
                    self.active_word = Some(restored);
                }
            }
        }
        None
    }

    fn clear_all(&mut self) {
        self.active_word = None;
        self.history.clear();
    }

    fn current_word(&self) -> &str {
        self.active_word
            .as_ref()
            .map(|w| w.rendered.as_str())
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_batch(screen: &mut Vec<char>, items: &[OutputItem]) {
        for item in items {
            match *item {
                OutputItem::Backspace => {
                    screen.pop();
                }
                OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                    screen.push(c);
                }
                OutputItem::EmptyChar => {
                    screen.push(crate::xkb_gen::EMPTY_CHAR);
                }
                OutputItem::PassThrough { .. } | OutputItem::SyncCapsLock(_) => {}
            }
        }
    }

    fn simulate_typing(engine: &mut VniEngine, input: &str) -> String {
        let mut screen: Vec<char> = Vec::new();
        for ch in input.chars() {
            match engine.process_char(ch) {
                Some(items) => apply_batch(&mut screen, &items),
                None => screen.push(ch),
            }
        }
        screen.into_iter().collect()
    }

    fn sim_backspace(engine: &mut VniEngine, screen: &mut Vec<char>) -> Option<Vec<OutputItem>> {
        let res = engine.process_backspace();
        match &res {
            Some(items) => apply_batch(screen, items),
            None => {
                screen.pop();
            }
        }
        res
    }

    fn sim_char(
        engine: &mut VniEngine,
        screen: &mut Vec<char>,
        ch: char,
    ) -> Option<Vec<OutputItem>> {
        let res = engine.process_char(ch);
        match &res {
            Some(items) => apply_batch(screen, items),
            None => screen.push(ch),
        }
        res
    }

    #[test]
    fn vni_vietnamese_words_and_tones() {
        let mut engine = VniEngine::new(ToneStyle::New);
        assert_eq!(simulate_typing(&mut engine, "tie6ng1 vie6t5"), "tiếng việt");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "tra6u"), "trâu");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "Tra6u"), "Trâu");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "d9u7o7c5"), "được");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "d9uo7c5"), "được");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "toa1n"), "toán");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "hoa2"), "hoà");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "thuy1"), "thuý");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "to6i10"), "tôi");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "na8m 2026"), "năm 2026");
    }

    #[test]
    fn vni_old_tone_style_and_backspace_tone_reposition() {
        let mut engine = VniEngine::new(ToneStyle::Old);
        assert_eq!(simulate_typing(&mut engine, "hoa2"), "hòa");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "thuy1"), "thúy");
        engine.clear_all();

        let mut screen: Vec<char> = Vec::new();
        for ch in "toan1".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "toán");
        let diff = sim_backspace(&mut engine, &mut screen);
        assert_eq!(
            diff,
            Some(vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('ó'),
                OutputItem::AsciiChar('a'),
            ])
        );
        assert_eq!(screen.iter().collect::<String>(), "tóa");
    }

    #[test]
    fn vni_standalone_numbers_non_applicable_digits_and_double_tap_undo() {
        let mut engine = VniEngine::new(ToneStyle::New);
        assert_eq!(simulate_typing(&mut engine, "1234567890"), "1234567890");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "2026"), "2026");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "b1"), "b1");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "t6"), "t6");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "k9"), "k9");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "a0"), "a0");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "a11"), "a1");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "a66"), "a6");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "u77"), "u7");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "a88"), "a8");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "d99"), "d9");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "user123"), "user123");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "an1123"), "an123");
        engine.clear_all();
        engine.set_auto_restore_non_vn(false);
        assert_eq!(simulate_typing(&mut engine, "user1123"), "user123");
    }

    #[test]
    fn vni_vowel_diacritic_overwrite_both_directions() {
        let mut engine = VniEngine::new(ToneStyle::New);
        assert_eq!(simulate_typing(&mut engine, "Na8ng6"), "Nâng");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "Na6ng8"), "Năng");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "buo7n6"), "buôn");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "buo6n7"), "bươn");
    }

    #[test]
    fn history_test_1_nang_space_bs_6_produces_nang_circumflex_with_minimal_diff() {
        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Na8ng".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "Năng");

        sim_char(&mut engine, &mut screen, ' ');
        assert_eq!(screen.iter().collect::<String>(), "Năng ");
        assert_eq!(engine.history_len(), 2);

        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(screen.iter().collect::<String>(), "Năng");
        assert_eq!(engine.current_word(), "Năng");

        let batch = sim_char(&mut engine, &mut screen, '6');
        assert_eq!(
            batch,
            Some(vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('â'),
                OutputItem::AsciiChar('n'),
                OutputItem::AsciiChar('g'),
            ])
        );
        assert_eq!(screen.iter().collect::<String>(), "Nâng");
    }

    #[test]
    fn history_test_2_double_space_single_bs_does_not_restore() {
        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Na8ng  ".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(engine.current_word(), "");

        let batch = sim_char(&mut engine, &mut screen, 'a');
        assert_eq!(batch, Some(vec![OutputItem::AsciiChar('a')]));
        assert_eq!(screen.iter().collect::<String>(), "Năng a");
    }

    #[test]
    fn history_test_3_double_space_double_bs_restores_word() {
        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Na8ng  ".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(engine.current_word(), "");
        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(engine.current_word(), "Năng");

        sim_char(&mut engine, &mut screen, '6');
        assert_eq!(screen.iter().collect::<String>(), "Nâng");
    }

    #[test]
    fn history_test_4_delete_entire_second_word_and_space_restores_first_word() {
        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "To6i Na8ng".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "Tôi Năng");

        for _ in 0..4 {
            assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        }
        assert_eq!(screen.iter().collect::<String>(), "Tôi ");
        assert_eq!(engine.current_word(), "");

        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(screen.iter().collect::<String>(), "Tôi");
        assert_eq!(engine.current_word(), "Tôi");

        sim_char(&mut engine, &mut screen, '1');
        assert_eq!(screen.iter().collect::<String>(), "Tối");
    }

    #[test]
    fn history_test_5_clear_all_invalidates_history() {
        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Na8ng ".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(engine.history_len(), 2);

        engine.clear_all();
        assert_eq!(engine.history_len(), 0);

        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(sim_char(&mut engine, &mut screen, '6'), None);
        assert_eq!(screen.iter().collect::<String>(), "Năng6");
    }

    #[test]
    fn history_ring_buffer_respects_max_capacity() {
        let mut engine = VniEngine::new(ToneStyle::New);
        for i in 0..20 {
            let word = if i % 2 == 0 { "an" } else { "em" };
            for ch in word.chars() {
                engine.process_char(ch);
            }
            engine.process_separator(' ');
        }
        assert_eq!(engine.history_len(), MAX_HISTORY_ENTRIES);
    }

    #[test]
    fn vni_clusters_ua_qua_oa_uo_and_undo() {
        let cases = [
            ("sua73", "sửa"),
            ("sua37", "sửa"),
            ("su7a3", "sửa"),
            ("su73a", "sửa"),
            ("cua73", "cửa"),
            ("lua73", "lửa"),
            ("mua7", "mưa"),
            ("chua7", "chưa"),
            ("d9ua7", "đưa"),
            ("ngua75", "ngựa"),
            ("qua8n", "quăn"),
            ("qua8ng", "quăng"),
            ("hoa8c5", "hoặc"),
            ("xoa8n", "xoăn"),
            ("quo73", "quở"),
            ("thuo73", "thuở"),
            ("thuo7ng", "thương"),
            ("nuo7c1", "nước"),
            ("nuoc71", "nước"),
            ("tuo7i", "tươi"),
            ("tuoi7", "tươi"),
            ("d9uo7c5", "được"),
            ("d9uoc75", "được"),
            ("sua77", "sua7"),
        ];

        for (raw, expected) in cases {
            let mut engine = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, raw), expected, "VNI '{}'", raw);
        }
    }

    #[test]
    fn vni_auto_restore_suite_1_leading_f_j_w_z() {
        let words = [
            "fix1", "file2", "from3", "for4", "function5", "window6", "with7", "just8", "json9",
            "zip1", "fix", "window", "just", "zip",
        ];
        for w in words {
            let mut engine = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
    }

    #[test]
    fn vni_auto_restore_suite_2_english_onset_clusters() {
        let words = [
            "struct1", "string2", "print3", "class4", "float5", "switch6", "branch7", "clone8",
            "shell9", "script1",
        ];
        for w in words {
            let mut engine = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
    }

    #[test]
    fn vni_auto_restore_suite_3_immediate_restore_bad_coda_or_vowel_after_coda() {
        let words = [
            "server", "config", "code", "return", "import", "export", "buffer", "local", "linux",
            "github", "kernel", "driver", "wayland", "systemd", "config8080", "local1",
            "se3ver", "co2nfig",
        ];
        for w in words {
            let mut engine = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
    }

    #[test]
    fn vni_auto_restore_suite_4_deferred_restore_on_space() {
        let cases = [
            ("po3t ", "po3t "),
            ("te4t ", "te4t "),
            ("ca1e ", "ca1e "),
            ("ba1e ", "ba1e "),
            ("main ", "main "),
            ("ma1in ", "ma1in "),
            ("PO3T ", "PO3T "),
            ("sa8 ", "sa8 "),
        ];
        for (raw, expected) in cases {
            let mut engine = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, raw), expected);
        }

        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "po3t".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "pỏt");
        let batch = engine
            .process_separator(' ')
            .expect("po3t must emit restore batch before Space");
        assert_eq!(
            batch,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::AsciiChar('o'),
                OutputItem::AsciiChar('3'),
                OutputItem::AsciiChar('t'),
            ]
        );
        apply_batch(&mut screen, &batch);
        screen.push(' ');
        assert_eq!(screen.iter().collect::<String>(), "po3t ");
    }

    #[test]
    fn vni_auto_restore_suite_5_vietnamese_free_order_and_word_history_non_regression() {
        let vn_free_order = [
            ("tie6n1 ", "tiến "),
            ("tien61 ", "tiến "),
            ("nuoc71 ", "nước "),
            ("duong72 ", "dường "),
            ("sua73 ", "sửa "),
            ("huyen62 ", "huyền "),
            ("d9uo7c5 ", "được "),
            ("giuo7ng2 ", "giường "),
            ("nguo7i2 ", "người "),
            ("qua8ng ", "quăng "),
            ("kho6ng ", "không "),
            ("thuo73 ", "thuở "),
            ("quy1t ", "quýt "),
            ("ko ", "ko "),
            ("k ", "k "),
        ];
        for (raw, expected) in vn_free_order {
            let mut eng = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut eng, raw), expected);
        }

        let mut eng = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "Na8ng ".chars() {
            sim_char(&mut eng, &mut screen, ch);
        }
        sim_backspace(&mut eng, &mut screen);
        sim_char(&mut eng, &mut screen, '6');
        assert_eq!(screen.iter().collect::<String>(), "Nâng");

        let mut eng = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "config ".chars() {
            sim_char(&mut eng, &mut screen, ch);
        }
        sim_backspace(&mut eng, &mut screen);
        sim_char(&mut eng, &mut screen, '1');
        assert_eq!(screen.iter().collect::<String>(), "config1");

        let mut eng = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "po3t ".chars() {
            sim_char(&mut eng, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "po3t ");
        sim_backspace(&mut eng, &mut screen);
        sim_char(&mut eng, &mut screen, '1');
        assert_eq!(screen.iter().collect::<String>(), "po3t1");
    }

    #[test]
    fn vni_two_stage_soft_invalid_and_auto_unlock_on_backspace() {
        // Stage 1: `thần` + `m` -> `thanm` (not `tha6n2m`) -> BS -> `thần` -> `1` -> `thấn`
        let mut engine = VniEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "tha6n2".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "thần");

        sim_char(&mut engine, &mut screen, 'm');
        assert_eq!(screen.iter().collect::<String>(), "thanm");

        sim_backspace(&mut engine, &mut screen);
        assert_eq!(screen.iter().collect::<String>(), "thần");

        sim_char(&mut engine, &mut screen, '1');
        assert_eq!(screen.iter().collect::<String>(), "thấn");

        // Stage 2 via 2nd char or separator
        for (raw, expected) in [
            ("tu3bo", "tu3bo"),
            ("ca3d ", "ca3d "),
            ("ca3d.", "ca3d."),
            ("ca3d\n", "ca3d\n"),
            ("bo6k ", "bo6k "),
        ] {
            let mut eng = VniEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut eng, raw), expected, "VNI case '{}'", raw);
        }

        // Auto-unlock on BS: `gioii` + BS + `3` -> `giỏi`; `gioiii` + BS + BS + `3` -> `giỏi`
        let mut eng2 = VniEngine::new(ToneStyle::New);
        let mut scr2: Vec<char> = Vec::new();
        for ch in "gioii".chars() {
            sim_char(&mut eng2, &mut scr2, ch);
        }
        sim_backspace(&mut eng2, &mut scr2);
        sim_char(&mut eng2, &mut scr2, '3');
        assert_eq!(scr2.iter().collect::<String>(), "giỏi");

        let mut eng3 = VniEngine::new(ToneStyle::New);
        let mut scr3: Vec<char> = Vec::new();
        for ch in "gioiii".chars() {
            sim_char(&mut eng3, &mut scr3, ch);
        }
        sim_backspace(&mut eng3, &mut scr3);
        sim_backspace(&mut eng3, &mut scr3);
        sim_char(&mut eng3, &mut scr3, '3');
        assert_eq!(scr3.iter().collect::<String>(), "giỏi");
    }
}
