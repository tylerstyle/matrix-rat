#!/usr/bin/env python3
"""trunk's post_build hook (Trunk.toml): finishes the page in trunk's staging directory.

Moves trunk's inline module loader into a file of its own (loader-<hash>.js, with its
subresource integrity), so the content security policy needs no 'unsafe-inline' (or a
hash) for scripts: trunk 0.21 can only inline it. Then checks that no inline script or
style element is left. (The manifest, the icons and the build's meta are step 21's.)

Prints nothing but its kind of failure; never paths or file contents.
"""

import base64
import hashlib
import os
import re
import sys
from pathlib import Path


def fail(kind):
    print(f"post_build: {kind}", file=sys.stderr)
    sys.exit(1)


def sri(data: bytes) -> str:
    return "sha384-" + base64.b64encode(hashlib.sha384(data).digest()).decode()


stage = Path(os.environ["TRUNK_STAGING_DIR"])
public_url = os.environ.get("TRUNK_PUBLIC_URL") or "/"
if not public_url.endswith("/"):
    public_url += "/"

html_file = stage / "index.html"
html = html_file.read_text()

match = re.search(r'<script type="module">(.*?)</script>', html, re.S)
if not match or "TrunkApplicationStarted" not in match.group(1):
    fail("trunk's loader script not found")
code = match.group(1).strip() + "\n"
loader = f"loader-{hashlib.sha256(code.encode()).hexdigest()[:16]}.js"
(stage / loader).write_text(code)
tag = (
    f'<script type="module" src="{public_url}{loader}" '
    f'integrity="{sri(code.encode())}" crossorigin="anonymous"></script>'
)
html = html[: match.start()] + tag + html[match.end() :]
if re.search(r"<script(?![^>]*\ssrc=)[^>]*>", html, re.I):
    fail("an inline script is left")
if re.search(r"<style\b", html, re.I):
    fail("an inline style element is left")
html_file.write_text(html)
