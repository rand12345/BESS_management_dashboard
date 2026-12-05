#!/usr/bin/env bash
set -euo pipefail

if (($# == 0)); then
    printf 'usage: check-binary-paths.sh <binary>...\n' >&2
    exit 2
fi

python=python3
case $OSTYPE in
    msys*|cygwin*) python=python ;;
esac

# Match printable path text directly in the bytes, including in binary sections.
exec "$python" - "$@" <<'PY'
import os
import re
import sys
from pathlib import Path

patterns = {
    "macOS home": re.compile(rb"(?<![a-zA-Z]:)/Users/[^/\x00-\x1f\x7f]+/"),
    "Linux home": re.compile(rb"/home/[^/\x00-\x1f\x7f]+/"),
    "Windows home": re.compile(rb"[a-z]:[\\/]Users[\\/]", re.IGNORECASE),
    "macOS temporary": re.compile(rb"/private/var/"),
    "macOS volume": re.compile(rb"/Volumes/"),
}

denylist = os.environ.get("PII_DENYLIST")
entries = set()
if denylist:
    try:
        entries = {entry.lower() for entry in Path(denylist).read_bytes().splitlines() if entry}
    except OSError:
        sys.exit("Binary path guard: cannot read the private denylist")

failed = False
for index, filename in enumerate(sys.argv[1:], start=1):
    try:
        contents = Path(filename).read_bytes()
    except OSError:
        print(f"Binary {index}: cannot read binary", file=sys.stderr)
        failed = True
        continue

    counts = {
        label: sum(1 for _ in pattern.finditer(contents))
        for label, pattern in patterns.items()
    }
    if denylist:
        lowered = contents.lower()
        counts["private denylist"] = sum(lowered.count(entry) for entry in entries)

    total = sum(counts.values())
    details = ", ".join(f"{label}={count}" for label, count in counts.items())
    print(f"Binary {index}: {total} matches ({details})")
    failed |= total > 0

sys.exit(int(failed))
PY
