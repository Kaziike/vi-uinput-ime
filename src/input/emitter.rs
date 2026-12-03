use crate::xkb_gen::{
    lookup_vn_char, KeyCombo, EMPTY_CHAR_COMBO, LEVEL3_MODIFIER_KEY, LEVEL5_MODIFIER_KEY,
    VIRTUAL_KBD_NAME, VIRTUAL_KBD_PRODUCT_ID, VIRTUAL_KBD_VENDOR_ID, VN_KEY_SLOTS,
};
use anyhow::{Context, Result};
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{AttributeSet, BusType, EventType, InputEvent, InputId, Key};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{debug, error, warn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputItem {
    PassThrough { code: Key, value: i32 },
    /// Control-only item syncing FIFO worker CapsLock state (zero delay, no evdev output).
    SyncCapsLock(bool),
    Backspace,
    /// Narrow No-Break Space (`U+202F`) to clear browser omnibox inline autocomplete selection.
    EmptyChar,
    VietnameseChar(char),
    AsciiChar(char),
}

pub trait EventSink: Send + 'static {
    fn emit_events(&mut self, events: &[InputEvent]) -> Result<()>;
}

pub struct UinputSink {
    device: VirtualDevice,
}

impl UinputSink {
    pub fn create() -> Result<Self> {
        let mut keys = AttributeSet::<Key>::new();
        for code in 1u16..=248u16 {
            keys.insert(Key::new(code));
        }
        keys.insert(Key::KEY_F24);
        keys.insert(LEVEL5_MODIFIER_KEY);
        keys.insert(LEVEL3_MODIFIER_KEY);
        for slot in VN_KEY_SLOTS {
            keys.insert(slot.key);
        }

        let input_id = InputId::new(
            BusType::BUS_VIRTUAL,
            VIRTUAL_KBD_VENDOR_ID,
            VIRTUAL_KBD_PRODUCT_ID,
            1,
        );

        let device = VirtualDeviceBuilder::new()
            .context("failed to open /dev/uinput — verify udev rule 99-vi-uinput-ime.rules")?
            .name(VIRTUAL_KBD_NAME)
            .input_id(input_id)
            .with_keys(&keys)?
            .build()
            .context("failed to register virtual uinput keyboard device")?;

        Ok(Self { device })
    }
}

impl EventSink for UinputSink {
    fn emit_events(&mut self, events: &[InputEvent]) -> Result<()> {
        self.device.emit(events)?;
        Ok(())
    }
}

#[allow(dead_code)]
pub fn encode_output_item(item: &OutputItem) -> Vec<Vec<InputEvent>> {
    encode_output_item_with_modifiers(item, false, false)
}

#[allow(dead_code)]
pub fn encode_output_item_with_shift(
    item: &OutputItem,
    phys_shift_held: bool,
) -> Vec<Vec<InputEvent>> {
    encode_output_item_with_modifiers(item, phys_shift_held, false)
}

fn is_modifier_key(code: Key) -> bool {
    matches!(
        code,
        Key::KEY_LEFTCTRL
            | Key::KEY_RIGHTCTRL
            | Key::KEY_LEFTALT
            | Key::KEY_RIGHTALT
            | Key::KEY_LEFTMETA
            | Key::KEY_RIGHTMETA
            | Key::KEY_LEFTSHIFT
            | Key::KEY_RIGHTSHIFT
            | Key::KEY_CAPSLOCK
    )
}

#[derive(Default)]
struct EmitterState {
    phys_lshift: bool,
    phys_rshift: bool,
    worker_caps_lock: bool,
    /// Keys currently down on `/dev/uinput` so colliding synthetic taps pre-release first.
    uinput_held: HashSet<Key>,
}

impl EmitterState {
    fn emit_xkb_combo(&mut self, combo: KeyCombo) -> Vec<Vec<InputEvent>> {
        let syn = || InputEvent::new(EventType::SYNCHRONIZATION, 0, 0);
        let key_ev = |code: Key, val: i32| InputEvent::new(EventType::KEY, code.code(), val);

        let mut frames = Vec::with_capacity(10);
        let phys_shift_held = self.phys_lshift || self.phys_rshift;
        let temp_release_lshift = self.phys_lshift && !combo.shift;
        let temp_release_rshift = self.phys_rshift && !combo.shift;
        let temp_press_shift = !phys_shift_held && combo.shift;

        if self.uinput_held.remove(&combo.key) {
            frames.push(vec![key_ev(combo.key, 0), syn()]);
        }
        if temp_release_lshift {
            frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 0), syn()]);
        }
        if temp_release_rshift {
            frames.push(vec![key_ev(Key::KEY_RIGHTSHIFT, 0), syn()]);
        }
        if combo.level5 {
            frames.push(vec![key_ev(LEVEL5_MODIFIER_KEY, 1), syn()]);
        }
        if combo.level3 {
            frames.push(vec![key_ev(LEVEL3_MODIFIER_KEY, 1), syn()]);
        }
        if temp_press_shift {
            frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 1), syn()]);
        }
        frames.push(vec![key_ev(combo.key, 1), syn()]);
        frames.push(vec![key_ev(combo.key, 0), syn()]);
        if temp_press_shift {
            frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 0), syn()]);
        }
        if combo.level3 {
            frames.push(vec![key_ev(LEVEL3_MODIFIER_KEY, 0), syn()]);
        }
        if combo.level5 {
            frames.push(vec![key_ev(LEVEL5_MODIFIER_KEY, 0), syn()]);
        }
        if temp_release_rshift {
            frames.push(vec![key_ev(Key::KEY_RIGHTSHIFT, 1), syn()]);
        }
        if temp_release_lshift {
            frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 1), syn()]);
        }
        frames
    }

    fn encode(&mut self, item: &OutputItem) -> Vec<Vec<InputEvent>> {
        let syn = || InputEvent::new(EventType::SYNCHRONIZATION, 0, 0);
        let key_ev = |code: Key, val: i32| InputEvent::new(EventType::KEY, code.code(), val);

        match item {
            OutputItem::SyncCapsLock(on) => {
                self.worker_caps_lock = *on;
                debug!("FIFO worker synced worker_caps_lock={}", on);
                Vec::new()
            }
            OutputItem::PassThrough { code, value } => {
                if *code == Key::KEY_LEFTSHIFT {
                    self.phys_lshift = *value != 0;
                } else if *code == Key::KEY_RIGHTSHIFT {
                    self.phys_rshift = *value != 0;
                } else if *code == Key::KEY_CAPSLOCK && *value == 1 {
                    self.worker_caps_lock = !self.worker_caps_lock;
                    debug!("FIFO worker toggled worker_caps_lock={}", self.worker_caps_lock);
                }

                match *value {
                    1 => {
                        self.uinput_held.insert(*code);
                        vec![vec![key_ev(*code, 1), syn()]]
                    }
                    0 => {
                        let was_held = self.uinput_held.remove(code);
                        if was_held || is_modifier_key(*code) {
                            vec![vec![key_ev(*code, 0), syn()]]
                        } else {
                            Vec::new()
                        }
                    }
                    2 => {
                        if !is_modifier_key(*code) && !self.uinput_held.contains(code) {
                            self.uinput_held.insert(*code);
                            vec![vec![key_ev(*code, 1), syn()]]
                        } else {
                            vec![vec![key_ev(*code, 2), syn()]]
                        }
                    }
                    other => vec![vec![key_ev(*code, other), syn()]],
                }
            }
            OutputItem::Backspace => {
                let mut frames = Vec::with_capacity(3);
                if self.uinput_held.remove(&Key::KEY_BACKSPACE) {
                    frames.push(vec![key_ev(Key::KEY_BACKSPACE, 0), syn()]);
                }
                frames.push(vec![key_ev(Key::KEY_BACKSPACE, 1), syn()]);
                frames.push(vec![key_ev(Key::KEY_BACKSPACE, 0), syn()]);
                frames
            }
            OutputItem::EmptyChar => self.emit_xkb_combo(EMPTY_CHAR_COMBO),
            OutputItem::VietnameseChar(ch) => {
                if let Some(combo) = lookup_vn_char(*ch) {
                    self.emit_xkb_combo(combo)
                } else {
                    warn!("VietnameseChar '{}' not found in 134-char XKB map", ch);
                    Vec::new()
                }
            }
            OutputItem::AsciiChar(ch) => {
                if let Some((key, base_shift)) = ascii_to_key(*ch) {
                    let need_shift = if ch.is_ascii_alphabetic() {
                        base_shift ^ self.worker_caps_lock
                    } else {
                        base_shift
                    };
                    let mut frames = Vec::with_capacity(6);
                    let phys_shift_held = self.phys_lshift || self.phys_rshift;
                    let temp_release_lshift = self.phys_lshift && !need_shift;
                    let temp_release_rshift = self.phys_rshift && !need_shift;
                    let temp_press_shift = !phys_shift_held && need_shift;

                    if self.uinput_held.remove(&key) {
                        frames.push(vec![key_ev(key, 0), syn()]);
                    }
                    if temp_release_lshift {
                        frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 0), syn()]);
                    }
                    if temp_release_rshift {
                        frames.push(vec![key_ev(Key::KEY_RIGHTSHIFT, 0), syn()]);
                    }
                    if temp_press_shift {
                        frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 1), syn()]);
                    }
                    frames.push(vec![key_ev(key, 1), syn()]);
                    frames.push(vec![key_ev(key, 0), syn()]);
                    if temp_press_shift {
                        frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 0), syn()]);
                    }
                    if temp_release_rshift {
                        frames.push(vec![key_ev(Key::KEY_RIGHTSHIFT, 1), syn()]);
                    }
                    if temp_release_lshift {
                        frames.push(vec![key_ev(Key::KEY_LEFTSHIFT, 1), syn()]);
                    }
                    frames
                } else {
                    Vec::new()
                }
            }
        }
    }
}

#[allow(dead_code)]
pub fn encode_output_item_with_modifiers(
    item: &OutputItem,
    phys_shift_held: bool,
    worker_caps_lock: bool,
) -> Vec<Vec<InputEvent>> {
    let mut state = EmitterState {
        phys_lshift: phys_shift_held,
        phys_rshift: false,
        worker_caps_lock,
        uinput_held: HashSet::new(),
    };
    state.encode(item)
}

pub fn ascii_to_key(ch: char) -> Option<(Key, bool)> {
    if ch.is_ascii_alphabetic() {
        let shift = ch.is_ascii_uppercase();
        let key = match ch.to_ascii_lowercase() {
            'a' => Key::KEY_A,
            'b' => Key::KEY_B,
            'c' => Key::KEY_C,
            'd' => Key::KEY_D,
            'e' => Key::KEY_E,
            'f' => Key::KEY_F,
            'g' => Key::KEY_G,
            'h' => Key::KEY_H,
            'i' => Key::KEY_I,
            'j' => Key::KEY_J,
            'k' => Key::KEY_K,
            'l' => Key::KEY_L,
            'm' => Key::KEY_M,
            'n' => Key::KEY_N,
            'o' => Key::KEY_O,
            'p' => Key::KEY_P,
            'q' => Key::KEY_Q,
            'r' => Key::KEY_R,
            's' => Key::KEY_S,
            't' => Key::KEY_T,
            'u' => Key::KEY_U,
            'v' => Key::KEY_V,
            'w' => Key::KEY_W,
            'x' => Key::KEY_X,
            'y' => Key::KEY_Y,
            'z' => Key::KEY_Z,
            _ => return None,
        };
        return Some((key, shift));
    }

    match ch {
        '0' => Some((Key::KEY_0, false)),
        '1' => Some((Key::KEY_1, false)),
        '2' => Some((Key::KEY_2, false)),
        '3' => Some((Key::KEY_3, false)),
        '4' => Some((Key::KEY_4, false)),
        '5' => Some((Key::KEY_5, false)),
        '6' => Some((Key::KEY_6, false)),
        '7' => Some((Key::KEY_7, false)),
        '8' => Some((Key::KEY_8, false)),
        '9' => Some((Key::KEY_9, false)),
        ' ' => Some((Key::KEY_SPACE, false)),
        '-' => Some((Key::KEY_MINUS, false)),
        '=' => Some((Key::KEY_EQUAL, false)),
        '[' => Some((Key::KEY_LEFTBRACE, false)),
        ']' => Some((Key::KEY_RIGHTBRACE, false)),
        ';' => Some((Key::KEY_SEMICOLON, false)),
        '\'' => Some((Key::KEY_APOSTROPHE, false)),
        '`' => Some((Key::KEY_GRAVE, false)),
        ',' => Some((Key::KEY_COMMA, false)),
        '.' => Some((Key::KEY_DOT, false)),
        '/' => Some((Key::KEY_SLASH, false)),
        '\\' => Some((Key::KEY_BACKSLASH, false)),
        '!' => Some((Key::KEY_1, true)),
        '@' => Some((Key::KEY_2, true)),
        '#' => Some((Key::KEY_3, true)),
        '$' => Some((Key::KEY_4, true)),
        '%' => Some((Key::KEY_5, true)),
        '^' => Some((Key::KEY_6, true)),
        '&' => Some((Key::KEY_7, true)),
        '*' => Some((Key::KEY_8, true)),
        '(' => Some((Key::KEY_9, true)),
        ')' => Some((Key::KEY_0, true)),
        '_' => Some((Key::KEY_MINUS, true)),
        '+' => Some((Key::KEY_EQUAL, true)),
        '{' => Some((Key::KEY_LEFTBRACE, true)),
        '}' => Some((Key::KEY_RIGHTBRACE, true)),
        '|' => Some((Key::KEY_BACKSLASH, true)),
        ':' => Some((Key::KEY_SEMICOLON, true)),
        '"' => Some((Key::KEY_APOSTROPHE, true)),
        '~' => Some((Key::KEY_GRAVE, true)),
        '<' => Some((Key::KEY_COMMA, true)),
        '>' => Some((Key::KEY_DOT, true)),
        '?' => Some((Key::KEY_SLASH, true)),
        _ => None,
    }
}

#[derive(Clone)]
pub struct FifoEmitterHandle {
    tx: mpsc::UnboundedSender<OutputItem>,
    delay_ms: Arc<AtomicU64>,
}

impl FifoEmitterHandle {
    pub fn enqueue(&self, item: OutputItem) {
        if let Err(err) = self.tx.send(item) {
            error!("FIFO emitter queue closed unexpectedly: {}", err);
        }
    }

    pub fn enqueue_batch(&self, items: Vec<OutputItem>) {
        for item in items {
            self.enqueue(item);
        }
    }

    pub fn set_delay_ms(&self, ms: u64) {
        self.delay_ms.store(ms, Ordering::Relaxed);
        debug!("Updated FIFO emitter dynamic delay to {}ms", ms);
    }

    #[allow(dead_code)]
    pub fn current_delay_ms(&self) -> u64 {
        self.delay_ms.load(Ordering::Relaxed)
    }
}

pub fn spawn_fifo_emitter<S: EventSink>(
    mut sink: S,
    initial_delay_ms: u64,
) -> (FifoEmitterHandle, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<OutputItem>();
    let delay_ms = Arc::new(AtomicU64::new(initial_delay_ms));
    let worker_delay = Arc::clone(&delay_ms);

    let join = tokio::spawn(async move {
        let mut state = EmitterState::default();

        while let Some(item) = rx.recv().await {
            if matches!(item, OutputItem::SyncCapsLock(_)) {
                let _ = state.encode(&item);
                continue;
            }

            let is_synthetic = !matches!(item, OutputItem::PassThrough { .. });
            let frames = state.encode(&item);

            for frame in frames {
                if let Err(err) = sink.emit_events(&frame) {
                    error!("uinput emit_events failed: {}", err);
                }
            }

            if is_synthetic {
                let ms = worker_delay.load(Ordering::Relaxed);
                if ms > 0 {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
            }
        }
    });

    (FifoEmitterHandle { tx, delay_ms }, join)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ToneStyle;
    use crate::engine::telex::TelexEngine;
    use crate::engine::vni::VniEngine;
    use crate::engine::InputEngine;
    use crate::xkb_gen::EMPTY_CHAR;
    use std::sync::Mutex;

    struct RecordingSink {
        log: Arc<Mutex<Vec<InputEvent>>>,
    }

    impl EventSink for RecordingSink {
        fn emit_events(&mut self, events: &[InputEvent]) -> Result<()> {
            let mut guard = self.log.lock().unwrap();
            guard.extend_from_slice(events);
            Ok(())
        }
    }

    fn key_events(frames: &[Vec<InputEvent>]) -> Vec<(Key, i32)> {
        frames
            .iter()
            .flatten()
            .filter(|ev| ev.event_type() == EventType::KEY)
            .map(|ev| (Key::new(ev.code()), ev.value()))
            .collect()
    }

    #[test]
    fn caps_lock_encoding_for_ascii_letters_symbols_vietnamese_and_empty_char() {
        let upper_t = key_events(&encode_output_item_with_modifiers(
            &OutputItem::AsciiChar('T'),
            false,
            true,
        ));
        assert_eq!(upper_t, vec![(Key::KEY_T, 1), (Key::KEY_T, 0)]);

        let lower_t = key_events(&encode_output_item_with_modifiers(
            &OutputItem::AsciiChar('t'),
            false,
            true,
        ));
        assert_eq!(
            lower_t,
            vec![
                (Key::KEY_LEFTSHIFT, 1),
                (Key::KEY_T, 1),
                (Key::KEY_T, 0),
                (Key::KEY_LEFTSHIFT, 0),
            ]
        );

        let bang = key_events(&encode_output_item_with_modifiers(
            &OutputItem::AsciiChar('!'),
            false,
            true,
        ));
        assert_eq!(
            bang,
            vec![
                (Key::KEY_LEFTSHIFT, 1),
                (Key::KEY_1, 1),
                (Key::KEY_1, 0),
                (Key::KEY_LEFTSHIFT, 0),
            ]
        );

        let combo_d_lower = lookup_vn_char('đ').unwrap();
        let vn_lower = key_events(&encode_output_item_with_modifiers(
            &OutputItem::VietnameseChar('đ'),
            false,
            true,
        ));
        assert_eq!(
            vn_lower,
            vec![
                (LEVEL5_MODIFIER_KEY, 1),
                (combo_d_lower.key, 1),
                (combo_d_lower.key, 0),
                (LEVEL5_MODIFIER_KEY, 0),
            ]
        );

        let combo_d_upper = lookup_vn_char('Đ').unwrap();
        let vn_upper = key_events(&encode_output_item_with_modifiers(
            &OutputItem::VietnameseChar('Đ'),
            false,
            true,
        ));
        assert_eq!(
            vn_upper,
            vec![
                (LEVEL5_MODIFIER_KEY, 1),
                (Key::KEY_LEFTSHIFT, 1),
                (combo_d_upper.key, 1),
                (combo_d_upper.key, 0),
                (Key::KEY_LEFTSHIFT, 0),
                (LEVEL5_MODIFIER_KEY, 0),
            ]
        );

        // EmptyChar emits LEVEL5 + LEVEL3 + KEY_D without Shift (even when CapsLock is ON)
        let empty = key_events(&encode_output_item_with_modifiers(
            &OutputItem::EmptyChar,
            false,
            true,
        ));
        assert_eq!(
            empty,
            vec![
                (LEVEL5_MODIFIER_KEY, 1),
                (LEVEL3_MODIFIER_KEY, 1),
                (EMPTY_CHAR_COMBO.key, 1),
                (EMPTY_CHAR_COMBO.key, 0),
                (LEVEL3_MODIFIER_KEY, 0),
                (LEVEL5_MODIFIER_KEY, 0),
            ]
        );
    }

    #[tokio::test]
    async fn fifo_worker_syncs_and_toggles_caps_lock_in_strict_order() {
        let log = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
        let sink = RecordingSink {
            log: Arc::clone(&log),
        };
        let (handle, worker) = spawn_fifo_emitter(sink, 0);

        handle.enqueue(OutputItem::SyncCapsLock(true));
        handle.enqueue(OutputItem::AsciiChar('T'));
        handle.enqueue(OutputItem::AsciiChar('t'));
        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_CAPSLOCK,
            value: 1,
        });
        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_CAPSLOCK,
            value: 0,
        });
        handle.enqueue(OutputItem::AsciiChar('T'));

        drop(handle);
        worker.await.unwrap();

        let keys: Vec<(Key, i32)> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|ev| ev.event_type() == EventType::KEY)
            .map(|ev| (Key::new(ev.code()), ev.value()))
            .collect();

        assert_eq!(
            keys,
            vec![
                (Key::KEY_T, 1),
                (Key::KEY_T, 0),
                (Key::KEY_LEFTSHIFT, 1),
                (Key::KEY_T, 1),
                (Key::KEY_T, 0),
                (Key::KEY_LEFTSHIFT, 0),
                (Key::KEY_CAPSLOCK, 1),
                (Key::KEY_CAPSLOCK, 0),
                (Key::KEY_LEFTSHIFT, 1),
                (Key::KEY_T, 1),
                (Key::KEY_T, 0),
                (Key::KEY_LEFTSHIFT, 0),
            ]
        );
    }

    fn decode_xkb_stream(events: &[InputEvent]) -> (String, Vec<String>) {
        let mut level5 = false;
        let mut level3 = false;
        let mut shift = false;
        let mut output: Vec<char> = Vec::new();
        let mut ops: Vec<String> = Vec::new();

        for ev in events {
            if ev.event_type() != EventType::KEY {
                continue;
            }
            let key = Key::new(ev.code());
            let val = ev.value();
            if key == LEVEL5_MODIFIER_KEY {
                level5 = val != 0;
                continue;
            }
            if key == LEVEL3_MODIFIER_KEY {
                level3 = val != 0;
                continue;
            }
            if key == Key::KEY_LEFTSHIFT {
                shift = val != 0;
                continue;
            }
            if val != 1 {
                continue;
            }
            if key == Key::KEY_BACKSPACE {
                output.pop();
                ops.push("BS".to_string());
            } else if key == Key::KEY_SPACE {
                output.push(' ');
                ops.push("Space".to_string());
            } else if level5 {
                let slot = VN_KEY_SLOTS.iter().find(|s| s.key == key).unwrap();
                let ch = if level3 {
                    match slot.l78 {
                        Some((lo, up)) => if shift { up } else { lo },
                        None if slot.key == EMPTY_CHAR_COMBO.key => EMPTY_CHAR,
                        None => panic!("unexpected empty L7/8 slot"),
                    }
                } else if shift {
                    slot.l6_upper
                } else {
                    slot.l5_lower
                };
                output.push(ch);
                ops.push(ch.to_string());
            } else {
                let ch = match key {
                    Key::KEY_T => 't',
                    Key::KEY_O => 'o',
                    Key::KEY_I => 'i',
                    _ => '?',
                };
                output.push(ch);
                ops.push(ch.to_string());
            }
        }
        (output.into_iter().collect(), ops)
    }

    #[tokio::test]
    async fn strict_fifo_prevents_space_overtaking_delayed_synthetic_batch_telex_and_vni() {
        for is_vni in [false, true] {
            let log = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
            let sink = RecordingSink {
                log: Arc::clone(&log),
            };
            let (handle, worker) = spawn_fifo_emitter(sink, 5);

            if is_vni {
                let mut engine = VniEngine::new(ToneStyle::New);
                for ch in ['t', 'o', 'i', '6', '1'] {
                    if let Some(batch) = engine.process_char(ch) {
                        handle.enqueue_batch(batch);
                    }
                }
                engine.process_separator(' ');
            } else {
                let mut engine = TelexEngine::new(ToneStyle::New);
                for ch in ['t', 'o', 'i', 'o', 's'] {
                    if let Some(batch) = engine.process_char(ch) {
                        handle.enqueue_batch(batch);
                    }
                }
                engine.process_separator(' ');
            }

            handle.enqueue(OutputItem::PassThrough {
                code: Key::KEY_SPACE,
                value: 1,
            });
            handle.enqueue(OutputItem::PassThrough {
                code: Key::KEY_SPACE,
                value: 0,
            });

            drop(handle);
            worker.await.unwrap();

            let events = log.lock().unwrap();
            let (final_text, ops) = decode_xkb_stream(&events);
            assert_eq!(final_text, "tối ");
            assert_eq!(
                ops,
                vec!["t", "o", "i", "BS", "BS", "ô", "i", "BS", "BS", "ố", "i", "Space"]
            );
        }
    }

    #[tokio::test]
    async fn fifo_worker_prereleases_colliding_rollover_key_and_preserves_right_shift() {
        let log = Arc::new(Mutex::new(Vec::<InputEvent>::new()));
        let sink = RecordingSink {
            log: Arc::clone(&log),
        };
        let (handle, worker) = spawn_fifo_emitter(sink, 0);

        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_I,
            value: 1,
        });
        handle.enqueue(OutputItem::Backspace);
        handle.enqueue(OutputItem::VietnameseChar('ì'));
        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_I,
            value: 0,
        });

        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_N,
            value: 1,
        });
        handle.enqueue(OutputItem::AsciiChar('n'));
        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_N,
            value: 0,
        });

        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_RIGHTSHIFT,
            value: 1,
        });
        handle.enqueue(OutputItem::VietnameseChar('á'));
        handle.enqueue(OutputItem::PassThrough {
            code: Key::KEY_RIGHTSHIFT,
            value: 0,
        });

        drop(handle);
        worker.await.unwrap();

        let keys: Vec<(Key, i32)> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|ev| ev.event_type() == EventType::KEY)
            .map(|ev| (Key::new(ev.code()), ev.value()))
            .collect();

        let mut kernel_down: HashSet<Key> = HashSet::new();
        for &(k, v) in &keys {
            if v == 1 {
                assert!(
                    kernel_down.insert(k),
                    "Duplicate value=1 for already-pressed key {:?}\nstream: {:?}",
                    k,
                    keys
                );
            } else if v == 0 {
                kernel_down.remove(&k);
            }
        }
        assert!(kernel_down.is_empty(), "Stuck virtual keys: {:?}", kernel_down);
        assert!(!keys.iter().any(|&(k, _)| k == Key::KEY_LEFTSHIFT));
    }
}
