#!/usr/bin/env bash
# Run inside a disposable Wayland session, including on hosts without a display.
set -euo pipefail
binary=${1:?Pass the path to optimal-desktop}
# Weston's headless backend has no wl_seat. Give Weston virtual input devices
# on an isolated X server, then expose only its Wayland socket to Optimal.
if [[ ${OPTIMAL_VIRTUAL_DISPLAY:-} != 1 ]]; then
  export OPTIMAL_VIRTUAL_DISPLAY=1
  exec xvfb-run -a -s '-screen 0 1600x1000x24 -nolisten tcp' bash "$0" "$@"
fi
scratch=$(mktemp -d)
export XDG_RUNTIME_DIR="$scratch/runtime"
mkdir -m 700 "$XDG_RUNTIME_DIR"
unset WAYLAND_DISPLAY
weston --backend=x11 --renderer=pixman --no-config --socket=optimal-test --idle-time=0 \
  --width=1440 --height=900 >"$scratch/weston.log" 2>&1 &
compositor=$!
unset DISPLAY
export LIBGL_ALWAYS_SOFTWARE=1
cleanup() {
  kill "$compositor" 2>/dev/null || true
  wait "$compositor" 2>/dev/null || true
  rm -rf -- "$scratch"
}
trap cleanup EXIT
export WAYLAND_DISPLAY=optimal-test
for _ in {1..100}; do
  if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then
    if [[ $# == 3 ]]; then
      python3 -B "$(dirname "$0")/../packaging/qualify_unix.py" "$binary" "$2" "$3"
    elif [[ $# == 1 || $# == 2 ]]; then
      profile=${2:-"$scratch/profile"}
      if [[ -e "$profile" || -L "$profile" ]]; then
        echo "Use a fresh profile for the offline conversation." >&2
        exit 2
      fi
      timeout 75s "$binary" --data-dir "$profile" --service-smoke
    else
      echo "Usage: $0 executable [new-profile | history.sqlite report.json]" >&2
      exit 2
    fi
    exit 0
  fi
  kill -0 "$compositor" 2>/dev/null || break
  sleep 0.1
done
cat "$scratch/weston.log" >&2
exit 1
