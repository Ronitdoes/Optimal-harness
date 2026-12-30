#!/usr/bin/env bash
set -euo pipefail

engine=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$engine/target/dist"}
component=${2:-combined}
case "$component" in combined|cef|wrapper) ;; *) echo "Unknown component: $component" >&2; exit 2 ;; esac
mkdir -p "$out"
release="$engine/target/release"

engine_version=$(sed -n 's/^pub const ENGINE_VERSION: u32 = \([0-9]*\);$/\1/p' "$engine/src/protocol.rs")
cef_version=$(grep -A1 '^name = "cef-dll-sys"$' "$engine/Cargo.lock" | sed -n 's/^version = ".*+\(.*\)"$/\1/p')
[ -n "$engine_version" ] && [ -n "$cef_version" ]

cef_fw=""
if [ "$component" != "wrapper" ]; then
  for root in "$release" "${CEF_PATH:-}" "$engine/target/cef" "$HOME/.local/share/cef" "$engine/target/release/build"; do
    [ -n "$root" ] && [ -d "$root" ] || continue
    found=$(find "$root" -name 'Chromium Embedded Framework.framework' -type d -print -quit 2>/dev/null || true)
    if [ -n "$found" ]; then
      cef_fw="$found"
      break
    fi
  done
  [ -n "$cef_fw" ] || { echo "Could not locate Chromium Embedded Framework.framework" >&2; exit 1; }
  echo "Using CEF framework: $cef_fw"
fi

stage="$out/stage-macos-arm64"
bundle="$stage/browser-engine"
app="$bundle/Optimal Browser Engine.app"
contents="$app/Contents"
rm -rf "$stage"
mkdir -p "$contents"

if [ "$component" != "cef" ]; then
  mkdir -p "$contents/MacOS"
  cp "$release/optimal-browser-engine" "$contents/MacOS/optimal-browser-engine"
  chmod 755 "$contents/MacOS/optimal-browser-engine"
  cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>io.github.ronitdoes.Optimal.BrowserEngine</string>
  <key>CFBundleName</key>
  <string>Optimal Browser Engine</string>
  <key>CFBundleExecutable</key>
  <string>optimal-browser-engine</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${cef_version}</string>
  <key>CFBundleVersion</key>
  <string>${engine_version}</string>
  <key>LSMinimumSystemVersion</key>
  <string>15.0</string>
  <key>LSUIElement</key>
  <true/>
</dict>
</plist>
EOF
fi
if [ "$component" != "wrapper" ]; then
  mkdir -p "$contents/Frameworks"
  cp -R "$cef_fw" "$contents/Frameworks/"
fi

if [ "$component" = "combined" ]; then
  codesign --force --deep --sign - "$app"
fi

case "$component" in
  combined)
    archive_name="optimal-browser-engine-${engine_version}-macos-arm64.tar.zst"
    map_key="targets"
    ;;
  cef)
    archive_name="optimal-cef-${cef_version}-macos-arm64.tar.zst"
    map_key="cef_targets"
    ;;
  wrapper)
    archive_name="optimal-browser-wrapper-${engine_version}-macos-arm64.tar.zst"
    map_key="wrapper_targets"
    ;;
esac
archive_path="$out/$archive_name"
rm -f "$archive_path"
tar --format=ustar -C "$stage" -cf - browser-engine | zstd -T2 -10 -o "$archive_path"

size=$(stat -f %z "$archive_path")
if [ "$component" != "wrapper" ]; then
  [ "$size" -ge 20000000 ] || { echo "Packaged archive unexpectedly small: $size bytes" >&2; exit 1; }
fi
sha256=$(shasum -a 256 "$archive_path" | cut -d' ' -f1)
printf '%s  %s\n' "$sha256" "$archive_name" > "${archive_path}.sha256"
printf '{"schema":1,"artifact":"optimal-browser-engine","engine_version":%s,"cef_version":"%s","%s":{"macos-arm64":{"url":"%s","size":%s,"sha256":"%s"}}}\n' \
  "$engine_version" "$cef_version" "$map_key" "$archive_name" "$size" "$sha256" > "$out/index.json"
printf '%s (%s bytes)\nsha256 %s\n' "$archive_path" "$size" "$sha256"
