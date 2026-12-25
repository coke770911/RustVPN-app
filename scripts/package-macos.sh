#!/usr/bin/env bash
# 把已建置好的 macOS 執行檔包成 RustVPN.app，再壓成 dist/RustVPN-<版本>-macos-universal.zip。
#
# 用法（在專案根目錄，只能在 macOS 上執行）：
#   bash scripts/package-macos.sh <版本> <執行檔路徑>
# 例如：
#   cargo build --release
#   bash scripts/package-macos.sh 0.1.9 target/release/rustvpn-app
#
# 沒有 Apple 開發者憑證，只做本機（ad-hoc）簽章、沒有公證；
# 使用者第一次開啟前要先移除隔離標記（見操作說明書）。
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "用法： bash scripts/package-macos.sh <版本> <執行檔路徑>" >&2
  exit 2
fi
version="$1"
binary="$2"

if [ "$(uname -s)" != "Darwin" ]; then
  echo "這個腳本需要 macOS 的 sips、iconutil、codesign 與 ditto，只能在 macOS 上執行。" >&2
  exit 1
fi
if [ ! -f "$binary" ]; then
  echo "找不到執行檔：$binary" >&2
  exit 1
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

app="$work/RustVPN.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/rustvpn-app"
chmod 755 "$app/Contents/MacOS/rustvpn-app"

# 圖示：把 1024 像素的 PNG（由 scripts/make-icon.py 產生並納入版控）縮成 .icns 需要的各種尺寸。
cp "$root/assets/icon/rustvpn-1024.png" "$work/icon.png"
iconset="$work/RustVPN.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  double=$((size * 2))
  sips -z "$size" "$size" "$work/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
  sips -z "$double" "$double" "$work/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/RustVPN.icns"

cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>RustVPN</string>
  <key>CFBundleDisplayName</key>
  <string>RustVPN</string>
  <key>CFBundleIdentifier</key>
  <string>io.github.rustvpn-app</string>
  <key>CFBundleExecutable</key>
  <string>rustvpn-app</string>
  <key>CFBundleIconFile</key>
  <string>RustVPN</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"

# Apple Silicon 不接受完全沒有簽章的程式；--deep 連同套件內容一起簽。
codesign --force --deep --sign - "$app"
codesign --verify --deep --strict "$app"

mkdir -p "$root/dist"
output="$root/dist/RustVPN-${version}-macos-universal.zip"
rm -f "$output"
# ditto 會保留簽章需要的延伸屬性；--keepParent 讓壓縮檔解開後就是 RustVPN.app。
ditto -c -k --keepParent "$app" "$output"
echo "已產生：$output"
