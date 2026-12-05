pub mod phonology;
pub mod telex;
pub mod vni;

use crate::config::{InputMethod, ToneStyle};
use crate::engine::phonology::Letter;
use crate::engine::telex::TelexEngine;
use crate::engine::vni::VniEngine;
use crate::input::emitter::OutputItem;
use crate::xkb_gen::lookup_vn_char;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisableReason {
    None,
    PhonologyInvalid,
    ExplicitUndo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftInvalidSnapshot {
    pub letters: Vec<Letter>,
    pub tone_pos: Option<(usize, char)>,
    pub shape_pos: Option<(usize, char)>,
    pub d_bar_pos: Option<(usize, char)>,
}

/// Transport-agnostic text edit produced by applying an input event to an `InputEngine`.
///
/// Represents deleting `backspaces` Unicode scalar values immediately before the cursor
/// and inserting UTF-8 `text`, allowing `uinput`, Wayland IM v2, and IBus adapters to
/// share 100% of Telex/VNI/phonology logic as a single source of truth.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineDelta {
    pub backspaces: usize,
    pub text: String,
}

impl EngineDelta {
    pub fn from_output_items(items: &[OutputItem]) -> Self {
        let mut backspaces = 0usize;
        let mut text = String::new();
        for item in items {
            match *item {
                OutputItem::Backspace => {
                    if text.pop().is_none() {
                        backspaces += 1;
                    }
                }
                OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                    text.push(c);
                }
                OutputItem::EmptyChar
                | OutputItem::PassThrough { .. }
                | OutputItem::SyncCapsLock(_) => {}
            }
        }
        Self { backspaces, text }
    }

    pub fn is_empty(&self) -> bool {
        self.backspaces == 0 && self.text.is_empty()
    }

    /// Apply this delta to an in-memory UTF-8 buffer (such as an IM preedit string).
    pub fn apply_to(&self, buf: &mut String) {
        for _ in 0..self.backspaces {
            buf.pop();
        }
        buf.push_str(&self.text);
    }
}

pub trait InputEngine: Send {
    fn process_char(&mut self, c: char) -> Option<Vec<OutputItem>>;
    fn process_separator(&mut self, sep: char) -> Option<Vec<OutputItem>>;
    fn process_backspace(&mut self) -> Option<Vec<OutputItem>>;
    fn clear_all(&mut self);
    fn current_word(&self) -> &str;

    fn has_active_word(&self) -> bool {
        !self.current_word().is_empty()
    }

    fn process_char_delta(&mut self, c: char) -> Option<EngineDelta> {
        self.process_char(c)
            .map(|items| EngineDelta::from_output_items(&items))
    }

    fn process_separator_delta(&mut self, sep: char) -> Option<EngineDelta> {
        self.process_separator(sep)
            .map(|items| EngineDelta::from_output_items(&items))
    }

    fn process_backspace_delta(&mut self) -> Option<EngineDelta> {
        self.process_backspace()
            .map(|items| EngineDelta::from_output_items(&items))
    }
}

pub enum ImeEngine {
    Telex(TelexEngine),
    Vni(VniEngine),
}

impl ImeEngine {
    pub fn new(method: InputMethod, tone_style: ToneStyle) -> Self {
        match method {
            InputMethod::Telex => Self::Telex(TelexEngine::new(tone_style)),
            InputMethod::Vni => Self::Vni(VniEngine::new(tone_style)),
        }
    }

    #[allow(dead_code)]
    pub fn input_method(&self) -> InputMethod {
        match self {
            Self::Telex(_) => InputMethod::Telex,
            Self::Vni(_) => InputMethod::Vni,
        }
    }

    pub fn set_auto_restore_non_vn(&mut self, enabled: bool) {
        match self {
            Self::Telex(e) => e.set_auto_restore_non_vn(enabled),
            Self::Vni(e) => e.set_auto_restore_non_vn(enabled),
        }
    }

    #[allow(dead_code)]
    pub fn set_tone_style(&mut self, tone_style: ToneStyle) {
        match self {
            Self::Telex(e) => e.set_tone_style(tone_style),
            Self::Vni(e) => e.set_tone_style(tone_style),
        }
    }

    #[allow(dead_code)]
    pub fn history_len(&self) -> usize {
        match self {
            Self::Telex(e) => e.history_len(),
            Self::Vni(e) => e.history_len(),
        }
    }
}

impl InputEngine for ImeEngine {
    fn process_char(&mut self, c: char) -> Option<Vec<OutputItem>> {
        match self {
            Self::Telex(e) => e.process_char(c),
            Self::Vni(e) => e.process_char(c),
        }
    }

    fn process_separator(&mut self, sep: char) -> Option<Vec<OutputItem>> {
        match self {
            Self::Telex(e) => e.process_separator(sep),
            Self::Vni(e) => e.process_separator(sep),
        }
    }

    fn process_backspace(&mut self) -> Option<Vec<OutputItem>> {
        match self {
            Self::Telex(e) => e.process_backspace(),
            Self::Vni(e) => e.process_backspace(),
        }
    }

    fn clear_all(&mut self) {
        match self {
            Self::Telex(e) => e.clear_all(),
            Self::Vni(e) => e.clear_all(),
        }
    }

    fn current_word(&self) -> &str {
        match self {
            Self::Telex(e) => e.current_word(),
            Self::Vni(e) => e.current_word(),
        }
    }
}

/// Minimal LCP diff from `old_word` to `new_word`.
pub fn diff_words_to_output(old_word: &str, new_word: &str) -> Vec<OutputItem> {
    let old_chars: Vec<char> = old_word.chars().collect();
    let new_chars: Vec<char> = new_word.chars().collect();

    let lcp_len = old_chars
        .iter()
        .zip(new_chars.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let backspaces = old_chars.len() - lcp_len;
    let tail = &new_chars[lcp_len..];

    let mut batch = Vec::with_capacity(backspaces + tail.len());
    for _ in 0..backspaces {
        batch.push(OutputItem::Backspace);
    }
    for &ch in tail {
        if lookup_vn_char(ch).is_some() {
            batch.push(OutputItem::VietnameseChar(ch));
        } else {
            batch.push(OutputItem::AsciiChar(ch));
        }
    }
    batch
}
