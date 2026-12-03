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

pub trait InputEngine: Send {
    fn process_char(&mut self, c: char) -> Option<Vec<OutputItem>>;
    fn process_separator(&mut self, sep: char) -> Option<Vec<OutputItem>>;
    fn process_backspace(&mut self) -> Option<Vec<OutputItem>>;
    fn clear_all(&mut self);
    #[allow(dead_code)]
    fn current_word(&self) -> &str;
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
