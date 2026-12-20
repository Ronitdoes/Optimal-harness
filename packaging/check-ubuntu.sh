#!/usr/bin/env bash
# Run only inside the disposable Ubuntu container in workspace.yml.
set -euo pipefail
[[ -e /.dockerenv && -f /wayland-smoke.sh ]]
export DEBIAN_FRONTEND=noninteractive
apt-get update
install_preview() {
  apt-get install -y --no-install-recommends /preview/*.deb
}
install_preview
optimal-desktop --version
desktop=/usr/share/applications/io.github.ronitdoes.Optimal.desktop
test -s "$desktop"
test -s /usr/share/icons/hicolor/scalable/apps/io.github.ronitdoes.Optimal.svg
# Check dynamic linking before installing the test compositor and software driver.
if ldd /usr/bin/optimal-desktop | grep 'not found'; then exit 1; fi
apt-get install -y --no-install-recommends dbus-daemon weston xvfb xauth mesa-vulkan-drivers libgl1-mesa-dri
useradd -m optimal-test
profile=/home/optimal-test/.local/share/optimal
backup=/home/optimal-test/before-removal.sqlite
copy=/home/optimal-test/restored
runuser -u optimal-test -- dbus-run-session -- bash /wayland-smoke.sh /usr/bin/optimal-desktop "$profile"
runuser -u optimal-test -- optimal-desktop --backup-conversations "$backup"
sha256sum "$profile/sessions.sqlite" "$backup" > /tmp/optimal-history.sha256
apt-get remove -y optimal-desktop
test ! -e /usr/bin/optimal-desktop
test ! -e "$desktop"
sha256sum -c /tmp/optimal-history.sha256
install_preview
runuser -u optimal-test -- optimal-desktop --restore-conversations "$backup" --data-dir "$copy"
test -s "$copy/sessions.sqlite"
sha256sum -c /tmp/optimal-history.sha256
