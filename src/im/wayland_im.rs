//! Native Wayland Input Method v2 adapter (`--wayland-im`).
//!
//! Uses `zwp_input_method_manager_v2` (`zwp_input_method_v2` + `zwp_input_method_keyboard_grab_v2`)
//! and `zwp_virtual_keyboard_manager_v1` (`zwp_virtual_keyboard_v1`) to deliver Vietnamese UTF-8
//! directly to Wayland compositors (Hyprland, Sway, wlroots, KWin, WayVNC, KDE krdp, RustDesk)
//! without requiring any custom XKB `vi_uinput` layout.

use crate::config::{AppConfig, ToggleHotkey};
use crate::im::common::{
    keysym, matches_toggle_hotkey, ImCommitMode, ImEngineSession, ImKeyOutcome, ImModifiers,
};
use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::ffi::c_char;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{debug, info, warn};
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGINT, handle_shutdown_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handle_shutdown_signal as *const () as libc::sighandler_t);
    }
}

/// Content purpose numeric values from `zwp_text_input_v3::ContentPurpose`.
/// Automatically pauses Vietnamese composition in sensitive/numeric fields.
pub(crate) fn should_pause_for_purpose(purpose: u32) -> bool {
    // 2 = Digits, 3 = Number, 7 = Password, 8 = Pin
    matches!(purpose, 2 | 3 | 7 | 8)
}

/// Compute the UTF-8 byte length of the `delete_chars` Unicode scalar values immediately
/// preceding `cursor_byte` inside `surrounding_text`.
pub(crate) fn utf8_bytes_before_cursor(
    surrounding_text: &str,
    cursor_byte: u32,
    delete_chars: usize,
) -> u32 {
    if delete_chars == 0 {
        return 0;
    }
    if surrounding_text.is_empty() {
        return delete_chars as u32;
    }
    let mut end = (cursor_byte as usize).min(surrounding_text.len());
    while end > 0 && !surrounding_text.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &surrounding_text[..end];
    let bytes: usize = prefix
        .chars()
        .rev()
        .take(delete_chars)
        .map(char::len_utf8)
        .sum();
    bytes as u32
}

/// Read `size` bytes from `fd` at offset 0 using `pread` so the shared file offset is untouched.
fn pread_fd_bytes(fd: &OwnedFd, size: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; size];
    let mut offset = 0usize;
    while offset < size {
        let n = unsafe {
            libc::pread(
                fd.as_raw_fd(),
                buf[offset..].as_mut_ptr().cast(),
                size - offset,
                offset as libc::off_t,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            buf.truncate(offset);
            break;
        }
        offset += n as usize;
    }
    Ok(buf)
}

/// RAII wrapper around dynamically loaded `libxkbcommon` keymap & state.
struct XkbKeymapState {
    xkb: &'static xkbcommon_dl::XkbCommon,
    ctx: *mut xkbcommon_dl::xkb_context,
    keymap: *mut xkbcommon_dl::xkb_keymap,
    state: *mut xkbcommon_dl::xkb_state,
}

impl XkbKeymapState {
    fn from_buffer(mut bytes: Vec<u8>) -> Option<Self> {
        let xkb = xkbcommon_dl::xkbcommon_option()?;
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        if bytes.is_empty() {
            return None;
        }
        unsafe {
            let ctx = (xkb.xkb_context_new)(
                xkbcommon_dl::xkb_context_flags::XKB_CONTEXT_NO_FLAGS,
            );
            if ctx.is_null() {
                return None;
            }
            let keymap = (xkb.xkb_keymap_new_from_buffer)(
                ctx,
                bytes.as_ptr().cast::<c_char>(),
                bytes.len(),
                xkbcommon_dl::xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkbcommon_dl::xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (xkb.xkb_context_unref)(ctx);
                return None;
            }
            let state = (xkb.xkb_state_new)(keymap);
            if state.is_null() {
                (xkb.xkb_keymap_unref)(keymap);
                (xkb.xkb_context_unref)(ctx);
                return None;
            }
            Some(Self {
                xkb,
                ctx,
                keymap,
                state,
            })
        }
    }

    fn update_mask(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) -> ImModifiers {
        unsafe {
            (self.xkb.xkb_state_update_mask)(
                self.state, depressed, latched, locked, 0, 0, group,
            );
            let active = |name: &[u8]| -> bool {
                (self.xkb.xkb_state_mod_name_is_active)(
                    self.state,
                    name.as_ptr().cast::<c_char>(),
                    xkbcommon_dl::xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
                ) == 1
            };
            ImModifiers {
                shift: active(xkbcommon_dl::XKB_MOD_NAME_SHIFT),
                caps_lock: active(xkbcommon_dl::XKB_MOD_NAME_CAPS),
                ctrl: active(xkbcommon_dl::XKB_MOD_NAME_CTRL),
                alt: active(xkbcommon_dl::XKB_MOD_NAME_ALT),
                super_key: active(xkbcommon_dl::XKB_MOD_NAME_LOGO),
            }
        }
    }

    fn key_get_one_sym(&self, evdev_keycode: u32) -> Option<u32> {
        // Wayland keycodes are Linux evdev codes; XKB keycodes are offset by +8.
        let sym = unsafe { (self.xkb.xkb_state_key_get_one_sym)(self.state, evdev_keycode + 8) };
        if sym == 0 {
            None
        } else {
            Some(sym)
        }
    }
}

impl Drop for XkbKeymapState {
    fn drop(&mut self) {
        unsafe {
            (self.xkb.xkb_state_unref)(self.state);
            (self.xkb.xkb_keymap_unref)(self.keymap);
            (self.xkb.xkb_context_unref)(self.ctx);
        }
    }
}

/// Pure-Rust evdev US-layout keycode -> X11 keysym fallback used when `libxkbcommon.so`
/// is unavailable or the compositor supplies `KeymapFormat::NoKeymap`.
pub(crate) fn evdev_keycode_to_keysym(code: u32, mods: ImModifiers) -> Option<u32> {
    let shift = mods.shift;
    let upper = mods.shift ^ mods.caps_lock;

    // Letters
    let letter = match code {
        16 => Some('q'),
        17 => Some('w'),
        18 => Some('e'),
        19 => Some('r'),
        20 => Some('t'),
        21 => Some('y'),
        22 => Some('u'),
        23 => Some('i'),
        24 => Some('o'),
        25 => Some('p'),
        30 => Some('a'),
        31 => Some('s'),
        32 => Some('d'),
        33 => Some('f'),
        34 => Some('g'),
        35 => Some('h'),
        36 => Some('j'),
        37 => Some('k'),
        38 => Some('l'),
        44 => Some('z'),
        45 => Some('x'),
        46 => Some('c'),
        47 => Some('v'),
        48 => Some('b'),
        49 => Some('n'),
        50 => Some('m'),
        _ => None,
    };
    if let Some(ch) = letter {
        let out = if upper { ch.to_ascii_uppercase() } else { ch };
        return Some(out as u32);
    }

    // Digits & punctuation (US QWERTY)
    let pair = match code {
        2 => Some(('1', '!')),
        3 => Some(('2', '@')),
        4 => Some(('3', '#')),
        5 => Some(('4', '$')),
        6 => Some(('5', '%')),
        7 => Some(('6', '^')),
        8 => Some(('7', '&')),
        9 => Some(('8', '*')),
        10 => Some(('9', '(')),
        11 => Some(('0', ')')),
        12 => Some(('-', '_')),
        13 => Some(('=', '+')),
        26 => Some(('[', '{')),
        27 => Some((']', '}')),
        39 => Some((';', ':')),
        40 => Some(('\'', '"')),
        41 => Some(('`', '~')),
        43 => Some(('\\', '|')),
        51 => Some((',', '<')),
        52 => Some(('.', '>')),
        53 => Some(('/', '?')),
        _ => None,
    };
    if let Some((normal, shifted)) = pair {
        return Some((if shift { shifted } else { normal }) as u32);
    }

    // Special / control / navigation / modifier / keypad keys
    match code {
        1 => Some(keysym::ESCAPE),
        14 => Some(keysym::BACKSPACE),
        15 => Some(keysym::TAB),
        28 => Some(keysym::RETURN),
        29 | 97 => Some(0xFFE3),   // Control_L / Control_R
        42 | 54 => Some(0xFFE1),   // Shift_L / Shift_R
        56 | 100 => Some(0xFFE9),  // Alt_L / Alt_R
        57 => Some(keysym::SPACE),
        58 => Some(0xFFE5),        // Caps_Lock
        125 | 126 => Some(0xFFEB), // Super_L / Super_R
        96 => Some(keysym::KP_ENTER),
        102 => Some(keysym::HOME),
        103 => Some(keysym::UP),
        104 => Some(keysym::PAGE_UP),
        105 => Some(keysym::LEFT),
        106 => Some(keysym::RIGHT),
        107 => Some(keysym::END),
        108 => Some(keysym::DOWN),
        109 => Some(keysym::PAGE_DOWN),
        110 => Some(keysym::INSERT),
        111 => Some(keysym::DELETE),
        55 => Some(keysym::KP_MULTIPLY),
        74 => Some(keysym::KP_SUBTRACT),
        78 => Some(keysym::KP_ADD),
        83 => Some(keysym::KP_DECIMAL),
        98 => Some(keysym::KP_DIVIDE),
        82 => Some(keysym::KP_0),
        79 => Some(keysym::KP_0 + 1),
        80 => Some(keysym::KP_0 + 2),
        81 => Some(keysym::KP_0 + 3),
        75 => Some(keysym::KP_0 + 4),
        76 => Some(keysym::KP_0 + 5),
        77 => Some(keysym::KP_0 + 6),
        71 => Some(keysym::KP_0 + 7),
        72 => Some(keysym::KP_0 + 8),
        73 => Some(keysym::KP_0 + 9),
        _ => None,
    }
}

struct KeymapTranslator {
    xkb: Option<XkbKeymapState>,
    mods: ImModifiers,
}

impl KeymapTranslator {
    fn new() -> Self {
        Self {
            xkb: None,
            mods: ImModifiers::default(),
        }
    }

    fn load_xkb_keymap(&mut self, bytes: Vec<u8>) {
        match XkbKeymapState::from_buffer(bytes) {
            Some(state) => {
                debug!("Loaded compositor XKB keymap via libxkbcommon");
                self.xkb = Some(state);
            }
            None => {
                debug!("libxkbcommon unavailable or keymap parse failed; using evdev US fallback");
                self.xkb = None;
            }
        }
    }

    fn clear_xkb_keymap(&mut self) {
        self.xkb = None;
    }

    fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if let Some(xkb) = &mut self.xkb {
            self.mods = xkb.update_mask(depressed, latched, locked, group);
        } else {
            self.mods = ImModifiers::from_x11_state(depressed | latched | locked);
        }
    }

    fn translate_key(&self, evdev_keycode: u32) -> Option<u32> {
        if let Some(xkb) = &self.xkb {
            if let Some(sym) = xkb.key_get_one_sym(evdev_keycode) {
                return Some(sym);
            }
        }
        evdev_keycode_to_keysym(evdev_keycode, self.mods)
    }
}

#[derive(Default)]
struct PendingImState {
    active: Option<bool>,
    surrounding_text: Option<(String, u32, u32)>,
    change_cause: Option<u32>,
    content_purpose: Option<u32>,
}

struct WaylandImState {
    // Bound globals
    seat: Option<wl_seat::WlSeat>,
    im_manager: Option<ZwpInputMethodManagerV2>,
    vk_manager: Option<ZwpVirtualKeyboardManagerV1>,

    // Protocol objects
    input_method: Option<ZwpInputMethodV2>,
    keyboard_grab: Option<ZwpInputMethodKeyboardGrabV2>,
    virtual_keyboard: Option<ZwpVirtualKeyboardV1>,

    // State tracking
    pending: PendingImState,
    active: bool,
    unavailable: bool,
    done_serial: u32,
    surrounding_text: String,
    surrounding_cursor: u32,
    purpose_passthrough: bool,

    // Virtual keyboard & modifier mirror state
    has_keymap: bool,
    last_time: u32,
    last_mods_locked: u32,
    last_group: u32,
    forwarded_pressed: HashSet<u32>,
    translator: KeymapTranslator,

    // Shared IME session & config
    session: ImEngineSession,
    toggle_hotkey: ToggleHotkey,
}

impl WaylandImState {
    fn new(config: &AppConfig) -> Self {
        let session = ImEngineSession::from_config(config).with_commit_mode(ImCommitMode::Preedit);
        Self {
            seat: None,
            im_manager: None,
            vk_manager: None,
            input_method: None,
            keyboard_grab: None,
            virtual_keyboard: None,
            pending: PendingImState::default(),
            active: false,
            unavailable: false,
            done_serial: 0,
            surrounding_text: String::new(),
            surrounding_cursor: 0,
            purpose_passthrough: false,
            has_keymap: false,
            last_time: 0,
            last_mods_locked: 0,
            last_group: 0,
            forwarded_pressed: HashSet::new(),
            translator: KeymapTranslator::new(),
            session,
            toggle_hotkey: config.hotkey.toggle,
        }
    }

    fn forward_key(&mut self, time: u32, key: u32, pressed: bool) {
        let Some(vk) = &self.virtual_keyboard else {
            return;
        };
        if !self.has_keymap {
            return;
        }
        if pressed {
            self.forwarded_pressed.insert(key);
            vk.key(time, key, u32::from(wl_keyboard::KeyState::Pressed));
        } else if self.forwarded_pressed.remove(&key) {
            vk.key(time, key, u32::from(wl_keyboard::KeyState::Released));
        }
    }

    fn release_all_forwarded_keys(&mut self) {
        if let Some(vk) = &self.virtual_keyboard {
            if self.has_keymap {
                let time = self.last_time;
                for key in self.forwarded_pressed.drain() {
                    vk.key(time, key, u32::from(wl_keyboard::KeyState::Released));
                }
                vk.modifiers(0, 0, self.last_mods_locked, self.last_group);
            } else {
                self.forwarded_pressed.clear();
            }
        } else {
            self.forwarded_pressed.clear();
        }
    }

    fn release_grab(&mut self) {
        self.release_all_forwarded_keys();
        if let Some(grab) = self.keyboard_grab.take() {
            grab.release();
        }
    }

    fn cleanup(&mut self) {
        self.release_grab();
        self.session.reset();
        if let Some(vk) = self.virtual_keyboard.take() {
            vk.destroy();
        }
        if let Some(im) = self.input_method.take() {
            im.destroy();
        }
    }

    fn commit_string_only(&self, text: String) {
        if let Some(im) = &self.input_method {
            im.commit_string(text);
            im.commit(self.done_serial);
        }
    }

    fn update_preedit(&self, text: String) {
        if let Some(im) = &self.input_method {
            if text.is_empty() {
                im.set_preedit_string(String::new(), 0, 0);
            } else {
                let len = text.len() as i32;
                im.set_preedit_string(text, len, len);
            }
            im.commit(self.done_serial);
        }
    }

    fn delete_surrounding_and_commit(&self, delete_chars: usize, commit: String) {
        if let Some(im) = &self.input_method {
            let before_bytes = utf8_bytes_before_cursor(
                &self.surrounding_text,
                self.surrounding_cursor,
                delete_chars,
            );
            if before_bytes > 0 {
                im.delete_surrounding_text(before_bytes, 0);
            }
            if !commit.is_empty() {
                im.commit_string(commit);
            }
            im.commit(self.done_serial);
        }
    }

    fn handle_grab_key(&mut self, time: u32, key: u32, state: WEnum<wl_keyboard::KeyState>) {
        self.last_time = time;
        let pressed = match state {
            WEnum::Value(wl_keyboard::KeyState::Pressed) => true,
            WEnum::Value(wl_keyboard::KeyState::Released) => false,
            _ => return,
        };

        // Release events: forward ONLY if we forwarded the matching press.
        if !pressed {
            self.forward_key(time, key, false);
            return;
        }

        // If inactive or in password/numeric field, pass everything straight through.
        if !self.active || self.purpose_passthrough {
            self.forward_key(time, key, true);
            return;
        }

        let mods = self.translator.mods;
        let Some(sym) = self.translator.translate_key(key) else {
            self.forward_key(time, key, true);
            return;
        };

        // Handle configured toggle hotkey (Ctrl+Space / Super+Space)
        if matches_toggle_hotkey(self.toggle_hotkey, sym, mods) {
            let (enabled, flushed) = self.session.toggle_enabled();
            if let Some(text) = flushed {
                self.commit_string_only(text);
            }
            info!("Wayland IM toggled -> {}", if enabled { "VI" } else { "EN" });
            return;
        }

        match self.session.process_keysym(sym, mods) {
            ImKeyOutcome::PassThrough => {
                self.forward_key(time, key, true);
            }
            ImKeyOutcome::UpdatePreedit(preedit) => {
                self.update_preedit(preedit);
            }
            ImKeyOutcome::Commit(text) => {
                self.commit_string_only(text);
            }
            ImKeyOutcome::CommitAndPassThrough(text) => {
                self.commit_string_only(text);
                self.forward_key(time, key, true);
            }
            ImKeyOutcome::DeleteSurroundingAndCommit {
                delete_chars,
                commit,
            } => {
                self.delete_surrounding_and_commit(delete_chars, commit);
            }
            ImKeyOutcome::DeleteSurroundingAndPassThrough {
                delete_chars,
                commit,
            } => {
                self.delete_surrounding_and_commit(delete_chars, commit);
                self.forward_key(time, key, true);
            }
        }
    }

    fn apply_im_done(&mut self, qh: &QueueHandle<Self>) {
        // Spec requirement: commit(serial) MUST equal the exact number of `done` events received.
        self.done_serial = self.done_serial.wrapping_add(1);

        let pending = std::mem::take(&mut self.pending);

        let has_pending_surrounding = pending.surrounding_text.is_some();
        if let Some((text, cursor, _anchor)) = pending.surrounding_text {
            self.surrounding_text = text;
            self.surrounding_cursor = cursor;
        }

        if let Some(purpose) = pending.content_purpose {
            self.purpose_passthrough = should_pause_for_purpose(purpose);
            if self.purpose_passthrough {
                self.session.reset();
            }
        }

        match pending.active {
            Some(true) => {
                // `activate` resets all state from previous text input.
                self.session.reset();
                if pending.content_purpose.is_none() {
                    self.purpose_passthrough = false;
                }
                if !has_pending_surrounding {
                    self.surrounding_text.clear();
                    self.surrounding_cursor = 0;
                }
                self.active = true;
                if self.keyboard_grab.is_none() {
                    if let Some(im) = &self.input_method {
                        self.keyboard_grab = Some(im.grab_keyboard(qh, ()));
                        debug!("Activated Wayland IM context and grabbed keyboard (serial={})", self.done_serial);
                    }
                }
            }
            Some(false) => {
                self.active = false;
                self.purpose_passthrough = false;
                self.surrounding_text.clear();
                self.surrounding_cursor = 0;
                self.session.reset();
                self.release_grab();
                debug!("Deactivated Wayland IM context and released keyboard grab (serial={})", self.done_serial);
            }
            None => {
                // External surrounding-text change (e.g. mouse click moving cursor; change_cause == 1 = Other)
                if self.active && pending.change_cause == Some(1) {
                    self.session.reset();
                }
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandImState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "zwp_input_method_manager_v2" if state.im_manager.is_none() => {
                    state.im_manager = Some(registry.bind::<ZwpInputMethodManagerV2, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "zwp_virtual_keyboard_manager_v1" if state.vk_manager.is_none() => {
                    state.vk_manager = Some(registry.bind::<ZwpVirtualKeyboardManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandImState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for WaylandImState {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodManagerV2,
        _: <ZwpInputMethodManagerV2 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for WaylandImState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for WaylandImState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for WaylandImState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => {
                state.pending.active = Some(true);
            }
            zwp_input_method_v2::Event::Deactivate => {
                state.pending.active = Some(false);
            }
            zwp_input_method_v2::Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => {
                state.pending.surrounding_text = Some((text, cursor, anchor));
            }
            zwp_input_method_v2::Event::TextChangeCause { cause } => {
                state.pending.change_cause = Some(u32::from(cause));
            }
            zwp_input_method_v2::Event::ContentType { purpose, .. } => {
                state.pending.content_purpose = Some(u32::from(purpose));
            }
            zwp_input_method_v2::Event::Done => {
                state.apply_im_done(qh);
            }
            zwp_input_method_v2::Event::Unavailable => {
                warn!("Wayland zwp_input_method_v2 became unavailable (another IM may own the seat)");
                state.unavailable = true;
                state.active = false;
                state.session.reset();
                state.release_grab();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for WaylandImState {
    fn event(
        state: &mut Self,
        grab: &ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Ignore in-flight events from a keyboard grab we already released.
        if state.keyboard_grab.as_ref().map(Proxy::id) != Some(grab.id()) {
            return;
        }
        match event {
            zwp_input_method_keyboard_grab_v2::Event::Keymap { format, fd, size } => {
                let format_raw = u32::from(format);
                // Mirror the exact compositor keymap onto our virtual keyboard first.
                if let Some(vk) = &state.virtual_keyboard {
                    vk.keymap(format_raw, fd.as_fd(), size);
                    state.has_keymap = true;
                }
                if matches!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1)) && size > 0 {
                    match pread_fd_bytes(&fd, size as usize) {
                        Ok(bytes) => state.translator.load_xkb_keymap(bytes),
                        Err(err) => {
                            warn!("Failed to read compositor XKB keymap fd: {err}");
                            state.translator.clear_xkb_keymap();
                        }
                    }
                } else {
                    state.translator.clear_xkb_keymap();
                }
            }
            zwp_input_method_keyboard_grab_v2::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.last_mods_locked = mods_locked;
                state.last_group = group;
                state
                    .translator
                    .update_modifiers(mods_depressed, mods_latched, mods_locked, group);
                if let Some(vk) = &state.virtual_keyboard {
                    if state.has_keymap {
                        vk.modifiers(mods_depressed, mods_latched, mods_locked, group);
                    }
                }
            }
            zwp_input_method_keyboard_grab_v2::Event::Key {
                time, key, state: key_state, ..
            } => {
                state.handle_grab_key(time, key, key_state);
            }
            zwp_input_method_keyboard_grab_v2::Event::RepeatInfo { .. } => {}
            _ => {}
        }
    }
}

/// Run the native Wayland Input Method v2 daemon until SIGINT/SIGTERM or compositor disconnect.
pub fn run_wayland_im(config: &AppConfig) -> Result<()> {
    install_signal_handlers();

    let conn = Connection::connect_to_env()
        .context("failed to connect to Wayland display (is WAYLAND_DISPLAY set?)")?;
    let display = conn.display();

    let mut event_queue = conn.new_event_queue::<WaylandImState>();
    let qh = event_queue.handle();

    let mut state = WaylandImState::new(config);
    display.get_registry(&qh, ());

    event_queue
        .roundtrip(&mut state)
        .context("failed initial Wayland registry roundtrip")?;

    let seat = state
        .seat
        .clone()
        .ok_or_else(|| anyhow!("Wayland compositor did not advertise wl_seat"))?;
    let im_manager = state.im_manager.clone().ok_or_else(|| {
        anyhow!(
            "Wayland compositor does not advertise zwp_input_method_manager_v2 \
             (supported on Hyprland, Sway, wlroots, KWin; on GNOME use `--ibus-engine`)"
        )
    })?;
    let vk_manager = state.vk_manager.clone().ok_or_else(|| {
        anyhow!("Wayland compositor does not advertise zwp_virtual_keyboard_manager_v1")
    })?;

    let input_method = im_manager.get_input_method(&seat, &qh, ());
    let virtual_keyboard = vk_manager.create_virtual_keyboard(&seat, &qh, ());
    state.input_method = Some(input_method);
    state.virtual_keyboard = Some(virtual_keyboard);

    // Roundtrip once to verify the compositor didn't immediately mark the IM unavailable.
    event_queue
        .roundtrip(&mut state)
        .context("failed Wayland input-method initialization roundtrip")?;

    if state.unavailable {
        state.cleanup();
        let _ = conn.flush();
        return Err(anyhow!(
            "zwp_input_method_v2 is unavailable on this seat (another input method is already active)"
        ));
    }

    info!(
        "vi-uinput-ime Wayland IM v2 started (method={:?}, tone={:?}, toggle={:?}, auto_restore={}, active={})",
        config.general.input_method,
        config.general.tone_style,
        config.hotkey.toggle,
        config.general.auto_restore_non_vn,
        state.session.is_enabled()
    );

    let wayland_fd = conn.as_fd().as_raw_fd();

    while !SHUTDOWN_REQUESTED.load(Ordering::Relaxed) && !state.unavailable {
        event_queue
            .dispatch_pending(&mut state)
            .context("Wayland dispatch_pending failed")?;
        if SHUTDOWN_REQUESTED.load(Ordering::Relaxed) || state.unavailable {
            break;
        }
        conn.flush().context("Wayland flush failed")?;

        if let Some(guard) = conn.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: wayland_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pfd, 1, 150) };
            if ret > 0 {
                if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    warn!("Wayland display socket closed; exiting.");
                    break;
                }
                if let Err(err) = guard.read() {
                    if matches!(err, wayland_client::backend::WaylandError::Io(ref io) if io.kind() == std::io::ErrorKind::WouldBlock) {
                        continue;
                    }
                    return Err(err).context("failed reading Wayland events");
                }
            } else if ret < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::Interrupted {
                    return Err(err).context("poll() on Wayland display fd failed");
                }
            }
        }
    }

    info!("Shutting down Wayland IM v2 cleanly.");
    state.cleanup();
    let _ = conn.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_bytes_before_cursor_handles_multibyte_vietnamese() {
        // "thần" -> 't'(1) + 'h'(1) + 'ầ'(3) + 'n'(1) = 6 bytes
        let text = "thần";
        assert_eq!(text.len(), 6);
        assert_eq!(utf8_bytes_before_cursor(text, 6, 1), 1); // 'n'
        assert_eq!(utf8_bytes_before_cursor(text, 6, 2), 4); // "ần"
        assert_eq!(utf8_bytes_before_cursor(text, 6, 3), 5); // "hần"
        assert_eq!(utf8_bytes_before_cursor(text, 6, 10), 6); // clamped to start

        // Cursor in the middle of surrounding text ("xin chào bạn", cursor after "chào")
        let s = "xin chào bạn";
        let cursor = "xin chào".len() as u32;
        assert_eq!(utf8_bytes_before_cursor(s, cursor, 2), "ào".len() as u32);
    }

    #[test]
    fn evdev_fallback_translates_letters_case_symbols_and_controls() {
        let plain = ImModifiers::default();
        let shifted = ImModifiers {
            shift: true,
            ..Default::default()
        };
        let caps = ImModifiers {
            caps_lock: true,
            ..Default::default()
        };
        let shift_caps = ImModifiers {
            shift: true,
            caps_lock: true,
            ..Default::default()
        };

        assert_eq!(evdev_keycode_to_keysym(30, plain), Some('a' as u32));
        assert_eq!(evdev_keycode_to_keysym(30, shifted), Some('A' as u32));
        assert_eq!(evdev_keycode_to_keysym(30, caps), Some('A' as u32));
        assert_eq!(evdev_keycode_to_keysym(30, shift_caps), Some('a' as u32));

        assert_eq!(evdev_keycode_to_keysym(2, plain), Some('1' as u32));
        assert_eq!(evdev_keycode_to_keysym(2, shifted), Some('!' as u32));
        assert_eq!(evdev_keycode_to_keysym(14, plain), Some(keysym::BACKSPACE));
        assert_eq!(evdev_keycode_to_keysym(28, plain), Some(keysym::RETURN));
        assert_eq!(evdev_keycode_to_keysym(57, plain), Some(keysym::SPACE));
        assert_eq!(evdev_keycode_to_keysym(79, plain), Some(keysym::KP_0 + 1));
    }

    #[test]
    fn content_purpose_pauses_only_sensitive_and_numeric_fields() {
        assert!(should_pause_for_purpose(7)); // Password
        assert!(should_pause_for_purpose(8)); // Pin
        assert!(should_pause_for_purpose(2)); // Digits
        assert!(should_pause_for_purpose(3)); // Number
        assert!(!should_pause_for_purpose(0)); // Normal
        assert!(!should_pause_for_purpose(5)); // Url
        assert!(!should_pause_for_purpose(12)); // Terminal
    }

    #[test]
    fn xkb_translator_loads_generated_xkb_keymap_when_libxkbcommon_present() {
        if xkbcommon_dl::xkbcommon_option().is_none() {
            return;
        }
        let keymap = crate::xkb_gen::generate_xkb_keymap();
        let mut translator = KeymapTranslator::new();
        translator.load_xkb_keymap(keymap.into_bytes());
        assert!(translator.xkb.is_some());

        // Plain 'a' (evdev 30)
        translator.update_modifiers(0, 0, 0, 0);
        assert_eq!(translator.translate_key(30), Some('a' as u32));

        // Shifted 'A' (Shift bit 0)
        translator.update_modifiers(1, 0, 0, 0);
        assert_eq!(translator.translate_key(30), Some('A' as u32));
        assert!(translator.mods.shift);
    }
}
