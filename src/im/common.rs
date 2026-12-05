//! Transport-agnostic Input Method session layer shared by Wayland IM v2 and IBus adapters.
//!
//! Wraps [`ImeEngine`] directly so every native IM backend inherits 100% of the Telex, VNI,
//! Vietnamese phonology, 2-stage soft-invalid (`thần+m -> BS -> thần`), and auto-unlock
//! (`gioii -> BS -> r -> giỏi`) logic as a single source of truth.

use crate::config::{AppConfig, InputMethod, ToggleHotkey, ToneStyle};
use crate::engine::{ImeEngine, InputEngine};

/// Standard X11 / XKB keysym constants used by Wayland IM v2 and IBus.
#[allow(dead_code)]
pub mod keysym {
    pub const SPACE: u32 = 0x0020;
    pub const BACKSPACE: u32 = 0xFF08;
    pub const TAB: u32 = 0xFF09;
    pub const RETURN: u32 = 0xFF0D;
    pub const ESCAPE: u32 = 0xFF1B;
    pub const DELETE: u32 = 0xFFFF;

    pub const HOME: u32 = 0xFF50;
    pub const LEFT: u32 = 0xFF51;
    pub const UP: u32 = 0xFF52;
    pub const RIGHT: u32 = 0xFF53;
    pub const DOWN: u32 = 0xFF54;
    pub const PAGE_UP: u32 = 0xFF55;
    pub const PAGE_DOWN: u32 = 0xFF56;
    pub const END: u32 = 0xFF57;
    pub const INSERT: u32 = 0xFF63;

    pub const ISO_LEFT_TAB: u32 = 0xFE20;
    pub const ISO_LEVEL3_SHIFT: u32 = 0xFE03;
    pub const ISO_LEVEL5_SHIFT: u32 = 0xFE11;

    pub const KP_SPACE: u32 = 0xFF80;
    pub const KP_TAB: u32 = 0xFF89;
    pub const KP_ENTER: u32 = 0xFF8D;
    pub const KP_HOME: u32 = 0xFF95;
    pub const KP_DELETE: u32 = 0xFF9F;
    pub const KP_MULTIPLY: u32 = 0xFFAA;
    pub const KP_ADD: u32 = 0xFFAB;
    pub const KP_SEPARATOR: u32 = 0xFFAC;
    pub const KP_SUBTRACT: u32 = 0xFFAD;
    pub const KP_DECIMAL: u32 = 0xFFAE;
    pub const KP_DIVIDE: u32 = 0xFFAF;
    pub const KP_0: u32 = 0xFFB0;
    pub const KP_9: u32 = 0xFFB9;

    pub const SHIFT_L: u32 = 0xFFE1;
    pub const HYPER_R: u32 = 0xFFEE;
}

/// Standard X11 / XKB / IBus modifier state bitmasks.
#[allow(dead_code)]
pub mod mod_mask {
    pub const SHIFT: u32 = 1 << 0;
    pub const LOCK: u32 = 1 << 1;
    pub const CONTROL: u32 = 1 << 2;
    pub const MOD1_ALT: u32 = 1 << 3;
    pub const MOD4_SUPER: u32 = 1 << 6;
    pub const IBUS_SUPER: u32 = 1 << 26;
    pub const IBUS_HYPER: u32 = 1 << 27;
    pub const IBUS_META: u32 = 1 << 28;
    pub const IBUS_RELEASE: u32 = 1 << 30;
}

/// Normalized modifier flags for [`ImEngineSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImModifiers {
    pub shift: bool,
    pub caps_lock: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl ImModifiers {
    /// Decode modifier flags from an X11 / XKB / IBus `state` bitmask.
    pub fn from_x11_state(state: u32) -> Self {
        Self {
            shift: (state & mod_mask::SHIFT) != 0,
            caps_lock: (state & mod_mask::LOCK) != 0,
            ctrl: (state & mod_mask::CONTROL) != 0,
            alt: (state & mod_mask::MOD1_ALT) != 0,
            super_key: (state
                & (mod_mask::MOD4_SUPER
                    | mod_mask::IBUS_SUPER
                    | mod_mask::IBUS_HYPER
                    | mod_mask::IBUS_META))
                != 0,
        }
    }

    /// True if any shortcut modifier (Ctrl, Alt, or Super/Meta) is held.
    pub fn any_shortcut(&self) -> bool {
        self.ctrl || self.alt || self.super_key
    }
}

/// How [`ImEngineSession`] delivers edits to the host IM protocol.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImCommitMode {
    /// Compose inside the active preedit string and commit completed words on separators.
    /// Universally supported across Wayland `zwp_text_input_v3` and IBus clients.
    #[default]
    Preedit,
    /// Commit immediately without preedit and rewrite prior characters in place using
    /// `DeleteSurroundingAndCommit`. Requires client surrounding-text support.
    DirectSurrounding,
}

/// Transport-agnostic action returned by [`ImEngineSession::process_keysym`].
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImKeyOutcome {
    /// Do not consume the key; forward it unchanged to the application.
    PassThrough,
    /// Consume the key and replace the active preedit string (empty string hides preedit).
    UpdatePreedit(String),
    /// Consume the key, clear any preedit, and commit the UTF-8 string.
    Commit(String),
    /// Clear any preedit, commit the UTF-8 string, AND forward the key itself (e.g. Enter/Tab/Esc/shortcut).
    CommitAndPassThrough(String),
    /// Delete `delete_chars` Unicode scalar values before the cursor and commit `commit` (consuming the key).
    DeleteSurroundingAndCommit { delete_chars: usize, commit: String },
    /// Delete `delete_chars` Unicode scalar values before the cursor, commit `commit`, AND forward the key.
    DeleteSurroundingAndPassThrough { delete_chars: usize, commit: String },
}

/// Returns `true` if `keysym` is a standalone modifier key (Shift, Ctrl, Alt, Super, CapsLock, etc.).
pub fn is_modifier_keysym(keysym: u32) -> bool {
    (keysym::SHIFT_L..=keysym::HYPER_R).contains(&keysym)
        || matches!(
            keysym,
            keysym::ISO_LEVEL3_SHIFT | keysym::ISO_LEVEL5_SHIFT
        )
}

/// Returns `true` if `keysym` is a cursor-navigation or escape key that breaks word context.
pub fn is_context_reset_keysym(keysym: u32) -> bool {
    matches!(
        keysym,
        keysym::ESCAPE
            | keysym::DELETE
            | keysym::HOME
            | keysym::LEFT
            | keysym::UP
            | keysym::RIGHT
            | keysym::DOWN
            | keysym::PAGE_UP
            | keysym::PAGE_DOWN
            | keysym::END
            | keysym::INSERT
    ) || (keysym::KP_HOME..=keysym::KP_DELETE).contains(&keysym)
}

/// Decode a printable ASCII X11 keysym (`0x0020..=0x007E`) to `char`.
pub fn keysym_to_ascii(keysym: u32) -> Option<char> {
    if (0x0020..=0x007E).contains(&keysym) {
        char::from_u32(keysym)
    } else {
        None
    }
}

/// Decode a keypad printable digit/operator keysym to its ASCII equivalent.
pub fn keypad_keysym_to_ascii(keysym: u32) -> Option<char> {
    match keysym {
        keysym::KP_MULTIPLY => Some('*'),
        keysym::KP_ADD => Some('+'),
        keysym::KP_SEPARATOR => Some(','),
        keysym::KP_SUBTRACT => Some('-'),
        keysym::KP_DECIMAL => Some('.'),
        keysym::KP_DIVIDE => Some('/'),
        keysym::KP_0..=keysym::KP_9 => char::from_u32(('0' as u32) + (keysym - keysym::KP_0)),
        _ => None,
    }
}

/// Check if `(keysym, mods)` matches the configured IME toggle hotkey.
#[allow(dead_code)]
pub fn matches_toggle_hotkey(hotkey: ToggleHotkey, keysym: u32, mods: ImModifiers) -> bool {
    if keysym != keysym::SPACE {
        return false;
    }
    match hotkey {
        ToggleHotkey::None => false,
        ToggleHotkey::CtrlSpace => mods.ctrl && !mods.alt && !mods.super_key,
        ToggleHotkey::SuperSpace => mods.super_key && !mods.ctrl && !mods.alt,
    }
}

/// Transport-agnostic Vietnamese IME session shared across native IM adapters.
pub struct ImEngineSession {
    engine: ImeEngine,
    input_method: InputMethod,
    commit_mode: ImCommitMode,
    enabled: bool,
    preedit: String,
}

#[allow(dead_code)]
impl ImEngineSession {
    pub fn new(input_method: InputMethod, tone_style: ToneStyle) -> Self {
        Self {
            engine: ImeEngine::new(input_method, tone_style),
            input_method,
            commit_mode: ImCommitMode::Preedit,
            enabled: true,
            preedit: String::new(),
        }
    }

    pub fn from_config(config: &AppConfig) -> Self {
        let mut session = Self::new(config.general.input_method, config.general.tone_style);
        session.set_auto_restore_non_vn(config.general.auto_restore_non_vn);
        session.enabled = config.general.enabled_on_start;
        session
    }

    pub fn with_auto_restore_non_vn(mut self, enabled: bool) -> Self {
        self.set_auto_restore_non_vn(enabled);
        self
    }

    pub fn with_commit_mode(mut self, mode: ImCommitMode) -> Self {
        self.set_commit_mode(mode);
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn set_auto_restore_non_vn(&mut self, enabled: bool) {
        self.engine.set_auto_restore_non_vn(enabled);
    }

    pub fn set_tone_style(&mut self, tone_style: ToneStyle) {
        self.engine.set_tone_style(tone_style);
        if self.commit_mode == ImCommitMode::Preedit && !self.preedit.is_empty() {
            self.preedit = self.engine.current_word().to_string();
        }
    }

    pub fn set_commit_mode(&mut self, mode: ImCommitMode) {
        if self.commit_mode != mode {
            self.commit_mode = mode;
            self.reset();
        }
    }

    pub fn commit_mode(&self) -> ImCommitMode {
        self.commit_mode
    }

    pub fn input_method(&self) -> InputMethod {
        self.input_method
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enable or disable the session. When disabling while preedit is non-empty,
    /// returns the finalized preedit text so the caller can commit it cleanly.
    pub fn set_enabled(&mut self, enabled: bool) -> Option<String> {
        if self.enabled == enabled {
            return None;
        }
        self.enabled = enabled;
        if !enabled {
            self.commit_and_reset()
        } else {
            self.reset();
            None
        }
    }

    /// Toggle enabled state, returning `(new_enabled, optional_preedit_to_commit)`.
    pub fn toggle_enabled(&mut self) -> (bool, Option<String>) {
        let next = !self.enabled;
        let flushed = self.set_enabled(next);
        (next, flushed)
    }

    /// Current active preedit string (empty in `DirectSurrounding` mode or when idle).
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    /// Current syllable tracked by the underlying Telex/VNI engine.
    pub fn current_word(&self) -> &str {
        self.engine.current_word()
    }

    /// Discard active preedit and clear all engine state (e.g. on Wayland `deactivate` / focus change).
    pub fn reset(&mut self) {
        self.engine.clear_all();
        self.preedit.clear();
    }

    /// Finalize (including pending non-VN auto-restore) and return any active preedit, then reset.
    pub fn commit_and_reset(&mut self) -> Option<String> {
        if self.commit_mode == ImCommitMode::Preedit && !self.preedit.is_empty() {
            let committed = self.finalize_preedit_with('\n');
            if !committed.is_empty() {
                return Some(committed);
            }
        }
        self.reset();
        None
    }

    /// Convenience wrapper accepting a raw X11 / IBus modifier `state` bitmask.
    pub fn process_x11_key(&mut self, keysym: u32, state: u32) -> ImKeyOutcome {
        if (state & mod_mask::IBUS_RELEASE) != 0 {
            return ImKeyOutcome::PassThrough;
        }
        self.process_keysym(keysym, ImModifiers::from_x11_state(state))
    }

    /// Process a key press (already resolved to an X11 keysym + normalized modifiers).
    pub fn process_keysym(&mut self, keysym: u32, mods: ImModifiers) -> ImKeyOutcome {
        // 1. Standalone modifier presses never disturb preedit or active syllable.
        if is_modifier_keysym(keysym) {
            return ImKeyOutcome::PassThrough;
        }

        // 2. Disabled IME passes everything through untouched.
        if !self.enabled {
            return ImKeyOutcome::PassThrough;
        }

        // 3. Shortcut modifiers (Ctrl/Alt/Super) commit any pending preedit and pass through.
        if mods.any_shortcut() {
            return self.commit_preedit_and_passthrough();
        }

        // 4. Navigation / Escape keys break word context.
        if is_context_reset_keysym(keysym) {
            return self.commit_preedit_and_passthrough();
        }

        // 5. Return / Tab: always forwarded as physical/virtual keys so forms/terminals work.
        if matches!(
            keysym,
            keysym::RETURN
                | keysym::KP_ENTER
                | keysym::TAB
                | keysym::ISO_LEFT_TAB
                | keysym::KP_TAB
        ) {
            let sep = if matches!(keysym, keysym::TAB | keysym::ISO_LEFT_TAB | keysym::KP_TAB) {
                '\t'
            } else {
                '\n'
            };
            return self.handle_control_separator(sep);
        }

        // 6. Backspace
        if keysym == keysym::BACKSPACE {
            return self.handle_backspace();
        }

        // 7. Space
        if matches!(keysym, keysym::SPACE | keysym::KP_SPACE) {
            return self.handle_printable_separator(' ');
        }

        // 8. Printable ASCII letters & digits/punctuation
        if let Some(ch) = keysym_to_ascii(keysym) {
            let is_ime_char = ch.is_ascii_alphabetic()
                || (self.input_method == InputMethod::Vni && ch.is_ascii_digit());
            if is_ime_char {
                return self.handle_ime_char(ch);
            }
            return self.handle_printable_separator(ch);
        }

        // 9. Keypad digits & operators act as word terminators (never VNI tone keys).
        if let Some(ch) = keypad_keysym_to_ascii(keysym) {
            return self.handle_printable_separator(ch);
        }

        // 10. Other keys (F1..F12, media keys, non-ASCII keysyms): flush preedit & pass through.
        self.commit_preedit_and_passthrough()
    }

    fn finalize_preedit_with(&mut self, sep: char) -> String {
        if let Some(delta) = self.engine.process_separator_delta(sep) {
            delta.apply_to(&mut self.preedit);
        }
        // In preedit mode, committed text is no longer in the preedit buffer, so clear
        // history to avoid desync if the user later presses Backspace on empty preedit.
        self.engine.clear_all();
        std::mem::take(&mut self.preedit)
    }

    fn commit_preedit_and_passthrough(&mut self) -> ImKeyOutcome {
        if self.commit_mode == ImCommitMode::Preedit && !self.preedit.is_empty() {
            let committed = self.finalize_preedit_with('\n');
            if !committed.is_empty() {
                return ImKeyOutcome::CommitAndPassThrough(committed);
            }
        }
        self.engine.clear_all();
        self.preedit.clear();
        ImKeyOutcome::PassThrough
    }

    fn handle_control_separator(&mut self, sep: char) -> ImKeyOutcome {
        match self.commit_mode {
            ImCommitMode::Preedit => {
                if self.preedit.is_empty() {
                    self.engine.clear_all();
                    ImKeyOutcome::PassThrough
                } else {
                    let committed = self.finalize_preedit_with(sep);
                    ImKeyOutcome::CommitAndPassThrough(committed)
                }
            }
            ImCommitMode::DirectSurrounding => {
                if let Some(delta) = self.engine.process_separator_delta(sep) {
                    if !delta.is_empty() {
                        return ImKeyOutcome::DeleteSurroundingAndPassThrough {
                            delete_chars: delta.backspaces,
                            commit: delta.text,
                        };
                    }
                }
                ImKeyOutcome::PassThrough
            }
        }
    }

    fn handle_printable_separator(&mut self, sep: char) -> ImKeyOutcome {
        match self.commit_mode {
            ImCommitMode::Preedit => {
                if self.preedit.is_empty() {
                    self.engine.clear_all();
                    ImKeyOutcome::PassThrough
                } else {
                    let mut committed = self.finalize_preedit_with(sep);
                    committed.push(sep);
                    ImKeyOutcome::Commit(committed)
                }
            }
            ImCommitMode::DirectSurrounding => {
                if let Some(delta) = self.engine.process_separator_delta(sep) {
                    if !delta.is_empty() {
                        let mut commit = delta.text;
                        commit.push(sep);
                        return ImKeyOutcome::DeleteSurroundingAndCommit {
                            delete_chars: delta.backspaces,
                            commit,
                        };
                    }
                }
                ImKeyOutcome::PassThrough
            }
        }
    }

    fn handle_backspace(&mut self) -> ImKeyOutcome {
        match self.commit_mode {
            ImCommitMode::Preedit => {
                if self.preedit.is_empty() {
                    self.engine.clear_all();
                    return ImKeyOutcome::PassThrough;
                }
                if let Some(delta) = self.engine.process_backspace_delta() {
                    delta.apply_to(&mut self.preedit);
                } else {
                    self.preedit.pop();
                }
                debug_assert_eq!(self.preedit, self.engine.current_word());
                ImKeyOutcome::UpdatePreedit(self.preedit.clone())
            }
            ImCommitMode::DirectSurrounding => {
                if let Some(delta) = self.engine.process_backspace_delta() {
                    if !delta.is_empty() {
                        return ImKeyOutcome::DeleteSurroundingAndCommit {
                            delete_chars: delta.backspaces,
                            commit: delta.text,
                        };
                    }
                }
                ImKeyOutcome::PassThrough
            }
        }
    }

    fn handle_ime_char(&mut self, ch: char) -> ImKeyOutcome {
        match self.commit_mode {
            ImCommitMode::Preedit => match self.engine.process_char_delta(ch) {
                Some(delta) => {
                    delta.apply_to(&mut self.preedit);
                    if self.engine.has_active_word() {
                        ImKeyOutcome::UpdatePreedit(self.preedit.clone())
                    } else {
                        // Engine finished and cleared the word (e.g. VNI double-digit undo `toan11`).
                        let committed = std::mem::take(&mut self.preedit);
                        self.engine.clear_all();
                        ImKeyOutcome::Commit(committed)
                    }
                }
                None => {
                    // Engine did not consume into an active word (e.g. VNI digit `NoMatch`).
                    if !self.preedit.is_empty() {
                        let mut committed = std::mem::take(&mut self.preedit);
                        committed.push(ch);
                        self.engine.clear_all();
                        ImKeyOutcome::Commit(committed)
                    } else {
                        ImKeyOutcome::PassThrough
                    }
                }
            },
            ImCommitMode::DirectSurrounding => match self.engine.process_char_delta(ch) {
                Some(delta) if delta.backspaces > 0 => ImKeyOutcome::DeleteSurroundingAndCommit {
                    delete_chars: delta.backspaces,
                    commit: delta.text,
                },
                Some(delta) if !delta.text.is_empty() => ImKeyOutcome::Commit(delta.text),
                _ => ImKeyOutcome::PassThrough,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Virtual document simulating how a Wayland IM v2 or IBus client renders `ImKeyOutcome`.
    #[derive(Default)]
    struct MockClient {
        committed: String,
        preedit: String,
        passthrough_keys: Vec<u32>,
    }

    impl MockClient {
        fn full_text(&self) -> String {
            format!("{}{}", self.committed, self.preedit)
        }

        fn apply(&mut self, keysym: u32, outcome: ImKeyOutcome) {
            match outcome {
                ImKeyOutcome::PassThrough => {
                    self.apply_passthrough_key(keysym);
                }
                ImKeyOutcome::UpdatePreedit(p) => {
                    self.preedit = p;
                }
                ImKeyOutcome::Commit(text) => {
                    self.preedit.clear();
                    self.committed.push_str(&text);
                }
                ImKeyOutcome::CommitAndPassThrough(text) => {
                    self.preedit.clear();
                    self.committed.push_str(&text);
                    self.apply_passthrough_key(keysym);
                }
                ImKeyOutcome::DeleteSurroundingAndCommit {
                    delete_chars,
                    commit,
                } => {
                    self.preedit.clear();
                    for _ in 0..delete_chars {
                        self.committed.pop();
                    }
                    self.committed.push_str(&commit);
                }
                ImKeyOutcome::DeleteSurroundingAndPassThrough {
                    delete_chars,
                    commit,
                } => {
                    self.preedit.clear();
                    for _ in 0..delete_chars {
                        self.committed.pop();
                    }
                    self.committed.push_str(&commit);
                    self.apply_passthrough_key(keysym);
                }
            }
        }

        fn apply_passthrough_key(&mut self, keysym: u32) {
            self.passthrough_keys.push(keysym);
            match keysym {
                keysym::BACKSPACE => {
                    self.committed.pop();
                }
                keysym::RETURN | keysym::KP_ENTER => self.committed.push('\n'),
                keysym::TAB | keysym::KP_TAB => self.committed.push('\t'),
                keysym::SPACE | keysym::KP_SPACE => self.committed.push(' '),
                other => {
                    if let Some(ch) = keysym_to_ascii(other) {
                        self.committed.push(ch);
                    } else if let Some(ch) = keypad_keysym_to_ascii(other) {
                        self.committed.push(ch);
                    }
                }
            }
        }
    }

    fn type_ascii(session: &mut ImEngineSession, client: &mut MockClient, text: &str) {
        for ch in text.chars() {
            let sym = ch as u32;
            let outcome = session.process_keysym(sym, ImModifiers::default());
            client.apply(sym, outcome);
        }
    }

    #[test]
    fn telex_preedit_vietnamese_and_punctuation() {
        let mut session = ImEngineSession::new(InputMethod::Telex, ToneStyle::New);
        let mut client = MockClient::default();

        type_ascii(&mut session, &mut client, "toans");
        assert_eq!(client.preedit, "toán");
        assert_eq!(client.committed, "");

        let out = session.process_keysym(keysym::SPACE, ImModifiers::default());
        assert_eq!(out, ImKeyOutcome::Commit("toán ".to_string()));
        client.apply(keysym::SPACE, out);

        // Modifier key press mid-word (Shift_L) must NOT break uppercase Vietnamese composition
        assert_eq!(
            session.process_keysym(keysym::SHIFT_L, ImModifiers { shift: true, ..Default::default() }),
            ImKeyOutcome::PassThrough
        );
        type_ascii(&mut session, &mut client, "Vieetj.");
        assert_eq!(client.preedit, "");
        assert_eq!(client.committed, "toán Việt.");
    }

    #[test]
    fn vni_preedit_vietnamese_undo_and_keypad_digits() {
        let mut session = ImEngineSession::new(InputMethod::Vni, ToneStyle::New);
        let mut client = MockClient::default();

        type_ascii(&mut session, &mut client, "vie65t ");
        assert_eq!(client.committed, "việt ");
        assert_eq!(client.preedit, "");

        // Double-digit VNI explicit undo (`toan11` -> `toan1`)
        type_ascii(&mut session, &mut client, "toan1");
        assert_eq!(client.preedit, "toán");
        let undo_out = session.process_keysym('1' as u32, ImModifiers::default());
        assert_eq!(undo_out, ImKeyOutcome::Commit("toan1".to_string()));
        client.apply('1' as u32, undo_out);
        assert_eq!(client.committed, "việt toan1");
        assert_eq!(client.preedit, "");

        // Keypad digit KP_1 must act as word terminator, NOT VNI tone 1
        type_ascii(&mut session, &mut client, " toan");
        assert_eq!(client.preedit, "toan");
        let kp1 = session.process_keysym(keysym::KP_0 + 1, ImModifiers::default());
        assert_eq!(kp1, ImKeyOutcome::Commit("toan1".to_string()));
        client.apply(keysym::KP_0 + 1, kp1);
        assert_eq!(client.committed, "việt toan1 toan1");
    }

    #[test]
    fn english_auto_restore_on_space_enter_and_punctuation() {
        let mut session = ImEngineSession::new(InputMethod::Telex, ToneStyle::New);
        let mut client = MockClient::default();

        type_ascii(&mut session, &mut client, "port");
        assert_eq!(client.preedit, "pỏt");
        let out = session.process_keysym(keysym::SPACE, ImModifiers::default());
        assert_eq!(out, ImKeyOutcome::Commit("port ".to_string()));
        client.apply(keysym::SPACE, out);

        type_ascii(&mut session, &mut client, "port");
        let enter_out = session.process_keysym(keysym::RETURN, ImModifiers::default());
        assert_eq!(enter_out, ImKeyOutcome::CommitAndPassThrough("port".to_string()));
        client.apply(keysym::RETURN, enter_out);

        assert_eq!(client.committed, "port port\n");
    }

    #[test]
    fn two_stage_soft_invalid_than_m_bs_restores_than_in_both_modes() {
        for mode in [ImCommitMode::Preedit, ImCommitMode::DirectSurrounding] {
            let mut session =
                ImEngineSession::new(InputMethod::Telex, ToneStyle::New).with_commit_mode(mode);
            let mut client = MockClient::default();

            type_ascii(&mut session, &mut client, "thaanf");
            assert_eq!(client.full_text(), "thần", "mode={mode:?}");

            // Stage 1 soft-invalid: adding `m` strips diacritics temporarily -> `thanm`
            type_ascii(&mut session, &mut client, "m");
            assert_eq!(client.full_text(), "thanm", "mode={mode:?}");

            // Backspace undoes Stage 1 and restores `thần` with exact diacritics!
            let bs = session.process_keysym(keysym::BACKSPACE, ImModifiers::default());
            client.apply(keysym::BACKSPACE, bs);
            assert_eq!(client.full_text(), "thần", "mode={mode:?}");
        }
    }

    #[test]
    fn gioii_bs_auto_unlock_then_r_produces_gioi_in_both_modes() {
        for mode in [ImCommitMode::Preedit, ImCommitMode::DirectSurrounding] {
            let mut session =
                ImEngineSession::new(InputMethod::Telex, ToneStyle::New).with_commit_mode(mode);
            let mut client = MockClient::default();

            type_ascii(&mut session, &mut client, "gioii");
            assert_eq!(client.full_text(), "gioii", "mode={mode:?}");

            let bs = session.process_keysym(keysym::BACKSPACE, ImModifiers::default());
            client.apply(keysym::BACKSPACE, bs);
            assert_eq!(client.full_text(), "gioi", "mode={mode:?}");

            type_ascii(&mut session, &mut client, "r");
            assert_eq!(client.full_text(), "giỏi", "mode={mode:?}");
        }
    }

    #[test]
    fn direct_surrounding_mode_supports_history_reopen_on_backspace() {
        let mut session = ImEngineSession::new(InputMethod::Telex, ToneStyle::New)
            .with_commit_mode(ImCommitMode::DirectSurrounding);
        let mut client = MockClient::default();

        type_ascii(&mut session, &mut client, "toans ");
        assert_eq!(client.committed, "toán ");

        // Backspace deletes space and reopens "toán" in engine history
        let bs = session.process_keysym(keysym::BACKSPACE, ImModifiers::default());
        assert_eq!(bs, ImKeyOutcome::PassThrough);
        client.apply(keysym::BACKSPACE, bs);
        assert_eq!(client.committed, "toán");

        // Typing 'f' replaces acute with grave -> "toàn"
        let f_out = session.process_keysym('f' as u32, ImModifiers::default());
        assert_eq!(
            f_out,
            ImKeyOutcome::DeleteSurroundingAndCommit {
                delete_chars: 2,
                commit: "àn".to_string(),
            }
        );
        client.apply('f' as u32, f_out);
        assert_eq!(client.committed, "toàn");
    }

    #[test]
    fn preedit_backspace_when_empty_passes_through_without_desync() {
        let mut session = ImEngineSession::new(InputMethod::Telex, ToneStyle::New);
        let mut client = MockClient::default();

        type_ascii(&mut session, &mut client, "toans ");
        assert_eq!(client.committed, "toán ");
        assert_eq!(client.preedit, "");

        let bs = session.process_keysym(keysym::BACKSPACE, ImModifiers::default());
        assert_eq!(bs, ImKeyOutcome::PassThrough);
        client.apply(keysym::BACKSPACE, bs);
        assert_eq!(client.committed, "toán");

        // Typing 'a' starts a fresh preedit instead of corrupting committed "toán"
        type_ascii(&mut session, &mut client, "a");
        assert_eq!(client.preedit, "a");
        assert_eq!(client.full_text(), "toána");
    }

    #[test]
    fn ctrl_alt_super_shortcuts_and_release_mask_passthrough() {
        let mut session = ImEngineSession::new(InputMethod::Telex, ToneStyle::New);
        let mut client = MockClient::default();

        // Empty preedit + Ctrl+C -> PassThrough
        let ctrl_c = session.process_x11_key('c' as u32, mod_mask::CONTROL);
        assert_eq!(ctrl_c, ImKeyOutcome::PassThrough);

        // Alt+Tab -> PassThrough
        let alt_tab = session.process_x11_key(keysym::TAB, mod_mask::MOD1_ALT);
        assert_eq!(alt_tab, ImKeyOutcome::PassThrough);

        // Super+L (both XKB Mod4 and IBus Super mask) -> PassThrough
        assert_eq!(
            session.process_x11_key('l' as u32, mod_mask::MOD4_SUPER),
            ImKeyOutcome::PassThrough
        );
        assert_eq!(
            session.process_x11_key('l' as u32, mod_mask::IBUS_SUPER),
            ImKeyOutcome::PassThrough
        );

        // Active preedit + Ctrl+A commits preedit and passes Ctrl+A through
        type_ascii(&mut session, &mut client, "toans");
        assert_eq!(client.preedit, "toán");
        let ctrl_a = session.process_x11_key('a' as u32, mod_mask::CONTROL);
        assert_eq!(ctrl_a, ImKeyOutcome::CommitAndPassThrough("toán".to_string()));
        assert_eq!(session.preedit(), "");
        assert_eq!(session.current_word(), "");

        // IBus release mask is always ignored (PassThrough)
        assert_eq!(
            session.process_x11_key('a' as u32, mod_mask::IBUS_RELEASE),
            ImKeyOutcome::PassThrough
        );
    }

    #[test]
    fn focus_reset_and_disable_toggle() {
        let mut session = ImEngineSession::new(InputMethod::Telex, ToneStyle::New);
        let mut client = MockClient::default();

        type_ascii(&mut session, &mut client, "vieetj");
        assert_eq!(session.preedit(), "việt");

        // Hard reset (Wayland deactivate) discards preedit & engine state
        session.reset();
        assert_eq!(session.preedit(), "");
        assert_eq!(session.current_word(), "");

        // commit_and_reset flushes finalized word (including auto-restore)
        type_ascii(&mut session, &mut client, "port");
        assert_eq!(session.preedit(), "pỏt");
        assert_eq!(session.commit_and_reset(), Some("port".to_string()));
        assert_eq!(session.preedit(), "");

        // Disabling mid-word flushes preedit and passes subsequent keys through
        type_ascii(&mut session, &mut client, "toans");
        let (enabled, flushed) = session.toggle_enabled();
        assert!(!enabled);
        assert_eq!(flushed, Some("toán".to_string()));
        assert_eq!(
            session.process_keysym('a' as u32, ImModifiers::default()),
            ImKeyOutcome::PassThrough
        );
    }
}
