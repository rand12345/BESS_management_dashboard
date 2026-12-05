#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
python3 - <<'PY'
from collections import defaultdict
from functools import lru_cache
from html import unescape
from pathlib import Path
from subprocess import check_output
from urllib.parse import unquote, urlsplit
import re


# Accept angle-bracket destinations, escaped characters and balanced parentheses
# in the common Markdown link forms, including images and reference definitions.
bare = r"(?:\\.|[^\s()\\]|\((?:\\.|[^()\n\\])*\))+"
destination = rf"(?:<(?P<angle>[^<>\n]+)>|(?P<bare>{bare}))"
inline = re.compile(rf"(?<!\\)\]\(\s*{destination}(?=\s|\))")
reference = re.compile(rf"^ {{0,3}}\[[^\]\n]+\]:[ \t]*(?:\n[ \t]*)?{destination}", re.M)
html_link = re.compile(r'''<\w+\b[^>]*?\s(?:href|src)\s*=\s*(["'])(.*?)\1''', re.I | re.S)
html_anchor = re.compile(r'''<\w+\b[^>]*?\s(?:id|name)\s*=\s*(["'])(.*?)\1''', re.I)
heading = re.compile(r"^ {0,3}#{1,6}\s+(.*?)\s*#*\s*$")
setext = re.compile(r"^ {0,3}(?:=+|-+)\s*$")
fence = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
comment = re.compile(r"<!--.*?-->", re.S)
inline_code = re.compile(r"(?<!`)(`+)(?!`).*?(?<!`)\1(?!`)", re.S)


def blank(match):
    return re.sub(r"[^\n]", " ", match[0])


@lru_cache(maxsize=None)
def markdown(path):
    text = comment.sub(blank, path.read_text(encoding="utf-8"))
    lines = []
    opening = ""
    for line in text.splitlines(keepends=True):
        marker = fence.match(line)
        if opening:
            lines.append("\n")
            if marker and marker[1].startswith(opening) and not marker[2].strip():
                opening = ""
        elif marker:
            opening = marker[1]
            lines.append("\n")
        else:
            lines.append(line)
    return "".join(lines)


@lru_cache(maxsize=None)
def anchors(path):
    text = markdown(path)
    found = {unescape(match[2]) for match in html_anchor.finditer(inline_code.sub(blank, text))}
    counts = defaultdict(int)
    previous = ""
    for line in text.splitlines():
        match = heading.match(line)
        title = match[1] if match else previous if setext.fullmatch(line) else ""
        previous = "" if match else line.strip()
        if not title:
            continue
        title = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", title)
        title = re.sub(r"<[^>]*>", "", title)
        slug = re.sub(r"[^\w -]", "", unescape(title).lower()).replace(" ", "-")
        anchor = slug
        while anchor in found:
            counts[slug] += 1
            anchor = f"{slug}-{counts[slug]}"
        found.add(anchor)
    return found


def problem(source, target):
    url = urlsplit(unescape(re.sub(r"\\(?=[^\w\s])", "", target)))
    if url.scheme or url.netloc or url.path.startswith("/"):
        return None
    path = (source.parent / unquote(url.path)).resolve() if url.path else source.resolve()
    if not path.exists():
        return "missing path"
    fragment = unquote(url.fragment)
    if fragment and path.suffix.lower() == ".md" and fragment not in anchors(path):
        return "missing anchor"
    return None


listing = check_output(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"])
files = {Path(name) for name in listing.decode().split("\0") if name.lower().endswith(".md")}
files = sorted(path for path in files if path.is_file())
failures = 0
for source in files:
    text = inline_code.sub(blank, markdown(source))
    for pattern in (inline, reference, html_link):
        for match in pattern.finditer(text):
            target = match[2] if pattern == html_link else match["angle"] or match["bare"]
            error = problem(source, target)
            if error:
                line = text.count("\n", 0, match.start()) + 1
                print(f"{source}:{line}: {error}: {target}")
                failures += 1

if failures:
    raise SystemExit(1)
print(f"Markdown link check passed ({len(files)} files).")
PY
