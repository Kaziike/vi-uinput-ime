use evdev::Key;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::OnceLock;

/// Virtual uinput keyboard identity (must match compositor `device {}` block on Hyprland/Sway).
pub const VIRTUAL_KBD_NAME: &str = "vi-uinput-virtual-kbd";
pub const VIRTUAL_KBD_VENDOR_ID: u16 = 0x1209; // pid.codes open hardware
pub const VIRTUAL_KBD_PRODUCT_ID: u16 = 0x0001;

/// Modifier key used to activate XKB `ISO_Level5_Shift` (`Mod3` / `LevelFive`).
/// Uses `KEY_MACRO` (`<I120>`, Linux EV_KEY 112, XKB 120) because:
///   1. `+inet(evdev)` does NOT map `<I120>`, so its `ISO_Level5_Shift` keysym is NEVER
///      overwritten (unlike `<HENK>`, which `+inet(evdev)` overwrites back to `Henkan_Mode`).
///   2. Never touches `Mod1` (`Alt`), `Mod4` (`Super`), or `Control`.
pub const LEVEL5_MODIFIER_KEY: Key = Key::KEY_MACRO;

/// Companion modifier key used together with `LEVEL5_MODIFIER_KEY` to reach XKB Level7/Level8
/// (`ISO_Level3_Shift` / `Mod5` / `LevelThree`).
/// Uses `KEY_SETUP` (`<I149>`, Linux EV_KEY 141, XKB 149) which is also completely untouched by
/// `pc`, `us`, and `+inet(evdev)`.
pub const LEVEL3_MODIFIER_KEY: Key = Key::KEY_SETUP;

/// Key combination emitted to `/dev/uinput` to produce a single precomposed Vietnamese character
/// via our custom XKB keymap (`vn_virtual.xkb` or GNOME/KDE RMLVO `symbols/vi_uinput`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub key: Key,
    pub level5: bool,
    pub level3: bool,
    pub shift: bool,
}

/// Static descriptor for one standard US 104-key printable carrier slot holding up to 4 Vietnamese
/// characters across XKB Level5/Level6 and Level7/Level8 (`EIGHT_LEVEL` for digits/punctuation,
/// `EIGHT_LEVEL_SEMIALPHABETIC` for US letters).
#[derive(Debug, Clone, Copy)]
pub struct VnKeySlot {
    pub key: Key,
    pub xkb_name: &'static str,
    pub base_l1: &'static str,
    pub base_l2: &'static str,
    /// True for alphabetic keys (`a..z`) so XKB uses `EIGHT_LEVEL_SEMIALPHABETIC` (preserving
    /// native CapsLock on Level1/Level2 without ever falling back to Level1 on Level5/6).
    pub is_alpha: bool,
    /// Level5 (lower) & Level6 (upper) via `LEVEL5_MODIFIER_KEY` (+ optional Shift)
    pub l5_lower: char,
    pub l6_upper: char,
    /// Optional Level7 (lower) & Level8 (upper) via `LEVEL5_MODIFIER_KEY` + `LEVEL3_MODIFIER_KEY` (+ optional Shift)
    pub l78: Option<(char, char)>,
}

impl VnKeySlot {
    pub const fn xkb_type(&self) -> &'static str {
        if self.is_alpha {
            "VI_EIGHT_LEVEL_ALPHA"
        } else {
            "VI_EIGHT_LEVEL"
        }
    }
}

/// Canonical 34-carrier table covering all 134 precomposed Vietnamese diacritic characters
/// (67 lowercase + 67 uppercase) across XKB Levels 5–8:
///   - 100% standard US 104-key printable keys ONLY (`evdev <= 53`, guaranteed Chromium `DomCode` + `VKEY`)
///   - ZERO `KEY_F1..KEY_F24` (eliminates `oo` -> `F3`, `owis` -> `F11`, `uw` -> `XF86AudioMicMute`)
///   - ZERO exotic/non-US/NoSymbol evdev codes (`AB11`, `JPCM`, `AE13`, `I154..I230`), which
///     Chromium/Ozone Wayland drops as `DomCode::NONE` / `VKEY_UNKNOWN` (fixing `đ`, `ư + dấu`, `i + dấu`)
///   - ZERO keys overwritten by `+inet(evdev)` or `srvr_ctrl(fkey2vt)`
///
/// Carrier keys used (34 total, all `evdev <= 53`):
///   - 10 top-row digits: `KEY_1..KEY_0` (`AE01..AE10`, `EIGHT_LEVEL`)
///   - 11 standard US punctuation keys: `- = [ ] ; ' \` \ , . /` (`EIGHT_LEVEL`)
///   - 13 standard US QWERTY letters: `Q W E R T Y U I O P A S D` (`EIGHT_LEVEL_SEMIALPHABETIC`)
pub const VN_KEY_SLOTS: [VnKeySlot; 34] = [
    // 1..10: Top-row digits (Level5/6: a-group 1..10 | Level7/8: o-group 1..10)
    VnKeySlot { key: Key::KEY_1, xkb_name: "AE01", base_l1: "1", base_l2: "exclam", is_alpha: false, l5_lower: 'à', l6_upper: 'À', l78: Some(('ò', 'Ò')) },
    VnKeySlot { key: Key::KEY_2, xkb_name: "AE02", base_l1: "2", base_l2: "at", is_alpha: false, l5_lower: 'á', l6_upper: 'Á', l78: Some(('ó', 'Ó')) },
    VnKeySlot { key: Key::KEY_3, xkb_name: "AE03", base_l1: "3", base_l2: "numbersign", is_alpha: false, l5_lower: 'ả', l6_upper: 'Ả', l78: Some(('ỏ', 'Ỏ')) },
    VnKeySlot { key: Key::KEY_4, xkb_name: "AE04", base_l1: "4", base_l2: "dollar", is_alpha: false, l5_lower: 'ã', l6_upper: 'Ã', l78: Some(('õ', 'Õ')) },
    VnKeySlot { key: Key::KEY_5, xkb_name: "AE05", base_l1: "5", base_l2: "percent", is_alpha: false, l5_lower: 'ạ', l6_upper: 'Ạ', l78: Some(('ọ', 'Ọ')) },
    VnKeySlot { key: Key::KEY_6, xkb_name: "AE06", base_l1: "6", base_l2: "asciicircum", is_alpha: false, l5_lower: 'ă', l6_upper: 'Ă', l78: Some(('ô', 'Ô')) },
    VnKeySlot { key: Key::KEY_7, xkb_name: "AE07", base_l1: "7", base_l2: "ampersand", is_alpha: false, l5_lower: 'ằ', l6_upper: 'Ằ', l78: Some(('ồ', 'Ồ')) },
    VnKeySlot { key: Key::KEY_8, xkb_name: "AE08", base_l1: "8", base_l2: "asterisk", is_alpha: false, l5_lower: 'ắ', l6_upper: 'Ắ', l78: Some(('ố', 'Ố')) },
    VnKeySlot { key: Key::KEY_9, xkb_name: "AE09", base_l1: "9", base_l2: "parenleft", is_alpha: false, l5_lower: 'ẳ', l6_upper: 'Ẳ', l78: Some(('ổ', 'Ổ')) },
    VnKeySlot { key: Key::KEY_0, xkb_name: "AE10", base_l1: "0", base_l2: "parenright", is_alpha: false, l5_lower: 'ẵ', l6_upper: 'Ẵ', l78: Some(('ỗ', 'Ỗ')) },

    // 11..21: Standard US punctuation (Level5/6: a-group 11..17 + e-group 1..4 | Level7/8: o-group 11..17 + u-group 1..4)
    VnKeySlot { key: Key::KEY_MINUS, xkb_name: "AE11", base_l1: "minus", base_l2: "underscore", is_alpha: false, l5_lower: 'ặ', l6_upper: 'Ặ', l78: Some(('ộ', 'Ộ')) },
    VnKeySlot { key: Key::KEY_EQUAL, xkb_name: "AE12", base_l1: "equal", base_l2: "plus", is_alpha: false, l5_lower: 'â', l6_upper: 'Â', l78: Some(('ơ', 'Ơ')) },
    VnKeySlot { key: Key::KEY_LEFTBRACE, xkb_name: "AD11", base_l1: "bracketleft", base_l2: "braceleft", is_alpha: false, l5_lower: 'ầ', l6_upper: 'Ầ', l78: Some(('ờ', 'Ờ')) },
    VnKeySlot { key: Key::KEY_RIGHTBRACE, xkb_name: "AD12", base_l1: "bracketright", base_l2: "braceright", is_alpha: false, l5_lower: 'ấ', l6_upper: 'Ấ', l78: Some(('ớ', 'Ớ')) },
    VnKeySlot { key: Key::KEY_SEMICOLON, xkb_name: "AC10", base_l1: "semicolon", base_l2: "colon", is_alpha: false, l5_lower: 'ẩ', l6_upper: 'Ẩ', l78: Some(('ở', 'Ở')) },
    VnKeySlot { key: Key::KEY_APOSTROPHE, xkb_name: "AC11", base_l1: "apostrophe", base_l2: "quotedbl", is_alpha: false, l5_lower: 'ẫ', l6_upper: 'Ẫ', l78: Some(('ỡ', 'Ỡ')) },
    VnKeySlot { key: Key::KEY_GRAVE, xkb_name: "TLDE", base_l1: "grave", base_l2: "asciitilde", is_alpha: false, l5_lower: 'ậ', l6_upper: 'Ậ', l78: Some(('ợ', 'Ợ')) },
    VnKeySlot { key: Key::KEY_BACKSLASH, xkb_name: "BKSL", base_l1: "backslash", base_l2: "bar", is_alpha: false, l5_lower: 'è', l6_upper: 'È', l78: Some(('ù', 'Ù')) },
    VnKeySlot { key: Key::KEY_COMMA, xkb_name: "AB08", base_l1: "comma", base_l2: "less", is_alpha: false, l5_lower: 'é', l6_upper: 'É', l78: Some(('ú', 'Ú')) },
    VnKeySlot { key: Key::KEY_DOT, xkb_name: "AB09", base_l1: "period", base_l2: "greater", is_alpha: false, l5_lower: 'ẻ', l6_upper: 'Ẻ', l78: Some(('ủ', 'Ủ')) },
    VnKeySlot { key: Key::KEY_SLASH, xkb_name: "AB10", base_l1: "slash", base_l2: "question", is_alpha: false, l5_lower: 'ẽ', l6_upper: 'Ẽ', l78: Some(('ũ', 'Ũ')) },

    // 22..34: Standard US QWERTY letters (Level5/6: e-group 5..11 + i-group 1..5 + đ | Level7/8: u-group 5..11 + y-group 1..5)
    VnKeySlot { key: Key::KEY_Q, xkb_name: "AD01", base_l1: "q", base_l2: "Q", is_alpha: true, l5_lower: 'ẹ', l6_upper: 'Ẹ', l78: Some(('ụ', 'Ụ')) },
    VnKeySlot { key: Key::KEY_W, xkb_name: "AD02", base_l1: "w", base_l2: "W", is_alpha: true, l5_lower: 'ê', l6_upper: 'Ê', l78: Some(('ư', 'Ư')) },
    VnKeySlot { key: Key::KEY_E, xkb_name: "AD03", base_l1: "e", base_l2: "E", is_alpha: true, l5_lower: 'ề', l6_upper: 'Ề', l78: Some(('ừ', 'Ừ')) },
    VnKeySlot { key: Key::KEY_R, xkb_name: "AD04", base_l1: "r", base_l2: "R", is_alpha: true, l5_lower: 'ế', l6_upper: 'Ế', l78: Some(('ứ', 'Ứ')) },
    VnKeySlot { key: Key::KEY_T, xkb_name: "AD05", base_l1: "t", base_l2: "T", is_alpha: true, l5_lower: 'ể', l6_upper: 'Ể', l78: Some(('ử', 'Ử')) },
    VnKeySlot { key: Key::KEY_Y, xkb_name: "AD06", base_l1: "y", base_l2: "Y", is_alpha: true, l5_lower: 'ễ', l6_upper: 'Ễ', l78: Some(('ữ', 'Ữ')) },
    VnKeySlot { key: Key::KEY_U, xkb_name: "AD07", base_l1: "u", base_l2: "U", is_alpha: true, l5_lower: 'ệ', l6_upper: 'Ệ', l78: Some(('ự', 'Ự')) },
    VnKeySlot { key: Key::KEY_I, xkb_name: "AD08", base_l1: "i", base_l2: "I", is_alpha: true, l5_lower: 'ì', l6_upper: 'Ì', l78: Some(('ỳ', 'Ỳ')) },
    VnKeySlot { key: Key::KEY_O, xkb_name: "AD09", base_l1: "o", base_l2: "O", is_alpha: true, l5_lower: 'í', l6_upper: 'Í', l78: Some(('ý', 'Ý')) },
    VnKeySlot { key: Key::KEY_P, xkb_name: "AD10", base_l1: "p", base_l2: "P", is_alpha: true, l5_lower: 'ỉ', l6_upper: 'Ỉ', l78: Some(('ỷ', 'Ỷ')) },
    VnKeySlot { key: Key::KEY_A, xkb_name: "AC01", base_l1: "a", base_l2: "A", is_alpha: true, l5_lower: 'ĩ', l6_upper: 'Ĩ', l78: Some(('ỹ', 'Ỹ')) },
    VnKeySlot { key: Key::KEY_S, xkb_name: "AC02", base_l1: "s", base_l2: "S", is_alpha: true, l5_lower: 'ị', l6_upper: 'Ị', l78: Some(('ỵ', 'Ỵ')) },
    VnKeySlot { key: Key::KEY_D, xkb_name: "AC03", base_l1: "d", base_l2: "D", is_alpha: true, l5_lower: 'đ', l6_upper: 'Đ', l78: None },
];

fn vn_lookup_table() -> &'static HashMap<char, KeyCombo> {
    static TABLE: OnceLock<HashMap<char, KeyCombo>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = HashMap::with_capacity(134);
        for slot in VN_KEY_SLOTS {
            map.insert(
                slot.l5_lower,
                KeyCombo {
                    key: slot.key,
                    level5: true,
                    level3: false,
                    shift: false,
                },
            );
            map.insert(
                slot.l6_upper,
                KeyCombo {
                    key: slot.key,
                    level5: true,
                    level3: false,
                    shift: true,
                },
            );
            if let Some((l7, l8)) = slot.l78 {
                map.insert(
                    l7,
                    KeyCombo {
                        key: slot.key,
                        level5: true,
                        level3: true,
                        shift: false,
                    },
                );
                map.insert(
                    l8,
                    KeyCombo {
                        key: slot.key,
                        level5: true,
                        level3: true,
                        shift: true,
                    },
                );
            }
        }
        map
    })
}

/// Static O(1) lookup mapping any of the 134 Vietnamese accented characters to its
/// `(Key, Level5, Level3, Shift)` uinput combination.
pub fn lookup_vn_char(c: char) -> Option<KeyCombo> {
    vn_lookup_table().get(&c).copied()
}

/// Format a Unicode scalar value as an XKB Unicode keysym (`U00E0`, `U1EC7`, etc.).
pub fn format_xkb_keysym(c: char) -> String {
    format!("U{:04X}", c as u32)
}

/// Generate the complete, standalone `vn_virtual.xkb` keymap file for `vi-uinput-virtual-kbd`.
/// Compatible with `xkbcommon` per-device `kb_file` (Hyprland, Sway, River, Niri) and `xkbcomp` (X11).
pub fn generate_xkb_keymap() -> String {
    let mut out = String::with_capacity(10_240);
    out.push_str(
        r#"// Auto-generated by vi-uinput-ime (src/xkb_gen.rs)
// Standalone Custom XKB Keymap for virtual keyboard "vi-uinput-virtual-kbd" (VID:0x1209 PID:0x0001)
// Maps all 134 Vietnamese accented characters onto Levels 5–8 of 34 standard US 104-key printable
// carriers using KEY_MACRO (<I120>, evdev 112) as ISO_Level5_Shift (Mod3) and KEY_SETUP (<I149>,
// evdev 141) as ISO_Level3_Shift (Mod5). Zero F1–F24, XF86 media, or exotic non-US keys are used.

xkb_keymap {
    xkb_keycodes "evdev_vi_uinput" {
        include "evdev+aliases(qwerty)"
    };

    xkb_types "vi_uinput_types" {
        include "complete"
        virtual_modifiers LevelThree, LevelFive;

        // CapsLock (Lock) is explicitly mapped & consumed on ALL 8 levels without `preserve`,
        // so Lock NEVER capitalizes Vietnamese Level 5-8 characters and never alters digits/symbols.
        type "VI_EIGHT_LEVEL" {
            modifiers = Shift + Lock + LevelThree + LevelFive;
            map[None] = Level1;
            map[Lock] = Level1;
            map[Shift] = Level2;
            map[Lock+Shift] = Level2;
            map[LevelThree] = Level3;
            map[Lock+LevelThree] = Level3;
            map[Shift+LevelThree] = Level4;
            map[Lock+Shift+LevelThree] = Level4;
            map[LevelFive] = Level5;
            map[Lock+LevelFive] = Level5;
            map[Shift+LevelFive] = Level6;
            map[Lock+Shift+LevelFive] = Level6;
            map[LevelThree+LevelFive] = Level7;
            map[Lock+LevelThree+LevelFive] = Level7;
            map[Shift+LevelThree+LevelFive] = Level8;
            map[Lock+Shift+LevelThree+LevelFive] = Level8;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
            level_name[Level3] = "Alt Base";
            level_name[Level4] = "Shift Alt";
            level_name[Level5] = "VN Lower";
            level_name[Level6] = "VN Upper";
            level_name[Level7] = "VN Alt Lower";
            level_name[Level8] = "VN Alt Upper";
        };

        // Native CapsLock on Level 1-2 (a <-> A), completely immune to Lock on Levels 5-8.
        type "VI_EIGHT_LEVEL_ALPHA" {
            modifiers = Shift + Lock + LevelThree + LevelFive;
            map[None] = Level1;
            map[Shift] = Level2;
            map[Lock] = Level2;
            map[Lock+Shift] = Level1;
            map[LevelThree] = Level3;
            map[Shift+LevelThree] = Level4;
            map[Lock+LevelThree] = Level4;
            map[Lock+Shift+LevelThree] = Level3;
            map[LevelFive] = Level5;
            map[Lock+LevelFive] = Level5;
            map[Shift+LevelFive] = Level6;
            map[Lock+Shift+LevelFive] = Level6;
            map[LevelThree+LevelFive] = Level7;
            map[Lock+LevelThree+LevelFive] = Level7;
            map[Shift+LevelThree+LevelFive] = Level8;
            map[Lock+Shift+LevelThree+LevelFive] = Level8;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
            level_name[Level3] = "Alt Base";
            level_name[Level4] = "Shift Alt";
            level_name[Level5] = "VN Lower";
            level_name[Level6] = "VN Upper";
            level_name[Level7] = "VN Alt Lower";
            level_name[Level8] = "VN Alt Upper";
        };
    };

    xkb_compatibility "vi_uinput_compat" {
        include "complete"
    };

    xkb_symbols "vi_uinput_134" {
        include "pc+us+inet(evdev)"
        name[Group1] = "English (US) + Vietnamese Direct uinput (134 chars)";

        // Bind <I120> (KEY_MACRO) -> LevelFive (Mod3) and <I149> (KEY_SETUP) -> LevelThree (Mod5).
        // Neither keycode is mapped by `pc`, `us`, or `inet(evdev)`.
        virtual_modifiers LevelThree, LevelFive;
        replace key <I120> {
            type[Group1] = "ONE_LEVEL",
            symbols[Group1] = [ ISO_Level5_Shift ],
            vmods = LevelFive
        };
        modifier_map Mod3 { <I120> };

        replace key <I149> {
            type[Group1] = "ONE_LEVEL",
            symbols[Group1] = [ ISO_Level3_Shift ],
            vmods = LevelThree
        };
        modifier_map Mod5 { <I149> };

"#,
    );

    for slot in VN_KEY_SLOTS {
        let l5 = format_xkb_keysym(slot.l5_lower);
        let l6 = format_xkb_keysym(slot.l6_upper);
        let (l7, l8, comment_78) = match slot.l78 {
            Some((c7, c8)) => (
                format_xkb_keysym(c7),
                format_xkb_keysym(c8),
                format!(" | L7/8: {c7}/{c8}"),
            ),
            None => ("NoSymbol".to_string(), "NoSymbol".to_string(), String::new()),
        };
        let _ = writeln!(
            out,
            "        replace key <{xkb}> {{ type[Group1]=\"{ty}\", [ {l1}, {l2}, {l1}, {l2}, {l5}, {l6}, {l7}, {l8} ] }}; // L5/6: {lo5}/{up6}{c78}",
            xkb = slot.xkb_name,
            ty = slot.xkb_type(),
            l1 = slot.base_l1,
            l2 = slot.base_l2,
            l5 = l5,
            l6 = l6,
            l7 = l7,
            l8 = l8,
            lo5 = slot.l5_lower,
            up6 = slot.l6_upper,
            c78 = comment_78
        );
    }

    out.push_str(
        r#"    };

    xkb_geometry "pc(pc104)" {
        include "pc(pc104)"
    };
};
"#,
    );

    out
}

/// Generate a standard XKB RMLVO symbols layout (`symbols/vi_uinput`)
/// for compositors & display servers with centralized keymaps (GNOME/Mutter, KDE Wayland & KDE X11).
/// Uses `key` (not `replace key`) so `vi_uinput` works cleanly at ANY layout group position
/// (`vi_uinput`, `us,vi_uinput`, `vi_uinput,us`) without clobbering Group1 (`us`),
/// uses `<I120>` (`KEY_MACRO`) and `<I149>` (`KEY_SETUP`) which are completely uncontested by
/// `+inet(evdev)`, and zero `F1..F24` keys so browsers/apps never fire `F3`/`F11`/`XF86*`.
pub fn generate_gnome_xkb_symbols() -> String {
    let mut out = String::with_capacity(8_192);
    out.push_str(
        r#"// Auto-generated by vi-uinput-ime (src/xkb_gen.rs)
// Install to:
//   Wayland (GNOME/KDE): ~/.config/xkb/symbols/vi_uinput (via `--install-gnome-xkb`)
//   X11 (KDE Xorg):      /usr/share/X11/xkb/symbols/vi_uinput (via `sudo ... --install-x11-xkb`)

default partial alphanumeric_keys modifier_keys
xkb_symbols "basic" {
    include "us(basic)"

    name[Group1] = "English (US) — vi-uinput-ime (134 VN chars)";

    // Dedicated LevelFive (Mod3) and LevelThree (Mod5) triggers on uncontested evdev keycodes:
    //   <I120> = KEY_MACRO (evdev 112), <I149> = KEY_SETUP (evdev 141)
    // Neither keycode is touched by `pc`, `us`, or `+inet(evdev)`, and avoiding
    // `include "level5(modifier_mapping)"` keeps compatibility with xkeyboard-config >= 2.43.
    // Using `key` (merge) with `[Group1]` lets XKB automatically shift this layout into Group2..4
    // when combined in multi-layout lists like `us,vi_uinput` without touching Group1 (`us`).
    virtual_modifiers LevelThree, LevelFive;
    key <I120> {
        type[Group1] = "ONE_LEVEL",
        symbols[Group1] = [ ISO_Level5_Shift ],
        vmods = LevelFive
    };
    modifier_map Mod3 { <I120> };

    key <I149> {
        type[Group1] = "ONE_LEVEL",
        symbols[Group1] = [ ISO_Level3_Shift ],
        vmods = LevelThree
    };
    modifier_map Mod5 { <I149> };

"#,
    );

    for slot in VN_KEY_SLOTS {
        let l5 = format_xkb_keysym(slot.l5_lower);
        let l6 = format_xkb_keysym(slot.l6_upper);
        let (l7, l8, comment_78) = match slot.l78 {
            Some((c7, c8)) => (
                format_xkb_keysym(c7),
                format_xkb_keysym(c8),
                format!(" | L7/8: {c7}/{c8}"),
            ),
            None => ("NoSymbol".to_string(), "NoSymbol".to_string(), String::new()),
        };
        let _ = writeln!(
            out,
            "    key <{xkb}> {{ type[Group1]=\"{ty}\", [ {l1}, {l2}, {l1}, {l2}, {l5}, {l6}, {l7}, {l8} ] }}; // L5/6: {lo5}/{up6}{c78}",
            xkb = slot.xkb_name,
            ty = slot.xkb_type(),
            l1 = slot.base_l1,
            l2 = slot.base_l2,
            l5 = l5,
            l6 = l6,
            l7 = l7,
            l8 = l8,
            lo5 = slot.l5_lower,
            up6 = slot.l6_upper,
            c78 = comment_78
        );
    }

    out.push_str("};\n");
    out
}

/// Generate standalone modular `types/vi_uinput` containing ONLY `VI_EIGHT_LEVEL` and
/// `VI_EIGHT_LEVEL_ALPHA`, safe to install into `/usr/share/X11/xkb/types/vi_uinput` without
/// overwriting distro-owned type files.
pub fn generate_vi_xkb_types_partial() -> &'static str {
    r#"// Auto-generated by vi-uinput-ime (src/xkb_gen.rs)
// Install to: /usr/share/X11/xkb/types/vi_uinput (included by types/complete)
default partial xkb_types "vi_uinput" {
    virtual_modifiers LevelThree, LevelFive;

    type "VI_EIGHT_LEVEL" {
        modifiers = Shift + Lock + LevelThree + LevelFive;
        map[None] = Level1;
        map[Lock] = Level1;
        map[Shift] = Level2;
        map[Lock+Shift] = Level2;
        map[LevelThree] = Level3;
        map[Lock+LevelThree] = Level3;
        map[Shift+LevelThree] = Level4;
        map[Lock+Shift+LevelThree] = Level4;
        map[LevelFive] = Level5;
        map[Lock+LevelFive] = Level5;
        map[Shift+LevelFive] = Level6;
        map[Lock+Shift+LevelFive] = Level6;
        map[LevelThree+LevelFive] = Level7;
        map[Lock+LevelThree+LevelFive] = Level7;
        map[Shift+LevelThree+LevelFive] = Level8;
        map[Lock+Shift+LevelThree+LevelFive] = Level8;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
        level_name[Level3] = "Alt Base";
        level_name[Level4] = "Shift Alt";
        level_name[Level5] = "VN Lower";
        level_name[Level6] = "VN Upper";
        level_name[Level7] = "VN Alt Lower";
        level_name[Level8] = "VN Alt Upper";
    };

    type "VI_EIGHT_LEVEL_ALPHA" {
        modifiers = Shift + Lock + LevelThree + LevelFive;
        map[None] = Level1;
        map[Shift] = Level2;
        map[Lock] = Level2;
        map[Lock+Shift] = Level1;
        map[LevelThree] = Level3;
        map[Shift+LevelThree] = Level4;
        map[Lock+LevelThree] = Level4;
        map[Lock+Shift+LevelThree] = Level3;
        map[LevelFive] = Level5;
        map[Lock+LevelFive] = Level5;
        map[Shift+LevelFive] = Level6;
        map[Lock+Shift+LevelFive] = Level6;
        map[LevelThree+LevelFive] = Level7;
        map[Lock+LevelThree+LevelFive] = Level7;
        map[Shift+LevelThree+LevelFive] = Level8;
        map[Lock+Shift+LevelThree+LevelFive] = Level8;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
        level_name[Level3] = "Alt Base";
        level_name[Level4] = "Shift Alt";
        level_name[Level5] = "VN Lower";
        level_name[Level6] = "VN Upper";
        level_name[Level7] = "VN Alt Lower";
        level_name[Level8] = "VN Alt Upper";
    };
};
"#
}

/// Generate `~/.config/xkb/types/complete` (or `/etc/xkb/types/complete`) extending the standard
/// system `types/complete` with `VI_EIGHT_LEVEL` and `VI_EIGHT_LEVEL_ALPHA` so GNOME/KDE RMLVO
/// Levels 5–8 are 100% immune to CapsLock (both lowercase and uppercase) while preserving native
/// CapsLock on Level 1–2 for all layouts.
pub fn generate_gnome_xkb_types() -> &'static str {
    r#"// Auto-generated by vi-uinput-ime (src/xkb_gen.rs)
// Install to: ~/.config/xkb/types/complete (or /etc/xkb/types/complete)
default xkb_types "complete" {
    include "basic"
    include "mousekeys"
    include "pc"
    include "iso9995"
    include "level5"
    include "extra"
    include "numpad"

    virtual_modifiers LevelThree, LevelFive;

    type "VI_EIGHT_LEVEL" {
        modifiers = Shift + Lock + LevelThree + LevelFive;
        map[None] = Level1;
        map[Lock] = Level1;
        map[Shift] = Level2;
        map[Lock+Shift] = Level2;
        map[LevelThree] = Level3;
        map[Lock+LevelThree] = Level3;
        map[Shift+LevelThree] = Level4;
        map[Lock+Shift+LevelThree] = Level4;
        map[LevelFive] = Level5;
        map[Lock+LevelFive] = Level5;
        map[Shift+LevelFive] = Level6;
        map[Lock+Shift+LevelFive] = Level6;
        map[LevelThree+LevelFive] = Level7;
        map[Lock+LevelThree+LevelFive] = Level7;
        map[Shift+LevelThree+LevelFive] = Level8;
        map[Lock+Shift+LevelThree+LevelFive] = Level8;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
        level_name[Level3] = "Alt Base";
        level_name[Level4] = "Shift Alt";
        level_name[Level5] = "VN Lower";
        level_name[Level6] = "VN Upper";
        level_name[Level7] = "VN Alt Lower";
        level_name[Level8] = "VN Alt Upper";
    };

    type "VI_EIGHT_LEVEL_ALPHA" {
        modifiers = Shift + Lock + LevelThree + LevelFive;
        map[None] = Level1;
        map[Shift] = Level2;
        map[Lock] = Level2;
        map[Lock+Shift] = Level1;
        map[LevelThree] = Level3;
        map[Shift+LevelThree] = Level4;
        map[Lock+LevelThree] = Level4;
        map[Lock+Shift+LevelThree] = Level3;
        map[LevelFive] = Level5;
        map[Lock+LevelFive] = Level5;
        map[Shift+LevelFive] = Level6;
        map[Lock+Shift+LevelFive] = Level6;
        map[LevelThree+LevelFive] = Level7;
        map[Lock+LevelThree+LevelFive] = Level7;
        map[Shift+LevelThree+LevelFive] = Level8;
        map[Lock+Shift+LevelThree+LevelFive] = Level8;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
        level_name[Level3] = "Alt Base";
        level_name[Level4] = "Shift Alt";
        level_name[Level5] = "VN Lower";
        level_name[Level6] = "VN Upper";
        level_name[Level7] = "VN Alt Lower";
        level_name[Level8] = "VN Alt Upper";
    };
};
"#
}

/// Generate `~/.config/xkb/rules/evdev.xml` so GNOME Settings and `localectl` / libxkbregistry
/// recognize the `vi_uinput` layout cleanly.
pub fn generate_gnome_evdev_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xkbConfigRegistry SYSTEM "xkb.dtd">
<xkbConfigRegistry version="1.1">
  <layoutList>
    <layout>
      <configItem>
        <name>vi_uinput</name>
        <shortDescription>vi</shortDescription>
        <description>Vietnamese Direct uinput (vi-uinput-ime)</description>
        <languageList>
          <iso639Id>vie</iso639Id>
          <iso639Id>eng</iso639Id>
        </languageList>
      </configItem>
    </layout>
  </layoutList>
</xkbConfigRegistry>
"#
}

const TYPES_INCLUDE_LINE: &str = "    include \"vi_uinput\" // vi-uinput-ime";
const XML_START_MARKER: &str = "    <!-- vi-uinput-ime-start -->";
const XML_END_MARKER: &str = "    <!-- vi-uinput-ime-end -->";
const XML_LAYOUT_BLOCK: &str = r#"    <!-- vi-uinput-ime-start -->
    <layout>
      <configItem>
        <name>vi_uinput</name>
        <shortDescription>vi</shortDescription>
        <description>Vietnamese Direct uinput (vi-uinput-ime)</description>
        <languageList>
          <iso639Id>vie</iso639Id>
          <iso639Id>eng</iso639Id>
        </languageList>
      </configItem>
      <variantList/>
    </layout>
    <!-- vi-uinput-ime-end -->"#;
const LST_LAYOUT_LINE: &str = "  vi_uinput       Vietnamese Direct uinput (vi-uinput-ime)";

/// Idempotently add `include "vi_uinput"` into `/usr/share/X11/xkb/types/complete`.
pub fn patch_types_complete(content: &str) -> String {
    if content.contains("include \"vi_uinput\"") {
        return content.to_string();
    }
    if let Some(pos) = content.rfind("};") {
        let mut out = String::with_capacity(content.len() + TYPES_INCLUDE_LINE.len() + 2);
        out.push_str(&content[..pos]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(TYPES_INCLUDE_LINE);
        out.push('\n');
        out.push_str(&content[pos..]);
        out
    } else {
        content.to_string()
    }
}

/// Remove the `vi-uinput-ime` include line from `/usr/share/X11/xkb/types/complete`.
pub fn unpatch_types_complete(content: &str) -> String {
    let trailing_nl = content.ends_with('\n');
    let mut lines: Vec<&str> = content
        .lines()
        .filter(|line| line.trim() != TYPES_INCLUDE_LINE.trim())
        .collect();
    let mut out = lines.join("\n");
    if trailing_nl && !lines.is_empty() {
        out.push('\n');
    }
    lines.clear();
    out
}

/// Idempotently insert the `vi_uinput` `<layout>` block before `</layoutList>` in `evdev.xml` / `base.xml`.
pub fn patch_evdev_xml(content: &str) -> String {
    if content.contains("<name>vi_uinput</name>") {
        return content.to_string();
    }
    if let Some(pos) = content.find("</layoutList>") {
        // Back up to the start of the line containing `</layoutList>` so indentation is preserved cleanly.
        let line_start = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let mut out = String::with_capacity(content.len() + XML_LAYOUT_BLOCK.len() + 2);
        out.push_str(&content[..line_start]);
        out.push_str(XML_LAYOUT_BLOCK);
        out.push('\n');
        out.push_str(&content[line_start..]);
        out
    } else {
        content.to_string()
    }
}

/// Remove the `<!-- vi-uinput-ime-start -->...<!-- vi-uinput-ime-end -->` block from `evdev.xml` / `base.xml`.
pub fn unpatch_evdev_xml(content: &str) -> String {
    let Some(start_marker) = content.find(XML_START_MARKER) else {
        return content.to_string();
    };
    let Some(end_rel) = content[start_marker..].find(XML_END_MARKER) else {
        return content.to_string();
    };
    let block_start = content[..start_marker]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut block_end = start_marker + end_rel + XML_END_MARKER.len();
    if content[block_end..].starts_with('\n') {
        block_end += 1;
    }
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..block_start]);
    out.push_str(&content[block_end..]);
    out
}

/// Idempotently add `vi_uinput` under `! layout` in `evdev.lst` / `base.lst`.
pub fn patch_evdev_lst(content: &str) -> String {
    if content.lines().any(|l| l.trim_start().starts_with("vi_uinput ")) {
        return content.to_string();
    }
    let trailing_nl = content.ends_with('\n');
    let mut out = String::with_capacity(content.len() + LST_LAYOUT_LINE.len() + 2);
    let mut inserted = false;
    for (idx, line) in content.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
        if !inserted && line.trim() == "! layout" {
            out.push('\n');
            out.push_str(LST_LAYOUT_LINE);
            inserted = true;
        }
    }
    if trailing_nl && !content.is_empty() {
        out.push('\n');
    }
    out
}

/// Remove the `vi_uinput` layout entry from `evdev.lst` / `base.lst`.
pub fn unpatch_evdev_lst(content: &str) -> String {
    let trailing_nl = content.ends_with('\n');
    let lines: Vec<&str> = content
        .lines()
        .filter(|line| *line != LST_LAYOUT_LINE)
        .collect();
    let mut out = lines.join("\n");
    if trailing_nl && !lines.is_empty() {
        out.push('\n');
    }
    out
}

/// Install `vi_uinput` natively into a system Xorg XKB tree (typically `/usr/share/X11/xkb`):
/// - Writes `symbols/vi_uinput` (multi-group safe)
/// - Writes modular `types/vi_uinput`
/// - Idempotently appends `include "vi_uinput"` to `types/complete`
/// - Idempotently registers `vi_uinput` in `rules/evdev.xml`, `rules/evdev.lst` (and `base.xml`/`base.lst` if present)
pub fn install_x11_system_xkb(root_dir: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;

    let sym_dir = root_dir.join("symbols");
    let types_dir = root_dir.join("types");
    let rules_dir = root_dir.join("rules");

    std::fs::create_dir_all(&sym_dir)
        .with_context(|| format!("failed to access {} (try running with sudo)", sym_dir.display()))?;
    std::fs::create_dir_all(&types_dir)
        .with_context(|| format!("failed to access {} (try running with sudo)", types_dir.display()))?;

    let sym_path = sym_dir.join("vi_uinput");
    std::fs::write(&sym_path, generate_gnome_xkb_symbols())
        .with_context(|| format!("failed to write {}", sym_path.display()))?;

    let vi_types_path = types_dir.join("vi_uinput");
    std::fs::write(&vi_types_path, generate_vi_xkb_types_partial())
        .with_context(|| format!("failed to write {}", vi_types_path.display()))?;

    let types_complete = types_dir.join("complete");
    if types_complete.exists() {
        let orig = std::fs::read_to_string(&types_complete)
            .with_context(|| format!("failed to read {}", types_complete.display()))?;
        let patched = patch_types_complete(&orig);
        if patched != orig {
            std::fs::write(&types_complete, patched)
                .with_context(|| format!("failed to patch {}", types_complete.display()))?;
        }
    }

    for xml_name in ["evdev.xml", "base.xml"] {
        let xml_path = rules_dir.join(xml_name);
        if xml_path.exists() {
            let orig = std::fs::read_to_string(&xml_path)
                .with_context(|| format!("failed to read {}", xml_path.display()))?;
            let patched = patch_evdev_xml(&orig);
            if patched != orig {
                std::fs::write(&xml_path, patched)
                    .with_context(|| format!("failed to patch {}", xml_path.display()))?;
            }
        }
    }

    for lst_name in ["evdev.lst", "base.lst"] {
        let lst_path = rules_dir.join(lst_name);
        if lst_path.exists() {
            let orig = std::fs::read_to_string(&lst_path)
                .with_context(|| format!("failed to read {}", lst_path.display()))?;
            let patched = patch_evdev_lst(&orig);
            if patched != orig {
                std::fs::write(&lst_path, patched)
                    .with_context(|| format!("failed to patch {}", lst_path.display()))?;
            }
        }
    }

    Ok(())
}

/// Cleanly remove `vi_uinput` from a system Xorg XKB tree (`/usr/share/X11/xkb`) and revert
/// all marker-based patches in `types/complete`, `rules/evdev.{xml,lst}`, and `rules/base.{xml,lst}`.
pub fn uninstall_x11_system_xkb(root_dir: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;

    for rel in ["symbols/vi_uinput", "types/vi_uinput"] {
        let p = root_dir.join(rel);
        if p.exists() {
            std::fs::remove_file(&p)
                .with_context(|| format!("failed to remove {}", p.display()))?;
        }
    }

    let types_complete = root_dir.join("types/complete");
    if types_complete.exists() {
        let orig = std::fs::read_to_string(&types_complete)?;
        let reverted = unpatch_types_complete(&orig);
        if reverted != orig {
            std::fs::write(&types_complete, reverted)?;
        }
    }

    for xml_name in ["rules/evdev.xml", "rules/base.xml"] {
        let p = root_dir.join(xml_name);
        if p.exists() {
            let orig = std::fs::read_to_string(&p)?;
            let reverted = unpatch_evdev_xml(&orig);
            if reverted != orig {
                std::fs::write(&p, reverted)?;
            }
        }
    }

    for lst_name in ["rules/evdev.lst", "rules/base.lst"] {
        let p = root_dir.join(lst_name);
        if p.exists() {
            let orig = std::fs::read_to_string(&p)?;
            let reverted = unpatch_evdev_lst(&orig);
            if reverted != orig {
                std::fs::write(&p, reverted)?;
            }
        }
    }

    Ok(())
}

/// Map a Linux evdev carrier `Key` from `VN_KEY_SLOTS` to its Android `.kcm` key identifier
/// in `/system/usr/keychars/Generic.kcm`.
pub fn android_kcm_key_name(key: Key) -> Option<&'static str> {
    match key {
        Key::KEY_0 => Some("0"),
        Key::KEY_1 => Some("1"),
        Key::KEY_2 => Some("2"),
        Key::KEY_3 => Some("3"),
        Key::KEY_4 => Some("4"),
        Key::KEY_5 => Some("5"),
        Key::KEY_6 => Some("6"),
        Key::KEY_7 => Some("7"),
        Key::KEY_8 => Some("8"),
        Key::KEY_9 => Some("9"),
        Key::KEY_MINUS => Some("MINUS"),
        Key::KEY_EQUAL => Some("EQUALS"),
        Key::KEY_LEFTBRACE => Some("LEFT_BRACKET"),
        Key::KEY_RIGHTBRACE => Some("RIGHT_BRACKET"),
        Key::KEY_SEMICOLON => Some("SEMICOLON"),
        Key::KEY_APOSTROPHE => Some("APOSTROPHE"),
        Key::KEY_GRAVE => Some("GRAVE"),
        Key::KEY_BACKSLASH => Some("BACKSLASH"),
        Key::KEY_COMMA => Some("COMMA"),
        Key::KEY_DOT => Some("PERIOD"),
        Key::KEY_SLASH => Some("SLASH"),
        Key::KEY_Q => Some("Q"),
        Key::KEY_W => Some("W"),
        Key::KEY_E => Some("E"),
        Key::KEY_R => Some("R"),
        Key::KEY_T => Some("T"),
        Key::KEY_Y => Some("Y"),
        Key::KEY_U => Some("U"),
        Key::KEY_I => Some("I"),
        Key::KEY_O => Some("O"),
        Key::KEY_P => Some("P"),
        Key::KEY_A => Some("A"),
        Key::KEY_S => Some("S"),
        Key::KEY_D => Some("D"),
        _ => None,
    }
}

/// Format a Unicode BMP scalar value for Android `.kcm` files (e.g. `'\u00e9'`, `'\u1ebf'`).
pub fn format_kcm_unicode(c: char) -> String {
    format!("'\\u{:04x}'", c as u32)
}

const WAYDROID_KL_START_MARKER: &str = "# vi-uinput-ime-start";
const WAYDROID_KL_END_MARKER: &str = "# vi-uinput-ime-end";
const WAYDROID_KCM_HEADER: &str =
    "# Patched by vi-uinput-ime (134 Vietnamese chars via fn/fn+ralt; CapsLock-immune)";

/// Idempotently patch Android `Generic.kl` to bind `LEVEL5_MODIFIER_KEY` (`KEY_MACRO`, evdev 112)
/// to `FUNCTION` and `LEVEL3_MODIFIER_KEY` (`KEY_SETUP`, evdev 141) to `ALT_RIGHT`.
pub fn patch_waydroid_kl(content: &str) -> String {
    let l5_code = LEVEL5_MODIFIER_KEY.code();
    let l3_code = LEVEL3_MODIFIER_KEY.code();
    let l5_prefix = format!("key {}", l5_code);
    let l3_prefix = format!("key {}", l3_code);

    let mut cleaned_lines: Vec<String> = Vec::new();
    let mut in_marker_block = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == WAYDROID_KL_START_MARKER {
            in_marker_block = true;
            continue;
        }
        if in_marker_block {
            if trimmed == WAYDROID_KL_END_MARKER {
                in_marker_block = false;
            }
            continue;
        }
        // Comment out any stray active binding for our two modifier scancodes to prevent duplicates
        let is_active_conflict = (trimmed.starts_with(&l5_prefix)
            && trimmed
                .as_bytes()
                .get(l5_prefix.len())
                .map_or(false, |b| b.is_ascii_whitespace()))
            || (trimmed.starts_with(&l3_prefix)
                && trimmed
                    .as_bytes()
                    .get(l3_prefix.len())
                    .map_or(false, |b| b.is_ascii_whitespace()));
        if is_active_conflict {
            cleaned_lines.push(format!("# {} (replaced by vi-uinput-ime)", line));
        } else {
            cleaned_lines.push(line.to_string());
        }
    }

    while cleaned_lines.last().map_or(false, |l| l.is_empty()) {
        cleaned_lines.pop();
    }

    let mut out = cleaned_lines.join("\n");
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    let _ = writeln!(out, "{WAYDROID_KL_START_MARKER}");
    let _ = writeln!(out, "key {:<5} FUNCTION", l5_code);
    let _ = writeln!(out, "key {:<5} ALT_RIGHT", l3_code);
    let _ = writeln!(out, "{WAYDROID_KL_END_MARKER}");
    out
}

/// Idempotently patch Android `Generic.kcm` to map all 134 Vietnamese accented characters across
/// the 34 carrier keys in `VN_KEY_SLOTS` using `fn` (Level 5/6) and `fn+ralt` (Level 7/8),
/// with explicit `+capslock` variants ordered from least specific to most specific so AOSP's
/// `KeyCharacterMap` parser (which prepends behaviors) matches every combination accurately
/// regardless of CapsLock state while leaving all base US and `Alt`/`Ctrl` bindings intact.
pub fn patch_waydroid_kcm(content: &str) -> anyhow::Result<String> {
    let mut slot_by_name: HashMap<&'static str, &VnKeySlot> =
        HashMap::with_capacity(VN_KEY_SLOTS.len());
    for slot in &VN_KEY_SLOTS {
        let name = android_kcm_key_name(slot.key).ok_or_else(|| {
            anyhow::anyhow!(
                "carrier key {:?} ({}) has no Android KCM key name mapping",
                slot.key,
                slot.xkb_name
            )
        })?;
        slot_by_name.insert(name, slot);
    }

    let mut out = String::with_capacity(content.len() + 12_288);
    if !content.starts_with(WAYDROID_KCM_HEADER) {
        out.push_str(WAYDROID_KCM_HEADER);
        out.push('\n');
    }

    let mut current_slot: Option<&VnKeySlot> = None;
    let mut patched_count = 0usize;

    for line in content.lines() {
        let trimmed = line.trim();

        if current_slot.is_none() {
            if let Some(rest) = trimmed.strip_prefix("key ") {
                if let Some(key_name) = rest.strip_suffix('{').map(str::trim) {
                    if let Some(&slot) = slot_by_name.get(key_name) {
                        current_slot = Some(slot);
                    }
                }
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }

        // Inside a matched carrier `key <NAME> { ... }` block
        if trimmed == "}" {
            let slot = current_slot.take().unwrap();
            let l5 = format_kcm_unicode(slot.l5_lower);
            let l6 = format_kcm_unicode(slot.l6_upper);
            let _ = writeln!(out, "    fn:                                 {l5}");
            let _ = writeln!(out, "    fn+capslock:                        {l5}");
            let _ = writeln!(out, "    fn+shift:                           {l6}");
            let _ = writeln!(out, "    fn+shift+capslock:                  {l6}");
            if let Some((c7, c8)) = slot.l78 {
                let l7 = format_kcm_unicode(c7);
                let l8 = format_kcm_unicode(c8);
                let _ = writeln!(out, "    fn+ralt:                            {l7}");
                let _ = writeln!(out, "    fn+ralt+capslock:                   {l7}");
                let _ = writeln!(out, "    fn+ralt+shift:                      {l8}");
                let _ = writeln!(out, "    fn+ralt+shift+capslock:             {l8}");
            }
            out.push_str(line);
            out.push('\n');
            patched_count += 1;
            continue;
        }

        // Strip any previously injected `fn` lines inside this carrier block for strict idempotency
        if trimmed.starts_with("fn:") || trimmed.starts_with("fn+") {
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    if patched_count != VN_KEY_SLOTS.len() {
        anyhow::bail!(
            "patched only {}/{} carrier keys in Generic.kcm — source file may be incomplete or non-standard",
            patched_count,
            VN_KEY_SLOTS.len()
        );
    }

    Ok(out)
}

/// Install Waydroid OverlayFS keymap files (`overlay/system/usr/keylayout/Generic.kl` and
/// `overlay/system/usr/keychars/Generic.kcm`) from Waydroid's mounted `rootfs` without touching
/// `system.img`. Returns `Ok(overlays_enabled)` indicating whether `waydroid.cfg` has
/// `mount_overlays = True`.
pub fn install_waydroid_keymap(waydroid_base: &std::path::Path) -> anyhow::Result<bool> {
    use anyhow::Context;
    use std::os::unix::fs::PermissionsExt;

    let src_kl = waydroid_base.join("rootfs/system/usr/keylayout/Generic.kl");
    let src_kcm = waydroid_base.join("rootfs/system/usr/keychars/Generic.kcm");

    let orig_kl = std::fs::read_to_string(&src_kl).with_context(|| {
        format!(
            "failed to read {} — ensure Waydroid is initialized and its container is running \
             (e.g. `sudo waydroid container start` or `waydroid session start`) before installing",
            src_kl.display()
        )
    })?;
    let orig_kcm = std::fs::read_to_string(&src_kcm).with_context(|| {
        format!(
            "failed to read {} — ensure Waydroid container is running",
            src_kcm.display()
        )
    })?;

    let patched_kl = patch_waydroid_kl(&orig_kl);
    let patched_kcm = patch_waydroid_kcm(&orig_kcm)?;

    let dst_kl_dir = waydroid_base.join("overlay/system/usr/keylayout");
    let dst_kcm_dir = waydroid_base.join("overlay/system/usr/keychars");
    std::fs::create_dir_all(&dst_kl_dir)
        .with_context(|| format!("failed to create {} (try running with sudo)", dst_kl_dir.display()))?;
    std::fs::create_dir_all(&dst_kcm_dir)
        .with_context(|| format!("failed to create {} (try running with sudo)", dst_kcm_dir.display()))?;

    for dir in [
        waydroid_base.join("overlay/system"),
        waydroid_base.join("overlay/system/usr"),
        dst_kl_dir.clone(),
        dst_kcm_dir.clone(),
    ] {
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
    }

    let dst_kl = dst_kl_dir.join("Generic.kl");
    let dst_kcm = dst_kcm_dir.join("Generic.kcm");
    std::fs::write(&dst_kl, patched_kl)
        .with_context(|| format!("failed to write {}", dst_kl.display()))?;
    std::fs::write(&dst_kcm, patched_kcm)
        .with_context(|| format!("failed to write {}", dst_kcm.display()))?;
    std::fs::set_permissions(&dst_kl, std::fs::Permissions::from_mode(0o644))?;
    std::fs::set_permissions(&dst_kcm, std::fs::Permissions::from_mode(0o644))?;

    let cfg_path = waydroid_base.join("waydroid.cfg");
    let overlays_enabled = std::fs::read_to_string(&cfg_path)
        .ok()
        .map(|cfg| {
            cfg.lines().any(|line| {
                let mut parts = line.splitn(2, '=');
                let key = parts.next().map(str::trim).unwrap_or("");
                let val = parts.next().map(str::trim).unwrap_or("");
                key.eq_ignore_ascii_case("mount_overlays") && val.eq_ignore_ascii_case("true")
            })
        })
        .unwrap_or(true);

    Ok(overlays_enabled)
}

/// Remove the Waydroid OverlayFS keymap files installed by `install_waydroid_keymap` and prune
/// empty overlay subdirectories under `overlay/system` (never touching `overlay/vendor` or `images`).
pub fn uninstall_waydroid_keymap(waydroid_base: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;

    for rel in [
        "overlay/system/usr/keylayout/Generic.kl",
        "overlay/system/usr/keychars/Generic.kcm",
    ] {
        let p = waydroid_base.join(rel);
        if p.exists() {
            std::fs::remove_file(&p)
                .with_context(|| format!("failed to remove {} (try running with sudo)", p.display()))?;
        }
    }

    for rel_dir in [
        "overlay/system/usr/keylayout",
        "overlay/system/usr/keychars",
        "overlay/system/usr",
        "overlay/system",
    ] {
        let d = waydroid_base.join(rel_dir);
        if d.exists() {
            // `remove_dir` only succeeds if the directory is empty, so user overlays stay safe.
            let _ = std::fs::remove_dir(&d);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn maps_all_134_vietnamese_chars_bijectively_without_f_keys_or_collisions() {
        assert_eq!(VN_KEY_SLOTS.len(), 34);

        let mut seen_chars = HashSet::new();
        let mut seen_combos = HashSet::new();
        let mut seen_keys = HashSet::new();
        let mut seen_xkb_names = HashSet::new();

        for slot in VN_KEY_SLOTS {
            assert!(seen_keys.insert(slot.key), "Duplicate physical key {:?}", slot.key);
            assert!(seen_xkb_names.insert(slot.xkb_name), "Duplicate XKB name {}", slot.xkb_name);
            assert!(
                !slot.xkb_name.starts_with("FK"),
                "Function key {} must never be used as a Vietnamese carrier",
                slot.xkb_name
            );
            assert!(
                slot.key.code() <= Key::KEY_SLASH.code(),
                "Carrier {:?} ({}) must be a standard US 104-key printable key (evdev <= 53) for Chromium DomCode compatibility",
                slot.key,
                slot.xkb_name
            );
            assert_ne!(slot.base_l1, "NoSymbol", "Slot {} must not have NoSymbol on Level1", slot.xkb_name);
            assert_ne!(slot.base_l2, "NoSymbol", "Slot {} must not have NoSymbol on Level2", slot.xkb_name);

            assert!(seen_chars.insert(slot.l5_lower), "Duplicate char {}", slot.l5_lower);
            assert!(seen_chars.insert(slot.l6_upper), "Duplicate char {}", slot.l6_upper);

            let c5 = lookup_vn_char(slot.l5_lower).expect("L5 char must exist");
            let c6 = lookup_vn_char(slot.l6_upper).expect("L6 char must exist");
            assert!(c5.level5 && !c5.level3 && !c5.shift);
            assert!(c6.level5 && !c6.level3 && c6.shift);
            assert_eq!(c5.key, slot.key);
            assert_eq!(c6.key, slot.key);
            assert!(seen_combos.insert(c5), "Duplicate KeyCombo {:?}", c5);
            assert!(seen_combos.insert(c6), "Duplicate KeyCombo {:?}", c6);

            if let Some((l7, l8)) = slot.l78 {
                assert!(seen_chars.insert(l7), "Duplicate char {}", l7);
                assert!(seen_chars.insert(l8), "Duplicate char {}", l8);
                let c7 = lookup_vn_char(l7).expect("L7 char must exist");
                let c8 = lookup_vn_char(l8).expect("L8 char must exist");
                assert!(c7.level5 && c7.level3 && !c7.shift);
                assert!(c8.level5 && c8.level3 && c8.shift);
                assert_eq!(c7.key, slot.key);
                assert_eq!(c8.key, slot.key);
                assert!(seen_combos.insert(c7), "Duplicate KeyCombo {:?}", c7);
                assert!(seen_combos.insert(c8), "Duplicate KeyCombo {:?}", c8);
            }
        }

        assert_eq!(seen_chars.len(), 134);
        assert_eq!(seen_combos.len(), 134);
        assert!(lookup_vn_char('a').is_none());
        assert!(lookup_vn_char('Z').is_none());
    }

    #[test]
    fn x11_system_xkb_install_and_uninstall_are_idempotent_and_reversible() {
        let tmp_root = std::env::temp_dir().join(format!(
            "vi_uinput_x11_install_test_telex_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(tmp_root.join("symbols")).unwrap();
        std::fs::create_dir_all(tmp_root.join("types")).unwrap();
        std::fs::create_dir_all(tmp_root.join("rules")).unwrap();

        let orig_types = "default xkb_types \"complete\" {\n    include \"basic\"\n    include \"numpad\"\n};\n";
        let orig_xml = "<xkbConfigRegistry>\n  <layoutList>\n    <layout>\n      <configItem><name>us</name></configItem>\n    </layout>\n  </layoutList>\n</xkbConfigRegistry>\n";
        let orig_lst = "! model\n  pc104 Generic\n\n! layout\n  us              English (US)\n";

        std::fs::write(tmp_root.join("types/complete"), orig_types).unwrap();
        std::fs::write(tmp_root.join("rules/evdev.xml"), orig_xml).unwrap();
        std::fs::write(tmp_root.join("rules/evdev.lst"), orig_lst).unwrap();

        // Install once, then install a second time -> must be strictly idempotent
        install_x11_system_xkb(&tmp_root).unwrap();
        let types_after_1 = std::fs::read_to_string(tmp_root.join("types/complete")).unwrap();
        let xml_after_1 = std::fs::read_to_string(tmp_root.join("rules/evdev.xml")).unwrap();
        let lst_after_1 = std::fs::read_to_string(tmp_root.join("rules/evdev.lst")).unwrap();

        assert!(tmp_root.join("symbols/vi_uinput").exists());
        assert!(tmp_root.join("types/vi_uinput").exists());
        assert!(types_after_1.contains("include \"vi_uinput\""));
        assert!(xml_after_1.contains("<name>vi_uinput</name>"));
        assert!(lst_after_1.contains("  vi_uinput       Vietnamese Direct uinput (vi-uinput-ime)"));

        install_x11_system_xkb(&tmp_root).unwrap();
        assert_eq!(std::fs::read_to_string(tmp_root.join("types/complete")).unwrap(), types_after_1);
        assert_eq!(std::fs::read_to_string(tmp_root.join("rules/evdev.xml")).unwrap(), xml_after_1);
        assert_eq!(std::fs::read_to_string(tmp_root.join("rules/evdev.lst")).unwrap(), lst_after_1);

        // Uninstall -> restores every file byte-for-byte
        uninstall_x11_system_xkb(&tmp_root).unwrap();
        assert!(!tmp_root.join("symbols/vi_uinput").exists());
        assert!(!tmp_root.join("types/vi_uinput").exists());
        assert_eq!(std::fs::read_to_string(tmp_root.join("types/complete")).unwrap(), orig_types);
        assert_eq!(std::fs::read_to_string(tmp_root.join("rules/evdev.xml")).unwrap(), orig_xml);
        assert_eq!(std::fs::read_to_string(tmp_root.join("rules/evdev.lst")).unwrap(), orig_lst);

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn standalone_and_gnome_rmlvo_keymaps_compile_cleanly_with_xkbcli() {
        let keymap = generate_xkb_keymap();
        for slot in VN_KEY_SLOTS {
            assert!(keymap.contains(&format_xkb_keysym(slot.l5_lower)));
            assert!(keymap.contains(&format_xkb_keysym(slot.l6_upper)));
            if let Some((l7, l8)) = slot.l78 {
                assert!(keymap.contains(&format_xkb_keysym(l7)));
                assert!(keymap.contains(&format_xkb_keysym(l8)));
            }
        }

        // Verify RMLVO symbols do not use `replace key` so multi-group layouts (`us,vi_uinput`)
        // preserve Group1 (`us`) cleanly while placing VI_EIGHT_LEVEL into Group2.
        let rmlvo_sym = generate_gnome_xkb_symbols();
        assert!(
            !rmlvo_sym.contains("replace key"),
            "RMLVO symbols/vi_uinput must use mergeable `key` statements for multi-group X11 compatibility"
        );

        // 1. Validate standalone vn_virtual.xkb (Hyprland / Sway / X11)
        if let Ok(mut child) = Command::new("xkbcli")
            .args(["compile-keymap", "--from-xkb"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(keymap.as_bytes()).unwrap();
            }
            let output = child.wait_with_output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stdout.contains("xkb_keymap {")
                    && stdout.contains("modifier_map Mod3 { <I120>")
                    && stdout.contains("ISO_Level5_Shift")
                    && stdout.contains("ISO_Level3_Shift"),
                "xkbcli compile-keymap --from-xkb did not produce valid keymap:\nstderr: {}",
                stderr
            );
            assert!(
                !stderr.contains("ERROR:"),
                "xkbcli reported ERROR on standalone keymap:\n{}",
                stderr
            );
        }

        // 2. Validate GNOME / KDE RMLVO layout in BOTH single (`vi_uinput`) and multi-group (`us,vi_uinput`)
        let tmp_dir = std::env::temp_dir().join("vi_uinput_xkb_test_telex");
        let sym_dir = tmp_dir.join("symbols");
        let types_dir = tmp_dir.join("types");
        std::fs::create_dir_all(&sym_dir).unwrap();
        std::fs::create_dir_all(&types_dir).unwrap();
        std::fs::write(sym_dir.join("vi_uinput"), &rmlvo_sym).unwrap();
        std::fs::write(types_dir.join("complete"), generate_gnome_xkb_types()).unwrap();

        for layout_arg in ["vi_uinput", "us,vi_uinput"] {
            if let Ok(output) = Command::new("xkbcli")
                .args([
                    "compile-keymap",
                    "--include",
                    tmp_dir.to_str().unwrap(),
                    "--include-defaults",
                    "--layout",
                    layout_arg,
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
            {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(
                    output.status.success()
                        && stdout.contains("xkb_keymap {")
                        && stdout.contains("modifier_map Mod3 { <I120>")
                        && stdout.contains("ISO_Level5_Shift")
                        && stdout.contains("ISO_Level3_Shift")
                        && stdout.contains("type \"VI_EIGHT_LEVEL\"")
                        && stdout.contains("type \"VI_EIGHT_LEVEL_ALPHA\""),
                    "xkbcli RMLVO compile failed for layout '{}':\n{}",
                    layout_arg,
                    stderr
                );
            }
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn waydroid_keymap_patch_install_and_uninstall_cover_all_134_chars_idempotently() {
        let tmp_base = std::env::temp_dir().join(format!(
            "vi_uinput_waydroid_test_telex_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_base);
        std::fs::create_dir_all(tmp_base.join("rootfs/system/usr/keylayout")).unwrap();
        std::fs::create_dir_all(tmp_base.join("rootfs/system/usr/keychars")).unwrap();
        std::fs::create_dir_all(tmp_base.join("overlay/vendor")).unwrap();

        let orig_kl = "\
key 11    0
key 51    COMMA
# key 112 \"KEY_MACRO\"
# key 141 \"KEY_SETUP\"
";
        let mut orig_kcm = String::from("type FULL\n\n");
        let mut seen_android_names = HashSet::new();
        for slot in VN_KEY_SLOTS {
            let name = android_kcm_key_name(slot.key).expect("every carrier key needs KCM name");
            assert!(
                seen_android_names.insert(name),
                "Duplicate Android KCM key name {}",
                name
            );
            let _ = writeln!(orig_kcm, "key {name} {{");
            let _ = writeln!(orig_kcm, "    label:                              '{name}'");
            let _ = writeln!(orig_kcm, "    base:                               'x'");
            let _ = writeln!(orig_kcm, "    shift:                              'X'");
            if name == "E" {
                let _ = writeln!(orig_kcm, "    alt:                                '\\u0301'");
            }
            let _ = writeln!(orig_kcm, "}}\n");
        }
        std::fs::write(tmp_base.join("rootfs/system/usr/keylayout/Generic.kl"), orig_kl).unwrap();
        std::fs::write(tmp_base.join("rootfs/system/usr/keychars/Generic.kcm"), &orig_kcm).unwrap();
        std::fs::write(tmp_base.join("waydroid.cfg"), "[waydroid]\nmount_overlays = True\n").unwrap();

        let overlays_enabled = install_waydroid_keymap(&tmp_base).unwrap();
        assert!(overlays_enabled);

        let kl_after_1 =
            std::fs::read_to_string(tmp_base.join("overlay/system/usr/keylayout/Generic.kl"))
                .unwrap();
        let kcm_after_1 =
            std::fs::read_to_string(tmp_base.join("overlay/system/usr/keychars/Generic.kcm"))
                .unwrap();

        assert!(kl_after_1.contains("key 112   FUNCTION"));
        assert!(kl_after_1.contains("key 141   ALT_RIGHT"));
        // Original stock alt rule on E must remain untouched
        assert!(kcm_after_1.contains("alt:                                '\\u0301'"));
        // Every single one of the 134 Vietnamese chars must appear with exact Android `\uXXXX` escape
        for slot in VN_KEY_SLOTS {
            assert!(kcm_after_1.contains(&format_kcm_unicode(slot.l5_lower)));
            assert!(kcm_after_1.contains(&format_kcm_unicode(slot.l6_upper)));
            if let Some((l7, l8)) = slot.l78 {
                assert!(kcm_after_1.contains(&format_kcm_unicode(l7)));
                assert!(kcm_after_1.contains(&format_kcm_unicode(l8)));
            }
        }

        // Strict idempotency: patching an already-patched KL/KCM produces identical output
        assert_eq!(patch_waydroid_kl(&kl_after_1), kl_after_1);
        assert_eq!(patch_waydroid_kcm(&kcm_after_1).unwrap(), kcm_after_1);

        // Uninstall removes overlay files & empty system dirs while keeping overlay/vendor intact
        uninstall_waydroid_keymap(&tmp_base).unwrap();
        assert!(!tmp_base.join("overlay/system/usr/keylayout/Generic.kl").exists());
        assert!(!tmp_base.join("overlay/system/usr/keychars/Generic.kcm").exists());
        assert!(!tmp_base.join("overlay/system").exists());
        assert!(tmp_base.join("overlay/vendor").exists());

        // If Waydroid is installed and running on this host, smoke-test patching its real Generic.kcm read-only
        let live_kcm = std::path::Path::new("/var/lib/waydroid/rootfs/system/usr/keychars/Generic.kcm");
        let live_kl = std::path::Path::new("/var/lib/waydroid/rootfs/system/usr/keylayout/Generic.kl");
        if let (Ok(kcm_raw), Ok(kl_raw)) = (std::fs::read_to_string(live_kcm), std::fs::read_to_string(live_kl)) {
            let live_patched_kl = patch_waydroid_kl(&kl_raw);
            assert!(live_patched_kl.contains("key 112   FUNCTION"));
            assert!(live_patched_kl.contains("key 141   ALT_RIGHT"));
            let live_patched_kcm = patch_waydroid_kcm(&kcm_raw).expect("patch live Waydroid Generic.kcm");
            assert_eq!(patch_waydroid_kcm(&live_patched_kcm).unwrap(), live_patched_kcm);
        }

        let _ = std::fs::remove_dir_all(&tmp_base);
    }
}
