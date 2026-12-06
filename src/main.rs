mod config;
mod engine;
mod im;
mod input;
mod ipc;
mod xkb_gen;

use anyhow::Result;
use config::{AppConfig, InputMethod, ToggleHotkey, ToneStyle};
use engine::{diff_words_to_output, ImeEngine, InputEngine};
use evdev::Key;
use input::emitter::{spawn_fifo_emitter, OutputItem, UinputSink};
use input::grabber::{
    emergency_ungrab_all, install_failsafe_panic_hook, spawn_device_reader, RouterEvent,
};
use input::scanner::{
    inspect_all_devices, spawn_hotplug_scanner, DeviceDiagnostic, DeviceFilter, DeviceKind,
    SeenDevices,
};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Key held >= 200ms indicates intentional hold (e.g. WASD movement) rather than typing.
const HOLD_RESET_THRESHOLD: Duration = Duration::from_millis(200);

#[derive(Default)]
struct ModifierState {
    ctrl_left: bool,
    ctrl_right: bool,
    alt_left: bool,
    alt_right: bool,
    super_left: bool,
    super_right: bool,
    shift_left: bool,
    shift_right: bool,
    caps_lock: bool,
}

impl ModifierState {
    fn update(&mut self, code: Key, value: i32) -> bool {
        let pressed = value != 0;
        match code {
            Key::KEY_LEFTCTRL => { self.ctrl_left = pressed; true }
            Key::KEY_RIGHTCTRL => { self.ctrl_right = pressed; true }
            Key::KEY_LEFTALT => { self.alt_left = pressed; true }
            Key::KEY_RIGHTALT => { self.alt_right = pressed; true }
            Key::KEY_LEFTMETA => { self.super_left = pressed; true }
            Key::KEY_RIGHTMETA => { self.super_right = pressed; true }
            Key::KEY_LEFTSHIFT => { self.shift_left = pressed; true }
            Key::KEY_RIGHTSHIFT => { self.shift_right = pressed; true }
            Key::KEY_CAPSLOCK => {
                if value == 1 {
                    self.caps_lock = !self.caps_lock;
                }
                true
            }
            _ => false,
        }
    }

    fn ctrl(&self) -> bool {
        self.ctrl_left || self.ctrl_right
    }
    fn alt(&self) -> bool {
        self.alt_left || self.alt_right
    }
    fn super_key(&self) -> bool {
        self.super_left || self.super_right
    }
    fn shift(&self) -> bool {
        self.shift_left || self.shift_right
    }
    fn any_shortcut_modifier(&self) -> bool {
        self.ctrl() || self.alt() || self.super_key()
    }
}

fn is_context_reset_key(code: Key) -> bool {
    matches!(
        code,
        Key::KEY_ESC
            | Key::KEY_UP
            | Key::KEY_DOWN
            | Key::KEY_LEFT
            | Key::KEY_RIGHT
            | Key::KEY_HOME
            | Key::KEY_END
            | Key::KEY_PAGEUP
            | Key::KEY_PAGEDOWN
            | Key::KEY_DELETE
    )
}

fn is_word_terminator_key(code: Key) -> bool {
    matches!(
        code,
        Key::KEY_0
            | Key::KEY_1
            | Key::KEY_2
            | Key::KEY_3
            | Key::KEY_4
            | Key::KEY_5
            | Key::KEY_6
            | Key::KEY_7
            | Key::KEY_8
            | Key::KEY_9
            | Key::KEY_MINUS
            | Key::KEY_EQUAL
            | Key::KEY_LEFTBRACE
            | Key::KEY_RIGHTBRACE
            | Key::KEY_SEMICOLON
            | Key::KEY_APOSTROPHE
            | Key::KEY_GRAVE
            | Key::KEY_BACKSLASH
            | Key::KEY_COMMA
            | Key::KEY_DOT
            | Key::KEY_SLASH
            | Key::KEY_KPSLASH
            | Key::KEY_KPASTERISK
            | Key::KEY_KPMINUS
            | Key::KEY_KPPLUS
            | Key::KEY_KPDOT
            | Key::KEY_KP0
            | Key::KEY_KP1
            | Key::KEY_KP2
            | Key::KEY_KP3
            | Key::KEY_KP4
            | Key::KEY_KP5
            | Key::KEY_KP6
            | Key::KEY_KP7
            | Key::KEY_KP8
            | Key::KEY_KP9
    )
}

fn key_to_terminator_char(code: Key, shift: bool) -> Option<char> {
    let ch = match code {
        Key::KEY_0 => if shift { ')' } else { '0' },
        Key::KEY_1 => if shift { '!' } else { '1' },
        Key::KEY_2 => if shift { '@' } else { '2' },
        Key::KEY_3 => if shift { '#' } else { '3' },
        Key::KEY_4 => if shift { '$' } else { '4' },
        Key::KEY_5 => if shift { '%' } else { '5' },
        Key::KEY_6 => if shift { '^' } else { '6' },
        Key::KEY_7 => if shift { '&' } else { '7' },
        Key::KEY_8 => if shift { '*' } else { '8' },
        Key::KEY_9 => if shift { '(' } else { '9' },
        Key::KEY_MINUS => if shift { '_' } else { '-' },
        Key::KEY_EQUAL => if shift { '+' } else { '=' },
        Key::KEY_LEFTBRACE => if shift { '{' } else { '[' },
        Key::KEY_RIGHTBRACE => if shift { '}' } else { ']' },
        Key::KEY_SEMICOLON => if shift { ':' } else { ';' },
        Key::KEY_APOSTROPHE => if shift { '"' } else { '\'' },
        Key::KEY_GRAVE => if shift { '~' } else { '`' },
        Key::KEY_BACKSLASH => if shift { '|' } else { '\\' },
        Key::KEY_COMMA => if shift { '<' } else { ',' },
        Key::KEY_DOT => if shift { '>' } else { '.' },
        Key::KEY_SLASH => if shift { '?' } else { '/' },
        Key::KEY_KPSLASH => '/',
        Key::KEY_KPASTERISK => '*',
        Key::KEY_KPMINUS => '-',
        Key::KEY_KPPLUS => '+',
        Key::KEY_KPDOT => '.',
        Key::KEY_KP0 => '0',
        Key::KEY_KP1 => '1',
        Key::KEY_KP2 => '2',
        Key::KEY_KP3 => '3',
        Key::KEY_KP4 => '4',
        Key::KEY_KP5 => '5',
        Key::KEY_KP6 => '6',
        Key::KEY_KP7 => '7',
        Key::KEY_KP8 => '8',
        Key::KEY_KP9 => '9',
        _ => return None,
    };
    Some(ch)
}

fn key_to_ime_char(method: InputMethod, code: Key, shift: bool, caps_lock: bool) -> Option<char> {
    let alpha = match code {
        Key::KEY_A => Some('a'),
        Key::KEY_B => Some('b'),
        Key::KEY_C => Some('c'),
        Key::KEY_D => Some('d'),
        Key::KEY_E => Some('e'),
        Key::KEY_F => Some('f'),
        Key::KEY_G => Some('g'),
        Key::KEY_H => Some('h'),
        Key::KEY_I => Some('i'),
        Key::KEY_J => Some('j'),
        Key::KEY_K => Some('k'),
        Key::KEY_L => Some('l'),
        Key::KEY_M => Some('m'),
        Key::KEY_N => Some('n'),
        Key::KEY_O => Some('o'),
        Key::KEY_P => Some('p'),
        Key::KEY_Q => Some('q'),
        Key::KEY_R => Some('r'),
        Key::KEY_S => Some('s'),
        Key::KEY_T => Some('t'),
        Key::KEY_U => Some('u'),
        Key::KEY_V => Some('v'),
        Key::KEY_W => Some('w'),
        Key::KEY_X => Some('x'),
        Key::KEY_Y => Some('y'),
        Key::KEY_Z => Some('z'),
        _ => None,
    };

    if let Some(ch) = alpha {
        let upper = shift ^ caps_lock;
        return Some(if upper { ch.to_ascii_uppercase() } else { ch });
    }

    if method == InputMethod::Vni && !shift {
        return match code {
            Key::KEY_0 => Some('0'),
            Key::KEY_1 => Some('1'),
            Key::KEY_2 => Some('2'),
            Key::KEY_3 => Some('3'),
            Key::KEY_4 => Some('4'),
            Key::KEY_5 => Some('5'),
            Key::KEY_6 => Some('6'),
            Key::KEY_7 => Some('7'),
            Key::KEY_8 => Some('8'),
            Key::KEY_9 => Some('9'),
            _ => None,
        };
    }

    None
}

struct ImeRouter {
    input_method: InputMethod,
    engine: ImeEngine,
    mods: ModifierState,
    manual_enabled: bool,
    desktop_layout_active: bool,
    window_passthrough: bool,
    browser_autocomplete_fix: bool,
    sync_desktop_layout: bool,
    toggle_hotkey: ToggleHotkey,
    passthrough_held: HashSet<Key>,
    held_since: HashMap<Key, Instant>,
}

impl ImeRouter {
    fn new(
        input_method: InputMethod,
        tone_style: ToneStyle,
        manual_enabled: bool,
        toggle_hotkey: ToggleHotkey,
    ) -> Self {
        Self {
            input_method,
            engine: ImeEngine::new(input_method, tone_style),
            mods: ModifierState::default(),
            manual_enabled,
            desktop_layout_active: true,
            window_passthrough: false,
            browser_autocomplete_fix: false,
            sync_desktop_layout: false,
            toggle_hotkey,
            passthrough_held: HashSet::new(),
            held_since: HashMap::new(),
        }
    }

    fn with_desktop_layout_sync(mut self, sync: bool) -> Self {
        self.sync_desktop_layout = sync;
        if sync && self.toggle_hotkey == ToggleHotkey::None {
            self.desktop_layout_active = false;
        }
        self
    }

    fn with_auto_restore_non_vn(mut self, enabled: bool) -> Self {
        self.engine.set_auto_restore_non_vn(enabled);
        self
    }

    fn with_browser_autocomplete_fix(mut self, enabled: bool) -> Self {
        self.browser_autocomplete_fix = enabled;
        self
    }

    fn effective_enabled(&self) -> bool {
        self.manual_enabled && self.desktop_layout_active && !self.window_passthrough
    }

    fn set_desktop_layout_active(&mut self, active: bool) -> bool {
        self.desktop_layout_active = active;
        self.engine.clear_all();
        self.effective_enabled()
    }

    fn set_window_passthrough(&mut self, passthrough: bool) -> bool {
        self.window_passthrough = passthrough;
        self.engine.clear_all();
        self.effective_enabled()
    }

    fn set_browser_autocomplete_fix(&mut self, enabled: bool) {
        self.browser_autocomplete_fix = enabled;
    }

    fn apply_browser_autocomplete_fix(&self, batch: &mut Vec<OutputItem>) {
        if self.browser_autocomplete_fix && matches!(batch.first(), Some(OutputItem::Backspace)) {
            batch.splice(0..0, [OutputItem::EmptyChar, OutputItem::Backspace]);
        }
    }

    fn on_ipc_bridge_disconnected(&mut self) -> Option<bool> {
        if self.sync_desktop_layout && self.toggle_hotkey == ToggleHotkey::None {
            self.desktop_layout_active = false;
            self.engine.clear_all();
            return Some(self.effective_enabled());
        }
        None
    }

    fn clear_all(&mut self) {
        self.engine.clear_all();
    }

    fn sync_caps_lock(&mut self, on: bool) {
        self.mods.caps_lock = on;
    }

    fn mark_passthrough_down(&mut self, code: Key, now: Instant) {
        self.passthrough_held.insert(code);
        self.held_since.insert(code, now);
    }

    fn any_key_held_long(&self, now: Instant) -> bool {
        self.held_since.iter().any(|(&k, &pressed_at)| {
            k != Key::KEY_BACKSPACE
                && now.saturating_duration_since(pressed_at) >= HOLD_RESET_THRESHOLD
        })
    }

    fn handle_raw_key(&mut self, code: Key, value: i32) -> (Vec<OutputItem>, Option<bool>) {
        self.handle_raw_key_at(code, value, Instant::now())
    }

    fn handle_raw_key_at(
        &mut self,
        code: Key,
        value: i32,
        now: Instant,
    ) -> (Vec<OutputItem>, Option<bool>) {
        // 1. Modifier keys
        if self.mods.update(code, value) {
            return (vec![OutputItem::PassThrough { code, value }], None);
        }

        // 2. Key release
        if value == 0 {
            if let Some(pressed_at) = self.held_since.remove(&code) {
                if code != Key::KEY_BACKSPACE
                    && now.saturating_duration_since(pressed_at) >= HOLD_RESET_THRESHOLD
                {
                    self.engine.clear_all();
                }
            }
            if self.passthrough_held.remove(&code) {
                return (vec![OutputItem::PassThrough { code, value: 0 }], None);
            }
            return (Vec::new(), None);
        }

        // 3. Repeat on already passed-through keys (except Backspace/Space)
        if value == 2
            && !matches!(code, Key::KEY_BACKSPACE | Key::KEY_SPACE)
            && self.passthrough_held.contains(&code)
        {
            self.engine.clear_all();
            return (vec![OutputItem::PassThrough { code, value: 2 }], None);
        }

        // 4. Toggle hotkey
        let toggle_hit = code == Key::KEY_SPACE
            && value == 1
            && match self.toggle_hotkey {
                ToggleHotkey::None => false,
                ToggleHotkey::CtrlSpace => {
                    self.mods.ctrl() && !self.mods.alt() && !self.mods.super_key()
                }
                ToggleHotkey::SuperSpace => {
                    self.mods.super_key() && !self.mods.ctrl() && !self.mods.alt()
                }
            };
        if toggle_hit {
            self.manual_enabled = !self.manual_enabled;
            self.engine.clear_all();
            let suppress = if self.mods.super_key() || self.mods.alt() {
                // Tap F24 so Super/Alt release doesn't trigger Overview/Launcher.
                vec![
                    OutputItem::PassThrough {
                        code: Key::KEY_F24,
                        value: 1,
                    },
                    OutputItem::PassThrough {
                        code: Key::KEY_F24,
                        value: 0,
                    },
                ]
            } else {
                Vec::new()
            };
            return (suppress, Some(self.effective_enabled()));
        }

        // 5. Disabled / shortcut modifiers / navigation reset keys
        if !self.effective_enabled()
            || self.mods.any_shortcut_modifier()
            || is_context_reset_key(code)
        {
            if value == 1 || value == 2 {
                self.engine.clear_all();
            }
            if value == 1 {
                self.mark_passthrough_down(code, now);
            }
            return (vec![OutputItem::PassThrough { code, value }], None);
        }

        // 6. Word separators: Space (keeps history), Enter / Tab (clears history after restore)
        if matches!(
            code,
            Key::KEY_SPACE | Key::KEY_ENTER | Key::KEY_KPENTER | Key::KEY_TAB
        ) {
            let sep = match code {
                Key::KEY_SPACE => ' ',
                Key::KEY_TAB => '\t',
                _ => '\n',
            };
            let mut items = Vec::new();
            if value == 1 || value == 2 {
                if value == 1 && self.any_key_held_long(now) {
                    self.engine.clear_all();
                }
                if let Some(mut restore_batch) = self.engine.process_separator(sep) {
                    self.apply_browser_autocomplete_fix(&mut restore_batch);
                    items.extend(restore_batch);
                }
            }
            if value == 1 {
                self.mark_passthrough_down(code, now);
            }
            items.push(OutputItem::PassThrough { code, value });
            return (items, None);
        }

        // 7. Physical Backspace (never wrapped with EmptyChar)
        if code == Key::KEY_BACKSPACE {
            if value == 1 || value == 2 {
                if let Some(mut batch) = self.engine.process_backspace() {
                    self.held_since.remove(&Key::KEY_BACKSPACE);
                    if self.passthrough_held.remove(&Key::KEY_BACKSPACE) {
                        batch.insert(
                            0,
                            OutputItem::PassThrough {
                                code: Key::KEY_BACKSPACE,
                                value: 0,
                            },
                        );
                    }
                    return (batch, None);
                }
                if value == 2 && !self.passthrough_held.contains(&Key::KEY_BACKSPACE) {
                    return (vec![OutputItem::Backspace], None);
                }
            }
            if value == 1 {
                self.mark_passthrough_down(code, now);
            }
            return (vec![OutputItem::PassThrough { code, value }], None);
        }

        // 8. IME input keys (Telex: A..Z | VNI: A..Z + unshifted 0..9)
        if let Some(ch) = key_to_ime_char(
            self.input_method,
            code,
            self.mods.shift(),
            self.mods.caps_lock,
        ) {
            if value == 2 {
                if self.input_method == InputMethod::Vni && ch.is_ascii_digit() {
                    return (Vec::new(), None);
                }
                self.engine.clear_all();
                self.mark_passthrough_down(code, now);
                return (vec![OutputItem::PassThrough { code, value: 1 }], None);
            }
            if value == 1 && self.any_key_held_long(now) {
                self.engine.clear_all();
            }
            if let Some(mut batch) = self.engine.process_char(ch) {
                // Keep trailing untransformed letter genuinely held until physical release.
                if value == 1 && batch.last() == Some(&OutputItem::AsciiChar(ch)) {
                    batch.pop();
                    self.mark_passthrough_down(code, now);
                    batch.push(OutputItem::PassThrough { code, value: 1 });
                }
                self.apply_browser_autocomplete_fix(&mut batch);
                return (batch, None);
            }
            if value == 1 {
                self.mark_passthrough_down(code, now);
            }
            return (vec![OutputItem::PassThrough { code, value }], None);
        }

        // 9. Punctuation/digits flush pending soft-invalid/final restore; other keys clear buffer.
        let mut items = Vec::new();
        if value == 1 || value == 2 {
            if value == 1 && self.any_key_held_long(now) {
                self.engine.clear_all();
            } else if is_word_terminator_key(code) {
                if let Some(mut restore_batch) = self.engine.process_separator('.') {
                    self.apply_browser_autocomplete_fix(&mut restore_batch);
                    items.extend(restore_batch);
                }
            } else {
                self.engine.clear_all();
            }
        }
        if value == 1 {
            self.mark_passthrough_down(code, now);
        }
        items.push(OutputItem::PassThrough { code, value });
        (items, None)
    }

    fn handle_remote_shadow_key(&mut self, code: Key, value: i32) -> Vec<OutputItem> {
        // 1. Modifier keys: track modifier state only (XTest already delivered the modifier).
        if self.mods.update(code, value) {
            return Vec::new();
        }

        // 2. Key release: XTest already delivered release; nothing to emit.
        if value == 0 {
            return Vec::new();
        }

        // 3. Disabled / shortcut modifiers / navigation reset keys: clear engine buffer.
        if !self.effective_enabled()
            || self.mods.any_shortcut_modifier()
            || is_context_reset_key(code)
        {
            self.engine.clear_all();
            return Vec::new();
        }

        // 4. Word separators: Space restores non-VN words; Enter/Tab reset buffer only.
        if matches!(
            code,
            Key::KEY_SPACE | Key::KEY_ENTER | Key::KEY_KPENTER | Key::KEY_TAB
        ) {
            let sep = match code {
                Key::KEY_SPACE => ' ',
                Key::KEY_TAB => '\t',
                _ => '\n',
            };
            if let Some(mut restore_batch) = self.engine.process_separator(sep) {
                if code == Key::KEY_SPACE {
                    restore_batch.insert(0, OutputItem::Backspace);
                    self.apply_browser_autocomplete_fix(&mut restore_batch);
                    restore_batch.push(OutputItem::AsciiChar(' '));
                    return restore_batch;
                }
            }
            return Vec::new();
        }

        // 5. Backspace (press or repeat): XTest already erased 1 char in the app.
        if code == Key::KEY_BACKSPACE {
            let old_word = self.engine.current_word().to_string();
            let _ = self.engine.process_backspace();
            if old_word.is_empty() {
                return Vec::new();
            }
            let mut expected_if_raw_bs = old_word;
            expected_if_raw_bs.pop();
            let new_rendered = self.engine.current_word();
            if expected_if_raw_bs == new_rendered {
                return Vec::new();
            }
            return diff_words_to_output(&expected_if_raw_bs, new_rendered);
        }

        // 6. IME input keys (Telex: A..Z | VNI: A..Z + unshifted 0..9).
        if let Some(ch) = key_to_ime_char(
            self.input_method,
            code,
            self.mods.shift(),
            self.mods.caps_lock,
        ) {
            if value == 2 {
                self.engine.clear_all();
                return Vec::new();
            }
            if let Some(mut batch) = self.engine.process_char(ch) {
                // Unmodified raw letter: XTest already delivered `ch` to the app (0ms latency).
                if batch.as_slice() == [OutputItem::AsciiChar(ch)] {
                    return Vec::new();
                }
                // Prepend 1 Backspace to erase the raw key XTest already sent to the app.
                batch.insert(0, OutputItem::Backspace);
                self.apply_browser_autocomplete_fix(&mut batch);
                return batch;
            }
            return Vec::new();
        }

        // 7. Punctuation / word terminators triggering auto-restore; other keys clear buffer.
        if value == 2 {
            self.engine.clear_all();
            return Vec::new();
        }
        if is_word_terminator_key(code) {
            if let Some(mut restore_batch) = self.engine.process_separator('.') {
                if let Some(sep_char) = key_to_terminator_char(code, self.mods.shift()) {
                    restore_batch.insert(0, OutputItem::Backspace);
                    self.apply_browser_autocomplete_fix(&mut restore_batch);
                    restore_batch.push(OutputItem::AsciiChar(sep_char));
                    return restore_batch;
                }
            }
        } else {
            self.engine.clear_all();
        }
        Vec::new()
    }
}

fn write_state_file(path: &str, enabled: bool) {
    let label = if enabled { "VI\n" } else { "EN\n" };
    if let Some(parent) = PathBuf::from(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(err) = fs::write(path, label) {
        warn!("Failed to update IME state file '{}': {}", path, err);
    }
}

fn print_device_diagnostics(devices: &[DeviceDiagnostic]) {
    if devices.is_empty() {
        println!("No /dev/input/event* devices found.");
        return;
    }

    for dev in devices {
        let name = dev.name.as_deref().unwrap_or("<unreadable>");
        let bus = dev
            .bus_type
            .map(|b| format!("{:?} ({}, {:#06x})", b, b, b.0))
            .unwrap_or_else(|| "unknown".to_string());
        let caps = dev
            .capabilities
            .map(|c| {
                format!(
                    "alpha={} mouse_btn={} rel_xy={} abs_ptr={}",
                    if c.has_alpha_keys { "yes" } else { "no" },
                    if c.has_mouse_buttons { "yes" } else { "no" },
                    if c.has_rel_xy { "yes" } else { "no" },
                    if c.has_abs_pointer { "yes" } else { "no" },
                )
            })
            .unwrap_or_else(|| "unavailable".to_string());
        let classification = match dev.classification {
            Some(DeviceKind::Keyboard) => "Keyboard",
            Some(DeviceKind::Mouse) => "Mouse",
            Some(DeviceKind::ComboKeyboardMouse) => "ComboKeyboardMouse",
            None => "Skipped",
        };

        println!("{}", dev.path.display());
        println!("  name:           {}", name);
        println!("  bus:            {}", bus);
        println!("  capabilities:   {}", caps);
        println!("  classification: {}", classification);
        println!("  reason:         {}", dev.reason);
        if !dev.by_id_paths.is_empty() {
            println!("  by-id:          {}", dev.by_id_paths.join(", "));
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    install_failsafe_panic_hook();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "vi_uinput_ime=info".into()),
        )
        .init();

    let args: Vec<String> = env::args().collect();

    if let Some(pos) = args.iter().position(|a| a == "--generate-xkb") {
        let out_path = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("config/vn_virtual.xkb"));
        let xkb = xkb_gen::generate_xkb_keymap();
        fs::write(&out_path, xkb)?;
        info!("Generated standalone XKB keymap at {}", out_path.display());
        return Ok(());
    }

    if args.iter().any(|a| a == "--install-gnome-xkb") {
        let is_root = unsafe { libc::geteuid() == 0 };
        let base_dir = if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
            PathBuf::from(xdg).join("xkb")
        } else if is_root {
            PathBuf::from("/etc/xkb")
        } else {
            PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".to_string()))
                .join(".config")
                .join("xkb")
        };
        let symbols_dir = base_dir.join("symbols");
        let types_dir = base_dir.join("types");
        let rules_dir = base_dir.join("rules");
        fs::create_dir_all(&symbols_dir)?;
        fs::create_dir_all(&types_dir)?;
        fs::create_dir_all(&rules_dir)?;
        let sym_path = symbols_dir.join("vi_uinput");
        let types_path = types_dir.join("complete");
        let xml_path = rules_dir.join("evdev.xml");
        fs::write(&sym_path, xkb_gen::generate_gnome_xkb_symbols())?;
        fs::write(&types_path, xkb_gen::generate_gnome_xkb_types())?;
        fs::write(&xml_path, xkb_gen::generate_gnome_evdev_xml())?;
        info!("Installed GNOME/KDE XKB RMLVO layout:");
        info!("  {}", sym_path.display());
        info!("  {}", types_path.display());
        info!("  {}", xml_path.display());
        return Ok(());
    }

    if args.iter().any(|a| a == "--install-x11-xkb") {
        let root_dir = std::path::Path::new("/usr/share/X11/xkb");
        xkb_gen::install_x11_system_xkb(root_dir)?;
        info!("Installed native X11 XKB layout into {}", root_dir.display());
        return Ok(());
    }

    if args.iter().any(|a| a == "--uninstall-x11-xkb") {
        let root_dir = std::path::Path::new("/usr/share/X11/xkb");
        xkb_gen::uninstall_x11_system_xkb(root_dir)?;
        info!("Removed native X11 XKB layout from {}", root_dir.display());
        return Ok(());
    }

    if args.iter().any(|a| a == "--install-waydroid-keymap") {
        let waydroid_base = std::path::Path::new("/var/lib/waydroid");
        let overlays_enabled = xkb_gen::install_waydroid_keymap(waydroid_base)?;
        info!(
            "Installed Waydroid OverlayFS keymap into {}/overlay",
            waydroid_base.display()
        );
        if !overlays_enabled {
            warn!(
                "`mount_overlays = True` was NOT found in {}/waydroid.cfg",
                waydroid_base.display()
            );
        }
        info!("Restart Waydroid: `waydroid session stop && sudo systemctl restart waydroid-container`");
        return Ok(());
    }

    if args.iter().any(|a| a == "--uninstall-waydroid-keymap") {
        let waydroid_base = std::path::Path::new("/var/lib/waydroid");
        xkb_gen::uninstall_waydroid_keymap(waydroid_base)?;
        info!("Removed Waydroid OverlayFS keymap files from {}/overlay/system", waydroid_base.display());
        return Ok(());
    }

    let config = if let Some(pos) = args.iter().position(|a| a == "--config") {
        let path = PathBuf::from(args.get(pos + 1).expect("missing path after --config"));
        AppConfig::load_from_file(&path)?
    } else {
        let default_path = PathBuf::from("/etc/vi-uinput-ime/config.toml");
        if default_path.is_file() {
            AppConfig::load_from_file(&default_path).unwrap_or_else(|e| {
                warn!(
                    "Failed to load {}: {}; falling back to default config",
                    default_path.display(),
                    e
                );
                AppConfig::default()
            })
        } else {
            AppConfig::default()
        }
    };

    if args.iter().any(|a| a == "--list-devices") {
        let device_filter = DeviceFilter::new(
            config.general.device_include.clone(),
            config.general.device_exclude.clone(),
        );
        let devices = inspect_all_devices(&device_filter, &config.remote_inbound);
        print_device_diagnostics(&devices);
        return Ok(());
    }

    if args.iter().any(|a| a == "--ipc-bridge") {
        let socket_path = if let Some(pos) = args.iter().position(|a| a == "--ipc-socket") {
            PathBuf::from(args.get(pos + 1).expect("missing path after --ipc-socket"))
        } else {
            PathBuf::from(&config.general.ipc_socket_path)
        };
        return ipc::bridge::run_ipc_bridge(socket_path, &config).await;
    }

    if args.iter().any(|a| a == "--wayland-im") {
        #[cfg(feature = "wayland-im")]
        {
            return im::wayland_im::run_wayland_im(&config);
        }
        #[cfg(not(feature = "wayland-im"))]
        {
            eprintln!(
                "Error: `--wayland-im` requires building with the `wayland-im` feature.\n\
                 Rebuild with: cargo build --release --features wayland-im"
            );
            std::process::exit(1);
        }
    }

    if args.iter().any(|a| a == "--ibus-engine") {
        #[cfg(feature = "ibus")]
        {
            return im::ibus_engine::run_ibus_engine(&config).await;
        }
        #[cfg(not(feature = "ibus"))]
        {
            eprintln!(
                "Error: --ibus-engine requires the optional `ibus` Cargo feature.\n\
                 Rebuild with: cargo build --release --features ibus"
            );
            std::process::exit(1);
        }
    }

    let sink = UinputSink::create()?;
    let (emitter, _emitter_task) = spawn_fifo_emitter(sink, config.delays.default_ms);

    let (router_tx, mut router_rx) = mpsc::unbounded_channel::<RouterEvent>();
    let (dev_tx, mut dev_rx) = mpsc::unbounded_channel();
    let seen_devices: SeenDevices = Arc::new(Mutex::new(HashSet::new()));
    let device_filter = DeviceFilter::new(
        config.general.device_include.clone(),
        config.general.device_exclude.clone(),
    );
    spawn_hotplug_scanner(
        dev_tx,
        device_filter,
        config.remote_inbound.clone(),
        Arc::clone(&seen_devices),
    )?;

    let device_router_tx = router_tx.clone();
    let reader_seen = Arc::clone(&seen_devices);
    tokio::spawn(async move {
        while let Some(dev) = dev_rx.recv().await {
            spawn_device_reader(dev, device_router_tx.clone(), Arc::clone(&reader_seen));
        }
    });

    let ipc_socket_path = PathBuf::from(&config.general.ipc_socket_path);
    let _ipc_server = match ipc::bridge::spawn_ipc_server(&ipc_socket_path, router_tx.clone()) {
        Ok(handle) => Some(handle),
        Err(err) => {
            warn!(
                "Could not bind IPC socket '{}': {:#} (continuing with direct IPC fallback)",
                ipc_socket_path.display(),
                err
            );
            None
        }
    };

    ipc::spawn_active_window_monitor(
        router_tx.clone(),
        config.remote_inbound.x11_xtest_shadow_tap,
    );

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut router = ImeRouter::new(
        config.general.input_method,
        config.general.tone_style,
        config.general.enabled_on_start,
        config.hotkey.toggle,
    )
    .with_desktop_layout_sync(config.general.sync_desktop_layout)
    .with_auto_restore_non_vn(config.general.auto_restore_non_vn)
    // Start active when configured so GNOME/KDE Wayland (no window-focus IPC) work out of the box;
    // compositors with window-focus IPC (Hyprland/Sway/X11) override dynamically per window.
    .with_browser_autocomplete_fix(!config.general.browser_autocomplete_fix_apps.is_empty());

    write_state_file(&config.general.state_file, router.effective_enabled());

    info!(
        "vi-uinput-ime started (method={:?}, tone={:?}, toggle={:?}, sync_desktop_layout={}, auto_restore={}, browser_fix={}, active={}, delay={}ms, ipc={})",
        config.general.input_method,
        config.general.tone_style,
        config.hotkey.toggle,
        config.general.sync_desktop_layout,
        config.general.auto_restore_non_vn,
        !config.general.browser_autocomplete_fix_apps.is_empty(),
        router.effective_enabled(),
        config.delays.default_ms,
        config.general.ipc_socket_path
    );

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Received SIGINT — releasing keyboards and exiting.");
                emergency_ungrab_all();
                let _ = fs::remove_file(&ipc_socket_path);
                break;
            }
            _ = sigterm.recv() => {
                info!("Received SIGTERM — releasing keyboards and exiting.");
                emergency_ungrab_all();
                let _ = fs::remove_file(&ipc_socket_path);
                break;
            }
            Some(event) = router_rx.recv() => {
                match event {
                    RouterEvent::CapsLockSync(on) => {
                        router.sync_caps_lock(on);
                        emitter.enqueue(OutputItem::SyncCapsLock(on));
                    }
                    RouterEvent::LayoutStateChanged { active, layout_id } => {
                        if config.general.sync_desktop_layout {
                            let eff = router.set_desktop_layout_active(active);
                            write_state_file(&config.general.state_file, eff);
                            info!(
                                "Desktop layout '{}' -> IME {}",
                                layout_id,
                                if eff { "ACTIVE (VI)" } else { "PAUSED (PassThrough)" }
                            );
                        }
                    }
                    RouterEvent::IpcBridgeDisconnected => {
                        if let Some(eff) = router.on_ipc_bridge_disconnected() {
                            write_state_file(&config.general.state_file, eff);
                            info!("IPC bridge disconnected -> IME paused (PassThrough)");
                        }
                    }
                    RouterEvent::MouseReset | RouterEvent::WorkspaceChanged => {
                        router.clear_all();
                    }
                    RouterEvent::WindowFocusChanged { app_class, is_xwayland } => {
                        let prev_eff = router.effective_enabled();
                        let new_eff =
                            router.set_window_passthrough(config.is_passthrough_app(&app_class));
                        if new_eff != prev_eff {
                            write_state_file(&config.general.state_file, new_eff);
                            info!(
                                "Window '{}' -> IME {}",
                                app_class,
                                if new_eff { "ACTIVE (VI)" } else { "PAUSED (App PassThrough)" }
                            );
                        }
                        router.set_browser_autocomplete_fix(
                            config.is_browser_autocomplete_fix_app(&app_class),
                        );
                        let delay_ms = config.resolve_delay_ms(&app_class, is_xwayland);
                        emitter.set_delay_ms(delay_ms);
                    }
                    RouterEvent::RawKey { code, value } => {
                        let (items, toggled) = router.handle_raw_key(code, value);
                        if !items.is_empty() {
                            emitter.enqueue_batch(items);
                        }
                        if let Some(enabled) = toggled {
                            write_state_file(&config.general.state_file, enabled);
                            info!("Toggled IME -> {}", if enabled { "VI" } else { "EN" });
                        }
                    }
                    RouterEvent::RemoteShadowKey { code, value } => {
                        let items = router.handle_remote_shadow_key(code, value);
                        if !items.is_empty() {
                            let lead_ms = config.remote_inbound.xtest_lead_delay_ms;
                            if lead_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(lead_ms)).await;
                            }
                            emitter.enqueue_batch(items);
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_router_output(
        screen: &mut Vec<char>,
        virtual_held: &mut HashSet<Key>,
        items: &[OutputItem],
    ) {
        for item in items {
            match *item {
                OutputItem::SyncCapsLock(_) => {}
                OutputItem::Backspace => {
                    screen.pop();
                }
                OutputItem::EmptyChar => {
                    screen.push(xkb_gen::EMPTY_CHAR);
                }
                OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                    screen.push(c);
                }
                OutputItem::PassThrough { code, value } => {
                    if value == 1 {
                        virtual_held.insert(code);
                    } else if value == 0 {
                        virtual_held.remove(&code);
                    }
                    if value == 1 || value == 2 {
                        let shift = virtual_held.contains(&Key::KEY_LEFTSHIFT)
                            || virtual_held.contains(&Key::KEY_RIGHTSHIFT);
                        match code {
                            Key::KEY_SPACE => screen.push(' '),
                            Key::KEY_ENTER | Key::KEY_KPENTER => screen.push('\n'),
                            Key::KEY_TAB => screen.push('\t'),
                            Key::KEY_DOT => screen.push(if shift { '>' } else { '.' }),
                            Key::KEY_COMMA => screen.push(if shift { '<' } else { ',' }),
                            Key::KEY_BACKSPACE => {
                                screen.pop();
                            }
                            other => {
                                if let Some(ch) =
                                    key_to_ime_char(InputMethod::Vni, other, shift, false)
                                {
                                    screen.push(ch);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn tap_key(
        router: &mut ImeRouter,
        screen: &mut Vec<char>,
        virtual_held: &mut HashSet<Key>,
        code: Key,
    ) -> Vec<OutputItem> {
        let (down, _) = router.handle_raw_key(code, 1);
        apply_router_output(screen, virtual_held, &down);
        let (up, _) = router.handle_raw_key(code, 0);
        apply_router_output(screen, virtual_held, &up);
        down
    }

    #[test]
    fn ime_router_supports_both_telex_and_vni_modes() {
        let mut telex = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        let mut screen = Vec::new();
        let mut held = HashSet::new();
        for k in [
            Key::KEY_T, Key::KEY_I, Key::KEY_E, Key::KEY_E, Key::KEY_S, Key::KEY_N, Key::KEY_G,
            Key::KEY_SPACE,
            Key::KEY_2, Key::KEY_0, Key::KEY_2, Key::KEY_6,
        ] {
            tap_key(&mut telex, &mut screen, &mut held, k);
        }
        assert_eq!(screen.iter().collect::<String>(), "tiếng 2026");
        assert!(held.is_empty());

        let mut vni = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        screen.clear();
        for k in [
            Key::KEY_T, Key::KEY_I, Key::KEY_E, Key::KEY_6, Key::KEY_N, Key::KEY_G, Key::KEY_1,
            Key::KEY_SPACE,
            Key::KEY_2, Key::KEY_0, Key::KEY_2, Key::KEY_6,
        ] {
            tap_key(&mut vni, &mut screen, &mut held, k);
        }
        assert_eq!(screen.iter().collect::<String>(), "tiếng 2026");
        assert!(held.is_empty());
    }

    #[test]
    fn browser_autocomplete_fix_prepends_empty_char_only_on_transform_backspaces() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        let mut screen = Vec::new();
        let mut held = HashSet::new();

        // 1. Browser fix OFF: `te` + `s` emits `[Backspace, 'é']` (no EmptyChar)
        router.set_browser_autocomplete_fix(false);
        assert_eq!(
            tap_key(&mut router, &mut screen, &mut held, Key::KEY_T),
            vec![OutputItem::PassThrough { code: Key::KEY_T, value: 1 }]
        );
        assert_eq!(
            tap_key(&mut router, &mut screen, &mut held, Key::KEY_E),
            vec![OutputItem::PassThrough { code: Key::KEY_E, value: 1 }]
        );
        assert_eq!(
            tap_key(&mut router, &mut screen, &mut held, Key::KEY_S),
            vec![OutputItem::Backspace, OutputItem::VietnameseChar('é')]
        );
        router.clear_all();
        screen.clear();

        // 2. Browser fix ON: plain keys & physical Backspace get NO EmptyChar; transform gets [EmptyChar, BS]
        router.set_browser_autocomplete_fix(true);
        let t_out = tap_key(&mut router, &mut screen, &mut held, Key::KEY_T);
        assert_eq!(t_out, vec![OutputItem::PassThrough { code: Key::KEY_T, value: 1 }]);
        let e_out = tap_key(&mut router, &mut screen, &mut held, Key::KEY_E);
        assert_eq!(e_out, vec![OutputItem::PassThrough { code: Key::KEY_E, value: 1 }]);

        let s_out = tap_key(&mut router, &mut screen, &mut held, Key::KEY_S);
        assert_eq!(
            s_out,
            vec![
                OutputItem::EmptyChar,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('é'),
            ]
        );
        tap_key(&mut router, &mut screen, &mut held, Key::KEY_T);
        assert_eq!(screen.iter().collect::<String>(), "tét");

        // Physical Backspace must NOT emit EmptyChar
        let bs_out = tap_key(&mut router, &mut screen, &mut held, Key::KEY_BACKSPACE);
        assert!(!bs_out.contains(&OutputItem::EmptyChar));

        // 3. Simulate omnibox with inline selection `te|[st.com]` -> `s` -> `t` produces `tét`
        struct Omnibox {
            before: Vec<char>,
            selected: Vec<char>,
            after: Vec<char>,
        }
        impl Omnibox {
            fn apply(&mut self, items: &[OutputItem]) {
                for item in items {
                    match *item {
                        OutputItem::EmptyChar => {
                            self.selected.clear();
                            self.before.push(xkb_gen::EMPTY_CHAR);
                        }
                        OutputItem::Backspace => {
                            if !self.selected.is_empty() {
                                self.selected.clear();
                            } else {
                                self.before.pop();
                            }
                        }
                        OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                            self.selected.clear();
                            self.before.push(c);
                        }
                        OutputItem::PassThrough { code, value: 1 } => {
                            if let Some(ch) = key_to_ime_char(InputMethod::Telex, code, false, false) {
                                self.selected.clear();
                                self.before.push(ch);
                            }
                        }
                        _ => {}
                    }
                }
            }
            fn text(&self) -> String {
                self.before.iter().chain(&self.selected).chain(&self.after).collect()
            }
        }

        // Case A: Omnibox inline autocomplete `te|[st.com]`
        router.clear_all();
        let mut omnibox = Omnibox {
            before: vec![],
            selected: vec![],
            after: vec![],
        };
        for k in [Key::KEY_T, Key::KEY_E] {
            let (d, _) = router.handle_raw_key(k, 1);
            omnibox.apply(&d);
            router.handle_raw_key(k, 0);
        }
        omnibox.selected = "st.com".chars().collect();
        let (s_down, _) = router.handle_raw_key(Key::KEY_S, 1);
        omnibox.apply(&s_down);
        router.handle_raw_key(Key::KEY_S, 0);
        let (t_down, _) = router.handle_raw_key(Key::KEY_T, 1);
        omnibox.apply(&t_down);
        router.handle_raw_key(Key::KEY_T, 0);
        assert_eq!(omnibox.text(), "tét");

        // Case B: Normal mid-sentence edit `te|abc` (no selection) -> `tétabc` with zero stray EmptyChar
        router.clear_all();
        let mut normal_box = Omnibox {
            before: vec![],
            selected: vec![],
            after: "abc".chars().collect(),
        };
        for k in [Key::KEY_T, Key::KEY_E, Key::KEY_S, Key::KEY_T] {
            let (d, _) = router.handle_raw_key(k, 1);
            normal_box.apply(&d);
            router.handle_raw_key(k, 0);
        }
        assert_eq!(normal_box.text(), "tétabc");

        // Case C: GNOME/KDE Wayland startup (no WindowFocusChanged): `with_browser_autocomplete_fix(true)` is active immediately
        let mut wayland_router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_browser_autocomplete_fix(true);
        let mut scr = Vec::new();
        let mut h = HashSet::new();
        tap_key(&mut wayland_router, &mut scr, &mut h, Key::KEY_T);
        tap_key(&mut wayland_router, &mut scr, &mut h, Key::KEY_E);
        let out = tap_key(&mut wayland_router, &mut scr, &mut h, Key::KEY_S);
        assert_eq!(
            out,
            vec![
                OutputItem::EmptyChar,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('é'),
            ]
        );
    }

    #[test]
    fn router_separators_enter_tab_dot_flush_soft_invalid_and_restore_english() {
        for (term_key, expected) in [
            (Key::KEY_SPACE, "card "),
            (Key::KEY_DOT, "card."),
            (Key::KEY_ENTER, "card\n"),
            (Key::KEY_TAB, "card\t"),
        ] {
            let mut router = ImeRouter::new(
                InputMethod::Telex,
                ToneStyle::New,
                true,
                ToggleHotkey::None,
            );
            let mut screen = Vec::new();
            let mut held = HashSet::new();
            for k in [Key::KEY_C, Key::KEY_A, Key::KEY_R, Key::KEY_D] {
                tap_key(&mut router, &mut screen, &mut held, k);
            }
            assert_eq!(screen.iter().collect::<String>(), "cad");
            tap_key(&mut router, &mut screen, &mut held, term_key);
            assert_eq!(screen.iter().collect::<String>(), expected);
            assert!(held.is_empty());
        }
    }

    #[test]
    fn telex_router_never_sticks_digits_or_ctrl_shortcuts() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::CtrlSpace,
        );
        let mut virtual_held: HashSet<Key> = HashSet::new();

        let sequence = [
            (Key::KEY_1, 1), (Key::KEY_1, 0),
            (Key::KEY_2, 1), (Key::KEY_2, 2), (Key::KEY_2, 0),
            (Key::KEY_LEFTCTRL, 1), (Key::KEY_A, 1), (Key::KEY_LEFTCTRL, 0), (Key::KEY_A, 0),
            (Key::KEY_T, 1), (Key::KEY_T, 0),
            (Key::KEY_R, 1), (Key::KEY_R, 0),
            (Key::KEY_A, 1), (Key::KEY_A, 0),
            (Key::KEY_A, 1), (Key::KEY_A, 0),
            (Key::KEY_U, 1), (Key::KEY_U, 0),
        ];

        for (code, val) in sequence {
            let (items, _) = router.handle_raw_key(code, val);
            for item in items {
                if let OutputItem::PassThrough { code: c, value: v } = item {
                    if v == 1 {
                        virtual_held.insert(c);
                    } else if v == 0 {
                        virtual_held.remove(&c);
                    }
                }
            }
        }

        assert!(virtual_held.is_empty());
        assert!(router.passthrough_held.is_empty());
    }

    #[test]
    fn vni_router_types_numbers_and_never_sticks_keys() {
        let mut router = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::CtrlSpace,
        );
        let mut virtual_held: HashSet<Key> = HashSet::new();
        let mut emitted_digits = 0usize;

        let sequence = [
            (Key::KEY_1, 1), (Key::KEY_1, 0),
            (Key::KEY_2, 1), (Key::KEY_2, 2), (Key::KEY_2, 0),
            (Key::KEY_3, 1), (Key::KEY_3, 0),
            (Key::KEY_B, 1), (Key::KEY_B, 0),
            (Key::KEY_1, 1), (Key::KEY_1, 0),
            (Key::KEY_T, 1), (Key::KEY_T, 0),
            (Key::KEY_R, 1), (Key::KEY_R, 0),
            (Key::KEY_A, 1), (Key::KEY_A, 0),
            (Key::KEY_6, 1), (Key::KEY_6, 2), (Key::KEY_6, 0),
            (Key::KEY_U, 1), (Key::KEY_U, 0),
            (Key::KEY_SPACE, 1), (Key::KEY_SPACE, 0),
            (Key::KEY_A, 1), (Key::KEY_A, 0),
            (Key::KEY_1, 1), (Key::KEY_1, 0),
            (Key::KEY_1, 1), (Key::KEY_1, 0),
            (Key::KEY_LEFTSHIFT, 1), (Key::KEY_1, 1), (Key::KEY_LEFTSHIFT, 0), (Key::KEY_1, 0),
            (Key::KEY_LEFTCTRL, 1), (Key::KEY_A, 1), (Key::KEY_LEFTCTRL, 0), (Key::KEY_A, 0),
        ];

        for (code, val) in sequence {
            let (items, _) = router.handle_raw_key(code, val);
            for item in items {
                match item {
                    OutputItem::PassThrough { code: c, value: v } => {
                        if v == 1 {
                            virtual_held.insert(c);
                            if matches!(c, Key::KEY_1 | Key::KEY_2 | Key::KEY_3) {
                                emitted_digits += 1;
                            }
                        } else if v == 0 {
                            virtual_held.remove(&c);
                        }
                    }
                    OutputItem::AsciiChar(ch) if ch.is_ascii_digit() => {
                        emitted_digits += 1;
                    }
                    _ => {}
                }
            }
        }

        assert_eq!(emitted_digits, 6);
        assert!(virtual_held.is_empty());
        assert!(router.passthrough_held.is_empty());
    }

    #[test]
    fn router_history_restore_with_held_bs_repeat_for_telex_and_vni() {
        // Telex
        let mut telex = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::CtrlSpace,
        );
        let mut screen = Vec::new();
        let mut held = HashSet::new();

        let (items, _) = telex.handle_raw_key(Key::KEY_LEFTSHIFT, 1);
        apply_router_output(&mut screen, &mut held, &items);
        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_T);
        let (items, _) = telex.handle_raw_key(Key::KEY_LEFTSHIFT, 0);
        apply_router_output(&mut screen, &mut held, &items);
        for k in [Key::KEY_O, Key::KEY_O, Key::KEY_I, Key::KEY_SPACE] {
            tap_key(&mut telex, &mut screen, &mut held, k);
        }
        let (items, _) = telex.handle_raw_key(Key::KEY_LEFTSHIFT, 1);
        apply_router_output(&mut screen, &mut held, &items);
        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_N);
        let (items, _) = telex.handle_raw_key(Key::KEY_LEFTSHIFT, 0);
        apply_router_output(&mut screen, &mut held, &items);
        for k in [Key::KEY_A, Key::KEY_W, Key::KEY_N, Key::KEY_G] {
            tap_key(&mut telex, &mut screen, &mut held, k);
        }
        assert_eq!(screen.iter().collect::<String>(), "Tôi Năng");

        let (items, _) = telex.handle_raw_key(Key::KEY_BACKSPACE, 1);
        apply_router_output(&mut screen, &mut held, &items);
        for _ in 0..4 {
            let (items, _) = telex.handle_raw_key(Key::KEY_BACKSPACE, 2);
            apply_router_output(&mut screen, &mut held, &items);
        }
        let (items, _) = telex.handle_raw_key(Key::KEY_BACKSPACE, 0);
        apply_router_output(&mut screen, &mut held, &items);
        assert_eq!(screen.iter().collect::<String>(), "Tôi");

        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_S);
        assert_eq!(screen.iter().collect::<String>(), "Tối");

        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_SPACE);
        assert_eq!(telex.engine.history_len(), 2);
        telex.clear_all();
        assert_eq!(telex.engine.history_len(), 0);

        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_BACKSPACE);
        let batch = tap_key(&mut telex, &mut screen, &mut held, Key::KEY_A);
        assert_eq!(batch, vec![OutputItem::PassThrough { code: Key::KEY_A, value: 1 }]);
        assert_eq!(screen.iter().collect::<String>(), "Tốia");

        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_SPACE);
        assert!(telex.engine.history_len() > 0);
        let (items, _) = telex.handle_raw_key(Key::KEY_LEFTCTRL, 1);
        apply_router_output(&mut screen, &mut held, &items);
        tap_key(&mut telex, &mut screen, &mut held, Key::KEY_BACKSPACE);
        let (items, _) = telex.handle_raw_key(Key::KEY_LEFTCTRL, 0);
        apply_router_output(&mut screen, &mut held, &items);
        assert_eq!(telex.engine.history_len(), 0);
        assert!(held.is_empty());

        // VNI
        let mut vni = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::CtrlSpace,
        );
        screen.clear();
        let (items, _) = vni.handle_raw_key(Key::KEY_LEFTSHIFT, 1);
        apply_router_output(&mut screen, &mut held, &items);
        tap_key(&mut vni, &mut screen, &mut held, Key::KEY_T);
        let (items, _) = vni.handle_raw_key(Key::KEY_LEFTSHIFT, 0);
        apply_router_output(&mut screen, &mut held, &items);
        for k in [Key::KEY_O, Key::KEY_6, Key::KEY_I, Key::KEY_SPACE] {
            tap_key(&mut vni, &mut screen, &mut held, k);
        }
        let (items, _) = vni.handle_raw_key(Key::KEY_LEFTSHIFT, 1);
        apply_router_output(&mut screen, &mut held, &items);
        tap_key(&mut vni, &mut screen, &mut held, Key::KEY_N);
        let (items, _) = vni.handle_raw_key(Key::KEY_LEFTSHIFT, 0);
        apply_router_output(&mut screen, &mut held, &items);
        for k in [Key::KEY_A, Key::KEY_8, Key::KEY_N, Key::KEY_G] {
            tap_key(&mut vni, &mut screen, &mut held, k);
        }
        assert_eq!(screen.iter().collect::<String>(), "Tôi Năng");

        let (items, _) = vni.handle_raw_key(Key::KEY_BACKSPACE, 1);
        apply_router_output(&mut screen, &mut held, &items);
        for _ in 0..4 {
            let (items, _) = vni.handle_raw_key(Key::KEY_BACKSPACE, 2);
            apply_router_output(&mut screen, &mut held, &items);
        }
        let (items, _) = vni.handle_raw_key(Key::KEY_BACKSPACE, 0);
        apply_router_output(&mut screen, &mut held, &items);
        assert_eq!(screen.iter().collect::<String>(), "Tôi");

        tap_key(&mut vni, &mut screen, &mut held, Key::KEY_1);
        assert_eq!(screen.iter().collect::<String>(), "Tối");

        tap_key(&mut vni, &mut screen, &mut held, Key::KEY_SPACE);
        vni.clear_all();
        tap_key(&mut vni, &mut screen, &mut held, Key::KEY_BACKSPACE);
        let batch = tap_key(&mut vni, &mut screen, &mut held, Key::KEY_6);
        assert_eq!(batch, vec![OutputItem::PassThrough { code: Key::KEY_6, value: 1 }]);
        assert_eq!(screen.iter().collect::<String>(), "Tối6");
        assert!(held.is_empty());
    }

    #[test]
    fn super_space_toggles_ime_swallows_space_and_emits_f24_tap() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::SuperSpace,
        );
        let mut screen = Vec::new();
        let mut held = HashSet::new();

        let (meta_down, toggled) = router.handle_raw_key(Key::KEY_LEFTMETA, 1);
        assert_eq!(toggled, None);
        apply_router_output(&mut screen, &mut held, &meta_down);

        let (space_down, toggled) = router.handle_raw_key(Key::KEY_SPACE, 1);
        assert_eq!(toggled, Some(false));
        assert!(!router.effective_enabled());
        assert_eq!(
            space_down,
            vec![
                OutputItem::PassThrough { code: Key::KEY_F24, value: 1 },
                OutputItem::PassThrough { code: Key::KEY_F24, value: 0 },
            ]
        );
        apply_router_output(&mut screen, &mut held, &space_down);

        let (space_up, _) = router.handle_raw_key(Key::KEY_SPACE, 0);
        assert!(space_up.is_empty());
        let (meta_up, _) = router.handle_raw_key(Key::KEY_LEFTMETA, 0);
        apply_router_output(&mut screen, &mut held, &meta_up);

        assert!(screen.is_empty());
        assert!(held.is_empty());

        let mut ctrl_router = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::CtrlSpace,
        );
        ctrl_router.handle_raw_key(Key::KEY_LEFTCTRL, 1);
        let (ctrl_space_down, toggled) = ctrl_router.handle_raw_key(Key::KEY_SPACE, 1);
        assert_eq!(toggled, Some(false));
        assert!(ctrl_space_down.is_empty());
    }

    #[test]
    fn desktop_layout_sync_pauses_to_passthrough_and_toggle_none_never_swallows_shortcuts() {
        for method in [InputMethod::Telex, InputMethod::Vni] {
            let mut router = ImeRouter::new(method, ToneStyle::New, true, ToggleHotkey::None)
                .with_desktop_layout_sync(true);
            let mut screen = Vec::new();
            let mut held = HashSet::new();

            assert!(!router.effective_enabled());

            for modifier in [Key::KEY_LEFTMETA, Key::KEY_LEFTCTRL] {
                let (m_down, t1) = router.handle_raw_key(modifier, 1);
                assert_eq!(t1, None);
                apply_router_output(&mut screen, &mut held, &m_down);

                let (sp_down, t2) = router.handle_raw_key(Key::KEY_SPACE, 1);
                assert_eq!(t2, None);
                assert_eq!(sp_down, vec![OutputItem::PassThrough { code: Key::KEY_SPACE, value: 1 }]);
                apply_router_output(&mut screen, &mut held, &sp_down);

                let (sp_up, _) = router.handle_raw_key(Key::KEY_SPACE, 0);
                apply_router_output(&mut screen, &mut held, &sp_up);
                let (m_up, _) = router.handle_raw_key(modifier, 0);
                apply_router_output(&mut screen, &mut held, &m_up);
            }
            screen.clear();

            assert!(router.set_desktop_layout_active(true));
            let keys = match method {
                InputMethod::Telex => [Key::KEY_S, Key::KEY_U, Key::KEY_A, Key::KEY_W, Key::KEY_R],
                InputMethod::Vni => [Key::KEY_S, Key::KEY_U, Key::KEY_A, Key::KEY_7, Key::KEY_3],
            };
            for k in keys {
                tap_key(&mut router, &mut screen, &mut held, k);
            }
            assert_eq!(screen.iter().collect::<String>(), "sửa");

            assert!(!router.set_desktop_layout_active(false));
            assert!(router.set_desktop_layout_active(true));
            assert_eq!(router.on_ipc_bridge_disconnected(), Some(false));
            assert!(!router.effective_enabled());
            assert!(held.is_empty());
        }
    }

    #[test]
    fn router_space_enqueues_auto_restore_strictly_before_space_passthrough() {
        let mut telex = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_auto_restore_non_vn(true);
        let mut screen = Vec::new();
        let mut held = HashSet::new();

        for k in [Key::KEY_P, Key::KEY_O, Key::KEY_R, Key::KEY_T] {
            tap_key(&mut telex, &mut screen, &mut held, k);
        }
        assert_eq!(screen.iter().collect::<String>(), "pỏt");
        let space_batch = tap_key(&mut telex, &mut screen, &mut held, Key::KEY_SPACE);
        assert_eq!(
            space_batch,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::AsciiChar('o'),
                OutputItem::AsciiChar('r'),
                OutputItem::AsciiChar('t'),
                OutputItem::PassThrough { code: Key::KEY_SPACE, value: 1 },
            ]
        );
        assert_eq!(screen.iter().collect::<String>(), "port ");

        let mut vni = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_auto_restore_non_vn(true);
        screen.clear();
        for k in [Key::KEY_P, Key::KEY_O, Key::KEY_3, Key::KEY_T] {
            tap_key(&mut vni, &mut screen, &mut held, k);
        }
        assert_eq!(screen.iter().collect::<String>(), "pỏt");
        let space_batch = tap_key(&mut vni, &mut screen, &mut held, Key::KEY_SPACE);
        assert_eq!(
            space_batch,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::AsciiChar('o'),
                OutputItem::AsciiChar('3'),
                OutputItem::AsciiChar('t'),
                OutputItem::PassThrough { code: Key::KEY_SPACE, value: 1 },
            ]
        );
        assert_eq!(screen.iter().collect::<String>(), "po3t ");
        assert!(held.is_empty());
    }

    #[test]
    fn game_wasd_holds_and_hotbar_digits_stay_smooth_in_telex_and_vni() {
        // Telex WASD holds + diagonal + instant diagonal repeat promotion
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        let mut screen = Vec::new();
        let mut held = HashSet::new();
        let t0 = Instant::now();

        for (idx, k) in [Key::KEY_W, Key::KEY_A, Key::KEY_S, Key::KEY_D]
            .into_iter()
            .enumerate()
        {
            let base = t0 + Duration::from_secs(idx as u64);
            let (down, _) = router.handle_raw_key_at(k, 1, base);
            assert_eq!(down, vec![OutputItem::PassThrough { code: k, value: 1 }]);
            apply_router_output(&mut screen, &mut held, &down);
            assert!(held.contains(&k));

            for tick in 1..=5 {
                let (rep, _) = router.handle_raw_key_at(
                    k,
                    2,
                    base + Duration::from_millis(250 + tick * 33),
                );
                assert_eq!(rep, vec![OutputItem::PassThrough { code: k, value: 2 }]);
            }

            let (up, _) = router.handle_raw_key_at(k, 0, base + Duration::from_millis(500));
            assert_eq!(up, vec![OutputItem::PassThrough { code: k, value: 0 }]);
            apply_router_output(&mut screen, &mut held, &up);
            assert!(!held.contains(&k));
        }

        let t_diag = t0 + Duration::from_secs(10);
        let (a_down, _) = router.handle_raw_key_at(Key::KEY_A, 1, t_diag);
        apply_router_output(&mut screen, &mut held, &a_down);
        let (w_down, _) =
            router.handle_raw_key_at(Key::KEY_W, 1, t_diag + Duration::from_millis(250));
        assert_eq!(w_down, vec![OutputItem::PassThrough { code: Key::KEY_W, value: 1 }]);
        apply_router_output(&mut screen, &mut held, &w_down);
        let (a_up, _) =
            router.handle_raw_key_at(Key::KEY_A, 0, t_diag + Duration::from_millis(400));
        apply_router_output(&mut screen, &mut held, &a_up);
        let (w_up, _) =
            router.handle_raw_key_at(Key::KEY_W, 0, t_diag + Duration::from_millis(420));
        apply_router_output(&mut screen, &mut held, &w_up);

        let t_inst = t0 + Duration::from_secs(20);
        let (ia_down, _) = router.handle_raw_key_at(Key::KEY_A, 1, t_inst);
        apply_router_output(&mut screen, &mut held, &ia_down);
        let (iw_down, _) =
            router.handle_raw_key_at(Key::KEY_W, 1, t_inst + Duration::from_millis(20));
        apply_router_output(&mut screen, &mut held, &iw_down);
        let (iw_rep, _) =
            router.handle_raw_key_at(Key::KEY_W, 2, t_inst + Duration::from_millis(270));
        assert_eq!(iw_rep, vec![OutputItem::PassThrough { code: Key::KEY_W, value: 1 }]);
        apply_router_output(&mut screen, &mut held, &iw_rep);
        let (ia_up, _) =
            router.handle_raw_key_at(Key::KEY_A, 0, t_inst + Duration::from_millis(500));
        apply_router_output(&mut screen, &mut held, &ia_up);
        let (iw_up, _) =
            router.handle_raw_key_at(Key::KEY_W, 0, t_inst + Duration::from_millis(510));
        apply_router_output(&mut screen, &mut held, &iw_up);
        assert!(held.is_empty());

        // VNI hotbar digit while holding A >= 200ms passes straight through
        let mut vni = ImeRouter::new(InputMethod::Vni, ToneStyle::New, true, ToggleHotkey::None);
        let (a_down, _) = vni.handle_raw_key_at(Key::KEY_A, 1, t0);
        apply_router_output(&mut screen, &mut held, &a_down);
        let (k1_down, _) = vni.handle_raw_key_at(Key::KEY_1, 1, t0 + Duration::from_millis(250));
        assert_eq!(k1_down, vec![OutputItem::PassThrough { code: Key::KEY_1, value: 1 }]);
        apply_router_output(&mut screen, &mut held, &k1_down);
        let (k1_up, _) = vni.handle_raw_key_at(Key::KEY_1, 0, t0 + Duration::from_millis(300));
        apply_router_output(&mut screen, &mut held, &k1_up);
        let (a_up, _) = vni.handle_raw_key_at(Key::KEY_A, 0, t0 + Duration::from_millis(400));
        apply_router_output(&mut screen, &mut held, &a_up);
        assert!(held.is_empty());
    }

    #[test]
    fn fast_typing_rollover_and_long_backspace_history_restore_still_work() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        let mut screen = Vec::new();
        let mut held = HashSet::new();
        let t0 = Instant::now();

        for (k, down_ms, up_ms) in [
            (Key::KEY_T, 0, 60),
            (Key::KEY_O, 40, 100),
            (Key::KEY_A, 80, 140),
        ] {
            let (d, _) = router.handle_raw_key_at(k, 1, t0 + Duration::from_millis(down_ms));
            apply_router_output(&mut screen, &mut held, &d);
            let (u, _) = router.handle_raw_key_at(k, 0, t0 + Duration::from_millis(up_ms));
            apply_router_output(&mut screen, &mut held, &u);
        }
        let (n_down, _) = router.handle_raw_key_at(Key::KEY_N, 1, t0 + Duration::from_millis(150));
        apply_router_output(&mut screen, &mut held, &n_down);
        let (s_down, _) = router.handle_raw_key_at(Key::KEY_S, 1, t0 + Duration::from_millis(180));
        apply_router_output(&mut screen, &mut held, &s_down);
        let (n_up, _) = router.handle_raw_key_at(Key::KEY_N, 0, t0 + Duration::from_millis(200));
        apply_router_output(&mut screen, &mut held, &n_up);
        let (s_up, _) = router.handle_raw_key_at(Key::KEY_S, 0, t0 + Duration::from_millis(210));
        apply_router_output(&mut screen, &mut held, &s_up);
        assert_eq!(screen.iter().collect::<String>(), "toán");

        for (i, k) in [Key::KEY_SPACE, Key::KEY_A, Key::KEY_B].into_iter().enumerate() {
            let base = t0 + Duration::from_millis(250 + i as u64 * 40);
            let (d, _) = router.handle_raw_key_at(k, 1, base);
            apply_router_output(&mut screen, &mut held, &d);
            let (u, _) = router.handle_raw_key_at(k, 0, base + Duration::from_millis(30));
            apply_router_output(&mut screen, &mut held, &u);
        }
        assert_eq!(screen.iter().collect::<String>(), "toán ab");

        let bs_start = t0 + Duration::from_millis(500);
        let (bs1, _) = router.handle_raw_key_at(Key::KEY_BACKSPACE, 1, bs_start);
        apply_router_output(&mut screen, &mut held, &bs1);
        let (bs2, _) =
            router.handle_raw_key_at(Key::KEY_BACKSPACE, 2, bs_start + Duration::from_millis(250));
        apply_router_output(&mut screen, &mut held, &bs2);
        let (bs3, _) =
            router.handle_raw_key_at(Key::KEY_BACKSPACE, 2, bs_start + Duration::from_millis(300));
        apply_router_output(&mut screen, &mut held, &bs3);
        let (bs_up, _) =
            router.handle_raw_key_at(Key::KEY_BACKSPACE, 0, bs_start + Duration::from_millis(400));
        apply_router_output(&mut screen, &mut held, &bs_up);
        assert_eq!(screen.iter().collect::<String>(), "toán");

        let (z_down, _) =
            router.handle_raw_key_at(Key::KEY_Z, 1, bs_start + Duration::from_millis(450));
        apply_router_output(&mut screen, &mut held, &z_down);
        let (z_up, _) =
            router.handle_raw_key_at(Key::KEY_Z, 0, bs_start + Duration::from_millis(480));
        apply_router_output(&mut screen, &mut held, &z_up);
        assert_eq!(screen.iter().collect::<String>(), "toan");

        assert!(!router.set_window_passthrough(true));
        let (d, _) = router.handle_raw_key(Key::KEY_A, 1);
        assert_eq!(d, vec![OutputItem::PassThrough { code: Key::KEY_A, value: 1 }]);
        let (u, _) = router.handle_raw_key(Key::KEY_A, 0);
        assert_eq!(u, vec![OutputItem::PassThrough { code: Key::KEY_A, value: 0 }]);
        assert!(router.set_window_passthrough(false));
        assert!(held.is_empty());
    }

    fn apply_output_to_screen(screen: &mut String, items: &[OutputItem]) {
        for item in items {
            match *item {
                OutputItem::Backspace => {
                    screen.pop();
                }
                OutputItem::EmptyChar => {
                    screen.push(xkb_gen::EMPTY_CHAR);
                }
                OutputItem::VietnameseChar(c) | OutputItem::AsciiChar(c) => {
                    screen.push(c);
                }
                OutputItem::SyncCapsLock(_) | OutputItem::PassThrough { .. } => {}
            }
        }
    }

    fn xtest_tap_key(
        router: &mut ImeRouter,
        screen: &mut String,
        code: Key,
    ) -> Vec<OutputItem> {
        // 1. Simulate XTest raw key landing directly in the X11 app first.
        match code {
            Key::KEY_BACKSPACE => {
                screen.pop();
            }
            Key::KEY_SPACE => {
                screen.push(' ');
            }
            Key::KEY_ENTER | Key::KEY_KPENTER => {
                screen.push('\n');
            }
            Key::KEY_TAB => {
                screen.push('\t');
            }
            other => {
                if let Some(ch) = key_to_ime_char(
                    InputMethod::Vni,
                    other,
                    router.mods.shift(),
                    router.mods.caps_lock,
                )
                .or_else(|| key_to_terminator_char(other, router.mods.shift()))
                {
                    screen.push(ch);
                }
            }
        }

        // 2. Shadow-Tap observes XTest press & emits corrective diff (if any).
        let out = router.handle_remote_shadow_key(code, 1);
        apply_output_to_screen(screen, &out);

        // 3. XTest release must never emit anything.
        let release_out = router.handle_remote_shadow_key(code, 0);
        assert!(release_out.is_empty());

        out
    }

    #[test]
    fn remote_shadow_tap_telex_toans_zero_overhead_until_tone() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        let mut screen = String::new();

        for k in [Key::KEY_T, Key::KEY_O, Key::KEY_A, Key::KEY_N] {
            let out = xtest_tap_key(&mut router, &mut screen, k);
            assert!(out.is_empty(), "raw letter {:?} should emit empty batch", k);
        }
        assert_eq!(screen, "toan");

        let tone_out = xtest_tap_key(&mut router, &mut screen, Key::KEY_S);
        assert_eq!(
            tone_out,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('á'),
                OutputItem::AsciiChar('n'),
            ]
        );
        assert_eq!(screen, "toán");
    }

    #[test]
    fn remote_shadow_tap_auto_restore_on_space_and_punctuation() {
        // Telex: p-o-r-t-Space -> "port "
        let mut telex = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_auto_restore_non_vn(true);
        let mut screen = String::new();
        for k in [Key::KEY_P, Key::KEY_O, Key::KEY_R, Key::KEY_T] {
            xtest_tap_key(&mut telex, &mut screen, k);
        }
        assert_eq!(screen, "pỏt");
        let space_out = xtest_tap_key(&mut telex, &mut screen, Key::KEY_SPACE);
        assert_eq!(
            space_out,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::AsciiChar('o'),
                OutputItem::AsciiChar('r'),
                OutputItem::AsciiChar('t'),
                OutputItem::AsciiChar(' '),
            ]
        );
        assert_eq!(screen, "port ");

        // Punctuation auto-restore: p-o-r-t-. -> "port."
        screen.clear();
        for k in [Key::KEY_P, Key::KEY_O, Key::KEY_R, Key::KEY_T, Key::KEY_DOT] {
            xtest_tap_key(&mut telex, &mut screen, k);
        }
        assert_eq!(screen, "port.");

        // VNI auto-restore: p-o-3-t-Space -> "po3t "
        let mut vni = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_auto_restore_non_vn(true);
        screen.clear();
        for k in [Key::KEY_P, Key::KEY_O, Key::KEY_3, Key::KEY_T, Key::KEY_SPACE] {
            xtest_tap_key(&mut vni, &mut screen, k);
        }
        assert_eq!(screen, "po3t ");
    }

    #[test]
    fn remote_shadow_tap_two_stage_soft_invalid_backspace_restores_without_extra_bs() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_auto_restore_non_vn(true);
        let mut screen = String::new();

        for k in [
            Key::KEY_T,
            Key::KEY_H,
            Key::KEY_A,
            Key::KEY_A,
            Key::KEY_N,
            Key::KEY_F,
            Key::KEY_M,
        ] {
            xtest_tap_key(&mut router, &mut screen, k);
        }
        assert_eq!(screen, "thanm");

        // XTest Backspace already erased 'm' leaving "than"; Shadow-Tap must ONLY emit [BS, BS, 'ầ', 'n'].
        let bs_out = xtest_tap_key(&mut router, &mut screen, Key::KEY_BACKSPACE);
        assert_eq!(
            bs_out,
            vec![
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('ầ'),
                OutputItem::AsciiChar('n'),
            ]
        );
        assert_eq!(screen, "thần");
    }

    #[test]
    fn remote_shadow_tap_gioii_backspace_unlocks_and_applies_tone() {
        let mut router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_auto_restore_non_vn(true);
        let mut screen = String::new();

        for k in [Key::KEY_G, Key::KEY_I, Key::KEY_O, Key::KEY_I, Key::KEY_I] {
            xtest_tap_key(&mut router, &mut screen, k);
        }
        assert_eq!(screen, "gioii");

        let bs_out = xtest_tap_key(&mut router, &mut screen, Key::KEY_BACKSPACE);
        assert!(bs_out.is_empty());
        assert_eq!(screen, "gioi");

        xtest_tap_key(&mut router, &mut screen, Key::KEY_R);
        assert_eq!(screen, "giỏi");
    }

    #[test]
    fn remote_shadow_tap_history_backspace_vni_undo_and_browser_fix() {
        // 1. Backspace across space restores word history without re-typing the word.
        let mut telex = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        let mut screen = String::new();
        for k in [
            Key::KEY_T,
            Key::KEY_O,
            Key::KEY_A,
            Key::KEY_N,
            Key::KEY_S,
            Key::KEY_SPACE,
        ] {
            xtest_tap_key(&mut telex, &mut screen, k);
        }
        assert_eq!(screen, "toán ");
        let bs_space = xtest_tap_key(&mut telex, &mut screen, Key::KEY_BACKSPACE);
        assert!(bs_space.is_empty());
        assert_eq!(screen, "toán");
        // Now 'z' removes tone on the restored word.
        xtest_tap_key(&mut telex, &mut screen, Key::KEY_Z);
        assert_eq!(screen, "toan");

        // 2. VNI double-digit undo (`a-1-1` -> "a1") and non-matching digit (`b-1` -> "b1").
        let mut vni = ImeRouter::new(
            InputMethod::Vni,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        );
        screen.clear();
        for k in [Key::KEY_A, Key::KEY_1, Key::KEY_1, Key::KEY_SPACE, Key::KEY_B, Key::KEY_1] {
            xtest_tap_key(&mut vni, &mut screen, k);
        }
        assert_eq!(screen, "a1 b1");

        // 3. Browser autocomplete fix prepends [EmptyChar, BS] on transform, not on raw letters or BS.
        let mut browser_router = ImeRouter::new(
            InputMethod::Telex,
            ToneStyle::New,
            true,
            ToggleHotkey::None,
        )
        .with_browser_autocomplete_fix(true);
        screen.clear();
        assert!(xtest_tap_key(&mut browser_router, &mut screen, Key::KEY_T).is_empty());
        assert!(xtest_tap_key(&mut browser_router, &mut screen, Key::KEY_E).is_empty());
        let s_out = xtest_tap_key(&mut browser_router, &mut screen, Key::KEY_S);
        assert_eq!(
            s_out,
            vec![
                OutputItem::EmptyChar,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::Backspace,
                OutputItem::VietnameseChar('é'),
            ]
        );
        assert_eq!(screen, "té");

        // 4. Modifier shortcuts clear buffer and emit nothing.
        assert!(browser_router
            .handle_remote_shadow_key(Key::KEY_LEFTCTRL, 1)
            .is_empty());
        assert!(browser_router
            .handle_remote_shadow_key(Key::KEY_C, 1)
            .is_empty());
        assert!(browser_router
            .handle_remote_shadow_key(Key::KEY_C, 0)
            .is_empty());
        assert!(browser_router
            .handle_remote_shadow_key(Key::KEY_LEFTCTRL, 0)
            .is_empty());
        assert_eq!(browser_router.engine.current_word(), "");
    }
}
