#![cfg_attr(not(feature = "ibus"), allow(dead_code))]

use crate::config::{AppConfig, InputMethod, ToneStyle};
use crate::engine::{ImeEngine, InputEngine};
use crate::input::emitter::OutputItem;
use anyhow::{anyhow, Context, Result};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
pub const IBUS_SERVICE_NAME: &str = "org.freedesktop.IBus";
#[allow(dead_code)]
pub const IBUS_PATH_IBUS: &str = "/org/freedesktop/IBus";
#[allow(dead_code)]
pub const IBUS_PATH_FACTORY: &str = "/org/freedesktop/IBus/Factory";
#[allow(dead_code)]
pub const IBUS_PATH_ENGINE_PREFIX: &str = "/org/freedesktop/IBus/Engine";
#[allow(dead_code)]
pub const IBUS_COMPONENT_NAME: &str = "org.freedesktop.IBus.ViUinputIme";
#[allow(dead_code)]
pub const IBUS_ENGINE_NAME: &str = "vi-uinput-ime";

// IBusModifierType (from <ibus-1.0/ibustypes.h>)
#[allow(dead_code)]
pub const IBUS_SHIFT_MASK: u32 = 1 << 0;
#[allow(dead_code)]
pub const IBUS_LOCK_MASK: u32 = 1 << 1;
pub const IBUS_CONTROL_MASK: u32 = 1 << 2;
pub const IBUS_MOD1_MASK: u32 = 1 << 3;
pub const IBUS_MOD4_MASK: u32 = 1 << 6;
#[allow(dead_code)]
pub const IBUS_MOD5_MASK: u32 = 1 << 7;
pub const IBUS_SUPER_MASK: u32 = 1 << 26;
pub const IBUS_HYPER_MASK: u32 = 1 << 27;
pub const IBUS_META_MASK: u32 = 1 << 28;
pub const IBUS_RELEASE_MASK: u32 = 1 << 30;

/// Modifier bits indicating a shortcut chord (Ctrl/Alt/Super/Hyper/Meta) that must pass through.
pub const IBUS_SHORTCUT_MASK: u32 = IBUS_CONTROL_MASK
    | IBUS_MOD1_MASK
    | IBUS_MOD4_MASK
    | IBUS_SUPER_MASK
    | IBUS_HYPER_MASK
    | IBUS_META_MASK;

// IBusCapabilite (from <ibus-1.0/ibustypes.h>)
pub const IBUS_CAP_PREEDIT_TEXT: u32 = 1 << 0;
pub const IBUS_CAP_FOCUS: u32 = 1 << 3;
pub const IBUS_CAP_SURROUNDING_TEXT: u32 = 1 << 5;

// IBusInputPurpose (from <ibus-1.0/ibustypes.h>)
pub const IBUS_INPUT_PURPOSE_PASSWORD: u32 = 8;
pub const IBUS_INPUT_PURPOSE_PIN: u32 = 9;

// IBusPreeditFocusMode (from <ibus-1.0/ibustypes.h>)
pub const IBUS_ENGINE_PREEDIT_CLEAR: u32 = 0;
#[allow(dead_code)]
pub const IBUS_ENGINE_PREEDIT_COMMIT: u32 = 1;

// IBusAttrType & IBusAttrUnderline (from <ibus-1.0/ibusattribute.h>)
#[allow(dead_code)]
pub const IBUS_ATTR_TYPE_UNDERLINE: u32 = 1;
#[allow(dead_code)]
pub const IBUS_ATTR_UNDERLINE_SINGLE: u32 = 1;

// Standard X11 / IBus keysyms (from <ibus-1.0/ibuskeysyms.h>)
pub const IBUS_KEY_SPACE: u32 = 0x0020;
pub const IBUS_KEY_BACKSPACE: u32 = 0xff08;
pub const IBUS_KEY_TAB: u32 = 0xff09;
pub const IBUS_KEY_ISO_LEFT_TAB: u32 = 0xfe20;
pub const IBUS_KEY_RETURN: u32 = 0xff0d;
pub const IBUS_KEY_KP_ENTER: u32 = 0xff8d;
pub const IBUS_KEY_ESCAPE: u32 = 0xff1b;
pub const IBUS_KEY_DELETE: u32 = 0xffff;
pub const IBUS_KEY_HOME: u32 = 0xff50;
pub const IBUS_KEY_END: u32 = 0xff57;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IbusKeyKind {
    Modifier,
    Ascii(char),
    Space,
    Backspace,
    Return,
    Tab,
    Escape,
    NavigationReset,
    Other,
}

/// Classify an X11/IBus keysym into an IME-relevant key category.
pub fn classify_keyval(keyval: u32) -> IbusKeyKind {
    match keyval {
        // Standalone modifiers (Shift, Control, CapsLock, Alt, Meta, Super, Hyper, AltGr, NumLock)
        0xffe1..=0xffee | 0xfe01..=0xfe1f | 0xff7e | 0xff7f => IbusKeyKind::Modifier,
        IBUS_KEY_SPACE => IbusKeyKind::Space,
        0x0021..=0x007e => IbusKeyKind::Ascii((keyval as u8) as char),
        IBUS_KEY_BACKSPACE => IbusKeyKind::Backspace,
        IBUS_KEY_RETURN | IBUS_KEY_KP_ENTER => IbusKeyKind::Return,
        IBUS_KEY_TAB | IBUS_KEY_ISO_LEFT_TAB => IbusKeyKind::Tab,
        IBUS_KEY_ESCAPE => IbusKeyKind::Escape,
        IBUS_KEY_HOME..=IBUS_KEY_END | IBUS_KEY_DELETE => IbusKeyKind::NavigationReset,
        _ => IbusKeyKind::Other,
    }
}

fn is_engine_input_char(method: InputMethod, ch: char, has_active_word: bool) -> bool {
    if ch.is_ascii_alphabetic() {
        return true;
    }
    method == InputMethod::Vni && has_active_word && ch.is_ascii_digit()
}

fn apply_output_batch(buf: &mut String, items: &[OutputItem]) {
    for item in items {
        match *item {
            OutputItem::Backspace => {
                buf.pop();
            }
            OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                buf.push(c);
            }
            OutputItem::EmptyChar | OutputItem::SyncCapsLock(_) | OutputItem::PassThrough { .. } => {
            }
        }
    }
}

fn batch_to_surrounding_edit(items: &[OutputItem]) -> (usize, String) {
    let mut backspaces = 0usize;
    let mut text = String::new();
    for item in items {
        match *item {
            OutputItem::Backspace => {
                if text.is_empty() {
                    backspaces += 1;
                } else {
                    text.pop();
                }
            }
            OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                text.push(c);
            }
            OutputItem::EmptyChar | OutputItem::SyncCapsLock(_) | OutputItem::PassThrough { .. } => {
            }
        }
    }
    (backspaces, text)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IbusAction {
    CommitText(String),
    UpdatePreeditText {
        text: String,
        cursor_pos: u32,
        visible: bool,
        mode: u32,
        underline: bool,
    },
    #[allow(dead_code)]
    ShowPreeditText,
    HidePreeditText,
    DeleteSurroundingText {
        offset: i32,
        nchars: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessKeyOutcome {
    pub handled: bool,
    pub actions: Vec<IbusAction>,
}

/// Pure, transport-agnostic IBus Engine state machine backed directly by `src/engine/`.
///
/// Supports both:
/// - **Preedit mode** (default): composes the active syllable in an underlined IBus preedit
///   buffer and commits on space/punctuation/Enter/FocusOut.
/// - **Surrounding-text mode** (opt-in when the client advertises `IBUS_CAP_SURROUNDING_TEXT`
///   and `prefer_surrounding_text` is enabled): commits characters immediately and uses
///   `DeleteSurroundingText` + `CommitText` for diacritic/auto-restore updates.
pub struct IbusEngineState {
    input_method: InputMethod,
    engine: ImeEngine,
    preedit: String,
    preedit_visible: bool,
    enabled: bool,
    focused: bool,
    password_field: bool,
    capabilities: u32,
    prefer_surrounding_text: bool,
    #[allow(dead_code)]
    cursor_location: (i32, i32, i32, i32),
}

impl IbusEngineState {
    pub fn new(input_method: InputMethod, tone_style: ToneStyle, auto_restore_non_vn: bool) -> Self {
        let mut engine = ImeEngine::new(input_method, tone_style);
        engine.set_auto_restore_non_vn(auto_restore_non_vn);
        Self {
            input_method,
            engine,
            preedit: String::new(),
            preedit_visible: false,
            enabled: true,
            focused: true,
            password_field: false,
            capabilities: IBUS_CAP_PREEDIT_TEXT | IBUS_CAP_FOCUS,
            prefer_surrounding_text: false,
            cursor_location: (0, 0, 0, 0),
        }
    }

    #[allow(dead_code)]
    pub fn from_config(config: &AppConfig, prefer_surrounding_text: bool) -> Self {
        Self::new(
            config.general.input_method,
            config.general.tone_style,
            config.general.auto_restore_non_vn,
        )
        .with_prefer_surrounding_text(prefer_surrounding_text)
    }

    pub fn with_prefer_surrounding_text(mut self, prefer: bool) -> Self {
        self.prefer_surrounding_text = prefer;
        self
    }

    pub fn use_surrounding_text(&self) -> bool {
        self.prefer_surrounding_text && (self.capabilities & IBUS_CAP_SURROUNDING_TEXT) != 0
    }

    #[allow(dead_code)]
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    #[allow(dead_code)]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[allow(dead_code)]
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    #[allow(dead_code)]
    pub fn capabilities(&self) -> u32 {
        self.capabilities
    }

    fn emit_hide_preedit(&mut self, actions: &mut Vec<IbusAction>) {
        if self.preedit_visible {
            actions.push(IbusAction::UpdatePreeditText {
                text: String::new(),
                cursor_pos: 0,
                visible: false,
                mode: IBUS_ENGINE_PREEDIT_CLEAR,
                underline: false,
            });
            actions.push(IbusAction::HidePreeditText);
            self.preedit_visible = false;
        }
    }

    fn emit_update_preedit(&mut self, actions: &mut Vec<IbusAction>) {
        let cursor_pos = self.preedit.chars().count() as u32;
        actions.push(IbusAction::UpdatePreeditText {
            text: self.preedit.clone(),
            cursor_pos,
            visible: true,
            mode: IBUS_ENGINE_PREEDIT_CLEAR,
            underline: true,
        });
        if !self.preedit_visible {
            actions.push(IbusAction::ShowPreeditText);
            self.preedit_visible = true;
        }
    }

    fn flush_preedit(&mut self, sep: Option<char>, append_sep: bool) -> Vec<IbusAction> {
        let mut actions = Vec::new();
        if !self.preedit.is_empty() {
            if let Some(s) = sep {
                if let Some(restore) = self.engine.process_separator(s) {
                    apply_output_batch(&mut self.preedit, &restore);
                }
            }
            let mut committed = std::mem::take(&mut self.preedit);
            if append_sep {
                if let Some(s) = sep {
                    committed.push(s);
                }
            }
            self.emit_hide_preedit(&mut actions);
            actions.push(IbusAction::CommitText(committed));
        }
        self.engine.clear_all();
        actions
    }

    pub fn process_key_event(&mut self, keyval: u32, _keycode: u32, state: u32) -> ProcessKeyOutcome {
        // 1. Always ignore key release events.
        if (state & IBUS_RELEASE_MASK) != 0 {
            return ProcessKeyOutcome {
                handled: false,
                actions: Vec::new(),
            };
        }

        // 2. When disabled or inside a password/PIN field, pass everything through untouched.
        if !self.enabled || self.password_field {
            return ProcessKeyOutcome {
                handled: false,
                actions: Vec::new(),
            };
        }

        let kind = classify_keyval(keyval);

        // 3. Standalone modifier press (e.g., Shift mid-word) must NOT disrupt active preedit.
        if kind == IbusKeyKind::Modifier {
            return ProcessKeyOutcome {
                handled: false,
                actions: Vec::new(),
            };
        }

        // 4. Ctrl / Alt / Super / Mod4 / Meta shortcuts always pass through.
        if (state & IBUS_SHORTCUT_MASK) != 0 {
            let actions = self.flush_preedit(Some('\n'), false);
            return ProcessKeyOutcome {
                handled: false,
                actions,
            };
        }

        if self.use_surrounding_text() {
            self.process_key_surrounding(kind)
        } else {
            self.process_key_preedit(kind)
        }
    }

    fn process_key_preedit(&mut self, kind: IbusKeyKind) -> ProcessKeyOutcome {
        match kind {
            IbusKeyKind::Ascii(ch)
                if is_engine_input_char(self.input_method, ch, !self.preedit.is_empty()) =>
            {
                let mut actions = Vec::new();
                match self.engine.process_char(ch) {
                    Some(batch) => {
                        apply_output_batch(&mut self.preedit, &batch);
                        if self.engine.current_word().is_empty() {
                            // Engine finalized/cleared the active syllable (e.g. VNI explicit undo `toan11` -> `toan1`).
                            let committed = std::mem::take(&mut self.preedit);
                            self.emit_hide_preedit(&mut actions);
                            if !committed.is_empty() {
                                actions.push(IbusAction::CommitText(committed));
                            }
                        } else {
                            self.preedit = self.engine.current_word().to_string();
                            self.emit_update_preedit(&mut actions);
                        }
                        ProcessKeyOutcome {
                            handled: true,
                            actions,
                        }
                    }
                    None => {
                        // E.g. VNI digit with no valid transform on an active consonant-only word.
                        if !self.preedit.is_empty() {
                            let mut committed = std::mem::take(&mut self.preedit);
                            committed.push(ch);
                            self.emit_hide_preedit(&mut actions);
                            actions.push(IbusAction::CommitText(committed));
                            ProcessKeyOutcome {
                                handled: true,
                                actions,
                            }
                        } else {
                            ProcessKeyOutcome {
                                handled: false,
                                actions,
                            }
                        }
                    }
                }
            }
            IbusKeyKind::Backspace => {
                if self.preedit.is_empty() {
                    // Never pull already-committed words back into preedit in preedit mode.
                    self.engine.clear_all();
                    return ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    };
                }
                let _ = self.engine.process_backspace();
                let new_word = self.engine.current_word().to_string();
                let mut actions = Vec::new();
                if new_word.is_empty() {
                    self.preedit.clear();
                    self.emit_hide_preedit(&mut actions);
                } else {
                    self.preedit = new_word;
                    self.emit_update_preedit(&mut actions);
                }
                ProcessKeyOutcome {
                    handled: true,
                    actions,
                }
            }
            IbusKeyKind::Space => {
                if self.preedit.is_empty() {
                    self.engine.clear_all();
                    return ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    };
                }
                let actions = self.flush_preedit(Some(' '), true);
                ProcessKeyOutcome {
                    handled: true,
                    actions,
                }
            }
            IbusKeyKind::Ascii(ch) => {
                if self.preedit.is_empty() {
                    self.engine.clear_all();
                    return ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    };
                }
                let actions = self.flush_preedit(Some(ch), true);
                ProcessKeyOutcome {
                    handled: true,
                    actions,
                }
            }
            IbusKeyKind::Return | IbusKeyKind::Tab => {
                let sep = if kind == IbusKeyKind::Tab { '\t' } else { '\n' };
                let actions = self.flush_preedit(Some(sep), false);
                ProcessKeyOutcome {
                    handled: false,
                    actions,
                }
            }
            IbusKeyKind::Escape | IbusKeyKind::NavigationReset | IbusKeyKind::Other => {
                let actions = self.flush_preedit(Some('\n'), false);
                ProcessKeyOutcome {
                    handled: false,
                    actions,
                }
            }
            IbusKeyKind::Modifier => ProcessKeyOutcome {
                handled: false,
                actions: Vec::new(),
            },
        }
    }

    fn process_key_surrounding(&mut self, kind: IbusKeyKind) -> ProcessKeyOutcome {
        let has_active = !self.engine.current_word().is_empty();
        match kind {
            IbusKeyKind::Ascii(ch) if is_engine_input_char(self.input_method, ch, has_active) => {
                if let Some(batch) = self.engine.process_char(ch) {
                    let actions = Self::actions_from_surrounding_batch(&batch, None);
                    ProcessKeyOutcome {
                        handled: true,
                        actions,
                    }
                } else {
                    ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    }
                }
            }
            IbusKeyKind::Backspace => {
                if let Some(batch) = self.engine.process_backspace() {
                    let actions = Self::actions_from_surrounding_batch(&batch, None);
                    ProcessKeyOutcome {
                        handled: true,
                        actions,
                    }
                } else {
                    ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    }
                }
            }
            IbusKeyKind::Space => {
                if let Some(restore) = self.engine.process_separator(' ') {
                    let actions = Self::actions_from_surrounding_batch(&restore, Some(' '));
                    ProcessKeyOutcome {
                        handled: true,
                        actions,
                    }
                } else {
                    ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    }
                }
            }
            IbusKeyKind::Ascii(ch) => {
                if let Some(restore) = self.engine.process_separator(ch) {
                    let actions = Self::actions_from_surrounding_batch(&restore, Some(ch));
                    ProcessKeyOutcome {
                        handled: true,
                        actions,
                    }
                } else {
                    ProcessKeyOutcome {
                        handled: false,
                        actions: Vec::new(),
                    }
                }
            }
            IbusKeyKind::Return | IbusKeyKind::Tab => {
                let sep = if kind == IbusKeyKind::Tab { '\t' } else { '\n' };
                let actions = match self.engine.process_separator(sep) {
                    Some(restore) => Self::actions_from_surrounding_batch(&restore, None),
                    None => Vec::new(),
                };
                ProcessKeyOutcome {
                    handled: false,
                    actions,
                }
            }
            IbusKeyKind::Escape | IbusKeyKind::NavigationReset | IbusKeyKind::Other => {
                self.engine.clear_all();
                ProcessKeyOutcome {
                    handled: false,
                    actions: Vec::new(),
                }
            }
            IbusKeyKind::Modifier => ProcessKeyOutcome {
                handled: false,
                actions: Vec::new(),
            },
        }
    }

    fn actions_from_surrounding_batch(
        batch: &[OutputItem],
        trailing_sep: Option<char>,
    ) -> Vec<IbusAction> {
        let (backspaces, mut text) = batch_to_surrounding_edit(batch);
        if let Some(s) = trailing_sep {
            text.push(s);
        }
        let mut actions = Vec::new();
        if backspaces > 0 {
            actions.push(IbusAction::DeleteSurroundingText {
                offset: -(backspaces as i32),
                nchars: backspaces as u32,
            });
        }
        if !text.is_empty() {
            actions.push(IbusAction::CommitText(text));
        }
        actions
    }

    #[allow(dead_code)]
    pub fn focus_in(&mut self) -> Vec<IbusAction> {
        self.focused = true;
        Vec::new()
    }

    pub fn focus_out(&mut self) -> Vec<IbusAction> {
        self.focused = false;
        self.password_field = false;
        self.flush_preedit(Some(' '), false)
    }

    pub fn set_content_type(&mut self, purpose: u32, _hints: u32) -> Vec<IbusAction> {
        let is_secret = matches!(
            purpose,
            IBUS_INPUT_PURPOSE_PASSWORD | IBUS_INPUT_PURPOSE_PIN
        );
        self.password_field = is_secret;
        if is_secret {
            return self.flush_preedit(None, false);
        }
        Vec::new()
    }

    pub fn reset(&mut self) -> Vec<IbusAction> {
        let mut actions = Vec::new();
        self.preedit.clear();
        self.emit_hide_preedit(&mut actions);
        self.engine.clear_all();
        actions
    }

    #[allow(dead_code)]
    pub fn enable(&mut self) -> Vec<IbusAction> {
        self.enabled = true;
        self.engine.clear_all();
        Vec::new()
    }

    #[allow(dead_code)]
    pub fn disable(&mut self) -> Vec<IbusAction> {
        self.enabled = false;
        self.flush_preedit(Some(' '), false)
    }

    pub fn set_capabilities(&mut self, caps: u32) -> Vec<IbusAction> {
        self.capabilities = caps;
        if self.use_surrounding_text() && !self.preedit.is_empty() {
            return self.flush_preedit(None, false);
        }
        Vec::new()
    }

    #[allow(dead_code)]
    pub fn set_cursor_location(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.cursor_location = (x, y, w, h);
    }
}

/// Parse `IBUS_ADDRESS=...` (and optional `IBUS_DAEMON_PID=...`) from an IBus bus file
/// located under `~/.config/ibus/bus/<machine-id>-<display>`.
#[allow(dead_code)]
pub fn parse_ibus_address_file(content: &str) -> Option<String> {
    parse_ibus_bus_file_info(content).map(|(addr, _)| addr)
}

pub fn parse_ibus_bus_file_info(content: &str) -> Option<(String, Option<u32>)> {
    let mut address: Option<String> = None;
    let mut pid: Option<u32> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        if let Some(rest) = line.strip_prefix("IBUS_ADDRESS=") {
            let unquoted = strip_shell_quotes(rest.trim());
            if is_valid_dbus_address(unquoted) {
                address = Some(unquoted.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("IBUS_DAEMON_PID=") {
            let unquoted = strip_shell_quotes(rest.trim());
            if let Ok(parsed) = unquoted.parse::<u32>() {
                pid = Some(parsed);
            }
        }
    }

    address.map(|addr| (addr, pid))
}

fn strip_shell_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('\'') && s.ends_with('\''))
            || (s.starts_with('"') && s.ends_with('"')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn is_valid_dbus_address(addr: &str) -> bool {
    !addr.is_empty() && addr.contains(':')
}

/// Convert an X11 `DISPLAY` value (e.g. `:0`, `:10.0`, `localhost:10.0`) into the IBus
/// bus filename suffix (`unix-0`, `unix-10`, `localhost-10`).
pub fn display_to_ibus_bus_suffix(display: &str) -> Option<String> {
    let trimmed = display.trim();
    let (raw_host, raw_disp) = trimmed.rsplit_once(':')?;
    let host = if raw_host.is_empty() { "unix" } else { raw_host };
    let disp_num = raw_disp.split('.').next()?.trim();
    if disp_num.is_empty() {
        return None;
    }
    Some(format!("{host}-{disp_num}"))
}

fn read_local_machine_id() -> Option<String> {
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(raw) = fs::read_to_string(path) {
            let id = raw.trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn ibus_bus_dir() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        let p = PathBuf::from(xdg).join("ibus").join("bus");
        if p.is_dir() {
            return Some(p);
        }
    }
    let home = env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config").join("ibus").join("bus"))
}

fn read_ibus_address_from_path(path: &Path) -> Option<(String, Option<u32>)> {
    let raw = fs::read_to_string(path).ok()?;
    parse_ibus_bus_file_info(&raw)
}

/// Discover the private IBus D-Bus socket address:
/// 1. `IBUS_ADDRESS` environment variable
/// 2. `ibus address` CLI output
/// 3. `~/.config/ibus/bus/<machine-id>-<display>` (Wayland, X11, then newest live bus file)
#[allow(dead_code)]
pub fn discover_ibus_address() -> Result<String> {
    // 1. Explicit IBUS_ADDRESS env var
    if let Ok(env_addr) = env::var("IBUS_ADDRESS") {
        let trimmed = env_addr.trim();
        if is_valid_dbus_address(trimmed) {
            return Ok(trimmed.to_string());
        }
    }

    // 2. Fallback to `ibus address` command
    if let Ok(out) = Command::new("ibus").arg("address").output() {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let trimmed = stdout.trim();
            if is_valid_dbus_address(trimmed) {
                return Ok(trimmed.to_string());
            }
        }
    }

    // 3. Fallback to parsing ~/.config/ibus/bus/<machine-id>-<display>
    let bus_dir = ibus_bus_dir().ok_or_else(|| {
        anyhow!("cannot locate ~/.config/ibus/bus directory and IBUS_ADDRESS is unset")
    })?;
    let machine_id = read_local_machine_id();

    if let Some(ref mid) = machine_id {
        // 3a. Wayland display: <machine-id>-unix-<WAYLAND_DISPLAY>
        if let Ok(wayland_disp) = env::var("WAYLAND_DISPLAY") {
            let wayland_disp = wayland_disp.trim();
            if !wayland_disp.is_empty() {
                let candidate = bus_dir.join(format!("{mid}-unix-{wayland_disp}"));
                if let Some((addr, _)) = read_ibus_address_from_path(&candidate) {
                    return Ok(addr);
                }
            }
        }

        // 3b. X11 display: <machine-id>-<host>-<display_num>
        if let Ok(x11_disp) = env::var("DISPLAY") {
            if let Some(suffix) = display_to_ibus_bus_suffix(&x11_disp) {
                let candidate = bus_dir.join(format!("{mid}-{suffix}"));
                if let Some((addr, _)) = read_ibus_address_from_path(&candidate) {
                    return Ok(addr);
                }
            }
        }
    }

    // 3c. Scan bus dir for any live bus file matching machine-id (preferring live PID + newest mtime)
    let mut best: Option<(bool, std::time::SystemTime, String)> = None;
    if let Ok(entries) = fs::read_dir(&bus_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Some(ref mid) = machine_id {
                let fname = entry.file_name();
                if !fname.to_string_lossy().starts_with(mid.as_str()) {
                    continue;
                }
            }
            if let Some((addr, pid)) = read_ibus_address_from_path(&path) {
                let pid_alive = pid.map_or(false, |p| Path::new(&format!("/proc/{p}")).exists());
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                let replace = match &best {
                    None => true,
                    Some((best_alive, best_mtime, _)) => {
                        (pid_alive && !*best_alive) || (pid_alive == *best_alive && mtime > *best_mtime)
                    }
                };
                if replace {
                    best = Some((pid_alive, mtime, addr));
                }
            }
        }
    }

    best.map(|(_, _, addr)| addr).with_context(|| {
        format!(
            "failed to discover IBus D-Bus socket address (checked IBUS_ADDRESS, `ibus address`, and {})",
            bus_dir.display()
        )
    })
}

// ============================================================================
// Native IBus D-Bus transport (`--features ibus`)
// ============================================================================

#[cfg(feature = "ibus")]
mod dbus_adapter {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;
    use tokio_stream::StreamExt;
    use tracing::{debug, info, warn};
    use zbus::object_server::SignalEmitter;
    use zbus::zvariant::{Array, Dict, OwnedObjectPath, Signature, StructureBuilder, Value};
    use zbus::{interface, Connection, MessageStream};

    fn empty_attachments() -> Value<'static> {
        Value::Dict(Dict::new(&Signature::Str, &Signature::Variant))
    }

    /// Encode an `IBusAttribute` struct matching libibus wire format `(sa{sv}uuuu)`.
    pub fn build_ibus_attribute(
        attr_type: u32,
        value: u32,
        start_index: u32,
        end_index: u32,
    ) -> Value<'static> {
        let mut sb = StructureBuilder::new();
        sb.push_value(Value::from("IBusAttribute"));
        sb.push_value(empty_attachments());
        sb.push_value(Value::from(attr_type));
        sb.push_value(Value::from(value));
        sb.push_value(Value::from(start_index));
        sb.push_value(Value::from(end_index));
        Value::Structure(sb.build().expect("valid IBusAttribute structure"))
    }

    /// Encode an `IBusAttrList` struct matching libibus wire format `(sa{sv}av)`.
    pub fn build_ibus_attr_list(attrs: Vec<Value<'static>>) -> Value<'static> {
        let mut arr = Array::new(&Signature::Variant);
        for attr in attrs {
            arr.append(Value::Value(Box::new(attr)))
                .expect("append IBusAttribute variant");
        }
        let mut sb = StructureBuilder::new();
        sb.push_value(Value::from("IBusAttrList"));
        sb.push_value(empty_attachments());
        sb.push_value(Value::Array(arr));
        Value::Structure(sb.build().expect("valid IBusAttrList structure"))
    }

    /// Encode an `IBusText` struct matching libibus wire format `(sa{sv}sv)`:
    /// `("IBusText", {}, text, <("IBusAttrList", {}, [attrs...])>)`.
    ///
    /// When passed to a D-Bus signal parameter of type `v` (`Value<'_>`), zbus wraps this
    /// structure in the outer D-Bus Variant required by `org.freedesktop.IBus.Engine`.
    pub fn build_ibus_text(text: &str, underline: bool) -> Value<'static> {
        let attrs = if underline && !text.is_empty() {
            let char_len = text.chars().count() as u32;
            vec![build_ibus_attribute(
                IBUS_ATTR_TYPE_UNDERLINE,
                IBUS_ATTR_UNDERLINE_SINGLE,
                0,
                char_len,
            )]
        } else {
            Vec::new()
        };
        let attr_list = build_ibus_attr_list(attrs);
        let mut sb = StructureBuilder::new();
        sb.push_value(Value::from("IBusText"));
        sb.push_value(empty_attachments());
        sb.push_value(Value::from(text.to_string()));
        sb.push_value(Value::Value(Box::new(attr_list)));
        Value::Structure(sb.build().expect("valid IBusText structure"))
    }

    /// Encode an `IBusEngineDesc` matching libibus wire format `(sa{sv}ssssssssussssssss)`.
    pub fn build_ibus_engine_desc(engine_name: &str) -> Value<'static> {
        let mut sb = StructureBuilder::new();
        sb.push_value(Value::from("IBusEngineDesc"));
        sb.push_value(empty_attachments());
        sb.push_value(Value::from(engine_name.to_string()));
        sb.push_value(Value::from("Vietnamese (vi-uinput-ime)"));
        sb.push_value(Value::from("Vietnamese Telex & VNI input method engine"));
        sb.push_value(Value::from("vi"));
        sb.push_value(Value::from("GPL-3.0-only"));
        sb.push_value(Value::from("vi-uinput-ime"));
        sb.push_value(Value::from("ibus-keyboard"));
        sb.push_value(Value::from("us"));
        sb.push_value(Value::from(50u32)); // rank
        sb.push_value(Value::from("")); // hotkeys
        sb.push_value(Value::from("VI")); // symbol
        sb.push_value(Value::from("")); // setup
        sb.push_value(Value::from("")); // layout_variant
        sb.push_value(Value::from("")); // layout_option
        sb.push_value(Value::from(env!("CARGO_PKG_VERSION"))); // version
        sb.push_value(Value::from("vi-uinput-ime")); // textdomain
        sb.push_value(Value::from("")); // icon_prop_key
        Value::Structure(sb.build().expect("valid IBusEngineDesc structure"))
    }

    /// Encode an `IBusComponent` matching libibus wire format `(sa{sv}ssssssssavav)`.
    pub fn build_ibus_component(engine_name: &str) -> Value<'static> {
        let observed_paths = Array::new(&Signature::Variant);
        let mut engines = Array::new(&Signature::Variant);
        engines
            .append(Value::Value(Box::new(build_ibus_engine_desc(engine_name))))
            .expect("append IBusEngineDesc variant");

        let mut sb = StructureBuilder::new();
        sb.push_value(Value::from("IBusComponent"));
        sb.push_value(empty_attachments());
        sb.push_value(Value::from(IBUS_COMPONENT_NAME));
        sb.push_value(Value::from("Vietnamese Telex & VNI IME (vi-uinput-ime)"));
        sb.push_value(Value::from(env!("CARGO_PKG_VERSION")));
        sb.push_value(Value::from("GPL-3.0-only"));
        sb.push_value(Value::from("vi-uinput-ime"));
        sb.push_value(Value::from("https://github.com/vi-uinput-ime/vi-uinput-ime"));
        sb.push_value(Value::from("/usr/local/bin/vi-uinput-ime --ibus-engine --ibus"));
        sb.push_value(Value::from("vi-uinput-ime"));
        sb.push_value(Value::Array(observed_paths));
        sb.push_value(Value::Array(engines));
        Value::Structure(sb.build().expect("valid IBusComponent structure"))
    }

    struct IbusEngineIface {
        path: OwnedObjectPath,
        connection: Connection,
        state: Arc<Mutex<IbusEngineState>>,
    }

    impl IbusEngineIface {
        async fn emit_actions(
            emitter: &SignalEmitter<'_>,
            actions: Vec<IbusAction>,
        ) -> zbus::Result<()> {
            for action in actions {
                match action {
                    IbusAction::CommitText(text) => {
                        let ibus_text = build_ibus_text(&text, false);
                        Self::commit_text(emitter, ibus_text).await?;
                    }
                    IbusAction::UpdatePreeditText {
                        text,
                        cursor_pos,
                        visible,
                        mode,
                        underline,
                    } => {
                        let ibus_text = build_ibus_text(&text, underline);
                        Self::update_preedit_text(emitter, ibus_text, cursor_pos, visible, mode)
                            .await?;
                    }
                    IbusAction::ShowPreeditText => {
                        Self::show_preedit_text(emitter).await?;
                    }
                    IbusAction::HidePreeditText => {
                        Self::hide_preedit_text(emitter).await?;
                    }
                    IbusAction::DeleteSurroundingText { offset, nchars } => {
                        Self::delete_surrounding_text(emitter, offset, nchars).await?;
                    }
                }
            }
            Ok(())
        }
    }

    #[interface(name = "org.freedesktop.IBus.Engine")]
    impl IbusEngineIface {
        async fn process_key_event(
            &self,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
            keyval: u32,
            keycode: u32,
            state: u32,
        ) -> bool {
            let outcome = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.process_key_event(keyval, keycode, state)
            };
            if let Err(err) = Self::emit_actions(&emitter, outcome.actions).await {
                warn!("IBus engine signal emission failed: {}", err);
            }
            outcome.handled
        }

        async fn focus_in(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.focus_in()
            };
            let _ = Self::emit_actions(&emitter, actions).await;
        }

        async fn focus_in_id(
            &self,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
            _object_path: &str,
            _client: &str,
        ) {
            self.focus_in(emitter).await;
        }

        async fn focus_out(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.focus_out()
            };
            let _ = Self::emit_actions(&emitter, actions).await;
        }

        async fn focus_out_id(
            &self,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
            _object_path: &str,
        ) {
            self.focus_out(emitter).await;
        }

        async fn reset(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.reset()
            };
            let _ = Self::emit_actions(&emitter, actions).await;
        }

        async fn enable(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.enable()
            };
            let _ = Self::emit_actions(&emitter, actions).await;
        }

        async fn disable(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.disable()
            };
            let _ = Self::emit_actions(&emitter, actions).await;
        }

        async fn set_capabilities(
            &self,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
            caps: u32,
        ) {
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.set_capabilities(caps)
            };
            let _ = Self::emit_actions(&emitter, actions).await;
        }

        async fn set_cursor_location(&self, x: i32, y: i32, w: i32, h: i32) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.set_cursor_location(x, y, w, h);
        }

        async fn set_surrounding_text(
            &self,
            _text: Value<'_>,
            _cursor_pos: u32,
            _anchor_pos: u32,
        ) {
            // Tracked via surrounding-text edit deltas; accepted without error.
        }

        async fn property_activate(&self, _name: &str, _state: u32) {}
        async fn property_show(&self, _name: &str) {}
        async fn property_hide(&self, _name: &str) {}
        async fn page_up(&self) {}
        async fn page_down(&self) {}
        async fn cursor_up(&self) {}
        async fn cursor_down(&self) {}
        async fn candidate_clicked(&self, _index: u32, _button: u32, _state: u32) {}

        async fn destroy(&self) {
            destroy_engine_object(&self.connection, &self.path).await;
        }

        #[zbus(property)]
        async fn set_content_type(&self, value: (u32, u32)) {
            let (purpose, hints) = value;
            let actions = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.set_content_type(purpose, hints)
            };
            if !actions.is_empty() {
                if let Ok(emitter) = SignalEmitter::new(&self.connection, self.path.as_str()) {
                    let _ = Self::emit_actions(&emitter, actions).await;
                }
            }
        }

        #[zbus(property(emits_changed_signal = "false"))]
        async fn focus_id(&self) -> (bool,) {
            (false,)
        }

        #[zbus(property(emits_changed_signal = "false"))]
        async fn active_surrounding_text(&self) -> (bool,) {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (guard.prefer_surrounding_text,)
        }

        #[zbus(signal)]
        async fn commit_text(emitter: &SignalEmitter<'_>, text: Value<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn update_preedit_text(
            emitter: &SignalEmitter<'_>,
            text: Value<'_>,
            cursor_pos: u32,
            visible: bool,
            mode: u32,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn show_preedit_text(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn hide_preedit_text(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn delete_surrounding_text(
            emitter: &SignalEmitter<'_>,
            offset: i32,
            nchars: u32,
        ) -> zbus::Result<()>;
    }

    struct IbusEngineServiceIface {
        path: OwnedObjectPath,
        connection: Connection,
    }

    #[interface(name = "org.freedesktop.IBus.Service")]
    impl IbusEngineServiceIface {
        async fn destroy(&self) {
            destroy_engine_object(&self.connection, &self.path).await;
        }
    }

    async fn destroy_engine_object(connection: &Connection, path: &OwnedObjectPath) {
        debug!("Destroying IBus engine object at {}", path);
        let server = connection.object_server();
        let _ = server.remove::<IbusEngineIface, _>(path).await;
        let _ = server.remove::<IbusEngineServiceIface, _>(path).await;
    }

    struct IbusFactoryIface {
        config: AppConfig,
        prefer_surrounding_text: bool,
        connection: Connection,
        next_engine_id: AtomicU64,
        shutdown: Arc<Notify>,
    }

    #[interface(name = "org.freedesktop.IBus.Factory")]
    impl IbusFactoryIface {
        async fn create_engine(&self, engine_name: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            let id = self.next_engine_id.fetch_add(1, Ordering::Relaxed);
            let path_str = format!("{IBUS_PATH_ENGINE_PREFIX}/{id}");
            let path = OwnedObjectPath::try_from(path_str.as_str()).map_err(|e| {
                zbus::fdo::Error::Failed(format!("invalid engine object path '{path_str}': {e}"))
            })?;

            info!(
                "IBus Factory CreateEngine('{}') -> {} (method={:?}, tone={:?}, surrounding={})",
                engine_name,
                path,
                self.config.general.input_method,
                self.config.general.tone_style,
                self.prefer_surrounding_text
            );

            let state = Arc::new(Mutex::new(IbusEngineState::from_config(
                &self.config,
                self.prefer_surrounding_text,
            )));
            let engine_iface = IbusEngineIface {
                path: path.clone(),
                connection: self.connection.clone(),
                state,
            };
            let service_iface = IbusEngineServiceIface {
                path: path.clone(),
                connection: self.connection.clone(),
            };

            let server = self.connection.object_server();
            server.at(&path, engine_iface).await.map_err(|e| {
                zbus::fdo::Error::Failed(format!("failed to export IBus Engine at {path}: {e}"))
            })?;
            server.at(&path, service_iface).await.map_err(|e| {
                zbus::fdo::Error::Failed(format!(
                    "failed to export IBus Service interface at {path}: {e}"
                ))
            })?;

            Ok(path)
        }

        async fn destroy(&self) {
            info!("IBus Factory Destroy() called — shutting down engine process");
            self.shutdown.notify_waiters();
        }
    }

    struct IbusFactoryServiceIface {
        shutdown: Arc<Notify>,
    }

    #[interface(name = "org.freedesktop.IBus.Service")]
    impl IbusFactoryServiceIface {
        async fn destroy(&self) {
            info!("IBus Factory Service.Destroy() called — shutting down engine process");
            self.shutdown.notify_waiters();
        }
    }

    pub async fn run_ibus_engine_impl(config: &AppConfig) -> Result<()> {
        let args: Vec<String> = env::args().collect();
        let launched_by_ibus = args.iter().any(|a| a == "--ibus");
        let prefer_surrounding = args.iter().any(|a| a == "--ibus-surrounding")
            || env::var("VI_UINPUT_IBUS_SURROUNDING")
                .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
                .unwrap_or(false);

        let address = discover_ibus_address()?;
        info!(
            "Connecting to IBus private D-Bus daemon at '{}' (launched_by_ibus={}, prefer_surrounding={})",
            address, launched_by_ibus, prefer_surrounding
        );

        let connection = zbus::connection::Builder::address(address.as_str())
            .with_context(|| format!("invalid IBus D-Bus address '{address}'"))?
            .build()
            .await
            .with_context(|| format!("failed to connect to IBus daemon at '{address}'"))?;

        let shutdown = Arc::new(Notify::new());
        let factory = IbusFactoryIface {
            config: config.clone(),
            prefer_surrounding_text: prefer_surrounding,
            connection: connection.clone(),
            next_engine_id: AtomicU64::new(1),
            shutdown: shutdown.clone(),
        };
        let factory_service = IbusFactoryServiceIface {
            shutdown: shutdown.clone(),
        };

        // Export /org/freedesktop/IBus/Factory BEFORE acquiring bus name or registering component
        // so ibus-daemon can immediately invoke CreateEngine without racing.
        connection
            .object_server()
            .at(IBUS_PATH_FACTORY, factory)
            .await
            .context("failed to export org.freedesktop.IBus.Factory")?;
        connection
            .object_server()
            .at(IBUS_PATH_FACTORY, factory_service)
            .await
            .context("failed to export org.freedesktop.IBus.Service on factory")?;

        if launched_by_ibus {
            connection
                .request_name(IBUS_COMPONENT_NAME)
                .await
                .with_context(|| format!("failed to request IBus bus name '{IBUS_COMPONENT_NAME}'"))?;
            info!(
                "Registered IBus engine bus name '{}' (engine='{}')",
                IBUS_COMPONENT_NAME, IBUS_ENGINE_NAME
            );
        } else {
            let component = build_ibus_component(IBUS_ENGINE_NAME);
            connection
                .call_method(
                    Some(IBUS_SERVICE_NAME),
                    IBUS_PATH_IBUS,
                    Some(IBUS_SERVICE_NAME),
                    "RegisterComponent",
                    &(component,),
                )
                .await
                .context("failed to register component with org.freedesktop.IBus")?;
            info!(
                "Registered standalone IBus component '{}' (engine='{}')",
                IBUS_COMPONENT_NAME, IBUS_ENGINE_NAME
            );
        }

        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut msg_stream = MessageStream::from(&connection);

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("IBus engine received SIGINT — exiting.");
            }
            _ = sigterm.recv() => {
                info!("IBus engine received SIGTERM — exiting.");
            }
            _ = shutdown.notified() => {
                info!("IBus engine received Destroy — exiting.");
            }
            _ = async {
                while let Some(msg) = msg_stream.next().await {
                    if msg.is_err() {
                        break;
                    }
                }
            } => {
                info!("IBus private D-Bus connection closed — exiting.");
            }
        }

        Ok(())
    }
}

#[cfg(feature = "ibus")]
pub async fn run_ibus_engine(config: &AppConfig) -> Result<()> {
    dbus_adapter::run_ibus_engine_impl(config).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates an IBus client maintaining both committed text and an active preedit buffer.
    #[derive(Default, Debug)]
    struct SimulatedClient {
        committed: String,
        preedit: String,
        preedit_visible: bool,
    }

    impl SimulatedClient {
        fn apply(&mut self, actions: &[IbusAction]) {
            for action in actions {
                match action {
                    IbusAction::CommitText(t) => {
                        self.committed.push_str(t);
                    }
                    IbusAction::UpdatePreeditText { text, visible, .. } => {
                        self.preedit = text.clone();
                        self.preedit_visible = *visible;
                    }
                    IbusAction::ShowPreeditText => {
                        self.preedit_visible = true;
                    }
                    IbusAction::HidePreeditText => {
                        self.preedit.clear();
                        self.preedit_visible = false;
                    }
                    IbusAction::DeleteSurroundingText { offset, nchars } => {
                        assert!(
                            *offset <= 0 && (-*offset) as u32 == *nchars,
                            "expected backward delete offset=-nchars, got offset={offset}, nchars={nchars}"
                        );
                        for _ in 0..*nchars {
                            self.committed.pop();
                        }
                    }
                }
            }
        }

        fn send_key(&mut self, engine: &mut IbusEngineState, keyval: u32, state: u32) -> bool {
            let outcome = engine.process_key_event(keyval, 0, state);
            self.apply(&outcome.actions);
            if !outcome.handled && (state & IBUS_RELEASE_MASK) == 0 && (state & IBUS_SHORTCUT_MASK) == 0 {
                match classify_keyval(keyval) {
                    IbusKeyKind::Ascii(c) => self.committed.push(c),
                    IbusKeyKind::Space => self.committed.push(' '),
                    IbusKeyKind::Backspace => {
                        self.committed.pop();
                    }
                    IbusKeyKind::Return => self.committed.push('\n'),
                    IbusKeyKind::Tab => self.committed.push('\t'),
                    _ => {}
                }
            }
            outcome.handled
        }

        fn type_ascii(&mut self, engine: &mut IbusEngineState, s: &str) {
            for ch in s.chars() {
                let state = if ch.is_ascii_uppercase() {
                    IBUS_SHIFT_MASK
                } else {
                    0
                };
                self.send_key(engine, ch as u32, state);
            }
        }

        fn visible_text(&self) -> String {
            format!("{}{}", self.committed, self.preedit)
        }
    }

    #[test]
    fn telex_preedit_basic_words_and_uppercase() {
        let mut eng = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true);
        let mut client = SimulatedClient::default();

        // toans -> toán
        client.type_ascii(&mut eng, "toans");
        assert_eq!(client.preedit, "toán");
        assert!(client.preedit_visible);
        assert_eq!(client.committed, "");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "toán ");
        assert_eq!(client.preedit, "");
        assert!(!client.preedit_visible);

        // Shift_L mid-word should not reset preedit: Vieetj -> Việt
        assert!(!client.send_key(&mut eng, 0xffe1, 0)); // Shift_L
        client.type_ascii(&mut eng, "Vieetj");
        assert_eq!(client.preedit, "Việt");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "toán Việt ");
    }

    #[test]
    fn vni_preedit_words_and_undo_and_standalone_digits() {
        let mut eng = IbusEngineState::new(InputMethod::Vni, ToneStyle::New, true);
        let mut client = SimulatedClient::default();

        // Standalone digits pass through untouched when no active word.
        let handled = client.send_key(&mut eng, '2' as u32, 0);
        assert!(!handled);
        assert_eq!(client.committed, "2");

        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        // toan1 -> toán, vie6t5 -> việt
        client.type_ascii(&mut eng, "toan1");
        assert_eq!(client.preedit, "toán");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        client.type_ascii(&mut eng, "vie6t5");
        assert_eq!(client.preedit, "việt");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "2 toán việt ");

        // Explicit VNI undo: toan11 -> commits "toan1" cleanly
        client.type_ascii(&mut eng, "toan11");
        assert_eq!(client.preedit, "");
        assert_eq!(client.committed, "2 toán việt toan1");
    }

    #[test]
    fn english_auto_restore_on_space_and_punctuation() {
        let mut eng = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true);
        let mut client = SimulatedClient::default();

        client.type_ascii(&mut eng, "port");
        assert_eq!(client.preedit, "pỏt");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "port ");
        assert_eq!(client.preedit, "");

        client.type_ascii(&mut eng, "port.");
        assert_eq!(client.committed, "port port.");
    }

    #[test]
    fn two_stage_soft_invalid_and_gioii_auto_unlock() {
        let mut eng = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true);
        let mut client = SimulatedClient::default();

        // Stage 1 soft invalid: thần + m -> thanm -> BackSpace -> thần
        client.type_ascii(&mut eng, "thaanfm");
        assert_eq!(client.preedit, "thanm");
        assert!(client.send_key(&mut eng, IBUS_KEY_BACKSPACE, 0));
        assert_eq!(client.preedit, "thần");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "thần ");

        // Auto-unlock: gioii -> BackSpace -> r -> giỏi
        client.type_ascii(&mut eng, "gioii");
        assert_eq!(client.preedit, "gioii");
        assert!(client.send_key(&mut eng, IBUS_KEY_BACKSPACE, 0));
        assert_eq!(client.preedit, "gioi");
        client.type_ascii(&mut eng, "r");
        assert_eq!(client.preedit, "giỏi");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "thần giỏi ");
    }

    #[test]
    fn key_release_ignored_and_ctrl_c_passthrough_and_focus_out_commits() {
        let mut eng = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true);
        let mut client = SimulatedClient::default();

        client.type_ascii(&mut eng, "vieetj");
        assert_eq!(client.preedit, "việt");

        // Key release must be ignored and leave preedit untouched.
        let rel = eng.process_key_event('j' as u32, 0, IBUS_RELEASE_MASK);
        assert!(!rel.handled);
        assert!(rel.actions.is_empty());
        assert_eq!(eng.preedit(), "việt");

        // FocusOut commits pending preedit and resets engine.
        let focus_out_actions = eng.focus_out();
        client.apply(&focus_out_actions);
        assert_eq!(client.committed, "việt");
        assert_eq!(client.preedit, "");
        assert!(!client.preedit_visible);

        // Ctrl+C with empty preedit passes through with zero actions.
        let ctrl_c = eng.process_key_event('c' as u32, 0, IBUS_CONTROL_MASK);
        assert!(!ctrl_c.handled);
        assert!(ctrl_c.actions.is_empty());

        // Alt+X and Super+Space also pass through.
        let alt_x = eng.process_key_event('x' as u32, 0, IBUS_MOD1_MASK);
        assert!(!alt_x.handled);
        assert!(alt_x.actions.is_empty());

        let super_space = eng.process_key_event(IBUS_KEY_SPACE, 0, IBUS_SUPER_MASK);
        assert!(!super_space.handled);
        assert!(super_space.actions.is_empty());

        // Ctrl+S while preedit is active commits pending word first, then passes Ctrl+S through.
        client.type_ascii(&mut eng, "toans");
        assert_eq!(client.preedit, "toán");
        let ctrl_s = eng.process_key_event('s' as u32, 0, IBUS_CONTROL_MASK);
        assert!(!ctrl_s.handled);
        client.apply(&ctrl_s.actions);
        assert_eq!(client.committed, "việttoán");
        assert_eq!(client.preedit, "");
    }

    #[test]
    fn surrounding_text_mode_edits_in_place_without_preedit() {
        let mut eng = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true)
            .with_prefer_surrounding_text(true);
        eng.set_capabilities(IBUS_CAP_PREEDIT_TEXT | IBUS_CAP_SURROUNDING_TEXT | IBUS_CAP_FOCUS);
        assert!(eng.use_surrounding_text());

        let mut client = SimulatedClient::default();

        // toans -> toán via DeleteSurroundingText + CommitText (no preedit)
        client.type_ascii(&mut eng, "toans");
        assert_eq!(client.preedit, "");
        assert!(!client.preedit_visible);
        assert_eq!(client.visible_text(), "toán");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);

        // English auto-restore: port + Space -> "port "
        client.type_ascii(&mut eng, "port");
        assert_eq!(client.committed, "toán pỏt");
        client.send_key(&mut eng, IBUS_KEY_SPACE, 0);
        assert_eq!(client.committed, "toán port ");

        // 2-stage soft invalid: thần + m -> BS -> thần
        client.type_ascii(&mut eng, "thaanfm");
        assert_eq!(client.committed, "toán port thanm");
        client.send_key(&mut eng, IBUS_KEY_BACKSPACE, 0);
        assert_eq!(client.committed, "toán port thần");
    }

    #[test]
    fn escape_enter_and_reset_lifecycle() {
        let mut eng = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true);
        let mut client = SimulatedClient::default();

        // Enter commits pending word and returns handled=false so Return reaches app.
        client.type_ascii(&mut eng, "port");
        assert_eq!(client.preedit, "pỏt");
        assert!(!client.send_key(&mut eng, IBUS_KEY_RETURN, 0));
        assert_eq!(client.committed, "port\n");
        assert_eq!(client.preedit, "");

        // Escape commits pending word and returns handled=false.
        client.type_ascii(&mut eng, "vieetj");
        assert!(!client.send_key(&mut eng, IBUS_KEY_ESCAPE, 0));
        assert_eq!(client.committed, "port\nviệt");

        // Reset discards uncommitted preedit and hides it.
        client.type_ascii(&mut eng, "toans");
        assert_eq!(client.preedit, "toán");
        let reset_actions = eng.reset();
        client.apply(&reset_actions);
        assert_eq!(client.preedit, "");
        assert!(!client.preedit_visible);
        assert_eq!(client.committed, "port\nviệt");

        // Disable commits pending preedit and passes subsequent keys through; Enable re-activates.
        client.type_ascii(&mut eng, "toans");
        let dis_actions = eng.disable();
        client.apply(&dis_actions);
        assert!(!eng.is_enabled());
        assert_eq!(client.committed, "port\nviệttoán");
        assert!(!client.send_key(&mut eng, 'a' as u32, 0));
        assert_eq!(client.committed, "port\nviệttoána");

        assert!(eng.enable().is_empty());
        assert!(eng.is_enabled());
        assert!(eng.focus_in().is_empty());
        assert!(eng.is_focused());
        eng.set_cursor_location(10, 20, 1, 16);

        let cfg = AppConfig::default();
        let from_cfg = IbusEngineState::from_config(&cfg, false);
        assert!(!from_cfg.use_surrounding_text());
        assert_eq!(from_cfg.capabilities(), IBUS_CAP_PREEDIT_TEXT | IBUS_CAP_FOCUS);

        // Password/PIN fields pause Vietnamese composition cleanly and resume on FocusOut.
        eng.set_content_type(IBUS_INPUT_PURPOSE_PASSWORD, 0);
        assert!(!client.send_key(&mut eng, 't' as u32, 0));
        assert!(!client.send_key(&mut eng, 'o' as u32, 0));
        assert!(!client.send_key(&mut eng, 'a' as u32, 0));
        assert!(!client.send_key(&mut eng, 'n' as u32, 0));
        assert!(!client.send_key(&mut eng, 's' as u32, 0));
        assert_eq!(client.preedit, "");
        assert!(client.committed.ends_with("toans"));
        eng.focus_out();
        eng.focus_in();
        client.type_ascii(&mut eng, "toans");
        assert_eq!(client.preedit, "toán");

        // Surrounding-text preference falls back to preedit when client lacks IBUS_CAP_SURROUNDING_TEXT.
        let mut fallback = IbusEngineState::new(InputMethod::Telex, ToneStyle::New, true)
            .with_prefer_surrounding_text(true);
        fallback.set_capabilities(IBUS_CAP_PREEDIT_TEXT | IBUS_CAP_FOCUS);
        assert!(!fallback.use_surrounding_text());
    }

    #[test]
    fn parses_ibus_address_files_and_display_suffixes() {
        let valid = r#"
# This file is created by ibus-daemon, please do not modify it.
IBUS_ADDRESS=unix:path=/home/kaz/.cache/ibus/dbus-a7aoMFFn,guid=59e7d5105b2d8dfd570a3f326b141617
IBUS_DAEMON_PID=2793
"#;
        assert_eq!(
            parse_ibus_address_file(valid).as_deref(),
            Some("unix:path=/home/kaz/.cache/ibus/dbus-a7aoMFFn,guid=59e7d5105b2d8dfd570a3f326b141617")
        );
        assert_eq!(
            parse_ibus_bus_file_info(valid),
            Some((
                "unix:path=/home/kaz/.cache/ibus/dbus-a7aoMFFn,guid=59e7d5105b2d8dfd570a3f326b141617"
                    .to_string(),
                Some(2793)
            ))
        );

        let quoted = "export IBUS_ADDRESS='unix:abstract=/tmp/dbus-abc,guid=1234'\n";
        assert_eq!(
            parse_ibus_address_file(quoted).as_deref(),
            Some("unix:abstract=/tmp/dbus-abc,guid=1234")
        );

        let cleared = "IBUS_ADDRESS=\nIBUS_DAEMON_PID=\n";
        assert_eq!(parse_ibus_address_file(cleared), None);

        assert_eq!(display_to_ibus_bus_suffix(":0").as_deref(), Some("unix-0"));
        assert_eq!(
            display_to_ibus_bus_suffix(":10.0").as_deref(),
            Some("unix-10")
        );
        assert_eq!(
            display_to_ibus_bus_suffix("localhost:10.0").as_deref(),
            Some("localhost-10")
        );
    }

    #[cfg(feature = "ibus")]
    #[test]
    fn ibus_text_and_component_match_libibus_dbus_wire_signatures() {
        use dbus_adapter::{build_ibus_component, build_ibus_text};
        use zbus::zvariant::Value;

        // Plain IBusText without attributes: (sa{sv}sv)
        let plain = build_ibus_text("việt", false);
        assert_eq!(plain.value_signature().to_string(), "(sa{sv}sv)");
        if let Value::Structure(ref s) = plain {
            let fields = s.fields();
            assert_eq!(fields.len(), 4);
            assert_eq!(fields[0], Value::from("IBusText"));
            assert_eq!(fields[2], Value::from("việt"));
            if let Value::Value(ref boxed_attr_list) = fields[3] {
                assert_eq!(boxed_attr_list.value_signature().to_string(), "(sa{sv}av)");
            } else {
                panic!("4th field of IBusText must be a D-Bus Variant wrapping IBusAttrList");
            }
        } else {
            panic!("IBusText must be a Structure");
        }

        // Underlined IBusText: (sa{sv}sv) with 1 IBusAttribute (sa{sv}uuuu) spanning 0..4 chars
        let underlined = build_ibus_text("việt", true);
        assert_eq!(underlined.value_signature().to_string(), "(sa{sv}sv)");
        if let Value::Structure(ref s) = underlined {
            if let Value::Value(ref boxed_attr_list) = s.fields()[3] {
                if let Value::Structure(ref al) = boxed_attr_list.as_ref() {
                    assert_eq!(al.fields()[0], Value::from("IBusAttrList"));
                    if let Value::Array(ref arr) = al.fields()[2] {
                        assert_eq!(arr.len(), 1);
                        assert_eq!(arr.signature().to_string(), "av");
                        let first = &arr.inner()[0];
                        if let Value::Value(ref boxed_attr) = first {
                            assert_eq!(boxed_attr.value_signature().to_string(), "(sa{sv}uuuu)");
                            if let Value::Structure(ref attr) = boxed_attr.as_ref() {
                                assert_eq!(attr.fields()[0], Value::from("IBusAttribute"));
                                assert_eq!(attr.fields()[2], Value::from(IBUS_ATTR_TYPE_UNDERLINE));
                                assert_eq!(
                                    attr.fields()[3],
                                    Value::from(IBUS_ATTR_UNDERLINE_SINGLE)
                                );
                                assert_eq!(attr.fields()[4], Value::from(0u32));
                                assert_eq!(attr.fields()[5], Value::from(4u32));
                            } else {
                                panic!("IBusAttribute must be Structure");
                            }
                        } else {
                            panic!("IBusAttrList element must be Variant, got {:?}", first);
                        }
                    } else {
                        panic!("IBusAttrList 3rd field must be Array");
                    }
                } else {
                    panic!("IBusAttrList must be Structure");
                }
            }
        }

        // IBusComponent matches libibus signature (sa{sv}ssssssssavav)
        let comp = build_ibus_component(IBUS_ENGINE_NAME);
        assert_eq!(comp.value_signature().to_string(), "(sa{sv}ssssssssavav)");

        // Verify actual D-Bus binary wire serialization/deserialization round-trip for both.
        let ctxt = zbus::zvariant::serialized::Context::new_dbus(
            zbus::zvariant::Endian::Little,
            0,
        );
        let encoded_text =
            zbus::zvariant::to_bytes(ctxt, &underlined).expect("encode underlined IBusText");
        let (decoded_text, _): (zbus::zvariant::OwnedValue, usize) = encoded_text
            .deserialize()
            .expect("decode underlined IBusText");
        assert_eq!(decoded_text.value_signature().to_string(), "(sa{sv}sv)");

        let encoded_comp =
            zbus::zvariant::to_bytes(ctxt, &comp).expect("encode IBusComponent");
        let (decoded_comp, _): (zbus::zvariant::OwnedValue, usize) = encoded_comp
            .deserialize()
            .expect("decode IBusComponent");
        assert_eq!(
            decoded_comp.value_signature().to_string(),
            "(sa{sv}ssssssssavav)"
        );
    }
}
