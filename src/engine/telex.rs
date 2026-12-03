use crate::config::ToneStyle;
use crate::engine::phonology::{
    validate_final, validate_partial, Letter, Tone, VowelShape,
};
use crate::engine::{diff_words_to_output, DisableReason, InputEngine, SoftInvalidSnapshot};
use crate::input::emitter::OutputItem;
use std::collections::VecDeque;

pub const MAX_HISTORY_ENTRIES: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransformResult {
    Applied,
    /// Carries original `(letter_index, typed_char)` to restore a single literal key in place.
    Undone(Option<(usize, char)>),
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyllableState {
    letters: Vec<Letter>,
    raw_keys: Vec<char>,
    rendered: String,
    disable_reason: DisableReason,
    soft_invalid_snapshot: Option<SoftInvalidSnapshot>,
    tone_pos: Option<(usize, char)>,
    shape_pos: Option<(usize, char)>,
    d_bar_pos: Option<(usize, char)>,
}

impl SyllableState {
    fn new() -> Self {
        Self {
            letters: Vec::with_capacity(16),
            raw_keys: Vec::with_capacity(24),
            rendered: String::with_capacity(32),
            disable_reason: DisableReason::None,
            soft_invalid_snapshot: None,
            tone_pos: None,
            shape_pos: None,
            d_bar_pos: None,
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
        self.tone_pos = None;
        self.shape_pos = None;
        self.d_bar_pos = None;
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

    fn apply_tone(&mut self, tone: Tone, key_char: char, tone_style: ToneStyle) -> TransformResult {
        let Some(target) = self.pick_tone_target(tone_style) else {
            return TransformResult::NotApplicable;
        };
        if self.current_tone() == tone {
            self.clear_all_tones();
            self.disable_reason = DisableReason::ExplicitUndo;
            return TransformResult::Undone(self.tone_pos.take());
        }
        self.clear_all_tones();
        self.letters[target].tone = tone;
        self.tone_pos = Some((self.letters.len(), key_char));
        TransformResult::Applied
    }

    fn remove_tone(&mut self) -> TransformResult {
        if self.current_tone() == Tone::None {
            return TransformResult::NotApplicable;
        }
        self.clear_all_tones();
        self.tone_pos = None;
        TransformResult::Applied
    }

    fn apply_d_bar(&mut self, key_char: char) -> TransformResult {
        let len = self.letters.len();
        for l in self.letters.iter_mut().rev() {
            if l.base == 'd' {
                if l.d_bar {
                    l.d_bar = false;
                    self.disable_reason = DisableReason::ExplicitUndo;
                    return TransformResult::Undone(self.d_bar_pos.take());
                }
                l.d_bar = true;
                self.d_bar_pos = Some((len, key_char));
                return TransformResult::Applied;
            }
        }
        TransformResult::NotApplicable
    }

    fn apply_circumflex(
        &mut self,
        target_base: char,
        key_char: char,
        tone_style: ToneStyle,
    ) -> TransformResult {
        let len = self.letters.len();
        for i in (0..len).rev() {
            if self.letters[i].base == target_base {
                if self.letters[i].shape == VowelShape::Circumflex {
                    self.letters[i].shape = VowelShape::Plain;
                    self.reposition_existing_tone(tone_style);
                    self.disable_reason = DisableReason::ExplicitUndo;
                    return TransformResult::Undone(self.shape_pos.take());
                }
                if target_base == 'o'
                    && i > 0
                    && self.letters[i - 1].base == 'u'
                    && self.letters[i - 1].shape == VowelShape::Horn
                {
                    self.letters[i - 1].shape = VowelShape::Plain;
                }
                self.letters[i].shape = VowelShape::Circumflex;
                self.shape_pos = Some((len, key_char));
                self.reposition_existing_tone(tone_style);
                return TransformResult::Applied;
            }
        }
        TransformResult::NotApplicable
    }

    fn apply_horn_or_breve(&mut self, key_char: char, tone_style: ToneStyle) -> TransformResult {
        let len = self.letters.len();

        // 1. `uo` cluster
        if len >= 2 {
            for i in (0..len - 1).rev() {
                if self.letters[i].base == 'u' && self.letters[i + 1].base == 'o' {
                    let is_qu = i > 0 && self.letters[i - 1].base == 'q';
                    if is_qu {
                        if self.letters[i + 1].shape == VowelShape::Horn {
                            self.letters[i + 1].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformResult::Undone(self.shape_pos.take());
                        }
                        self.letters[i + 1].shape = VowelShape::Horn;
                        self.shape_pos = Some((len, key_char));
                        self.reposition_existing_tone(tone_style);
                        return TransformResult::Applied;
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
                            return TransformResult::Undone(self.shape_pos.take());
                        }
                        self.letters[i].shape = VowelShape::Horn;
                        self.letters[i + 1].shape = VowelShape::Horn;
                        self.shape_pos = Some((len, key_char));
                        self.reposition_existing_tone(tone_style);
                        return TransformResult::Applied;
                    } else {
                        if self.letters[i + 1].shape == VowelShape::Horn {
                            self.letters[i].shape = VowelShape::Plain;
                            self.letters[i + 1].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformResult::Undone(self.shape_pos.take());
                        }
                        self.letters[i + 1].shape = VowelShape::Horn;
                        self.shape_pos = Some((len, key_char));
                        self.reposition_existing_tone(tone_style);
                        return TransformResult::Applied;
                    }
                }
            }
        }

        // 2. `ua` cluster
        if len >= 2 {
            for i in (0..len - 1).rev() {
                if self.letters[i].base == 'u' && self.letters[i + 1].base == 'a' {
                    let is_qu = i > 0 && self.letters[i - 1].base == 'q';
                    if is_qu {
                        if self.letters[i + 1].shape == VowelShape::Breve {
                            self.letters[i + 1].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformResult::Undone(self.shape_pos.take());
                        }
                        self.letters[i + 1].shape = VowelShape::Breve;
                        self.shape_pos = Some((len, key_char));
                        self.reposition_existing_tone(tone_style);
                        return TransformResult::Applied;
                    } else {
                        if self.letters[i].shape == VowelShape::Horn {
                            self.letters[i].shape = VowelShape::Plain;
                            self.reposition_existing_tone(tone_style);
                            self.disable_reason = DisableReason::ExplicitUndo;
                            return TransformResult::Undone(self.shape_pos.take());
                        }
                        self.letters[i].shape = VowelShape::Horn;
                        self.letters[i + 1].shape = VowelShape::Plain;
                        self.shape_pos = Some((len, key_char));
                        self.reposition_existing_tone(tone_style);
                        return TransformResult::Applied;
                    }
                }
            }
        }

        // 3. `oa` cluster
        if len >= 2 {
            for i in (0..len - 1).rev() {
                if self.letters[i].base == 'o' && self.letters[i + 1].base == 'a' {
                    if self.letters[i + 1].shape == VowelShape::Breve {
                        self.letters[i + 1].shape = VowelShape::Plain;
                        self.reposition_existing_tone(tone_style);
                        self.disable_reason = DisableReason::ExplicitUndo;
                        return TransformResult::Undone(self.shape_pos.take());
                    }
                    self.letters[i].shape = VowelShape::Plain;
                    self.letters[i + 1].shape = VowelShape::Breve;
                    self.shape_pos = Some((len, key_char));
                    self.reposition_existing_tone(tone_style);
                    return TransformResult::Applied;
                }
            }
        }

        // 4. Single-vowel fallback
        for i in (0..len).rev() {
            match self.letters[i].base {
                'a' => {
                    if self.letters[i].shape == VowelShape::Breve {
                        self.letters[i].shape = VowelShape::Plain;
                        self.reposition_existing_tone(tone_style);
                        self.disable_reason = DisableReason::ExplicitUndo;
                        return TransformResult::Undone(self.shape_pos.take());
                    }
                    self.letters[i].shape = VowelShape::Breve;
                    self.shape_pos = Some((len, key_char));
                    self.reposition_existing_tone(tone_style);
                    return TransformResult::Applied;
                }
                'o' | 'u' => {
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
                        return TransformResult::Undone(self.shape_pos.take());
                    }
                    self.letters[i].shape = VowelShape::Horn;
                    self.shape_pos = Some((len, key_char));
                    self.reposition_existing_tone(tone_style);
                    return TransformResult::Applied;
                }
                _ => {}
            }
        }
        TransformResult::NotApplicable
    }

    fn try_transform(&mut self, c: char, tone_style: ToneStyle) -> TransformResult {
        if self.is_disabled() {
            return TransformResult::NotApplicable;
        }
        match c.to_ascii_lowercase() {
            's' => self.apply_tone(Tone::Acute, c, tone_style),
            'f' => self.apply_tone(Tone::Grave, c, tone_style),
            'r' => self.apply_tone(Tone::HookAbove, c, tone_style),
            'x' => self.apply_tone(Tone::Tilde, c, tone_style),
            'j' => self.apply_tone(Tone::DotBelow, c, tone_style),
            'z' => self.remove_tone(),
            'd' => self.apply_d_bar(c),
            'a' => self.apply_circumflex('a', c, tone_style),
            'e' => self.apply_circumflex('e', c, tone_style),
            'o' => self.apply_circumflex('o', c, tone_style),
            'w' => self.apply_horn_or_breve(c, tone_style),
            _ => TransformResult::NotApplicable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEntry {
    Word(SyllableState),
    Separator(char),
}

pub struct TelexEngine {
    tone_style: ToneStyle,
    auto_restore_non_vn: bool,
    active_word: Option<SyllableState>,
    history: VecDeque<HistoryEntry>,
}

impl TelexEngine {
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

impl InputEngine for TelexEngine {
    fn process_char(&mut self, c: char) -> Option<Vec<OutputItem>> {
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

        if word.is_disabled() {
            word.raw_keys.push(c);
            word.letters.push(Letter::from_ascii(c));
            let new_rendered = word.render_buffer();
            word.rendered = new_rendered.clone();
            return Some(diff_words_to_output(&old_rendered, &new_rendered));
        }

        let prev_letters = (auto_restore && word.has_any_diacritic()).then(|| word.letters.clone());
        let prev_positions = (word.tone_pos, word.shape_pos, word.d_bar_pos);

        word.raw_keys.push(c);
        match word.try_transform(c, tone_style) {
            TransformResult::Applied => {}
            TransformResult::Undone(orig_pos) => {
                if !word.has_any_diacritic() {
                    if let Some((pos, orig_ch)) = orig_pos {
                        let insert_idx = pos.min(word.letters.len());
                        let ch_to_insert = if insert_idx == word.letters.len() {
                            c
                        } else {
                            orig_ch
                        };
                        word.letters
                            .insert(insert_idx, Letter::from_ascii(ch_to_insert));
                    } else {
                        word.letters.push(Letter::from_ascii(c));
                    }
                } else {
                    word.letters.push(Letter::from_ascii(c));
                }
                word.raw_keys = word.letters.iter().map(Letter::render).collect();
                word.tone_pos = None;
                word.shape_pos = None;
                word.d_bar_pos = None;
            }
            TransformResult::NotApplicable => {
                word.letters.push(Letter::from_ascii(c));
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
                            tone_pos: prev_positions.0,
                            shape_pos: prev_positions.1,
                            d_bar_pos: prev_positions.2,
                        });
                        for l in &mut word.letters {
                            l.shape = VowelShape::Plain;
                            l.tone = Tone::None;
                            l.d_bar = false;
                        }
                        word.tone_pos = None;
                        word.shape_pos = None;
                        word.d_bar_pos = None;
                    } else {
                        let batch = word
                            .restore_to_raw(DisableReason::PhonologyInvalid)
                            .unwrap_or_else(|| diff_words_to_output(&old_rendered, &word.rendered));
                        return Some(batch);
                    }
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
                word.tone_pos = snap.tone_pos;
                word.shape_pos = snap.shape_pos;
                word.d_bar_pos = snap.d_bar_pos;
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

            // Auto-unlock if deleting invalid chars returned to valid partial Vietnamese phonology.
            if word.disable_reason == DisableReason::PhonologyInvalid
                && validate_partial(&word.letters)
            {
                word.disable_reason = DisableReason::None;
                word.raw_keys = word.letters.iter().map(Letter::render).collect();
                word.tone_pos = None;
                word.shape_pos = None;
                word.d_bar_pos = None;
            }

            let new_len = word.letters.len();
            if word.current_tone() == Tone::None {
                word.tone_pos = None;
            } else if let Some((pos, _)) = &mut word.tone_pos {
                if *pos > new_len {
                    *pos = new_len;
                }
            }
            if !word.letters.iter().any(|l| l.shape != VowelShape::Plain) {
                word.shape_pos = None;
            } else if let Some((pos, _)) = &mut word.shape_pos {
                if *pos > new_len {
                    *pos = new_len;
                }
            }
            if !word.letters.iter().any(|l| l.d_bar) {
                word.d_bar_pos = None;
            } else if let Some((pos, _)) = &mut word.d_bar_pos {
                if *pos > new_len {
                    *pos = new_len;
                }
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

    fn simulate_typing(engine: &mut TelexEngine, input: &str) -> String {
        let mut screen: Vec<char> = Vec::new();
        for ch in input.chars() {
            match engine.process_char(ch) {
                Some(items) => apply_batch(&mut screen, &items),
                None => screen.push(ch),
            }
        }
        screen.into_iter().collect()
    }

    fn sim_backspace(engine: &mut TelexEngine, screen: &mut Vec<char>) -> Option<Vec<OutputItem>> {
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
        engine: &mut TelexEngine,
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
    fn telex_complex_sentences_numbers_and_no_w_shorthand() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        assert_eq!(simulate_typing(&mut engine, "tieesng vieejt"), "tiếng việt");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "traau"), "trâu");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "Traau"), "Trâu");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "duwowcj"), "dược");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "dduwowcj"), "được");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "duwowcjd"), "được");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "dduowcj"), "được");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "khuya"), "khuya");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "toios "), "tối ");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "w"), "w");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "W"), "W");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "win"), "win");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "web"), "web");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "www"), "www");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "uw"), "ư");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "ow"), "ơ");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "aw"), "ă");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "hoaf"), "hoà");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "thuys"), "thuý");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "toiosz"), "tôi");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "nawm 2026"), "năm 2026");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "1234567890"), "1234567890");
    }

    #[test]
    fn telex_old_tone_style_and_backspace_tone_reposition() {
        let mut engine = TelexEngine::new(ToneStyle::Old);
        assert_eq!(simulate_typing(&mut engine, "hoaf"), "hòa");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "thuys"), "thúy");
        engine.clear_all();

        let mut screen: Vec<char> = Vec::new();
        for ch in "toans".chars() {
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
    fn minimal_common_prefix_diff_for_toios() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        assert_eq!(engine.process_char('t'), Some(vec![OutputItem::AsciiChar('t')]));
        assert_eq!(engine.process_char('o'), Some(vec![OutputItem::AsciiChar('o')]));
        assert_eq!(engine.process_char('i'), Some(vec![OutputItem::AsciiChar('i')]));
        assert_eq!(
            engine.process_char('o'),
            Some(vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('ô'),
                OutputItem::AsciiChar('i'),
            ])
        );
        assert_eq!(
            engine.process_char('s'),
            Some(vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('ố'),
                OutputItem::AsciiChar('i'),
            ])
        );
    }

    #[test]
    fn vowel_diacritic_overwrite_both_directions() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        assert_eq!(simulate_typing(&mut engine, "Nawnga"), "Nâng");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "Naangw"), "Năng");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "buowwno"), "buowno");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "buowno"), "buôn");
        engine.clear_all();
        assert_eq!(simulate_typing(&mut engine, "buoonw"), "bươn");
    }

    #[test]
    fn history_test_1_nang_space_bs_a_produces_nang_circumflex_with_minimal_diff() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Nawng".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "Năng");

        sim_char(&mut engine, &mut screen, ' ');
        assert_eq!(screen.iter().collect::<String>(), "Năng ");
        assert_eq!(engine.current_word(), "");
        assert_eq!(engine.history_len(), 2);

        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(screen.iter().collect::<String>(), "Năng");
        assert_eq!(engine.current_word(), "Năng");

        let batch = sim_char(&mut engine, &mut screen, 'a');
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
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Nawng  ".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "Năng  ");

        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(engine.current_word(), "");

        let batch = sim_char(&mut engine, &mut screen, 'a');
        assert_eq!(batch, Some(vec![OutputItem::AsciiChar('a')]));
        assert_eq!(screen.iter().collect::<String>(), "Năng a");
    }

    #[test]
    fn history_test_3_double_space_double_bs_restores_word() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Nawng  ".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(engine.current_word(), "");
        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        assert_eq!(engine.current_word(), "Năng");

        sim_char(&mut engine, &mut screen, 'a');
        assert_eq!(screen.iter().collect::<String>(), "Nâng");
    }

    #[test]
    fn history_test_4_delete_entire_second_word_and_space_restores_first_word() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Tooi Nawng".chars() {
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

        sim_char(&mut engine, &mut screen, 's');
        assert_eq!(screen.iter().collect::<String>(), "Tối");
    }

    #[test]
    fn history_test_5_clear_all_invalidates_history() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();

        for ch in "Nawng ".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(engine.history_len(), 2);

        engine.clear_all();
        assert_eq!(engine.history_len(), 0);
        assert_eq!(engine.current_word(), "");

        assert_eq!(sim_backspace(&mut engine, &mut screen), None);
        let batch = sim_char(&mut engine, &mut screen, 'a');
        assert_eq!(batch, Some(vec![OutputItem::AsciiChar('a')]));
        assert_eq!(screen.iter().collect::<String>(), "Nănga");
    }

    #[test]
    fn history_ring_buffer_respects_max_capacity() {
        let mut engine = TelexEngine::new(ToneStyle::New);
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
    fn telex_w_clusters_ua_qua_oa_uo_and_undo() {
        let cases = [
            ("suawr", "sửa"),
            ("suarw", "sửa"),
            ("suwar", "sửa"),
            ("suwra", "sửa"),
            ("cuawr", "cửa"),
            ("luawr", "lửa"),
            ("muaw", "mưa"),
            ("nuawr", "nửa"),
            ("chuaw", "chưa"),
            ("dduaw", "đưa"),
            ("nguawj", "ngựa"),
            ("ruawr", "rửa"),
            ("thuaw", "thưa"),
            ("truaw", "trưa"),
            ("vuawf", "vừa"),
            ("xuaw", "xưa"),
            ("suaww", "suaw"),
            ("quawn", "quăn"),
            ("quawng", "quăng"),
            ("quawtj", "quặt"),
            ("hoawcj", "hoặc"),
            ("xoawn", "xoăn"),
            ("quowr", "quở"),
            ("thuowr", "thuở"),
            ("thuowng", "thương"),
            ("nuowcs", "nước"),
            ("nuocws", "nước"),
            ("tuowi", "tươi"),
            ("tuoiw", "tươi"),
            ("dduowcj", "được"),
            ("dduocwj", "được"),
        ];

        for (raw, expected) in cases {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, raw), expected, "Telex '{}'", raw);
        }
    }

    #[test]
    fn auto_restore_suite_1_leading_f_j_w_z() {
        let words = [
            "fix", "file", "from", "for", "function", "window", "with", "just", "json", "zip",
            "Fix", "Window", "JSON",
        ];
        for w in words {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
    }

    #[test]
    fn auto_restore_suite_2_english_onset_clusters() {
        let words = [
            "struct", "string", "print", "class", "float", "switch", "branch", "clone", "shell",
            "script", "Struct", "Branch", "Script",
        ];
        for w in words {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
    }

    #[test]
    fn auto_restore_suite_3_immediate_restore_bad_coda_or_vowel_after_coda() {
        let words = [
            "server", "config", "code", "return", "import", "export", "local", "linux",
            "github", "kernels", "driver", "wayland", "systemd", "Server", "Config", "Kernels",
        ];
        for w in words {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
        // `kernel` ends on 1st invalid consonant `l` after valid `kển` -> Stage 1 `kenl` -> Space restores `kernel `
        for w in ["kernel ", "Kernel "] {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, w), w);
        }
    }

    #[test]
    fn telex_double_tap_undo_never_duplicates_modifier_and_restores_original_position() {
        let cases = [
            ("tesst", "test"),
            ("besst", "best"),
            ("lisst", "list"),
            ("russt", "rust"),
            ("posst", "post"),
            ("hosst", "host"),
            ("casse", "case"),
            ("basse", "base"),
            ("morre", "more"),
            ("corre", "core"),
            ("herre", "here"),
            ("parrt", "part"),
            ("porrt", "port"),
            ("lefft", "left"),
            ("sofft", "soft"),
            ("texxt", "text"),
            ("nexxt", "next"),
            ("serrver", "server"),
            ("Tesst", "Test"),
            ("TESST", "TEST"),
            ("tests", "test"),
            ("Tests", "Test"),
            ("TESTS", "TEST"),
            ("testsing", "testing"),
            ("testss", "tests"),
            ("bests", "best"),
            ("lists", "list"),
            ("rusts", "rust"),
            ("posts", "post"),
            ("cases", "case"),
            ("morer", "more"),
            ("corer", "core"),
            ("carer", "care"),
            ("partr", "part"),
            ("portr", "port"),
            ("leftf", "left"),
            ("textx", "text"),
            ("tetss", "tets"),
            ("herer", "hêr"),
            ("tieengss", "tiêngs"),
            ("booto", "boot"),
            ("booot", "boot"),
            ("beene", "been"),
            ("beeen", "been"),
            ("seene", "seen"),
            ("keepe", "keep"),
            ("meete", "meet"),
            ("toioo", "toio"),
            ("tooio", "tooi"),
            ("sawnw", "sawn"),
            ("dadd", "dad"),
            ("didd", "did"),
            ("ddad", "dda"),
            ("bufffer", "buffer"),
            ("Bufffer", "Buffer"),
            ("errror", "error"),
            ("ERRROR", "ERROR"),
            ("arrray", "array"),
            ("cofffee", "coffee"),
            ("passsword", "password"),
            ("tasff", "taf"),
            ("teszss", "tes"),
        ];

        for (raw, expected) in cases {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, raw), expected, "Telex undo '{}'", raw);
        }

        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "test".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "tét");
        sim_backspace(&mut engine, &mut screen);
        assert_eq!(screen.iter().collect::<String>(), "té");
        sim_char(&mut engine, &mut screen, 's');
        assert_eq!(screen.iter().collect::<String>(), "tes");
        sim_char(&mut engine, &mut screen, 't');
        assert_eq!(screen.iter().collect::<String>(), "test");

        let mut eng2 = TelexEngine::new(ToneStyle::New);
        let mut scr2: Vec<char> = Vec::new();
        for ch in "test ".chars() {
            sim_char(&mut eng2, &mut scr2, ch);
        }
        assert_eq!(scr2.iter().collect::<String>(), "tét ");
        sim_backspace(&mut eng2, &mut scr2);
        assert_eq!(scr2.iter().collect::<String>(), "tét");
        sim_char(&mut eng2, &mut scr2, 's');
        assert_eq!(scr2.iter().collect::<String>(), "test");
    }

    #[test]
    fn auto_restore_suite_4_deferred_restore_on_space() {
        let cases = [
            ("port ", "port "),
            ("text ", "text "),
            ("case ", "case "),
            ("base ", "base "),
            ("main ", "main "),
            ("masin ", "masin "),
            ("PORT ", "PORT "),
            ("Text ", "Text "),
            ("Case ", "Case "),
            ("saw ", "saw "),
            ("boot ", "boot "),
            ("root ", "root "),
            ("loop ", "loop "),
        ];
        for (raw, expected) in cases {
            let mut engine = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut engine, raw), expected);
        }

        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "port".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "pỏt");
        let batch = engine
            .process_separator(' ')
            .expect("port must emit restore batch before Space");
        assert_eq!(
            batch,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::AsciiChar('o'),
                OutputItem::AsciiChar('r'),
                OutputItem::AsciiChar('t'),
            ]
        );
        apply_batch(&mut screen, &batch);
        screen.push(' ');
        assert_eq!(screen.iter().collect::<String>(), "port ");
    }

    #[test]
    fn auto_restore_suite_5_vietnamese_free_order_and_word_history_non_regression() {
        let mut engine = TelexEngine::new(ToneStyle::New);
        assert_eq!(
            simulate_typing(
                &mut engine,
                "test cofn looix gif khoong neeus cofn thif suawr tieeps suawr"
            ),
            "tét còn lỗi gì không nếu còn thì sửa tiếp sửa"
        );

        let vn_free_order = [
            ("tieens ", "tiến "),
            ("tienes ", "tiến "),
            ("nuowcs ", "nước "),
            ("nuocws ", "nước "),
            ("nuoswc ", "nước "),
            ("dduowcj ", "được "),
            ("duongwf ", "dường "),
            ("suawr ", "sửa "),
            ("suarw ", "sửa "),
            ("quawng ", "quăng "),
            ("giuowngf ", "giường "),
            ("khoong ", "không "),
            ("huyeefn ", "huyền "),
            ("nguowif ", "người "),
            ("thuowr ", "thuở "),
            ("quowr ", "quở "),
            ("quyts ", "quýt "),
            ("quyeefn ", "quyền "),
            ("ko ", "ko "),
            ("k ", "k "),
        ];
        for (raw, expected) in vn_free_order {
            let mut eng = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut eng, raw), expected);
        }

        let mut eng = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "Nawng ".chars() {
            sim_char(&mut eng, &mut screen, ch);
        }
        sim_backspace(&mut eng, &mut screen);
        sim_char(&mut eng, &mut screen, 'a');
        assert_eq!(screen.iter().collect::<String>(), "Nâng");

        let mut eng = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "config ".chars() {
            sim_char(&mut eng, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "config ");
        sim_backspace(&mut eng, &mut screen);
        sim_char(&mut eng, &mut screen, 's');
        assert_eq!(screen.iter().collect::<String>(), "configs");

        let mut eng = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "port ".chars() {
            sim_char(&mut eng, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "port ");
        sim_backspace(&mut eng, &mut screen);
        sim_char(&mut eng, &mut screen, 's');
        assert_eq!(screen.iter().collect::<String>(), "ports");

        let mut eng = TelexEngine::new(ToneStyle::New);
        eng.set_auto_restore_non_vn(false);
        assert_eq!(simulate_typing(&mut eng, "port "), "pỏt ");
    }

    #[test]
    fn telex_two_stage_soft_invalid_and_english_restore() {
        // Stage 1: `thần` + `m` -> `thanm` (not `thaanfm`) -> BS -> `thần` -> `s` -> `thấn`
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "thaanf".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "thần");

        sim_char(&mut engine, &mut screen, 'm');
        assert_eq!(screen.iter().collect::<String>(), "thanm");

        sim_backspace(&mut engine, &mut screen);
        assert_eq!(screen.iter().collect::<String>(), "thần");

        sim_char(&mut engine, &mut screen, 's');
        assert_eq!(screen.iter().collect::<String>(), "thấn");

        // Stage 2 via 2nd letter: `t-u-r-b-o` -> `turbo` (never `tubo`)
        let mut eng2 = TelexEngine::new(ToneStyle::New);
        let mut scr2: Vec<char> = Vec::new();
        for ch in "tur".chars() {
            sim_char(&mut eng2, &mut scr2, ch);
        }
        assert_eq!(scr2.iter().collect::<String>(), "tủ");
        sim_char(&mut eng2, &mut scr2, 'b');
        assert_eq!(scr2.iter().collect::<String>(), "tub");
        sim_char(&mut eng2, &mut scr2, 'o');
        assert_eq!(scr2.iter().collect::<String>(), "turbo");

        // Stage 2 via separators: `card `, `card.`, `card\n`, `card\t`, `book `
        for (raw, expected) in [
            ("card ", "card "),
            ("card.", "card."),
            ("card,", "card,"),
            ("card:", "card:"),
            ("card/", "card/"),
            ("card\n", "card\n"),
            ("card\t", "card\t"),
            ("book ", "book "),
            ("book.", "book."),
            ("cards", "cards"),
        ] {
            let mut eng = TelexEngine::new(ToneStyle::New);
            assert_eq!(simulate_typing(&mut eng, raw), expected, "case '{}'", raw);
        }
    }

    #[test]
    fn telex_auto_unlock_on_backspace_from_phonology_invalid_but_not_explicit_undo() {
        // `gioii` + BS + `r` -> `giỏi`
        let mut engine = TelexEngine::new(ToneStyle::New);
        let mut screen: Vec<char> = Vec::new();
        for ch in "gioii".chars() {
            sim_char(&mut engine, &mut screen, ch);
        }
        assert_eq!(screen.iter().collect::<String>(), "gioii");
        sim_backspace(&mut engine, &mut screen);
        assert_eq!(screen.iter().collect::<String>(), "gioi");
        sim_char(&mut engine, &mut screen, 'r');
        assert_eq!(screen.iter().collect::<String>(), "giỏi");

        // `gioiii` + BS + BS + `r` -> `giỏi` (still locked after 1st BS on `gioii`)
        let mut eng2 = TelexEngine::new(ToneStyle::New);
        let mut scr2: Vec<char> = Vec::new();
        for ch in "gioiii".chars() {
            sim_char(&mut eng2, &mut scr2, ch);
        }
        assert_eq!(scr2.iter().collect::<String>(), "gioiii");
        sim_backspace(&mut eng2, &mut scr2);
        assert_eq!(scr2.iter().collect::<String>(), "gioii");
        sim_backspace(&mut eng2, &mut scr2);
        assert_eq!(scr2.iter().collect::<String>(), "gioi");
        sim_char(&mut eng2, &mut scr2, 'r');
        assert_eq!(scr2.iter().collect::<String>(), "giỏi");

        // ExplicitUndo stays locked across BS: `t-e-s-s` (`tes`, ExplicitUndo) + BS (`te`) + `s` -> `tes`
        let mut eng3 = TelexEngine::new(ToneStyle::New);
        let mut scr3: Vec<char> = Vec::new();
        for ch in "tess".chars() {
            sim_char(&mut eng3, &mut scr3, ch);
        }
        assert_eq!(scr3.iter().collect::<String>(), "tes");
        sim_backspace(&mut eng3, &mut scr3);
        assert_eq!(scr3.iter().collect::<String>(), "te");
        sim_char(&mut eng3, &mut scr3, 's');
        assert_eq!(scr3.iter().collect::<String>(), "tes");
    }
}
