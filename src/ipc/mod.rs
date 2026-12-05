pub mod bridge;
pub mod fcitx5;
pub mod gnome;
pub mod hyprland;
pub mod kde;
pub mod sway;
pub mod x11;
pub mod x11_xkb;

use crate::input::grabber::RouterEvent;
use std::env;
use tokio::sync::mpsc;
use tracing::info;

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFocusInfo {
    pub app_class: String,
    pub is_xwayland: bool,
}

pub trait WindowMonitor: Send + Sync {
    fn name(&self) -> &'static str;
    fn spawn(self: Box<Self>, router_tx: mpsc::UnboundedSender<RouterEvent>);
}

pub fn spawn_active_window_monitor(
    router_tx: mpsc::UnboundedSender<RouterEvent>,
    x11_xtest_shadow_tap: bool,
) {
    let desktop = env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_uppercase();
    let is_gnome = desktop.contains("GNOME");
    let is_kde = desktop.contains("KDE");
    let mut started_any = false;

    if is_gnome {
        info!("Detected GNOME session — starting input-source layout sync.");
        gnome::spawn_gnome_layout_monitor(router_tx.clone());
        fcitx5::spawn_fcitx5_guard_if_running(router_tx.clone());
        started_any = true;
    } else if is_kde {
        info!("Detected KDE session — starting D-Bus layout sync.");
        kde::spawn_kde_layout_monitor(router_tx.clone());
        fcitx5::spawn_fcitx5_guard_if_running(router_tx.clone());
        started_any = true;
    }

    let monitor: Option<Box<dyn WindowMonitor>> = if env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok()
    {
        Some(Box::new(hyprland::HyprlandMonitor))
    } else if env::var("SWAYSOCK").is_ok() || env::var("I3SOCK").is_ok() {
        Some(Box::new(sway::SwayMonitor))
    } else if env::var("DISPLAY").is_ok() && !is_gnome && !is_kde {
        Some(Box::new(x11::X11Monitor::new(x11_xtest_shadow_tap)))
    } else if env::var("DISPLAY").is_ok() && env::var("WAYLAND_DISPLAY").is_err() {
        Some(Box::new(x11::X11Monitor::new(x11_xtest_shadow_tap)))
    } else {
        None
    };

    if let Some(m) = monitor {
        info!("Starting compositor IPC window monitor: {}", m.name());
        m.spawn(router_tx);
        started_any = true;
    }

    if !started_any {
        info!("No desktop session env detected; waiting for `--ipc-bridge` events.");
    }
}
