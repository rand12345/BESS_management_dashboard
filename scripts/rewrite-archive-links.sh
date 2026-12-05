#!/bin/sh
set -eu

# Run from the staged archive root. The base URL is the GitHub repository URL.
case ${RUNNER_OS:-} in
    Windows) python=python ;;
    *) python=python3 ;;
esac
"$python" - "$(dirname "$0")/.." "$@" <<'PY'
import os
import posixpath
import re
import sys
from pathlib import Path
from urllib.parse import quote, unquote, urlsplit


repo = Path(sys.argv[1]).resolve()
args = sys.argv[2:]
check_only = len(args) == 2 and args[0] == "--check"
if not check_only and len(args) != 3:
    sys.exit("Run from the staged archive root. Usage: rewrite-archive-links.sh "
             "<readme> <original-dir> <base-url> | --check <readme>")

archive = Path.cwd().resolve()
readme = Path(args[1] if check_only else args[0]).resolve()
if not readme.is_relative_to(archive):
    sys.exit("README must be inside the staged archive")

# Keep destination offsets while ignoring comments, fenced blocks and code spans.
ignored = re.compile(
    r"<!--.*?-->|^ {0,3}(`{3,}|~{3,})[^\n]*\n.*?(?:^ {0,3}\1[`~]*[ \t\r]*$|\Z)"
    r"|(?<!`)(`+)(?!`).*?(?<!`)\2(?!`)", re.M | re.S
)
bare = r"(?:\\.|[^\s()\\]|\((?:\\.|[^()\n\\])*\))+"
links = re.compile(
    rf"(?:(?<!\\)\]\(\s*|^ {{0,3}}\[(?!\^)[^\]\n]+\]:[ \t]*(?:\r?\n[ \t]*)?)"
    rf"(?:<(?P<angle>[^<>\n]+)>|(?P<bare>{bare})(?=\s|\)|$))", re.M
)


def relative_links(markdown):
    masked = ignored.sub(lambda match: re.sub(r"[^\r\n]", " ", match[0]), markdown)
    for match in links.finditer(masked):
        start, end = match.span("angle" if match["angle"] else "bare")
        target = markdown[start:end]
        url = urlsplit(re.sub(r"\\(?=[^\w\s])", "", target))
        if url.path and not (url.scheme or url.netloc):
            yield start, end, unquote(url.path)


def staged_path(path):
    resolved = path.resolve()
    if resolved.is_relative_to(archive) and resolved.exists():
        return resolved
    return None


markdown = readme.read_bytes().decode("utf-8")
if not check_only:
    original_dir, base = args[1:]
    tag = quote(os.environ["GITHUB_REF_NAME"], safe="")
    for start, end, path in reversed(list(relative_links(markdown))):
        repo_path = posixpath.normpath(posixpath.join(original_dir, path)).lstrip("/") or "."
        if repo_path == ".." or repo_path.startswith("../"):
            sys.exit(f"{args[0]}: link points outside the repository: {markdown[start:end]}")
        staged = staged_path(archive / repo_path)
        # The top-level archive README is a copy of the packaging guide.
        if repo_path == "README.md" and original_dir != ".":
            staged = None
        if staged is not None and not path.startswith("/") and staged == staged_path(readme.parent / path):
            continue
        if staged is not None:
            destination = Path(os.path.relpath(staged, readme.parent)).as_posix()
            replacement = quote(destination) + ("/" if path.endswith("/") else "")
        else:
            kind = "tree" if (repo / repo_path).is_dir() else "blob"
            replacement = f"{base.rstrip('/')}/{kind}/{tag}/{quote(repo_path)}"
        suffix = re.search(r"[?#].*$", markdown[start:end])
        if suffix:
            replacement += suffix[0]
        markdown = markdown[:start] + replacement + markdown[end:]

for start, end, path in relative_links(markdown):
    if path.startswith("/") or staged_path(readme.parent / path) is None:
        sys.exit(f"{readme.relative_to(archive)}: broken archive link: {markdown[start:end]}")

if not check_only:
    readme.write_bytes(markdown.encode("utf-8"))
PY
