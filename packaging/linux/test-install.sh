#!/usr/bin/env bash
set -euo pipefail
if [[ $# != 1 || ! -x "$1" ]]; then
    echo "Usage: $0 <Linux bess-dashboard binary>" >&2
    exit 2
fi
binary=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

docker run --rm -i \
    --mount "type=bind,src=$here,dst=/installer,readonly" \
    --mount "type=bind,src=$binary,dst=/release/bess-dashboard,readonly" \
    debian:stable-slim bash -es <<'TEST'
set -euo pipefail
install_dashboard() { bash /installer/install.sh --no-systemd "$@"; }
cfg=/etc/bess-dashboard/config.toml
env=/etc/bess-dashboard/.env
data=/var/lib/bess-dashboard
binary=/usr/local/bin/bess-dashboard
unit=/etc/systemd/system/bess-dashboard.service
test ! -d /run/systemd/system
install_dashboard --binary /release/bess-dashboard
getent passwd bess
test "$(stat -c %U "$cfg")" = bess
test "$(stat -c %U "$data")" = bess
test -f /etc/bess-dashboard/.env.example
test -f "$unit"
cmp "$binary" /release/bess-dashboard
runuser -u bess -- "$binary" --config "$cfg" --data-dir "$data" check-config
printf '\n# retained config\n' >>"$cfg"
printf 'RUST_LOG=info\n' >"$env"
touch "$data/history-marker"
sha256sum "$cfg" "$env" > /tmp/config.sha256
install_dashboard --binary /release/bess-dashboard
sha256sum -c /tmp/config.sha256
test -f "$data/history-marker"
install_dashboard --uninstall
test ! -e "$binary"
test ! -e "$unit"
test -f "$data/history-marker"
sha256sum -c /tmp/config.sha256
install_dashboard --uninstall --purge
test ! -e /etc/bess-dashboard
test ! -e "$data"

test_home=$(mktemp -d)
chown bess:bess "$test_home"
runuser -u bess -- env HOME="$test_home" bash /installer/install.sh --user --binary /release/bess-dashboard
test -x "$test_home/.local/bin/bess-dashboard"
test -f "$test_home/.config/bess-dashboard/config.toml"
runuser -u bess -- env HOME="$test_home" bash /installer/install.sh --user --uninstall --purge
test ! -e "$test_home/.local/bin/bess-dashboard"
test ! -e "$test_home/.config/bess-dashboard"
echo "System and user installs, idempotent upgrade, uninstall and purge verified"
TEST
