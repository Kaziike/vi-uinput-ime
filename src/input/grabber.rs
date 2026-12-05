use crate::input::scanner::{DeviceKind, DiscoveredDevice, SeenDevices};
use crate::xkb_gen::{VIRTUAL_KBD_VENDOR_ID, VIRTUAL_PTR_NAME, VIRTUAL_PTR_PRODUCT_ID};
use anyhow::{Context, Result};
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{
    AbsInfo, AttributeSet, BusType, Device, EventType, InputEvent, InputId, Key, LedType,
    Synchronization, UinputAbsSetup,
};
use std::collections::HashSet;
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

const EVIOCGRAB: libc::c_ulong = 0x4004_4590;

static GRABBED_FDS: OnceLock<Mutex<HashSet<RawFd>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashSet<RawFd>> {
    GRABBED_FDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn register_grabbed_fd(fd: RawFd) {
    if let Ok(mut set) = registry().lock() {
        set.insert(fd);
    }
}

fn unregister_grabbed_fd(fd: RawFd) {
    if let Ok(mut set) = registry().lock() {
        set.remove(&fd);
    }
}

pub fn emergency_ungrab_all() {
    if let Ok(mut set) = registry().lock() {
        for &fd in set.iter() {
            unsafe {
                libc::ioctl(fd, EVIOCGRAB as _, 0 as libc::c_int);
            }
        }
        set.clear();
    }
}

pub fn install_failsafe_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        emergency_ungrab_all();
        eprintln!("[vi-uinput-ime] FAIL-SAFE: Released all EVIOCGRAB keyboard locks before panic.");
        default_hook(panic_info);
    }));
}

/// Returns `true` for mouse, stylus, touch, wheel, joystick, and gamepad buttons (`0x110..=0x15f`).
/// Carefully excludes standard keyboard keys (`0x000..=0x0ff`) and extended keys (`>= 0x160`).
pub fn is_pointer_button(code: Key) -> bool {
    matches!(code.code(), 0x110..=0x15f)
}

pub trait PointerEventSink: Send {
    fn emit_pointer_frame(&mut self, events: &[InputEvent]) -> Result<()>;
}

/// Dedicated `/dev/uinput` pointer proxy spawned per grabbed `ComboKeyboardMouse` device.
/// Copies pointer capabilities (relative axes, absolute axes with exact `AbsInfo`, pointer `BTN_*`,
/// input properties, and misc capabilities) and is destroyed automatically via RAII on drop.
pub struct UinputPointerProxy {
    device: VirtualDevice,
}

impl UinputPointerProxy {
    pub fn from_source_device(source: &Device) -> Result<Self> {
        let mut builder = VirtualDeviceBuilder::new()
            .context("failed to open /dev/uinput for virtual pointer proxy")?
            .name(VIRTUAL_PTR_NAME)
            .input_id(InputId::new(
                BusType::BUS_VIRTUAL,
                VIRTUAL_KBD_VENDOR_ID,
                VIRTUAL_PTR_PRODUCT_ID,
                1,
            ));

        if let Some(keys) = source.supported_keys() {
            let mut ptr_keys = AttributeSet::<Key>::new();
            for key in keys.iter() {
                if is_pointer_button(key) {
                    ptr_keys.insert(key);
                }
            }
            if ptr_keys.iter().next().is_some() {
                builder = builder
                    .with_keys(&ptr_keys)
                    .context("failed to copy pointer BTN_* keys to uinput pointer proxy")?;
            }
        }

        if let Some(rel_axes) = source.supported_relative_axes() {
            if rel_axes.iter().next().is_some() {
                builder = builder
                    .with_relative_axes(rel_axes)
                    .context("failed to copy relative axes to uinput pointer proxy")?;
            }
        }

        if let Some(abs_axes) = source.supported_absolute_axes() {
            if abs_axes.iter().next().is_some() {
                let abs_state = source
                    .get_abs_state()
                    .context("failed to query source device absolute axis info")?;
                for axis in abs_axes.iter() {
                    if let Some(raw) = abs_state.get(axis.0 as usize) {
                        let abs_info = AbsInfo::new(
                            raw.value,
                            raw.minimum,
                            raw.maximum,
                            raw.fuzz,
                            raw.flat,
                            raw.resolution,
                        );
                        let setup = UinputAbsSetup::new(axis, abs_info);
                        builder = builder.with_absolute_axis(&setup).with_context(|| {
                            format!("failed to copy absolute axis {:?} to uinput pointer proxy", axis)
                        })?;
                    }
                }
            }
        }

        let props = source.properties();
        if props.iter().next().is_some() {
            builder = builder
                .with_properties(props)
                .context("failed to copy input properties to uinput pointer proxy")?;
        }

        if let Some(msc) = source.misc_properties() {
            if msc.iter().next().is_some() {
                builder = builder
                    .with_msc(msc)
                    .context("failed to copy EV_MSC properties to uinput pointer proxy")?;
            }
        }

        let device = builder
            .build()
            .context("failed to register virtual uinput pointer proxy device")?;

        Ok(Self { device })
    }

    pub fn emit_frame(&mut self, events: &[InputEvent]) -> Result<()> {
        // `VirtualDevice::emit` automatically appends `SYN_REPORT`.
        self.device.emit(events)?;
        Ok(())
    }
}

impl PointerEventSink for UinputPointerProxy {
    fn emit_pointer_frame(&mut self, events: &[InputEvent]) -> Result<()> {
        self.emit_frame(events)
    }
}

/// Splits raw evdev events from an exclusively grabbed `ComboKeyboardMouse` device:
/// - Keyboard `EV_KEY` (`!is_pointer_button`) -> `RouterEvent::RawKey { code, value }`
/// - Pointer `EV_REL`, `EV_ABS`, `EV_MSC`, pointer `BTN_*` -> buffered per `EV_SYN` frame and
///   emitted immediately (0ms) to the `PointerEventSink`
/// - `BTN_LEFT | BTN_RIGHT | BTN_MIDDLE` press (`value == 1`) -> also emits `RouterEvent::MouseReset`
pub struct ComboEventSplitter<S: PointerEventSink> {
    pointer_sink: S,
    router_tx: mpsc::UnboundedSender<RouterEvent>,
    pointer_frame: Vec<InputEvent>,
    frame_has_pointer: bool,
    frame_has_keyboard: bool,
}

impl<S: PointerEventSink> ComboEventSplitter<S> {
    pub fn new(pointer_sink: S, router_tx: mpsc::UnboundedSender<RouterEvent>) -> Self {
        Self {
            pointer_sink,
            router_tx,
            pointer_frame: Vec::with_capacity(16),
            frame_has_pointer: false,
            frame_has_keyboard: false,
        }
    }

    pub fn handle_event(&mut self, ev: InputEvent) {
        match ev.event_type() {
            EventType::KEY => {
                let key = Key::new(ev.code());
                if is_pointer_button(key) {
                    self.pointer_frame.push(ev);
                    self.frame_has_pointer = true;
                    if ev.value() == 1
                        && matches!(key, Key::BTN_LEFT | Key::BTN_RIGHT | Key::BTN_MIDDLE)
                    {
                        let _ = self.router_tx.send(RouterEvent::MouseReset);
                    }
                } else {
                    self.frame_has_keyboard = true;
                    let _ = self.router_tx.send(RouterEvent::RawKey {
                        code: key,
                        value: ev.value(),
                    });
                }
            }
            EventType::RELATIVE | EventType::ABSOLUTE => {
                self.pointer_frame.push(ev);
                self.frame_has_pointer = true;
            }
            EventType::MISC => {
                self.pointer_frame.push(ev);
            }
            EventType::SYNCHRONIZATION => {
                let syn = Synchronization(ev.code());
                if syn == Synchronization::SYN_REPORT {
                    if !self.pointer_frame.is_empty()
                        && (self.frame_has_pointer || !self.frame_has_keyboard)
                    {
                        if let Err(err) = self.pointer_sink.emit_pointer_frame(&self.pointer_frame)
                        {
                            warn!("Pointer proxy emit failed: {:#}", err);
                        }
                    }
                    self.pointer_frame.clear();
                    self.frame_has_pointer = false;
                    self.frame_has_keyboard = false;
                } else if syn == Synchronization::SYN_MT_REPORT {
                    self.pointer_frame.push(ev);
                    self.frame_has_pointer = true;
                } else if syn == Synchronization::SYN_DROPPED {
                    self.pointer_frame.clear();
                    self.frame_has_pointer = false;
                    self.frame_has_keyboard = false;
                }
            }
            _ => {}
        }
    }
}

struct SeenDeviceGuard {
    path: PathBuf,
    seen: SeenDevices,
}

impl SeenDeviceGuard {
    fn new(path: PathBuf, seen: SeenDevices) -> Self {
        Self { path, seen }
    }
}

impl Drop for SeenDeviceGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.seen.lock() {
            guard.remove(&self.path);
        }
    }
}

pub struct GrabbedKeyboardGuard {
    device: Device,
    raw_fd: RawFd,
    name: String,
}

impl GrabbedKeyboardGuard {
    pub fn open_and_grab(dev_info: &DiscoveredDevice) -> Result<Self> {
        let mut device = Device::open(&dev_info.path)
            .with_context(|| format!("failed to open keyboard {}", dev_info.path.display()))?;
        device
            .grab()
            .with_context(|| format!("EVIOCGRAB failed on {}", dev_info.path.display()))?;
        let raw_fd = device.as_raw_fd();
        register_grabbed_fd(raw_fd);
        info!(
            "Exclusively grabbed {:?} '{}' ({})",
            dev_info.kind,
            dev_info.name,
            dev_info.path.display()
        );
        Ok(Self {
            device,
            raw_fd,
            name: dev_info.name.clone(),
        })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    pub fn caps_lock_led_state(&self) -> Option<bool> {
        match self.device.get_led_state() {
            Ok(leds) => Some(leds.contains(LedType::LED_CAPSL)),
            Err(err) => {
                warn!("Cannot query LED_CAPSL state on '{}': {}", self.name, err);
                None
            }
        }
    }

    pub fn into_event_stream(self) -> Result<(evdev::EventStream, FdUngrabToken)> {
        let raw_fd = self.raw_fd;
        let name = self.name.clone();
        // Transfer fd ungrab ownership to `FdUngrabToken`.
        let manually = std::mem::ManuallyDrop::new(self);
        let device = unsafe { std::ptr::read(&manually.device) };
        let stream = device.into_event_stream()?;
        Ok((stream, FdUngrabToken { raw_fd, name }))
    }
}

impl Drop for GrabbedKeyboardGuard {
    fn drop(&mut self) {
        let _ = self.device.ungrab();
        unregister_grabbed_fd(self.raw_fd);
        info!("Released EVIOCGRAB on device '{}'", self.name);
    }
}

pub struct FdUngrabToken {
    raw_fd: RawFd,
    name: String,
}

impl Drop for FdUngrabToken {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.raw_fd, EVIOCGRAB as _, 0 as libc::c_int);
        }
        unregister_grabbed_fd(self.raw_fd);
        info!("Released EVIOCGRAB on device '{}' (stream closed)", self.name);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouterEvent {
    RawKey { code: Key, value: i32 },
    RemoteShadowKey { code: Key, value: i32 },
    CapsLockSync(bool),
    MouseReset,
    WindowFocusChanged { app_class: String, is_xwayland: bool },
    WorkspaceChanged,
    LayoutStateChanged { active: bool, layout_id: String },
    IpcBridgeDisconnected,
}

pub fn spawn_device_reader(
    dev: DiscoveredDevice,
    router_tx: mpsc::UnboundedSender<RouterEvent>,
    seen: SeenDevices,
) {
    match dev.kind {
        DeviceKind::Keyboard => {
            tokio::spawn(async move {
                let _seen_guard = SeenDeviceGuard::new(dev.path.clone(), seen);
                let guard = match GrabbedKeyboardGuard::open_and_grab(&dev) {
                    Ok(g) => g,
                    Err(err) => {
                        error!("Cannot grab keyboard '{}': {:#}", dev.name, err);
                        return;
                    }
                };

                if let Some(caps_on) = guard.caps_lock_led_state() {
                    info!(
                        "Synced initial hardware CapsLock LED from '{}': {}",
                        dev.name,
                        if caps_on { "ON" } else { "OFF" }
                    );
                    let _ = router_tx.send(RouterEvent::CapsLockSync(caps_on));
                }

                let (mut stream, _ungrab_token) = match guard.into_event_stream() {
                    Ok(pair) => pair,
                    Err(err) => {
                        error!("Failed to create event stream for '{}': {:#}", dev.name, err);
                        return;
                    }
                };

                loop {
                    match stream.next_event().await {
                        Ok(ev) => {
                            if ev.event_type() == EventType::KEY {
                                let _ = router_tx.send(RouterEvent::RawKey {
                                    code: Key::new(ev.code()),
                                    value: ev.value(),
                                });
                            }
                        }
                        Err(err) => {
                            warn!("Keyboard '{}' disconnected or errored: {}", dev.name, err);
                            break;
                        }
                    }
                }
            });
        }
        DeviceKind::ComboKeyboardMouse => {
            tokio::spawn(async move {
                let _seen_guard = SeenDeviceGuard::new(dev.path.clone(), seen);
                let guard = match GrabbedKeyboardGuard::open_and_grab(&dev) {
                    Ok(g) => g,
                    Err(err) => {
                        error!("Cannot grab combo device '{}': {:#}", dev.name, err);
                        return;
                    }
                };

                if let Some(caps_on) = guard.caps_lock_led_state() {
                    info!(
                        "Synced initial CapsLock LED from combo '{}': {}",
                        dev.name,
                        if caps_on { "ON" } else { "OFF" }
                    );
                    let _ = router_tx.send(RouterEvent::CapsLockSync(caps_on));
                }

                let pointer_proxy = match UinputPointerProxy::from_source_device(guard.device()) {
                    Ok(proxy) => proxy,
                    Err(err) => {
                        error!(
                            "Failed to create virtual pointer proxy for combo '{}': {:#} (releasing grab)",
                            dev.name, err
                        );
                        return;
                    }
                };

                let (mut stream, _ungrab_token) = match guard.into_event_stream() {
                    Ok(pair) => pair,
                    Err(err) => {
                        error!(
                            "Failed to create event stream for combo '{}': {:#}",
                            dev.name, err
                        );
                        return;
                    }
                };

                info!(
                    "Splitting combo device '{}' ({}) -> IME keyboard + '{}' pointer proxy",
                    dev.name,
                    dev.path.display(),
                    VIRTUAL_PTR_NAME
                );

                let mut splitter = ComboEventSplitter::new(pointer_proxy, router_tx);
                loop {
                    match stream.next_event().await {
                        Ok(ev) => splitter.handle_event(ev),
                        Err(err) => {
                            warn!(
                                "Combo device '{}' disconnected or errored: {}",
                                dev.name, err
                            );
                            break;
                        }
                    }
                }
            });
        }
        DeviceKind::Mouse => {
            tokio::spawn(async move {
                let _seen_guard = SeenDeviceGuard::new(dev.path.clone(), seen);
                // Read-only monitor; never grab pointer devices.
                let device = match Device::open(&dev.path) {
                    Ok(d) => d,
                    Err(err) => {
                        warn!("Cannot open mouse '{}' read-only: {}", dev.name, err);
                        return;
                    }
                };
                let mut stream = match device.into_event_stream() {
                    Ok(s) => s,
                    Err(err) => {
                        warn!("Cannot stream mouse '{}': {}", dev.name, err);
                        return;
                    }
                };
                info!(
                    "Monitoring mouse '{}' read-only ({})",
                    dev.name,
                    dev.path.display()
                );

                loop {
                    match stream.next_event().await {
                        Ok(ev) => {
                            if ev.event_type() == EventType::KEY && ev.value() == 1 {
                                let key = Key::new(ev.code());
                                if matches!(key, Key::BTN_LEFT | Key::BTN_RIGHT | Key::BTN_MIDDLE) {
                                    let _ = router_tx.send(RouterEvent::MouseReset);
                                }
                            }
                        }
                        Err(err) => {
                            warn!("Mouse '{}' disconnected: {}", dev.name, err);
                            break;
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::{AbsoluteAxisType, MiscType, RelativeAxisType};
    use std::sync::Arc;

    struct RecordingPointerSink {
        frames: Arc<Mutex<Vec<Vec<(EventType, u16, i32)>>>>,
    }

    impl PointerEventSink for RecordingPointerSink {
        fn emit_pointer_frame(&mut self, events: &[InputEvent]) -> Result<()> {
            let tuple_frame = events
                .iter()
                .map(|ev| (ev.event_type(), ev.code(), ev.value()))
                .collect();
            self.frames.lock().unwrap().push(tuple_frame);
            Ok(())
        }
    }

    #[test]
    fn is_pointer_button_classifies_pointer_buttons_and_excludes_keyboard_keys() {
        // Mouse buttons (0x110..=0x117)
        assert!(is_pointer_button(Key::BTN_LEFT));
        assert!(is_pointer_button(Key::BTN_RIGHT));
        assert!(is_pointer_button(Key::BTN_MIDDLE));
        assert!(is_pointer_button(Key::BTN_SIDE));
        assert!(is_pointer_button(Key::BTN_EXTRA));
        assert!(is_pointer_button(Key::BTN_TASK));

        // Gamepad / stylus / touch / wheel buttons (0x120..=0x15f)
        assert!(is_pointer_button(Key::BTN_SOUTH));
        assert!(is_pointer_button(Key::BTN_TOOL_PEN));
        assert!(is_pointer_button(Key::BTN_TOUCH));
        assert!(is_pointer_button(Key::BTN_STYLUS));
        assert!(is_pointer_button(Key::BTN_GEAR_DOWN));
        assert!(is_pointer_button(Key::new(0x15f)));

        // Keyboard keys must NEVER be classified as pointer buttons
        assert!(!is_pointer_button(Key::KEY_ESC));
        assert!(!is_pointer_button(Key::KEY_A));
        assert!(!is_pointer_button(Key::KEY_SPACE));
        assert!(!is_pointer_button(Key::KEY_BACKSPACE));
        assert!(!is_pointer_button(Key::KEY_LEFTSHIFT));
        assert!(!is_pointer_button(Key::KEY_MACRO));
        assert!(!is_pointer_button(Key::KEY_SETUP));
        assert!(!is_pointer_button(Key::KEY_F24));
        assert!(!is_pointer_button(Key::new(0x10f)));
        assert!(!is_pointer_button(Key::KEY_OK)); // 0x160
    }

    #[test]
    fn combo_splitter_routes_keyboard_and_pointer_events_cleanly() {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let sink = RecordingPointerSink {
            frames: Arc::clone(&frames),
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut splitter = ComboEventSplitter::new(sink, tx);

        let syn_report = InputEvent::new(EventType::SYNCHRONIZATION, Synchronization::SYN_REPORT.0, 0);

        // 1. Keyboard press with MSC_SCAN -> RawKey only, NO spurious pointer frame
        splitter.handle_event(InputEvent::new(EventType::MISC, MiscType::MSC_SCAN.0, 0x1e));
        splitter.handle_event(InputEvent::new(EventType::KEY, Key::KEY_A.code(), 1));
        splitter.handle_event(syn_report);

        assert_eq!(
            rx.try_recv().unwrap(),
            RouterEvent::RawKey {
                code: Key::KEY_A,
                value: 1,
            }
        );
        assert!(rx.try_recv().is_err());
        assert!(frames.lock().unwrap().is_empty());

        // 2. Relative mouse movement frame -> buffered and emitted once on SYN_REPORT
        splitter.handle_event(InputEvent::new(
            EventType::RELATIVE,
            RelativeAxisType::REL_X.0,
            15,
        ));
        splitter.handle_event(InputEvent::new(
            EventType::RELATIVE,
            RelativeAxisType::REL_Y.0,
            -7,
        ));
        assert!(frames.lock().unwrap().is_empty());
        splitter.handle_event(syn_report);

        assert_eq!(frames.lock().unwrap().len(), 1);
        assert_eq!(
            frames.lock().unwrap()[0],
            vec![
                (EventType::RELATIVE, RelativeAxisType::REL_X.0, 15),
                (EventType::RELATIVE, RelativeAxisType::REL_Y.0, -7),
            ]
        );
        assert!(rx.try_recv().is_err());

        // 3. Absolute pointer + BTN_TOUCH -> pointer frame only (no MouseReset on BTN_TOUCH)
        splitter.handle_event(InputEvent::new(
            EventType::ABSOLUTE,
            AbsoluteAxisType::ABS_X.0,
            1280,
        ));
        splitter.handle_event(InputEvent::new(
            EventType::ABSOLUTE,
            AbsoluteAxisType::ABS_Y.0,
            720,
        ));
        splitter.handle_event(InputEvent::new(EventType::KEY, Key::BTN_TOUCH.code(), 1));
        splitter.handle_event(syn_report);

        assert_eq!(frames.lock().unwrap().len(), 2);
        assert_eq!(
            frames.lock().unwrap()[1],
            vec![
                (EventType::ABSOLUTE, AbsoluteAxisType::ABS_X.0, 1280),
                (EventType::ABSOLUTE, AbsoluteAxisType::ABS_Y.0, 720),
                (EventType::KEY, Key::BTN_TOUCH.code(), 1),
            ]
        );
        assert!(rx.try_recv().is_err());

        // 4. BTN_LEFT press with MSC_SCAN -> pointer frame + MouseReset
        splitter.handle_event(InputEvent::new(EventType::MISC, MiscType::MSC_SCAN.0, 0x90001));
        splitter.handle_event(InputEvent::new(EventType::KEY, Key::BTN_LEFT.code(), 1));
        splitter.handle_event(syn_report);

        assert_eq!(rx.try_recv().unwrap(), RouterEvent::MouseReset);
        assert!(rx.try_recv().is_err());
        assert_eq!(frames.lock().unwrap().len(), 3);
        assert_eq!(
            frames.lock().unwrap()[2],
            vec![
                (EventType::MISC, MiscType::MSC_SCAN.0, 0x90001),
                (EventType::KEY, Key::BTN_LEFT.code(), 1),
            ]
        );

        // 5. BTN_LEFT release -> pointer frame, NO MouseReset
        splitter.handle_event(InputEvent::new(EventType::KEY, Key::BTN_LEFT.code(), 0));
        splitter.handle_event(syn_report);
        assert!(rx.try_recv().is_err());
        assert_eq!(frames.lock().unwrap().len(), 4);
        assert_eq!(
            frames.lock().unwrap()[3],
            vec![(EventType::KEY, Key::BTN_LEFT.code(), 0)]
        );

        // 6. BTN_RIGHT and BTN_MIDDLE presses both trigger MouseReset
        for btn in [Key::BTN_RIGHT, Key::BTN_MIDDLE] {
            splitter.handle_event(InputEvent::new(EventType::KEY, btn.code(), 1));
            splitter.handle_event(syn_report);
            assert_eq!(rx.try_recv().unwrap(), RouterEvent::MouseReset);
        }
        assert_eq!(frames.lock().unwrap().len(), 6);

        // 7. Mixed keyboard + pointer in same SYN_REPORT frame -> cleanly split
        splitter.handle_event(InputEvent::new(EventType::KEY, Key::KEY_B.code(), 1));
        splitter.handle_event(InputEvent::new(
            EventType::RELATIVE,
            RelativeAxisType::REL_WHEEL.0,
            1,
        ));
        splitter.handle_event(syn_report);

        assert_eq!(
            rx.try_recv().unwrap(),
            RouterEvent::RawKey {
                code: Key::KEY_B,
                value: 1,
            }
        );
        assert_eq!(frames.lock().unwrap().len(), 7);
        assert_eq!(
            frames.lock().unwrap()[6],
            vec![(EventType::RELATIVE, RelativeAxisType::REL_WHEEL.0, 1)]
        );

        // 8. SYN_DROPPED discards partial frame
        splitter.handle_event(InputEvent::new(
            EventType::RELATIVE,
            RelativeAxisType::REL_X.0,
            99,
        ));
        splitter.handle_event(InputEvent::new(
            EventType::SYNCHRONIZATION,
            Synchronization::SYN_DROPPED.0,
            0,
        ));
        splitter.handle_event(syn_report);
        assert_eq!(frames.lock().unwrap().len(), 7);
    }

    #[test]
    fn seen_device_guard_removes_path_on_drop() {
        let path = PathBuf::from("/dev/input/event42");
        let seen: SeenDevices = Arc::new(Mutex::new(HashSet::new()));
        seen.lock().unwrap().insert(path.clone());
        assert!(seen.lock().unwrap().contains(&path));

        {
            let _guard = SeenDeviceGuard::new(path.clone(), Arc::clone(&seen));
            assert!(seen.lock().unwrap().contains(&path));
        }

        assert!(!seen.lock().unwrap().contains(&path));
    }
}
