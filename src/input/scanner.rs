use crate::config::RemoteInboundConfig;
use crate::xkb_gen::{VIRTUAL_KBD_NAME, VIRTUAL_PTR_NAME};
use anyhow::Result;
use evdev::{AbsoluteAxisType, BusType, Device, Key, RelativeAxisType};
use inotify::{Inotify, WatchMask};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tracing::{debug, info, warn};

const HOTPLUG_RETRY_ATTEMPTS: usize = 3;
const HOTPLUG_RETRY_DELAY_MS: u64 = 60;

pub type SeenDevices = Arc<Mutex<HashSet<PathBuf>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Keyboard,
    Mouse,
    ComboKeyboardMouse,
}

#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    pub path: PathBuf,
    pub name: String,
    pub kind: DeviceKind,
}

#[derive(Debug, Clone)]
pub struct DeviceDiagnostic {
    pub path: PathBuf,
    pub name: Option<String>,
    pub bus_type: Option<BusType>,
    pub by_id_paths: Vec<String>,
    pub capabilities: Option<DeviceCapabilities>,
    pub classification: Option<DeviceKind>,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct DeviceFilter {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl DeviceFilter {
    pub fn new(include: Vec<String>, exclude: Vec<String>) -> Self {
        Self { include, exclude }
    }

    fn matches_any(patterns: &[String], name: &str, path: &Path, by_id_paths: &[String]) -> bool {
        let name_lower = name.to_ascii_lowercase();
        let path_str = path.to_string_lossy().to_ascii_lowercase();

        patterns.iter().any(|raw| {
            let pat = raw.trim().to_ascii_lowercase();
            if pat.is_empty() {
                return false;
            }
            if name_lower.contains(&pat) || path_str == pat || path_str.contains(&pat) {
                return true;
            }
            by_id_paths
                .iter()
                .any(|p| p.to_ascii_lowercase().contains(&pat))
        })
    }

    pub fn is_excluded(&self, name: &str, path: &Path, by_id_paths: &[String]) -> bool {
        Self::matches_any(&self.exclude, name, path, by_id_paths)
    }

    pub fn is_included(&self, name: &str, path: &Path, by_id_paths: &[String]) -> bool {
        Self::matches_any(&self.include, name, path, by_id_paths)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeviceCapabilities {
    pub has_alpha_keys: bool,
    pub has_mouse_buttons: bool,
    pub has_rel_xy: bool,
    pub has_abs_pointer: bool,
}

impl DeviceCapabilities {
    pub fn has_pointer_axes(&self) -> bool {
        self.has_rel_xy || self.has_abs_pointer
    }
}

pub fn extract_capabilities(device: &Device) -> DeviceCapabilities {
    let keys = device.supported_keys();

    let has_alpha_keys = keys.map_or(false, |k| {
        (Key::KEY_Q.code()..=Key::KEY_P.code()).all(|c| k.contains(Key::new(c)))
            && (Key::KEY_A.code()..=Key::KEY_L.code()).all(|c| k.contains(Key::new(c)))
            && (Key::KEY_Z.code()..=Key::KEY_M.code()).all(|c| k.contains(Key::new(c)))
    });

    let has_mouse_buttons = keys.map_or(false, |k| {
        k.contains(Key::BTN_LEFT) || k.contains(Key::BTN_RIGHT) || k.contains(Key::BTN_MIDDLE)
    });

    let has_rel_xy = device.supported_relative_axes().map_or(false, |rel| {
        rel.contains(RelativeAxisType::REL_X) && rel.contains(RelativeAxisType::REL_Y)
    });

    let has_abs_xy = device.supported_absolute_axes().map_or(false, |abs| {
        abs.contains(AbsoluteAxisType::ABS_X) && abs.contains(AbsoluteAxisType::ABS_Y)
    });
    let has_touch_or_left = keys.map_or(false, |k| {
        k.contains(Key::BTN_TOUCH) || k.contains(Key::BTN_LEFT)
    });
    let has_abs_pointer = has_abs_xy && has_touch_or_left;

    DeviceCapabilities {
        has_alpha_keys,
        has_mouse_buttons,
        has_rel_xy,
        has_abs_pointer,
    }
}

pub fn resolve_by_id_paths(event_path: &Path) -> Vec<String> {
    let Ok(target_canon) = fs::canonicalize(event_path) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir("/dev/input/by-id") else {
        return Vec::new();
    };
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let link_path = entry.path();
        if let Ok(resolved) = fs::canonicalize(&link_path) {
            if resolved == target_canon {
                matches.push(link_path.to_string_lossy().into_owned());
            }
        }
    }
    matches
}

pub fn classify_capabilities_detailed(
    name: &str,
    path: &Path,
    bus_type: BusType,
    by_id_paths: &[String],
    caps: DeviceCapabilities,
    filter: &DeviceFilter,
    remote_cfg: &RemoteInboundConfig,
) -> (Option<DeviceKind>, String) {
    if name == VIRTUAL_KBD_NAME || name == VIRTUAL_PTR_NAME {
        return (None, "own vi-uinput-ime virtual device".to_string());
    }

    if filter.is_excluded(name, path, by_id_paths) {
        return (None, "matched device_exclude".to_string());
    }

    let is_virtual = bus_type == BusType::BUS_VIRTUAL;
    let explicitly_included = filter.is_included(name, path, by_id_paths);
    let has_pointer_axes = caps.has_pointer_axes();

    if caps.has_alpha_keys && !has_pointer_axes {
        if !filter.include.is_empty() && !explicitly_included {
            if is_virtual && remote_cfg.auto_include_virtual_keyboards {
                return (
                    Some(DeviceKind::Keyboard),
                    "virtual keyboard (BUS_VIRTUAL) auto-included bypassing device_include"
                        .to_string(),
                );
            }
            return (None, "keyboard not in device_include".to_string());
        }
        let reason = if is_virtual {
            "virtual keyboard (BUS_VIRTUAL)"
        } else {
            "keyboard"
        };
        return (Some(DeviceKind::Keyboard), reason.to_string());
    }

    if caps.has_alpha_keys && has_pointer_axes {
        if explicitly_included {
            return (
                Some(DeviceKind::ComboKeyboardMouse),
                "combo keyboard+pointer matched device_include; splitting keyboard + virtual pointer proxy"
                    .to_string(),
            );
        }
        if is_virtual && remote_cfg.grab_virtual_combo_devices {
            if !filter.include.is_empty() && !remote_cfg.auto_include_virtual_keyboards {
                let kind = caps.has_mouse_buttons.then_some(DeviceKind::Mouse);
                let reason = if kind.is_some() {
                    "virtual combo skipped (not in device_include and auto_include_virtual_keyboards=false); monitoring mouse buttons read-only"
                } else {
                    "virtual combo skipped (not in device_include and auto_include_virtual_keyboards=false)"
                };
                return (kind, reason.to_string());
            }
            return (
                Some(DeviceKind::ComboKeyboardMouse),
                "virtual combo device (BUS_VIRTUAL); splitting keyboard + virtual pointer proxy"
                    .to_string(),
            );
        }
        let kind = caps.has_mouse_buttons.then_some(DeviceKind::Mouse);
        let reason = if is_virtual {
            if kind.is_some() {
                "virtual combo skipped (grab_virtual_combo_devices=false); monitoring mouse buttons read-only"
            } else {
                "virtual combo skipped (grab_virtual_combo_devices=false)"
            }
        } else if kind.is_some() {
            "physical combo skipped for safety (whitelist in device_include to grab with pointer proxy); monitoring mouse buttons read-only"
        } else {
            "physical combo skipped for safety (whitelist in device_include to grab with pointer proxy)"
        };
        return (kind, reason.to_string());
    }

    if caps.has_mouse_buttons && has_pointer_axes {
        return (
            Some(DeviceKind::Mouse),
            "pointer device (read-only MouseReset monitor)".to_string(),
        );
    }

    (None, "no supported keyboard or pointer capabilities".to_string())
}

pub fn classify_capabilities(
    name: &str,
    path: &Path,
    bus_type: BusType,
    by_id_paths: &[String],
    caps: DeviceCapabilities,
    filter: &DeviceFilter,
    remote_cfg: &RemoteInboundConfig,
) -> Option<DeviceKind> {
    let (kind, reason) = classify_capabilities_detailed(
        name,
        path,
        bus_type,
        by_id_paths,
        caps,
        filter,
        remote_cfg,
    );

    match kind {
        None => {
            if name == VIRTUAL_KBD_NAME || name == VIRTUAL_PTR_NAME {
                debug!("Skipping own virtual device {} ({})", name, path.display());
            } else if filter.is_excluded(name, path, by_id_paths) {
                info!("Skipping excluded input device '{}' ({})", name, path.display());
            } else if caps.has_alpha_keys && !caps.has_pointer_axes() {
                debug!(
                    "Skipping keyboard '{}' ({}) — {}",
                    name,
                    path.display(),
                    reason
                );
            } else if caps.has_alpha_keys && caps.has_pointer_axes() {
                warn!(
                    "Skipping exclusive grab on combo keyboard+pointer '{}' ({}, bus={}, by-id={:?}): {}",
                    name,
                    path.display(),
                    bus_type,
                    by_id_paths,
                    reason
                );
            }
        }
        Some(DeviceKind::ComboKeyboardMouse) => {
            info!(
                "Classified combo device '{}' ({}, bus={}) as ComboKeyboardMouse: {}",
                name,
                path.display(),
                bus_type,
                reason
            );
        }
        Some(DeviceKind::Mouse) if caps.has_alpha_keys && caps.has_pointer_axes() => {
            warn!(
                "Skipping exclusive grab on combo keyboard+pointer '{}' ({}, bus={}, by-id={:?}): {}",
                name,
                path.display(),
                bus_type,
                by_id_paths,
                reason
            );
        }
        Some(DeviceKind::Keyboard) if bus_type == BusType::BUS_VIRTUAL && !filter.include.is_empty() => {
            info!(
                "Virtual keyboard '{}' ({}) classified as Keyboard: {}",
                name,
                path.display(),
                reason
            );
        }
        Some(_) => {}
    }

    kind
}

fn classify_opened_device(
    path: &Path,
    device: &Device,
    filter: &DeviceFilter,
    remote_cfg: &RemoteInboundConfig,
) -> Option<DiscoveredDevice> {
    let name = device.name().unwrap_or("unknown").to_string();
    let bus_type = device.input_id().bus_type();
    let caps = extract_capabilities(device);
    let by_id_paths = resolve_by_id_paths(path);

    let kind = classify_capabilities(
        &name,
        path,
        bus_type,
        &by_id_paths,
        caps,
        filter,
        remote_cfg,
    )?;
    Some(DiscoveredDevice {
        path: path.to_path_buf(),
        name,
        kind,
    })
}

pub fn classify_device(
    path: &Path,
    filter: &DeviceFilter,
    remote_cfg: &RemoteInboundConfig,
) -> Option<DiscoveredDevice> {
    let device = Device::open(path).ok()?;
    classify_opened_device(path, &device, filter, remote_cfg)
}

fn event_paths_sorted() -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        warn!("Cannot read /dev/input — check permissions or udev rules");
        return Vec::new();
    };

    let mut paths: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
            if let Some(num_str) = fname.strip_prefix("event") {
                if let Ok(num) = num_str.parse::<u32>() {
                    paths.push((num, path));
                }
            }
        }
    }
    paths.sort_by_key(|(num, _)| *num);
    paths.into_iter().map(|(_, p)| p).collect()
}

pub fn inspect_all_devices(
    filter: &DeviceFilter,
    remote_cfg: &RemoteInboundConfig,
) -> Vec<DeviceDiagnostic> {
    let mut diagnostics = Vec::new();
    for path in event_paths_sorted() {
        let by_id_paths = resolve_by_id_paths(&path);
        match Device::open(&path) {
            Ok(device) => {
                let name = device.name().unwrap_or("unknown").to_string();
                let bus_type = device.input_id().bus_type();
                let caps = extract_capabilities(&device);
                let (classification, reason) = classify_capabilities_detailed(
                    &name,
                    &path,
                    bus_type,
                    &by_id_paths,
                    caps,
                    filter,
                    remote_cfg,
                );
                diagnostics.push(DeviceDiagnostic {
                    path,
                    name: Some(name),
                    bus_type: Some(bus_type),
                    by_id_paths,
                    capabilities: Some(caps),
                    classification,
                    reason,
                });
            }
            Err(err) => {
                diagnostics.push(DeviceDiagnostic {
                    path,
                    name: None,
                    bus_type: None,
                    by_id_paths,
                    capabilities: None,
                    classification: None,
                    reason: format!("cannot open: {}", err),
                });
            }
        }
    }
    diagnostics
}

pub fn scan_existing_devices(
    filter: &DeviceFilter,
    remote_cfg: &RemoteInboundConfig,
) -> Vec<DiscoveredDevice> {
    let mut found = Vec::new();
    for path in event_paths_sorted() {
        if let Some(dev) = classify_device(&path, filter, remote_cfg) {
            found.push(dev);
        }
    }
    found
}

async fn open_hotplug_device_with_retry(path: &Path) -> Option<Device> {
    for attempt in 1..=HOTPLUG_RETRY_ATTEMPTS {
        tokio::time::sleep(Duration::from_millis(HOTPLUG_RETRY_DELAY_MS)).await;
        match Device::open(path) {
            Ok(device) => return Some(device),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                debug!(
                    "Hotplug open '{}' denied (attempt {}/{}), waiting {}ms for udev ACL",
                    path.display(),
                    attempt,
                    HOTPLUG_RETRY_ATTEMPTS,
                    HOTPLUG_RETRY_DELAY_MS
                );
            }
            Err(err) => {
                debug!("Hotplug open '{}' failed: {}", path.display(), err);
                return None;
            }
        }
    }
    warn!(
        "Failed to open hotplugged device '{}' after {} attempts (PermissionDenied)",
        path.display(),
        HOTPLUG_RETRY_ATTEMPTS
    );
    None
}

pub fn spawn_hotplug_scanner(
    tx: mpsc::UnboundedSender<DiscoveredDevice>,
    filter: DeviceFilter,
    remote_cfg: RemoteInboundConfig,
    seen: SeenDevices,
) -> Result<()> {
    for dev in scan_existing_devices(&filter, &remote_cfg) {
        info!(
            "Initial input device detected: {:?} '{}' ({})",
            dev.kind,
            dev.name,
            dev.path.display()
        );
        if let Ok(mut guard) = seen.lock() {
            guard.insert(dev.path.clone());
        }
        let _ = tx.send(dev);
    }

    let inotify = Inotify::init()?;
    inotify.watches().add(
        "/dev/input",
        WatchMask::CREATE | WatchMask::ATTRIB | WatchMask::DELETE,
    )?;

    tokio::spawn(async move {
        let mut buffer = [0u8; 4096];
        let Ok(mut stream) = inotify.into_event_stream(&mut buffer) else {
            warn!("Failed to start inotify async stream on /dev/input");
            return;
        };

        while let Some(event_res) = stream.next().await {
            let Ok(event) = event_res else { continue };
            let Some(name_os) = event.name else { continue };
            let name = name_os.to_string_lossy();
            if !name.starts_with("event") {
                continue;
            }
            let path = PathBuf::from("/dev/input").join(name.as_ref());

            if event.mask.contains(inotify::EventMask::DELETE) {
                if let Ok(mut guard) = seen.lock() {
                    guard.remove(&path);
                }
                continue;
            }
            if seen.lock().map_or(false, |guard| guard.contains(&path)) {
                continue;
            }

            let Some(device) = open_hotplug_device_with_retry(&path).await else {
                continue;
            };
            if let Some(dev) = classify_opened_device(&path, &device, &filter, &remote_cfg) {
                let inserted = seen
                    .lock()
                    .map(|mut guard| guard.insert(path))
                    .unwrap_or(false);
                if inserted {
                    info!(
                        "Hotplugged device detected: {:?} '{}' ({})",
                        dev.kind,
                        dev.name,
                        dev.path.display()
                    );
                    let _ = tx.send(dev);
                }
            }
        }
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qmk_keyboard_with_mouse_keys_and_no_pointer_axes_is_classified_as_keyboard() {
        let filter = DeviceFilter::default();
        let remote_cfg = RemoteInboundConfig::default();
        let qmk_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: true,
            has_rel_xy: false,
            has_abs_pointer: false,
        };
        let kind = classify_capabilities(
            "Keychron Q1 Pro QMK/VIA",
            Path::new("/dev/input/event4"),
            BusType::BUS_USB,
            &["/dev/input/by-id/usb-Keychron_Q1_Pro-event-kbd".to_string()],
            qmk_caps,
            &filter,
            &remote_cfg,
        );
        assert_eq!(kind, Some(DeviceKind::Keyboard));
    }

    #[test]
    fn mouse_and_touchpad_with_pointer_axes_are_classified_as_mouse() {
        let filter = DeviceFilter::default();
        let remote_cfg = RemoteInboundConfig::default();
        let mouse_caps = DeviceCapabilities {
            has_alpha_keys: false,
            has_mouse_buttons: true,
            has_rel_xy: true,
            has_abs_pointer: false,
        };
        assert_eq!(
            classify_capabilities(
                "Logitech G Pro Wireless",
                Path::new("/dev/input/event7"),
                BusType::BUS_USB,
                &[],
                mouse_caps,
                &filter,
                &remote_cfg,
            ),
            Some(DeviceKind::Mouse)
        );

        let touchpad_caps = DeviceCapabilities {
            has_alpha_keys: false,
            has_mouse_buttons: true,
            has_rel_xy: false,
            has_abs_pointer: true,
        };
        assert_eq!(
            classify_capabilities(
                "ELAN0676:00 Touchpad",
                Path::new("/dev/input/event9"),
                BusType::BUS_I2C,
                &[],
                touchpad_caps,
                &filter,
                &remote_cfg,
            ),
            Some(DeviceKind::Mouse)
        );
    }

    #[test]
    fn combo_dongle_not_grabbed_unless_whitelisted_and_exclude_overrides() {
        let remote_cfg = RemoteInboundConfig::default();
        let combo_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: true,
            has_rel_xy: true,
            has_abs_pointer: false,
        };
        let by_id = vec!["/dev/input/by-id/usb-Logitech_USB_Receiver-event-if02".to_string()];

        assert_eq!(
            classify_capabilities(
                "Logitech USB Receiver",
                Path::new("/dev/input/event10"),
                BusType::BUS_USB,
                &by_id,
                combo_caps,
                &DeviceFilter::default(),
                &remote_cfg,
            ),
            Some(DeviceKind::Mouse)
        );

        let include_filter = DeviceFilter::new(
            vec!["/dev/input/by-id/usb-Logitech_USB_Receiver-event-if02".to_string()],
            vec![],
        );
        assert_eq!(
            classify_capabilities(
                "Logitech USB Receiver",
                Path::new("/dev/input/event10"),
                BusType::BUS_USB,
                &by_id,
                combo_caps,
                &include_filter,
                &remote_cfg,
            ),
            Some(DeviceKind::ComboKeyboardMouse)
        );

        let exclude_filter = DeviceFilter::new(vec![], vec!["Keychron".to_string()]);
        let kbd_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: false,
            has_rel_xy: false,
            has_abs_pointer: false,
        };
        assert_eq!(
            classify_capabilities(
                "Keychron Q1 Pro",
                Path::new("/dev/input/event4"),
                BusType::BUS_USB,
                &[],
                kbd_caps,
                &exclude_filter,
                &remote_cfg,
            ),
            None
        );

        assert_eq!(
            classify_capabilities(
                VIRTUAL_KBD_NAME,
                Path::new("/dev/input/event99"),
                BusType::BUS_VIRTUAL,
                &[],
                kbd_caps,
                &DeviceFilter::default(),
                &remote_cfg,
            ),
            None
        );
    }

    #[test]
    fn bus_virtual_combo_classified_as_combo_when_enabled_and_physical_combo_skipped() {
        let filter = DeviceFilter::default();
        let enabled_cfg = RemoteInboundConfig {
            grab_virtual_combo_devices: true,
            ..RemoteInboundConfig::default()
        };
        let disabled_cfg = RemoteInboundConfig {
            grab_virtual_combo_devices: false,
            ..RemoteInboundConfig::default()
        };

        let rel_combo_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: true,
            has_rel_xy: true,
            has_abs_pointer: false,
        };
        let abs_combo_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: true,
            has_rel_xy: false,
            has_abs_pointer: true,
        };

        // Virtual combo (e.g. RustDesk / Sunshine / Deskflow) grabbed as ComboKeyboardMouse
        assert_eq!(
            classify_capabilities(
                "RustDesk uinput combo",
                Path::new("/dev/input/event15"),
                BusType::BUS_VIRTUAL,
                &[],
                rel_combo_caps,
                &filter,
                &enabled_cfg,
            ),
            Some(DeviceKind::ComboKeyboardMouse)
        );
        assert_eq!(
            classify_capabilities(
                "Sunshine Virtual Tablet+Kbd",
                Path::new("/dev/input/event16"),
                BusType::BUS_VIRTUAL,
                &[],
                abs_combo_caps,
                &filter,
                &enabled_cfg,
            ),
            Some(DeviceKind::ComboKeyboardMouse)
        );

        // Disabled via config -> do not grab exclusively (fall back to read-only Mouse)
        assert_eq!(
            classify_capabilities(
                "RustDesk uinput combo",
                Path::new("/dev/input/event15"),
                BusType::BUS_VIRTUAL,
                &[],
                rel_combo_caps,
                &filter,
                &disabled_cfg,
            ),
            Some(DeviceKind::Mouse)
        );

        // Physical combos (USB / i8042) are still safely skipped from exclusive grab
        for bus in [BusType::BUS_USB, BusType::BUS_I8042, BusType::BUS_BLUETOOTH] {
            let (kind, reason) = classify_capabilities_detailed(
                "Physical Combo Receiver",
                Path::new("/dev/input/event11"),
                bus,
                &[],
                rel_combo_caps,
                &filter,
                &enabled_cfg,
            );
            assert_eq!(kind, Some(DeviceKind::Mouse));
            assert!(reason.contains("physical combo skipped"));
        }

        // Physical combo without mouse buttons returns None
        let no_btn_combo = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: false,
            has_rel_xy: true,
            has_abs_pointer: false,
        };
        assert_eq!(
            classify_capabilities(
                "Weird USB Combo",
                Path::new("/dev/input/event12"),
                BusType::BUS_USB,
                &[],
                no_btn_combo,
                &filter,
                &enabled_cfg,
            ),
            None
        );
    }

    #[test]
    fn virtual_ptr_name_and_virtual_kbd_name_are_always_skipped() {
        let include_all = DeviceFilter::new(
            vec![VIRTUAL_KBD_NAME.to_string(), VIRTUAL_PTR_NAME.to_string()],
            vec![],
        );
        let remote_cfg = RemoteInboundConfig::default();

        let ptr_caps = DeviceCapabilities {
            has_alpha_keys: false,
            has_mouse_buttons: true,
            has_rel_xy: true,
            has_abs_pointer: true,
        };
        let combo_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: true,
            has_rel_xy: true,
            has_abs_pointer: true,
        };

        assert_eq!(
            classify_capabilities(
                VIRTUAL_PTR_NAME,
                Path::new("/dev/input/event98"),
                BusType::BUS_VIRTUAL,
                &[],
                ptr_caps,
                &include_all,
                &remote_cfg,
            ),
            None
        );
        assert_eq!(
            classify_capabilities(
                VIRTUAL_PTR_NAME,
                Path::new("/dev/input/event98"),
                BusType::BUS_VIRTUAL,
                &[],
                combo_caps,
                &include_all,
                &remote_cfg,
            ),
            None
        );
        assert_eq!(
            classify_capabilities(
                VIRTUAL_KBD_NAME,
                Path::new("/dev/input/event99"),
                BusType::BUS_VIRTUAL,
                &[],
                combo_caps,
                &include_all,
                &remote_cfg,
            ),
            None
        );
    }

    #[test]
    fn auto_include_virtual_keyboards_bypasses_device_include_and_respects_exclude() {
        let kbd_caps = DeviceCapabilities {
            has_alpha_keys: true,
            has_mouse_buttons: false,
            has_rel_xy: false,
            has_abs_pointer: false,
        };
        let include_only_keychron = DeviceFilter::new(vec!["Keychron".to_string()], vec![]);
        let auto_on = RemoteInboundConfig {
            auto_include_virtual_keyboards: true,
            ..RemoteInboundConfig::default()
        };
        let auto_off = RemoteInboundConfig {
            auto_include_virtual_keyboards: false,
            ..RemoteInboundConfig::default()
        };

        // Physical non-whitelisted keyboard is skipped
        assert_eq!(
            classify_capabilities(
                "Generic USB Keyboard",
                Path::new("/dev/input/event3"),
                BusType::BUS_USB,
                &[],
                kbd_caps,
                &include_only_keychron,
                &auto_on,
            ),
            None
        );

        // BUS_VIRTUAL keyboard bypasses device_include when auto_include_virtual_keyboards = true
        assert_eq!(
            classify_capabilities(
                "Sunshine Keyboard",
                Path::new("/dev/input/event20"),
                BusType::BUS_VIRTUAL,
                &[],
                kbd_caps,
                &include_only_keychron,
                &auto_on,
            ),
            Some(DeviceKind::Keyboard)
        );

        // When auto_include_virtual_keyboards = false, BUS_VIRTUAL respects device_include
        assert_eq!(
            classify_capabilities(
                "Sunshine Keyboard",
                Path::new("/dev/input/event20"),
                BusType::BUS_VIRTUAL,
                &[],
                kbd_caps,
                &include_only_keychron,
                &auto_off,
            ),
            None
        );

        // device_exclude always overrides auto_include_virtual_keyboards
        let exclude_sunshine = DeviceFilter::new(
            vec!["Keychron".to_string()],
            vec!["Sunshine".to_string()],
        );
        assert_eq!(
            classify_capabilities(
                "Sunshine Keyboard",
                Path::new("/dev/input/event20"),
                BusType::BUS_VIRTUAL,
                &[],
                kbd_caps,
                &exclude_sunshine,
                &auto_on,
            ),
            None
        );
    }
}
