#!/usr/bin/env python3
"""trunk's post_build hook (Trunk.toml): finishes the page in trunk's staging directory.

1. Moves trunk's inline module loader into a file of its own (loader-<hash>.js, with its
   subresource integrity), so the content security policy needs no 'unsafe-inline' (or a
   hash) for scripts: trunk 0.21 can only inline it. Puts web/early.js, the one script that
   runs before the first paint, into the page's head (early-<hash>.js, the same way). Checks
   that no inline script or style element is left.
2. Writes the workspace version and commit into <meta name="build">, UTC build time into
   <meta name="build-time">, and for preview builds (MATRIX_RAT_PREVIEW) the short commit
   into <meta name="preview"> so the top bar shows "matrix-rat <version> · preview <sha>".
3. Verifies that the committed home-screen icons (web/assets/icons/, copied by trunk) are
   present and valid PNGs in the staging directory.
4. Writes manifest.webmanifest for the public URL (/ locally, /matrix-rat/ on Pages).
5. Writes the service worker (sw.js, docs/WEB-PHASE-2.md §5) into the staging directory:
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

# The gate before this page's writes to its databases, in the loader ahead of the overlay
# scaffold, which shuts it before it lets go of the locks. The browser freezes a page wherever
# it is, and lets it run on after another tab has taken the session over: what the SDK was
# about to store is then older than what the other tab stored since. `web/src/lock.rs` shuts
# the gate as the page freezes, and opens it once the session is known to be this page's still.
#
# - It never waits and never queues: a write, and an `open` or `deleteDatabase`, gets an
#   `AbortError` at once. Reading stays free.
# - Writes under way are undone as it shuts. One the browser is finishing already cannot be:
#   it is stored whole, and what another tab reads waits for it. Nothing was refused then.
# - After a refusal the SDK's memory is ahead of its stores: the gate does not open again
#   (`reopen` says so), and the page loads again (`web/src/lock.rs`).
# - The demo, a page that stopped before its start, and any other page of the origin never arm
#   it: there the browser's own functions stay as they are.
DB_GATE_JS = """const dbGate = (() => {
  // The writes under way, and the upgrades of a database being opened.
  const begun = new Set();
  let armed = false;
  let isShut = false;
  let forGood = false;
  let wasRefused = false;

  const onEnd = (ev) => {
    begun.delete(ev.target);
  };

  const follow = (tx) => {
    begun.add(tx);
    tx.addEventListener("complete", onEnd);
    tx.addEventListener("abort", onEnd);
  };

  const undo = (tx) => {
    try {
      tx.abort();
      wasRefused = true;
    } catch (_) {
      // Being finished already: it is stored, and nothing was refused.
    }
  };

  const refuse = () => {
    wasRefused = true;
    throw new DOMException("this page may not write now", "AbortError");
  };

  const arm = () => {
    if (armed || typeof IDBDatabase === "undefined" || typeof IDBFactory === "undefined") return;
    armed = true;
    isShut = forGood;
    const { transaction } = IDBDatabase.prototype;
    const { open, deleteDatabase } = IDBFactory.prototype;
    IDBDatabase.prototype.transaction = function (...args) {
      if (args[1] === undefined || args[1] === "readonly") {
        return Reflect.apply(transaction, this, args);
      }
      if (isShut) refuse();
      const tx = Reflect.apply(transaction, this, args);
      follow(tx);
      return tx;
    };
    IDBFactory.prototype.open = function (...args) {
      if (isShut) refuse();
      const request = Reflect.apply(open, this, args);
      // The first listener, ahead of the caller's: it may have been asked for before the gate
      // shut, and an upgrade writes.
      request.addEventListener("upgradeneeded", (ev) => {
        const upgrade = request.transaction;
        if (!isShut) {
          if (upgrade) follow(upgrade);
          return;
        }
        ev.stopImmediatePropagation();
        if (upgrade) undo(upgrade);
      });
      return request;
    };
    IDBFactory.prototype.deleteDatabase = function (...args) {
      if (isShut) refuse();
      return Reflect.apply(deleteDatabase, this, args);
    };
  };

  // For new writes only: those under way may finish.
  const shutForNew = () => {
    if (armed) isShut = true;
  };

  const shut = () => {
    if (!armed) return;
    isShut = true;
    for (const tx of Array.from(begun)) {
      begun.delete(tx);
      undo(tx);
    }
  };

  const shutForGood = () => {
    forGood = true;
    shut();
  };

  // Whether it is open now: not after a refusal, and not once it was shut for good.
  const reopen = () => {
    if (!armed) return true;
    if (forGood || wasRefused) return false;
    isShut = false;
    return true;
  };

  // Whether the frozen page was refused something. What a page is refused that has ended
  // (`shutForGood`) is of no account.
  const refused = () => isShut && wasRefused && !forGood;

  return Object.freeze({ arm, shutForNew, shut, shutForGood, reopen, refused });
})();
window.__mrDbGate = dbGate;
"""

# Pure-JS crash-note overlay scaffold & fatal trap guard embedded in the external SHA-384
# SRI loader so Copy/Clear, Reload, SW activation, Web Lock release, and media/secret
# teardown work even when Wasm has aborted (A7-8, A7-9, Browser N3/N4).
#
# Privacy & CSP contract:
# - `#overlay-note` and `mr.crash_note` ONLY accept strictly validated allowlisted 8-line
#   crash notes (`isValidNote`, mirroring `engine/src/crash.rs` `CrashNote::parse`).
# - No composer draft text, raw `Error.message`, stack traces, URLs, filenames, or
#   Matrix IDs may ever reach `#overlay`, `#overlay-text`, `mr.crash_note`, or the console.
#   `recordTrap(kind)` takes ONLY a closed kind from `CRASH_NOTE_TRAP_KINDS`, builds the
#   note via `trapNote(kind)`, and uses a fixed static message from `CRASH_STOPPED_MESSAGES`.
#   The one draft exception: "Copy unsent draft" (`#overlay-draft`) copies the text the
#   module left on the button (`__mrDraft`, a property, never an attribute or stored);
#   only when the browser refuses that copy, after the user's click, is it shown in
#   `#overlay-draft-text` for the user to copy by hand.
# - First crash note of a run wins symmetrically (`runNoteLocked` + `#overlay[data-crash-recorded="1"]`),
#   while safe `teardown()` ALWAYS runs BEFORE that early return on every trap or panic.
CRASH_OVERLAY_SCAFFOLD_JS = f"""{DB_GATE_JS}const CRASH_NOTE_KEY = {json.dumps(CRASH_NOTE_STORAGE_KEY)};
const CRASH_LOOP_KEY = {json.dumps(CRASH_LOOP_STORAGE_KEY)};
const RESET_EVENT_CACHE_KEY = {json.dumps(RESET_EVENT_CACHE_STORAGE_KEY)};
const CRASH_LOOP_WINDOW_SECS = {CRASH_LOOP_WINDOW_SECS};
const CRASH_LOOP_MAX_ENTRIES = {CRASH_LOOP_MAX_ENTRIES};
const CRASH_NOTE_HEADER = {json.dumps(CRASH_NOTE_HEADER)};
const CRASH_NOTE_SAVED_HINT = {json.dumps(CRASH_NOTE_SAVED_HINT)};
const CRASH_NOTE_UNSAVED_HINT = {json.dumps(CRASH_NOTE_UNSAVED_HINT)};
const LOADER_STOPPED_MSG = {json.dumps(LOADER_STOPPED_MSG)};
const LOADER_OLD_BROWSER_MSG = {json.dumps(LOADER_OLD_BROWSER_MSG)};
const LOADER_GENERIC_ERROR_MSG = {json.dumps(LOADER_GENERIC_ERROR_MSG)};
const LOGGED_OUT_ELSEWHERE_MSG = {json.dumps(LOGGED_OUT_ELSEWHERE_MSG)};
const RELOAD_TO_CONTINUE_MSG = {json.dumps(RELOAD_TO_CONTINUE_MSG)};
const LOGGED_OUT_ELSEWHERE_KEY = {json.dumps(LOGGED_OUT_ELSEWHERE_STORAGE_KEY)};
const OPEN_ROOM_KEY = {json.dumps(OPEN_ROOM_STORAGE_KEY)};
const LOAD_AGAIN_KEY = {json.dumps(LOAD_AGAIN_STORAGE_KEY)};
const TAKE_BACK_KEY = {json.dumps(TAKE_BACK_STORAGE_KEY)};
const TAKE_BACK_WINDOW_MS = {TAKE_BACK_WINDOW_MS};
const PEER_OWNER_KEY = {json.dumps(PEER_OWNER_STORAGE_KEY)};
const LOAD_AGAIN_WINDOW_SECS = {LOAD_AGAIN_WINDOW_SECS};
const LOAD_AGAIN_MAX = {LOAD_AGAIN_MAX};
const DRAFT_COPY_LABEL = {json.dumps(DRAFT_COPY_LABEL)};
const DRAFT_COPY_DONE = {json.dumps(DRAFT_COPY_DONE)};
const DRAFT_COPY_FAILED = {json.dumps(DRAFT_COPY_FAILED)};
const CRASH_VALID_PARTS = new Set({json.dumps(list(CRASH_NOTE_VALID_PARTS))});
const CRASH_TRAP_KINDS = new Set({json.dumps(list(CRASH_NOTE_TRAP_KINDS))});
const CRASH_LOOP_KINDS = new Set(["wasm-oom-or-trap", "stack-overflow"]);
const CRASH_STOPPED_MESSAGES = new Set({json.dumps(list(CRASH_STOPPED_MESSAGES))});
const crashOverlay = (() => {{
  const MAX_READ_BYTES = 1024;
  const VERSION_RE = /^[A-Za-z0-9.+-]{{1,32}}$/;
  const BUILD_RE = /^[A-Za-z0-9.+_() -]{{1,64}}$/;
  const TARGET_RE = /^[A-Za-z0-9._-]{{1,64}}$/;
  const WHERE_PATH_RE = /^[A-Za-z0-9._/+-]{{1,120}}$/;
  const DIGITS_RE = /^[0-9]{{1,10}}$/;
  const UTC_RE = /^(\\d{{4}})-(\\d{{2}})-(\\d{{2}})T(\\d{{2}}):(\\d{{2}}):(\\d{{2}})Z$/;
  const ASCII_TEXT_RE = /^[\\x20-\\x7e\\r\\n]+$/;
  const byId = (id) => document.getElementById(id);
  let runNoteLocked = false;
  let stopped = false;
  let cleanStopped = false;
  let ownLogin = null;
  let recordTouched = false;
  let teardownRan = false;
  let lockReleasePending = false;
  let stopHandler = null;
  const lockReleases = new Set();
  const mediaStreams = new Set();
  const mediaElements = new Set();

  const isDemoSearch = (search) =>
    typeof search === "string" && /(?:^|[?&])demo(?:=|&|$)/.test(search);

  const hasSavedSession = () => {{
    try {{
      return (
        typeof localStorage !== "undefined" &&
        !!localStorage &&
        localStorage.getItem("mr.session") !== null
      );
    }} catch (_) {{
      return false;
    }}
  }};

  const sessionStorageWritable = () => {{
    try {{
      if (typeof sessionStorage === "undefined" || !sessionStorage) return false;
      const probe = "mr._probe";
      sessionStorage.setItem(probe, "1");
      sessionStorage.removeItem(probe);
      return true;
    }} catch (_) {{
      return false;
    }}
  }};

  const canOfferCacheReset = (isSessionCrash) =>
    !!isSessionCrash &&
    !isDemoSearch(typeof location !== "undefined" ? location.search : "") &&
    hasSavedSession() &&
    sessionStorageWritable();

  const registerStop = (fn) => {{
    stopHandler = typeof fn === "function" ? fn : null;
  }};
  const unregisterStop = () => {{
    stopHandler = null;
  }};
  const registerLock = (releaseFn) => {{
    if (typeof releaseFn === "function") lockReleases.add(releaseFn);
  }};
  const unregisterLock = (releaseFn) => {{
    lockReleases.delete(releaseFn);
  }};
  // Where the browser has no Web Locks, this tab has the session by an entry of its own in
  // `mr.tab_owner` (web/src/lock.rs): `<16hex>:<ms>`. It goes like a lock, never before the
  // gate is shut for good, also where the module is gone. An entry of another tab stays.
  let peerTab = null;
  const notePeerTab = (id) => {{
    peerTab = typeof id === "string" && /^[0-9a-f]{{16}}$/.test(id) ? id : null;
  }};
  const dropPeerEntry = () => {{
    if (peerTab === null) return;
    try {{
      const owner = localStorage.getItem(PEER_OWNER_KEY) || "";
      if (owner.split(":")[0] === peerTab) localStorage.removeItem(PEER_OWNER_KEY);
    }} catch (_) {{}}
  }};
  const registerMediaStream = (stream) => {{
    if (stream && typeof stream.getTracks === "function") mediaStreams.add(stream);
  }};
  const unregisterMediaStream = (stream) => {{
    mediaStreams.delete(stream);
  }};
  const registerMediaElement = (el) => {{
    if (el && typeof el.pause === "function") mediaElements.add(el);
  }};
  const unregisterMediaElement = (el) => {{
    mediaElements.delete(el);
  }};

  const isValidWherePath = (s) =>
    WHERE_PATH_RE.test(s) && !s.startsWith("/") && !s.includes("..") && !s.includes("//");

  const isValidWhere = (s) => {{
    if (typeof s !== "string" || s.length === 0 || s.length > 120) return false;
    const colon = s.indexOf(":");
    if (colon >= 0) {{
      return isValidWherePath(s.slice(0, colon)) && DIGITS_RE.test(s.slice(colon + 1));
    }}
    return isValidWherePath(s);
  }};

  const isValidWhen = (s) => {{
    if (s === "unknown") return true;
    const m = UTC_RE.exec(s);
    if (!m) return false;
    const month = Number(m[2]);
    const day = Number(m[3]);
    const hour = Number(m[4]);
    const minute = Number(m[5]);
    const second = Number(m[6]);
    return month >= 1 && month <= 12 && day >= 1 && day <= 31 && hour <= 23 && minute <= 59 && second <= 60;
  }};

  const isValidNote = (raw) => {{
    if (typeof raw !== "string" || raw.length === 0 || raw.length > MAX_READ_BYTES) return false;
    if (raw.includes("\\0") || !ASCII_TEXT_RE.test(raw)) return false;
    let trimmed = raw.endsWith("\\n") ? raw.slice(0, -1) : raw;
    if (trimmed.endsWith("\\r")) trimmed = trimmed.slice(0, -1);
    const lines = trimmed.split("\\n").map((l) => (l.endsWith("\\r") ? l.slice(0, -1) : l));
    if (lines.length !== 8 || lines[0] !== CRASH_NOTE_HEADER) return false;
    const seen = Object.create(null);
    for (let i = 1; i < lines.length; i++) {{
      const sep = lines[i].indexOf(": ");
      if (sep <= 0) return false;
      const key = lines[i].slice(0, sep);
      const val = lines[i].slice(sep + 2);
      if (Object.prototype.hasOwnProperty.call(seen, key)) return false;
      seen[key] = val;
    }}
    return (
      typeof seen.version === "string" && VERSION_RE.test(seen.version) &&
      typeof seen.build === "string" && BUILD_RE.test(seen.build) &&
      typeof seen.target === "string" && TARGET_RE.test(seen.target) &&
      (seen.platform === "terminal" || seen.platform === "browser") &&
      CRASH_VALID_PARTS.has(seen.part) &&
      isValidWhere(seen.where) &&
      isValidWhen(seen.when)
    );
  }};

  // What the app had drawn goes when it stops: the overlay only lies over it.
  const emptyScreen = () => {{
    for (const id of ["term", "avatars"]) {{
      try {{
        const el = byId(id);
        if (el) el.textContent = "";
      }} catch (_) {{}}
    }}
  }};

  // Whose login the saved record is (engine/src/matrix/auth/record.rs): `null` where nobody
  // is logged in (no record, or one whose session the server ended), `undefined` where that
  // cannot be told. By the account and the device: the tokens in it change all the time.
  const savedLogin = () => {{
    try {{
      const raw = localStorage.getItem("mr.session");
      if (raw === null) return null;
      const {{ user, device, ended }} = JSON.parse(raw);
      if (ended === true) return null;
      if (typeof user === "string" && typeof device === "string") return JSON.stringify([user, device]);
    }} catch (_) {{}}
    return undefined;
  }};

  // The app's word that a login runs on this page now (its record is written by then), or
  // that it has ended here. What other tabs did to the record before was about another one.
  const noteOwnLogin = (runs) => {{
    ownLogin = (runs === true && savedLogin()) || null;
    recordTouched = false;
  }};

  // The login of this page ended in another tab: its record is gone, ended or another
  // login's. A page that stopped still has the chat, and an unsent draft, in its memory: it
  // loads again, which lets go of all of it, and says why (showLoggedOutElsewhere). The room
  // it had open is forgotten, as in the tab that logs out, and so are the times it loaded
  // itself again (loadAgainWithin). Looked at when another tab touches the record and when
  // this page stops: either may come first.
  const reloadIfLoginEnded = () => {{
    if (!stopped || !recordTouched || ownLogin === null) return;
    const saved = savedLogin();
    if (saved === undefined || saved === ownLogin) return;
    ownLogin = null;
    try {{
      sessionStorage.removeItem(OPEN_ROOM_KEY);
      sessionStorage.removeItem(LOAD_AGAIN_KEY);
    }} catch (_) {{}}
    try {{
      sessionStorage.setItem(LOGGED_OUT_ELSEWHERE_KEY, "1");
    }} catch (_) {{}}
    try {{
      location.reload();
    }} catch (_) {{}}
  }};

  const markCleanStopped = () => {{
    stopped = true;
    cleanStopped = true;
    emptyScreen();
    reloadIfLoginEnded();
  }};

  let loadAgainTimer = null;
  const callOffLoadAgain = () => {{
    if (loadAgainTimer !== null) clearTimeout(loadAgainTimer);
    loadAgainTimer = null;
  }};

  // The locks go with the page, the entry in mr.tab_owner does not.
  const loadAgainNow = () => {{
    callOffLoadAgain();
    dbGate.shutForGood();
    dropPeerEntry();
    try {{
      location.reload();
    }} catch (_) {{}}
  }};

  // Whether the page may load again by itself, as the module said last: nothing would be lost
  // (Shell::reload_by_hand). Asked where a trap ended the module, which cannot tell any more.
  // Before its first word there is nothing to lose.
  let byItself = true;
  const noteByItself = (may) => {{
    byItself = may === true;
  }};

  // A page that was refused a write while it was frozen loads again by itself: after `ms` at
  // the latest, whatever the module does until then, and without asking whether to leave.
  // Not more than LOAD_AGAIN_MAX times within the window, and not where that cannot be
  // counted: `false` then, and the page says "Reload to continue".
  const loadAgainWithin = (ms) => {{
    try {{
      const now = Math.floor(Date.now() / 1000);
      const raw = sessionStorage.getItem(LOAD_AGAIN_KEY) || "";
      const times = raw.length <= 64 && /^[0-9]+(,[0-9]+)*$/.test(raw) ? raw.split(",").map(Number) : [];
      const recent = times.filter((at) => at <= now && now - at < LOAD_AGAIN_WINDOW_SECS);
      if (recent.length >= LOAD_AGAIN_MAX) return false;
      const next = [...recent, now].join(",");
      sessionStorage.setItem(LOAD_AGAIN_KEY, next);
      if (sessionStorage.getItem(LOAD_AGAIN_KEY) !== next) return false;
    }} catch (_) {{
      return false;
    }}
    stopped = true;
    cleanStopped = true;
    callOffLoadAgain();
    loadAgainTimer = setTimeout(loadAgainNow, ms);
    return true;
  }};

  // When "Reload" was tapped on the page before this one, if another tab had taken the session
  // from it (the listener on #overlay-link, below). Taken out of the storage as this script
  // runs, so that it is worth this one start: a later reload and a copy of the tab find
  // nothing. Where it cannot be taken out, it does not count.
  let takeBackAt = null;
  try {{
    const at = sessionStorage.getItem(TAKE_BACK_KEY);
    sessionStorage.removeItem(TAKE_BACK_KEY);
    if (at !== null && /^[0-9]{{1,16}}$/.test(at)) takeBackAt = Number(at);
  }} catch (_) {{}}

  // Whether this start is to take the session back without asking: `true` once, and only for
  // a tap of the last few seconds.
  const takeBackAsked = () => {{
    const at = takeBackAt;
    takeBackAt = null;
    const now = Date.now();
    return at !== null && at <= now && now - at <= TAKE_BACK_WINDOW_MS;
  }};

  const isBenignResizeObserverError = (ev) => {{
    try {{
      return (
        !!ev &&
        ev.error == null &&
        typeof ev.message === "string" &&
        ev.message.startsWith("ResizeObserver loop")
      );
    }} catch (_) {{
      return false;
    }}
  }};

  const isCrashRecorded = () => {{
    if (runNoteLocked) return true;
    const overlay = byId("overlay");
    return !!overlay && overlay.getAttribute("data-crash-recorded") === "1";
  }};

  const focusEl = (el) => {{
    if (el && !el.hidden && typeof el.focus === "function") {{
      try {{
        el.focus({{ preventScroll: true }});
      }} catch (_) {{
        try {{
          el.focus();
        }} catch (_) {{}}
      }}
    }}
  }};

  const refreshStoppedBarUpdate = () => {{
    try {{
      const sw = navigator && navigator.serviceWorker;
      if (!sw || typeof sw.getRegistration !== "function") return;
      Promise.resolve(sw.getRegistration()).then((reg) => {{
        if (!reg || !reg.waiting) return;
        const wrap = byId("bar-update");
        const txt = byId("bar-update-text");
        const btn = byId("bar-reload");
        if (txt) txt.textContent = "Update available";
        if (btn) {{
          btn.textContent = "Reload";
          btn.hidden = false;
        }}
        if (wrap) wrap.hidden = false;
      }}, () => {{}});
    }} catch (_) {{}}
  }};

  const activateWaitingSwOrReload = () => {{
    const reloadPage = () => {{
      try {{
        location.reload();
      }} catch (_) {{}}
    }};
    try {{
      const sw = navigator && navigator.serviceWorker;
      if (!sw || typeof sw.getRegistration !== "function") {{
        reloadPage();
        return;
      }}
      const btn = byId("bar-reload");
      const txt = byId("bar-update-text");
      if (btn) btn.hidden = true;
      if (txt) txt.textContent = "Updating…";
      let done = false;
      const onceReload = () => {{
        if (done) return;
        done = true;
        reloadPage();
      }};
      try {{
        if (typeof sw.addEventListener === "function") {{
          sw.addEventListener("controllerchange", onceReload, {{ once: true }});
        }}
      }} catch (_) {{}}
      Promise.resolve(sw.getRegistration()).then(
        (reg) => {{
          const waiting = reg && reg.waiting;
          if (waiting && typeof waiting.postMessage === "function") {{
            try {{
              waiting.postMessage("activate");
              if (typeof setTimeout === "function") setTimeout(onceReload, 5000);
              return;
            }} catch (_) {{}}
          }}
          onceReload();
        }},
        onceReload,
      );
    }} catch (_) {{
      reloadPage();
    }}
  }};

  // Whoever gets the locks may write: this page may not from here on. Not before either:
  // while it holds them (until its worker has ended, or 3 s) nobody else writes, and a write
  // under way ends well.
  const releaseAllLocks = () => {{
    dbGate.shutForGood();
    dropPeerEntry();
    for (const release of Array.from(lockReleases)) {{
      lockReleases.delete(release);
      try {{
        release();
      }} catch (_) {{}}
    }}
  }};

  let lockReleaseTimer = null;
  const finishDeferredLocks = () => {{
    if (lockReleaseTimer !== null && typeof clearTimeout === "function") {{
      try {{
        clearTimeout(lockReleaseTimer);
      }} catch (_) {{}}
    }}
    lockReleaseTimer = null;
    lockReleasePending = false;
    releaseAllLocks();
  }};

  const deferLockRelease = (timeoutMs) => {{
    if (lockReleasePending) return true;
    lockReleasePending = true;
    const ms =
      typeof timeoutMs === "number" && timeoutMs > 0 && timeoutMs <= 10000 ? timeoutMs : 3000;
    if (typeof setTimeout === "function") {{
      lockReleaseTimer = setTimeout(finishDeferredLocks, ms);
      return true;
    }}
    finishDeferredLocks();
    return true;
  }};

  const notifyWorkerStopped = () => {{
    if (!stopped && !lockReleasePending) return;
    finishDeferredLocks();
  }};

  // Always-run safe teardown: runs BEFORE any first-note-wins early return and from
  // Rust's panic hook. When a live Rust stop callback is registered (e.g. a JS-only
  // error/unhandledrejection where Wasm is still alive), it fences and stops the worker
  // BEFORE releasing Web Locks so two tabs cannot share IndexedDB; if Wasm is genuinely
  // trapped/dead (call throws) or takes too long, locks are released after the bounded
  // delay without touching dead Wasm memory.
  const teardown = () => {{
    stopped = true;
    const firstRun = !teardownRan;
    teardownRan = true;
    let deferredLockRelease = false;
    if (typeof stopHandler === "function") {{
      const fn = stopHandler;
      stopHandler = null;
      try {{
        const maybePromise = fn();
        if (maybePromise && typeof maybePromise.then === "function") {{
          deferredLockRelease = true;
          deferLockRelease(3000);
          Promise.resolve(maybePromise).then(finishDeferredLocks, finishDeferredLocks);
        }}
      }} catch (_) {{
        deferredLockRelease = false;
      }}
    }}
    if (!deferredLockRelease && !lockReleasePending) {{
      releaseAllLocks();
    }}
    for (const el of Array.from(mediaElements)) {{
      mediaElements.delete(el);
      try {{
        el.pause();
      }} catch (_) {{}}
    }}
    for (const stream of Array.from(mediaStreams)) {{
      mediaStreams.delete(stream);
      try {{
        const tracks = stream.getTracks();
        for (let i = 0; i < tracks.length; i++) {{
          if (tracks[i] && typeof tracks[i].stop === "function") {{
            try {{
              tracks[i].stop();
            }} catch (_) {{}}
          }}
        }}
      }} catch (_) {{}}
    }}
    if (!firstRun) {{
      return;
    }}
    emptyScreen();
    try {{
      window.onbeforeunload = null;
    }} catch (_) {{}}
    try {{
      const secret = byId("field-secret");
      if (secret) secret.value = "";
    }} catch (_) {{}}
    try {{
      for (const id of ["field-text", "field-line", "field-secret"]) {{
        const el = byId(id);
        if (el) {{
          el.disabled = true;
          if (typeof el.blur === "function") el.blur();
        }}
      }}
    }} catch (_) {{}}
    try {{
      const active = document.activeElement;
      const overlay = byId("overlay");
      const insideOverlay =
        overlay && active && typeof overlay.contains === "function" && overlay.contains(active);
      if (active && !insideOverlay && typeof active.blur === "function") active.blur();
    }} catch (_) {{}}
    try {{
      const field = byId("field");
      if (field) {{
        field.hidden = true;
        if (field.classList && typeof field.classList.remove === "function") {{
          field.classList.remove("mr-field-overlay", "mr-field-focused", "mr-field-desktop");
        }}
      }}
    }} catch (_) {{}}
    try {{
      const splash = byId("splash");
      if (splash) splash.hidden = true;
    }} catch (_) {{}}
    try {{
      const vp = byId("video-player");
      if (vp && typeof vp.pause === "function") vp.pause();
    }} catch (_) {{}}
    try {{
      const vo = byId("video-overlay");
      if (vo) vo.hidden = true;
    }} catch (_) {{}}
    try {{
      if (typeof document.querySelectorAll === "function") {{
        const els = document.querySelectorAll("audio, video");
        for (let i = 0; i < els.length; i++) {{
          if (els[i] && typeof els[i].pause === "function") {{
            try {{
              els[i].pause();
            }} catch (_) {{}}
          }}
        }}
      }}
    }} catch (_) {{}}
    refreshStoppedBarUpdate();
    reloadIfLoginEnded();
  }};

  const classifyTrap = (err, fallbackKind) => {{
    try {{
      if (typeof WebAssembly !== "undefined") {{
        if (
          err instanceof WebAssembly.RuntimeError ||
          err instanceof WebAssembly.CompileError ||
          err instanceof WebAssembly.LinkError
        ) {{
          return "wasm-oom-or-trap";
        }}
      }}
      if (err instanceof RangeError) {{
        return "stack-overflow";
      }}
      const name = err && typeof err === "object" && typeof err.name === "string" ? err.name : "";
      if (name === "RuntimeError" || name === "CompileError" || name === "LinkError") {{
        return "wasm-oom-or-trap";
      }}
      if (name === "RangeError") {{
        return "stack-overflow";
      }}
    }} catch (_) {{}}
    return fallbackKind;
  }};

  const trapNote = (kind) => {{
    const safeWhere = typeof kind === "string" && CRASH_TRAP_KINDS.has(kind) ? kind : "unknown";
    const meta = document.querySelector('meta[name="build"]');
    const rawBuild = meta ? (meta.getAttribute("content") || "").trim() : "";
    const build = BUILD_RE.test(rawBuild) ? rawBuild : "unknown";
    const rawVersion = rawBuild.split("+")[0].trim();
    const version = VERSION_RE.test(rawVersion) ? rawVersion : "unknown";
    let when = "unknown";
    try {{
      const iso = new Date().toISOString().slice(0, 19) + "Z";
      if (isValidWhen(iso)) when = iso;
    }} catch (_) {{}}
    return (
      CRASH_NOTE_HEADER + "\\n" +
      "version: " + version + "\\n" +
      "build: " + build + "\\n" +
      "target: wasm32-unknown-unknown\\n" +
      "platform: browser\\n" +
      "part: js-trap\\n" +
      "where: " + safeWhere + "\\n" +
      "when: " + when + "\\n"
    );
  }};

  const hideNote = (keepReset = false) => {{
    const note = byId("overlay-note");
    const hint = byId("overlay-hint");
    const actions = byId("overlay-actions");
    const resetBtn = byId("overlay-reset-cache");
    const copyBtn = byId("overlay-copy");
    if (note) {{
      note.textContent = "";
      note.hidden = true;
    }}
    if (hint) {{
      hint.textContent = CRASH_NOTE_SAVED_HINT;
      hint.hidden = true;
    }}
    if (actions) actions.hidden = true;
    if (resetBtn && !keepReset) resetBtn.hidden = true;
    if (copyBtn) copyBtn.textContent = "Copy note";
  }};

  const showNote = (noteText, saved = true, offerReset = false) => {{
    if (!isValidNote(noteText)) {{
      if (!isCrashRecorded()) hideNote(false);
      return false;
    }}
    if (isCrashRecorded()) return false;
    runNoteLocked = true;
    const overlay = byId("overlay");
    if (overlay) overlay.setAttribute("data-crash-recorded", "1");
    const note = byId("overlay-note");
    const hint = byId("overlay-hint");
    const actions = byId("overlay-actions");
    const resetBtn = byId("overlay-reset-cache");
    const copyBtn = byId("overlay-copy");
    if (note) {{
      note.textContent = noteText;
      note.hidden = false;
    }}
    if (hint) {{
      hint.textContent = saved === false ? CRASH_NOTE_UNSAVED_HINT : CRASH_NOTE_SAVED_HINT;
      hint.hidden = false;
    }}
    if (actions) actions.hidden = false;
    if (resetBtn) resetBtn.hidden = !offerReset;
    if (copyBtn) copyBtn.textContent = "Copy note";
    focusEl(copyBtn);
    return true;
  }};

  const recordCrashLoop = (nowSecs) => {{
    try {{
      if (typeof sessionStorage === "undefined" || !sessionStorage) return "";
      const now =
        typeof nowSecs === "number" && Number.isFinite(nowSecs) && nowSecs >= 0
          ? Math.floor(nowSecs)
          : Math.floor(Date.now() / 1000);
      const raw = sessionStorage.getItem(CRASH_LOOP_KEY) || "";
      const recent = [];
      if (raw.length > 0 && raw.length <= 128 && /^[0-9,]+$/.test(raw)) {{
        const parts = raw.split(",");
        for (let i = 0; i < parts.length && i < CRASH_LOOP_MAX_ENTRIES * 2; i++) {{
          const ts = Number(parts[i]);
          if (Number.isInteger(ts) && ts <= now && now - ts <= CRASH_LOOP_WINDOW_SECS) {{
            recent.push(ts);
          }}
        }}
      }}
      recent.push(now);
      while (recent.length > CRASH_LOOP_MAX_ENTRIES) recent.shift();
      const next = recent.join(",");
      sessionStorage.setItem(CRASH_LOOP_KEY, next);
      return next;
    }} catch (_) {{
      return "";
    }}
  }};

  const saveNote = (noteText) => {{
    if (!isValidNote(noteText) || isCrashRecorded()) return false;
    try {{
      localStorage.setItem(CRASH_NOTE_KEY, noteText);
      return true;
    }} catch (_) {{
      return false;
    }}
  }};

  const clearNote = () => {{
    try {{
      localStorage.removeItem(CRASH_NOTE_KEY);
    }} catch (_) {{}}
    // Keep #overlay-reset-cache visible if it was offered (L5).
    hideNote(true);
    focusEl(byId("overlay-link"));
  }};

  const showStopped = (message, noteText, saved = true, offerReset = false) => {{
    if (cleanStopped) return false;
    teardown();
    if (isCrashRecorded()) return false;
    const safeMsg =
      typeof message === "string" && CRASH_STOPPED_MESSAGES.has(message)
        ? message
        : LOADER_STOPPED_MSG;
    const hasNote = typeof noteText === "string" && noteText.length > 0;
    const bar = byId("bar");
    const text = byId("overlay-text");
    const button = byId("overlay-button");
    const secondary = byId("overlay-secondary");
    const link = byId("overlay-link");
    const overlay = byId("overlay");
    if (bar) bar.hidden = false;
    if (button) button.hidden = true;
    if (secondary) secondary.hidden = true;
    if (text) text.textContent = safeMsg;
    if (link) {{
      link.textContent = "Reload";
      link.setAttribute("href", location.href.split("#")[0]);
      link.hidden = false;
    }}
    if (overlay) overlay.hidden = false;
    if (hasNote) {{
      if (!showNote(noteText, saved, offerReset)) {{
        focusEl(link);
        return false;
      }}
    }} else {{
      hideNote(false);
      focusEl(link);
    }}
    return true;
  }};

  // The start after reloadIfLoginEnded: says why the page stopped, and starts nothing. The
  // tab that logged out is loading again just now, and a start here could take its place.
  // Whether it was that start; the next one is a start like any other.
  const showLoggedOutElsewhere = () => {{
    try {{
      if (sessionStorage.getItem(LOGGED_OUT_ELSEWHERE_KEY) === null) return false;
      sessionStorage.removeItem(LOGGED_OUT_ELSEWHERE_KEY);
    }} catch (_) {{
      return false;
    }}
    showStopped(LOGGED_OUT_ELSEWHERE_MSG);
    cleanStopped = true;
    // The service worker asks every page whether a click on a notification is for it, and
    // waits for one that does not answer: this one will never have the session.
    try {{
      navigator.serviceWorker.addEventListener("message", (ev) => {{
        const port = ev.ports && ev.ports[0];
        if (!port || !ev.data || ev.data.type !== "notice-probe") return;
        port.postMessage({{ owns: false, ready: false, pending: false }});
      }});
    }} catch (_) {{}}
    return true;
  }};

  // Closed-kind entry point (Browser N3): accepts ONLY a static kind from CRASH_TRAP_KINDS
  // (anything else collapses to "unknown"), runs teardown() unconditionally, builds the note
  // internally via trapNote(kind), and displays only a fixed static overlay message.
  const recordTrap = (kind) => {{
    const safeKind = typeof kind === "string" && CRASH_TRAP_KINDS.has(kind) ? kind : "unknown";
    if (cleanStopped) {{
      if (CRASH_LOOP_KINDS.has(safeKind)) deferLockRelease(3000);
      return false;
    }}
    // What the module trips over after a write was refused while the page was frozen is no
    // crash: the page loads again, or says that it needs to where that would lose something.
    // Asked before the teardown: the gate is shut for good as the locks go, there or once the
    // worker has ended, and says nothing of it any more.
    const refused = dbGate.refused() && !isCrashRecorded();
    teardown();
    if (refused) {{
      if (!byItself || !loadAgainWithin(0)) {{
        showStopped(RELOAD_TO_CONTINUE_MSG);
        cleanStopped = true;
      }}
      return false;
    }}
    if (isCrashRecorded()) return false;
    // L5: count only real runtime Wasm/stack crashes toward mr.crash_loop (never load failures
    // or ?demo).
    if (CRASH_LOOP_KINDS.has(safeKind) && !isDemoSearch(typeof location !== "undefined" ? location.search : "")) {{
      recordCrashLoop();
    }}
    const note = trapNote(safeKind);
    try {{
      if (typeof console !== "undefined" && typeof console.log === "function") {{
        console.log("matrix-rat: stopped by a trap (" + safeKind + ")");
      }}
    }} catch (_) {{}}
    const saved = saveNote(note);
    const isSessionCrash = safeKind !== "module-load-failed";
    const offerReset = canOfferCacheReset(isSessionCrash);
    const msg =
      safeKind === "module-load-failed" ? LOADER_GENERIC_ERROR_MSG : LOADER_STOPPED_MSG;
    return showStopped(msg, note, saved, offerReset);
  }};

  const selectNote = () => {{
    const note = byId("overlay-note");
    if (!note || typeof window.getSelection !== "function") return;
    try {{
      const range = document.createRange();
      range.selectNodeContents(note);
      const sel = window.getSelection();
      if (sel) {{
        sel.removeAllRanges();
        sel.addRange(range);
      }}
    }} catch (_) {{}}
  }};

  const copyBtn = byId("overlay-copy");
  if (copyBtn) {{
    copyBtn.addEventListener("click", () => {{
      const note = byId("overlay-note");
      const value = note ? note.textContent || "" : "";
      if (!value) return;
      const onFail = () => {{
        selectNote();
        copyBtn.textContent = "Copy failed";
      }};
      try {{
        const cb = navigator.clipboard;
        if (!cb || typeof cb.writeText !== "function") {{
          onFail();
          return;
        }}
        Promise.resolve(cb.writeText(value)).then(
          () => {{
            copyBtn.textContent = "Copied";
          }},
          onFail,
        );
      }} catch (_) {{
        onFail();
      }}
    }});
  }}
  const clearBtn = byId("overlay-clear");
  if (clearBtn) {{
    clearBtn.addEventListener("click", clearNote);
  }}
  const resetCacheBtn = byId("overlay-reset-cache");
  if (resetCacheBtn) {{
    resetCacheBtn.addEventListener("click", () => {{
      let scheduled = false;
      try {{
        if (typeof sessionStorage !== "undefined" && sessionStorage) {{
          sessionStorage.setItem(RESET_EVENT_CACHE_KEY, "1");
          scheduled = true;
        }}
      }} catch (_) {{
        scheduled = false;
      }}
      if (!scheduled) {{
        resetCacheBtn.hidden = true;
        const hint = byId("overlay-hint");
        if (hint) {{
          hint.textContent = "Could not schedule a message cache reset in this browser.";
          hint.hidden = false;
        }}
        return;
      }}
      try {{
        location.reload();
      }} catch (_) {{}}
    }});
  }}
  // "Reload" on a page that another tab took the session from (`data-take-back`, set by
  // `dom::show_overlay`) answers already what the start would ask ("Use here"). Only a plain
  // tap or Enter of the user's: one that opens another tab would give that tab a copy of the
  // mark. The link does its work either way; without the mark the start asks.
  const overlayLink = byId("overlay-link");
  if (overlayLink) {{
    overlayLink.addEventListener("click", (ev) => {{
      if (overlayLink.getAttribute("data-take-back") === null) return;
      if (!ev || !ev.isTrusted || ev.button !== 0) return;
      if (ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.altKey) return;
      try {{
        sessionStorage.setItem(TAKE_BACK_KEY, String(Date.now()));
      }} catch (_) {{}}
    }});
  }}
  const barReload = byId("bar-reload");
  if (barReload) {{
    barReload.addEventListener(
      "click",
      (ev) => {{
        if (!stopped) return;
        if (ev && typeof ev.stopImmediatePropagation === "function") {{
          ev.stopImmediatePropagation();
        }}
        if (ev && typeof ev.preventDefault === "function") {{
          ev.preventDefault();
        }}
        activateWaitingSwOrReload();
      }},
      true,
    );
  }}
  if (typeof window.addEventListener === "function") {{
    window.addEventListener(
      "beforeunload",
      (ev) => {{
        if (!stopped) return;
        if (ev && typeof ev.stopImmediatePropagation === "function") {{
          ev.stopImmediatePropagation();
        }}
      }},
      true,
    );
    window.addEventListener("error", (ev) => {{
      if (ev && ev.target && ev.target !== window) return;
      if (isBenignResizeObserverError(ev)) return;
      recordTrap(classifyTrap(ev && ev.error, "js-error"));
    }});
    window.addEventListener("unhandledrejection", (ev) => {{
      recordTrap(classifyTrap(ev && ev.reason, "unhandled-rejection"));
    }});
    // Other tabs' changes only: the browser tells a page nothing of its own. A key of
    // `null` is a storage emptied as a whole.
    window.addEventListener("storage", (ev) => {{
      try {{
        if (!ev || ev.storageArea !== localStorage) return;
      }} catch (_) {{
        return;
      }}
      if (ev.key !== null && ev.key !== "mr.session") return;
      recordTouched = true;
      reloadIfLoginEnded();
    }});
  }}
  // "Copy unsent draft": here, not in the module, which may run no more.
  const draftBtn = byId("overlay-draft");
  if (draftBtn) {{
    draftBtn.addEventListener("click", () => {{
      const value = typeof draftBtn.__mrDraft === "string" ? draftBtn.__mrDraft : "";
      if (!value) return;
      const onFail = () => {{
        draftBtn.textContent = DRAFT_COPY_LABEL;
        const status = byId("overlay-draft-status");
        const field = byId("overlay-draft-text");
        if (status) {{
          status.textContent = DRAFT_COPY_FAILED;
          status.hidden = false;
        }}
        if (field) {{
          field.value = value;
          field.hidden = false;
          try {{
            field.focus();
            field.select();
            // iOS Safari selects nothing of a read-only field on select() alone.
            field.setSelectionRange(0, field.value.length);
          }} catch (_) {{}}
        }}
      }};
      try {{
        const cb = navigator.clipboard;
        if (!cb || typeof cb.writeText !== "function") {{
          onFail();
          return;
        }}
        Promise.resolve(cb.writeText(value)).then(
          () => {{
            draftBtn.textContent = DRAFT_COPY_DONE;
            // Copied after a refusal: the failure and the text shown for it go.
            const status = byId("overlay-draft-status");
            const field = byId("overlay-draft-text");
            if (status) {{
              status.textContent = "";
              status.hidden = true;
            }}
            if (field) {{
              field.value = "";
              field.hidden = true;
            }}
          }},
          onFail,
        );
      }} catch (_) {{
        onFail();
      }}
    }});
  }}
  // Closed public surface (Browser N3 / Nit 1): never expose raw `saveNote`, `showNote`,
  // or `showStopped` taking arbitrary strings; callers use `recordTrap(closedKind)`.
  return Object.freeze({{
    key: CRASH_NOTE_KEY,
    isValidNote,
    isCrashRecorded,
    trapNote,
    hideNote,
    clearNote,
    recordTrap,
    recordCrashLoop,
    markCleanStopped,
    noteByItself,
    loadAgainWithin,
    loadAgainNow,
    callOffLoadAgain,
    takeBackAsked,
    noteOwnLogin,
    notePeerTab,
    showLoggedOutElsewhere,
    teardown,
    deferLockRelease,
    notifyWorkerStopped,
    registerStop,
    unregisterStop,
    registerLock,
    unregisterLock,
    registerMediaStream,
    unregisterMediaStream,
    registerMediaElement,
    unregisterMediaElement,
  }});
}})();
window.__mrCrashOverlay = crashOverlay;
"""


def wrap_loader(raw_code: str) -> str:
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
    parts.append(CRASH_OVERLAY_SCAFFOLD_JS)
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
    code = wrap_loader(match.group(1))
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
        repo_root = Path(__file__).resolve().parent.parent.parent
        run_post_build(Path(stage_env), repo_root, dict(os.environ))
    except PostBuildError as exc:
        print(f"post_build: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
