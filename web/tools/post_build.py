#!/usr/bin/env python3
"""trunk's post_build hook (Trunk.toml): finishes the page in trunk's staging directory.

1. Moves trunk's inline module loader into a file of its own (loader-<hash>.js, with its
   subresource integrity) wrapped with web/time_zone.js, web/db_gate.js and
   web/crash_overlay.js, so the content security policy needs no 'unsafe-inline' (or a hash)
   for scripts: trunk 0.21 can only inline it. Puts web/early.js, the one script that runs
   before the first paint, into the page's head (early-<hash>.js, the same way). Checks that
   no inline script or style element is left.
2. Writes the workspace version and commit into <meta name="build">, UTC build time into
   <meta name="build-time">, and for preview builds (MATRIX_RAT_PREVIEW) the short commit
   into <meta name="preview"> so the top bar shows "matrix-rat <version> · preview <sha>".
3. Verifies that the committed home-screen icons (web/assets/icons/, copied by trunk) are
   present and valid PNGs in the staging directory.
4. Writes manifest.webmanifest for the public URL (/ locally, /matrix-rat/ on Pages).
5. Writes the service worker (sw.js, docs/developers/WEB-PHASE-2.md §5) into the staging directory:
   the one in web/ with this build's name (the version and a digest of every file and of
   the worker itself), its files (each path with its integrity) and the page's preload of
   the wasm, which the worker leaves out of the page it keeps, filled in. Last, so it sees
   the finished page, icons and manifest as shipped.

Prints nothing but its kind of failure; never host paths or file contents.
"""

from __future__ import annotations

import base64
import datetime
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

WORKER = "sw.js"
EARLY = "early.js"
ENCODE_WORKER = "encode_worker.js"
DB_GATE = "db_gate.js"
TIME_ZONE = "time_zone.js"
CRASH_OVERLAY = "crash_overlay.js"
REPO_ROOT = Path(__file__).resolve().parent.parent.parent
SYNTAXES_RE = re.compile(r"^syntaxes-[0-9a-f]{16}\.packdump$")
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
COMMIT_RE = re.compile(r"^[0-9a-f]{7,40}(\+dirty)?$")
REQUIRED_ICONS = (
    "icons/icon-192.png",
    "icons/icon-512.png",
    "icons/icon-maskable-512.png",
    "icons/apple-touch-icon.png",
    # The notification badge (web/src/notify.rs BADGE_PATH): white on transparent.
    "icons/badge-96.png",
)
# Paths whose uncommitted edits mark a local build "+dirty".
BUILD_INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "engine",
    "web",
    "themes",
    "contrib",
)


class PostBuildError(Exception):
    """Error carrying only a safe failure kind (no host paths or file contents)."""


def sri(data: bytes) -> str:
    return "sha384-" + base64.b64encode(hashlib.sha384(data).digest()).decode("ascii")


def normalize_public_url(raw: str | None) -> str:
    url = (raw or "/").strip()
    if not url:
        url = "/"
    if not url.startswith("/"):
        url = "/" + url
    if not url.endswith("/"):
        url += "/"
    return url


def workspace_version(repo_root: Path) -> str:
    try:
        data = tomllib.loads((repo_root / "Cargo.toml").read_text(encoding="utf-8"))
        version = data["workspace"]["package"]["version"]
    except (OSError, KeyError, tomllib.TOMLDecodeError) as exc:
        raise PostBuildError("workspace version could not be read") from exc
    if not isinstance(version, str) or not re.fullmatch(r"[0-9A-Za-z.+-]+", version):
        raise PostBuildError("workspace version has unexpected format")
    return version


def resolve_commit(repo_root: Path, env: dict[str, str]) -> str:
    explicit = env.get("MATRIX_RAT_BUILD_COMMIT", "").strip()
    if explicit:
        if not COMMIT_RE.fullmatch(explicit):
            raise PostBuildError("MATRIX_RAT_BUILD_COMMIT has invalid format")
        return explicit

    def git(*args: str) -> str:
        result = subprocess.run(
            ["git", "-C", str(repo_root), *args],
            capture_output=True,
            text=True,
            check=False,
        )
        return result.stdout.strip() if result.returncode == 0 else ""

    rev = git("rev-parse", "--short=7", "HEAD")
    if not rev or not COMMIT_RE.fullmatch(rev):
        return "unknown"
    if git("status", "--porcelain", "--", *BUILD_INPUTS):
        rev += "+dirty"
    return rev


def resolve_preview(commit: str, env: dict[str, str]) -> str:
    raw = env.get("MATRIX_RAT_PREVIEW", "").strip()
    if not raw:
        return ""
    if raw.lower() in ("1", "true"):
        if commit == "unknown":
            raise PostBuildError("preview requested without a git commit")
        return commit
    if not COMMIT_RE.fullmatch(raw):
        raise PostBuildError("MATRIX_RAT_PREVIEW has invalid format")
    return raw


BUILD_TIME_RE = re.compile(r"^20\d{2}-\d{2}-\d{2}T\d{2}:\d{2}Z$")


def resolve_build_time(env: dict[str, str]) -> str:
    # Do not read SOURCE_DATE_EPOCH: nix-shell sets it to 315532800 (1980-01-01T00:00Z).
    explicit = env.get("MATRIX_RAT_BUILD_TIME", "").strip()
    if explicit:
        if not BUILD_TIME_RE.fullmatch(explicit):
            raise PostBuildError("MATRIX_RAT_BUILD_TIME has invalid format")
        return explicit
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%MZ")


def replace_meta_placeholder(html: str, name: str, value: str) -> str:
    pattern = re.compile(rf'<meta\s+name="{re.escape(name)}"\s+content=""\s*/?>')
    matches = list(pattern.finditer(html))
    if len(matches) != 1:
        raise PostBuildError(f'meta placeholder "{name}" missing or duplicated')
    replacement = f'<meta name="{name}" content="{value}" />'
    m = matches[0]
    return html[: m.start()] + replacement + html[m.end() :]


def build_manifest(public_url: str) -> dict[str, object]:
    return {
        "id": public_url,
        "name": "matrix-rat",
        "short_name": "matrix-rat",
        "description": "A mouse-friendly, themeable Matrix client in the browser.",
        "start_url": public_url,
        "scope": public_url,
        "display": "standalone",
        # A static manifest cannot follow dynamic light/dark theme switches; rat-dark is
        # the default theme (index.html's media-scoped theme-color metas adapt live chrome).
        "background_color": "#16161d",
        "theme_color": "#1f1f28",
        "icons": [
            {
                "src": "icons/icon-192.png",
                "sizes": "192x192",
                "type": "image/png",
                "purpose": "any",
            },
            {
                "src": "icons/icon-512.png",
                "sizes": "512x512",
                "type": "image/png",
                "purpose": "any",
            },
            {
                "src": "icons/icon-maskable-512.png",
                "sizes": "512x512",
                "type": "image/png",
                "purpose": "maskable",
            },
        ],
    }


def resolve_syntaxes_packdump(repo_root: Path, env: dict[str, str]) -> bytes:
    """Reads the grammars of the vendored `syntect` (engine/vendor/syntect), the ones the terminal app has built in."""
    override = env.get("MATRIX_RAT_SYNTAXES_PACKDUMP", "").strip()
    if override:
        try:
            data = Path(override).read_bytes()
        except OSError as exc:
            raise PostBuildError("configured syntaxes packdump could not be read") from exc
        if not data:
            raise PostBuildError("configured syntaxes packdump is empty")
        return data

    pack = repo_root / "engine" / "vendor" / "syntect" / "assets" / "default_newlines.packdump"
    try:
        data = pack.read_bytes()
    except OSError as exc:
        raise PostBuildError("syntect default_newlines.packdump could not be read") from exc
    if not data:
        raise PostBuildError("syntect default_newlines.packdump is empty")
    return data


def worker_files(stage: Path) -> list[tuple[str, str]]:
    """Every runtime file precached during install (excludes sw.js, on-demand syntax packs,
    and precompressed sidecars): `(path, integrity)`, sorted by path."""
    files: list[tuple[str, str]] = []
    for file in stage.rglob("*"):
        if not file.is_file():
            continue
        path = file.relative_to(stage).as_posix()
        if path == WORKER or path.endswith((".br", ".zst")) or SYNTAXES_RE.fullmatch(path):
            continue
        files.append((f"./{path}", sri(file.read_bytes())))
    files.sort()
    if ("./index.html", sri((stage / "index.html").read_bytes())) not in files:
        raise PostBuildError("the page is not among the build's files")
    return files


def on_demand_files(stage: Path) -> list[tuple[str, str]]:
    """On-demand build assets cached on first fetch (never during install), sorted by path."""
    entries: list[tuple[str, str]] = []
    for file in stage.rglob("*"):
        if not file.is_file():
            continue
        path = file.relative_to(stage).as_posix()
        if SYNTAXES_RE.fullmatch(path):
            entries.append((f"./{path}", sri(file.read_bytes())))
    entries.sort()
    return entries


def build_name(
    version: str,
    files: list[tuple[str, str]],
    on_demand: list[tuple[str, str]],
    template: str,
) -> str:
    """The version and a digest of every file, on-demand asset, and the worker itself: two
    builds of one version (previews, or a change of sw.js alone) have caches of their own,
    and any change is a new worker."""
    payload = json.dumps({"files": files, "on_demand": on_demand, "worker": template}).encode(
        "utf-8"
    )
    digest = hashlib.sha256(payload).hexdigest()[:16]
    return f"{version}-{digest}"


def wasm_preload_tag(html: str) -> str:
    """The page's one preload of the wasm (`rel="preload"`, `as="fetch"`), exactly as trunk
    wrote it. The preloads of the fonts and the `modulepreload` are other tags."""
    tags = [
        tag
        for tag in re.findall(r"<link\b[^>]*>", html)
        if re.search(r'\srel="preload"', tag) and re.search(r'\sas="fetch"', tag)
    ]
    if len(tags) != 1 or not re.search(r'\shref="[^"]*_bg\.wasm"', tags[0]):
        raise PostBuildError("expected exactly one preload of the wasm in the page")
    return tags[0]


def fill_worker(
    template: str,
    build: str,
    files: list[tuple[str, str]],
    on_demand: list[tuple[str, str]],
    wasm_preload: str,
) -> str:
    """The worker with this build's name, install files, on-demand assets, and the page's
    preload of the wasm filled in."""
    filled = template
    for marker, value in (
        ('/* build */ ""', json.dumps(build)),
        ("/* files */ []", json.dumps([list(entry) for entry in files], indent=2)),
        ("/* on_demand */ []", json.dumps([list(entry) for entry in on_demand], indent=2)),
        ('/* wasm_preload */ ""', json.dumps(wasm_preload)),
    ):
        if filled.count(marker) != 1:
            raise PostBuildError("the worker's placeholders not found")
        filled = filled.replace(marker, value)
    return filled


LOADER_STOPPED_MSG = "matrix-rat stopped."
LOADER_OLD_BROWSER_MSG = (
    "This browser is too old for matrix-rat "
    "(Safari 16.4, Chrome 91, or Firefox 89 or later)."
)
LOADER_GENERIC_ERROR_MSG = "matrix-rat could not start. Reload the page to try again."
# Said by a stopped page whose login ended in another tab: it loaded itself again, so that
# nothing of the chat is left in its memory, and starts nothing.
LOGGED_OUT_ELSEWHERE_MSG = (
    "matrix-rat was logged out in another tab or window; this page stopped. "
    "Reload to use it here."
)
# `RELOAD_TO_CONTINUE` in `web/src/page.rs`: said by a page that was refused a write while it was
# frozen, and that does not load again by itself any more.
RELOAD_TO_CONTINUE_MSG = (
    "The browser put this page to sleep in the middle of its work. Reload to continue."
)
# In `sessionStorage` (this tab's own) from that reload to the start it leads to.
LOGGED_OUT_ELSEWHERE_STORAGE_KEY = "mr.logged_out_elsewhere"
# The open room's ID, this tab's own too (`OPEN_ROOM_KEY` in `web/src/shell.rs`).
OPEN_ROOM_STORAGE_KEY = "mr.open_room"
# In `sessionStorage` too: when this tab loaded itself again after a write refused by the gate
# (seconds, as `mr.crash_loop`), so that it does not do so again and again.
LOAD_AGAIN_STORAGE_KEY = "mr.load_again"
LOAD_AGAIN_WINDOW_SECS = 30
LOAD_AGAIN_MAX = 2
# In `sessionStorage` too: when "Reload" was tapped on a page that another tab took the session
# from (milliseconds). The start it leads to takes the session back without asking.
TAKE_BACK_STORAGE_KEY = "mr.take_back"
TAKE_BACK_WINDOW_MS = 10_000
# In `localStorage`: which tab has the session, where the browser has no Web Locks
# (`PEER_STORAGE_OWNER` in `web/src/tab_lock.rs`).
PEER_OWNER_STORAGE_KEY = "mr.tab_owner"
CRASH_NOTE_STORAGE_KEY = "mr.crash_note"
CRASH_LOOP_STORAGE_KEY = "mr.crash_loop"
RESET_EVENT_CACHE_STORAGE_KEY = "mr.reset_event_cache"
CRASH_LOOP_WINDOW_SECS = 60
CRASH_LOOP_MAX_ENTRIES = 4
CRASH_NOTE_HEADER = "matrix-rat crash note"
CRASH_NOTE_SAVED_HINT = (
    "Saved locally in this browser only — nothing is sent automatically. "
    "If the browser or OS closes the tab for memory, no note can be saved."
)
CRASH_NOTE_UNSAVED_HINT = (
    "Not saved locally in this browser — copy it now if you want to keep it. "
    "Nothing is sent automatically."
)
# "Copy unsent draft": the button's words (as in index.html and web/src/unsent.rs),
# what it says once copied, and what it says when the browser refuses the copy.
DRAFT_COPY_LABEL = "Copy unsent draft"
DRAFT_COPY_DONE = "Copied"
DRAFT_COPY_FAILED = "Couldn't copy; select the text and copy it by hand"
CRASH_NOTE_VALID_PARTS = (
    "ui",
    "worker",
    "serve",
    "mcp",
    "push-gateway",
    "cli",
    "doctor",
    "web-shell",
    "web-worker",
    "js-trap",
)
CRASH_NOTE_TRAP_KINDS = (
    "wasm-oom-or-trap",
    "stack-overflow",
    "module-load-failed",
    "js-error",
    "unhandled-rejection",
)
CRASH_STOPPED_MESSAGES = (
    LOADER_STOPPED_MSG,
    LOADER_OLD_BROWSER_MSG,
    LOADER_GENERIC_ERROR_MSG,
    LOGGED_OUT_ELSEWHERE_MSG,
    RELOAD_TO_CONTINUE_MSG,
)

CRASH_OVERLAY_PLACEHOLDERS: tuple[tuple[str, str], ...] = (
    ('/* crash_note_key */ ""', json.dumps(CRASH_NOTE_STORAGE_KEY)),
    ('/* crash_loop_key */ ""', json.dumps(CRASH_LOOP_STORAGE_KEY)),
    ('/* reset_event_cache_key */ ""', json.dumps(RESET_EVENT_CACHE_STORAGE_KEY)),
    ("/* crash_loop_window_secs */ 0", str(CRASH_LOOP_WINDOW_SECS)),
    ("/* crash_loop_max_entries */ 0", str(CRASH_LOOP_MAX_ENTRIES)),
    ('/* crash_note_header */ ""', json.dumps(CRASH_NOTE_HEADER)),
    ('/* crash_note_saved_hint */ ""', json.dumps(CRASH_NOTE_SAVED_HINT)),
    ('/* crash_note_unsaved_hint */ ""', json.dumps(CRASH_NOTE_UNSAVED_HINT)),
    ('/* loader_stopped_msg */ ""', json.dumps(LOADER_STOPPED_MSG)),
    ('/* loader_old_browser_msg */ ""', json.dumps(LOADER_OLD_BROWSER_MSG)),
    ('/* loader_generic_error_msg */ ""', json.dumps(LOADER_GENERIC_ERROR_MSG)),
    ('/* logged_out_elsewhere_msg */ ""', json.dumps(LOGGED_OUT_ELSEWHERE_MSG)),
    ('/* reload_to_continue_msg */ ""', json.dumps(RELOAD_TO_CONTINUE_MSG)),
    ('/* logged_out_elsewhere_key */ ""', json.dumps(LOGGED_OUT_ELSEWHERE_STORAGE_KEY)),
    ('/* open_room_key */ ""', json.dumps(OPEN_ROOM_STORAGE_KEY)),
    ('/* load_again_key */ ""', json.dumps(LOAD_AGAIN_STORAGE_KEY)),
    ('/* take_back_key */ ""', json.dumps(TAKE_BACK_STORAGE_KEY)),
    ("/* take_back_window_ms */ 0", str(TAKE_BACK_WINDOW_MS)),
    ('/* peer_owner_key */ ""', json.dumps(PEER_OWNER_STORAGE_KEY)),
    ("/* load_again_window_secs */ 0", str(LOAD_AGAIN_WINDOW_SECS)),
    ("/* load_again_max */ 0", str(LOAD_AGAIN_MAX)),
    ('/* draft_copy_label */ ""', json.dumps(DRAFT_COPY_LABEL)),
    ('/* draft_copy_done */ ""', json.dumps(DRAFT_COPY_DONE)),
    ('/* draft_copy_failed */ ""', json.dumps(DRAFT_COPY_FAILED)),
    ("/* crash_valid_parts */ []", json.dumps(list(CRASH_NOTE_VALID_PARTS))),
    ("/* crash_trap_kinds */ []", json.dumps(list(CRASH_NOTE_TRAP_KINDS))),
    ("/* crash_stopped_messages */ []", json.dumps(list(CRASH_STOPPED_MESSAGES))),
)


def strip_leading_comments(code: str) -> str:
    """Drops the file-top `//` comment block (and any blank lines right after it) so
    source-level documentation in web/time_zone.js, web/db_gate.js and web/crash_overlay.js is
    not shipped to every visitor in loader-<hash>.js."""
    lines = code.splitlines(keepends=True)
    i = 0
    while i < len(lines) and (lines[i].startswith("//") or not lines[i].strip()):
        i += 1
    return "".join(lines[i:])


def load_page_script(name: str, repo_root: Path = REPO_ROOT) -> str:
    """Reads a script of the page's own (web/<name>) that goes into the loader as it is."""
    try:
        code = (repo_root / "web" / name).read_text(encoding="utf-8")
    except OSError as exc:
        raise PostBuildError(f"{name} could not be read") from exc
    code = strip_leading_comments(code)
    if not code.strip():
        raise PostBuildError(f"{name} is empty")
    return code if code.endswith("\n") else code + "\n"


def load_db_gate(repo_root: Path = REPO_ROOT) -> str:
    """Reads web/db_gate.js, the IndexedDB write gate placed ahead of the crash overlay."""
    return load_page_script(DB_GATE, repo_root)


def fill_crash_overlay(template: str) -> str:
    """Fills the build constants into web/crash_overlay.js."""
    filled = template
    for marker, value in CRASH_OVERLAY_PLACEHOLDERS:
        if filled.count(marker) != 1:
            raise PostBuildError("the crash overlay's placeholders not found")
        filled = filled.replace(marker, value)
    return filled


def load_crash_overlay(repo_root: Path = REPO_ROOT) -> str:
    """Reads web/db_gate.js and web/crash_overlay.js and fills in the overlay's constants."""
    gate = load_db_gate(repo_root)
    try:
        template = (repo_root / "web" / CRASH_OVERLAY).read_text(encoding="utf-8")
    except OSError as exc:
        raise PostBuildError("crash_overlay.js could not be read") from exc
    template = strip_leading_comments(template)
    if not template.strip():
        raise PostBuildError("crash_overlay.js is empty")
    overlay = fill_crash_overlay(template)
    return gate + (overlay if overlay.endswith("\n") else overlay + "\n")


def wrap_loader(raw_code: str, repo_root: Path = REPO_ROOT) -> str:
    """Wraps trunk's module loader body in an async try/catch so browsers that lack
    WebAssembly SIMD (or fail to load the module) show #overlay via textContent instead
    of leaving a blank page with an unhandled rejection, and wires pure-JS crash-note
    Copy/Clear controls, fatal trap listeners, and stopped-page recovery on #overlay
    (working even when Wasm has aborted). Static `import` statements stay at module top
    level as required by ES modules."""
    imports: list[str] = []
    body: list[str] = []
    in_imports = True
    for line in raw_code.strip().splitlines():
        stripped = line.strip()
        if in_imports and (stripped.startswith("import ") or stripped == ""):
            if stripped:
                imports.append(line)
        else:
            in_imports = False
            body.append(line)
    if not body:
        raise PostBuildError("trunk's loader script has no body")
    indented = "\n".join(f"    {line}" if line.strip() else "" for line in body)
    parts: list[str] = []
    if imports:
        parts.append("\n".join(imports))
    parts.append(load_page_script(TIME_ZONE, repo_root))
    parts.append(load_crash_overlay(repo_root))
    parts.append(
        "(async () => {\n"
        "  if (crashOverlay.showLoggedOutElsewhere()) return;\n"
        "  try {\n"
        f"{indented}\n"
        "  } catch (err) {\n"
        "    crashOverlay.teardown();\n"
        '    const overlay = document.getElementById("overlay");\n'
        "    if (overlay && !overlay.hidden) return;\n"
        '    const oldBrowser = typeof WebAssembly === "undefined" || err instanceof WebAssembly.CompileError;\n'
        '    crashOverlay.recordTrap("module-load-failed");\n'
        '    const bar = document.getElementById("bar");\n'
        '    const text = document.getElementById("overlay-text");\n'
        '    const link = document.getElementById("overlay-link");\n'
        "    if (bar) bar.hidden = false;\n"
        "    if (text && oldBrowser) {\n"
        f"      text.textContent = {json.dumps(LOADER_OLD_BROWSER_MSG)};\n"
        "    }\n"
        "    if (link) {\n"
        '      link.textContent = "Reload";\n'
        '      link.setAttribute("href", location.href.split("#")[0]);\n'
        "      link.hidden = false;\n"
        "    }\n"
        "    if (overlay) overlay.hidden = false;\n"
        "  }\n"
        "})();\n"
    )
    return "\n".join(parts)


def place_early_script(html: str, stage: Path, repo_root: Path, public_url: str) -> str:
    """Stages web/early.js under a name with its hash and puts it before the title, ahead of
    the stylesheet and every other script. No `async`, `defer` or `type="module"`: it must
    have run before the page is painted."""
    try:
        code = (repo_root / "web" / EARLY).read_bytes()
    except OSError as exc:
        raise PostBuildError("early.js could not be read") from exc
    name = f"early-{hashlib.sha256(code).hexdigest()[:16]}.js"
    (stage / name).write_bytes(code)
    if html.count("<title>") != 1:
        raise PostBuildError("no place for early.js: expected one <title>")
    tag = f'<script src="{public_url}{name}" integrity="{sri(code)}" crossorigin="anonymous"></script>'
    return html.replace("<title>", f"{tag}\n    <title>", 1)


def stage_encode_worker(stage: Path, repo_root: Path) -> str:
    """Stages web/encode_worker.js under a hashed filename so sw.js precaches it."""
    try:
        code = (repo_root / "web" / ENCODE_WORKER).read_bytes()
    except OSError as exc:
        raise PostBuildError("encode_worker.js could not be read") from exc
    if not code:
        raise PostBuildError("encode_worker.js is empty")
    name = f"encode-worker-{hashlib.sha256(code).hexdigest()[:16]}.js"
    (stage / name).write_bytes(code)
    return name


def run_post_build(stage: Path, repo_root: Path, env: dict[str, str]) -> None:
    public_url = normalize_public_url(env.get("TRUNK_PUBLIC_URL"))
    html_file = stage / "index.html"
    try:
        html = html_file.read_text(encoding="utf-8")
    except OSError as exc:
        raise PostBuildError("staged index.html could not be read") from exc

    # 1. Move trunk's inline module loader into a file of its own with SRI, wrapped in a
    #    try/catch that shows #overlay via textContent on unsupported browsers / load failure.
    match = re.search(r'<script type="module">(.*?)</script>', html, re.S)
    if not match or "TrunkApplicationStarted" not in match.group(1):
        raise PostBuildError("trunk's loader script not found")
    code = wrap_loader(match.group(1), repo_root)
    code_bytes = code.encode("utf-8")
    loader = f"loader-{hashlib.sha256(code_bytes).hexdigest()[:16]}.js"
    (stage / loader).write_bytes(code_bytes)
    tag = (
        f'<script type="module" src="{public_url}{loader}" '
        f'integrity="{sri(code_bytes)}" crossorigin="anonymous"></script>'
    )
    html = html[: match.start()] + tag + html[match.end() :]
    html = place_early_script(html, stage, repo_root, public_url)
    if re.search(r"<script(?![^>]*\ssrc=)[^>]*>", html, re.I):
        raise PostBuildError("an inline script is left")
    if re.search(r"<style\b", html, re.I):
        raise PostBuildError("an inline style element is left")

    # 2. Stage the lazy-loaded syntect syntax pack (fetched on first code block, never
    #    precached on install), the off-thread canvas encode worker (precached by sw.js),
    #    and fill in build metadata.
    syntaxes_bytes = resolve_syntaxes_packdump(repo_root, env)
    syntaxes_name = f"syntaxes-{hashlib.sha256(syntaxes_bytes).hexdigest()[:16]}.packdump"
    (stage / syntaxes_name).write_bytes(syntaxes_bytes)
    syntaxes_sri = sri(syntaxes_bytes)
    encode_worker_name = stage_encode_worker(stage, repo_root)

    version = workspace_version(repo_root)
    commit = resolve_commit(repo_root, env)
    built = resolve_build_time(env)
    preview = resolve_preview(commit, env)
    html = replace_meta_placeholder(html, "build", f"{version}+{commit}")
    html = replace_meta_placeholder(html, "build-time", built)
    html = replace_meta_placeholder(html, "preview", preview)
    html = replace_meta_placeholder(html, "syntaxes", f"{syntaxes_name} {syntaxes_sri}")
    html = replace_meta_placeholder(html, "encode-worker", encode_worker_name)
    html_file.write_text(html, encoding="utf-8")

    # 3. Verify that trunk copied the committed home-screen icons.
    for rel in REQUIRED_ICONS:
        icon_path = stage / rel
        if not icon_path.is_file():
            raise PostBuildError(f"icon missing from staging: {rel}")
        data = icon_path.read_bytes()
        if not data.startswith(PNG_MAGIC):
            raise PostBuildError(f"icon is not a valid PNG: {rel}")

    # 4. Write the web app manifest for this public URL.
    manifest = build_manifest(public_url)
    (stage / "manifest.webmanifest").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )

    # 5. Write the service worker LAST so it captures the finished index.html, icons and
    # manifest with their exact integrities.
    try:
        template = (repo_root / "web" / WORKER).read_text(encoding="utf-8")
    except OSError as exc:
        raise PostBuildError("service worker template could not be read") from exc
    files = worker_files(stage)
    on_demand = on_demand_files(stage)
    worker = fill_worker(
        template,
        build_name(version, files, on_demand, template),
        files,
        on_demand,
        wasm_preload_tag(html),
    )
    (stage / WORKER).write_text(worker, encoding="utf-8")


def main() -> int:
    try:
        stage_env = os.environ.get("TRUNK_STAGING_DIR")
        if not stage_env:
            raise PostBuildError("TRUNK_STAGING_DIR is not set")
        run_post_build(Path(stage_env), REPO_ROOT, dict(os.environ))
    except PostBuildError as exc:
        print(f"post_build: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
