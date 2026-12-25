"""The headless check's web server (check/smoke.sh): dist/ as GitHub Pages serves it, and
a few addresses of its own for the checks. On 127.0.0.1 only.

    python3 -I check/serve.py <dist> <port> <other port> [<next dist>]

- The build's files: wasm as application/wasm, each with the 10 minutes of caching
  GitHub Pages gives (`Cache-Control: max-age=600`) and an ETag of its content, which a
  conditional request is answered by (304), as there. Never by the file's time: the
  build machine's copy step touches every file.
- /frame-check: a page of the same origin, without the page's content security policy,
  that puts the demo into a frame.
- /passthrough-check: a page of the same origin, inside the service worker's scope but
  not one of its files, without the content security policy, so it can fetch from the
  other port (another origin).
- /_matrix/...: stands in for the homeserver behind `trunk serve`'s proxy: a small JSON
  answer, never cached.
- /__requests (for the check itself, not the page): the paths asked for since the last
  call, each with its answer's status ("/sw.js 200"), as JSON. /__swap: from now on the
  next build (another version) is served at the same address. /__hold_wasm: the build's
  .wasm is not answered until /__release_wasm (at most 20 seconds), so a new worker is
  still installing for as long as the check wants. /__live_headers: from now on the files
  as the live host sends them: its caching without an ETag, and its security headers
  (frame-ancestors, which the page's meta element cannot say, nosniff, the referrer
  policy). /__encode/br and /__encode/gzip: those files compressed, for a browser that
  takes it. /__default_headers ends both.
- On the other port, /other: an answer for any origin (CORS), never cached.
"""

import email.utils
import gzip
import hashlib
import http.client
import http.server
import json
import mimetypes
import os
import subprocess
import sys
import threading
import urllib.parse
from pathlib import Path

root, port, other_port = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
# Empty argument stands for "none" (check/smoke.sh always passes the slot).
next_root = (sys.argv[4] if len(sys.argv) > 4 else "") or None


def parse_matrix_proxy(raw):
    raw = (raw or "").strip()
    if not raw:
        return None
    parsed = urllib.parse.urlsplit(raw)
    if parsed.scheme != "http" or parsed.hostname not in ("127.0.0.1", "localhost"):
        raise ValueError(f"SMOKE_MATRIX_PROXY must be http on loopback, got {raw!r}")
    return (parsed.hostname, parsed.port or 80)


# Optional loopback upstream (set by check/crash-panic.sh from SMOKE_SESSION_URL) so the
# test-crash-hook dist-crash/ page can talk to the dev homeserver on its own origin under
# `connect-src 'self'` without a second `trunk serve` build.
matrix_proxy = parse_matrix_proxy(os.environ.get("SMOKE_MATRIX_PROXY"))

ICON = b'<link rel="icon" href="data:,">'
FRAME = (
    b"<!doctype html>" + ICON +
    b'<iframe id="framed" src="/?demo" width="600" height="300"></iframe>'
)
PASSTHROUGH = b"<!doctype html>" + ICON + b"<p>passthrough</p>"
TYPES = {
    ".html": "text/html; charset=utf-8",
    ".js": "text/javascript",
    ".css": "text/css",
    ".wasm": "application/wasm",
    ".woff2": "font/woff2",
    ".webmanifest": "application/manifest+json",
    ".png": "image/png",
    ".packdump": "application/octet-stream",
}

state = {
    "root": Path(root),
    "requests": [],
    # False: GitHub Pages style (max-age=600 + ETag).
    # True: live Caddy style (no ETag; immutable 1y on hashed/font/icon assets, no-cache on entry files).
    "live_headers": False,
    # Paths whose very next GET returns corrupted bytes with max-age=600 (no ETag) to test
    # sw.js's one-shot cache:"reload" retry on SRI failure.
    "corrupt_once": set(),
    # "br" or "gzip": with the live headers, the files are sent compressed.
    "encoding": None,
}
# What the live host adds to every file of the app.
LIVE_HEADERS = {
    "Content-Security-Policy": (
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; "
        "connect-src 'self' https:; img-src 'self' data: blob:; media-src blob:; "
        "style-src 'self'; font-src 'self'; manifest-src 'self'; base-uri 'self'; "
        "form-action 'none'; object-src 'none'; frame-ancestors 'none'"
    ),
    "Referrer-Policy": "no-referrer",
    "X-Content-Type-Options": "nosniff",
    "X-Robots-Tag": "noindex",
    "Accept-Ranges": "bytes",
    "Vary": "Accept-Encoding",
}
MUTABLE_PATHS = {"/", "/index.html", "/manifest.webmanifest", "/sw.js"}
lock = threading.Lock()
# Open while the build's .wasm is answered; /__hold_wasm closes it, so a worker that
# installs the build waits for the file (the network of a real visitor), and
# /__release_wasm opens it again. A request waits at most WASM_WAIT seconds, so a check
# that forgets to release does not hang for ever.
wasm_open = threading.Event()
wasm_open.set()
WASM_WAIT = 20.0
# Pictures and woff2 are compressed already; the live host has no copies of them either.
COMPRESSED_ALREADY = {".png", ".woff2"}
compressed = {}
compress_lock = threading.Lock()


def compress(body, encoding):
    """`body` in this encoding, made once for each content: fast rather than small."""
    key = (hashlib.sha256(body).digest(), encoding)
    with compress_lock:
        if key not in compressed:
            compressed[key] = (
                gzip.compress(body, 1)
                if encoding == "gzip"
                else subprocess.run(
                    ["brotli", "-q", "3", "-c"], input=body, capture_output=True, check=True
                ).stdout
            )
        return compressed[key]


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def log_request(self, code="-", size="-"):
        path = self.path.split("?", 1)[0]
        if path not in (
            "/__requests",
            "/__swap",
            "/__hold_wasm",
            "/__release_wasm",
            "/__live_headers",
            "/__default_headers",
        ) and not path.startswith(("/__corrupt_once/", "/__encode/")):
            with lock:
                state["requests"].append(f"{path} {getattr(code, 'value', code)}")

    def answer(self, body, kind, cache="no-store", status=200, etag=None, more=None):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", cache)
        if etag:
            self.send_header("ETag", etag)
        for name, value in (more or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def file(self, path, base=None):
        with lock:
            if base is None:
                base = state["root"]
            live_headers = state["live_headers"]
            encoding = state["encoding"]
            corrupt = path in state["corrupt_once"]
            if corrupt:
                state["corrupt_once"].discard(path)
        req_path = path
        if path.endswith("/"):
            path += "index.html"
        file = (base / path.lstrip("/")).resolve()
        if not file.is_relative_to(base.resolve()) or not file.is_file():
            return self.answer(b"not found", "text/plain", status=404)
        if file.suffix == ".wasm":
            wasm_open.wait(WASM_WAIT)
        kind = TYPES.get(file.suffix) or mimetypes.guess_type(file.name)[0] or "application/octet-stream"
        if corrupt:
            return self.answer(b"corrupted-cache-entry", kind, "max-age=600", 200, None)
        body = file.read_bytes()
        if live_headers:
            cache = (
                "no-cache"
                if req_path in MUTABLE_PATHS or path in MUTABLE_PATHS
                else "public, max-age=31536000, immutable"
            )
            more = dict(LIVE_HEADERS)
            takes = [e.split(";")[0].strip() for e in self.headers.get("Accept-Encoding", "").split(",")]
            if encoding in takes and file.suffix not in COMPRESSED_ALREADY:
                body = compress(body, encoding)
                more["Content-Encoding"] = encoding
            return self.answer(body, kind, cache, 200, None, more)
        etag = f'"{hashlib.sha256(body).hexdigest()[:20]}"'
        if self.headers.get("If-None-Match") == etag:
            return self.answer(b"", TYPES.get(file.suffix, "application/octet-stream"),
                               "max-age=600", 304, etag)
        changed = email.utils.formatdate(file.stat().st_mtime, usegmt=True)
        return self.answer(body, kind, "max-age=600", 200, etag, {"Last-Modified": changed})

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/__requests":
            with lock:
                asked, state["requests"] = state["requests"], []
            return self.answer(json.dumps(asked).encode(), "application/json")
        if path == "/__swap":
            with lock:
                state["root"] = Path(next_root) if next_root else state["root"]
            return self.answer(b"{}", "application/json")
        if path == "/__hold_wasm":
            wasm_open.clear()
            return self.answer(b"{}", "application/json")
        if path == "/__release_wasm":
            wasm_open.set()
            return self.answer(b"{}", "application/json")
        if path == "/__live_headers":
            with lock:
                state["live_headers"] = True
            return self.answer(b"{}", "application/json")
        if path == "/__default_headers":
            with lock:
                state["live_headers"] = False
                state["encoding"] = None
                state["corrupt_once"].clear()
            return self.answer(b"{}", "application/json")
        if path in ("/__encode/br", "/__encode/gzip"):
            with lock:
                state["encoding"] = path.rsplit("/", 1)[1]
            return self.answer(b"{}", "application/json")
        if path.startswith("/__corrupt_once/"):
            target = "/" + path[len("/__corrupt_once/"):].lstrip("/")
            with lock:
                state["corrupt_once"].add(target)
            return self.answer(b"{}", "application/json")
        if path == "/frame-check":
            return self.answer(FRAME, "text/html; charset=utf-8")
        if path == "/passthrough-check":
            return self.answer(PASSTHROUGH, "text/html; charset=utf-8")
        if path.startswith("/_matrix/"):
            if matrix_proxy is not None:
                return self.proxy_matrix("GET")
            return self.answer(b'{"versions":["v1.11"]}', "application/json")
        return self.file(path)

    def do_POST(self):
        return self.proxy_matrix("POST")

    def do_PUT(self):
        return self.proxy_matrix("PUT")

    def do_DELETE(self):
        return self.proxy_matrix("DELETE")

    def do_OPTIONS(self):
        return self.proxy_matrix("OPTIONS")

    def proxy_matrix(self, method):
        path = self.path.split("?", 1)[0]
        if matrix_proxy is None or not path.startswith("/_matrix/"):
            return self.answer(b"method not allowed", "text/plain", status=405)
        try:
            length = max(0, int(self.headers.get("Content-Length") or "0"))
        except ValueError:
            return self.answer(b"bad request", "text/plain", status=400)
        body = self.rfile.read(length) if length > 0 else None
        fwd_headers = {}
        for name in ("Authorization", "Content-Type", "Accept", "User-Agent"):
            val = self.headers.get(name)
            if val is not None:
                fwd_headers[name] = val
        conn = http.client.HTTPConnection(matrix_proxy[0], matrix_proxy[1], timeout=60)
        try:
            conn.request(method, self.path, body=body, headers=fwd_headers)
            resp = conn.getresponse()
            resp_body = resp.read()
        except OSError:
            return self.answer(b"bad gateway", "text/plain", status=502)
        finally:
            conn.close()
        try:
            self.send_response(resp.status)
            for name in ("Content-Type", "Cache-Control", "Retry-After"):
                val = resp.getheader(name)
                if val is not None:
                    self.send_header(name, val)
            self.send_header("Content-Length", str(len(resp_body)))
            self.end_headers()
            self.wfile.write(resp_body)
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass


class Other(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        with lock:
            state["requests"].append(f"other:{self.path.split('?', 1)[0]} 200")
        body = b"from the other origin"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()
        self.wfile.write(body)


other = http.server.ThreadingHTTPServer(("127.0.0.1", other_port), Other)
threading.Thread(target=other.serve_forever, daemon=True).start()
http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
