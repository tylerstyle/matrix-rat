#!/usr/bin/env python3
"""trunk's post_build hook (Trunk.toml): finishes the page in trunk's staging directory.

1. Moves trunk's inline module loader into a file of its own (loader-<hash>.js, with its
   subresource integrity), so the content security policy needs no 'unsafe-inline' (or a
   hash) for scripts: trunk 0.21 can only inline it. Checks that no inline script or style
   element is left.
2. Writes the workspace version and commit into <meta name="build">, UTC build time into
   <meta name="build-time">, and for preview builds (MATRIX_RAT_PREVIEW) the short commit
   into <meta name="preview"> so the top bar shows "matrix-rat <version> · preview <sha>".
3. Verifies that the committed home-screen icons (web/assets/icons/, copied by trunk) are
   present and valid PNGs in the staging directory.
4. Writes manifest.webmanifest for the public URL (/ locally, /matrix-rat/ on Pages).
5. Writes the service worker (sw.js, docs/WEB-PHASE-2.md §5) into the staging directory:
   the one in web/ with this build's name (the version and a digest of every file and of
   the worker itself) and its files (each path with its integrity) filled in. Last, so
   it sees the finished page, icons and manifest as shipped.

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


def worker_files(stage: Path) -> list[tuple[str, str]]:
    """Every runtime file of the build except the worker and precompressed sidecars:
    (its path relative to the worker, its integrity), sorted by path."""
    files: list[tuple[str, str]] = []
    for file in stage.rglob("*"):
        if not file.is_file():
            continue
        path = file.relative_to(stage).as_posix()
        if path == WORKER or path.endswith((".br", ".zst")):
            continue
        files.append((f"./{path}", sri(file.read_bytes())))
    files.sort()
    if ("./index.html", sri((stage / "index.html").read_bytes())) not in files:
        raise PostBuildError("the page is not among the build's files")
    return files


def build_name(version: str, files: list[tuple[str, str]], template: str) -> str:
    """The version and a digest of every file and of the worker itself: two builds of one
    version (previews, or a change of sw.js alone) have caches of their own, and any
    change is a new worker."""
    payload = json.dumps({"files": files, "worker": template}).encode("utf-8")
    digest = hashlib.sha256(payload).hexdigest()[:16]
    return f"{version}-{digest}"


def fill_worker(template: str, build: str, files: list[tuple[str, str]]) -> str:
    """The worker with this build's name and files in place of its two empty values."""
    filled = template
    for marker, value in (
        ('/* build */ ""', json.dumps(build)),
        ("/* files */ []", json.dumps([list(entry) for entry in files], indent=2)),
    ):
        if filled.count(marker) != 1:
            raise PostBuildError("the worker's placeholders not found")
        filled = filled.replace(marker, value)
    return filled


LOADER_OLD_BROWSER_MSG = (
    "This browser is too old for matrix-rat "
    "(Safari 16.4, Chrome 91, or Firefox 89 or later)."
)
LOADER_GENERIC_ERROR_MSG = "matrix-rat could not start. Reload the page to try again."


def wrap_loader(raw_code: str) -> str:
    """Wraps trunk's module loader body in an async try/catch so browsers that lack
    WebAssembly SIMD (or fail to load the module) show #overlay via textContent instead
    of leaving a blank page with an unhandled rejection. Static `import` statements stay
    at module top level as required by ES modules."""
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
    parts.append(
        "(async () => {\n"
        "  try {\n"
        f"{indented}\n"
        "  } catch (err) {\n"
        '    const overlay = document.getElementById("overlay");\n'
        "    if (overlay && !overlay.hidden) return;\n"
        '    const bar = document.getElementById("bar");\n'
        '    const text = document.getElementById("overlay-text");\n'
        "    if (bar) bar.hidden = false;\n"
        "    if (text) {\n"
        '      const oldBrowser = typeof WebAssembly === "undefined" || err instanceof WebAssembly.CompileError;\n'
        f"      text.textContent = oldBrowser ? {json.dumps(LOADER_OLD_BROWSER_MSG)} : {json.dumps(LOADER_GENERIC_ERROR_MSG)};\n"
        "    }\n"
        "    if (overlay) overlay.hidden = false;\n"
        "  }\n"
        "})();\n"
    )
    return "\n".join(parts)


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
    if re.search(r"<script(?![^>]*\ssrc=)[^>]*>", html, re.I):
        raise PostBuildError("an inline script is left")
    if re.search(r"<style\b", html, re.I):
        raise PostBuildError("an inline style element is left")

    # 2. Fill in build metadata (version + commit, build time, optional preview commit).
    version = workspace_version(repo_root)
    commit = resolve_commit(repo_root, env)
    built = resolve_build_time(env)
    preview = resolve_preview(commit, env)
    html = replace_meta_placeholder(html, "build", f"{version}+{commit}")
    html = replace_meta_placeholder(html, "build-time", built)
    html = replace_meta_placeholder(html, "preview", preview)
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
    worker = fill_worker(template, build_name(version, files, template), files)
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
