#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_NAME="vi-uinput-ime"
BIN_DEST="/usr/local/bin/${BIN_NAME}"
CONFIG_DIR="/etc/vi-uinput-ime"
CONFIG_FILE="${CONFIG_DIR}/config.toml"
XKB_FILE="${CONFIG_DIR}/vn_virtual.xkb"
UDEV_RULE="/etc/udev/rules.d/99-vi-uinput-ime.rules"
SYS_SERVICE="/etc/systemd/system/vi-uinput-ime.service"
USER_SYSTEMD_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
USER_SERVICE="${USER_SYSTEMD_DIR}/vi-uinput-ime-ipc.service"
USER_XKB_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/xkb"

# Default flags
METHOD=""
TONE=""
SKIP_BUILD=false
SKIP_DESKTOP=false
INSTALL_WAYDROID=false
FORCE_CONFIG=false
UNINSTALL=false
PURGE=false
ASSUME_YES=false

# Colors (only when stdout is a terminal)
if [[ -t 1 ]]; then
    C_RESET=$'\033[0m'
    C_BOLD=$'\033[1m'
    C_GREEN=$'\033[32m'
    C_YELLOW=$'\033[33m'
    C_RED=$'\033[31m'
    C_BLUE=$'\033[34m'
else
    C_RESET="" C_BOLD="" C_GREEN="" C_YELLOW="" C_RED="" C_BLUE=""
fi

info() { printf "%s[INFO]%s %s\n" "${C_BLUE}${C_BOLD}" "${C_RESET}" "$*"; }
ok()   { printf "%s[OK]%s   %s\n" "${C_GREEN}${C_BOLD}" "${C_RESET}" "$*"; }
warn() { printf "%s[WARN]%s %s\n" "${C_YELLOW}${C_BOLD}" "${C_RESET}" "$*" >&2; }
err()  { printf "%s[ERR]%s  %s\n" "${C_RED}${C_BOLD}" "${C_RESET}" "$*" >&2; }

usage() {
    cat <<EOF
Cài đặt / gỡ cài đặt ${BIN_NAME} (bộ gõ tiếng Việt Telex & VNI qua evdev/uinput + XKB).

Cách dùng:
  ./install.sh [tùy chọn]

Tùy chọn cài đặt:
  -m, --method <telex|vni>   Chọn kiểu gõ (mặc định: telex)
  -t, --tone <new|old>       Chọn kiểu đặt dấu: new (hoà, thuý) hoặc old (hòa, thúy)
  --skip-build               Bỏ qua bước 'cargo build --release' (dùng binary có sẵn)
  --skip-desktop             Bỏ qua tự động cấu hình layout XKB cho GNOME/KDE/X11
  --waydroid                 Cài thêm keymap OverlayFS cho Waydroid
  --force-config             Ghi đè ${CONFIG_FILE} nếu đã tồn tại
  -y, --yes                  Chạy không tương tác (dùng giá trị mặc định)

Tùy chọn gỡ cài đặt:
  --uninstall                Gỡ bỏ service, udev rule, binary và XKB layout (giữ lại config.toml)
  --purge                    Dùng cùng --uninstall để xóa luôn ${CONFIG_DIR} và user/group vi-ime

Khác:
  -h, --help                 Hiển thị hướng dẫn này

Ví dụ:
  ./install.sh                           # Cài đặt tương tác
  ./install.sh -y --method vni           # Cài nhanh với kiểu gõ VNI
  ./install.sh --waydroid                # Cài đặt kèm hỗ trợ Waydroid
  ./install.sh --uninstall               # Gỡ cài đặt (giữ lại config)
  ./install.sh --uninstall --purge       # Gỡ sạch hoàn toàn
EOF
}

parse_args() {
    while [[ $# -gt 0 ]]; do
        case "$1" in
            -m|--method)
                [[ $# -ge 2 ]] || { err "Thiếu giá trị cho $1 (telex hoặc vni)"; exit 1; }
                METHOD="${2,,}"
                if [[ "$METHOD" != "telex" && "$METHOD" != "vni" ]]; then
                    err "Kiểu gõ không hợp lệ: '$2' (chỉ hỗ trợ 'telex' hoặc 'vni')"
                    exit 1
                fi
                shift 2
                ;;
            -t|--tone)
                [[ $# -ge 2 ]] || { err "Thiếu giá trị cho $1 (new hoặc old)"; exit 1; }
                TONE="${2,,}"
                if [[ "$TONE" != "new" && "$TONE" != "old" ]]; then
                    err "Kiểu dấu không hợp lệ: '$2' (chỉ hỗ trợ 'new' hoặc 'old')"
                    exit 1
                fi
                shift 2
                ;;
            --skip-build)
                SKIP_BUILD=true
                shift
                ;;
            --skip-desktop)
                SKIP_DESKTOP=true
                shift
                ;;
            --waydroid)
                INSTALL_WAYDROID=true
                shift
                ;;
            --force-config)
                FORCE_CONFIG=true
                shift
                ;;
            --uninstall)
                UNINSTALL=true
                shift
                ;;
            --purge)
                PURGE=true
                shift
                ;;
            -y|--yes)
                ASSUME_YES=true
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                err "Tùy chọn không hợp lệ: $1"
                usage
                exit 1
                ;;
        esac
    done

    if [[ "$PURGE" == true && "$UNINSTALL" == false ]]; then
        err "--purge chỉ được dùng cùng với --uninstall"
        exit 1
    fi
}

check_not_root() {
    if [[ "${EUID}" -eq 0 ]]; then
        err "Không chạy trực tiếp script này bằng root/sudo."
        err "Hãy chạy bằng user thường: ./install.sh (script sẽ tự gọi sudo khi cần)."
        exit 1
    fi
}

require_cmd() {
    local cmd="$1"
    local hint="${2:-}"
    if ! command -v "$cmd" >/dev/null 2>&1; then
        err "Không tìm thấy lệnh '${cmd}'."
        [[ -n "$hint" ]] && err "Gợi ý: ${hint}"
        exit 1
    fi
}

user_systemd_available() {
    systemctl --user show-environment >/dev/null 2>&1
}

do_uninstall() {
    info "Bắt đầu gỡ cài đặt ${BIN_NAME}..."
    sudo -v

    # 1. User IPC service
    if user_systemd_available; then
        systemctl --user disable --now vi-uinput-ime-ipc.service 2>/dev/null || true
    fi
    if [[ -f "$USER_SERVICE" ]]; then
        rm -f "$USER_SERVICE"
        ok "Đã xóa ${USER_SERVICE}"
    fi
    if user_systemd_available; then
        systemctl --user daemon-reload 2>/dev/null || true
    fi

    # 2. System service
    sudo systemctl disable --now vi-uinput-ime.service 2>/dev/null || true
    if [[ -f "$SYS_SERVICE" ]]; then
        sudo rm -f "$SYS_SERVICE"
        ok "Đã xóa ${SYS_SERVICE}"
    fi
    sudo systemctl daemon-reload

    # 3. udev rule
    if [[ -f "$UDEV_RULE" ]]; then
        sudo rm -f "$UDEV_RULE"
        sudo udevadm control --reload-rules
        sudo udevadm trigger --subsystem-match=misc --subsystem-match=input || true
        ok "Đã xóa udev rule ${UDEV_RULE}"
    fi

    # 4. X11 & Waydroid keymaps (via installed binary if present)
    if [[ -x "$BIN_DEST" ]]; then
        if [[ -f /usr/share/X11/xkb/symbols/vi_uinput || -f /usr/share/X11/xkb/types/vi_uinput ]]; then
            sudo "$BIN_DEST" --uninstall-x11-xkb || warn "Không thể gỡ X11 XKB layout tự động"
            ok "Đã gỡ native X11 XKB layout"
        fi
        if [[ -f /var/lib/waydroid/overlay/system/usr/keylayout/Generic.kl || -f /var/lib/waydroid/overlay/system/usr/keychars/Generic.kcm ]]; then
            sudo "$BIN_DEST" --uninstall-waydroid-keymap || warn "Không thể gỡ Waydroid keymap tự động"
            ok "Đã gỡ Waydroid OverlayFS keymap"
        fi
    fi

    # 5. User XKB files (~/.config/xkb)
    if [[ -f "${USER_XKB_DIR}/symbols/vi_uinput" ]]; then
        rm -f "${USER_XKB_DIR}/symbols/vi_uinput"
        ok "Đã xóa ${USER_XKB_DIR}/symbols/vi_uinput"
    fi
    if [[ -f "${USER_XKB_DIR}/types/complete" ]] && grep -q "VI_EIGHT_LEVEL" "${USER_XKB_DIR}/types/complete" 2>/dev/null; then
        rm -f "${USER_XKB_DIR}/types/complete"
        ok "Đã xóa ${USER_XKB_DIR}/types/complete"
    fi
    if [[ -f "${USER_XKB_DIR}/rules/evdev.xml" ]] && grep -q "<name>vi_uinput</name>" "${USER_XKB_DIR}/rules/evdev.xml" 2>/dev/null; then
        rm -f "${USER_XKB_DIR}/rules/evdev.xml"
        ok "Đã xóa ${USER_XKB_DIR}/rules/evdev.xml"
    fi

    # 6. Binary & XKB keymap
    if [[ -f "$BIN_DEST" ]]; then
        sudo rm -f "$BIN_DEST"
        ok "Đã xóa ${BIN_DEST}"
    fi
    if [[ -f "$XKB_FILE" ]]; then
        sudo rm -f "$XKB_FILE"
        ok "Đã xóa ${XKB_FILE}"
    fi

    # 7. Purge config and system user/group if requested
    if [[ "$PURGE" == true ]]; then
        sudo rm -rf "$CONFIG_DIR"
        sudo rm -f /etc/modules-load.d/uinput.conf
        if id -u vi-ime >/dev/null 2>&1; then
            sudo userdel vi-ime 2>/dev/null || true
        fi
        if getent group vi-ime >/dev/null 2>&1; then
            sudo groupdel vi-ime 2>/dev/null || true
        fi
        ok "Đã xóa sạch cấu hình (${CONFIG_DIR}) và user/group vi-ime"
    else
        [[ -f "$CONFIG_FILE" ]] && info "Giữ lại file cấu hình ${CONFIG_FILE} (dùng --uninstall --purge để xóa sạch)."
    fi

    ok "Gỡ cài đặt hoàn tất!"
    info "Lưu ý: nếu trước đó bạn đã thêm layout 'vi_uinput' trên GNOME/KDE, bạn có thể xóa nó trong Cài đặt bàn phím."
}

prompt_preferences() {
    local need_config=false
    if [[ ! -f "$CONFIG_FILE" || "$FORCE_CONFIG" == true ]]; then
        need_config=true
    fi

    if [[ "$need_config" == true && "$ASSUME_YES" == false && -t 0 ]]; then
        if [[ -z "$METHOD" ]]; then
            printf "\n%sChọn kiểu gõ tiếng Việt:%s\n" "${C_BOLD}" "${C_RESET}"
            printf "  1) Telex (mặc định)\n"
            printf "  2) VNI\n"
            read -r -p "Lựa chọn [1/2]: " choice
            case "$choice" in
                2|vni|VNI) METHOD="vni" ;;
                *)         METHOD="telex" ;;
            esac
        fi

        if [[ -z "$TONE" ]]; then
            printf "\n%sChọn kiểu đặt dấu thanh:%s\n" "${C_BOLD}" "${C_RESET}"
            printf "  1) Kiểu mới - hoà, thuý (mặc định)\n"
            printf "  2) Kiểu cũ  - hòa, thúy\n"
            read -r -p "Lựa chọn [1/2]: " choice
            case "$choice" in
                2|old|OLD) TONE="old" ;;
                *)         TONE="new" ;;
            esac
        fi
    fi

    if [[ "$need_config" == true ]]; then
        METHOD="${METHOD:-telex}"
        TONE="${TONE:-new}"
    fi
}

configure_gnome_sources() {
    if ! command -v gsettings >/dev/null 2>&1; then
        warn "Không tìm thấy 'gsettings', bỏ qua bước thêm input-source cho GNOME."
        return
    fi

    gsettings set org.gnome.desktop.input-sources show-all-sources true || true
    gsettings set org.gnome.desktop.input-sources per-window false || true

    local current
    current="$(gsettings get org.gnome.desktop.input-sources sources 2>/dev/null || true)"

    if [[ "$current" == *"'vi_uinput'"* ]]; then
        ok "GNOME input-sources đã có sẵn layout 'vi_uinput'"
        return
    fi

    local updated
    if [[ "$current" =~ ^\[.+\]$ ]]; then
        updated="${current%]}, ('xkb', 'vi_uinput')]"
    else
        updated="[('xkb', 'us'), ('xkb', 'vi_uinput')]"
    fi

    if gsettings set org.gnome.desktop.input-sources sources "$updated"; then
        ok "Đã cập nhật GNOME input-sources: ${updated}"
    else
        warn "Không thể cập nhật gsettings input-sources tự động. Hãy chạy thủ công:"
        warn "  gsettings set org.gnome.desktop.input-sources sources \"[('xkb', 'us'), ('xkb', 'vi_uinput')]\""
    fi
}

configure_kde_layouts() {
    local kwrite="" kread=""
    if command -v kwriteconfig6 >/dev/null 2>&1; then
        kwrite="kwriteconfig6"
        command -v kreadconfig6 >/dev/null 2>&1 && kread="kreadconfig6"
    elif command -v kwriteconfig5 >/dev/null 2>&1; then
        kwrite="kwriteconfig5"
        command -v kreadconfig5 >/dev/null 2>&1 && kread="kreadconfig5"
    else
        warn "Không tìm thấy 'kwriteconfig6' (hoặc 'kwriteconfig5'), hãy thêm layout 'vi_uinput' thủ công trong System Settings -> Keyboard."
        return
    fi

    local current_list=""
    if [[ -n "$kread" ]]; then
        current_list="$("$kread" --file kxkbrc --group Layout --key LayoutList 2>/dev/null || true)"
    fi

    local new_list
    if [[ -z "$current_list" ]]; then
        new_list="us,vi_uinput"
    elif [[ ",${current_list}," == *",vi_uinput,"* ]]; then
        new_list="$current_list"
    else
        new_list="${current_list},vi_uinput"
    fi

    "$kwrite" --file kxkbrc --group Layout --key Use true
    "$kwrite" --file kxkbrc --group Layout --key LayoutList "$new_list"
    ok "Đã cấu hình KDE kxkbrc (LayoutList=${new_list})"

    # Trigger KWin/KDE keyboard reload if dbus-send/qdbus6 is available
    if command -v qdbus6 >/dev/null 2>&1; then
        qdbus6 org.kde.keyboard /Layouts org.kde.KeyboardLayouts.reloadConfig >/dev/null 2>&1 || true
    elif command -v dbus-send >/dev/null 2>&1; then
        dbus-send --session --type=signal /Layouts org.kde.KeyboardLayouts.reloadConfig >/dev/null 2>&1 || true
    fi
}

configure_desktop_xkb() {
    local desktop="${XDG_CURRENT_DESKTOP:-}"
    local desktop_upper="${desktop^^}"
    local session_type="${XDG_SESSION_TYPE:-}"
    local is_x11=false
    local installed_x11=false

    if [[ "${session_type,,}" == "x11" ]] || { [[ -n "${DISPLAY:-}" && -z "${WAYLAND_DISPLAY:-}" ]]; }; then
        is_x11=true
    fi

    info "Đang cấu hình XKB layout (Desktop: ${desktop:-unknown}, Session: ${session_type:-unknown})..."

    if [[ "$desktop_upper" == *"GNOME"* ]]; then
        "$BIN_DEST" --install-gnome-xkb
        ok "Đã cài đặt GNOME XKB layout vào ${USER_XKB_DIR}"
        if [[ "$is_x11" == true ]]; then
            sudo "$BIN_DEST" --install-x11-xkb
            installed_x11=true
            ok "Đã cài đặt native X11 XKB layout vào /usr/share/X11/xkb"
        fi
        configure_gnome_sources
    elif [[ "$desktop_upper" == *"KDE"* ]]; then
        "$BIN_DEST" --install-gnome-xkb
        ok "Đã cài đặt KDE XKB layout vào ${USER_XKB_DIR}"
        if [[ "$is_x11" == true ]]; then
            sudo "$BIN_DEST" --install-x11-xkb
            installed_x11=true
            ok "Đã cài đặt native X11 XKB layout vào /usr/share/X11/xkb"
        fi
        configure_kde_layouts
    elif [[ "$is_x11" == true ]]; then
        sudo "$BIN_DEST" --install-x11-xkb
        installed_x11=true
        ok "Đã cài đặt native X11 XKB layout vào /usr/share/X11/xkb"
        info "Trên X11, bạn có thể chuyển layout bằng: setxkbmap -layout us,vi_uinput -option grp:win_space_toggle"
    else
        "$BIN_DEST" --install-gnome-xkb
        ok "Đã cài đặt XKB RMLVO layout vào ${USER_XKB_DIR}"
        if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" || "$desktop_upper" == *"HYPRLAND"* ]]; then
            info "Hyprland: thêm vào hyprland.conf trong khối input { }:"
            info "  kb_layout = us,vi_uinput"
            info "  kb_options = grp:win_space_toggle"
        elif [[ -n "${SWAYSOCK:-}" || "$desktop_upper" == *"SWAY"* ]]; then
            info "Sway: thêm vào ~/.config/sway/config trong khối input type:keyboard { }:"
            info "  xkb_layout us,vi_uinput"
            info "  xkb_options grp:win_space_toggle"
        else
            info "Hãy cấu hình compositor của bạn dùng layout 'vi_uinput' (RMLVO tại ${USER_XKB_DIR}) hoặc keymap ${XKB_FILE}."
        fi
    fi

    if [[ "$installed_x11" == true ]] && user_systemd_available; then
        systemctl --user restart vi-uinput-ime-ipc.service || true
    fi
}

do_install() {
    # Ensure ~/.cargo/bin is in PATH if present
    if [[ -d "${HOME}/.cargo/bin" && ":${PATH}:" != *":${HOME}/.cargo/bin:"* ]]; then
        export PATH="${HOME}/.cargo/bin:${PATH}"
    fi

    # Check required commands
    require_cmd sudo
    require_cmd systemctl
    require_cmd udevadm
    require_cmd modprobe
    require_cmd install

    if [[ ! -x /usr/bin/setfacl ]]; then
        err "Không tìm thấy /usr/bin/setfacl (cần cho udev rule và systemd service)."
        err "Hãy cài gói 'acl' trước:"
        err "  Debian/Ubuntu: sudo apt install acl"
        err "  Arch Linux:    sudo pacman -S acl"
        err "  Fedora:        sudo dnf install acl"
        exit 1
    fi

    if [[ "$SKIP_BUILD" == false ]]; then
        require_cmd cargo "Cài Rust/Cargo tại https://rustup.rs hoặc truyền --skip-build nếu đã biên dịch sẵn."
    fi

    # Verify required repo files exist
    for f in "config/default_config.toml" "config/vn_virtual.xkb" \
             "deploy/99-vi-uinput-ime.rules" "deploy/vi-uinput-ime.service" \
             "deploy/vi-uinput-ime-ipc.service"; do
        if [[ ! -f "${SCRIPT_DIR}/${f}" ]]; then
            err "Không tìm thấy file bắt buộc: ${SCRIPT_DIR}/${f}"
            exit 1
        fi
    done

    prompt_preferences

    # 1. Build release binary
    local bin_src="${SCRIPT_DIR}/target/release/${BIN_NAME}"
    if [[ "$SKIP_BUILD" == false ]]; then
        info "Đang biên dịch ${BIN_NAME} (release)..."
        (cd "$SCRIPT_DIR" && cargo build --release)
        ok "Biên dịch thành công"
    else
        info "Bỏ qua bước biên dịch (--skip-build)"
    fi

    if [[ ! -x "$bin_src" ]]; then
        err "Không tìm thấy binary tại ${bin_src}. Hãy bỏ --skip-build hoặc chạy 'cargo build --release' trước."
        exit 1
    fi

    info "Yêu cầu quyền sudo để cài đặt thành phần hệ thống..."
    sudo -v

    # 2. Create isolated system user & group
    local nologin_shell="/usr/sbin/nologin"
    if [[ ! -x "$nologin_shell" ]]; then
        if [[ -x /sbin/nologin ]]; then
            nologin_shell="/sbin/nologin"
        else
            nologin_shell="/bin/false"
        fi
    fi

    info "Tạo user/group hệ thống 'vi-ime'..."
    sudo groupadd --system vi-ime 2>/dev/null || true
    sudo useradd --system --gid vi-ime --no-create-home --shell "$nologin_shell" vi-ime 2>/dev/null || true
    ok "User/group 'vi-ime' đã sẵn sàng"

    # 3. Load uinput module
    info "Nạp module nhân uinput..."
    echo "uinput" | sudo tee /etc/modules-load.d/uinput.conf >/dev/null
    sudo modprobe uinput
    ok "Đã nạp module uinput"

    # 4. Install binary, config, and XKB keymap
    info "Cài đặt binary, cấu hình và XKB keymap..."
    sudo install -Dm755 "$bin_src" "$BIN_DEST"
    sudo install -Dm644 "${SCRIPT_DIR}/config/vn_virtual.xkb" "$XKB_FILE"

    if [[ ! -f "$CONFIG_FILE" || "$FORCE_CONFIG" == true ]]; then
        sudo install -Dm644 "${SCRIPT_DIR}/config/default_config.toml" "$CONFIG_FILE"
        [[ -n "$METHOD" ]] && sudo sed -i -E "s|^input_method = \".*\"|input_method = \"${METHOD}\"|" "$CONFIG_FILE"
        [[ -n "$TONE" ]]   && sudo sed -i -E "s|^tone_style = \".*\"|tone_style = \"${TONE}\"|" "$CONFIG_FILE"
        ok "Đã cài cấu hình tại ${CONFIG_FILE} (method=${METHOD:-telex}, tone=${TONE:-new})"
    else
        if [[ -n "$METHOD" ]]; then
            sudo sed -i -E "s|^input_method = \".*\"|input_method = \"${METHOD}\"|" "$CONFIG_FILE"
            ok "Đã cập nhật input_method=\"${METHOD}\" trong ${CONFIG_FILE}"
        fi
        if [[ -n "$TONE" ]]; then
            sudo sed -i -E "s|^tone_style = \".*\"|tone_style = \"${TONE}\"|" "$CONFIG_FILE"
            ok "Đã cập nhật tone_style=\"${TONE}\" trong ${CONFIG_FILE}"
        fi
        if [[ -z "$METHOD" && -z "$TONE" ]]; then
            info "Giữ nguyên file cấu hình hiện có tại ${CONFIG_FILE} (dùng --force-config để ghi đè)"
        fi
    fi
    ok "Đã cài binary tại ${BIN_DEST}"

    # 5. Install udev rule
    info "Cài đặt udev rule..."
    sudo install -Dm644 "${SCRIPT_DIR}/deploy/99-vi-uinput-ime.rules" "$UDEV_RULE"
    sudo udevadm control --reload-rules
    sudo udevadm trigger --subsystem-match=misc --subsystem-match=input
    sudo udevadm settle --timeout=5 || true
    ok "Đã cài và tải lại udev rule"

    # 6. Install & start system systemd service
    info "Cài đặt systemd system service..."
    sudo install -Dm644 "${SCRIPT_DIR}/deploy/vi-uinput-ime.service" "$SYS_SERVICE"
    sudo systemctl daemon-reload
    sudo systemctl disable --now vi-uinput-ime-telex.service vi-uinput-ime-vni.service 2>/dev/null || true
    sudo systemctl enable vi-uinput-ime.service
    sudo systemctl restart vi-uinput-ime.service
    ok "Đã kích hoạt vi-uinput-ime.service"

    # 7. Install & start user IPC bridge service
    info "Cài đặt systemd user IPC bridge service..."
    install -Dm644 "${SCRIPT_DIR}/deploy/vi-uinput-ime-ipc.service" "$USER_SERVICE"
    if user_systemd_available; then
        systemctl --user daemon-reload
        systemctl --user disable --now vi-uinput-ime-telex-ipc.service vi-uinput-ime-vni-ipc.service 2>/dev/null || true
        systemctl --user enable vi-uinput-ime-ipc.service
        systemctl --user restart vi-uinput-ime-ipc.service
        ok "Đã kích hoạt vi-uinput-ime-ipc.service"
    else
        warn "Không kết nối được systemd user bus (có thể đang chạy qua SSH hoặc ngoài phiên đồ họa)."
        warn "Sau khi đăng nhập giao diện desktop, hãy chạy:"
        warn "  systemctl --user daemon-reload && systemctl --user enable --now vi-uinput-ime-ipc.service"
    fi

    # 8. Configure Desktop XKB layout
    if [[ "$SKIP_DESKTOP" == false ]]; then
        configure_desktop_xkb
    else
        info "Bỏ qua cấu hình layout desktop (--skip-desktop)"
    fi

    # 9. Optional Waydroid OverlayFS keymap
    if [[ "$INSTALL_WAYDROID" == true ]]; then
        info "Cài đặt Waydroid OverlayFS keymap..."
        if sudo "$BIN_DEST" --install-waydroid-keymap; then
            ok "Đã cài Waydroid keymap. Hãy khởi động lại Waydroid:"
            info "  waydroid session stop && sudo systemctl restart waydroid-container"
        else
            warn "Cài Waydroid keymap thất bại (đảm bảo Waydroid container đang chạy)."
        fi
    elif [[ -d /var/lib/waydroid ]]; then
        info "Phát hiện Waydroid trên máy — chạy './install.sh --skip-build --skip-desktop --waydroid' nếu muốn gõ tiếng Việt trong Waydroid."
    fi

    # 10. Status summary
    printf "\n%s=== Cài đặt hoàn tất ===%s\n" "${C_GREEN}${C_BOLD}" "${C_RESET}"
    printf "  • System service : %s\n" "$(systemctl is-active vi-uinput-ime.service 2>/dev/null || echo 'unknown')"
    if user_systemd_available; then
        printf "  • User IPC bridge: %s\n" "$(systemctl --user is-active vi-uinput-ime-ipc.service 2>/dev/null || echo 'unknown')"
    fi
    printf "  • File cấu hình  : %s\n" "$CONFIG_FILE"
    printf "  • Đổi kiểu gõ    : sửa 'input_method' trong %s rồi chạy:\n" "$CONFIG_FILE"
    printf "                     sudo systemctl restart vi-uinput-ime.service\n"
    printf "  • Xem log        : journalctl -u vi-uinput-ime -f\n"
    printf "  • Gỡ cài đặt     : ./install.sh --uninstall\n"
}

main() {
    parse_args "$@"
    check_not_root
    if [[ "$UNINSTALL" == true ]]; then
        do_uninstall
    else
        do_install
    fi
}

main "$@"
