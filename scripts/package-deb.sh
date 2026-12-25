#!/usr/bin/env bash
# 把已建置好的 Linux 執行檔包成 Debian／Ubuntu 套件：dist/rustvpn_<版本>_amd64.deb。
#
# 用法（在專案根目錄，需要 dpkg-deb 與 dpkg-shlibdeps）：
#   bash scripts/package-deb.sh <版本> <執行檔路徑>
# 例如：
#   cargo build --release
#   bash scripts/package-deb.sh 0.1.9 target/release/rustvpn-app
#
# 套件內容：/usr/bin/rustvpn-app、應用程式選單項目、圖示與授權文字。
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "用法： bash scripts/package-deb.sh <版本> <執行檔路徑>" >&2
  exit 2
fi
version="$1"
binary="$2"

if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "找不到 dpkg-deb，這個腳本只能在 Debian／Ubuntu 系列上執行。" >&2
  exit 1
fi
if [ ! -f "$binary" ]; then
  echo "找不到執行檔：$binary" >&2
  exit 1
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")"
arch="$(dpkg --print-architecture)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

pkg="$work/rustvpn_${version}_${arch}"
install -Dm755 "$binary" "$pkg/usr/bin/rustvpn-app"
install -Dm644 "$root/LICENSE" "$pkg/usr/share/doc/rustvpn/copyright"

mkdir -p "$pkg/usr/share/icons/hicolor/256x256/apps"
install -m644 "$root/assets/icon/rustvpn-256.png" "$pkg/usr/share/icons/hicolor/256x256/apps/rustvpn.png"

mkdir -p "$pkg/usr/share/applications"
cat >"$pkg/usr/share/applications/rustvpn.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=RustVPN
Name[zh_TW]=RustVPN 分流客戶端
Comment=Application-level split tunneling VPN client
Comment[zh_TW]=只讓指定流量走 VPN 的分流客戶端
Exec=rustvpn-app
Icon=rustvpn
Terminal=false
Categories=Network;
StartupWMClass=RustVPN
DESKTOP

# 相依套件：連結期用到的函式庫由 dpkg-shlibdeps 從執行檔算出來；
# 視窗、輸入與繪圖用的函式庫是執行時才動態載入的，算不出來，另外列出。
shlibs=""
if command -v dpkg-shlibdeps >/dev/null 2>&1; then
  mkdir -p "$work/shlibs/debian"
  touch "$work/shlibs/debian/control"
  shlibs="$(cd "$work/shlibs" && dpkg-shlibdeps -O "$binary" 2>/dev/null | sed -n 's/^shlibs:Depends=//p' || true)"
fi
if [ -z "$shlibs" ]; then
  echo "警告：dpkg-shlibdeps 沒有結果，改用預設的相依套件清單。" >&2
  shlibs="libc6 (>= 2.35), libgcc-s1, libssl3, libdbus-1-3"
fi
runtime="libxkbcommon0, libxkbcommon-x11-0, libgl1, libegl1, libwayland-client0, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2"

installed_kb="$(du -sk "$pkg" | cut -f1)"
mkdir -p "$pkg/DEBIAN"
cat >"$pkg/DEBIAN/control" <<CONTROL
Package: rustvpn
Version: ${version}
Section: net
Priority: optional
Architecture: ${arch}
Installed-Size: ${installed_kb}
Depends: ${shlibs}, ${runtime}
Recommends: gnome-keyring | kwalletmanager
Maintainer: RustVPN <noreply@github.com>
Homepage: https://github.com/coke770911/RustVPN-app
Description: Application-level split tunneling VPN client
 RustVPN connects to a VPN gateway without changing the system default route:
 only the traffic you forward through its local ports or SOCKS5 proxy goes
 through the VPN. Includes a built-in FortiGate SSL VPN client.
CONTROL

mkdir -p "$root/dist"
output="$root/dist/rustvpn_${version}_${arch}.deb"
rm -f "$output"
dpkg-deb --build --root-owner-group "$pkg" "$output" >/dev/null
dpkg-deb --info "$output"
dpkg-deb --contents "$output"
echo "已產生：$output"
