#!/usr/bin/env python3
"""Publish checks for the built browser app (used by .forgejo/workflows/release.yml).

Verifies:
- Exact file inventory: all required files (including `sw.js`) and hashed build outputs
  present, nothing unlisted, valid PNG icons and wasm header, wasm size within sanity
  bounds.
- index.html: exact Content-Security-Policy meta tag first, referrer/robots/base/build/
  build-time/preview meta tags, manifest and icon links, zero inline scripts/styles/event
  handlers, zero external origins, matching SHA-384 SRI on every script/link with integrity.
- manifest.webmanifest: valid JSON with matching id/start_url/scope and existing PNG icons.
- sw.js: filled BUILD name and FILES list covering every runtime asset (excluding sw.js,
  .nojekyll, SHA256SUMS) with verified SHA-384 SRIs and no leftover placeholders.
- Release hygiene: no debug/test feature exports (`smoke_download`, `bench_*`) in JS, sw.js
  or wasm, and no build-machine/home paths leaked into any published file.
- SHA256SUMS (optionally generated with `--write-sums`): covers every served file except
  SHA256SUMS itself, with every digest verified.

Never echoes private host paths in errors; prints only relative paths and failure kinds.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import stat
import sys
from html.parser import HTMLParser
from pathlib import Path

EXPECTED_CSP = (
    "default-src 'none'; "
    "script-src 'self' 'wasm-unsafe-eval'; "
    "worker-src 'self'; "
    "connect-src 'self' https:; "
    "img-src 'self' data: blob:; "
    "style-src 'self'; "
    "font-src 'self'; "
    "manifest-src 'self'; "
    "base-uri 'self'; "
    "form-action 'none'; "
    "object-src 'none'"
)

REQUIRED_EXACT = frozenset(
    {
        "index.html",
        "manifest.webmanifest",
        "sw.js",
        "fonts/DejaVuSansMono.woff2",
        "fonts/DejaVuSansMono-Bold.woff2",
        "fonts/LICENSE",
        "icons/icon-192.png",
        "icons/icon-512.png",
        "icons/icon-maskable-512.png",
        "icons/apple-touch-icon.png",
        "icons/badge-96.png",
    }
)

ICON_FILES = (
    "icons/icon-192.png",
    "icons/icon-512.png",
    "icons/icon-maskable-512.png",
    "icons/apple-touch-icon.png",
    "icons/badge-96.png",
)

# Metadata files that may sit beside the built app (SHA256SUMS in the release archive;
# .nojekyll from the GitHub Pages builds up to 1.3).
OPTIONAL_EXACT = frozenset({".nojekyll", "SHA256SUMS"})

# Git control files that could alter how `git add` stores files (eol/encoding/submodules/LFS).
FORBIDDEN_GIT_CONTROL_NAMES = frozenset(
    {".gitattributes", ".gitignore", ".gitmodules", ".lfsconfig"}
)

# Files excluded from the service worker's cached asset list.
SW_EXCLUDED = frozenset({"sw.js", ".nojekyll", "SHA256SUMS"})

HASHED_PATTERNS = {
    "loader": re.compile(r"^loader-[0-9a-f]{16}\.js$"),
    "css": re.compile(r"^style-[0-9a-f]+\.css$"),
    "js": re.compile(r"^matrix-rat-web-[0-9a-f]+\.js$"),
    "wasm": re.compile(r"^matrix-rat-web-[0-9a-f]+_bg\.wasm$"),
}

FORBIDDEN_DEBUG_SYMBOLS = (
    b"smoke_download",
    b"bench_prepare",
    b"bench_decode_and_draw",
    b"bench_reset_draws",
    b"bench_take_draws",
    b"bench_wasm_memory_bytes",
    b"bench_generate_bytes",
    b"bench_decode_raw",
    b"bench_pictures",
)

STATIC_FORBIDDEN_PATH_PREFIXES = (
    (b"/home/", "/home/"),
    (b"/Users/", "/Users/"),
    (b"/root/", "/root/"),
    (b"/github/workspace", "/github/workspace"),
)

PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
WASM_MAGIC = b"\x00asm"
BUILD_TIME_RE = re.compile(r"^20\d{2}-\d{2}-\d{2}T\d{2}:\d{2}Z$")
SHA256_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^\x00\r\n]+)$")
SW_BUILD_RE = re.compile(r"^const BUILD = (\".*?\");$", re.M)
SW_FILES_RE = re.compile(r"^const FILES = (\[[\s\S]*?\]);$", re.M)
SW_BUILD_VALUE_RE = re.compile(r"^[0-9A-Za-z.+-]+-[0-9a-f]{16}$")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def sri_sha384(data: bytes) -> str:
    return "sha384-" + base64.b64encode(hashlib.sha384(data).digest()).decode("ascii")


def normalize_public_url(raw: str) -> str:
    url = raw.strip() or "/"
    if not url.startswith("/"):
        url = "/" + url
    if not url.endswith("/"):
        url += "/"
    return url


def collect_files(dist_dir: Path) -> tuple[list[str], list[str]]:
    """Returns (sorted relative POSIX file paths, error messages).

    Fails on any `.git` or git control path (`.gitattributes`, `.gitignore`, `.gitmodules`,
    `.lfsconfig`), symlink (file or directory), or non-regular file.
    """
    files: list[str] = []
    errors: list[str] = []
    if dist_dir.is_symlink():
        return [], ["dist root cannot be a symlink"]
    for root, dirnames, filenames in os.walk(dist_dir, followlinks=False):
        root_path = Path(root)
        keep_dirs: list[str] = []
        for name in sorted(dirnames):
            full = root_path / name
            rel = full.relative_to(dist_dir).as_posix()
            if name == ".git":
                errors.append(f".git path is not allowed in dist: {rel}")
                continue
            if name in FORBIDDEN_GIT_CONTROL_NAMES:
                errors.append(f"git control path is not allowed in dist: {rel}")
                continue
            if full.is_symlink():
                errors.append(f"symlink is not allowed in dist: {rel}")
                continue
            keep_dirs.append(name)
        dirnames[:] = keep_dirs
        for name in sorted(filenames):
            full = root_path / name
            rel = full.relative_to(dist_dir).as_posix()
            if name == ".git":
                errors.append(f".git path is not allowed in dist: {rel}")
                continue
            if name in FORBIDDEN_GIT_CONTROL_NAMES:
                errors.append(f"git control path is not allowed in dist: {rel}")
                continue
            if full.is_symlink():
                errors.append(f"symlink is not allowed in dist: {rel}")
                continue
            try:
                mode = os.lstat(full).st_mode
            except OSError:
                errors.append(f"unreadable entry in dist: {rel}")
                continue
            if not stat.S_ISREG(mode):
                errors.append(f"non-regular file is not allowed in dist: {rel}")
                continue
            files.append(rel)
    files.sort()
    return files, errors


def write_sums(dist_dir: Path) -> None:
    """Creates `.nojekyll` (if absent) and writes `SHA256SUMS` covering every served file."""
    nojekyll = dist_dir / ".nojekyll"
    if not nojekyll.exists():
        nojekyll.write_bytes(b"")
    files, errors = collect_files(dist_dir)
    if errors:
        raise ValueError("; ".join(errors))
    lines = [
        f"{sha256_file(dist_dir / rel)}  {rel}\n"
        for rel in files
        if rel != "SHA256SUMS"
    ]
    (dist_dir / "SHA256SUMS").write_text("".join(lines), encoding="utf-8")


class IndexInspector(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.events: list[tuple[str, dict[str, str | None]]] = []
        self.scripts: list[dict[str, object]] = []
        self.links: list[dict[str, str | None]] = []
        self.metas: list[dict[str, str | None]] = []
        self.bases: list[dict[str, str | None]] = []
        self.style_tags = 0
        self.inline_handlers: list[tuple[str, str]] = []
        self.inline_style_attrs: list[str] = []
        self.bad_urls: list[tuple[str, str, str]] = []
        self._in_script: dict[str, object] | None = None

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        t = tag.lower()
        attr_map: dict[str, str | None] = {}
        for k, v in attrs:
            kl = k.lower()
            attr_map[kl] = v
            if kl.startswith("on"):
                self.inline_handlers.append((t, kl))
            if kl == "style":
                self.inline_style_attrs.append(t)
            if kl in ("src", "href", "action") and v is not None:
                val = v.strip()
                low = val.lower()
                if low.startswith(("javascript:", "http://", "https://", "//")):
                    self.bad_urls.append((t, kl, val))
        self.events.append((t, attr_map))
        if t == "style":
            self.style_tags += 1
        elif t == "script":
            entry: dict[str, object] = {"attrs": attr_map, "body": ""}
            self.scripts.append(entry)
            self._in_script = entry
        elif t == "link":
            self.links.append(attr_map)
        elif t == "meta":
            self.metas.append(attr_map)
        elif t == "base":
            self.bases.append(attr_map)

    def handle_endtag(self, tag: str) -> None:
        if tag.lower() == "script":
            self._in_script = None

    def handle_data(self, data: str) -> None:
        if self._in_script is not None:
            self._in_script["body"] = str(self._in_script["body"]) + data


def safe_rel_path(rel: str) -> str | None:
    """Validates a relative POSIX path inside dist, rejecting absolute, `..`, and `\\`."""
    if not rel or "\x00" in rel or "\\" in rel or rel.startswith("/"):
        return None
    parts = Path(rel).parts
    if not parts or any(part in ("..", "") for part in parts):
        return None
    if any(part == ".git" for part in parts):
        return None
    return "/".join(p for p in parts if p != ".") or None


def resolve_inside_dist(dist_dir: Path, rel: str) -> Path | None:
    """Resolves `rel` inside `dist_dir` only if it is safe and stays within `dist_dir`."""
    cleaned = safe_rel_path(rel)
    if cleaned is None:
        return None
    root = dist_dir.resolve()
    candidate = (dist_dir / cleaned).resolve()
    if not candidate.is_relative_to(root) or candidate == root:
        return None
    return candidate


def resolve_local_ref(ref: str, public_url: str, dist_dir: Path | None = None) -> str | None:
    if ref.startswith(public_url):
        rel = ref[len(public_url) :]
    elif ref.startswith("/") or ":" in ref.split("/", 1)[0]:
        return None
    else:
        rel = ref
    cleaned = safe_rel_path(rel)
    if cleaned is None:
        return None
    if dist_dir is not None and resolve_inside_dist(dist_dir, cleaned) is None:
        return None
    return cleaned


def check_service_worker(
    dist_dir: Path,
    files: list[str],
    expect_version: str | None,
) -> list[str]:
    """Verifies `sw.js` has filled BUILD and FILES matching every runtime asset's SRI."""
    errors: list[str] = []
    sw_path = dist_dir / "sw.js"
    if not sw_path.is_file():
        return ["sw.js missing"]

    text = sw_path.read_text(encoding="utf-8")
    if '/* build */ ""' in text or "/* files */ []" in text:
        errors.append("sw.js still contains unfilled post_build placeholders")
        return errors

    build_match = SW_BUILD_RE.search(text)
    if not build_match:
        errors.append("sw.js is missing const BUILD")
    else:
        try:
            build_val = json.loads(build_match.group(1))
        except json.JSONDecodeError:
            errors.append("sw.js BUILD is not a valid JSON string")
        else:
            if not isinstance(build_val, str) or not SW_BUILD_VALUE_RE.fullmatch(build_val):
                errors.append(f"sw.js BUILD has invalid format: {build_val!r}")
            elif expect_version is not None and not build_val.startswith(f"{expect_version}-"):
                errors.append(
                    f'sw.js BUILD "{build_val}" does not match expected version "{expect_version}"'
                )

    files_match = SW_FILES_RE.search(text)
    if not files_match:
        errors.append("sw.js is missing const FILES")
        return errors

    try:
        entries = json.loads(files_match.group(1))
    except json.JSONDecodeError:
        errors.append("sw.js FILES is not valid JSON")
        return errors

    if not isinstance(entries, list):
        errors.append("sw.js FILES must be a list")
        return errors

    listed: dict[str, str] = {}
    for entry in entries:
        if (
            not isinstance(entry, list)
            or len(entry) != 2
            or not isinstance(entry[0], str)
            or not isinstance(entry[1], str)
        ):
            errors.append("sw.js FILES contains a malformed entry")
            continue
        raw_path, digest = entry
        if not raw_path.startswith("./"):
            errors.append(f"sw.js FILES path must be relative (./...): {raw_path}")
            continue
        rel = safe_rel_path(raw_path[2:])
        if rel is None:
            errors.append(f"sw.js FILES path is unsafe: {raw_path}")
            continue
        if rel in listed:
            errors.append(f"sw.js FILES lists duplicate path: {rel}")
            continue
        listed[rel] = digest

    expected_runtime = {f for f in files if f not in SW_EXCLUDED}
    for rel in sorted(expected_runtime - set(listed)):
        errors.append(f"runtime file missing from sw.js FILES: {rel}")
    for rel in sorted(set(listed) - expected_runtime):
        errors.append(f"sw.js FILES names unexpected file: {rel}")
    for rel, expected_sri in sorted(listed.items()):
        target = resolve_inside_dist(dist_dir, rel)
        if target is not None and target.is_file():
            actual_sri = sri_sha384(target.read_bytes())
            if actual_sri != expected_sri:
                errors.append(f"sw.js SRI mismatch for {rel}")
    return errors


def check_dist(
    dist_dir: Path,
    *,
    public_url: str = "/matrix-rat/",
    expect_version: str | None = None,
    expect_commit: str | None = None,
    expect_preview: str | None = None,
    no_preview: bool = False,
    forbid_paths: list[str] | None = None,
    max_wasm_mib: float = 20.0,
    min_wasm_kib: float = 100.0,
    require_sums: bool = False,
) -> tuple[bool, list[str], list[str]]:
    """Checks `dist_dir` and returns `(ok, errors, report_lines)`."""
    public_url = normalize_public_url(public_url)
    errors: list[str] = []
    report: list[str] = []

    if not dist_dir.is_dir():
        return False, ["dist directory does not exist"], []

    files, walk_errors = collect_files(dist_dir)
    errors.extend(walk_errors)
    file_set = set(files)

    # 1. File inventory ("nothing unlisted").
    for req in sorted(REQUIRED_EXACT):
        if req not in file_set:
            errors.append(f"missing required file: {req}")

    if require_sums:
        for req in (".nojekyll", "SHA256SUMS"):
            if req not in file_set:
                errors.append(f"missing required publish file: {req}")

    matched_hashed: dict[str, list[str]] = {k: [] for k in HASHED_PATTERNS}
    for rel in files:
        if rel in REQUIRED_EXACT or rel in OPTIONAL_EXACT:
            continue
        matched = False
        for kind, pat in HASHED_PATTERNS.items():
            if pat.fullmatch(rel):
                matched_hashed[kind].append(rel)
                matched = True
                break
        if not matched:
            errors.append(f"unlisted file in dist: {rel}")

    for kind, found in matched_hashed.items():
        if len(found) != 1:
            errors.append(f"expected exactly 1 {kind} file, found {len(found)}: {found}")

    # Non-empty check & size report.
    total_bytes = 0
    for rel in files:
        size = (dist_dir / rel).stat().st_size
        total_bytes += size
        if rel != ".nojekyll" and size == 0:
            errors.append(f"empty file in dist: {rel}")
        report.append(f"  {size:>10d}  {rel}")

    # Valid PNG icons.
    for rel in ICON_FILES:
        p = dist_dir / rel
        if p.is_file() and not p.read_bytes().startswith(PNG_MAGIC):
            errors.append(f"icon does not have PNG header: {rel}")

    # Wasm magic + size bounds.
    wasm_rel = matched_hashed["wasm"][0] if len(matched_hashed["wasm"]) == 1 else None
    if wasm_rel is not None:
        wasm_bytes = (dist_dir / wasm_rel).read_bytes()
        if not wasm_bytes.startswith(WASM_MAGIC):
            errors.append(f"wasm file does not start with \\0asm header: {wasm_rel}")
        wasm_mib = len(wasm_bytes) / (1024 * 1024)
        if len(wasm_bytes) < int(min_wasm_kib * 1024):
            errors.append(f"wasm is suspiciously small ({len(wasm_bytes)} bytes): {wasm_rel}")
        if len(wasm_bytes) > int(max_wasm_mib * 1024 * 1024):
            errors.append(
                f"wasm exceeds size limit ({wasm_mib:.2f} MiB > {max_wasm_mib:.1f} MiB): {wasm_rel}"
            )
        report.append(f"wasm size: {wasm_mib:.2f} MiB ({len(wasm_bytes)} bytes)")
    report.append(f"total dist size: {total_bytes / (1024 * 1024):.2f} MiB ({len(files)} files)")

    # 2. index.html checks.
    index_path = dist_dir / "index.html"
    if index_path.is_file():
        html = index_path.read_text(encoding="utf-8")
        inspector = IndexInspector()
        inspector.feed(html)
        inspector.close()

        # Exact CSP meta tag and position before any link/script.
        csp_metas = [
            m
            for m in inspector.metas
            if (m.get("http-equiv") or "").lower() == "content-security-policy"
        ]
        if len(csp_metas) != 1:
            errors.append(f"expected 1 Content-Security-Policy meta tag, found {len(csp_metas)}")
        elif (csp_metas[0].get("content") or "") != EXPECTED_CSP:
            errors.append("Content-Security-Policy does not match docs/WEB-PHASE-2.md §5")
        else:
            seen_csp = False
            for tag, attrs in inspector.events:
                if tag == "meta" and (attrs.get("http-equiv") or "").lower() == "content-security-policy":
                    seen_csp = True
                elif tag in ("link", "script") and not seen_csp:
                    errors.append(f"<{tag}> appears before Content-Security-Policy meta tag")
                    break

        meta_by_name: dict[str, list[str]] = {}
        for m in inspector.metas:
            name = (m.get("name") or "").lower()
            if name:
                meta_by_name.setdefault(name, []).append(m.get("content") or "")

        if meta_by_name.get("referrer") != ["no-referrer"]:
            errors.append('missing or wrong <meta name="referrer" content="no-referrer">')
        if meta_by_name.get("robots") != ["noindex"]:
            errors.append('missing or wrong <meta name="robots" content="noindex">')

        if len(inspector.bases) != 1 or inspector.bases[0].get("href") != public_url:
            errors.append(f'expected single <base href="{public_url}">')

        build_vals = meta_by_name.get("build", [])
        if len(build_vals) != 1 or not build_vals[0] or build_vals[0] == "dev":
            errors.append('missing or unfilled <meta name="build">')
        else:
            build_val = build_vals[0]
            if "+dirty" in build_val:
                errors.append("build meta marks a dirty working tree (+dirty)")
            if expect_version is not None and not build_val.startswith(f"{expect_version}+"):
                errors.append(
                    f'build meta "{build_val}" does not match expected version "{expect_version}"'
                )
            if expect_commit is not None and not build_val.endswith(f"+{expect_commit}"):
                errors.append(
                    f'build meta "{build_val}" does not match expected commit "{expect_commit}"'
                )

        time_vals = meta_by_name.get("build-time", [])
        if len(time_vals) != 1 or not BUILD_TIME_RE.fullmatch(time_vals[0]):
            errors.append('missing or malformed <meta name="build-time"> (expected UTC ISO)')

        preview_vals = meta_by_name.get("preview", [])
        if len(preview_vals) != 1:
            errors.append('expected single <meta name="preview"> tag')
        else:
            preview_val = preview_vals[0]
            if expect_preview is not None and preview_val != expect_preview:
                errors.append(
                    f'preview meta "{preview_val}" does not match expected "{expect_preview}"'
                )
            if no_preview and preview_val != "":
                errors.append(f'release build must have empty preview meta, found "{preview_val}"')

        # CSP / zero inline checks.
        if inspector.style_tags > 0:
            errors.append(f"inline <style> tag found in index.html ({inspector.style_tags})")
        for tag, attr in inspector.inline_handlers:
            errors.append(f"inline event handler attribute {attr} on <{tag}> in index.html")
        for tag in inspector.inline_style_attrs:
            errors.append(f"inline style attribute on <{tag}> in index.html")
        for tag, attr, val in inspector.bad_urls:
            errors.append(f"forbidden external or script URL in <{tag} {attr}>: {val}")

        # Every <script> must be external, have valid SRI, and have no inline body.
        if not inspector.scripts:
            errors.append("no <script> tag found in index.html")
        for script in inspector.scripts:
            attrs = script["attrs"]
            body = str(script["body"])
            assert isinstance(attrs, dict)
            src = attrs.get("src")
            integrity = attrs.get("integrity")
            if body.strip():
                errors.append("inline JavaScript body found inside <script> tag")
            if not src:
                errors.append("inline <script> tag without src attribute")
                continue
            if not src.startswith(public_url):
                errors.append(f"<script src> does not start with public URL {public_url}: {src}")
                continue
            rel = resolve_local_ref(src, public_url, dist_dir)
            target = resolve_inside_dist(dist_dir, rel) if rel else None
            if not target or not target.is_file():
                errors.append(f"<script src> target missing or unsafe in dist: {src}")
                continue
            if not integrity or not integrity.startswith("sha384-"):
                errors.append(f"<script src={src}> missing sha384 integrity attribute")
            else:
                actual = sri_sha384(target.read_bytes())
                if integrity != actual:
                    errors.append(f"<script src={src}> SRI mismatch")

        # Required manifest & icon links, and SRI/existence check for every <link>.
        found_manifest_link = False
        found_icon_link = False
        found_apple_icon = False
        for attrs in inspector.links:
            rel_attr = (attrs.get("rel") or "").lower().split()
            href = attrs.get("href") or ""
            integrity = attrs.get("integrity")
            if "manifest" in rel_attr and href == "manifest.webmanifest":
                found_manifest_link = True
            if "icon" in rel_attr and href == "icons/icon-192.png":
                found_icon_link = True
            if "apple-touch-icon" in rel_attr and href == "icons/apple-touch-icon.png":
                found_apple_icon = True
            if href:
                local = resolve_local_ref(href, public_url, dist_dir)
                target = resolve_inside_dist(dist_dir, local) if local else None
                if local is None or target is None:
                    errors.append(f"<link href> points outside dist/public URL: {href}")
                elif not target.is_file():
                    errors.append(f"<link href> target missing from dist: {href}")
                elif integrity and integrity.startswith("sha384-"):
                    actual = sri_sha384(target.read_bytes())
                    if integrity != actual:
                        errors.append(f"<link href={href}> SRI mismatch")

        if not found_manifest_link:
            errors.append('missing <link rel="manifest" href="manifest.webmanifest">')
        if not found_icon_link:
            errors.append('missing <link rel="icon" ... href="icons/icon-192.png">')
        if not found_apple_icon:
            errors.append('missing <link rel="apple-touch-icon" ... href="icons/apple-touch-icon.png">')

    # 3. manifest.webmanifest checks.
    manifest_path = dist_dir / "manifest.webmanifest"
    if manifest_path.is_file():
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            errors.append(f"manifest.webmanifest is not valid JSON: {exc.msg}")
        else:
            for field in ("id", "start_url", "scope"):
                if manifest.get(field) != public_url:
                    errors.append(
                        f'manifest.webmanifest {field} is {manifest.get(field)!r}, expected {public_url!r}'
                    )
            if manifest.get("display") != "standalone":
                errors.append('manifest.webmanifest display must be "standalone"')
            if manifest.get("name") != "matrix-rat" or manifest.get("short_name") != "matrix-rat":
                errors.append('manifest.webmanifest name/short_name must be "matrix-rat"')
            icons = manifest.get("icons")
            if not isinstance(icons, list) or not icons:
                errors.append("manifest.webmanifest has no icons")
            else:
                purposes = set()
                for entry in icons:
                    src = entry.get("src") if isinstance(entry, dict) else None
                    purpose = entry.get("purpose") if isinstance(entry, dict) else None
                    if purpose:
                        purposes.add(purpose)
                    icon_target = (
                        resolve_inside_dist(dist_dir, src) if isinstance(src, str) else None
                    )
                    if icon_target is None or not icon_target.is_file():
                        errors.append(f"manifest icon missing or unsafe in dist: {src!r}")
                if "any" not in purposes or "maskable" not in purposes:
                    errors.append("manifest.webmanifest must include both 'any' and 'maskable' icons")

    # 4. Service worker (sw.js) checks.
    if (dist_dir / "sw.js").is_file():
        errors.extend(check_service_worker(dist_dir, files, expect_version))

    # 5. No debug / test exports in release JS, sw.js, or wasm.
    code_targets = [
        *matched_hashed["loader"],
        *matched_hashed["js"],
        *matched_hashed["wasm"],
        *(["sw.js"] if "sw.js" in file_set else []),
    ]
    for rel in code_targets:
        data = (dist_dir / rel).read_bytes()
        for sym in FORBIDDEN_DEBUG_SYMBOLS:
            if sym in data:
                errors.append(f"debug/test symbol {sym.decode('ascii')} found in {rel}")

    # 6. No build-machine or home-directory paths leaked in any published file.
    dynamic_forbidden: list[tuple[bytes, str]] = list(STATIC_FORBIDDEN_PATH_PREFIXES)
    home = os.environ.get("HOME", "").rstrip("/")
    if len(home) >= 4:
        dynamic_forbidden.append((home.encode("utf-8"), "$HOME"))
    for idx, raw in enumerate(forbid_paths or ()):
        cleaned = raw.rstrip("/")
        if len(cleaned) >= 4:
            dynamic_forbidden.append((cleaned.encode("utf-8"), f"--forbid-path[{idx}]"))

    # A static prefix ends in "/"; a short dynamic path ($HOME, --forbid-path with at most two
    # segments) counts only where no further file-name character follows it: root's HOME
    # /root must not match a crate's src/olm/session/root_key.rs, but /root/.cargo/... and a
    # bare /root still do. A deeper path (the workspace) is unlikely to occur by chance and
    # stays a plain substring, so a bare one packed against the next string still counts.
    def pattern(needle: bytes) -> re.Pattern[bytes]:
        short = not needle.endswith(b"/") and needle.count(b"/") <= 2
        return re.compile(re.escape(needle) + (rb"(?![A-Za-z0-9._~+-])" if short else rb""))

    patterns = [(pattern(needle), label) for needle, label in dynamic_forbidden]
    for rel in files:
        if rel == "SHA256SUMS":
            continue
        data = (dist_dir / rel).read_bytes()
        for pattern, label in patterns:
            if pattern.search(data):
                errors.append(f"leaked local path ({label}) in {rel}")

    # 7. SHA256SUMS verification.
    sums_path = dist_dir / "SHA256SUMS"
    if require_sums or sums_path.is_file():
        if not sums_path.is_file():
            errors.append("SHA256SUMS missing")
        else:
            seen: dict[str, str] = {}
            for lineno, line in enumerate(
                sums_path.read_text(encoding="utf-8").splitlines(), start=1
            ):
                m = SHA256_LINE_RE.fullmatch(line)
                if not m:
                    errors.append(f"SHA256SUMS line {lineno} has invalid format")
                    continue
                digest, rel = m.group(1), m.group(2)
                cleaned_rel = safe_rel_path(rel)
                if cleaned_rel is None or cleaned_rel != rel:
                    errors.append(f"SHA256SUMS line {lineno} has unsafe path: {rel}")
                    continue
                if rel in seen:
                    errors.append(f"SHA256SUMS lists duplicate file: {rel}")
                    continue
                seen[rel] = digest

            expected_covered = {f for f in files if f != "SHA256SUMS"}
            missing_from_sums = sorted(expected_covered - set(seen))
            extra_in_sums = sorted(set(seen) - expected_covered)
            for rel in missing_from_sums:
                errors.append(f"file missing from SHA256SUMS: {rel}")
            for rel in extra_in_sums:
                errors.append(f"SHA256SUMS names missing file: {rel}")
            for rel, expected_digest in sorted(seen.items()):
                target = resolve_inside_dist(dist_dir, rel)
                if target is not None and target.is_file():
                    actual_digest = sha256_file(target)
                    if actual_digest != expected_digest:
                        errors.append(f"SHA256SUMS mismatch for {rel}")

    return len(errors) == 0, errors, report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=Path, help="built dist directory to check")
    parser.add_argument(
        "--public-url",
        default="/matrix-rat/",
        help="expected public URL (default: /matrix-rat/)",
    )
    parser.add_argument("--expect-version", default=None, help="expected workspace version")
    parser.add_argument("--expect-commit", default=None, help="expected short commit SHA")
    preview_group = parser.add_mutually_exclusive_group()
    preview_group.add_argument(
        "--expect-preview",
        default=None,
        help="expected non-empty <meta name=preview> value (preview builds)",
    )
    preview_group.add_argument(
        "--no-preview",
        action="store_true",
        help="require empty <meta name=preview> (release builds)",
    )
    parser.add_argument(
        "--forbid-path",
        action="append",
        default=[],
        help="additional local path prefix forbidden in dist outputs (repeatable)",
    )
    parser.add_argument(
        "--max-wasm-mib",
        type=float,
        default=20.0,
        help="maximum allowed wasm size in MiB (default: 20)",
    )
    parser.add_argument(
        "--write-sums",
        action="store_true",
        help="create .nojekyll and SHA256SUMS before verifying",
    )
    parser.add_argument(
        "--require-sums",
        action="store_true",
        help="fail if .nojekyll or SHA256SUMS is missing",
    )
    args = parser.parse_args(argv)

    if args.write_sums:
        try:
            write_sums(args.dist)
        except (OSError, ValueError) as exc:
            print(f"check_dist: could not write SHA256SUMS: {exc}", file=sys.stderr)
            return 1

    ok, errors, report = check_dist(
        args.dist,
        public_url=args.public_url,
        expect_version=args.expect_version,
        expect_commit=args.expect_commit,
        expect_preview=args.expect_preview,
        no_preview=args.no_preview,
        forbid_paths=args.forbid_path,
        max_wasm_mib=args.max_wasm_mib,
        require_sums=args.require_sums or args.write_sums,
    )
    for line in report:
        print(line)
    if not ok:
        for err in errors:
            print(f"check_dist: FAIL: {err}", file=sys.stderr)
        return 1
    print("check_dist: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
