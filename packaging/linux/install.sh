#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: $0 [--user] [--no-systemd] [--binary PATH] [--uninstall [--purge]]"
}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
binary="$here/../../bess-dashboard"
user=0 systemd=1 uninstall=0 purge=0
while (($#)); do
    case "$1" in
        --user) user=1 ;;
        --no-systemd) systemd=0 ;;
        --uninstall) uninstall=1 ;;
        --purge) purge=1 ;;
        --binary) binary=${2:?--binary requires a path}; shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
if ((purge && !uninstall)); then
    usage >&2
    exit 2
fi

if ((user)); then
    bin_dir="$HOME/.local/bin"
    config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/bess-dashboard"
    data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/bess-dashboard"
    systemd=0
else
    if ((EUID != 0)); then
        echo "Run the system installer as root or use --user." >&2
        exit 1
    fi
    bin_dir=/usr/local/bin
    config_dir=/etc/bess-dashboard
    data_dir=/var/lib/bess-dashboard
fi
installed="$bin_dir/bess-dashboard"
unit=bess-dashboard.service
unit_path="/etc/systemd/system/$unit"
if ((systemd)) && [[ ! -d /run/systemd/system ]]; then
    echo "A running systemd instance is required. Use --no-systemd for a manual system install." >&2
    exit 1
fi

if ((uninstall)); then
    if ((!user)) && [[ -f "$unit_path" ]]; then
        if ((systemd)); then
            systemctl disable --now "$unit"
        fi
        rm -f -- "$unit_path"
        if ((systemd)); then
            systemctl daemon-reload
        fi
    fi
    rm -f -- "$installed"
    if ((purge)); then
        rm -rf -- "$config_dir" "$data_dir"
    fi
    exit 0
fi

if [[ ! -f "$binary" ]]; then
    echo "Cannot find the release binary at $binary" >&2
    exit 1
fi

mkdir -p -- "$bin_dir"
staged_binary=$(mktemp "$bin_dir/.bess-dashboard.XXXXXXXX")
staging=
cleanup() {
    rm -f -- "$staged_binary"
    if [[ -n "$staging" ]]; then rm -rf -- "$staging"; fi
}
trap cleanup EXIT
install -m 0755 -- "$binary" "$staged_binary"
"$staged_binary" --version

if ((user)); then
    (umask 077; mkdir -p -- "$config_dir" "$data_dir")
else
    getent group bess >/dev/null || groupadd --system bess
    getent passwd bess >/dev/null ||
        useradd --system --gid bess --home-dir "$data_dir" --no-create-home --shell /usr/sbin/nologin bess
    install -d -m 2750 -o bess -g bess -- "$config_dir" "$data_dir"
fi

# Generate both CLI defaults in isolation so either missing file can be restored.
if [[ ! -e "$config_dir/config.toml" || ! -e "$config_dir/.env.example" ]]; then
    staging=$(mktemp -d "$config_dir/.init.XXXXXXXX")
    "$staged_binary" --config "$staging/config.toml" --data-dir "$data_dir" init
    chmod 0640 "$staging/config.toml" "$staging/.env.example"
    if ((!user)); then chown bess:bess "$staging/config.toml" "$staging/.env.example"; fi
    for file in config.toml .env.example; do
        if [[ ! -e "$config_dir/$file" && ! -L "$config_dir/$file" ]]; then
            ln -T -- "$staging/$file" "$config_dir/$file"
        fi
    done
fi
mv -fT -- "$staged_binary" "$installed"

if ((!user)); then
    install -Dm 0644 "$here/$unit" "$unit_path"
    if ((systemd)); then
        systemctl daemon-reload
        systemctl enable "$unit"
        systemctl restart "$unit"
    fi
fi
echo "Installed $installed"
