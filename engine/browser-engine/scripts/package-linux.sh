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

cef_so=""
if [ "$component" != "wrapper" ]; then
  for root in "$release" "${CEF_PATH:-}" "$engine/target/cef" "$HOME/.local/share/cef" "$engine/target/release/build"; do
    [ -n "$root" ] && [ -d "$root" ] || continue
    found=$(find "$root" -name 'libcef.so' -type f -print -quit 2>/dev/null || true)
    if [ -n "$found" ]; then
      cef_so="$found"
      break
    fi
  done
  [ -n "$cef_so" ] || { echo "Could not locate libcef.so" >&2; exit 1; }
  cef_dir=$(dirname "$cef_so")
  echo "Using CEF runtime dir: $cef_dir"
fi

stage="$out/stage-linux-x64"
bundle="$stage/browser-engine"
rm -rf "$stage"
mkdir -p "$bundle"

if [ "$component" != "cef" ]; then
  cp "$release/optimal-browser-engine" "$bundle/"
  cp "$release/optimal-browser-engine-helper" "$bundle/"
fi
if [ "$component" != "wrapper" ]; then
  for file in "$cef_dir"/*.so "$cef_dir"/*.so.* "$cef_dir"/*.pak "$cef_dir"/*.dat "$cef_dir"/*.bin "$cef_dir"/*.json; do
    [ -f "$file" ] || continue
    cp "$file" "$bundle/"
  done
  if [ -d "$cef_dir/locales" ]; then
    cp -r "$cef_dir/locales" "$bundle/locales"
  fi
fi

if [ "$component" = "combined" ]; then
  [ -f "$bundle/libcef.so" ] && [ -x "$bundle/optimal-browser-engine" ] && [ -x "$bundle/optimal-browser-engine-helper" ]
elif [ "$component" = "cef" ]; then
  [ -f "$bundle/libcef.so" ]
else
  [ -x "$bundle/optimal-browser-engine" ] && [ -x "$bundle/optimal-browser-engine-helper" ]
fi

if [ "$component" != "cef" ] && command -v readelf >/dev/null 2>&1; then
  readelf -dV "$bundle/optimal-browser-engine" | grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' | sort -uV | tail -n 1 || true
fi

case "$component" in
  combined)
    archive_name="optimal-browser-engine-${engine_version}-linux-x64.tar.zst"
    map_key="targets"
    ;;
  cef)
    archive_name="optimal-cef-${cef_version}-linux-x64.tar.zst"
    map_key="cef_targets"
    ;;
  wrapper)
    archive_name="optimal-browser-wrapper-${engine_version}-linux-x64.tar.zst"
    map_key="wrapper_targets"
    ;;
esac
archive_path="$out/$archive_name"
rm -f "$archive_path"
tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 -C "$stage" -cf - browser-engine | zstd -T2 -10 -o "$archive_path"

size=$(stat -c %s "$archive_path")
if [ "$component" != "wrapper" ]; then
  [ "$size" -ge 20000000 ] || { echo "Packaged archive unexpectedly small: $size bytes" >&2; exit 1; }
fi
sha256=$(sha256sum "$archive_path" | cut -d' ' -f1)
printf '%s  %s\n' "$sha256" "$archive_name" > "${archive_path}.sha256"
printf '{"schema":1,"artifact":"optimal-browser-engine","engine_version":%s,"cef_version":"%s","%s":{"linux-x64":{"url":"%s","size":%s,"sha256":"%s"}}}\n' \
  "$engine_version" "$cef_version" "$map_key" "$archive_name" "$size" "$sha256" > "$out/index.json"
printf '%s (%s bytes)\nsha256 %s\n' "$archive_path" "$size" "$sha256"
