"""The headless check's web server (check/smoke.sh): dist/ as GitHub Pages serves it, and
a few addresses of its own for the checks. On 127.0.0.1 only.

    python3 -I check/serve.py <dist> <port> <other port> [<next dist> [<download dist>]]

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
  still installing for as long as the check wants.
- /download-check/...: the build of the fifth argument (made with the smoke-download
  feature and `--public-url /download-check/`), if there is one.
- On the other port, /other: an answer for any origin (CORS), never cached.
"""

import hashlib
import http.server
import json
import mimetypes
import sys
import threading
from pathlib import Path

root, port, other_port = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
# Empty arguments stand for "none" (check/smoke.sh passes both places).
next_root = (sys.argv[4] if len(sys.argv) > 4 else "") or None
download_root = (sys.argv[5] if len(sys.argv) > 5 else "") or None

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
}

state = {"root": Path(root), "requests": []}
lock = threading.Lock()
# Open while the build's .wasm is answered; /__hold_wasm closes it, so a worker that
# installs the build waits for the file (the network of a real visitor), and
# /__release_wasm opens it again. A request waits at most WASM_WAIT seconds, so a check
# that forgets to release does not hang for ever.
wasm_open = threading.Event()
wasm_open.set()
WASM_WAIT = 20.0


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def log_request(self, code="-", size="-"):
        path = self.path.split("?", 1)[0]
        if path not in ("/__requests", "/__swap", "/__hold_wasm", "/__release_wasm"):
            with lock:
                state["requests"].append(f"{path} {getattr(code, 'value', code)}")

    def answer(self, body, kind, cache="no-store", status=200, etag=None):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", cache)
        if etag:
            self.send_header("ETag", etag)
        self.end_headers()
        self.wfile.write(body)

    def file(self, path, base=None):
        if base is None:
            with lock:
                base = state["root"]
        if path.endswith("/"):
            path += "index.html"
        file = (base / path.lstrip("/")).resolve()
        if not file.is_relative_to(base.resolve()) or not file.is_file():
            return self.answer(b"not found", "text/plain", status=404)
        if file.suffix == ".wasm":
            wasm_open.wait(WASM_WAIT)
        body = file.read_bytes()
        etag = f'"{hashlib.sha256(body).hexdigest()[:20]}"'
        if self.headers.get("If-None-Match") == etag:
            return self.answer(b"", TYPES.get(file.suffix, "application/octet-stream"),
                               "max-age=600", 304, etag)
        kind = TYPES.get(file.suffix) or mimetypes.guess_type(file.name)[0] or "application/octet-stream"
        return self.answer(body, kind, "max-age=600", 200, etag)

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
        if download_root and (path == "/download-check" or path.startswith("/download-check/")):
            # A build with the test hook, made for this prefix (`--public-url
            # /download-check/`), next to the release build, which stays free of it.
            return self.file(path[len("/download-check"):] or "/", Path(download_root))
        if path == "/frame-check":
            return self.answer(FRAME, "text/html; charset=utf-8")
        if path == "/passthrough-check":
            return self.answer(PASSTHROUGH, "text/html; charset=utf-8")
        if path.startswith("/_matrix/"):
            return self.answer(b'{"versions":["v1.11"]}', "application/json")
        return self.file(path)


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
