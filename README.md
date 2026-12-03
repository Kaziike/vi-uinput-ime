# `vi-uinput-ime`

Bộ gõ tiếng Việt cấp hệ thống cho Linux hỗ trợ **Telex** và **VNI** sử dụng `evdev` + `uinput` + Custom XKB Keymap + Single-Queue FIFO. Hoạt động độc lập với IBus/Fcitx5, tương thích Wayland và X11.

## 1. Biên dịch & Kiểm thử

```bash
cargo test
cargo build --release
```

## 2. Cài đặt hệ thống (`uinput` + `udev` + `systemd`)

```bash
# Tạo user/group hệ thống cô lập
sudo groupadd --system vi-ime 2>/dev/null || true
sudo useradd --system --gid vi-ime --no-create-home --shell /usr/sbin/nologin vi-ime 2>/dev/null || true

# Nạp module uinput
echo "uinput" | sudo tee /etc/modules-load.d/uinput.conf
sudo modprobe uinput

# Cài binary, config và XKB keymap
sudo install -Dm755 target/release/vi-uinput-ime /usr/local/bin/vi-uinput-ime
sudo install -Dm644 config/default_config.toml /etc/vi-uinput-ime/config.toml
sudo install -Dm644 config/vn_virtual.xkb /etc/vi-uinput-ime/vn_virtual.xkb

# Cài udev rule
sudo install -Dm644 deploy/99-vi-uinput-ime.rules /etc/udev/rules.d/99-vi-uinput-ime.rules
sudo udevadm control --reload-rules && sudo udevadm trigger --subsystem-match=misc --subsystem-match=input

# Bật systemd service (tự tắt service cũ nếu đang chạy)
sudo install -Dm644 deploy/vi-uinput-ime.service /etc/systemd/system/vi-uinput-ime.service
sudo systemctl daemon-reload
sudo systemctl disable --now vi-uinput-ime-telex.service vi-uinput-ime-vni.service 2>/dev/null || true
sudo systemctl enable --now vi-uinput-ime.service

# Bật cầu nối đồng bộ Layout Desktop & Compositor IPC (user service)
install -Dm644 deploy/vi-uinput-ime-ipc.service ~/.config/systemd/user/vi-uinput-ime-ipc.service
systemctl --user daemon-reload
systemctl --user disable --now vi-uinput-ime-telex-ipc.service vi-uinput-ime-vni-ipc.service 2>/dev/null || true
systemctl --user enable --now vi-uinput-ime-ipc.service
```

## 3. Cấu hình kiểu gõ (`/etc/vi-uinput-ime/config.toml`)

```toml
[general]
input_method = "telex" # "telex" hoặc "vni"
tone_style = "new"     # "new" (hoà, thuý) hoặc "old" (hòa, thúy)
auto_restore_non_vn = true
browser_autocomplete_fix_apps = [
    "chromium", "google-chrome", "brave", "firefox",
    "microsoft-edge", "vivaldi", "zen", "opera",
]
```

Sau khi sửa config: `sudo systemctl restart vi-uinput-ime.service`.

## 4. Kích hoạt layout XKB

### GNOME / Mutter Wayland
```bash
/usr/local/bin/vi-uinput-ime --install-gnome-xkb
gsettings set org.gnome.desktop.input-sources show-all-sources true
gsettings set org.gnome.desktop.input-sources sources "[('xkb', 'us'), ('xkb', 'vi_uinput')]"
gsettings set org.gnome.desktop.input-sources per-window false
```

### KDE Plasma / KWin Wayland
```bash
/usr/local/bin/vi-uinput-ime --install-gnome-xkb
kwriteconfig6 --file kxkbrc --group Layout --key Use true
kwriteconfig6 --file kxkbrc --group Layout --key LayoutList us,vi_uinput
```

### X11 / Xorg (GNOME Xorg, KDE X11, i3, ...)
```bash
sudo /usr/local/bin/vi-uinput-ime --install-x11-xkb
systemctl --user restart vi-uinput-ime-ipc.service
# Gỡ sạch: sudo /usr/local/bin/vi-uinput-ime --uninstall-x11-xkb
```

### Waydroid (OverlayFS)
```bash
sudo /usr/local/bin/vi-uinput-ime --install-waydroid-keymap
waydroid session stop && sudo systemctl restart waydroid-container
# Gỡ sạch: sudo /usr/local/bin/vi-uinput-ime --uninstall-waydroid-keymap
```

## Giấy phép

Phát hành theo giấy phép [GNU General Public License v3.0](./LICENSE).
