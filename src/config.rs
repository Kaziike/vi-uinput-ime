use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputMethod {
    #[default]
    Telex,
    Vni,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToneStyle {
    /// hoà, thuý, uỷ
    New,
    /// hòa, thúy, ủy
    Old,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToggleHotkey {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "ctrl+space")]
    CtrlSpace,
    #[serde(rename = "super+space")]
    SuperSpace,
}

fn default_state_file() -> String {
    "/run/vi-uinput-ime/state".to_string()
}

fn default_xkb_keymap_path() -> String {
    "/etc/vi-uinput-ime/vn_virtual.xkb".to_string()
}

fn default_ipc_socket_path() -> String {
    "/run/vi-uinput-ime/ipc.sock".to_string()
}

fn default_sync_desktop_layout() -> bool {
    true
}

fn default_auto_restore_non_vn() -> bool {
    true
}

fn default_browser_autocomplete_fix_apps() -> Vec<String> {
    [
        "chromium",
        "google-chrome",
        "brave",
        "firefox",
        "microsoft-edge",
        "vivaldi",
        "zen",
        "opera",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

fn default_grab_virtual_combo_devices() -> bool {
    true
}

fn default_auto_include_virtual_keyboards() -> bool {
    true
}

fn default_x11_xtest_shadow_tap() -> bool {
    false
}

fn default_xtest_lead_delay_ms() -> u64 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralConfig {
    #[serde(default)]
    pub input_method: InputMethod,
    pub tone_style: ToneStyle,
    pub enabled_on_start: bool,
    #[serde(default = "default_sync_desktop_layout")]
    pub sync_desktop_layout: bool,
    #[serde(default = "default_auto_restore_non_vn")]
    pub auto_restore_non_vn: bool,
    #[serde(default = "default_state_file")]
    pub state_file: String,
    #[serde(default = "default_xkb_keymap_path")]
    pub xkb_keymap_path: String,
    #[serde(default = "default_ipc_socket_path")]
    pub ipc_socket_path: String,
    #[serde(default)]
    pub device_include: Vec<String>,
    #[serde(default)]
    pub device_exclude: Vec<String>,
    #[serde(default)]
    pub passthrough_apps: Vec<String>,
    #[serde(default = "default_browser_autocomplete_fix_apps")]
    pub browser_autocomplete_fix_apps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotkeyConfig {
    pub toggle: ToggleHotkey,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelayConfig {
    pub default_ms: u64,
    pub xwayland_ms: u64,
    #[serde(default)]
    pub apps: HashMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteInboundConfig {
    #[serde(default = "default_grab_virtual_combo_devices")]
    pub grab_virtual_combo_devices: bool,
    #[serde(default = "default_auto_include_virtual_keyboards")]
    pub auto_include_virtual_keyboards: bool,
    #[serde(default = "default_x11_xtest_shadow_tap")]
    pub x11_xtest_shadow_tap: bool,
    #[serde(default = "default_xtest_lead_delay_ms")]
    pub xtest_lead_delay_ms: u64,
}

impl Default for RemoteInboundConfig {
    fn default() -> Self {
        Self {
            grab_virtual_combo_devices: default_grab_virtual_combo_devices(),
            auto_include_virtual_keyboards: default_auto_include_virtual_keyboards(),
            x11_xtest_shadow_tap: default_x11_xtest_shadow_tap(),
            xtest_lead_delay_ms: default_xtest_lead_delay_ms(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub hotkey: HotkeyConfig,
    pub delays: DelayConfig,
    #[serde(default)]
    pub remote_inbound: RemoteInboundConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut apps = HashMap::new();
        for (k, v) in [
            ("foot", 0),
            ("alacritty", 1),
            ("kitty", 1),
            ("wezterm", 1),
            ("ghostty", 1),
            ("nautilus", 1),
            ("dolphin", 1),
            ("chromium", 4),
            ("google-chrome", 4),
            ("brave", 4),
            ("brave-browser", 4),
            ("firefox", 3),
            ("code", 5),
            ("code-oss", 5),
            ("codium", 5),
            ("discord", 5),
            ("slack", 5),
            ("obsidian", 4),
            ("steam", 8),
            ("jetbrains", 7),
            ("libreoffice", 6),
        ] {
            apps.insert(k.to_string(), v);
        }

        Self {
            general: GeneralConfig {
                input_method: InputMethod::default(),
                tone_style: ToneStyle::New,
                enabled_on_start: true,
                sync_desktop_layout: default_sync_desktop_layout(),
                auto_restore_non_vn: default_auto_restore_non_vn(),
                state_file: default_state_file(),
                xkb_keymap_path: default_xkb_keymap_path(),
                ipc_socket_path: default_ipc_socket_path(),
                device_include: Vec::new(),
                device_exclude: Vec::new(),
                passthrough_apps: Vec::new(),
                browser_autocomplete_fix_apps: default_browser_autocomplete_fix_apps(),
            },
            hotkey: HotkeyConfig {
                toggle: ToggleHotkey::None,
            },
            delays: DelayConfig {
                default_ms: 2,
                xwayland_ms: 8,
                apps,
            },
            remote_inbound: RemoteInboundConfig::default(),
        }
    }
}

fn matches_app_list(patterns: &[String], app_class: &str) -> bool {
    let needle = app_class.trim().to_ascii_lowercase();
    patterns.iter().any(|raw| {
        let pat = raw.trim().to_ascii_lowercase();
        pat == "*" || (!pat.is_empty() && !needle.is_empty() && needle.contains(&pat))
    })
}

impl AppConfig {
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file: {}", path.display()))?;
        let parsed: AppConfig = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML config: {}", path.display()))?;
        Ok(parsed)
    }

    pub fn resolve_delay_ms(&self, app_class: &str, is_xwayland: bool) -> u64 {
        let needle = app_class.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            if let Some(&ms) = self.delays.apps.get(&needle) {
                return ms;
            }
            let mut best: Option<(usize, u64)> = None;
            for (pattern, &ms) in &self.delays.apps {
                let pat = pattern.to_ascii_lowercase();
                if needle.contains(&pat) {
                    let len = pat.len();
                    if best.map_or(true, |(best_len, _)| len > best_len) {
                        best = Some((len, ms));
                    }
                }
            }
            if let Some((_, ms)) = best {
                return ms;
            }
        }
        if is_xwayland {
            return self.delays.xwayland_ms;
        }
        self.delays.default_ms
    }

    pub fn is_passthrough_app(&self, app_class: &str) -> bool {
        matches_app_list(&self.general.passthrough_apps, app_class)
    }

    pub fn is_browser_autocomplete_fix_app(&self, app_class: &str) -> bool {
        matches_app_list(&self.general.browser_autocomplete_fix_apps, app_class)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_toml_and_resolves_app_delays() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.general.input_method, InputMethod::Telex);
        assert_eq!(cfg.general.state_file, "/run/vi-uinput-ime/state");
        assert_eq!(cfg.general.ipc_socket_path, "/run/vi-uinput-ime/ipc.sock");
        assert_eq!(cfg.hotkey.toggle, ToggleHotkey::None);
        assert!(cfg.general.sync_desktop_layout);
        assert!(cfg.general.auto_restore_non_vn);
        assert_eq!(cfg.resolve_delay_ms("foot", false), 0);
        assert_eq!(cfg.resolve_delay_ms("Alacritty", false), 1);
        assert_eq!(cfg.resolve_delay_ms("chromium-browser", false), 4);
        assert_eq!(cfg.resolve_delay_ms("Code", false), 5);
        assert_eq!(cfg.resolve_delay_ms("unknown-x11-app", true), 8);
        assert_eq!(cfg.resolve_delay_ms("unknown-wayland-app", false), 2);
        assert!(cfg.is_browser_autocomplete_fix_app("Google-chrome"));
        assert!(cfg.is_browser_autocomplete_fix_app("brave"));
        assert!(cfg.is_browser_autocomplete_fix_app("brave-browser"));
        assert!(cfg.is_browser_autocomplete_fix_app("firefox-esr"));
        assert!(cfg.is_browser_autocomplete_fix_app("zen-alpha"));
        assert!(!cfg.is_browser_autocomplete_fix_app("alacritty"));
        assert!(cfg.remote_inbound.grab_virtual_combo_devices);
        assert!(cfg.remote_inbound.auto_include_virtual_keyboards);
        assert!(!cfg.remote_inbound.x11_xtest_shadow_tap);
        assert_eq!(cfg.remote_inbound.xtest_lead_delay_ms, 2);

        let default_toml = include_str!("../config/default_config.toml");
        let parsed: AppConfig = toml::from_str(default_toml).expect("parse default_config.toml");
        assert_eq!(parsed.general.input_method, InputMethod::Telex);
        assert_eq!(parsed.hotkey.toggle, ToggleHotkey::None);
        assert!(parsed.general.sync_desktop_layout);
        assert!(parsed.general.auto_restore_non_vn);
        assert!(parsed.general.passthrough_apps.is_empty());
        assert!(!parsed.is_passthrough_app("steam_app_1568590"));
        assert!(parsed.is_browser_autocomplete_fix_app("brave-browser"));
        assert!(parsed.remote_inbound.grab_virtual_combo_devices);
        assert!(parsed.remote_inbound.auto_include_virtual_keyboards);
        assert!(!parsed.remote_inbound.x11_xtest_shadow_tap);
        assert_eq!(parsed.remote_inbound.xtest_lead_delay_ms, 2);

        let mut with_games = parsed;
        with_games.general.passthrough_apps =
            vec!["steam_app_".to_string(), "Minecraft".to_string()];
        assert!(with_games.is_passthrough_app("steam_app_1568590"));
        assert!(with_games.is_passthrough_app("Minecraft* 1.21.4"));
        assert!(!with_games.is_passthrough_app("firefox"));

        // Backward compatibility: config without `input_method` or `browser_autocomplete_fix_apps`
        let legacy_toml = r#"
[general]
tone_style = "old"
enabled_on_start = true
state_file = "/run/vi-uinput-ime/state"
xkb_keymap_path = "/etc/vi-uinput-ime/vn_virtual.xkb"

[hotkey]
toggle = "none"

[delays]
default_ms = 2
xwayland_ms = 8
"#;
        let legacy: AppConfig = toml::from_str(legacy_toml).expect("parse legacy config");
        assert_eq!(legacy.general.input_method, InputMethod::Telex);
        assert_eq!(legacy.general.tone_style, ToneStyle::Old);
        assert!(legacy.is_browser_autocomplete_fix_app("chromium"));
        assert!(legacy.remote_inbound.grab_virtual_combo_devices);
        assert!(legacy.remote_inbound.auto_include_virtual_keyboards);
        assert!(!legacy.remote_inbound.x11_xtest_shadow_tap);
        assert_eq!(legacy.remote_inbound.xtest_lead_delay_ms, 2);

        // VNI config + disabled browser fix
        let vni_toml = r#"
[general]
input_method = "vni"
tone_style = "new"
enabled_on_start = true
browser_autocomplete_fix_apps = []

[hotkey]
toggle = "ctrl+space"

[delays]
default_ms = 2
xwayland_ms = 8
"#;
        let vni: AppConfig = toml::from_str(vni_toml).expect("parse vni config");
        assert_eq!(vni.general.input_method, InputMethod::Vni);
        assert!(!vni.is_browser_autocomplete_fix_app("chromium"));

        // Remote inbound defaults on AppConfig::default(), default_config.toml, and legacy config
        assert_eq!(cfg.remote_inbound, RemoteInboundConfig::default());
        assert!(cfg.remote_inbound.grab_virtual_combo_devices);
        assert!(cfg.remote_inbound.auto_include_virtual_keyboards);
        assert!(!cfg.remote_inbound.x11_xtest_shadow_tap);
        assert_eq!(cfg.remote_inbound.xtest_lead_delay_ms, 2);
        assert_eq!(legacy.remote_inbound, RemoteInboundConfig::default());
        assert_eq!(vni.remote_inbound, RemoteInboundConfig::default());

        let parsed_default: AppConfig =
            toml::from_str(default_toml).expect("re-parse default_config.toml");
        assert_eq!(parsed_default.remote_inbound, RemoteInboundConfig::default());

        // Partial [remote_inbound] fills unspecified fields with defaults
        let partial_remote_toml = r#"
[general]
tone_style = "new"
enabled_on_start = true

[hotkey]
toggle = "none"

[delays]
default_ms = 2
xwayland_ms = 8

[remote_inbound]
x11_xtest_shadow_tap = true
xtest_lead_delay_ms = 5
"#;
        let partial: AppConfig =
            toml::from_str(partial_remote_toml).expect("parse partial remote_inbound");
        assert!(partial.remote_inbound.grab_virtual_combo_devices);
        assert!(partial.remote_inbound.auto_include_virtual_keyboards);
        assert!(partial.remote_inbound.x11_xtest_shadow_tap);
        assert_eq!(partial.remote_inbound.xtest_lead_delay_ms, 5);
    }
}
