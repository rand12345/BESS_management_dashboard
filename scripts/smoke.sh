#!/usr/bin/env bash
set -euo pipefail

if [[ $# == 2 && $1 == --url && $2 == http://* ]]; then
    origin=${2%/}
    binary=
elif [[ $# == 1 && -x "$1" ]]; then
    binary=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
    origin=
else
    echo "Usage: bash scripts/smoke.sh <bess-dashboard-binary> | --url http://host:port" >&2
    exit 2
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/bess-smoke.XXXXXXXX")
pid=
cleanup() {
    local status=$?
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    if ((status != 0)) && [[ -f "$work/server.log" ]]; then
        cat "$work/server.log" >&2
    fi
    rm -rf "$work"
}
trap cleanup EXIT
if [[ -n "$binary" ]]; then
    mkdir "$work/cwd"
    (
        cd "$work/cwd"
        unset BESS_CONFIG BESS_BIND BESS_SHADOW BESS_STATIC_DIR
        export BESS_CONFIG_DIR="$work/cwd" BESS_DATA_DIR="$work/data" RUST_LOG=info
        exec "$binary" --bind 127.0.0.1:0
    ) >"$work/server.log" 2>&1 &
    pid=$!
    for ((i=0; i<100; i++)); do
        address=$(sed -n 's/.*Dashboard listening address=\(127\.0\.0\.1:[0-9][0-9]*\).*/\1/p' "$work/server.log")
        if [[ -n "$address" ]]; then
            origin="http://$address"
            break
        fi
        kill -0 "$pid" 2>/dev/null
        sleep 0.1
    done
    [[ -n "$origin" ]]
    grep -q 'DEMO MODE' "$work/server.log"
    "$binary" --bind "$address" healthcheck
fi
curl -fsS --max-time 5 --retry 10 --retry-delay 1 --retry-all-errors "$origin/api/health" >"$work/health.json"
curl -fsS --max-time 5 "$origin/api/instance" >"$work/instance.json"
curl -fsS --max-time 5 -D "$work/index.headers" "$origin/" >"$work/index.html"
curl -fsS --max-time 5 "$origin/site/demo/history" >"$work/fallback.html"
cmp "$work/index.html" "$work/fallback.html"
[[ $(curl -sS --max-time 5 -o /dev/null -w '%{http_code}' "$origin/api/missing") == 404 ]]
[[ $(curl -sS --max-time 5 -o /dev/null -w '%{http_code}' "$origin/assets/missing.js") == 404 ]]
[[ $(curl -sS --max-time 5 -o /dev/null -w '%{http_code}' -X POST "$origin/api/plants") == 403 ]]

asset=$(python3 - "$work" "$pid" <<'PY'
import json
import pathlib
import re
import sys

work = pathlib.Path(sys.argv[1])
assert json.loads((work / "health.json").read_text()) == {"status": "ok"}
instance = json.loads((work / "instance.json").read_text())
assert instance["demo"] is True and instance["auth_mode"] == "open"
assert type(instance["open_access_warning"]) is bool
assert not sys.argv[2] or instance["open_access_warning"] is False
headers = (work / "index.headers").read_text().lower()
assert "content-type: text/html" in headers and "cache-control: no-cache" in headers
page = (work / "index.html").read_text()
assert re.search(r'<div id="root"', page), "SPA entry point missing"
asset = re.search(r'src="(/assets/[^"]+-[\w-]{8}\.js)"', page)
assert asset, "hashed JavaScript asset missing"
print(asset[1])
PY
)
curl -fsS --max-time 5 -D "$work/asset.headers" -o /dev/null "$origin$asset"
etag=$(python3 - "$work/asset.headers" <<'PY'
import email
import pathlib
import sys

headers = email.message_from_string(pathlib.Path(sys.argv[1]).read_text().split("\n", 1)[1])
assert headers.get_content_type() in ("text/javascript", "application/javascript")
assert "immutable" in headers["Cache-Control"]
assert headers["ETag"].startswith('"')
print(headers["ETag"])
PY
)
[[ $(curl -sS --max-time 5 -o /dev/null -w '%{http_code}' -H "If-None-Match: $etag" "$origin$asset") == 304 ]]
echo "Demo, health, SPA fallback, asset MIME type, caching and ETag verified"

python3 - "$origin" "$work/data/history.db" "$pid" <<'PY'
import base64
import hashlib
import json
import os
import signal
import socket
import sqlite3
import struct
import sys
import time
from urllib.parse import urlencode, urlsplit
from urllib.request import urlopen

origin, db_path, pid = sys.argv[1:]
url = urlsplit(origin)
assert url.scheme == "http" and not (url.path or url.query or url.fragment)
with socket.create_connection((url.hostname, url.port or 80), timeout=5) as sock, sock.makefile("rb") as incoming:
    key = base64.b64encode(os.urandom(16)).decode()
    sock.sendall(
        f"GET /ws HTTP/1.1\r\nHost: {url.netloc}\r\nConnection: Upgrade\r\n"
        f"Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n"
        .encode()
    )
    assert b" 101 " in incoming.readline(), "WebSocket upgrade failed"
    headers = {}
    while (line := incoming.readline()) != b"\r\n":
        name, value = line.split(b":", 1)
        headers[name.lower()] = value.strip()
    expected = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest())
    assert headers[b"sec-websocket-accept"] == expected

    def frame():
        first, size = incoming.read(2)
        assert not size & 0x80, "server frames must be unmasked"
        if size == 126:
            size = struct.unpack(">H", incoming.read(2))[0]
        elif size == 127:
            size = struct.unpack(">Q", incoming.read(8))[0]
        return first & 0x0F, incoming.read(size)

    def message():
        opcode, payload = frame()
        assert opcode == 1, "expected a text frame"
        return json.loads(payload)

    hello = message()
    assert hello["type"] == "hello" and any(site["id"] == "demo" for site in hello["sites"])
    sample = message()
    assert sample["type"] == "snapshot" and sample["site"] == "demo" and sample["online"]
    assert sample["telemetry"]["pv_power_w"] > 0
    print("WebSocket received simulated telemetry")

    deadline = time.monotonic() + 11
    if not pid:
        query = urlencode({"site": "demo", "fields": "pv_power_w", "window_s": 1})
        while time.monotonic() < deadline:
            with urlopen(f"{origin}/api/history?{query}", timeout=5) as response:
                points = json.load(response)
            if points:
                break
            time.sleep(0.25)
        else:
            raise AssertionError("Demo history is empty")
        print("Persisted demo history is available through the API")
        sys.exit(0)

    count = 0
    with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True) as db:
        assert db.execute("PRAGMA journal_mode").fetchone()[0] == "wal"
        while time.monotonic() < deadline:
            count = db.execute("SELECT count(*) FROM telemetry WHERE site='demo'").fetchone()[0]
            if count >= 9:
                break
            time.sleep(0.25)
    assert count >= 9, f"only {count} history rows persisted"
    print(f"SQLite persisted {count} telemetry rows")

    started = time.monotonic()
    os.kill(int(pid), signal.SIGTERM)
    sock.settimeout(9.8)
    while True:
        opcode, _ = frame()
        if opcode == 8:
            break
    while time.monotonic() - started < 10:
        try:
            os.kill(int(pid), 0)
        except ProcessLookupError:
            break
        time.sleep(0.05)
    else:
        raise AssertionError("Server did not exit within 10 seconds of SIGTERM")
    print(f"SIGTERM completed in {time.monotonic() - started:.2f} s")
PY

if [[ -n "$pid" ]]; then
    wait "$pid"
    pid=
    echo "SIGTERM closed the live WebSocket and exited with status 0"
fi
