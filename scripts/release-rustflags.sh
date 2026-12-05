#!/usr/bin/env bash
set -euo pipefail

if (($# == 0)); then
    printf 'usage: release-rustflags.sh <cargo command>...\n' >&2
    exit 2
fi

root=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
rust_home=${HOME}
windows=false
case $OSTYPE in
    msys*|cygwin*)
        windows=true
        rust_home=${USERPROFILE:-$HOME}
        # Git Bash must pass the encoded flags to native Cargo verbatim.
        if [[ ${MSYS2_ENV_CONV_EXCL:-} != '*' ]]; then
            export MSYS2_ENV_CONV_EXCL="${MSYS2_ENV_CONV_EXCL:+$MSYS2_ENV_CONV_EXCL;}CARGO_ENCODED_RUSTFLAGS"
        fi
        ;;
esac

separator=$'\x1f'
flags=${CARGO_ENCODED_RUSTFLAGS-}
append_flag() {
    flags+="${flags:+$separator}$1"
}

# Follow Cargo's environment precedence. Encoding keeps paths with spaces intact.
if [[ ! ${CARGO_ENCODED_RUSTFLAGS+x} && -n ${RUSTFLAGS:-} ]]; then
    IFS=' ' read -r -a existing <<< "$RUSTFLAGS"
    if [[ -n ${existing[0]:-} ]]; then
        for flag in "${existing[@]}"; do
            append_flag "$flag"
        done
    fi
fi

remap() {
    local source=$1 destination=$2 native mixed
    if "$windows"; then
        # rustc matches paths textually and Cargo can use either separator.
        native=$(cygpath -aw -- "$source")
        mixed=$(cygpath -am -- "$source")
        append_flag "--remap-path-prefix=$native=$destination"
        append_flag "--remap-path-prefix=$mixed=$destination"
    else
        append_flag "--remap-path-prefix=$source=$destination"
    fi
}

# rustc uses the last matching prefix. Cargo and rustup may live inside the workspace.
remap "$root" /build
remap "${CARGO_HOME:-$rust_home/.cargo}" /cargo
remap "${RUSTUP_HOME:-$rust_home/.rustup}" /rustup

export CARGO_ENCODED_RUSTFLAGS=$flags
exec "$@"
