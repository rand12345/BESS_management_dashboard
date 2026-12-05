#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/binary-paths-test.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT

unset PII_DENYLIST
guard=$script_dir/check-binary-paths.sh
printf '%s\0' '/build/backend/src/main.rs' '/cargo/registry/src/lib.rs' > "$scratch/clean"
printf '%s\0' '/Users/''someone/main.rs' '/home/''runner/main.rs' \
    'C:\Users''\example\main.rs' 'C:/Users/''example/main.rs' \
    '/private/var/temporary/main.rs' '/Volumes/build/main.rs' \
    'PRIVATE-FIXTURE-LITERAL' > "$scratch/dirty"
printf '%s\r\n\r\n' 'private-fixture-literal' > "$scratch/denylist"

clean='Binary 1: 0 matches (macOS home=0, Linux home=0, Windows home=0, macOS temporary=0, macOS volume=0)'
dirty='Binary 2: 7 matches (macOS home=1, Linux home=1, Windows home=2, macOS temporary=1, macOS volume=1, private denylist=1)'
[[ $(bash "$guard" "$scratch/clean") == "$clean" ]]
clean_with_denylist="${clean%)}, private denylist=0)"
status=0
output=$(PII_DENYLIST="$scratch/denylist" bash "$guard" "$scratch/clean" "$scratch/dirty" 2>&1) || status=$?
[[ $status == 1 && $output == "$clean_with_denylist"$'\n'"$dirty" ]]
printf 'Binary path guard self-test passed.\n'
