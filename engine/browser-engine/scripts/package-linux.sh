#!/usr/bin/env bash
set -euo pipefail

engine=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$engine/target/dist"}
mkdir -p "$out"
release="$engine/target/release"

engine_version=$(sed -n 's/^pub const ENGINE_VERSION: u32 = \([0-9]*\);$/\1/p' "$engine/src/protocol.rs")
cef_version=$(grep -A1 '^name = "cef-dll-sys"$' "$engine/Cargo.lock" | sed -n 's/^version = ".*+\(.*\)"$/\1/p')
[ -n "$engine_version" ] && [ -n "$cef_version" ]

stage="$out/stage-linux-x64"
bundle="$stage/browser-engine"
rm -rf "$stage"
mkdir -p "$bundle"

cp "$release/optimal-browser-engine" "$bundle/"
cp "$release/optimal-browser-engine-helper" "$bundle/"
for file in "$release"/*.so "$release"/*.so.* "$release"/*.pak "$release"/*.dat "$release"/*.bin; do
  [ -f "$file" ] || continue
  base=$(basename "$file")
  [ "$base" = "liboptimal_browser_engine.so" ] && continue
  cp "$file" "$bundle/"
done
if [ -d "$release/locales" ]; then
  cp -r "$release/locales" "$bundle/locales"
fi

if command -v readelf >/dev/null 2>&1; then
  readelf -dV "$bundle/optimal-browser-engine" | grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' | sort -uV | tail -n 1 || true
fi

archive_name="optimal-browser-engine-${engine_version}-linux-x64.tar.zst"
archive_path="$out/$archive_name"
rm -f "$archive_path"
tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 -C "$stage" -cf - browser-engine | zstd -T2 -10 -o "$archive_path"

size=$(stat -c %s "$archive_path")
sha256=$(sha256sum "$archive_path" | cut -d' ' -f1)
printf '%s  %s\n' "$sha256" "$archive_name" > "${archive_path}.sha256"
printf '{"schema":1,"artifact":"optimal-browser-engine","engine_version":%s,"cef_version":"%s","targets":{"linux-x64":{"url":"%s","size":%s,"sha256":"%s"}}}\n' \
  "$engine_version" "$cef_version" "$archive_name" "$size" "$sha256" > "$out/index.json"
printf '%s (%s bytes)\nsha256 %s\n' "$archive_path" "$size" "$sha256"
