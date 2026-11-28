#!/usr/bin/env python3
"""trunk's post_build hook (Trunk.toml): finishes the page in trunk's staging directory.

1. Moves trunk's inline module loader into a file of its own (loader-<hash>.js, with its
   subresource integrity), so the content security policy needs no 'unsafe-inline' (or
   a hash) for scripts: trunk 0.21 can only inline it. Then checks that no inline script
   or style element is left.
2. Writes the service worker (sw.js, docs/WEB-PHASE-2.md §5) into the staging directory:
   the one in web/ with this build's name (the version and a digest of every file and of
   the worker itself) and its files (each path with its integrity) filled in. Last, so
   it sees the page as shipped.

(The manifest, the icons and the build's meta are step 21's.)

Prints nothing but its kind of failure; never paths or file contents.
"""

import base64
import hashlib
import json
import os
import re
import sys
import tomllib
from pathlib import Path

WEB = Path(__file__).resolve().parent.parent
WORKER = "sw.js"


def fail(kind):
    print(f"post_build: {kind}", file=sys.stderr)
    sys.exit(1)


def sri(data: bytes) -> str:
    return "sha384-" + base64.b64encode(hashlib.sha384(data).digest()).decode()


def move_loader(stage: Path, public_url: str):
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


def worker_files(stage: Path):
    """Every file of the build but the worker: (its path relative to the worker, its
    integrity), sorted by path."""
    files = []
    for file in stage.rglob("*"):
        if not file.is_file():
            continue
        path = file.relative_to(stage).as_posix()
        if path == WORKER:
            continue
        files.append((f"./{path}", sri(file.read_bytes())))
    files.sort()
    if ("./index.html", sri((stage / "index.html").read_bytes())) not in files:
        fail("the page is not among the build's files")
    return files


def build_name(version: str, files, template: str) -> str:
    """The version and a digest of every file and of the worker itself: two builds of one
    version (previews, or a change of sw.js alone) have caches of their own, and any
    change is a new worker."""
    payload = json.dumps({"files": files, "worker": template}).encode()
    digest = hashlib.sha256(payload).hexdigest()[:16]
    return f"{version}-{digest}"


def fill_worker(template: str, build: str, files) -> str:
    """The worker with this build's name and files in place of its two empty values."""
    filled = template
    for marker, value in (
        ('/* build */ ""', json.dumps(build)),
        ("/* files */ []", json.dumps([list(entry) for entry in files], indent=2)),
    ):
        if filled.count(marker) != 1:
            fail("the worker's placeholders not found")
        filled = filled.replace(marker, value)
    return filled


def main():
    stage = Path(os.environ["TRUNK_STAGING_DIR"])
    public_url = os.environ.get("TRUNK_PUBLIC_URL") or "/"
    if not public_url.endswith("/"):
        public_url += "/"
    move_loader(stage, public_url)

    workspace = tomllib.loads((WEB.parent / "Cargo.toml").read_text())
    version = workspace["workspace"]["package"]["version"]
    template = (WEB / WORKER).read_text()
    files = worker_files(stage)
    worker = fill_worker(template, build_name(version, files, template), files)
    (stage / WORKER).write_text(worker)


if __name__ == "__main__":
    main()
