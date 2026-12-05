use crate::input::grabber::RouterEvent;
use crate::ipc::WindowMonitor;
use tokio::sync::mpsc;
#[cfg(feature = "x11")]
use tracing::{debug, info};
use tracing::warn;

#[cfg_attr(not(feature = "x11"), allow(dead_code))]
const XTEST_KBD_NAME: &str = "Virtual core XTEST keyboard";
#[cfg_attr(not(feature = "x11"), allow(dead_code))]
const XTEST_PTR_NAME: &str = "Virtual core XTEST pointer";
#[cfg_attr(not(feature = "x11"), allow(dead_code))]
const EXCLUDED_VIRTUAL_NAMES: &[&str] = &[
    crate::xkb_gen::VIRTUAL_KBD_NAME,
    crate::xkb_gen::VIRTUAL_PTR_NAME,
];

/// Converts an X11 evdev keycode (`evdev + 8`) into a Linux evdev keycode.
/// Returns `None` for invalid X11 keycodes (`< 8`) or out-of-range values.
#[cfg_attr(not(feature = "x11"), allow(dead_code))]
pub fn x11_keycode_to_evdev(x11_keycode: u32) -> Option<u16> {
    if x11_keycode < 8 {
        return None;
    }
    u16::try_from(x11_keycode - 8).ok()
}

#[cfg_attr(not(feature = "x11"), allow(dead_code))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct XTestDeviceIds {
    kbd_id: Option<u16>,
    ptr_id: Option<u16>,
    excluded_ids: Vec<u16>,
}

#[cfg_attr(not(feature = "x11"), allow(dead_code))]
impl XTestDeviceIds {
    fn from_device_list<'a, I>(devices: I) -> Self
    where
        I: IntoIterator<Item = (u16, &'a str)>,
    {
        let mut ids = Self::default();
        for (device_id, raw_name) in devices {
            let name = raw_name.trim();
            if EXCLUDED_VIRTUAL_NAMES
                .iter()
                .any(|&excluded| name.eq_ignore_ascii_case(excluded) || name.contains(excluded))
            {
                ids.excluded_ids.push(device_id);
                continue;
            }
            if name == XTEST_KBD_NAME {
                ids.kbd_id = Some(device_id);
            } else if name == XTEST_PTR_NAME {
                ids.ptr_id = Some(device_id);
            }
        }
        ids
    }

    fn is_xtest_keyboard(&self, deviceid: u16, sourceid: u16) -> bool {
        !self.excluded_ids.contains(&deviceid)
            && !self.excluded_ids.contains(&sourceid)
            && self.kbd_id == Some(deviceid)
    }

    fn is_xtest_pointer(&self, deviceid: u16, sourceid: u16) -> bool {
        !self.excluded_ids.contains(&deviceid)
            && !self.excluded_ids.contains(&sourceid)
            && self.ptr_id == Some(deviceid)
    }
}

#[cfg(feature = "x11")]
fn is_pure_x11_session() -> bool {
    std::env::var_os("DISPLAY")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
        && std::env::var_os("WAYLAND_DISPLAY")
            .map(|v| v.is_empty())
            .unwrap_or(true)
}

pub struct X11Monitor {
    x11_xtest_shadow_tap: bool,
}

impl X11Monitor {
    pub fn new(x11_xtest_shadow_tap: bool) -> Self {
        Self {
            x11_xtest_shadow_tap,
        }
    }
}

impl WindowMonitor for X11Monitor {
    fn name(&self) -> &'static str {
        if self.x11_xtest_shadow_tap {
            "X11 _NET_ACTIVE_WINDOW + XKB Self-Heal + XTest Shadow-Tap"
        } else {
            "X11 _NET_ACTIVE_WINDOW + XKB Self-Heal"
        }
    }

    fn spawn(self: Box<Self>, router_tx: mpsc::UnboundedSender<RouterEvent>) {
        #[cfg(feature = "x11")]
        {
            let x11_xtest_shadow_tap = self.x11_xtest_shadow_tap;
            let (heal_tx, mut heal_rx) = mpsc::unbounded_channel::<()>();
            tokio::spawn(async move {
                while heal_rx.recv().await.is_some() {
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    while heal_rx.try_recv().is_ok() {}

                    if let Some((layouts, active_idx)) =
                        crate::ipc::kde::query_current_kde_state().await
                    {
                        crate::ipc::x11_xkb::ensure_x11_vi_uinput_keymap(
                            Some(&layouts),
                            Some(active_idx),
                        )
                        .await;
                    } else {
                        crate::ipc::x11_xkb::ensure_x11_vi_uinput_keymap(None, None).await;
                    }
                }
            });

            std::thread::spawn(move || {
                if let Err(err) = run_x11_loop(router_tx, heal_tx, x11_xtest_shadow_tap) {
                    warn!("X11 window/keymap monitor stopped: {:#}", err);
                }
            });
        }

        #[cfg(not(feature = "x11"))]
        {
            let _ = router_tx;
            let _ = self.x11_xtest_shadow_tap;
            warn!("Built without `x11` feature; X11 window monitor disabled.");
        }
    }
}

#[cfg(feature = "x11")]
fn query_xtest_devices<C: x11rb::connection::Connection>(conn: &C) -> anyhow::Result<XTestDeviceIds> {
    use x11rb::protocol::xinput;

    let reply = xinput::xi_query_device(conn, xinput::Device::ALL)?.reply()?;
    let owned: Vec<(u16, String)> = reply
        .infos
        .iter()
        .map(|info| {
            (
                info.deviceid,
                String::from_utf8_lossy(&info.name).into_owned(),
            )
        })
        .collect();
    let ids = XTestDeviceIds::from_device_list(owned.iter().map(|(id, name)| (*id, name.as_str())));
    Ok(ids)
}

#[cfg(feature = "x11")]
fn init_xtest_shadow_tap<C: x11rb::connection::Connection>(
    conn: &C,
    root: x11rb::protocol::xproto::Window,
) -> anyhow::Result<XTestDeviceIds> {
    use x11rb::protocol::xinput;

    let ver = xinput::xi_query_version(conn, 2, 2)?.reply()?;
    debug!(
        "XInput2 version negotiated: {}.{}",
        ver.major_version, ver.minor_version
    );

    let ids = query_xtest_devices(conn)?;
    let xi_mask = xinput::XIEventMask::RAW_KEY_PRESS
        | xinput::XIEventMask::RAW_KEY_RELEASE
        | xinput::XIEventMask::RAW_BUTTON_PRESS
        | xinput::XIEventMask::HIERARCHY;
    let masks = [xinput::EventMask {
        deviceid: xinput::Device::ALL.into(),
        mask: vec![xi_mask],
    }];
    xinput::xi_select_events(conn, root, &masks)?.check()?;
    conn.flush()?;
    Ok(ids)
}

#[cfg(feature = "x11")]
fn run_x11_loop(
    router_tx: mpsc::UnboundedSender<RouterEvent>,
    heal_tx: mpsc::UnboundedSender<()>,
    x11_xtest_shadow_tap: bool,
) -> anyhow::Result<()> {
    use evdev::Key;
    use x11rb::connection::Connection;
    use x11rb::protocol::xinput;
    use x11rb::protocol::xproto::*;
    use x11rb::protocol::Event;

    let (conn, screen_num) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen_num].root;

    let net_active = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW")?.reply()?.atom;
    let wm_class: Atom = AtomEnum::WM_CLASS.into();

    conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.flush()?;

    let mut xtest_devices: Option<XTestDeviceIds> = if x11_xtest_shadow_tap {
        if !is_pure_x11_session() {
            info!(
                "X11 XTest Shadow-Tap skipped: WAYLAND_DISPLAY is active (pure X11 sessions only)."
            );
            None
        } else {
            match init_xtest_shadow_tap(&conn, root) {
                Ok(ids) => {
                    info!(
                        "X11 XTest Shadow-Tap enabled (xtest_kbd={:?}, xtest_ptr={:?}, excluded={:?})",
                        ids.kbd_id, ids.ptr_id, ids.excluded_ids
                    );
                    Some(ids)
                }
                Err(err) => {
                    warn!(
                        "Failed to enable X11 XTest Shadow-Tap via XInput2: {:#} (continuing with focus/XKB monitor)",
                        err
                    );
                    None
                }
            }
        }
    } else {
        None
    };

    loop {
        let event = conn.wait_for_event()?;
        match event {
            Event::MappingNotify(mapping) => {
                if mapping.request == Mapping::KEYBOARD {
                    debug!("X11 MappingNotify(KEYBOARD) — scheduling XKB health check");
                    let _ = heal_tx.send(());
                }
            }
            Event::PropertyNotify(prop) => {
                if prop.atom != net_active {
                    continue;
                }
                let reply = conn
                    .get_property(false, root, net_active, AtomEnum::WINDOW, 0, 1)?
                    .reply()?;
                let Some(win_id) = reply.value32().and_then(|mut it| it.next()) else {
                    continue;
                };
                if win_id == 0 {
                    continue;
                }

                let class_reply = conn
                    .get_property(false, win_id, wm_class, AtomEnum::STRING, 0, 64)?
                    .reply()?;
                let raw = String::from_utf8_lossy(&class_reply.value);
                let parts: Vec<&str> = raw.split('\0').filter(|s| !s.is_empty()).collect();
                let app_class = parts
                    .get(1)
                    .or_else(|| parts.first())
                    .copied()
                    .unwrap_or("")
                    .to_string();

                debug!("X11 _NET_ACTIVE_WINDOW: class='{}'", app_class);
                let _ = router_tx.send(RouterEvent::WindowFocusChanged {
                    app_class,
                    is_xwayland: true,
                });
            }
            Event::XinputHierarchy(_) => {
                if let Some(current_ids) = xtest_devices.as_mut() {
                    match query_xtest_devices(&conn) {
                        Ok(updated) => {
                            if updated != *current_ids {
                                info!(
                                    "XInput2 hierarchy changed: xtest_kbd={:?}, xtest_ptr={:?}, excluded={:?}",
                                    updated.kbd_id, updated.ptr_id, updated.excluded_ids
                                );
                                *current_ids = updated;
                            }
                        }
                        Err(err) => {
                            warn!("Failed to re-query XInput2 devices on hierarchy event: {:#}", err);
                        }
                    }
                }
            }
            Event::XinputRawKeyPress(ev) => {
                if let Some(ids) = &xtest_devices {
                    if ids.is_xtest_keyboard(ev.deviceid, ev.sourceid) {
                        if let Some(code) = x11_keycode_to_evdev(ev.detail) {
                            let is_repeat =
                                u32::from(ev.flags) & u32::from(xinput::KeyEventFlags::KEY_REPEAT) != 0;
                            let value = if is_repeat { 2 } else { 1 };
                            let _ = router_tx.send(RouterEvent::RemoteShadowKey {
                                code: Key::new(code),
                                value,
                            });
                        }
                    }
                }
            }
            Event::XinputRawKeyRelease(ev) => {
                if let Some(ids) = &xtest_devices {
                    if ids.is_xtest_keyboard(ev.deviceid, ev.sourceid) {
                        if let Some(code) = x11_keycode_to_evdev(ev.detail) {
                            let _ = router_tx.send(RouterEvent::RemoteShadowKey {
                                code: Key::new(code),
                                value: 0,
                            });
                        }
                    }
                }
            }
            Event::XinputRawButtonPress(ev) => {
                if let Some(ids) = &xtest_devices {
                    if ids.is_xtest_pointer(ev.deviceid, ev.sourceid)
                        && matches!(ev.detail, 1 | 2 | 3)
                    {
                        let _ = router_tx.send(RouterEvent::MouseReset);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_keycode_conversion_checks_lower_and_upper_bounds() {
        assert_eq!(x11_keycode_to_evdev(0), None);
        assert_eq!(x11_keycode_to_evdev(7), None);
        assert_eq!(x11_keycode_to_evdev(8), Some(0));
        // KEY_A is evdev 30 -> X11 keycode 38
        assert_eq!(x11_keycode_to_evdev(38), Some(evdev::Key::KEY_A.code()));
        // KEY_SPACE is evdev 57 -> X11 keycode 65
        assert_eq!(x11_keycode_to_evdev(65), Some(evdev::Key::KEY_SPACE.code()));
        assert_eq!(x11_keycode_to_evdev(u32::MAX), None);
    }

    #[test]
    fn xtest_device_discovery_isolates_xtest_and_excludes_virtual_uinput_devices() {
        let devices = [
            (2u16, "Virtual core pointer"),
            (3u16, "Virtual core keyboard"),
            (4u16, "Virtual core XTEST pointer"),
            (5u16, "Virtual core XTEST keyboard"),
            (11u16, "AT Translated Set 2 keyboard"),
            (14u16, "vi-uinput-virtual-kbd"),
            (15u16, "vi-uinput-virtual-ptr"),
        ];
        let ids = XTestDeviceIds::from_device_list(devices);
        assert_eq!(ids.kbd_id, Some(5));
        assert_eq!(ids.ptr_id, Some(4));
        assert_eq!(ids.excluded_ids, vec![14, 15]);

        // Only XTEST slave events pass
        assert!(ids.is_xtest_keyboard(5, 5));
        assert!(ids.is_xtest_pointer(4, 4));

        // Master keyboard/pointer duplicates are ignored
        assert!(!ids.is_xtest_keyboard(3, 5));
        assert!(!ids.is_xtest_pointer(2, 4));

        // Physical keyboards and our own virtual uinput devices are strictly excluded (zero feedback loop)
        assert!(!ids.is_xtest_keyboard(11, 11));
        assert!(!ids.is_xtest_keyboard(14, 14));
        assert!(!ids.is_xtest_keyboard(5, 14));
        assert!(!ids.is_xtest_pointer(15, 15));
        assert!(!ids.is_xtest_pointer(4, 15));
    }
}
