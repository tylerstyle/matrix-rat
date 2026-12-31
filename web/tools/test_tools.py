#!/usr/bin/env python3
"""Unit tests for web/tools/{check_versions,post_build,check_dist}.py, maskable icon,
check/smoke.sh and check/scenarios.mjs."""

from __future__ import annotations

import contextlib
import hashlib
import json
import math
import os
import re
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unicodedata
import unittest
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_dist
import check_versions
import post_build
import precompress

def _uleb128(n: int) -> bytes:
    out = bytearray()
    while True:
        byte = n & 0x7F
        n >>= 7
        if n:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def _sleb128_i32(n: int) -> bytes:
    out = bytearray()
    while True:
        byte = n & 0x7F
        n >>= 7
        if (n == 0 and (byte & 0x40) == 0) or (n == -1 and (byte & 0x40) != 0):
            out.append(byte)
            return bytes(out)
        out.append(byte | 0x80)


def _wasm_section(sec_id: int, body: bytes) -> bytes:
    return bytes([sec_id]) + _uleb128(len(body)) + body


def _wasm_custom_section(name: bytes, payload: bytes) -> bytes:
    body = _uleb128(len(name)) + name + payload
    return _wasm_section(0, body)


def make_wasm(
    *,
    features: tuple[tuple[str, str], ...] = (("+", "simd128"),),
    payload: bytes = b"\x00" * (120 * 1024),
    stack_pointer: int | None = 1_048_576,
    data_offsets: tuple[int, ...] | None = (1_048_576,),
    imported_global: bool = False,
) -> bytes:
    """Builds a minimal valid Wasm module with standard sections for `check_dist` tests."""
    out = bytearray(check_dist.WASM_MAGIC + b"\x01\x00\x00\x00")
    if imported_global:
        # Import section (id 2): 1 imported global `env.g` (i32 const)
        imp = _uleb128(1) + b"\x03env\x01g\x03\x7f\x00"
        out += _wasm_section(2, imp)
    if stack_pointer is not None:
        # Global section (id 6): global 0 = mutable i32 (`__stack_pointer`)
        glob = _uleb128(1) + b"\x7f\x01\x41" + _sleb128_i32(stack_pointer) + b"\x0b"
        out += _wasm_section(6, glob)
    if data_offsets is not None:
        # Data section (id 11): active segments (flags=0) at each offset
        seg = bytearray(_uleb128(len(data_offsets)))
        for off in data_offsets:
            seg += _uleb128(0) + b"\x41" + _sleb128_i32(off) + b"\x0b" + _uleb128(1) + b"\x01"
        out += _wasm_section(11, bytes(seg))
    if payload:
        out += _wasm_custom_section(b"pad", payload)
    if features:
        tf = bytearray(_uleb128(len(features)))
        for prefix, name in features:
            encoded = name.encode("utf-8")
            tf.append(ord(prefix))
            tf += _uleb128(len(encoded))
            tf += encoded
        out += _wasm_custom_section(b"target_features", bytes(tf))
    return bytes(out)


VALID_PNG = post_build.PNG_MAGIC + b"\x00\x00\x00\rIHDR" + b"\x00" * 16
VALID_WASM = make_wasm()
FAKE_SYNTAXES = b"fake-syntect-default-newlines-packdump" * 64
SW_TEMPLATE = (
    '"use strict";\n'
    'const BUILD = /* build */ "";\n'
    "const FILES = /* files */ [];\n"
    "const ON_DEMAND = /* on_demand */ [];\n"
    'const WASM_PRELOAD = /* wasm_preload */ "";\n'
)


def make_fake_repo(
    root: Path,
    *,
    lock_v="0.2.130",
    cargo_spec="=0.2.130",
    trunk_v="0.2.130",
    shell_v="0_2_130",
    wasm_opt="version_133",
) -> None:
    (root / "web").mkdir(parents=True, exist_ok=True)
    (root / "Cargo.toml").write_text(
        '[workspace.package]\nversion = "1.2.0"\n',
        encoding="utf-8",
    )
    (root / "Cargo.lock").write_text(
        f'[[package]]\nname = "wasm-bindgen"\nversion = "{lock_v}"\n',
        encoding="utf-8",
    )
    (root / "web" / "Cargo.toml").write_text(
        '[target.\'cfg(target_family = "wasm")\'.dependencies]\n'
        f'wasm-bindgen = "{cargo_spec}"\n',
        encoding="utf-8",
    )
    (root / "web" / "Trunk.toml").write_text(
        f'[tools]\nwasm_bindgen = "{trunk_v}"\nwasm_opt = "{wasm_opt}"\n',
        encoding="utf-8",
    )
    (root / "web" / "shell.nix").write_text(
        f"{{ pkgs ? import <nixpkgs> {{ }} }}:\npkgs.mkShell {{ nativeBuildInputs = [ pkgs.wasm-bindgen-cli_{shell_v} ]; }}\n",
        encoding="utf-8",
    )
    (root / "web" / "sw.js").write_text(SW_TEMPLATE, encoding="utf-8")
    shutil.copy2(REPO_ROOT / "web" / "early.js", root / "web" / "early.js")
    shutil.copy2(REPO_ROOT / "web" / "encode_worker.js", root / "web" / "encode_worker.js")
    shutil.copy2(REPO_ROOT / "web" / "time_zone.js", root / "web" / "time_zone.js")
    shutil.copy2(REPO_ROOT / "web" / "db_gate.js", root / "web" / "db_gate.js")
    shutil.copy2(REPO_ROOT / "web" / "crash_overlay.js", root / "web" / "crash_overlay.js")
    (root / "fake-syntaxes.packdump").write_bytes(FAKE_SYNTAXES)


def fake_build_env(root: Path, extra: dict[str, str] | None = None) -> dict[str, str]:
    return {
        "TRUNK_PUBLIC_URL": "/matrix-rat/",
        "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4",
        "MATRIX_RAT_BUILD_TIME": "2026-11-28T20:00Z",
        "MATRIX_RAT_SYNTAXES_PACKDUMP": str(root / "fake-syntaxes.packdump"),
        **(extra or {}),
    }


def make_staged_site(stage: Path, public_url: str = "/matrix-rat/") -> None:
    (stage / "fonts").mkdir(parents=True, exist_ok=True)
    (stage / "icons").mkdir(parents=True, exist_ok=True)
    (stage / "fonts" / "DejaVuSansMono.woff2").write_bytes(b"wOF2regular")
    (stage / "fonts" / "DejaVuSansMono-Bold.woff2").write_bytes(b"wOF2bold")
    (stage / "fonts" / "LICENSE").write_text("Bitstream Vera license\n", encoding="utf-8")
    for rel in post_build.REQUIRED_ICONS:
        (stage / rel).write_bytes(VALID_PNG)

    css = b"body { background: #16161d; }\n"
    js = b"export default function init() { return Promise.resolve(); }\n"
    (stage / "style-abcdef01.css").write_bytes(css)
    (stage / "matrix-rat-web-12345678.js").write_bytes(js)
    (stage / "matrix-rat-web-12345678_bg.wasm").write_bytes(VALID_WASM)

    css_sri = post_build.sri(css)
    js_sri = post_build.sri(js)
    wasm_sri = post_build.sri(VALID_WASM)
    html = f"""<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta http-equiv="Content-Security-Policy" content="{check_dist.EXPECTED_CSP}" />
    <meta name="referrer" content="no-referrer" />
    <base href="{public_url}" />
    <meta name="robots" content="noindex" />
    <meta name="build" content="" />
    <meta name="build-time" content="" />
    <meta name="preview" content="" />
    <meta name="syntaxes" content="" />
    <meta name="encode-worker" content="" />
    <title>matrix-rat</title>
    <link rel="manifest" href="manifest.webmanifest" />
    <link rel="icon" type="image/png" sizes="192x192" href="icons/icon-192.png" />
    <link rel="apple-touch-icon" sizes="180x180" href="icons/apple-touch-icon.png" />
    <link rel="preload" href="fonts/DejaVuSansMono.woff2" as="font" type="font/woff2" crossorigin />
    <link rel="preload" href="fonts/DejaVuSansMono-Bold.woff2" as="font" type="font/woff2" crossorigin />
    <link rel="stylesheet" href="{public_url}style-abcdef01.css" integrity="{css_sri}" />
    <link rel="modulepreload" href="{public_url}matrix-rat-web-12345678.js" integrity="{js_sri}" crossorigin="anonymous" />
    <link rel="preload" href="{public_url}matrix-rat-web-12345678_bg.wasm" integrity="{wasm_sri}" crossorigin="anonymous" as="fetch" type="application/wasm" />
  </head>
  <body>
    <div id="bar"></div>
    <div id="term"></div>
    <script type="module">
      import init from '{public_url}matrix-rat-web-12345678.js';
      init().then(() => dispatchEvent(new CustomEvent('TrunkApplicationStarted')));
    </script>
  </body>
</html>
"""
    (stage / "index.html").write_text(html, encoding="utf-8")


def decode_png_rgb(path: Path) -> tuple[int, int, int, list[bytearray]]:
    """Minimal stdlib decoder for 8-bit non-interlaced RGB/RGBA PNGs."""
    data = path.read_bytes()
    if not data.startswith(post_build.PNG_MAGIC):
        raise ValueError("not a PNG")
    pos = 8
    idat = bytearray()
    w = h = bd = ct = 0
    while pos < len(data):
        ln, ctype = struct.unpack(">I4s", data[pos : pos + 8])
        chunk = data[pos + 8 : pos + 8 + ln]
        pos += 12 + ln
        if ctype == b"IHDR":
            w, h, bd, ct, cm, fm, im = struct.unpack(">IIBBBBB", chunk)
            if bd != 8 or ct not in (2, 6) or cm != 0 or fm != 0 or im != 0:
                raise ValueError(f"unsupported PNG format: bd={bd} ct={ct}")
        elif ctype == b"IDAT":
            idat.extend(chunk)
        elif ctype == b"IEND":
            break
    bpp = 3 if ct == 2 else 4
    stride = w * bpp
    raw = zlib.decompress(bytes(idat))
    rows: list[bytearray] = []
    prev = bytearray(stride)
    idx = 0
    for _ in range(h):
        ftype = raw[idx]
        idx += 1
        row = bytearray(raw[idx : idx + stride])
        idx += stride
        if ftype == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                row[i] = (row[i] + pr) & 0xFF
        elif ftype != 0:
            raise ValueError(f"unsupported PNG filter {ftype}")
        rows.append(row)
        prev = row
    return w, h, bpp, rows


def release_workflow_pin(name: str) -> str:
    """The value of `name` in the release workflow's `env:`, as the workflow passes it to
    check_versions.py (`--expect "$WASM_BINDGEN_VERSION"`, `--expect-wasm-opt
    "$BINARYEN_VERSION"`), so a change there alone fails here on every push, not only when
    a release runs."""
    text = (REPO_ROOT / ".forgejo" / "workflows" / "release.yml").read_text(encoding="utf-8")
    found = re.findall(rf'^  {re.escape(name)}: "([^"]+)"$', text, re.MULTILINE)
    if len(found) != 1:
        raise AssertionError(f"release.yml: expected one {name}, found {len(found)}")
    return found[0]


class CheckVersionsTests(unittest.TestCase):
    def test_real_repo_pins_agree(self) -> None:
        ok, lines = check_versions.check_versions(
            REPO_ROOT,
            expect_wbg=release_workflow_pin("WASM_BINDGEN_VERSION"),
            expect_wasm_opt=release_workflow_pin("BINARYEN_VERSION"),
        )
        self.assertTrue(ok, msg="\n".join(lines))

    def test_release_workflow_pins_are_read(self) -> None:
        self.assertRegex(release_workflow_pin("WASM_BINDGEN_VERSION"), r"^\d+\.\d+\.\d+$")
        self.assertRegex(release_workflow_pin("BINARYEN_VERSION"), r"^version_\d+$")

    def test_lock_mismatch_fails_naming_all_places(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fake_repo(root, lock_v="0.2.131")
            ok, errors = check_versions.check_versions(root, expect_wbg="0.2.130")
            self.assertFalse(ok)
            joined = "\n".join(errors)
            for label in ("Cargo.lock", "web/Cargo.toml", "web/Trunk.toml", "web/shell.nix"):
                self.assertIn(label, joined)

    def test_non_exact_pin_in_cargo_toml_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fake_repo(root, cargo_spec="0.2.130")
            ok, errors = check_versions.check_versions(root)
            self.assertFalse(ok)
            self.assertIn("pin wasm-bindgen exactly with '='", "\n".join(errors))

    def test_shell_nix_mismatch_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fake_repo(root, shell_v="0_2_129")
            ok, errors = check_versions.check_versions(root)
            self.assertFalse(ok)
            self.assertIn("web/shell.nix=0.2.129", "\n".join(errors))

    def test_wasm_opt_mismatch_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fake_repo(root, wasm_opt="version_132")
            ok, errors = check_versions.check_versions(
                root, expect_wbg="0.2.130", expect_wasm_opt="version_133"
            )
            self.assertFalse(ok)
            self.assertIn("wasm-opt version mismatch", "\n".join(errors))

    def test_parse_and_check_installed_wasm_opt(self) -> None:
        self.assertEqual(check_versions.parse_wasm_opt_version("wasm-opt version 133\n"), "version_133")
        with self.assertRaises(ValueError):
            check_versions.parse_wasm_opt_version("unknown binary")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            make_fake_repo(root, wasm_opt="version_133")
            good = Path(td) / "wasm-opt-good"
            good.write_text("#!/bin/sh\necho 'wasm-opt version 133'\n", encoding="utf-8")
            good.chmod(stat.S_IRWXU)
            ok, lines = check_versions.check_versions(
                root, check_installed_wasm_opt=True, wasm_opt_bin=str(good)
            )
            self.assertTrue(ok, msg="\n".join(lines))

            bad = Path(td) / "wasm-opt-bad"
            bad.write_text("#!/bin/sh\necho 'wasm-opt version 123'\n", encoding="utf-8")
            bad.chmod(stat.S_IRWXU)
            ok, errors = check_versions.check_versions(
                root, check_installed_wasm_opt=True, wasm_opt_bin=str(bad)
            )
            self.assertFalse(ok)
            self.assertIn("wasm-opt version mismatch", "\n".join(errors))
            self.assertIn("installed wasm-opt=version_123", "\n".join(errors))


class PostBuildAndCheckDistTests(unittest.TestCase):
    def _make_built_stage(self, td: Path, public_url: str = "/matrix-rat/", env_extra=None) -> Path:
        root = td / "repo"
        stage = td / "dist"
        make_fake_repo(root)
        make_staged_site(stage, public_url=public_url)
        env = fake_build_env(root, {"TRUNK_PUBLIC_URL": public_url, **(env_extra or {})})
        post_build.run_post_build(stage, root, env)
        check_dist.write_sums(stage)
        return stage

    def _build_and_check(self, env_extra: dict[str, str], **check_kwargs):
        with tempfile.TemporaryDirectory() as td:
            public_url = env_extra.get("TRUNK_PUBLIC_URL", "/matrix-rat/")
            stage = self._make_built_stage(Path(td), public_url=public_url, env_extra=env_extra)
            return check_dist.check_dist(
                stage,
                public_url=public_url,
                require_sums=True,
                **check_kwargs,
            )

    def test_release_build_passes_all_checks(self) -> None:
        ok, errors, report = self._build_and_check(
            {},
            expect_version="1.2.0",
            expect_commit="1a2b3c4",
            no_preview=True,
        )
        self.assertTrue(ok, msg="\n".join(errors))
        self.assertTrue(any("wasm size:" in line for line in report))

    def test_release_build_at_the_app_path_passes_all_checks(self) -> None:
        # From 1.4 the app is served at /matrix-rat/app/ (.forgejo/workflows/release.yml).
        ok, errors, _ = self._build_and_check(
            {"TRUNK_PUBLIC_URL": "/matrix-rat/app/"},
            expect_version="1.2.0",
            expect_commit="1a2b3c4",
            no_preview=True,
        )
        self.assertTrue(ok, msg="\n".join(errors))

    def test_release_archive_has_no_nojekyll_but_an_old_one_is_accepted(self) -> None:
        # From 1.4 nothing is served by GitHub Pages: write_sums adds no .nojekyll, and
        # require_sums needs only SHA256SUMS; a dist that still has one (up to 1.3) passes.
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td), public_url="/matrix-rat/app/")
            self.assertFalse((stage / ".nojekyll").exists())
            ok, errors, _ = check_dist.check_dist(stage, public_url="/matrix-rat/app/", require_sums=True)
            self.assertTrue(ok, msg="\n".join(errors))
            (stage / ".nojekyll").write_bytes(b"")
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, public_url="/matrix-rat/app/", require_sums=True)
            self.assertTrue(ok, msg="\n".join(errors))
            (stage / "SHA256SUMS").unlink()
            ok, errors, _ = check_dist.check_dist(stage, public_url="/matrix-rat/app/", require_sums=True)
            self.assertFalse(ok)
            self.assertIn("missing required publish file: SHA256SUMS", "\n".join(errors))

    def test_build_for_the_old_path_fails_at_the_app_path(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td), public_url="/matrix-rat/")
            ok, errors, _ = check_dist.check_dist(stage, public_url="/matrix-rat/app/", require_sums=True)
            self.assertFalse(ok)
            self.assertIn('expected single <base href="/matrix-rat/app/">', "\n".join(errors))

    def test_preview_build_sets_preview_meta_and_changes_sw_build(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            make_fake_repo(root)
            base_env = fake_build_env(
                root,
                {
                    # nix-shell sets SOURCE_DATE_EPOCH=315532800 (1980); post_build must ignore it.
                    "SOURCE_DATE_EPOCH": "315532800",
                },
            )
            rel_stage = Path(td) / "rel"
            prev_stage = Path(td) / "prev"
            make_staged_site(rel_stage)
            make_staged_site(prev_stage)
            post_build.run_post_build(rel_stage, root, base_env)
            post_build.run_post_build(prev_stage, root, {**base_env, "MATRIX_RAT_PREVIEW": "1a2b3c4"})

            rel_sw = (rel_stage / "sw.js").read_text(encoding="utf-8")
            prev_sw = (prev_stage / "sw.js").read_text(encoding="utf-8")
            # Preview meta changes index.html, which must change sw.js's BUILD cache name.
            self.assertNotEqual(rel_sw, prev_sw)
            self.assertIn("./manifest.webmanifest", prev_sw)
            self.assertIn("./icons/icon-192.png", prev_sw)

            check_dist.write_sums(prev_stage)
            ok, errors, _ = check_dist.check_dist(
                prev_stage,
                public_url="/matrix-rat/",
                expect_version="1.2.0",
                expect_commit="1a2b3c4",
                expect_preview="1a2b3c4",
                require_sums=True,
            )
            self.assertTrue(ok, msg="\n".join(errors))

    def test_release_check_rejects_non_empty_preview_meta(self) -> None:
        ok, errors, _ = self._build_and_check(
            {"MATRIX_RAT_PREVIEW": "1a2b3c4"},
            expect_version="1.2.0",
            expect_commit="1a2b3c4",
            no_preview=True,
        )
        self.assertFalse(ok)
        self.assertIn("empty preview meta", "\n".join(errors))

    def test_post_build_rejects_missing_icon(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            (stage / "icons" / "apple-touch-icon.png").unlink()
            with self.assertRaises(post_build.PostBuildError) as ctx:
                post_build.run_post_build(stage, root, fake_build_env(root))
            self.assertIn("apple-touch-icon.png", str(ctx.exception))

    def test_post_build_rejects_missing_notification_badge(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            (stage / "icons" / "badge-96.png").unlink()
            with self.assertRaises(post_build.PostBuildError) as ctx:
                post_build.run_post_build(stage, root, fake_build_env(root))
            self.assertIn("badge-96.png", str(ctx.exception))

    def test_post_build_manifest_uses_root_and_subpath_public_url(self) -> None:
        for public_url in ("/", "/matrix-rat/", "/matrix-rat/app/"):
            with tempfile.TemporaryDirectory() as td:
                root = Path(td) / "repo"
                stage = Path(td) / "dist"
                make_fake_repo(root)
                make_staged_site(stage, public_url=public_url)
                post_build.run_post_build(
                    stage,
                    root,
                    fake_build_env(root, {"TRUNK_PUBLIC_URL": public_url}),
                )
                manifest = json.loads((stage / "manifest.webmanifest").read_text(encoding="utf-8"))
                self.assertEqual(manifest["id"], public_url)
                self.assertEqual(manifest["start_url"], public_url)
                self.assertEqual(manifest["scope"], public_url)
                self.assertEqual(manifest["display"], "standalone")
                self.assertEqual(manifest["background_color"], "#16161d")
                self.assertEqual(manifest["theme_color"], "#1f1f28")

    def test_check_dist_rejects_dot_git_dir_and_file(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            git_dir = stage / ".git"
            git_dir.mkdir()
            (git_dir / "config").write_text("[core]\n\tfsmonitor = evil\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn(".git path is not allowed in dist: .git", "\n".join(errors))

            (git_dir / "config").unlink()
            git_dir.rmdir()
            (stage / "icons" / ".git").write_text("gitdir: /tmp/evil\n", encoding="utf-8")
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn(".git path is not allowed in dist: icons/.git", "\n".join(errors))

    def test_check_dist_rejects_file_and_dir_symlinks(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            stage = self._make_built_stage(base)
            outside = base / "outside.txt"
            outside.write_text("secret", encoding="utf-8")

            file_link = stage / "link.txt"
            os.symlink(outside, file_link)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("symlink is not allowed in dist: link.txt", "\n".join(errors))
            file_link.unlink()

            outside_dir = base / "outside-dir"
            outside_dir.mkdir()
            dir_link = stage / "linked-dir"
            os.symlink(outside_dir, dir_link)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("symlink is not allowed in dist: linked-dir", "\n".join(errors))

    def test_check_dist_rejects_unsafe_and_duplicate_sha256sums_lines(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            sums = stage / "SHA256SUMS"
            original = sums.read_text(encoding="utf-8")
            zero = "0" * 64
            first_line = original.splitlines()[0]
            sums.write_text(
                original
                + f"{zero}  ../escape.txt\n"
                + f"{zero}  /etc/passwd\n"
                + f"{first_line}\n",
                encoding="utf-8",
            )
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("unsafe path: ../escape.txt", joined)
            self.assertIn("unsafe path: /etc/passwd", joined)
            self.assertIn("SHA256SUMS lists duplicate file:", joined)

    def test_check_dist_rejects_csp_mismatch_and_late_csp(self) -> None:
        self.assertNotIn("style-src-attr", check_dist.EXPECTED_CSP)
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            index = stage / "index.html"
            html = index.read_text(encoding="utf-8")
            index.write_text(
                html.replace("object-src 'none'", "object-src 'self'"), encoding="utf-8"
            )
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            self.assertIn("Content-Security-Policy does not match", "\n".join(errors))

            # Old style-src-attr 'unsafe-inline' allowance must be rejected too.
            index.write_text(
                html.replace("style-src 'self';", "style-src 'self'; style-src-attr 'unsafe-inline';"),
                encoding="utf-8",
            )
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            self.assertIn("Content-Security-Policy does not match", "\n".join(errors))

            # Put a <link> ahead of the CSP meta tag.
            csp_tag = f'<meta http-equiv="Content-Security-Policy" content="{check_dist.EXPECTED_CSP}" />'
            reordered = html.replace(
                csp_tag,
                '<link rel="manifest" href="manifest.webmanifest" />\n    ' + csp_tag,
                1,
            )
            index.write_text(reordered, encoding="utf-8")
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            self.assertIn("<link> appears before Content-Security-Policy meta tag", "\n".join(errors))

    def test_check_dist_rejects_base_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            index = stage / "index.html"
            index.write_text(
                index.read_text(encoding="utf-8").replace(
                    '<base href="/matrix-rat/" />', '<base href="/wrong/" />'
                ),
                encoding="utf-8",
            )
            ok, errors, _ = check_dist.check_dist(stage, public_url="/matrix-rat/", require_sums=False)
            self.assertFalse(ok)
            self.assertIn('expected single <base href="/matrix-rat/">', "\n".join(errors))

    def test_check_dist_rejects_external_urls(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            index = stage / "index.html"
            html = index.read_text(encoding="utf-8").replace(
                '<div id="bar"></div>',
                '<a href="https://example.com/tracker">x</a>'
                '<img src="//cdn.example.com/x.png" />'
                '<a href="javascript:alert(1)">y</a>',
            )
            index.write_text(html, encoding="utf-8")
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("https://example.com/tracker", joined)
            self.assertIn("//cdn.example.com/x.png", joined)
            self.assertIn("javascript:alert(1)", joined)

    def test_check_dist_rejects_script_and_link_sri_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            index = stage / "index.html"
            html = index.read_text(encoding="utf-8")
            # Corrupt both the loader <script> integrity and the stylesheet <link> integrity.
            loader_file = next(stage.glob("loader-*.js"))
            loader_sri = post_build.sri(loader_file.read_bytes())
            css_sri = post_build.sri((stage / "style-abcdef01.css").read_bytes())
            bad_sri = "sha384-" + "A" * 64
            html = html.replace(loader_sri, bad_sri).replace(css_sri, bad_sri)
            index.write_text(html, encoding="utf-8")
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn(f"<script src=/matrix-rat/{loader_file.name}> SRI mismatch", joined)
            self.assertIn("<link href=/matrix-rat/style-abcdef01.css> SRI mismatch", joined)

    def test_early_script_comes_first_blocks_and_is_served_offline(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertTrue(ok, msg="\n".join(errors))
            index = stage / "index.html"
            html = index.read_text(encoding="utf-8")
            early = next(stage.glob("early-*.js"))
            self.assertEqual(early.read_bytes(), (REPO_ROOT / "web" / "early.js").read_bytes())
            tag = re.search(r"<script [^>]*early-[^>]*></script>\n    ", html).group(0)
            self.assertIn(f'src="/matrix-rat/{early.name}"', tag)
            self.assertIn(post_build.sri(early.read_bytes()), tag)
            self.assertLess(html.index(tag), html.index("stylesheet"))
            self.assertIn(early.name, (stage / "sw.js").read_text(encoding="utf-8"))

            late = html.replace(tag, "").replace("</head>", f"{tag}</head>")
            index.write_text(late, encoding="utf-8")
            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            self.assertIn("is not the first script, ahead of the stylesheet", "\n".join(errors))

            for word in ("defer", "async", 'type="module"'):
                index.write_text(html.replace("<script src=", f"<script {word} src=", 1), encoding="utf-8")
                ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
                self.assertFalse(ok, word)
                self.assertIn("must be a plain script that blocks", "\n".join(errors), word)

    def test_early_script_sets_only_colours_it_kept(self) -> None:
        """web/early.js: the theme's colours before the first paint, whatever is stored."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        harness = r"""
const assert = require("assert");
const vm = require("vm");

const run = ({ kept = {}, light = false, storage } = {}) => {
  const props = {};
  const metas = { "theme-color-dark": "#16161d", "theme-color-light": "#f4f1ea" };
  const localStorage = { getItem: (key) => (Object.hasOwn(kept, key) ? kept[key] : null) };
  const context = {
    matchMedia: (query) => {
      assert.strictEqual(query, "(prefers-color-scheme: light)");
      return { matches: light };
    },
    document: {
      documentElement: { style: { setProperty: (name, value) => { props[name] = value; } } },
      getElementById: (id) => (id in metas
        ? { setAttribute: (name, value) => { assert.strictEqual(name, "content"); metas[id] = value; } }
        : null),
    },
  };
  if (storage === "refused") {
    Object.defineProperty(context, "localStorage", { get() { throw new Error("SecurityError"); } });
  } else {
    context.localStorage = localStorage;
  }
  vm.runInNewContext(process.env.EARLY_JS, context);
  return { props, bars: Object.values(metas).join(" ") };
};
const LIGHT = "light #f4f1ea #e9e5da #dcd6c6 #000000 #6b665b - #24476b #f4f1ea #7d5f0e";
const DARK = "dark #16161d #1f1f28 #2a2a37 #dcd7ba #727169 #54546d #7fb4ca #16161d #e6c384";
const both = { "mr.page_colors.dark": LIGHT, "mr.page_colors.light": DARK };

// Each system's own line, all but what the theme leaves to the page.
let page = run({ kept: both });
assert.deepStrictEqual(page.props, {
  "--mr-bg": "#f4f1ea", "--mr-surface": "#e9e5da", "--mr-surface-high": "#dcd6c6",
  "--mr-fg": "#000000", "--mr-muted": "#6b665b", "--mr-primary": "#24476b",
  "--mr-on-primary": "#f4f1ea", "--mr-accent": "#7d5f0e", "color-scheme": "light",
});
assert.strictEqual(page.bars, "#f4f1ea #f4f1ea");
page = run({ kept: both, light: true });
assert.strictEqual(page.props["--mr-bg"], "#16161d");
assert.strictEqual(page.props["--mr-outline"], "#54546d");
assert.strictEqual(page.props["color-scheme"], "dark");
assert.strictEqual(page.bars, "#16161d #16161d");

// The browser's bars without a background take the surface, and without both stay.
page = run({ kept: { "mr.page_colors.dark": "- - #1f1f28 - - - - - - -" } });
assert.deepStrictEqual(page.props, { "--mr-surface": "#1f1f28" });
assert.strictEqual(page.bars, "#1f1f28 #1f1f28");
const untouched = { props: {}, bars: "#16161d #f4f1ea" };
assert.deepStrictEqual(run({ kept: { "mr.page_colors.dark": "- - - - - - - - - -" } }), untouched);

// Nothing kept, nothing allowed, and anything that is not such a line.
assert.deepStrictEqual(run(), untouched);
assert.deepStrictEqual(run({ storage: "refused" }), untouched);
for (const wrong of [
  "", "light", LIGHT + " #000000", LIGHT + "\n", "\n" + LIGHT, LIGHT.replace("light", "blue"),
  LIGHT.replace("#f4f1ea", "red"), LIGHT.replace("#f4f1ea", "#F4F1EA"),
  LIGHT.replace("#f4f1ea", "#fff"), LIGHT.replace("#f4f1ea", "url(https://example.org)"),
  LIGHT.replaceAll(" ", "  "), LIGHT.replace("-", "var(--mr-bg)"),
]) {
  assert.deepStrictEqual(run({ kept: { "mr.page_colors.dark": wrong } }), untouched, JSON.stringify(wrong));
}
"""
        early = (REPO_ROOT / "web" / "early.js").read_text(encoding="utf-8")
        res = subprocess.run(
            [node, "-e", harness],
            capture_output=True,
            text=True,
            env=dict(os.environ, EARLY_JS=early),
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")

    def test_check_dist_rejects_parent_traversal_and_absolute_manifest_icon(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            stage = self._make_built_stage(base)
            # Put a real file outside dist to prove resolution rejects escaping paths even if they exist.
            (base / "outside.css").write_text("body{}\n", encoding="utf-8")
            (base / "outside.png").write_bytes(VALID_PNG)

            index = stage / "index.html"
            index.write_text(
                index.read_text(encoding="utf-8").replace(
                    'href="fonts/DejaVuSansMono.woff2"',
                    'href="../outside.css"',
                ),
                encoding="utf-8",
            )
            manifest_path = stage / "manifest.webmanifest"
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            manifest["icons"][0]["src"] = "../outside.png"
            manifest["icons"][1]["src"] = "/icons/icon-512.png"
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

            ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("<link href> points outside dist/public URL: ../outside.css", joined)
            self.assertIn("manifest icon missing or unsafe in dist: '../outside.png'", joined)
            self.assertIn("manifest icon missing or unsafe in dist: '/icons/icon-512.png'", joined)

    def test_check_dist_detects_unlisted_file_and_tampered_sums(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            (stage / "stray.txt").write_text("oops", encoding="utf-8")
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("unlisted file in dist: stray.txt", joined)
            self.assertIn("file missing from SHA256SUMS: stray.txt", joined)

            (stage / "stray.txt").unlink()
            # Tamper with manifest after sw.js and sums were written.
            (stage / "manifest.webmanifest").write_text(
                (stage / "manifest.webmanifest").read_text(encoding="utf-8") + " ",
                encoding="utf-8",
            )
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("SHA256SUMS mismatch for manifest.webmanifest", joined)
            self.assertIn("sw.js SRI mismatch for manifest.webmanifest", joined)

    def test_check_dist_detects_unfilled_or_missing_sw_js(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            stage = self._make_built_stage(Path(td))
            (stage / "sw.js").write_text(SW_TEMPLATE, encoding="utf-8")
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("unfilled post_build placeholders", "\n".join(errors))

            (stage / "sw.js").unlink()
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("missing required file: sw.js", "\n".join(errors))

    def test_check_dist_detects_debug_exports_and_leaked_paths(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            # Inject forbidden debug export and leaked /home/ path into wasm BEFORE post_build
            # so sw.js and HTML SRIs stay clean and isolate the debug/path errors.
            wasm_file = stage / "matrix-rat-web-12345678_bg.wasm"
            wasm_file.write_bytes(
                make_wasm(
                    payload=b"\x00" * (120 * 1024)
                    + b"smoke_download\x00test_crash_hook\x00play_worker_scenario\x00"
                    + b"/home/alice/src/lib.rs\x00"
                )
            )
            html_file = stage / "index.html"
            old_sri = post_build.sri(VALID_WASM)
            new_sri = post_build.sri(wasm_file.read_bytes())
            html_file.write_text(
                html_file.read_text(encoding="utf-8").replace(old_sri, new_sri),
                encoding="utf-8",
            )
            post_build.run_post_build(stage, root, fake_build_env(root))
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("debug/test symbol smoke_download", joined)
            self.assertIn("debug/test symbol test_crash_hook", joined)
            self.assertIn("debug/test symbol worker_scenario", joined)
            self.assertIn("leaked local path (/home/)", joined)
            # Never echo the private path itself.
            self.assertNotIn("/home/alice", joined)

    def test_check_dist_leaked_paths_need_a_path_boundary(self) -> None:
        # Run 11: as root (HOME=/root) the check flagged vodozemac's src/olm/session/root_key.rs.
        cases = [
            (b"vodozemac-0.11.2/src/olm/session/root_key.rs\x00/run/actions-x\x00", True),
            (b"/root/.cargo/registry/src/x.rs\x00", False),
            (b"/run/act/workflow/envs.txt\x00", False),
            (b"cd /root\x00", False),
            # A deep path packed against the next string (wasm .rodata has no NULs) still counts.
            (b"/workspace/someone/matrix-ratengine/src/lib.rs", False),
        ]
        for extra, clean in cases:
            with self.subTest(extra=extra[:30]), tempfile.TemporaryDirectory() as td:
                root = Path(td) / "repo"
                stage = Path(td) / "dist"
                make_fake_repo(root)
                make_staged_site(stage)
                wasm_file = stage / "matrix-rat-web-12345678_bg.wasm"
                wasm_file.write_bytes(make_wasm(payload=b"\x00" * (120 * 1024) + extra))
                html_file = stage / "index.html"
                html_file.write_text(
                    html_file.read_text(encoding="utf-8").replace(
                        post_build.sri(VALID_WASM), post_build.sri(wasm_file.read_bytes())
                    ),
                    encoding="utf-8",
                )
                post_build.run_post_build(stage, root, fake_build_env(root))
                check_dist.write_sums(stage)
                with mock.patch.dict(os.environ, {"HOME": "/root"}):
                    ok, errors, _ = check_dist.check_dist(
                        stage, require_sums=True, forbid_paths=["/run/act", "/workspace/someone/matrix-rat"]
                    )
                leaks = [e for e in errors if "leaked local path" in e]
                self.assertEqual(leaks == [], clean, msg="\n".join(errors))

    def test_check_dist_detects_inline_handler(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            html_file = stage / "index.html"
            html = html_file.read_text(encoding="utf-8")
            html = html.replace('<div id="bar"></div>', '<div id="bar" onclick="alert(1)"></div>')
            html_file.write_text(html, encoding="utf-8")
            post_build.run_post_build(stage, root, fake_build_env(root))
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("inline event handler attribute onclick", "\n".join(errors))

    def test_post_build_ignores_nix_source_date_epoch(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            post_build.run_post_build(
                stage,
                root,
                {
                    "TRUNK_PUBLIC_URL": "/matrix-rat/",
                    "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4",
                    "MATRIX_RAT_SYNTAXES_PACKDUMP": str(root / "fake-syntaxes.packdump"),
                    "SOURCE_DATE_EPOCH": "315532800",
                },
            )
            html = (stage / "index.html").read_text(encoding="utf-8")
            self.assertNotIn("1980-01-01", html)
            self.assertRegex(html, r'<meta name="build-time" content="20\d{2}-\d{2}-\d{2}T\d{2}:\d{2}Z" />')

    def test_check_dist_rejects_dirty_build(self) -> None:
        ok, errors, _ = self._build_and_check(
            {"MATRIX_RAT_BUILD_COMMIT": "1a2b3c4+dirty"},
            no_preview=True,
        )
        self.assertFalse(ok)
        self.assertIn("+dirty", "\n".join(errors))

    def test_check_dist_rejects_git_control_files_anywhere(self) -> None:
        for name in (".gitattributes", ".gitignore", ".gitmodules", ".lfsconfig"):
            with self.subTest(name=name, location="root"):
                with tempfile.TemporaryDirectory() as td:
                    stage = self._make_built_stage(Path(td))
                    (stage / name).write_text("* text=auto\n", encoding="utf-8")
                    ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
                    self.assertFalse(ok)
                    self.assertIn(f"git control path is not allowed in dist: {name}", "\n".join(errors))
            with self.subTest(name=name, location="subdir"):
                with tempfile.TemporaryDirectory() as td:
                    stage = self._make_built_stage(Path(td))
                    (stage / "icons" / name).write_text("* filter=lfs\n", encoding="utf-8")
                    ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
                    self.assertFalse(ok)
                    self.assertIn(
                        f"git control path is not allowed in dist: icons/{name}",
                        "\n".join(errors),
                    )
            with self.subTest(name=name, location="dir"):
                with tempfile.TemporaryDirectory() as td:
                    stage = self._make_built_stage(Path(td))
                    (stage / name).mkdir()
                    ok, errors, _ = check_dist.check_dist(stage, require_sums=False)
                    self.assertFalse(ok)
                    self.assertIn(f"git control path is not allowed in dist: {name}", "\n".join(errors))

    def test_check_dist_enforces_default_20_mib_wasm_limit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            root = base / "repo"
            stage = base / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            # Grow wasm just past the 20.0 MiB default limit and re-sync HTML/SW/sums.
            oversize_wasm = make_wasm(payload=b"\x00" * (20 * 1024 * 1024))
            wasm_file = stage / "matrix-rat-web-12345678_bg.wasm"
            wasm_file.write_bytes(oversize_wasm)
            html_file = stage / "index.html"
            html_file.write_text(
                html_file.read_text(encoding="utf-8").replace(
                    post_build.sri(VALID_WASM),
                    post_build.sri(oversize_wasm),
                ),
                encoding="utf-8",
            )
            post_build.run_post_build(stage, root, fake_build_env(root))
            check_dist.write_sums(stage)

            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("wasm exceeds size limit", "\n".join(errors))
            self.assertIn("> 20.0 MiB", "\n".join(errors))

            # Raising the limit explicitly allows the 20+ MiB build.
            ok_higher, errors_higher, _ = check_dist.check_dist(
                stage, max_wasm_mib=21.0, require_sums=True
            )
            self.assertTrue(ok_higher, msg="\n".join(errors_higher))

            # CLI default also enforces 20.0 MiB.
            import contextlib
            import io

            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(check_dist.main([str(stage), "--require-sums"]), 1)


class MaskableIconTests(unittest.TestCase):
    def test_maskable_icon_stays_within_80_percent_safe_circle(self) -> None:
        icon_path = REPO_ROOT / "web" / "assets" / "icons" / "icon-maskable-512.png"
        w, h, bpp, rows = decode_png_rgb(icon_path)
        self.assertEqual((w, h), (512, 512))
        cx = (w - 1) / 2.0
        cy = (h - 1) / 2.0
        safe_radius = 0.4 * w
        # Vertical background gradient runs from #1f1f28 (31, 31, 40) to #16161d (22, 22, 29).
        tolerance = 3
        for y in range(h):
            bg = (rows[y][0], rows[y][1], rows[y][2])
            self.assertTrue(
                20 <= bg[0] <= 34 and 20 <= bg[1] <= 34 and 27 <= bg[2] <= 43,
                msg=f"row {y} edge pixel {bg} outside expected dark background gradient",
            )
            row = rows[y]
            for x in range(w):
                if math.hypot(x - cx, y - cy) <= safe_radius:
                    continue
                off = x * bpp
                diff = max(
                    abs(row[off] - bg[0]),
                    abs(row[off + 1] - bg[1]),
                    abs(row[off + 2] - bg[2]),
                )
                self.assertLessEqual(
                    diff,
                    tolerance,
                    msg=f"maskable icon foreground pixel at ({x}, {y}) outside 80% safe circle "
                    f"(rgb={(row[off], row[off+1], row[off+2])}, bg={bg})",
                )


def parse_sfnt_cmap(ttf_bytes: bytes) -> set[int]:
    """Parses SFNT `cmap` format 4 and format 12 Unicode subtables from a TTF/OTF buffer."""
    if len(ttf_bytes) < 12:
        raise ValueError("SFNT buffer too short")
    num_tables = struct.unpack_from(">H", ttf_bytes, 4)[0]
    if len(ttf_bytes) < 12 + num_tables * 16:
        raise ValueError("SFNT table directory truncated")
    cmap_off: int | None = None
    cmap_len = 0
    for i in range(num_tables):
        tag, _, off, length = struct.unpack_from(">4sIII", ttf_bytes, 12 + i * 16)
        if tag == b"cmap":
            cmap_off = off
            cmap_len = length
            break
    if cmap_off is None or cmap_off + 4 > len(ttf_bytes) or cmap_off + cmap_len > len(ttf_bytes):
        raise ValueError("missing or truncated cmap table")
    num_subtables = struct.unpack_from(">H", ttf_bytes, cmap_off + 2)[0]
    if cmap_off + 4 + num_subtables * 8 > len(ttf_bytes):
        raise ValueError("truncated cmap subtable directory")
    codepoints: set[int] = set()
    for i in range(num_subtables):
        pid, eid, sub_off = struct.unpack_from(">HHI", ttf_bytes, cmap_off + 4 + i * 8)
        if not (pid == 0 or (pid == 3 and eid in (1, 10))):
            continue
        off = cmap_off + sub_off
        if off + 4 > len(ttf_bytes):
            raise ValueError("truncated cmap subtable header")
        fmt = struct.unpack_from(">H", ttf_bytes, off)[0]
        if fmt == 4:
            if off + 14 > len(ttf_bytes):
                raise ValueError("truncated cmap format 4 header")
            seg_count_x2 = struct.unpack_from(">H", ttf_bytes, off + 6)[0]
            seg_count = seg_count_x2 // 2
            arrays_start = off + 14
            arrays_end = arrays_start + 2 + 8 * seg_count
            if arrays_end > len(ttf_bytes):
                raise ValueError("truncated cmap format 4 arrays")
            end_codes = struct.unpack_from(f">{seg_count}H", ttf_bytes, arrays_start)
            start_codes = struct.unpack_from(
                f">{seg_count}H", ttf_bytes, arrays_start + 2 + 2 * seg_count
            )
            id_deltas = struct.unpack_from(
                f">{seg_count}h", ttf_bytes, arrays_start + 2 + 4 * seg_count
            )
            id_range_offsets = struct.unpack_from(
                f">{seg_count}H", ttf_bytes, arrays_start + 2 + 6 * seg_count
            )
            id_range_base = arrays_start + 2 + 6 * seg_count
            for idx in range(seg_count):
                sc = start_codes[idx]
                ec = end_codes[idx]
                delta = id_deltas[idx]
                ro = id_range_offsets[idx]
                if sc == 0xFFFF and ec == 0xFFFF:
                    continue
                for cp in range(sc, ec + 1):
                    if ro == 0:
                        gid = (cp + delta) & 0xFFFF
                    else:
                        g_off = id_range_base + idx * 2 + ro + (cp - sc) * 2
                        if g_off + 2 > len(ttf_bytes):
                            raise ValueError("truncated cmap format 4 glyphIdArray")
                        gid = struct.unpack_from(">H", ttf_bytes, g_off)[0]
                        if gid != 0:
                            gid = (gid + delta) & 0xFFFF
                    if gid != 0:
                        codepoints.add(cp)
        elif fmt == 12:
            if off + 16 > len(ttf_bytes):
                raise ValueError("truncated cmap format 12 header")
            n_groups = struct.unpack_from(">I", ttf_bytes, off + 12)[0]
            if off + 16 + n_groups * 12 > len(ttf_bytes):
                raise ValueError("truncated cmap format 12 groups")
            for g in range(n_groups):
                sc, ec, start_gid = struct.unpack_from(">III", ttf_bytes, off + 16 + g * 12)
                for cp in range(sc, ec + 1):
                    if start_gid + (cp - sc) != 0:
                        codepoints.add(cp)
    return codepoints


def _build_synthetic_ttf(fmt4_ranges: list[tuple[int, int, int]], fmt12_groups: list[tuple[int, int, int]]) -> bytes:
    """Builds a minimal valid SFNT binary containing a `cmap` table with format 4 and 12 subtables."""
    # Format 4 subtable: endCount, reservedPad, startCount, idDelta, idRangeOffset (with sentinel 0xFFFF).
    segs = [*fmt4_ranges, (0xFFFF, 0xFFFF, 1)]
    seg_count = len(segs)
    fmt4_len = 14 + 2 + 8 * seg_count
    fmt4 = bytearray()
    fmt4 += struct.pack(">HHHHHHH", 4, fmt4_len, 0, seg_count * 2, 0, 0, 0)
    for _, ec, _ in segs:
        fmt4 += struct.pack(">H", ec)
    fmt4 += struct.pack(">H", 0)
    for sc, _, _ in segs:
        fmt4 += struct.pack(">H", sc)
    for _, _, delta in segs:
        fmt4 += struct.pack(">h", delta)
    for _ in segs:
        fmt4 += struct.pack(">H", 0)

    fmt12_len = 16 + 12 * len(fmt12_groups)
    fmt12 = bytearray(struct.pack(">HHIII", 12, 0, fmt12_len, 0, len(fmt12_groups)))
    for sc, ec, gid in fmt12_groups:
        fmt12 += struct.pack(">III", sc, ec, gid)

    sub_off_4 = 4 + 2 * 8
    sub_off_12 = sub_off_4 + len(fmt4)
    cmap = (
        struct.pack(">HH", 0, 2)
        + struct.pack(">HHI", 3, 1, sub_off_4)
        + struct.pack(">HHI", 3, 10, sub_off_12)
        + bytes(fmt4)
        + bytes(fmt12)
    )
    table_off = 12 + 16
    sfnt_header = struct.pack(">IHHHH", 0x00010000, 1, 16, 0, 0)
    table_record = struct.pack(">4sIII", b"cmap", 0, table_off, len(cmap))
    return sfnt_header + table_record + cmap


_RUST_TOKEN_RE = re.compile(
    r"//[^\n]*"
    r"|/\*(?:[^*]|\*(?!/))*\*/"
    r'|"((?:[^"\\]|\\.)*)"'
    r"|'(?:([^'\\])|\\(['\"\\nrt0]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}))'"
)

_INLINE_TESTS_RE = re.compile(
    r"^\s*#\[cfg\(test\)\]\s*\n\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+tests\s*\{",
    re.MULTILINE,
)
_MOD_DECL_RE = re.compile(
    r"^((?:[ \t]*(?:#\[[^\n]*\]|//[^\n]*)\n)*)"
    r"[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;",
    re.MULTILINE,
)
_TEST_OR_FUZZ_ANY_RE = re.compile(
    r'any\(\s*(?:test\s*,\s*feature\s*=\s*"fuzzing"|feature\s*=\s*"fuzzing"\s*,\s*test)\s*\)'
)


def _is_test_only_cfg(attrs: str) -> bool:
    for cfg in re.findall(r"#\[cfg\(([^\n]*)\)\]", attrs):
        c = cfg.strip()
        if c == "test" or _TEST_OR_FUZZ_ANY_RE.fullmatch(c):
            return True
        if c.startswith("all(") and c.endswith(")"):
            inner = re.sub(r"(?:not|any)\([^)]*\)", "", c[4:-1])
            if re.search(r"\btest\b", inner):
                return True
    return False


def _test_only_modules_in(paths: list[Path]) -> tuple[set[Path], set[Path]]:
    """Finds the `.rs` files and module directories that one of `paths` declares only for tests/fuzzing."""
    skip_files: set[Path] = set()
    skip_dirs: set[Path] = set()
    for path in paths:
        src = path.read_text(encoding="utf-8")
        inline_tests = _INLINE_TESTS_RE.search(src)
        if inline_tests:
            src = src[: inline_tests.start()]
        home = path.parent if path.name == "mod.rs" else path.with_suffix("")
        seen: dict[str, list[bool]] = {}
        for attrs, name in _MOD_DECL_RE.findall(src):
            seen.setdefault(name, []).append(_is_test_only_cfg(attrs))
        for name, test_flags in seen.items():
            if all(test_flags):
                skip_files.add(home / f"{name}.rs")
                skip_dirs.add(home / name)
    return skip_files, skip_dirs


def _ui_production_files(ui_dir: Path, extra_files: tuple[Path, ...] = ()) -> list[Path]:
    """Takes every `*.rs` below `ui_dir`, and `extra_files` with every one in the folder of each
    (`modal.rs` and `modal/`), and excludes only test/fuzz modules (and their sub-trees).

    Walking all files and subtracting test modules fails loudly on a missed rule (a test glyph
    shows up as missing from the font) rather than silently checking fewer production files.
    """
    paths = sorted(ui_dir.rglob("*.rs"))
    for extra in extra_files:
        paths += [extra, *sorted(extra.with_suffix("").rglob("*.rs"))]
    skip_files, skip_dirs = _test_only_modules_in(paths)
    return [
        p
        for p in paths
        if p not in skip_files and not any(parent in skip_dirs for parent in p.parents)
    ]


def scan_ui_non_ascii_glyphs(ui_dir: Path, extra_files: tuple[Path, ...] = ()) -> set[str]:
    """Scans non-test UI string/char literals across `ui_dir` (all sub-folders) and `extra_files`
    (with their folders)."""
    glyphs: set[str] = set()
    for path in _ui_production_files(ui_dir, extra_files):
        src = path.read_text(encoding="utf-8")
        # The inline test module may be visible to the crate (`pub(crate) mod tests`: its fixtures
        # serve other modules' tests).
        test_mod = _INLINE_TESTS_RE.search(src)
        if test_mod:
            src = src[: test_mod.start()]
        for tok in _RUST_TOKEN_RE.finditer(src):
            lit = tok.group(1) or tok.group(2)
            if not lit and tok.group(3):
                lit = "\\" + tok.group(3)
            if not lit:
                continue
            decoded = re.sub(r"\\u\{([0-9a-fA-F]+)\}", lambda m: chr(int(m.group(1), 16)), lit)
            for ch in decoded:
                if ord(ch) >= 128 and unicodedata.category(ch) not in ("Cf", "Mn", "Zs"):
                    glyphs.add(ch)
    return glyphs


def scan_engine_ui_non_ascii_glyphs() -> set[str]:
    """Scans non-test UI string/char literals in `engine/src/{ui/,keybar,images/store,manage,modal}`."""
    src_root = REPO_ROOT / "engine" / "src"
    return scan_ui_non_ascii_glyphs(
        src_root / "ui",
        (
            src_root / "keybar.rs",
            src_root / "images" / "store.rs",
            src_root / "manage.rs",
            src_root / "modal.rs",
        ),
    )


class BundledFontGlyphTests(unittest.TestCase):
    CORE_REQUIRED_UI_GLYPHS = frozenset("●◌○✕➤≡·›←↑↓→▀▄█─│╭╮╰╯▸▾⌕▶■✓✗×¹²³⁴⁵⁶⁷⁸⁹⁰◂")
    # Glyphs absent from DejaVu Sans Mono 2.37 that intentionally rely on system fallback
    # (braille spinner, trigrams U+2630 ☰, and OS emoji / pictographs).
    KNOWN_SYSTEM_FALLBACK_GLYPHS = frozenset(
        "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"
        "☰"
        "✅🎉🎤👀👍💬📊📎🔊🔥🖼😀😂😢😮🙂🙏"
    )
    PINNED_WOFF2_SHA256 = {
        "DejaVuSansMono.woff2": "7720ec4be60e15a9e55bfce7298f39e5c39f2d6c2ee824cde39134e514bec923",
        "DejaVuSansMono-Bold.woff2": "c4be6617a205e0e9cd312d5f3542e1edcf6cc745fe10c63f320f7f6d02c78493",
    }

    def test_sfnt_cmap_parser_handles_format_4_and_12(self) -> None:
        ttf = _build_synthetic_ttf(
            fmt4_ranges=[(0x0041, 0x0043, -64), (0x25CF, 0x25CF, -9600)],
            fmt12_groups=[(0x1F600, 0x1F602, 50)],
        )
        cps = parse_sfnt_cmap(ttf)
        self.assertTrue({0x41, 0x42, 0x43, 0x25CF, 0x1F600, 0x1F601, 0x1F602}.issubset(cps))
        self.assertNotIn(0x44, cps)
        with self.assertRaises(ValueError):
            parse_sfnt_cmap(b"not-a-font")

    def test_ui_glyph_scan_follows_subfolders_and_skips_cfg_test_modules(self) -> None:
        with tempfile.TemporaryDirectory() as td_str:
            ui_dir = Path(td_str) / "ui"
            (ui_dir / "timeline").mkdir(parents=True)
            (ui_dir / "roominfo" / "deep").mkdir(parents=True)
            (ui_dir / "tests" / "sub").mkdir(parents=True)
            (ui_dir / "mod.rs").write_text(
                'mod timeline;\n'
                'mod roominfo;\n'
                '#[cfg(test)]\n'
                'pub(crate) mod dual;\n'
                '#[cfg(not(test))]\n'
                'mod dual;\n'
                '#[cfg(test)]\n'
                'mod secret_helper;\n'
                '#[cfg(all(not(target_family = "wasm"), test))]\n'
                'mod desktop_only_checks;\n'
                '#[cfg(any(test, feature = "fuzzing"))]\n'
                'mod fuzz_only;\n'
                '#[cfg(any(test, target_family = "wasm"))]\n'
                'mod wasm_prod;\n'
                '#[cfg(all(any(test, target_family = "wasm"), unix))]\n'
                'mod wasm_or_test_unix;\n'
                '#[cfg(test)]\n'
                'mod tests;\n',
                encoding="utf-8",
            )
            (ui_dir / "timeline.rs").write_text("mod notes;\n", encoding="utf-8")
            (ui_dir / "timeline" / "notes.rs").write_text(
                'const BAR: &str = "┊ ";\n'
                '#[cfg(test)]\n'
                'mod tests {\n'
                '    const TEST_ONLY: &str = "☃";\n'
                '}\n',
                encoding="utf-8",
            )
            (ui_dir / "roominfo" / "mod.rs").write_text(
                "mod deep;\n#[cfg(test)]\nmod fixtures;\n",
                encoding="utf-8",
            )
            (ui_dir / "roominfo" / "deep" / "mod.rs").write_text(
                'const LEAF: &str = "◈";\n',
                encoding="utf-8",
            )
            (ui_dir / "roominfo" / "fixtures.rs").write_text(
                'const SKIP: &str = "☠";\n',
                encoding="utf-8",
            )
            # Files below a #[cfg(test)] module (declared without #[cfg] inside ui/tests/mod.rs)
            # must be skipped too.
            (ui_dir / "tests" / "mod.rs").write_text("mod popups;\nmod sub;\n", encoding="utf-8")
            (ui_dir / "tests" / "popups.rs").write_text('const NOPE_POPUP: &str = "♜";\n', encoding="utf-8")
            (ui_dir / "tests" / "sub" / "mod.rs").write_text('const NOPE_SUB: &str = "♞";\n', encoding="utf-8")
            (ui_dir / "dual.rs").write_text('const DUAL: &str = "◇";\n', encoding="utf-8")
            (ui_dir / "secret_helper.rs").write_text('const NOPE: &str = "☢";\n', encoding="utf-8")
            (ui_dir / "desktop_only_checks.rs").write_text(
                'const NOPE2: &str = "☣";\n',
                encoding="utf-8",
            )
            (ui_dir / "fuzz_only.rs").write_text('const NOPE3: &str = "☤";\n', encoding="utf-8")
            (ui_dir / "wasm_prod.rs").write_text('const WASM: &str = "◉";\n', encoding="utf-8")
            (ui_dir / "wasm_or_test_unix.rs").write_text(
                'const WASM_UNIX: &str = "◎";\n',
                encoding="utf-8",
            )

            glyphs = scan_ui_non_ascii_glyphs(ui_dir)
            self.assertEqual(glyphs, {"┊", "◈", "◇", "◉", "◎"})

    def test_ui_glyph_scan_takes_a_file_beside_ui_with_its_folder(self) -> None:
        with tempfile.TemporaryDirectory() as td_str:
            src = Path(td_str)
            (src / "ui").mkdir()
            (src / "modal" / "login").mkdir(parents=True)
            (src / "modal.rs").write_text(
                'mod login;\nconst HEAD: &str = "◈";\n#[cfg(test)]\npub(crate) mod tests;\n',
                encoding="utf-8",
            )
            (src / "modal" / "tests.rs").write_text('const NOPE: &str = "☢";\n', encoding="utf-8")
            (src / "modal" / "login.rs").write_text(
                'const BUTTON: &str = "◇";\n#[cfg(test)]\nmod tests;\n', encoding="utf-8"
            )
            (src / "modal" / "login" / "tests.rs").write_text(
                'const NOPE: &str = "☣";\n', encoding="utf-8"
            )
            (src / "keybar.rs").write_text('const KEY: &str = "◎";\n', encoding="utf-8")

            glyphs = scan_ui_non_ascii_glyphs(src / "ui", (src / "modal.rs", src / "keybar.rs"))
            self.assertEqual(glyphs, {"◈", "◇", "◎"})

    def test_bundled_fonts_cover_ui_glyphs(self) -> None:
        fonts_dir = REPO_ROOT / "web" / "assets" / "fonts"
        scanned = scan_engine_ui_non_ascii_glyphs()
        self.assertTrue(scanned, "expected non-ASCII glyphs scanned from engine UI sources")
        self.assertIn("┊", scanned, "expected U+250A from engine/src/ui/timeline/notes.rs")
        self.assertNotIn("漢", scanned, "cfg(test) ui/jumbo/tests.rs must not be scanned")

        unexpected_fallbacks = scanned & self.KNOWN_SYSTEM_FALLBACK_GLYPHS
        self.assertTrue(unexpected_fallbacks, "expected known fallback glyphs in engine UI scan")
        required = set(self.CORE_REQUIRED_UI_GLYPHS) | (scanned - self.KNOWN_SYSTEM_FALLBACK_GLYPHS)
        # Every scanned non-ASCII UI glyph must be either required in DejaVuSansMono or explicitly
        # listed in KNOWN_SYSTEM_FALLBACK_GLYPHS.
        self.assertEqual(
            scanned - required - self.KNOWN_SYSTEM_FALLBACK_GLYPHS,
            set(),
        )

        woff2_decompress = shutil.which("woff2_decompress")
        for filename, expected_sha256 in self.PINNED_WOFF2_SHA256.items():
            path = fonts_dir / filename
            data = path.read_bytes()
            self.assertTrue(data.startswith(b"wOF2"), f"{filename}: invalid WOFF2 magic")
            actual_sha256 = hashlib.sha256(data).hexdigest()
            self.assertEqual(
                actual_sha256,
                expected_sha256,
                f"{filename}: SHA-256 changed; re-verify glyph coverage under woff2_decompress",
            )

        if woff2_decompress is None:
            return

        with tempfile.TemporaryDirectory() as td_str:
            td = Path(td_str)
            for filename in self.PINNED_WOFF2_SHA256:
                dst = td / filename
                shutil.copy2(fonts_dir / filename, dst)
                subprocess.run(
                    [woff2_decompress, str(dst)],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE,
                )
                ttf_path = dst.with_suffix(".ttf")
                cps = parse_sfnt_cmap(ttf_path.read_bytes())
                missing = sorted(
                    f"U+{ord(ch):04X} ({ch})" for ch in required if ord(ch) not in cps
                )
                self.assertEqual(
                    missing,
                    [],
                    f"{filename} missing required UI glyphs: {', '.join(missing)}",
                )
                unexpectedly_present = sorted(
                    f"U+{ord(ch):04X} ({ch})"
                    for ch in self.KNOWN_SYSTEM_FALLBACK_GLYPHS
                    if ord(ch) in cps
                )
                self.assertEqual(
                    unexpectedly_present,
                    [],
                    f"{filename} now contains fallback-listed glyphs: {', '.join(unexpectedly_present)}",
                )


class TrunkWatchTests(unittest.TestCase):
    def test_trunk_watch_ignore_paths_exist_for_fresh_checkout(self) -> None:
        web_dir = REPO_ROOT / "web"
        cfg = tomllib.loads((web_dir / "Trunk.toml").read_text(encoding="utf-8"))
        ignore = cfg.get("watch", {}).get("ignore", [])
        self.assertIsInstance(ignore, list)
        self.assertTrue(ignore, "expected [watch] ignore entries in web/Trunk.toml")
        for expected in ("check", "shots", "tools"):
            self.assertIn(expected, ignore)
        for entry in ignore:
            self.assertNotIn(
                "__pycache__",
                entry,
                f"untracked bytecode directory in [watch].ignore breaks fresh trunk serve: {entry}",
            )
            path = web_dir / entry
            self.assertTrue(
                path.exists(),
                f"[watch].ignore path does not exist (trunk 0.21 canonicalizes at startup): {entry}",
            )
            path.resolve(strict=True)

        shots_ignore = (web_dir / "shots" / ".gitignore").read_text(encoding="utf-8").splitlines()
        self.assertIn("*", shots_ignore)
        self.assertIn("!.gitignore", shots_ignore)

        hooks = cfg.get("hooks", [])
        post_hooks = [h for h in hooks if h.get("stage") == "post_build"]
        self.assertEqual(len(post_hooks), 1)
        self.assertEqual(post_hooks[0].get("command"), "python3")
        self.assertEqual(
            post_hooks[0].get("command_arguments"),
            ["-I", "-B", "tools/post_build.py"],
        )


class SmokeScriptTests(unittest.TestCase):
    """web/check/smoke.sh, run on a copy beside stand-ins: `trunk` and check/crash-panic.sh
    are `sh` scripts that write down what they were given, and a browser or `node` that
    starts fails the test. Nothing is built and no browser runs."""

    def _run(self, td: Path, env_extra: dict[str, str]) -> tuple[subprocess.CompletedProcess, Path]:
        if shutil.which("bash") is None:
            self.skipTest("bash not in PATH")
        web = td / "web"
        (web / "check").mkdir(parents=True)
        shutil.copy2(REPO_ROOT / "web" / "check" / "smoke.sh", web / "check" / "smoke.sh")
        # The plain build is there, as `fury-smoke.sh` leaves it: it has no test hook.
        (web / "dist").mkdir()
        (web / "dist" / "index.html").write_text("<!doctype html>", encoding="utf-8")
        record = td / "record"
        record.mkdir()
        bin_dir = td / "bin"
        bin_dir.mkdir()
        scripts = {
            web / "check" / "crash-panic.sh": (
                '#!/bin/sh\n'
                'printf "%s\\n" "$SMOKE_DIST" > "$RECORD/crash-dist"\n'
                'printf "%s\\n" "$*" > "$RECORD/crash-args"\n'
                '[ -f "$SMOKE_DIST/index.html" ] && touch "$RECORD/crash-saw-build"\n'
                'exit "${FAKE_CRASH_RC:-0}"\n'
            ),
            bin_dir / "trunk": (
                '#!/bin/sh\n'
                'printf "%s\\n" "$*" > "$RECORD/trunk-args"\n'
                'while [ $# -gt 0 ]; do\n'
                '  if [ "$1" = --dist ]; then mkdir -p "$2" && touch "$2/index.html"; fi\n'
                '  shift\n'
                'done\n'
            ),
            bin_dir / "chromium": '#!/bin/sh\ntouch "$RECORD/browser"\nexit 1\n',
            bin_dir / "node": '#!/bin/sh\ntouch "$RECORD/node"\nexit 1\n',
        }
        for path, text in scripts.items():
            path.write_text(text, encoding="utf-8")
            path.chmod(0o755)
        env = {k: v for k, v in os.environ.items() if not k.startswith("SMOKE_")}
        env.update(
            PATH=f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}",
            RECORD=str(record),
            TMPDIR=str(td),
            **env_extra,
        )
        done = subprocess.run(
            ["bash", str(web / "check" / "smoke.sh"), str(td / "shots")],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        return done, record

    def test_the_crash_note_panic_part_alone_builds_the_hooked_page_and_runs_crash_panic(self) -> None:
        with tempfile.TemporaryDirectory() as td_str:
            done, record = self._run(Path(td_str), {"SMOKE_ONLY": "crash-note-panic"})
            self.assertEqual(done.returncode, 0, done.stderr)
            trunk_args = (record / "trunk-args").read_text(encoding="utf-8").split()
            for arg in ("build", "--release", "--locked", "--features", "test-crash-hook", "--dist"):
                self.assertIn(arg, trunk_args)
            self.assertEqual(trunk_args[trunk_args.index("--cargo-profile") + 1], "web")
            dist = (record / "crash-dist").read_text(encoding="utf-8").strip()
            self.assertEqual(trunk_args[trunk_args.index("--dist") + 1], dist)
            self.assertTrue((record / "crash-saw-build").exists(), "crash-panic.sh ran before the build")
            self.assertEqual((record / "crash-args").read_text(encoding="utf-8").strip(), str(Path(td_str) / "shots"))
            self.assertFalse(Path(dist).exists(), "the hooked build's temp dir was left behind")
            self.assertFalse((record / "browser").exists(), "a browser was started for the plain dist/")
            self.assertFalse((record / "node").exists(), "smoke.mjs ran on the plain dist/")

    def test_the_crash_note_panic_part_alone_fails_as_crash_panic_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td_str:
            done, record = self._run(
                Path(td_str), {"SMOKE_ONLY": "crash-note-panic", "FAKE_CRASH_RC": "1"}
            )
            self.assertEqual(done.returncode, 1, done.stderr)
            dist = (record / "crash-dist").read_text(encoding="utf-8").strip()
            self.assertFalse(Path(dist).exists(), "the hooked build's temp dir was left behind")

    def test_crash_panic_coming_back_with_its_build_is_not_sent_round_again(self) -> None:
        # check/crash-panic.sh runs smoke.sh again with SMOKE_DIST and SMOKE_ONLY set: that
        # run uses the dist it is given (missing here, so it stops) and builds nothing.
        with tempfile.TemporaryDirectory() as td_str:
            done, record = self._run(
                Path(td_str),
                {"SMOKE_ONLY": "crash-note-panic", "SMOKE_DIST": str(Path(td_str) / "given")},
            )
            self.assertEqual(done.returncode, 2, done.stderr)
            self.assertIn("build first", done.stderr)
            self.assertFalse((record / "trunk-args").exists())
            self.assertFalse((record / "crash-dist").exists())

    def test_the_crash_note_panic_part_in_a_list_is_refused_before_anything_starts(self) -> None:
        # Its steps need the hooked build: against dist/ every one of them would fail.
        for parts in ("voice,crash-note-panic", "crash-note-panic,voice", "voice,crash-note-panic,files"):
            with self.subTest(parts=parts), tempfile.TemporaryDirectory() as td_str:
                done, record = self._run(Path(td_str), {"SMOKE_ONLY": parts})
                self.assertEqual(done.returncode, 2, done.stderr)
                self.assertIn("ask for it alone", done.stderr)
                self.assertEqual(list(record.iterdir()), [], "something was started")

    @staticmethod
    def _smoke_sources() -> str:
        """The whole Chromium check: smoke.mjs, which lists the parts, and the files of smoke/."""
        check = REPO_ROOT / "web" / "check"
        files = [check / "smoke.mjs", *sorted((check / "smoke").rglob("*.mjs"))]
        return "\n".join(path.read_text(encoding="utf-8") for path in files)

    # How smoke.mjs asks whether a part runs; each of these ways also takes down the part's name.
    ASKS = re.compile(r'^if \((?:(?P<way>part|live|partByName)\(|partWith\("[^"]*", \w+, )"(?P<name>[^"]+)"\)\) await ', re.MULTILINE)

    @staticmethod
    def _smoke_file(name: str) -> str:
        return (REPO_ROOT / "web" / "check" / name).read_text(encoding="utf-8")

    def test_parallel_shards_partition_every_smoke_part_exactly_once(self) -> None:
        # The parts are listed in smoke.mjs. `oauth` needs a server that no whole run has.
        by_name = {m["name"] for m in self.ASKS.finditer(self._smoke_file("smoke.mjs")) if m["way"] == "partByName"}
        all_parts = {m["name"] for m in self.ASKS.finditer(self._smoke_file("smoke.mjs"))} - by_name - {"oauth"}
        shard_lists = re.findall(r'^SMOKE_SHARD_[A-Z0-9_]+="([^"]+)"$', self._smoke_file("smoke.sh"), re.MULTILINE)
        self.assertGreaterEqual(len(shard_lists), 3, "expected at least 3 parallel smoke shards")
        seen: list[str] = []
        for raw in shard_lists:
            seen.extend(p.strip() for p in raw.split(",") if p.strip())
        dupes = sorted({p for p in seen if seen.count(p) > 1})
        self.assertEqual(dupes, [], f"duplicate parts across smoke.sh shards: {dupes}")
        shard_set = set(seen)
        self.assertEqual(
            shard_set,
            all_parts,
            f"missing={sorted(all_parts - shard_set)} extra={sorted(shard_set - all_parts)}",
        )

    def test_every_smoke_part_is_asked_for_by_its_name(self) -> None:
        # A part behind a condition of its own (`if (sessionUrl && part("x"))`) would not be known
        # where the condition fails, and SMOKE_ONLY=x would then say that there is no such part.
        smoke_mjs = self._smoke_file("smoke.mjs")
        begun = [line for line in smoke_mjs.splitlines() if re.search(r"\bawait \w+\(\);", line)]
        asked = [line for line in begun if self.ASKS.match(line)]
        self.assertGreaterEqual(len(asked), 35, "expected the parts in smoke.mjs")
        others = [re.search(r"\bawait (\w+)\(\);", line)[1] for line in begun if line not in asked]
        # The first and the last step, and three parts that have several names: frozen-tab.mjs knows
        # them. Their first names are in the comments here.
        self.assertEqual(others, ["connect", "storeRace", "wakeCount", "wakeAgain", "wholeRun"])
        named = [name for names in re.findall(r"^// Only by name \(([^)]+)\)", smoke_mjs, re.MULTILINE) for name in names.split(", ")]
        self.assertEqual(named, ["store-race", "store-race-ungated", "wake-count", "wake-again"])
        for name in named:
            self.assertIn(f'"{name}"', self._smoke_file("smoke/frozen-tab.mjs"))

    def test_what_must_not_come_out_is_found_and_told_without_the_value(self) -> None:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        module = (REPO_ROOT / "web" / "check" / "looked-for.mjs").as_uri()
        harness = f"""
import assert from "node:assert/strict";
import {{ LookedFor }} from "{module}";
// (The Node of the repository's own checks is an old one.)
delete String.prototype.toWellFormed;
const key = "EsT1 aB2c dE3f gH4j kL5m nP6q rS7t uV8w xY9z Ab1C De2F Gh3J";
const groups = key.split(" ");
const noted = new LookedFor();
noted.recoveryKey(key);
noted.secret("password", "bobpass", undefined, null, "");
noted.kept({{ store: "mr-0123456789", tokens: {{ access: "tok/access+1" }}, user: "@ann:example.org", device: "ANNSDEVICE" }});
noted.answered(null);
const found = (...lines) => noted.inConsole(lines);

// Any two neighbouring groups of a key, whatever sign stands between them.
for (let at = 1; at < groups.length; at++) {{
  for (const between of [" ", "", "+", "%20", "%2B", "\\n", '","', "', '", " - "]) {{
    const two = groups[at - 1] + between + groups[at];
    assert.deepEqual(found("quiet", `before ${{two}} after`),
      [{{ kind: "key", length: two.length, line: "before … after" }}]);
  }}
}}
// The whole key and a part of it are one find each, and nothing is left of them in the line.
assert.deepEqual(found(`x${{key}}x`), [{{ kind: "key", length: 59, line: "x…x" }}]);
assert.deepEqual(found(`x${{groups.join("")}}x`), [{{ kind: "key", length: 48, line: "x…x" }}]);
assert.deepEqual(found(`x ${{groups.slice(3, 6).join(" ")}} x`), [{{ kind: "key", length: 9, line: "x … x" }}]);
// One group alone is no find, nor are two that do not stand next to each other.
for (const group of groups) assert.deepEqual(found(`a word with ${{group}} in it`), []);
assert.deepEqual(found(`${{groups[0]}} ${{groups[2]}}`), []);
assert.deepEqual(found(`${{groups[0]}} and ${{groups[1]}}`), []);
// The whole key as a list of its groups: one find, and none of them is left.
const listed = found(JSON.stringify(groups));
assert.deepEqual(listed.map((one) => [one.kind, one.line]), [["key", '["…"]']]);
assert.equal(noted.masked(`one ${{groups[4]}} stays`), `one ${{groups[4]}} stays`);

// Two values in one line are two finds, and neither shows the other.
assert.deepEqual(found("bobpass for ANNSDEVICE"), [
  {{ kind: "password", length: 7, line: "… for …" }},
  {{ kind: "device", length: 10, line: "… for …" }},
]);
// The addresses of the Matrix API name accounts and devices. A key and a token they must not
// hold, however they are written there.
const inAddresses = (address) => noted.inAddresses([address]).map((one) => [one.kind, one.length, one.line]);
assert.deepEqual(inAddresses("http://h/user/%40ann%3Aexample.org/ANNSDEVICE"), []);
assert.deepEqual(inAddresses(`http://h/?q=${{encodeURIComponent(groups.slice(1, 3).join(" "))}}`), [["key", 11, "http://h/?q=…"]]);
assert.deepEqual(inAddresses(`http://h/?${{new URLSearchParams({{ q: key }})}}`), [["key", 9, "http://h/?q=…"]]);
assert.deepEqual(inAddresses("http://h/?q=tok%2Faccess%2B1&u=%40ann%3Aexample.org"), [["token", 12, "http://h/?q=…&u=…"]]);

// Half of a character stands in an address as the sign for what cannot be shown.
const half = new LookedFor();
half.secret("password", "half\\ud83d and \\u{{1f600}}");
assert.deepEqual(half.inAddresses(["http://h/?q=half%EF%BF%BD%20and%20%F0%9F%98%80"]).map((one) => one.line), ["http://h/?q=…"]);

// A value that chance can find is told of, and one without a kind is not taken.
assert.deepEqual(noted.tooShort(), []);
noted.named("device", "ABCD");
assert.deepEqual(noted.tooShort(), ["device, 4 characters"]);
assert.throws(() => noted.secret("a-token-given-alone"), (error) => !error.message.includes("a-token"));
"""
        done = subprocess.run(
            [node, "--input-type=module", "-e", harness], capture_output=True, text=True, check=False
        )
        self.assertEqual(done.returncode, 0, msg=f"stdout={done.stdout}\nstderr={done.stderr}")

    def test_only_a_login_that_was_typed_waits_for_the_window_it_brings(self) -> None:
        # "Set up recovery" comes a moment after a new login, never after a reload or in another
        # tab. A check that does not wait for it types into it.
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        module = (REPO_ROOT / "web" / "check" / "smoke" / "driver" / "login.mjs").as_uri()
        harness = f"""
import assert from "node:assert/strict";
import {{ afterStart, fillInLogin, offersSeen, putAwayOffers }} from "{module}";
const [SET_UP, UNLOCK] = ["Set up recovery", "Unlock encrypted history"];
// A page that opens a window once its text was read twice; Esc closes it.
const pageWith = (offer) => {{
  const page = {{ name: "made up", reads: 0, closed: false }};
  const nothing = async () => true;
  return Object.assign(page, {{
    text: async () => (offer && !page.closed && ++page.reads > 2 ? `${{offer}}?` : (page.reads += offer ? 0 : 1, "1 Rooms")),
    key: async (name) => {{ if (name === "Escape") page.closed = true; }},
    waitText: nothing, waitGone: async () => page.closed, clearField: nothing, type: nothing, eval: async () => "http://h",
  }});
}};
const typed = async (offer, account) => {{
  const page = pageWith(offer);
  await fillInLogin(page, account, "a password");
  assert.equal(await afterStart(page, account, 1500), true);
  return page;
}};

assert.equal((await typed(SET_UP, "ann")).closed, true, "a login waits for its window");
// The same account in another tab: nothing comes, nothing is waited for, and nothing is unlearnt.
const tab = pageWith(null);
assert.equal(await afterStart(tab, "ann", 1500), true);
assert.equal(tab.reads, 1, "another tab does not wait");
assert.equal(offersSeen.get("ann"), SET_UP);
await typed(null, "ann");
assert.equal((await typed(SET_UP, "ann")).closed, true, "one login without the window does not end the waiting");

// A page waits once for each login that was typed into it.
const again = pageWith(null);
await fillInLogin(again, "ann", "a password");
await putAwayOffers(again, 0);
await afterStart(again, "ann", 1500);
assert.equal(again.reads, 2, "a reload after the login does not wait");

// An account that was offered nothing is not waited for again.
await typed(null, "bob");
assert.equal((await typed(null, "bob")).reads, 1, "nothing is known to come");
// One that is asked for its recovery key is asked at every start.
await typed(UNLOCK, "eve");
const reload = pageWith(UNLOCK);
await afterStart(reload, "eve", 1500);
assert.equal(reload.closed, true, "a reload waits for the question that comes at every start");
"""
        done = subprocess.run(
            [node, "--input-type=module", "-e", harness], capture_output=True, text=True, check=False
        )
        self.assertEqual(done.returncode, 0, msg=f"stdout={done.stdout}\nstderr={done.stderr}")

    def test_a_closed_page_says_nothing_after_the_check_that_closed_it(self) -> None:
        # A failed request counts for the check before it. The browser answers a closing before it has
        # passed on all that the page still had to say.
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        driver = (REPO_ROOT / "web" / "check" / "smoke" / "driver").as_uri()
        harness = f"""
import assert from "node:assert/strict";
import {{ ok }} from "{driver}/run.mjs";
import {{ connect }} from "{driver}/devtools.mjs";
import {{ networkLines }} from "{driver}/network.mjs";
import {{ Page }} from "{driver}/page.mjs";
// A browser that answers the closing, then tells of a refused request, then lets go of the tab.
globalThis.fetch = async () => ({{ json: async () => ({{ webSocketDebuggerUrl: "ws://made.up" }}) }});
globalThis.WebSocket = class {{
  constructor() {{ setTimeout(() => this.onopen(), 0); }}
  says(what, ms) {{ setTimeout(() => this.onmessage({{ data: JSON.stringify(what) }}), ms); }}
  send(text) {{
    const {{ id, method, params }} = JSON.parse(text);
    if (params.targetId === "gone") return this.says({{ id, error: {{ message: "No target with given id found" }} }}, 0);
    this.says({{ id, result: {{}} }}, 0);
    if (method !== "Target.closeTarget") return;
    const entry = {{ source: "network", level: "error", text: "status of 403", url: "http://made.up/_matrix/client/v3/refresh" }};
    this.says({{ method: "Target.detachedFromTarget", params: {{ sessionId: "another tab's" }} }}, 5);
    this.says({{ method: "Log.entryAdded", sessionId: "s", params: {{ entry }} }}, 30);
    this.says({{ method: "Target.detachedFromTarget", params: {{ sessionId: "s" }} }}, 60);
  }}
}};
await connect();
const page = new Page("made up", "s", null);
page.targetId = "t";
ok("before", true);
await page.close();
ok("the check that closed it", true);
await new Promise((resolve) => setTimeout(resolve, 100));
assert.deepEqual(networkLines.map((line) => line.after), ["before"]);
// A tab that is closed already is an error at once, as the parts that close one twice expect.
page.targetId = "gone";
const began = Date.now();
await assert.rejects(page.close(), /No target/);
assert.ok(Date.now() - began < 5000, "nothing is waited for");
process.exit(0);
"""
        # (As smoke.sh calls it: the page's address, then the browser's port.)
        done = subprocess.run(
            [node, "--input-type=module", "-e", harness, "smoke.mjs", "http://made.up/", "1"],
            capture_output=True, text=True, check=False
        )
        self.assertEqual(done.returncode, 0, msg=f"stdout={done.stdout}\nstderr={done.stderr}")

    def test_every_value_noted_in_the_smoke_check_has_its_kind(self) -> None:
        check = REPO_ROOT / "web" / "check"
        module = (check / "looked-for.mjs").read_text(encoding="utf-8")
        kinds = set(re.findall(r'"(\w+)"', re.search(r"const KINDS = new Set\(\[(.*?)\]\);", module, re.DOTALL).group(1)))
        smoke_mjs = self._smoke_sources()
        given = re.findall(r"\bnoted\.(?:secret|named)\(\s*([^,)]+)", smoke_mjs)
        self.assertGreater(len(given), 50)
        self.assertEqual(sorted({one for one in given if one.strip('"') not in kinds or one[0] != '"'}), [])
        # Nothing is noted past it: not in a list of its own, and no key group by group.
        self.assertEqual(re.findall(r"\bsecrets\.push\(|(?<![.\w])secret\(|key\.split\(", smoke_mjs), [])

    def test_the_parts_of_the_firefox_round_are_the_ones_its_script_names(self) -> None:
        check = REPO_ROOT / "web" / "check"
        parts = re.findall(r"^parts\.(\w+) = async", (check / "firefox.mjs").read_text(encoding="utf-8"), re.MULTILINE)
        said = re.search(r"^# The parts, in this order: ([^.]+)\.", (check / "firefox.sh").read_text(encoding="utf-8"), re.MULTILINE)
        self.assertIsNotNone(said, "check/firefox.sh does not name the parts")
        self.assertEqual(said.group(1).replace("\n#", " ").split(), parts)

    def test_firefox_cli_rejects_missing_values_unknown_flags_and_bad_ports(self) -> None:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        script = str(REPO_ROOT / "web" / "check" / "firefox.mjs")
        bad_invocations = [
            ["dist", "6167", "--only"],
            ["dist", "6167", "--browser"],
            ["dist", "6167", "--shots"],
            ["dist", "6167", "--port"],
            ["dist", "6167", "--only", "--browser", "firefox"],
            ["dist", "6167", "--shots", "--console"],
            ["dist", "6167", "--port", "--console"],
            ["dist", "6167", "--only", ""],
            ["dist", "6167", "--only", ",,"],
            ["dist", "6167", "--port", "abc"],
            ["dist", "6167", "--port", "0"],
            ["dist", "6167", "--port", "65536"],
            ["dist", "abc"],
            ["dist", "6167", "--bogus"],
            ["dist", "6167", "--browser", "safari"],
            ["dist", "6167", "extra"],
            ["dist"],
        ]
        with tempfile.TemporaryDirectory() as td:
            for cli_args in bad_invocations:
                with self.subTest(args=cli_args):
                    done = subprocess.run(
                        [node, script, *cli_args],
                        cwd=td,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(
                        done.returncode,
                        2,
                        f"args={cli_args} rc={done.returncode} stderr={done.stderr!r}",
                    )
                    self.assertIn("usage: firefox.mjs", done.stderr)
            # `--shots --console` must exit 2 before creating any folder named `--console`.
            self.assertFalse((Path(td) / "--console").exists())

    def test_firefox_end_of_run_checks_console_errors_and_known_error_rules(self) -> None:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        src = (REPO_ROOT / "web" / "check" / "firefox.mjs").read_text(encoding="utf-8")
        # End-of-run `console` section must filter consoleLines for level === "error" with !knownError(line).
        console_tail = src.split('partNow = "console";', 1)[1]
        self.assertRegex(
            console_tail,
            r'consoleLines\.filter\(\s*\(line\)\s*=>\s*line\.level === "error" && !knownError\(line\)\s*\)',
        )
        # Extract real pathOf, ownFile, and knownError definitions from firefox.mjs and test them in Node.
        path_of_m = re.search(r"^const pathOf = .*;$", src, re.MULTILINE)
        own_file_m = re.search(r"^const ownFile = .*;$", src, re.MULTILINE)
        known_m = re.search(r"^function knownError\(line\) \{[\s\S]*?^\}", src, re.MULTILINE)
        self.assertIsNotNone(path_of_m)
        self.assertIsNotNone(own_file_m)
        self.assertIsNotNone(known_m)
        harness = f"""
const assert = require("assert");
const origin = "http://127.0.0.1:8391";
{path_of_m.group(0)}
{own_file_m.group(0)}
{known_m.group(0)}

const hs = origin + "/_matrix/client/v3/sync";
const pageJs = origin + "/matrix-rat-web-1234.js";
// Known errors
assert.strictEqual(knownError({{ level: "error", url: "https://localhost/.well-known/matrix/client", text: "CORS" }}), true);
assert.strictEqual(knownError({{ level: "error", url: "", text: "blocked https://localhost/.well-known/matrix/client" }}), true);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "status of 404 (Not Found)" }}), true);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "status of 401 (Unauthorized)" }}), true);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "Failed to load resource: net::ERR_INTERNET_DISCONNECTED", duringCut: true }}), true);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "Failed to load resource: net::ERR_EMPTY_RESPONSE", duringCut: true }}), true);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "Failed to load resource: the server responded with a status of 502 (Bad Gateway)", duringBad: true }}), true);

// Unexpected errors must NEVER be excused
assert.strictEqual(knownError({{ level: "error", url: "", text: "unexpected app console.error", duringCut: true, duringBad: true }}), false);
assert.strictEqual(knownError({{ level: "error", url: pageJs, text: "status of 404 (Not Found)", duringCut: true, duringBad: true }}), false);
assert.strictEqual(knownError({{ level: "error", url: pageJs, text: "Failed to load resource: net::ERR_EMPTY_RESPONSE", duringCut: true }}), false);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "Failed to load resource: net::ERR_INTERNET_DISCONNECTED", duringCut: false }}), false);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "Failed to load resource: net::ERR_EMPTY_RESPONSE", duringCut: false }}), false);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "status of 502 (Bad Gateway)", duringBad: false }}), false);
assert.strictEqual(knownError({{ level: "error", url: hs, text: "status of 500 (Internal Server Error)", duringBad: true }}), false);
assert.strictEqual(knownError({{ level: "exception", url: hs, text: "status of 404" }}), false);
"""
        done = subprocess.run([node, "-e", harness], capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, 0, msg=f"stdout={done.stdout}\nstderr={done.stderr}")

    def test_smoke_parallel_runs_disjoint_shards_and_aggregates_failures(self) -> None:
        if shutil.which("bash") is None:
            self.skipTest("bash not in PATH")
        for fail_shard, expect_rc, http_port, other_port in [
            ("", 0, "8096", "8094"),
            ("offline-b", 1, "8093", "8094"),
        ]:
            with tempfile.TemporaryDirectory() as td_str:
                td = Path(td_str)
                web = td / "web"
                (web / "check").mkdir(parents=True)
                shutil.copy2(REPO_ROOT / "web" / "check" / "smoke.sh", web / "check" / "smoke.sh")
                (web / "check" / "serve.py").write_text(
                    "import os, sys, time\n"
                    "p = os.path.join(os.environ['RECORD'], f'serve-{sys.argv[2]}-{sys.argv[3]}')\n"
                    "with open(p, 'w', encoding='utf-8') as f:\n"
                    "    f.write(f'{sys.argv[2]} {sys.argv[3]}\\n')\n"
                    "time.sleep(30)\n",
                    encoding="utf-8",
                )
                (web / "dist").mkdir()
                (web / "dist" / "index.html").write_text("<!doctype html>", encoding="utf-8")
                record = td / "record"
                record.mkdir()
                bin_dir = td / "bin"
                bin_dir.mkdir()
                scripts = {
                    web / "check" / "crash-panic.sh": (
                        '#!/bin/sh\n'
                        'printf "%s\\n" "$SMOKE_DIST" > "$RECORD/crash-dist"\n'
                        'exit 0\n'
                    ),
                    bin_dir / "trunk": (
                        '#!/bin/sh\n'
                        'printf "%s\\n" "$*" > "$RECORD/trunk-args"\n'
                        'while [ $# -gt 0 ]; do\n'
                        '  if [ "$1" = --dist ]; then mkdir -p "$2" && touch "$2/index.html"; fi\n'
                        '  shift\n'
                        'done\n'
                    ),
                    bin_dir / "chromium": (
                        '#!/bin/sh\n'
                        'port=""\n'
                        'prof=""\n'
                        'for a in "$@"; do\n'
                        '  case "$a" in\n'
                        '    --remote-debugging-port=*) port="${a#*=}" ;;\n'
                        '    --user-data-dir=*) prof="${a#*=}" ;;\n'
                        '  esac\n'
                        'done\n'
                        'printf "%s %s\\n" "$port" "$prof" > "$RECORD/chrome-$port"\n'
                        'sleep 30\n'
                    ),
                    bin_dir / "node": (
                        '#!/bin/sh\n'
                        'if [ "$1" = "-e" ]; then exit 0; fi\n'
                        'url="$2"\n'
                        'port="$3"\n'
                        'hp=$(printf "%s" "$url" | sed "s|.*:\\([0-9]*\\)/.*|\\1|")\n'
                        'op=$(printf "%s" "$SMOKE_OTHER" | sed "s|.*:\\([0-9]*\\)/.*|\\1|")\n'
                        'for _ in $(seq 40); do [ -f "$RECORD/serve-$hp-$op" ] && break; sleep 0.05; done\n'
                        'printf "%s %s %s\\n" "$url" "$SMOKE_OTHER" "$SMOKE_ONLY" > "$RECORD/shard-$port"\n'
                        'if [ -n "$FAIL_PART" ] && printf "%s" "$SMOKE_ONLY" | grep -q "$FAIL_PART"; then\n'
                        '  echo "1 passed, 1 failed"\n'
                        '  exit 1\n'
                        'fi\n'
                        'echo "3 passed, 0 failed"\n'
                        'exit 0\n'
                    ),
                }
                for path, text in scripts.items():
                    path.write_text(text, encoding="utf-8")
                    path.chmod(0o755)
                env = {k: v for k, v in os.environ.items() if not k.startswith("SMOKE_")}
                env.update(
                    PATH=f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}",
                    RECORD=str(record),
                    TMPDIR=str(td),
                    SMOKE_PARALLEL="1",
                    SMOKE_HTTP_PORT=http_port,
                    SMOKE_OTHER_PORT=other_port,
                    SMOKE_DEBUG_PORT="9300",
                    FAIL_PART="kb" if fail_shard == "offline-b" else "",
                )
                done = subprocess.run(
                    ["bash", str(web / "check" / "smoke.sh"), str(td / "shots")],
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertEqual(done.returncode, expect_rc, done.stdout + done.stderr)
                shard_files = sorted(record.glob("shard-*"))
                self.assertEqual(len(shard_files), 4)
                chrome_files = sorted(record.glob("chrome-*"))
                self.assertEqual(len(chrome_files), 4)
                serve_files = sorted(record.glob("serve-*"))
                self.assertEqual(len(serve_files), 4)
                # Every shard must receive its own distinct serve.py (http + other) pair.
                serve_pairs = {
                    tuple(f.read_text(encoding="utf-8").strip().split())
                    for f in serve_files
                }
                all_serve_ports = [p for pair in serve_pairs for p in pair]
                self.assertEqual(len(set(all_serve_ports)), 8, f"port collision: {serve_pairs}")
                shard_addrs = []
                for sf in shard_files:
                    page_url, other_url, _ = sf.read_text(encoding="utf-8").strip().split(" ", 2)
                    shard_addrs.append((page_url, other_url))
                self.assertEqual(len({a for a, _ in shard_addrs}), 4, shard_addrs)
                self.assertEqual(len({b for _, b in shard_addrs}), 4, shard_addrs)
                self.assertEqual(len({u for pair in shard_addrs for u in pair}), 8, shard_addrs)
                expected_url_pairs = {
                    (f"http://127.0.0.1:{hp}/", f"http://127.0.0.1:{op}/")
                    for hp, op in serve_pairs
                }
                self.assertEqual(set(shard_addrs), expected_url_pairs)
                self.assertTrue((record / "trunk-args").exists())
                self.assertTrue((record / "crash-dist").exists())
                if expect_rc == 0:
                    self.assertIn("parallel shards total: 12 passed, 0 failed", done.stdout)
                else:
                    self.assertIn("parallel shards total: 10 passed, 1 failed", done.stdout)


# A browser for check/scenarios.mjs that is none: it speaks the debugging protocol on
# descriptors 3 and 4, and does what STAND_IN says.
STAND_IN_CHROMIUM = r"""
const fs = require("node:fs");
const { spawn } = require("node:child_process");
const { STAND_IN: how, RECORD: record, TMPDIR: temp } = process.env;
const write = (text) => fs.writeSync(4, text);
const say = (what) => write(`${JSON.stringify(what)}\0`);
const load = (loaderId) => say({ method: "Page.lifecycleEvent", params: { name: "load", loaderId } });
const consoleSays = (value) => say({ method: "Runtime.consoleAPICalled", params: { args: [{ value }] } });

const profile = process.argv.find((arg) => arg.startsWith("--user-data-dir=")).split("=")[1];
for (const folder of [profile, temp]) {
  fs.writeFileSync(`${folder}/kept`, "");
  fs.appendFileSync(`${record}/files`, `${folder}/kept\n`);
}
const helper = spawn("sleep", ["600"], { stdio: "ignore" });
fs.writeFileSync(`${record}/processes`, `${process.pid} ${helper.pid}`);
if (how === "hangs") process.on("SIGTERM", () => {});

let [page, loaded] = ["", false];
// What the browser keeps of two logins, one after the other, and of the first after its logout.
const [hers, his] = ["0a", "1b"].map((byte) => `mr-${byte.repeat(12)}`);
const login = (store, user) => ({
  databases: [store, `${store}::crypto`],
  entries: [["mr.homeserver", page], ["mr.session", JSON.stringify({ store, user, homeserver: page })], ["mr.passphrase", `passphrase-${store.slice(3, 7)}`]],
});
let kept = { databases: how === "keeps nothing" ? [] : ["one"], entries: [] };
const PARTS = {
  "logs-out": async ({ ann }) => {
    kept = login(hers, ann.id);
    if (how !== "does not look") await fetch(`${page}stage/look`);
    const { databases, entries } = kept;
    kept = { databases: [], entries: entries.slice(0, 1) };
    if (how === "leaves a database") kept.databases = databases.slice(1);
    if (how === "leaves an entry") kept.entries.push(entries[2]);
    if (how === "leaves a short entry") kept.entries.push(["mr.count", "1"]);
    return "out";
  },
  "logs-in-after": async ({ bob }) => {
    await fetch(`${page}stage/look`);
    const { databases, entries } = login(his, bob.id);
    kept = { databases: [...kept.databases, ...databases], entries };
    if (how === "has her secret again") entries.push(["mr.old", login(hers, "").entries[2][1]]);
    return "in again";
  },
  "written-while-offline": async ({ homeserver, elsewhere }) => {
    const asks = (way, what) => fetch(`${way}/_matrix/client/v3/${what}`, { method: "POST", body: "{}" }).then(({ ok }) => ok, () => false);
    const held = asks(homeserver, "held");
    const both = async () => [await asks(homeserver, "login"), await asks(elsewhere, "login")].join("/");
    const seen = [await both()];
    await fetch(`${page}stage/cut`);
    seen.push(`held ${await held}`, await both());
    await fetch(`${page}stage/mend`);
    seen.push(await both());
    return seen.join(", ");
  },
};
async function answer({ id, method, params }) {
  if (method === "Target.createTarget") return say({ id, result: { targetId: "T" } });
  if (method === "Target.attachToTarget") return say({ id, result: { sessionId: "S" } });
  if (method === "Page.navigate") {
    page = params.url;
    // The load of the empty page before it, and an answer to what nobody asked.
    load("before");
    say({ id: 4711, result: {} });
    say({ id, result: { loaderId: "asked for" } });
    load("before");
    return setTimeout(() => {
      loaded = true;
      load("asked for");
    }, 100);
  }
  if (method !== "Runtime.evaluate") return say({ id, result: {} });
  if (!params.expression.startsWith("ready")) return say({ id, result: { result: { value: kept } } });
  const threw = (value) => say({ id, result: { result: {}, exceptionDetails: { exception: { value } } } });
  if (!loaded) return threw("ready is not defined");
  fs.writeFileSync(`${record}/plays`, "");
  if (how === "hangs") return undefined;
  if (how === "says nonsense") return write(`{"id":${id},\0`);
  if (how === "ends") {
    write(`{"id":${id},`);
    return process.exit(0);
  }
  if (how === "is red") return threw("told nothing");
  const [part, given] = JSON.parse(`[${/play\((.*)\)\)$/.exec(params.expression)[1]}]`);
  const cast = JSON.parse(given);
  if (how === "asks for a refresh") {
    const { homeserver, elsewhere } = cast;
    const seen = [];
    for (const [method, way, what] of [
      ["POST", homeserver, "client/v3/refresh"],
      ["POST", elsewhere, "client/v3/refresh"],
      ["GET", homeserver, "client/v3/refresh"],
      ["POST", homeserver, "client/v3/rooms/refresh"],
      ["POST", homeserver, "client/v3/refresh?goes=well"],
    ]) {
      const body = method === "POST" ? "{}" : undefined;
      const said = await fetch(`${way}/_matrix/${what}`, { method, body });
      seen.push(`${said.status} ${(await said.json()).errcode ?? "ok"}`);
    }
    return say({ id, result: { result: { value: seen.join(", ") } } });
  }
  if (PARTS[part]) return say({ id, result: { result: { value: await PARTS[part](cast) } } });
  const { ann } = cast;
  const asked = await fetch(`${page}_matrix/client/v3/login`, { method: "POST", body: "{}" });
  const room = (await asked.json()).room;
  if (how === "tells the room") consoleSays(`in ${room}`);
  if (how === "tells the name") consoleSays(`for ${ann.id.slice(1).split(":")[0]}`);
  // (In two pieces, as a long answer comes.)
  const text = `${JSON.stringify({ id, result: { result: { value: "all as it should be" } } })}\0`;
  write(text.slice(0, 20));
  return setTimeout(() => write(text.slice(20)), 20);
}
let rest = "";
fs.createReadStream(null, { fd: 3 }).on("data", (piece) => {
  const all = (rest + piece).split("\0");
  rest = all.pop();
  for (const one of all) answer(JSON.parse(one));
});
"""


class StandInHomeserver(ThreadingHTTPServer):
    """Makes accounts and deactivates them, but for those whose name begins as `refuses` says."""

    daemon_threads = True
    ROOM = "!TheRoomThatTheyAreIn:here"

    def __init__(self, refuses: dict[str, str]) -> None:
        self.refuses = refuses
        self.made: list[str] = []
        self.gone: list[str] = []
        super().__init__(("127.0.0.1", 0), StandInHomeserverAnswer)
        threading.Thread(target=self.serve_forever, args=(0.02,), daemon=True).start()


class StandInHomeserverAnswer(BaseHTTPRequestHandler):
    server: StandInHomeserver

    def log_message(self, *_: object) -> None:
        pass

    def do_POST(self) -> None:
        asked = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))) or b"{}")
        if self.path.endswith("/held"):
            # No answer, for as long as somebody waits for it.
            self.close_connection = True
            self.rfile.read(1)
            return
        self._answer(*self._said(self.path.rsplit("/", 1)[-1], asked))

    def do_GET(self) -> None:
        self._answer(*self._said(self.path.rsplit("/", 1)[-1], {}))

    def _said(self, what: str, asked: dict) -> tuple[int, dict]:
        if what == "refresh":
            # As Tuwunel says it of a device that was signed out.
            return 403, {"errcode": "M_FORBIDDEN"}
        if what not in ("register", "deactivate"):
            return 200, {"room": self.server.ROOM}
        if "auth" not in asked:
            return 401, {"session": "one"}
        name = asked["username"] if what == "register" else asked["auth"]["identifier"]["user"][1:].split(":")[0]
        if name.startswith(self.server.refuses.get(what, "nobody")):
            return 500, {}
        if what == "deactivate":
            self.server.gone.append(name)
            return 200, {}
        self.server.made.append(name)
        return 200, {"user_id": f"@{name}:here", "access_token": f"token-of-{name}"}

    def _answer(self, status: int, said: dict) -> None:
        body = json.dumps(said).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class ScenarioDriverTests(unittest.TestCase):
    """web/check/scenarios.mjs with a stand-in for the browser and one for the homeserver: a
    round ends, says how it went, and leaves nothing behind, whatever the browser does."""

    def _play(
        self,
        how: str,
        *args: str,
        scenario: str = "joins-a-lively-room",
        refuses: dict[str, str] | None = None,
        built: bool = True,
        port: int = 0,
        signal_to_send: signal.Signals | None = None,
        by_its_script: bool = False,
    ) -> tuple[int, str, StandInHomeserver]:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        homeserver = StandInHomeserver(refuses or {})
        self.addCleanup(homeserver.server_close)
        self.addCleanup(homeserver.shutdown)
        with tempfile.TemporaryDirectory() as td_str:
            td = Path(td_str)
            for name in ("bin", "built", "record"):
                (td / name).mkdir()
            chromium = td / "bin" / "chromium"
            chromium.write_text(f"#!{node}\n{STAND_IN_CHROMIUM}", encoding="utf-8")
            chromium.chmod(0o755)
            if built:
                for name in ("worker_scenarios.js", "worker_scenarios_bg.wasm"):
                    (td / "built" / name).write_text("built", encoding="utf-8")
            env = os.environ | {
                "PATH": f"{td / 'bin'}{os.pathsep}{os.environ.get('PATH', '')}",
                "RECORD": str(td / "record"),
                "STAND_IN": how,
            }
            if not port:
                with socket.socket() as free:
                    free.bind(("127.0.0.1", 0))
                    port = free.getsockname()[1]
            check = REPO_ROOT / "web" / "check"
            driver = [node, str(check / "scenarios.mjs"), str(td / "built")]
            if by_its_script:
                driver = ["bash", str(check / "scenarios.sh")]
                env["SCENARIOS_BUILT"] = str(td / "built")
            driver += [str(homeserver.server_port), "--only", scenario, "--port", str(port), *args]
            files, processes = td / "record" / "files", td / "record" / "processes"
            with subprocess.Popen(
                driver, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, start_new_session=True
            ) as playing:
                try:
                    if signal_to_send is not None:
                        self._until((td / "record" / "plays").exists, "the round to begin")
                        playing.send_signal(signal_to_send)
                    said, _ = playing.communicate(timeout=60)
                except BaseException:
                    # The browser is a process group of its own.
                    browser = processes.read_text(encoding="utf-8").split()[:1] if processes.exists() else []
                    for group in (playing.pid, *map(int, browser)):
                        with contextlib.suppress(ProcessLookupError):
                            os.killpg(group, signal.SIGKILL)
                    raise
            if processes.exists():
                left = [path for path in files.read_text(encoding="utf-8").splitlines() if Path(path).exists()]
                self.assertEqual(left, [], said)
                for pid in processes.read_text(encoding="utf-8").split():
                    self._until(lambda pid=pid: self._has_ended(int(pid)), "the browser to end")
        return playing.returncode, said, homeserver

    def _until(self, is_so, what: str) -> None:
        for _ in range(500):
            if is_so():
                return
            time.sleep(0.02)
        self.fail(f"waited too long for {what}")

    @staticmethod
    def _has_ended(pid: int) -> bool:
        try:
            os.kill(pid, 0)
            # (Ended, but nobody has asked for its exit code.)
            return Path(f"/proc/{pid}/stat").read_text(encoding="utf-8").rsplit(")", 1)[1].split()[0] == "Z"
        except (ProcessLookupError, FileNotFoundError):
            return True

    def _assert_failed(self, played: tuple[int, str, StandInHomeserver], why: str) -> None:
        code, said, homeserver = played
        self.assertEqual(code, 1, said)
        self.assertIn(why, said)
        self.assertIn("0 passed, 1 failed", said)
        self.assertEqual(len(homeserver.made), 2, said)
        self.assertCountEqual(homeserver.gone, homeserver.made, said)

    def test_a_round_that_goes_well_leaves_nothing(self) -> None:
        code, said, homeserver = self._play("goes well", "--rounds", "2")
        self.assertEqual(code, 0, said)
        self.assertIn("2 passed, 0 failed", said)
        self.assertEqual(len(homeserver.made), 4)
        self.assertCountEqual(homeserver.gone, homeserver.made)

    def test_a_scenario_that_goes_wrong_fails_with_what_was_seen(self) -> None:
        self._assert_failed(self._play("is red"), "told nothing")

    def test_a_browser_that_hangs_is_ended_and_leaves_nothing(self) -> None:
        self._assert_failed(self._play("hangs", "--longest", "2"), "it took too long")

    def test_told_to_stop_it_ends_the_round_and_leaves_nothing(self) -> None:
        for told in (signal.SIGTERM, signal.SIGINT):
            with self.subTest(told=told):
                played = self._play("hangs", "--rounds", "3", signal_to_send=told)
                self._assert_failed(played, "told to stop")

    def test_a_signal_for_its_script_alone_stops_it_too(self) -> None:
        for told in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            with self.subTest(told=told):
                played = self._play("hangs", "--rounds", "3", signal_to_send=told, by_its_script=True)
                self._assert_failed(played, "told to stop")
        code, said, _ = self._play("goes well", by_its_script=True)
        self.assertEqual(code, 0, said)

    def test_what_cannot_be_read_and_an_early_end_fail_the_round(self) -> None:
        self._assert_failed(self._play("says nonsense"), "what cannot be read")
        self._assert_failed(self._play("ends"), "the browser ")

    def test_a_browser_that_keeps_no_database_fails_the_round(self) -> None:
        self._assert_failed(self._play("keeps nothing"), "keeps no database")

    def test_who_plays_and_where_must_not_stand_in_the_console(self) -> None:
        for how, word in (("tells the room", "TheRoom"), ("tells the name", "scene-ann")):
            with self.subTest(how=how):
                played = self._play(how)
                self._assert_failed(played, "FAILED the console says")
                self.assertNotIn(word, played[1])

    def test_the_app_s_way_to_the_homeserver_is_cut_and_no_other(self) -> None:
        code, said, _ = self._play("goes well", scenario="written-while-offline")
        self.assertEqual(code, 0, said)
        self.assertIn(": true/true, held false, false/true, true/true, 1 databases", said)

    def test_only_the_app_whose_session_ends_for_good_is_told_so_at_its_refresh(self) -> None:
        # The app's refresh, somebody else's, one that is only looked at, another address that
        # ends the same, and a refresh that goes well.
        others = "403 M_FORBIDDEN, 403 M_FORBIDDEN, 403 M_FORBIDDEN, 200 ok"
        for scenario, told in (
            ("waits-as-the-session-ends", "401 M_UNKNOWN_TOKEN"),
            ("drafts-as-the-session-ends", "401 M_UNKNOWN_TOKEN"),
            ("joins-a-lively-room", "403 M_FORBIDDEN"),
        ):
            with self.subTest(scenario=scenario):
                code, said, _ = self._play("asks for a refresh", scenario=scenario)
                self.assertEqual(code, 0, said)
                self.assertIn(f": {told}, {others}, 1 databases", said)

    def test_what_a_logout_leaves_behind_fails_the_round(self) -> None:
        scenario = "another-account-after-a-logout"
        code, said, _ = self._play("goes well", scenario=scenario)
        self.assertEqual(code, 0, said)
        self.assertIn("nothing left of ann's 2 databases and 3 entries", said)
        for how, what in (
            ("leaves a database", "after the logout: the database …::crypto; after the next login: the database …::crypto"),
            ("leaves an entry", "after the logout: the entry mr.passphrase; after the next login: nothing"),
            ("leaves a short entry", "after the logout: the entry mr.count; after the next login: nothing"),
            ("has her secret again", "after the logout: nothing; after the next login: the entry mr.old"),
            ("does not look", "ann was not looked at"),
        ):
            with self.subTest(how=how):
                self._assert_failed(self._play(how, scenario=scenario), what)

    def test_an_account_is_given_back_whatever_becomes_of_the_other(self) -> None:
        code, said, homeserver = self._play("goes well", refuses={"register": "scene-bob"})
        self.assertEqual((code, len(homeserver.made)), (1, 1), said)
        self.assertEqual(homeserver.gone, homeserver.made)
        code, said, homeserver = self._play("goes well", refuses={"deactivate": "scene-bob"})
        self.assertEqual((code, len(homeserver.made)), (1, 2), said)
        self.assertIn("the account of bob is left", said)
        self.assertEqual([name[:9] for name in homeserver.gone], ["scene-ann"])

    def test_without_a_build_or_a_port_no_account_is_made(self) -> None:
        code, said, homeserver = self._play("goes well", built=False)
        self.assertEqual((code, homeserver.made), (2, []), said)
        self.assertIn("build it first", said)
        with socket.socket() as taken:
            taken.bind(("127.0.0.1", 0))
            taken.listen()
            code, said, homeserver = self._play("goes well", port=taken.getsockname()[1])
        self.assertEqual((code, homeserver.made), (2, []), said)
        self.assertIn("EADDRINUSE", said)


class PrecompressTests(unittest.TestCase):
    def test_real_index_html_preloads_both_bundled_fonts_before_manifest(self) -> None:
        html = (REPO_ROOT / "web" / "index.html").read_text(encoding="utf-8")
        reg = html.find('href="fonts/DejaVuSansMono.woff2"')
        bold = html.find('href="fonts/DejaVuSansMono-Bold.woff2"')
        manifest = html.find('href="manifest.webmanifest"')
        self.assertGreater(reg, 0, "regular font preload missing in web/index.html")
        self.assertGreater(bold, 0, "bold font preload missing in web/index.html")
        self.assertGreater(manifest, 0, "manifest link missing in web/index.html")
        self.assertLess(reg, manifest)
        self.assertLess(bold, manifest)

    def test_zstd_window_parser(self) -> None:
        # Non-single-segment frame with exponent=13, mantissa=0 -> 2^(10+13) = 8 MiB exact.
        exact_8m = check_dist.ZSTD_MAGIC + bytes([0x00, 13 << 3]) + b"\x00\x00"
        self.assertEqual(check_dist.zstd_window_bytes(exact_8m), 8 * 1024 * 1024)

        # Non-single-segment frame with exponent=14, mantissa=0 -> 16 MiB (> 8 MiB limit).
        over_16m = check_dist.ZSTD_MAGIC + bytes([0x00, 14 << 3]) + b"\x00\x00"
        self.assertEqual(check_dist.zstd_window_bytes(over_16m), 16 * 1024 * 1024)

        # Single-segment frame with fcs_flag=1 (2 bytes + 256): 0x0100 + 256 = 512.
        single = check_dist.ZSTD_MAGIC + bytes([(1 << 6) | (1 << 5), 0x00, 0x01])
        self.assertEqual(check_dist.zstd_window_bytes(single), 512)

        with self.assertRaises(ValueError):
            check_dist.zstd_window_bytes(b"not-zstd")
        with self.assertRaises(ValueError):
            # Reserved bit 3 set.
            check_dist.zstd_window_bytes(check_dist.ZSTD_MAGIC + bytes([0x08, 0x00]))
        with self.assertRaises(ValueError):
            # Truncated single-segment 4-byte FCS.
            check_dist.zstd_window_bytes(check_dist.ZSTD_MAGIC + bytes([(2 << 6) | (1 << 5), 0x01]))

    def test_precompress_and_check_dist_roundtrip_and_failure_modes(self) -> None:
        if shutil.which("brotli") is None or shutil.which("zstd") is None:
            self.fail("brotli and zstd must be installed in PATH for PrecompressTests")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fake_repo(root)
            stage = root / "dist"
            make_staged_site(stage)
            # Use a >256 KiB wasm payload so zstd -19 exercises its exact 8 MiB window header.
            big_wasm = make_wasm(payload=bytes(range(251)) * 1200)
            (stage / "matrix-rat-web-12345678_bg.wasm").write_bytes(big_wasm)
            # Update wasm SRI in index.html to match big_wasm.
            index_path = stage / "index.html"
            index_path.write_text(
                index_path.read_text(encoding="utf-8").replace(
                    post_build.sri(VALID_WASM), post_build.sri(big_wasm)
                ),
                encoding="utf-8",
            )
            post_build.run_post_build(
                stage,
                root,
                fake_build_env(
                    root,
                    {
                        "MATRIX_RAT_BUILD_COMMIT": "1234567",
                        "MATRIX_RAT_BUILD_TIME": "2026-12-15T10:00Z",
                    },
                ),
            )

            # Without sidecars, --require-precompressed must fail.
            ok, errors, _ = check_dist.check_dist(
                stage,
                public_url="/matrix-rat/",
                expect_version="1.2.0",
                expect_commit="1234567",
                no_preview=True,
                require_precompressed=True,
            )
            self.assertFalse(ok)
            self.assertTrue(any("missing required precompressed sidecar" in e for e in errors))

            # Generate sidecars and write SHA256SUMS.
            report = precompress.precompress_dist(stage, brotli_quality=5, zstd_level=19)
            self.assertTrue(report)
            check_dist.write_sums(stage)

            # Verify sidecars exist for compressible files and not for png/woff2.
            self.assertTrue((stage / "matrix-rat-web-12345678_bg.wasm.br").is_file())
            self.assertTrue((stage / "matrix-rat-web-12345678_bg.wasm.zst").is_file())
            self.assertTrue((stage / "index.html.br").is_file())
            self.assertTrue((stage / "sw.js.zst").is_file())
            self.assertFalse((stage / "icons/icon-192.png.br").exists())
            self.assertFalse((stage / "fonts/DejaVuSansMono.woff2.zst").exists())

            # worker_files must never list .br/.zst sidecars even if already in staging.
            wf_paths = [p for p, _ in post_build.worker_files(stage)]
            self.assertFalse(any(p.endswith((".br", ".zst")) for p in wf_paths))

            # Full check_dist passes with --require-sums and --require-precompressed.
            ok, errors, _ = check_dist.check_dist(
                stage,
                public_url="/matrix-rat/",
                expect_version="1.2.0",
                expect_commit="1234567",
                no_preview=True,
                require_sums=True,
                require_precompressed=True,
            )
            self.assertTrue(ok, msg="\n".join(errors))

            # 1. Corrupted .br sidecar content mismatch is rejected.
            br_path = stage / "index.html.br"
            orig_br = br_path.read_bytes()
            subprocess.run(
                ["brotli", "-q", "1", "-f", "-o", str(br_path)],
                input=b"tampered html",
                check=True,
            )
            ok, errors, _ = check_dist.check_dist(
                stage,
                public_url="/matrix-rat/",
                expect_version="1.2.0",
                expect_commit="1234567",
                no_preview=True,
                require_precompressed=True,
            )
            self.assertFalse(ok)
            self.assertTrue(any("does not match base file: index.html.br" in e for e in errors))
            br_path.write_bytes(orig_br)

            # 2. Oversized (>8 MiB) zstd window is rejected (pipe via stdin so zstd does
            # not clamp windowLog down to the small synthetic input size).
            zst_path = stage / "matrix-rat-web-12345678_bg.wasm.zst"
            orig_zst = zst_path.read_bytes()
            subprocess.run(
                [
                    "zstd",
                    "-1",
                    "--long=27",
                    "--no-check",
                    "-q",
                    "-f",
                    "-o",
                    str(zst_path),
                ],
                input=big_wasm,
                check=True,
            )
            ok, errors, _ = check_dist.check_dist(
                stage,
                public_url="/matrix-rat/",
                expect_version="1.2.0",
                expect_commit="1234567",
                no_preview=True,
                require_precompressed=True,
            )
            self.assertFalse(ok)
            self.assertTrue(any("exceeds 8 MiB browser limit" in e for e in errors))
            zst_path.write_bytes(orig_zst)

            # 3. Unexpected sidecar for non-compressible asset (.png.br) is rejected.
            bad_png_br = stage / "icons" / "icon-192.png.br"
            bad_png_br.write_bytes(orig_br)
            ok, errors, _ = check_dist.check_dist(
                stage,
                public_url="/matrix-rat/",
                expect_version="1.2.0",
                expect_commit="1234567",
                no_preview=True,
                require_precompressed=True,
            )
            self.assertFalse(ok)
            self.assertTrue(any("unexpected precompressed sidecar" in e for e in errors))
            bad_png_br.unlink()

    def test_post_build_wraps_loader_with_overlay_catch_and_text_content_only(self) -> None:
        raw_trunk_loader = (
            "import init, * as bindings from '/matrix-rat/matrix-rat-web-12345678.js';\n"
            "const wasm = await init({ module_or_path: '/matrix-rat/matrix-rat-web-12345678_bg.wasm' });\n"
            "window.wasmBindings = bindings;\n"
            'dispatchEvent(new CustomEvent("TrunkApplicationStarted", {detail: {wasm}}));\n'
        )
        wrapped = post_build.wrap_loader(raw_trunk_loader)
        lines = [line for line in wrapped.splitlines() if line.strip()]
        # Static import stays at module top level before the async IIFE.
        self.assertTrue(lines[0].startswith("import init, * as bindings from "))
        self.assertIn("(async () => {", wrapped)
        self.assertIn("try {", wrapped)
        self.assertIn("} catch (err) {", wrapped)
        self.assertIn("if (overlay && !overlay.hidden) return;", wrapped)
        self.assertIn("WebAssembly.CompileError", wrapped)
        self.assertIn('document.getElementById("overlay")', wrapped)
        self.assertIn('document.getElementById("overlay-text")', wrapped)
        self.assertIn("text.textContent =", wrapped)
        self.assertIn("Safari 16.4", wrapped)
        self.assertIn("Chrome 91", wrapped)
        self.assertIn("Firefox 89", wrapped)
        # Never inject HTML, raw error text, filenames, or inline styles into the DOM.
        for forbidden in (
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "err.message",
            "String(err)",
            "err.stack",
            "event.filename",
            "ev.filename",
            "event.message",
            ".style.",
            'setAttribute("style"',
        ):
            self.assertNotIn(forbidden, wrapped)
        # `ev.message` may appear only inside the benign ResizeObserver loop predicate
        # (never logged, stored, or rendered into the DOM).
        self.assertEqual(
            wrapped.count("ev.message"),
            2,
            "ev.message must be used only in isBenignResizeObserverError",
        )
        self.assertIn(
            'ev.error == null &&\n        typeof ev.message === "string" &&\n        ev.message.startsWith("ResizeObserver loop")',
            wrapped,
        )
        # Pure-JS crash-note scaffold & H4 trap guard wire Copy/Clear, allowlist validation,
        # trapNote(kind), closed recordTrap(kind) (N3), teardown, SW fallback, and __mrCrashOverlay.
        for required in (
            "mr.crash_note",
            "mr.crash_loop",
            "mr.reset_event_cache",
            "overlay-note",
            "overlay-hint",
            "overlay-actions",
            "overlay-copy",
            "overlay-clear",
            "overlay-reset-cache",
            "navigator.clipboard",
            "cb.writeText",
            "localStorage.removeItem",
            "window.__mrCrashOverlay",
            "window.__mrDbGate",
            "isValidNote",
            "trapNote",
            "recordTrap",
            "teardown",
            "registerLock",
            "registerMediaStream",
            "registerMediaElement",
            "wasm-oom-or-trap",
            "stack-overflow",
            "module-load-failed",
            "unhandledrejection",
            "preventScroll",
            "data-crash-recorded",
            'document.getElementById("overlay-link")',
            # "Copy unsent draft" is the page's script too.
            "overlay-draft",
            "__mrDraft",
            "overlay-draft-text",
        ):
            self.assertIn(required, wrapped)
        # Browser N3: free-text/free-note `recordCrash` must NOT exist on the scaffold.
        self.assertIsNone(re.search(r"\brecordCrash\b", wrapped))

        # Finding #20: `node --check` MUST run in the gate (never silently skipped).
        node = shutil.which("node")
        self.assertIsNotNone(
            node,
            "node must be on PATH (root shell.nix) to syntax-check the generated loader",
        )
        with tempfile.TemporaryDirectory() as td:
            loader_js = Path(td) / "loader.mjs"
            loader_js.write_text(wrapped, encoding="utf-8")
            res = subprocess.run(
                [node, "--check", str(loader_js)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, msg=res.stderr)

    def test_the_scripts_of_the_loader_are_valid_js_and_fail_closed(self) -> None:
        """web/time_zone.js, web/db_gate.js and web/crash_overlay.js parse cleanly before substitution, and
        missing/empty files or missing/duplicated placeholders fail closed without host paths."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH to syntax-check web/*.js")
        for name in (post_build.TIME_ZONE, post_build.DB_GATE, post_build.CRASH_OVERLAY):
            path = REPO_ROOT / "web" / name
            res = subprocess.run(
                [node, "--check", str(path)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, msg=f"{name}: {res.stderr}")

        template = (REPO_ROOT / "web" / post_build.CRASH_OVERLAY).read_text(encoding="utf-8")
        filled = post_build.fill_crash_overlay(template)
        for marker, _ in post_build.CRASH_OVERLAY_PLACEHOLDERS:
            self.assertIn(marker, template)
            self.assertNotIn(marker, filled)

        # File-top `//` documentation headers stay in source files and are not shipped in loader-*.js.
        loaded_gate = post_build.load_db_gate(REPO_ROOT)
        loaded_overlay = post_build.load_crash_overlay(REPO_ROOT)
        self.assertFalse(loaded_gate.startswith("//"))
        self.assertFalse(loaded_overlay.startswith("//"))
        self.assertTrue(loaded_overlay.startswith(loaded_gate))
        self.assertFalse(loaded_overlay[len(loaded_gate) :].startswith("//"))

        first_marker = post_build.CRASH_OVERLAY_PLACEHOLDERS[0][0]
        with self.assertRaises(post_build.PostBuildError):
            post_build.fill_crash_overlay(template.replace(first_marker, '""'))
        with self.assertRaises(post_build.PostBuildError):
            post_build.fill_crash_overlay(template + f"\nconst dup = {first_marker};\n")

        for name in (post_build.TIME_ZONE, post_build.DB_GATE, post_build.CRASH_OVERLAY):
            with tempfile.TemporaryDirectory() as td:
                root = Path(td)
                make_fake_repo(root)
                (root / "web" / name).unlink()
                stage = root / "stage"
                stage.mkdir()
                make_staged_site(stage)
                with self.assertRaises(post_build.PostBuildError) as ctx:
                    post_build.run_post_build(stage, root, fake_build_env(root))
                self.assertNotIn(str(root), str(ctx.exception))

            for blank in ("   \n", "// only a header comment\n\n"):
                with tempfile.TemporaryDirectory() as td:
                    root = Path(td)
                    make_fake_repo(root)
                    (root / "web" / name).write_text(blank, encoding="utf-8")
                    stage = root / "stage"
                    stage.mkdir()
                    make_staged_site(stage)
                    with self.assertRaises(post_build.PostBuildError) as ctx:
                        post_build.run_post_build(stage, root, fake_build_env(root))
                    self.assertNotIn(str(root), str(ctx.exception))

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fake_repo(root)
            ov = root / "web" / post_build.CRASH_OVERLAY
            ov.write_text(
                ov.read_text(encoding="utf-8").replace(first_marker, '""'),
                encoding="utf-8",
            )
            stage = root / "stage"
            stage.mkdir()
            make_staged_site(stage)
            with self.assertRaises(post_build.PostBuildError) as ctx:
                post_build.run_post_build(stage, root, fake_build_env(root))
            self.assertNotIn(str(root), str(ctx.exception))

    def test_the_app_and_the_loader_keep_the_same_parts_of_the_page_when_they_stop(self) -> None:
        """The app empties the page itself (web/src/dom.rs) where it runs without the loader."""
        rust = (REPO_ROOT / "web" / "src" / "dom.rs").read_text(encoding="utf-8")
        script = (REPO_ROOT / "web" / "crash_overlay.js").read_text(encoding="utf-8")
        kept = []
        for text, listed in (
            (rust, r"const KEPT_WHEN_STOPPED: \[&str; \d\] = \[([^\]]*)\];"),
            (script, r"const KEPT_WHEN_STOPPED = \[([^\]]*)\];"),
        ):
            found = re.search(listed, text)
            self.assertIsNotNone(found)
            assert found is not None
            kept.append(re.findall(r'"([^"]+)"', found[1]))
        self.assertEqual(kept[0], kept[1])
        self.assertIn("overlay", kept[0])
        # The mark that gives them the whole page.
        self.assertIn('class_list().add_1("mr-stopped")', rust)
        self.assertIn('classList.add("mr-stopped")', script)
        self.assertIn("\nbody.mr-stopped {", (REPO_ROOT / "web" / "style.css").read_text(encoding="utf-8"))

    def test_crash_overlay_scaffold_enforces_allowlist_first_wins_unsaved_hint_and_focus(self) -> None:
        """Findings #4, #18, #21, A7-8, A7-9, N3/N4: execute web/crash_overlay.js (with db_gate.js) in Node."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")

        harness = r"""
const assert = require("assert");
const vm = require("vm");

function runScaffold({
  buildMeta = "1.7.0+717c556",
  failStorage = false,
  failSessionStorage = false,
  waitingSw = false,
  hasSession = true,
  search = "",
  clipboard = "ok",
  // Seconds the clock stands at, instead of the time now.
  clock = null,
  sessionForgets = false,
  // What this tab's storage has from the page before, and whether it lets go of it.
  session = {},
  sessionKeeps = false,
} = {}) {
  const attrsMap = new Map();
  // What the body holds, and which of the elements below are within one of these.
  let inBody = [];
  const PARTS = {
    "term": "term-wrap", "avatars": "term-wrap", "video-overlay": "term-wrap", "video-player": "term-wrap",
    "field-text": "field", "field-line": "field", "field-secret": "field",
    "new-search": "new-window", "new-sound": "new-window",
  };
  const partOf = (id) => PARTS[id] ?? /^(?:bar|overlay)(?=-)/.exec(id)?.[0] ?? id;
  const bodyClasses = new Set();
  let activeElement = null;
  let lastFocusOpts = null;
  let reloadCount = 0;
  let swActivated = 0;
  let qsaCount = 0;
  let swRegCount = 0;
  let swControllerListeners = [];
  const swMessageListeners = [];
  const consoleLogs = [];
  const initiallyHidden = new Set([
    "bar", "bar-update", "bar-reload", "video-overlay",
    "overlay", "overlay-note", "overlay-hint", "overlay-actions", "overlay-reset-cache",
    "overlay-link", "overlay-button", "overlay-secondary",
    "overlay-draft", "overlay-draft-status", "overlay-draft-text",
  ]);
  const makeEl = (id) => {
    const attrs = new Map();
    const classes = new Set();
    const captureListeners = new Map();
    const bubbleListeners = new Map();
    const el = {
      id,
      hidden: initiallyHidden.has(id),
      textContent: "",
      value: "",
      paused: false,
      blurred: false,
      disabled: false,
      classList: {
        add(...cs) { for (const c of cs) classes.add(c); },
        remove(...cs) { for (const c of cs) classes.delete(c); },
        contains(c) { return classes.has(c); },
      },
      selected: false,
      selection: null,
      select() { el.selected = true; },
      setSelectionRange(start, end) { el.selection = [start, end]; },
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      addEventListener(ev, fn, capture = false) {
        const map = capture ? captureListeners : bubbleListeners;
        if (!map.has(ev)) map.set(ev, []);
        map.get(ev).push(fn);
      },
      focus(opts) { activeElement = el; lastFocusOpts = opts ?? null; },
      blur() { el.blurred = true; if (activeElement === el) activeElement = null; },
      contains(other) { return !!other && (other === el || partOf(other.id) === id); },
      remove() { inBody = inBody.filter((node) => node !== el); },
      querySelectorAll() {
        qsaCount += 1;
        return Object.keys(PARTS).filter((part) => PARTS[part] === id).map((part) => attrsMap.get(part));
      },
      pause() { el.paused = true; },
      // Whether the browser goes on with the click (follows a link).
      click(how = {}) {
        let stoppedNow = false;
        const ev = {
          isTrusted: true, button: 0, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false,
          defaultPrevented: false,
          stopImmediatePropagation() { stoppedNow = true; },
          preventDefault() { ev.defaultPrevented = true; },
          ...how,
        };
        for (const fn of captureListeners.get("click") || []) {
          fn(ev);
          if (stoppedNow) return !ev.defaultPrevented;
        }
        for (const fn of bubbleListeners.get("click") || []) {
          fn(ev);
          if (stoppedNow) return !ev.defaultPrevented;
        }
        return !ev.defaultPrevented;
      },
    };
    attrsMap.set(id, el);
    return el;
  };
  const ids = [
    "term", "avatars", "bar", "bar-update", "bar-update-text", "bar-reload", "splash",
    "field", "field-text", "field-line", "field-secret",
    "video-overlay", "video-player",
    "overlay", "overlay-text", "overlay-note", "overlay-hint",
    "overlay-actions", "overlay-copy", "overlay-clear", "overlay-reset-cache",
    "overlay-link", "overlay-button", "overlay-secondary",
    "overlay-draft", "overlay-draft-status", "overlay-draft-text",
    // The app's grid and windows, and one that the page's script has never heard of.
    "term-wrap", "new-window", "new-search", "new-sound",
  ];
  for (const id of ids) makeEl(id);
  inBody = ids.filter((id) => partOf(id) === id).map((id) => attrsMap.get(id));
  // Text of the body's own.
  const loose = { textContent: "what a room said", contains: () => false, remove() { inBody = inBody.filter((node) => node !== loose); } };
  inBody.push(loose);

  const storage = new Map();
  if (hasSession) storage.set("mr.session", "{\"version\":1}");
  const localStorage = {
    getItem(k) { return storage.has(k) ? storage.get(k) : null; },
    setItem(k, v) {
      if (failStorage) throw new Error("QuotaExceededError");
      storage.set(k, String(v));
    },
    removeItem(k) {
      storage.delete(k);
      if (k === "mr.tab_owner") ownerRemoved();
    },
  };
  let ownerRemoved = () => {};
  let reloading = () => {};
  const sessionStore = new Map(Object.entries(session));
  const sessionStorage = {
    getItem(k) { return sessionStore.has(k) ? sessionStore.get(k) : null; },
    setItem(k, v) {
      if (failStorage || failSessionStorage) throw new Error("QuotaExceededError");
      if (!sessionForgets) sessionStore.set(k, String(v));
    },
    removeItem(k) {
      if (sessionKeeps) throw new Error("SecurityError");
      sessionStore.delete(k);
    },
  };
  let clipboardText = null;
  let refusedOnce = false;
  const document = {
    get activeElement() { return activeElement; },
    body: { get childNodes() { return inBody; }, classList: { add(...cs) { for (const c of cs) bodyClasses.add(c); } } },
    getElementById(id) { return inBody.includes(attrsMap.get(partOf(id))) ? attrsMap.get(id) : null; },
    querySelector(sel) {
      if (sel === 'meta[name="build"]') {
        return { getAttribute: (k) => (k === "content" ? buildMeta : null) };
      }
      return null;
    },
  };
  const winCapture = new Map();
  const winBubble = new Map();
  const windowObj = {
    onbeforeunload: () => "stay",
    addEventListener(ev, fn, capture = false) {
      const map = capture ? winCapture : winBubble;
      if (!map.has(ev)) map.set(ev, []);
      map.get(ev).push(fn);
    },
    dispatchEvent(type, ev = {}) {
      let stoppedNow = false;
      const eventObj = Object.assign(
        {
          target: windowObj,
          stopImmediatePropagation() { stoppedNow = true; },
          preventDefault() { this.defaultPrevented = true; },
          defaultPrevented: false,
        },
        ev,
      );
      for (const fn of winCapture.get(type) || []) {
        fn(eventObj);
        if (stoppedNow) return eventObj;
      }
      for (const fn of winBubble.get(type) || []) {
        fn(eventObj);
        if (stoppedNow) return eventObj;
      }
      return eventObj;
    },
  };
  const swObj = {
    addEventListener(ev, fn) {
      if (ev === "controllerchange") swControllerListeners.push(fn);
      if (ev === "message") swMessageListeners.push(fn);
    },
    getRegistration() {
      swRegCount += 1;
      return Promise.resolve(
        waitingSw
          ? {
              waiting: {
                postMessage(msg) {
                  if (msg === "activate") {
                    swActivated += 1;
                    for (const fn of swControllerListeners.splice(0)) fn();
                  }
                },
              },
            }
          : null,
      );
    },
  };
  const timers = [];
  let nextTimer = 1;
  const ctx = {
    window: windowObj,
    document,
    localStorage,
    sessionStorage,
    console: { log(msg) { consoleLogs.push(String(msg)); } },
    setTimeout(fn, ms) {
      const id = nextTimer++;
      timers.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const entry = timers.find((x) => x.id === id);
      if (entry) entry.cleared = true;
    },
    location: {
      href: "https://example.invalid/app/" + search + "#frag",
      search,
      reload() { reloadCount += 1; reloading(); },
    },
    // No clipboard at all: as a browser that has none, or none for this page.
    navigator: clipboard === "none" ? { serviceWorker: swObj } : {
      clipboard: {
        writeText(v) {
          if (clipboard === "refuse") return Promise.reject(new Error("NotAllowedError"));
          if (clipboard === "refuse-once" && !refusedOnce) {
            refusedOnce = true;
            return Promise.reject(new Error("NotAllowedError"));
          }
          clipboardText = v;
          return Promise.resolve();
        },
      },
      serviceWorker: swObj,
    },
  };
  // Stand-ins for the browser's databases, for the gate before them.
  ctx.IDBDatabase = class {
    transaction() { return { aborted: 0, addEventListener() {}, abort() { this.aborted += 1; } }; }
  };
  ctx.IDBFactory = class { open() {} deleteDatabase() {} };
  ctx.DOMException = DOMException;
  if (clock !== null) ctx.Date = class extends Date { static now() { return clock * 1000; } };
  vm.runInNewContext(process.env.SCAFFOLD_JS, ctx);
  return {
    api: windowObj.__mrCrashOverlay,
    gate: windowObj.__mrDbGate,
    mayWrite: () => {
      try {
        new ctx.IDBDatabase().transaction("a", "readwrite");
        return true;
      } catch (_) {
        return false;
      }
    },
    beginWrite: () => new ctx.IDBDatabase().transaction("a", "readwrite"),
    onOwnerRemoved: (fn) => { ownerRemoved = fn; },
    onReload: (fn) => { reloading = fn; },
    windowObj,
    // Also what is no longer on the page.
    byId: (id) => attrsMap.get(id),
    onPage: () => inBody.map((node) => node.id ?? "text"),
    putOnPage: (node) => { inBody.push(node); },
    // The crash window and the bar have the whole page (web/style.css).
    wholePage: () => bodyClasses.has("mr-stopped"),
    localStorage,
    sessionStorage,
    swMessageListeners,
    storage,
    sessionStore,
    consoleLogs,
    getActive: () => activeElement,
    getFocusOpts: () => lastFocusOpts,
    getClip: () => clipboardText,
    getReloadCount: () => reloadCount,
    getSwActivated: () => swActivated,
    getQsaCount: () => qsaCount,
    getSwRegCount: () => swRegCount,
    // The timers that are due within so many milliseconds, or all.
    flushTimers: (within = Infinity) => {
      const due = timers.filter((entry) => !(entry.ms > within));
      for (const entry of due) timers.splice(timers.indexOf(entry), 1);
      for (const entry of due) {
        if (!entry.cleared) entry.fn();
      }
    },
  };
}

const validNote = [
  "matrix-rat crash note",
  "version: 1.7.0",
  "build: 1.7.0+717c556",
  "target: wasm32-unknown-unknown",
  "platform: browser",
  "part: web-shell",
  "where: web/src/shell.rs:123",
  "when: 2026-12-16T15:00:00Z",
].join("\n") + "\n";

// 1. Validator accepts canonical note and trapNote(closedKind), rejects hostile inputs.
//    Browser N3 / Nit 1: raw `recordCrash`, `saveNote`, `showNote`, `showStopped` are NOT exported.
{
  const { api, byId, storage } = runScaffold();
  assert.strictEqual(Object.isFrozen(api), true);
  assert.strictEqual(api.recordCrash, undefined);
  assert.strictEqual(api.saveNote, undefined);
  assert.strictEqual(api.showNote, undefined);
  assert.strictEqual(api.showStopped, undefined);
  assert.strictEqual(typeof api.recordTrap, "function");
  assert.strictEqual(typeof api.registerStop, "function");
  assert.strictEqual(typeof api.markCleanStopped, "function");
  assert.strictEqual(api.isValidNote(validNote), true);

  for (const kind of ["wasm-oom-or-trap", "stack-overflow", "module-load-failed", "js-error", "unhandled-rejection"]) {
    const trap = api.trapNote(kind);
    assert.strictEqual(api.isValidNote(trap), true, trap);
    assert.ok(trap.includes("part: js-trap\n"));
    assert.ok(trap.includes("where: " + kind + "\n"), trap);
    assert.ok(trap.includes("version: 1.7.0\n"));
    assert.ok(trap.includes("build: 1.7.0+717c556\n"));
  }

  // Free text / URLs passed to trapNote MUST collapse to `where: unknown`.
  const hostileTrap = api.trapNote("cdn.example.org/app/loader-ab12.js:12");
  assert.strictEqual(api.isValidNote(hostileTrap), true);
  assert.ok(hostileTrap.includes("where: unknown\n"), hostileTrap);
  assert.ok(!hostileTrap.includes("cdn.example.org"));

  const hostileNotes = [
    "draft: my private composer message",
    validNote + "draft: secret\n",
    validNote.replace("web/src/shell.rs:123", "https://evil.invalid/a.js:1"),
    validNote.replace("web/src/shell.rs:123", "@alice:example.org"),
    validNote.replace("web/src/shell.rs:123", "../secret.rs:1"),
    validNote.replace("web/src/shell.rs:123", "/home/alice/a.rs:1"),
    validNote.replace("part: web-shell", "part: custom"),
    validNote.replace("platform: browser", "platform: mobile"),
    validNote.replace("2026-12-16T15:00:00Z", "2026-99-99T99:99:99Z"),
    validNote + " ".repeat(1025),
    validNote.replace("1.7.0", "1.7.0\u0007"),
    validNote.replace("matrix-rat crash note", "fake header"),
    "",
  ];
  for (const bad of hostileNotes) {
    assert.strictEqual(api.isValidNote(bad), false, "should reject: " + JSON.stringify(bad));
  }
  // Free text passed to recordTrap collapses to `where: unknown` and static message.
  assert.strictEqual(api.recordTrap("cdn.example.org/app/loader-ab12.js:12"), true);
  assert.strictEqual(byId("overlay-text").textContent, "matrix-rat stopped.");
  assert.ok(storage.get("mr.crash_note").includes("where: unknown\n"));
  assert.ok(!storage.get("mr.crash_note").includes("cdn.example.org"));
}

// 2. First crash note wins, recordTrap uses closed kind & static message, focus uses preventScroll (#21).
//    Also verifies A1-7 & L5: #overlay-reset-cache revealed ONLY for session crashes with writable
//    sessionStorage, kept visible after clicking "Clear note", and mr.crash_loop counts only
//    wasm-oom-or-trap / stack-overflow (not module-load-failed or js-error).
{
  const { api, byId, storage, sessionStore, consoleLogs, getActive, getFocusOpts, getReloadCount } = runScaffold();
  assert.strictEqual(byId("overlay-reset-cache").hidden, true);
  byId("overlay-secondary").hidden = false;
  assert.strictEqual(api.recordTrap("wasm-oom-or-trap"), true);
  const firstNote = storage.get("mr.crash_note");
  assert.ok(firstNote && firstNote.includes("where: wasm-oom-or-trap\n"), firstNote);
  assert.strictEqual(byId("overlay-text").textContent, "matrix-rat stopped.");
  assert.strictEqual(byId("overlay-note").textContent, firstNote);
  assert.strictEqual(byId("overlay-reset-cache").hidden, false);
  assert.strictEqual(byId("overlay-secondary").hidden, true);
  assert.strictEqual(byId("overlay").getAttribute("data-crash-recorded"), "1");
  assert.strictEqual(getActive().id, "overlay-copy");
  assert.strictEqual(getFocusOpts()?.preventScroll, true);
  assert.deepStrictEqual(consoleLogs, ["matrix-rat: stopped by a trap (wasm-oom-or-trap)"]);
  const loopVal = sessionStore.get("mr.crash_loop") || "";
  assert.ok(/^[0-9]+$/.test(loopVal), "expected 1 timestamp in mr.crash_loop: " + loopVal);

  // Follow-up trap CANNOT overwrite the first note, storage, console, double-count mr.crash_loop,
  // or steal focus off #overlay-copy when teardown() runs before the first-note-wins guard.
  assert.strictEqual(api.recordTrap("js-error"), false);
  assert.strictEqual(storage.get("mr.crash_note"), firstNote);
  assert.strictEqual(byId("overlay-note").textContent, firstNote);
  assert.strictEqual(sessionStore.get("mr.crash_loop"), loopVal);
  assert.strictEqual(consoleLogs.length, 1);
  assert.strictEqual(getActive().id, "overlay-copy");

  // Clear erases storage, hides note, KEEPS #overlay-reset-cache visible (L5), and focuses Reload (#21).
  byId("overlay-clear").click();
  assert.strictEqual(storage.has("mr.crash_note"), false);
  assert.strictEqual(byId("overlay-note").hidden, true);
  assert.strictEqual(byId("overlay-reset-cache").hidden, false);
  assert.strictEqual(getActive().id, "overlay-link");
  assert.strictEqual(getFocusOpts()?.preventScroll, true);

  // Clicking #overlay-reset-cache STILL works after Clear: sets mr.reset_event_cache="1" and reloads.
  byId("overlay-reset-cache").click();
  assert.strictEqual(sessionStore.get("mr.reset_event_cache"), "1");
  assert.strictEqual(getReloadCount(), 1);
}

// 2b. L5 edge cases:
//     - module-load-failed & js-error do NOT count in mr.crash_loop
//     - #overlay-reset-cache stays hidden for module-load-failed, ?demo, no mr.session, or unwritable sessionStorage
{
  const modLoad = runScaffold();
  assert.strictEqual(modLoad.api.recordTrap("module-load-failed"), true);
  assert.strictEqual(modLoad.sessionStore.get("mr.crash_loop"), undefined);
  assert.strictEqual(modLoad.byId("overlay-reset-cache").hidden, true);

  const jsErr = runScaffold();
  assert.strictEqual(jsErr.api.recordTrap("js-error"), true);
  assert.strictEqual(jsErr.sessionStore.get("mr.crash_loop"), undefined);
  assert.strictEqual(jsErr.byId("overlay-reset-cache").hidden, false);

  const demoRun = runScaffold({ search: "?demo" });
  assert.strictEqual(demoRun.api.recordTrap("wasm-oom-or-trap"), true);
  assert.strictEqual(demoRun.sessionStore.get("mr.crash_loop"), undefined);
  assert.strictEqual(demoRun.byId("overlay-reset-cache").hidden, true);

  const noSess = runScaffold({ hasSession: false });
  assert.strictEqual(noSess.api.recordTrap("wasm-oom-or-trap"), true);
  assert.strictEqual(noSess.byId("overlay-reset-cache").hidden, true);

  const noSessStore = runScaffold({ failSessionStorage: true });
  assert.strictEqual(noSessStore.api.recordTrap("wasm-oom-or-trap"), true);
  assert.strictEqual(noSessStore.byId("overlay-reset-cache").hidden, true);
  // Even if somehow clicked when sessionStorage throws, does NOT reload silently without resetting.
  noSessStore.byId("overlay-reset-cache").hidden = false;
  noSessStore.byId("overlay-reset-cache").click();
  assert.strictEqual(noSessStore.getReloadCount(), 0);
  assert.strictEqual(noSessStore.byId("overlay-reset-cache").hidden, true);
}

// 2b-gate. A page that stops writes no more from the moment its locks go: whoever gets them
// may write.
{
  const { api, gate, mayWrite } = runScaffold();
  gate.arm();
  const atRelease = [];
  api.registerLock(() => { atRelease.push(mayWrite()); });
  assert.strictEqual(mayWrite(), true);
  api.teardown();
  assert.deepStrictEqual(atRelease, [false]);
  assert.strictEqual(gate.reopen(), false);
}

// 2b-order. While the page keeps its locks (its worker is ending, or 3 s), nobody else writes,
// so that its own writes go on and end well; the gate is shut for good before the first lock
// goes, whichever way it goes. The entry in mr.tab_owner, which stands for a lock where the
// browser has none, goes the same way, and only if it is this tab's.
async function checkOrder() {
  const own = "0123456789abcdef";
  const other = "fedcba9876543210";
  const after = async (run) => { run(); await new Promise((r) => setImmediate(r)); };
  let end = null;
  const ways = {
    // The panic hook, with a worker that ends, and with one that does not.
    "worker's end": [(it) => { it.api.deferLockRelease(3000); it.api.teardown(); }, (it) => it.api.notifyWorkerStopped()],
    "3 s": [(it) => { it.api.deferLockRelease(3000); it.api.teardown(); }, (it) => it.flushTimers()],
    // A trap of the page's script: the module lives and says when its worker has ended.
    "trap, promise kept": [(it) => {
      it.api.registerStop(() => new Promise((r) => { end = r; }));
      it.api.recordTrap("js-error");
    }, () => end()],
    "trap, 3 s": [(it) => {
      it.api.registerStop(() => new Promise(() => {}));
      it.api.recordTrap("js-error");
    }, (it) => it.flushTimers()],
    // The module is gone, or has nothing to stop.
    "trap, module gone": [null, (it) => {
      it.api.registerStop(() => { throw new WebAssembly.RuntimeError("unreachable"); });
      it.api.recordTrap("wasm-oom-or-trap");
    }],
    "trap, nothing to stop": [null, (it) => { it.api.registerStop(() => undefined); it.api.recordTrap("js-error"); }],
    // A trap in a page that had stopped as it should.
    "trap after the end": [(it) => { it.api.markCleanStopped(); it.api.recordTrap("wasm-oom-or-trap"); }, (it) => it.flushTimers()],
  };
  for (const [way, [begin, goes]] of Object.entries(ways)) {
    for (const named of [own, other]) {
      const it = runScaffold();
      const entry = `${named}:1`;
      it.storage.set("mr.tab_owner", entry);
      it.api.notePeerTab(own);
      it.gate.arm();
      const seen = [];
      it.api.registerLock(() => { seen.push(it.mayWrite()); });
      it.onOwnerRemoved(() => { seen.push(it.mayWrite()); });
      const under = it.beginWrite();
      if (begin !== null) {
        begin(it);
        assert.deepStrictEqual([it.mayWrite(), under.aborted, seen.length], [true, 0, 0], way);
        assert.strictEqual(it.storage.get("mr.tab_owner"), entry, way);
      }
      await after(() => goes(it));
      assert.deepStrictEqual(seen, named === own ? [false, false] : [false], `${way}, ${named}`);
      assert.strictEqual(it.storage.get("mr.tab_owner"), named === own ? undefined : entry, way);
      assert.deepStrictEqual([under.aborted, it.gate.reopen()], [1, false], way);
    }
  }
}

// 2b-peer. A panic over a refused write, with the worker at work, in a page without Web Locks:
// the release waits for the worker, and the page loads again at once. Its entry goes before
// that, behind a gate that is shut for good; the start would take it for another tab's.
{
  const it = runScaffold();
  it.storage.set("mr.tab_owner", "0123456789abcdef:1");
  it.api.notePeerTab("0123456789abcdef");
  it.gate.arm();
  it.gate.shut();
  assert.strictEqual(it.mayWrite(), false);
  let reopens = null;
  it.onOwnerRemoved(() => { reopens = it.gate.refused(); });
  assert.strictEqual(it.api.deferLockRelease(3000), true);
  it.api.teardown();
  assert.strictEqual(it.storage.has("mr.tab_owner"), true);
  assert.strictEqual(it.gate.refused(), true);
  assert.strictEqual(it.api.loadAgainWithin(0), true);
  let atReload = null;
  it.onReload(() => { atReload = [it.storage.has("mr.tab_owner"), it.mayWrite()]; });
  // At once, not after the 3 s that the release of the locks waits for the worker.
  it.flushTimers(0);
  assert.deepStrictEqual(atReload, [false, false]);
  assert.strictEqual(reopens, false, "shut for good before the entry goes");
}

// 2b-again. Loads again by itself twice within half a minute, without asking whether to leave
// and without a crash note for what comes after; then no more, nor where it cannot be counted.
{
  const now = Math.floor(Date.now() / 1000);
  const { api, windowObj, storage, sessionStore, getReloadCount, flushTimers } = runScaffold();
  windowObj.addEventListener("beforeunload", (ev) => ev.preventDefault());
  assert.strictEqual(windowObj.dispatchEvent("beforeunload").defaultPrevented, true);
  assert.strictEqual(api.loadAgainWithin(3000), true);
  assert.strictEqual(windowObj.dispatchEvent("beforeunload").defaultPrevented, false);
  api.recordTrap("wasm-oom-or-trap");
  assert.strictEqual(storage.has("mr.crash_note"), false);
  assert.strictEqual(sessionStore.has("mr.crash_loop"), false);
  assert.strictEqual(getReloadCount(), 0);
  // The timer's reload, for a module that says nothing more; done before, it comes once.
  flushTimers();
  assert.strictEqual(getReloadCount(), 1);
  assert.strictEqual(api.loadAgainWithin(3000), true);
  api.loadAgainNow();
  flushTimers();
  assert.strictEqual(getReloadCount(), 2);
  assert.strictEqual(api.loadAgainWithin(3000), false);
  flushTimers();
  assert.strictEqual(getReloadCount(), 2);
  assert.ok(sessionStore.get("mr.load_again").split(",").length === 2);

  // Half a minute later it may again; what is not a list of times counts for nothing.
  for (const [before, may] of [
    [`${now - 31},${now - 40}`, true], [`${now - 31},${now - 5}`, true], [`${now - 6},${now - 5}`, false],
    ["x,y", true], ["1".repeat(80), true],
    // Exactly half a minute ago counts no more, a second less does.
    [`${now - 30},${now - 5}`, true], [`${now - 29},${now - 5}`, false],
    // Times to come (the clock was set back) count for nothing.
    [`${now + 10},${now + 20}`, true],
  ]) {
    const it = runScaffold({ clock: now });
    it.sessionStore.set("mr.load_again", before);
    assert.strictEqual(it.api.loadAgainWithin(0), may, before);
  }
  // A storage that takes the times and does not keep them cannot count.
  const forgets = runScaffold({ sessionForgets: true });
  assert.strictEqual(forgets.api.loadAgainWithin(0), false);
  forgets.flushTimers();
  assert.strictEqual(forgets.getReloadCount(), 0);
  const called = runScaffold();
  assert.strictEqual(called.api.loadAgainWithin(3000), true);
  called.api.callOffLoadAgain();
  called.flushTimers();
  assert.strictEqual(called.getReloadCount(), 0);
  const nowhere = runScaffold({ failSessionStorage: true });
  assert.strictEqual(nowhere.api.loadAgainWithin(0), false);
  nowhere.flushTimers();
  assert.strictEqual(nowhere.getReloadCount(), 0);
}

// 2b-loses. Where the module said last that loading again would lose something, the page does
// not do so by itself after such a trap: it says "Reload to continue". Once the module says
// that nothing would be lost any more, it does.
for (const [said, reloads] of [[[false], 0], [[false, true], 1]]) {
  const { api, gate, mayWrite, byId, storage, getReloadCount, flushTimers } = runScaffold();
  gate.arm();
  for (const may of said) api.noteByItself(may);
  gate.shut();
  assert.strictEqual(mayWrite(), false);
  assert.strictEqual(api.recordTrap("wasm-oom-or-trap"), false);
  flushTimers();
  assert.strictEqual(getReloadCount(), reloads, said.join());
  assert.strictEqual(storage.has("mr.crash_note"), false);
  assert.strictEqual(byId("overlay").hidden, reloads === 1);
  if (reloads === 0) assert.match(byId("overlay-text").textContent, /Reload to continue\.$/);
}

// 2b-refused. A trap over a write that was refused while the page was frozen is no crash: no
// note, no count towards the reset, the locks go and the page loads again; the third time
// within half a minute it says so instead.
{
  const { api, gate, mayWrite, byId, storage, sessionStore, getReloadCount, flushTimers } = runScaffold();
  let released = 0;
  api.registerLock(() => { released += 1; });
  gate.arm();
  gate.shut();
  assert.strictEqual(mayWrite(), false);
  assert.strictEqual(api.recordTrap("wasm-oom-or-trap"), false);
  flushTimers();
  assert.deepStrictEqual([released, getReloadCount()], [1, 1]);
  assert.strictEqual(api.isCrashRecorded(), false);
  assert.deepStrictEqual([storage.has("mr.crash_note"), sessionStore.has("mr.crash_loop")], [false, false]);
  assert.strictEqual(byId("overlay-note").hidden, true);
}
{
  const { api, gate, mayWrite, byId, storage, sessionStore, getReloadCount, flushTimers } = runScaffold();
  const now = Math.floor(Date.now() / 1000);
  sessionStore.set("mr.load_again", `${now - 9},${now - 4}`);
  gate.arm();
  gate.shut();
  assert.strictEqual(mayWrite(), false);
  api.recordTrap("unhandled-rejection");
  api.recordTrap("wasm-oom-or-trap");
  flushTimers();
  assert.strictEqual(getReloadCount(), 0);
  assert.strictEqual(byId("overlay").hidden, false);
  assert.ok(byId("overlay-text").textContent.endsWith("Reload to continue."));
  assert.strictEqual(byId("overlay-link").textContent, "Reload");
  assert.deepStrictEqual([storage.has("mr.crash_note"), sessionStore.has("mr.crash_loop")], [false, false]);
}
// Refused, but the page had recorded its crash, had stopped as it should, or was shut for good
// since: the trap leads to no loading again. Only the last is a crash that is still to be told.
for (const [before, noted] of [
  [(it) => { it.byId("overlay").setAttribute("data-crash-recorded", "1"); }, false],
  [(it) => { it.api.markCleanStopped(); }, false],
  [(it) => { it.gate.shutForGood(); }, true],
]) {
  const it = runScaffold();
  it.gate.arm();
  it.gate.shut();
  assert.strictEqual(it.mayWrite(), false);
  before(it);
  it.api.recordTrap("wasm-oom-or-trap");
  it.flushTimers();
  assert.strictEqual(it.getReloadCount(), 0, String(before));
  assert.strictEqual(it.storage.has("mr.crash_note"), noted, String(before));
  assert.strictEqual(it.sessionStore.has("mr.crash_loop"), noted, String(before));
}
// A shut gate that refused nothing makes no difference: that is a crash.
{
  const { api, gate, storage, getReloadCount, flushTimers } = runScaffold();
  gate.arm();
  gate.shut();
  api.recordTrap("wasm-oom-or-trap");
  flushTimers();
  assert.deepStrictEqual([storage.has("mr.crash_note"), getReloadCount()], [true, 0]);
}

// 2c. Nit 2 (repeated teardown skips redundant DOM/SW queries) & Nit 3 (throwing err.name getter)
{
  const { api, windowObj, storage, getQsaCount, getSwRegCount } = runScaffold({ waitingSw: true });
  let lock1 = 0;
  let lock2 = 0;
  let mic2 = 0;
  api.registerLock(() => { lock1 += 1; });
  api.teardown();
  assert.strictEqual(lock1, 1);
  const qsa1 = getQsaCount();
  const sw1 = getSwRegCount();
  assert.ok(qsa1 >= 1 && sw1 >= 1);

  // Subsequent teardown only handles newly registered locks/streams without repeating DOM/SW queries.
  api.registerLock(() => { lock2 += 1; });
  api.registerMediaStream({ getTracks: () => [{ stop() { mic2 += 1; } }] });
  api.teardown();
  assert.strictEqual(lock2, 1);
  assert.strictEqual(mic2, 1);
  assert.strictEqual(getQsaCount(), qsa1);
  assert.strictEqual(getSwRegCount(), sw1);

  // Nit 3: rejection value whose `.name` getter throws must NOT make listener throw.
  const hostileReason = {};
  Object.defineProperty(hostileReason, "name", { get() { throw new Error("CANARY_THROWING_GETTER"); } });
  windowObj.dispatchEvent("unhandledrejection", { reason: hostileReason });
  const stored = storage.get("mr.crash_note") || "";
  assert.ok(stored.includes("where: unhandled-rejection\n"), stored);
  assert.ok(!stored.includes("CANARY_THROWING_GETTER"));
}

// 2d. M1 registerStop: defers lock release until live Rust stop promise settles, and releases
//     synchronously if stopHandler throws (Wasm genuinely dead).
async function checkRegisterStop() {
  // Async stop handler: locks stay held until stop promise resolves!
  {
    const { api } = runScaffold();
    let resolveStop;
    let stopCalled = 0;
    let lockReleased = 0;
    api.registerLock(() => { lockReleased += 1; });
    api.registerStop(() => {
      stopCalled += 1;
      return new Promise((r) => { resolveStop = r; });
    });
    api.recordTrap("unhandled-rejection");
    assert.strictEqual(stopCalled, 1);
    assert.strictEqual(lockReleased, 0, "locks must NOT release before worker stop finishes");
    resolveStop();
    await new Promise((r) => setImmediate(r));
    assert.strictEqual(lockReleased, 1, "locks release once worker stop settles");
  }
  // Throwing stop handler (dead/trapped Wasm): locks release synchronously at once!
  {
    const { api } = runScaffold();
    let lockReleased = 0;
    api.registerLock(() => { lockReleased += 1; });
    api.registerStop(() => { throw new WebAssembly.RuntimeError("unreachable"); });
    api.recordTrap("wasm-oom-or-trap");
    assert.strictEqual(lockReleased, 1, "locks must release immediately when Wasm stop throws");
  }
  // Panic-hook deferral: deferLockRelease keeps locks held through teardown() until
  // notifyWorkerStopped() releases them immediately, while calling notifyWorkerStopped()
  // before stopped/deferLockRelease is a no-op.
  {
    const { api, flushTimers } = runScaffold();
    let lockReleased = 0;
    api.registerLock(() => { lockReleased += 1; });
    api.notifyWorkerStopped();
    assert.strictEqual(lockReleased, 0, "notifyWorkerStopped before stopped must not release locks");
    assert.strictEqual(api.deferLockRelease(3000), true);
    api.teardown();
    assert.strictEqual(lockReleased, 0, "teardown must keep locks held while deferred");
    api.notifyWorkerStopped();
    assert.strictEqual(lockReleased, 1, "notifyWorkerStopped releases deferred locks immediately");
    flushTimers();
    assert.strictEqual(lockReleased, 1, "cleared timer must not double-release");
  }
  // Panic-hook deferral fallback timer: if the worker never notifies, JS timer releases locks.
  {
    const { api, flushTimers } = runScaffold();
    let lockReleased = 0;
    api.registerLock(() => { lockReleased += 1; });
    assert.strictEqual(api.deferLockRelease(3000), true);
    api.teardown();
    assert.strictEqual(lockReleased, 0);
    flushTimers();
    assert.strictEqual(lockReleased, 1, "fallback timer must release deferred locks when worker stalls");
  }
}

// 3. Teardown runs BEFORE first-note-wins early return (review-crash-note.md carry-over, A7-8, A7-9):
//    even when Rust already set data-crash-recorded="1", JS trap still releases locks, blurs
//    activeElement, takes all but the bar and the crash window out of the page (with what was typed
//    into it), pauses media, stops mic tracks, and blocks beforeunload.
{
  const { api, windowObj, byId, storage, onPage, putOnPage, getActive } = runScaffold();
  storage.set("mr.crash_note", validNote);
  byId("overlay").setAttribute("data-crash-recorded", "1");
  byId("overlay-note").textContent = validNote;
  byId("overlay-note").hidden = false;

  let lockReleased = 0;
  let micStopped = 0;
  let detachedPaused = 0;
  api.registerLock(() => { lockReleased += 1; });
  api.registerMediaStream({ getTracks: () => [{ stop() { micStopped += 1; } }] });
  api.registerMediaElement({ pause() { detachedPaused += 1; } });

  byId("field").hidden = false;
  byId("field-text").value = "what was written";
  byId("new-search").value = "what was searched for";
  byId("field-secret").value = "TOP_SECRET_RECOVERY_KEY";
  byId("field-secret").focus();
  byId("video-overlay").hidden = false;
  assert.ok(["term-wrap", "field", "splash", "new-window", "text"].every((id) => onPage().includes(id)));

  // Register a simulated dead-Wasm beforeunload handler that would prompt if invoked.
  let wasmBeforeUnloadCalled = false;
  windowObj.addEventListener("beforeunload", (ev) => {
    wasmBeforeUnloadCalled = true;
    ev.preventDefault();
  });

  // Dispatch a follow-up WebAssembly.RuntimeError on window.
  windowObj.dispatchEvent("error", { error: new WebAssembly.RuntimeError("CANARY_RAW_ERR_MSG") });

  // Original Rust note stayed untouched (first note wins)...
  assert.strictEqual(storage.get("mr.crash_note"), validNote);
  assert.strictEqual(byId("overlay-note").textContent, validNote);
  // ...AND teardown STILL ran completely!
  assert.strictEqual(lockReleased, 1);
  assert.strictEqual(micStopped, 1);
  assert.strictEqual(detachedPaused, 1);
  assert.strictEqual(byId("field-secret").value, "");
  assert.strictEqual(byId("field-secret").blurred, true);
  assert.strictEqual(getActive(), null);
  assert.strictEqual(byId("field-text").value, "");
  assert.strictEqual(byId("new-search").value, "");
  assert.strictEqual(byId("video-player").paused, true);
  assert.strictEqual(byId("new-sound").paused, true);
  assert.deepStrictEqual(onPage(), ["bar", "overlay"]);
  assert.strictEqual(windowObj.onbeforeunload, null);
  // A module that still lives put something there after that: it goes with the next one.
  putOnPage(byId("new-window"));
  api.teardown();
  assert.deepStrictEqual(onPage(), ["bar", "overlay"]);

  // Capture-phase beforeunload guard blocks the dead Wasm handler from prompting.
  const bu = windowObj.dispatchEvent("beforeunload", {});
  assert.strictEqual(wasmBeforeUnloadCalled, false);
  assert.strictEqual(bu.defaultPrevented, false);
}

// 4. Window error & unhandledrejection classify traps into closed kinds without leaking err.message.
{
  const { windowObj, storage, consoleLogs } = runScaffold();
  windowObj.dispatchEvent("unhandledrejection", {
    reason: new RangeError("CANARY_STACK_SECRET https://secret.example/u"),
  });
  const stored = storage.get("mr.crash_note");
  assert.ok(stored && stored.includes("where: stack-overflow\n"), stored);
  assert.ok(!stored.includes("CANARY_STACK_SECRET"));
  assert.ok(!stored.includes("secret.example"));
  assert.deepStrictEqual(consoleLogs, ["matrix-rat: stopped by a trap (stack-overflow)"]);
}
{
  const { windowObj, storage } = runScaffold();
  windowObj.dispatchEvent("error", {
    error: new WebAssembly.RuntimeError("CANARY_OOM_SECRET"),
    filename: "https://secret.invalid/app.js",
  });
  const stored = storage.get("mr.crash_note");
  assert.ok(stored && stored.includes("where: wasm-oom-or-trap\n"), stored);
  assert.ok(!stored.includes("CANARY_OOM_SECRET"));
  assert.ok(!stored.includes("secret.invalid"));
}

// 4b. Benign Chromium ResizeObserver loop notifications are ignored on window "error",
//     while real ResizeObserver-prefixed Error objects and unrelated error:null events still trap.
{
  const benign1 = runScaffold();
  benign1.windowObj.dispatchEvent("error", {
    error: null,
    message: "ResizeObserver loop completed with undelivered notifications.",
  });
  benign1.windowObj.dispatchEvent("error", {
    error: undefined,
    message: "ResizeObserver loop limit exceeded",
  });
  assert.strictEqual(benign1.byId("overlay").hidden, true);
  assert.strictEqual(benign1.storage.get("mr.crash_note"), undefined);
  assert.strictEqual(benign1.consoleLogs.length, 0);

  const realErr = runScaffold();
  realErr.windowObj.dispatchEvent("error", {
    error: new Error("ResizeObserver loop real error"),
    message: "ResizeObserver loop real error",
  });
  assert.strictEqual(realErr.byId("overlay").hidden, false);
  assert.ok((realErr.storage.get("mr.crash_note") || "").includes("where: js-error\n"));

  const hostileMsg = runScaffold();
  const hostileEv = { error: null };
  Object.defineProperty(hostileEv, "message", { get() { throw new Error("CANARY_MSG_GETTER"); } });
  hostileMsg.windowObj.dispatchEvent("error", hostileEv);
  assert.strictEqual(hostileMsg.byId("overlay").hidden, false);
  assert.ok((hostileMsg.storage.get("mr.crash_note") || "").includes("where: js-error\n"));
  assert.ok(!(hostileMsg.storage.get("mr.crash_note") || "").includes("CANARY_MSG_GETTER"));
}

// 4c. Clean stop (takeover/logout/quit) keeps overlay, mr.crash_note, and mr.crash_loop
//     untouched on late traps; plain js-error/unhandledrejection do not release locks, while
//     CRASH_LOOP_KINDS (wasm-oom-or-trap, stack-overflow) call deferLockRelease(3000) so a
//     Wasm trap before worker_stopped() cannot hold tab locks forever.
{
  const { api, windowObj, byId, storage, sessionStore, consoleLogs, flushTimers } = runScaffold();
  let lockReleased = 0;
  let stopCalled = 0;
  api.registerLock(() => { lockReleased += 1; });
  api.registerStop(() => { stopCalled += 1; });
  byId("overlay").hidden = false;
  byId("overlay-text").textContent = "matrix-rat was opened in another tab or window; this page stopped. Reload to use it here.";
  api.markCleanStopped();

  assert.strictEqual(api.recordTrap("js-error"), false);
  windowObj.dispatchEvent("error", { error: new Error("late error after takeover") });
  windowObj.dispatchEvent("unhandledrejection", { reason: new Error("late rejection") });
  flushTimers();
  assert.strictEqual(lockReleased, 0, "non-crash-loop errors after clean stop must not release locks");
  assert.strictEqual(stopCalled, 0);

  assert.strictEqual(api.recordTrap("wasm-oom-or-trap"), false);
  assert.strictEqual(lockReleased, 0, "clean-stop wasm trap defers lock release via 3s timer");
  flushTimers();
  assert.strictEqual(lockReleased, 1, "clean-stop wasm trap releases deferred locks when timer fires");

  assert.strictEqual(stopCalled, 0);
  assert.strictEqual(
    byId("overlay-text").textContent,
    "matrix-rat was opened in another tab or window; this page stopped. Reload to use it here.",
  );
  assert.strictEqual(byId("overlay").getAttribute("data-crash-recorded"), null);
  assert.strictEqual(byId("overlay-note").hidden, true);
  assert.strictEqual(storage.get("mr.crash_note"), undefined);
  assert.strictEqual(sessionStore.get("mr.crash_loop"), undefined);
  assert.strictEqual(consoleLogs.length, 0);
}
{
  const { api, windowObj, byId, storage, sessionStore, consoleLogs, flushTimers } = runScaffold();
  let lockReleased = 0;
  api.registerLock(() => { lockReleased += 1; });
  byId("overlay").hidden = false;
  api.markCleanStopped();
  windowObj.dispatchEvent("unhandledrejection", { reason: new RangeError("late stack overflow") });
  assert.strictEqual(lockReleased, 0);
  flushTimers();
  assert.strictEqual(lockReleased, 1, "clean-stop stack-overflow also releases deferred locks");
  assert.strictEqual(byId("overlay").getAttribute("data-crash-recorded"), null);
  assert.strictEqual(storage.get("mr.crash_note"), undefined);
  assert.strictEqual(sessionStore.get("mr.crash_loop"), undefined);
  assert.strictEqual(consoleLogs.length, 0);
}

// 5. Pure-JS #bar-reload SW activation fallback works when stopped without entering dead Wasm (A7-9).
async function checkBarReload() {
  const { api, byId, getSwActivated, getReloadCount } = runScaffold({ waitingSw: true });
  let deadWasmCalled = false;
  byId("bar-reload").addEventListener("click", () => { deadWasmCalled = true; });
  assert.strictEqual(api.recordTrap("js-error"), true);
  await new Promise((r) => setImmediate(r));
  assert.strictEqual(byId("bar-update").hidden, false);
  assert.strictEqual(byId("bar-reload").hidden, false);
  byId("bar-reload").click();
  await new Promise((r) => setImmediate(r));
  assert.strictEqual(deadWasmCalled, false);
  assert.strictEqual(getSwActivated(), 1);
  assert.strictEqual(getReloadCount(), 1);
}

// 6. Finding #18: failed localStorage.setItem shows honest unsaved hint ("copy it now").
{
  const { api, byId } = runScaffold({ failStorage: true });
  assert.strictEqual(api.recordTrap("js-error"), true);
  assert.ok(byId("overlay-note").textContent.includes("where: js-error\n"));
  assert.strictEqual(byId("overlay-hint").hidden, false);
  assert.ok(byId("overlay-hint").textContent.includes("Not saved locally"), byId("overlay-hint").textContent);
  assert.ok(byId("overlay-hint").textContent.includes("copy it now"), byId("overlay-hint").textContent);
}

// 6b. What the app had drawn goes when it stops, however it stops. When this page's login
//     then ends in another tab, the stopped page loads again: its record is gone, ended by
//     the server, or another login's. A page that still runs waits for its stop; new tokens,
//     a soft logout and other keys change nothing, nor does a page without a login of its own.
{
  const RECORD = { version: 1, user: "@a:example.invalid", device: "ONE", tokens: { access: "t1" } };
  const start = (options) => {
    const run = runScaffold(options);
    run.touch = (record, event = {}) => {
      if (record === null) run.storage.delete("mr.session");
      else run.storage.set("mr.session", typeof record === "string" ? record : JSON.stringify(record));
      run.windowObj.dispatchEvent("storage", { storageArea: run.localStorage, key: "mr.session", ...event });
    };
    run.storage.set("mr.session", JSON.stringify(RECORD));
    return run;
  };
  const stops = {
    clean: (run) => run.api.markCleanStopped(),
    teardown: (run) => run.api.teardown(),
    trap: (run) => run.api.recordTrap("js-error"),
  };
  const ends = {
    "logged out": null,
    "ended by the server": { version: 1, user: RECORD.user, device: "ONE", ended: true },
    "another device": { ...RECORD, device: "TWO" },
    "another account": { ...RECORD, user: "@b:example.invalid" },
  };
  const goesOn = {
    "new tokens": { ...RECORD, tokens: { access: "t2", refresh: "r2" } },
    "a soft logout": { version: 1, user: RECORD.user, device: "ONE", soft_logout: true },
    "one that cannot be read": "{ cut short",
    "one of another form": { version: 99 },
  };
  for (const [name, stop] of Object.entries(stops)) {
    for (const [what, record] of Object.entries(ends)) {
      const about = name + ", " + what;
      const run = start();
      run.api.noteOwnLogin(true);
      assert.ok(run.onPage().includes("term-wrap") && !run.wholePage(), about);
      run.sessionStore.set("mr.open_room", "a room's ID");
      run.sessionStore.set("mr.load_again", "1");
      stop(run);
      assert.deepStrictEqual(run.onPage(), ["bar", "overlay"], about);
      assert.ok(run.wholePage(), about);
      for (const other of Object.values(goesOn)) run.touch(other);
      run.windowObj.dispatchEvent("storage", { storageArea: run.localStorage, key: "mr.passphrase", newValue: null });
      assert.strictEqual(run.getReloadCount(), 0, about + ": the login lives");
      assert.ok(run.sessionStore.has("mr.open_room"), about + ": the login lives");
      // Another tab's sessionStorage has nothing to do with it.
      run.touch(record, { storageArea: run.sessionStorage });
      assert.strictEqual(run.getReloadCount(), 0, about);
      run.touch(record);
      assert.strictEqual(run.getReloadCount(), 1, about);
      assert.strictEqual(run.sessionStore.get("mr.logged_out_elsewhere"), "1", about);
      assert.ok(!run.sessionStore.has("mr.open_room"), about);
      assert.ok(!run.sessionStore.has("mr.load_again"), about);
      run.touch(null);
      assert.strictEqual(run.getReloadCount(), 1, about + ": once");

      // The word of the record before the one to stop.
      const early = start();
      early.api.noteOwnLogin(true);
      early.touch(record);
      assert.strictEqual(early.getReloadCount(), 0, about + ": it still runs");
      assert.ok(early.onPage().includes("term-wrap"), about);
      stop(early);
      assert.strictEqual(early.getReloadCount(), 1, about);
    }

    // Logged out elsewhere while this page waited or ran, then a login here: the stop
    // that follows is about that one, which lives.
    for (const before of [false, true]) {
      const again = start();
      if (before) again.api.noteOwnLogin(true);
      again.touch(null);
      again.storage.set("mr.session", JSON.stringify({ ...RECORD, device: "TWO" }));
      again.api.noteOwnLogin(true);
      stop(again);
      again.touch({ ...RECORD, device: "TWO", tokens: { access: "t3" } });
      assert.strictEqual(again.getReloadCount(), 0, name + ": the new login lives");
      again.touch(null);
      assert.strictEqual(again.getReloadCount(), 1, name + ": until it ends");
    }

    // Its own logout, or a page that never had a login: another tab's changes nothing.
    for (const words of [[], [true, false]]) {
      const none = start();
      for (const word of words) none.api.noteOwnLogin(word);
      stop(none);
      none.touch(null);
      assert.strictEqual(none.getReloadCount(), 0, name + ": no login of its own");
    }

    // The record goes at this page's own logout before the app says so: a stop in between
    // is not another tab's logout.
    const own = start();
    own.api.noteOwnLogin(true);
    own.storage.delete("mr.session");
    stop(own);
    assert.strictEqual(own.getReloadCount(), 0, name + ": its own logout");
  }

  const emptied = start();
  emptied.api.noteOwnLogin(true);
  emptied.api.markCleanStopped();
  emptied.touch(null, { key: null });
  assert.strictEqual(emptied.getReloadCount(), 1);

  // Without a place for the mark the page still loads again (and then starts).
  const full = start({ failSessionStorage: true });
  full.api.noteOwnLogin(true);
  full.api.markCleanStopped();
  full.touch(null);
  assert.strictEqual(full.getReloadCount(), 1);
}

// 6c. The start that this leads to says why the page stopped, and leaves no mark.
{
  const run = runScaffold({ hasSession: false });
  assert.strictEqual(run.api.showLoggedOutElsewhere(), false);
  assert.strictEqual(run.byId("overlay").hidden, true);
  run.sessionStore.set("mr.logged_out_elsewhere", "1");
  assert.strictEqual(run.api.showLoggedOutElsewhere(), true);
  assert.strictEqual(run.sessionStore.has("mr.logged_out_elsewhere"), false);
  assert.strictEqual(run.byId("overlay").hidden, false);
  assert.strictEqual(
    run.byId("overlay-text").textContent,
    "matrix-rat was logged out in another tab or window; this page stopped. Reload to use it here.",
  );
  assert.strictEqual(run.byId("overlay-link").hidden, false);
  assert.strictEqual(run.byId("overlay-link").textContent, "Reload");
  assert.deepStrictEqual(run.onPage(), ["bar", "overlay"]);
  assert.strictEqual(run.storage.has("mr.crash_note"), false);
  // Stopped cleanly: a late error of the browser's changes nothing of it.
  assert.strictEqual(run.api.recordTrap("js-error"), false);
  assert.strictEqual(run.storage.has("mr.crash_note"), false);
  // A click on a notification is not for this page: it tells the service worker so.
  const answers = [];
  const ports = [{ postMessage: (answer) => answers.push(answer) }];
  for (const data of [null, { type: "notice-click" }, { type: "notice-probe" }]) {
    for (const fn of run.swMessageListeners) fn({ data, ports });
  }
  assert.strictEqual(JSON.stringify(answers), JSON.stringify([{ owns: false, ready: false, pending: false }]));
}

// 6d. "Reload" on a page that another tab took the session from: the tap leaves its time for the
// start it leads to, and the link does its work. Not on another stopped page, nor for a click
// of a script's, nor for one that opens another tab, which would get a copy of the mark.
{
  const now = 1700000000;
  const tap = ({ of = "", how = {}, ...env } = {}) => {
    const run = runScaffold({ clock: now, ...env });
    const link = run.byId("overlay-link");
    if (of !== null) link.setAttribute("data-take-back", of);
    assert.strictEqual(link.click(how), true, "the link is a plain link");
    return run.sessionStore.get("mr.take_back");
  };
  assert.strictEqual(tap(), String(now * 1000));
  assert.strictEqual(tap({ of: null }), undefined, "a page that stopped for another reason");
  for (const how of [
    { isTrusted: false }, { button: 1 }, { ctrlKey: true }, { metaKey: true }, { shiftKey: true }, { altKey: true },
  ]) {
    assert.strictEqual(tap({ how }), undefined, JSON.stringify(how));
  }
  assert.strictEqual(tap({ failSessionStorage: true }), undefined, "a storage that takes nothing");
  // A page that crashed has a link too, and no session to take back.
  const crashed = runScaffold({ clock: now });
  crashed.api.recordTrap("wasm-oom-or-trap");
  assert.strictEqual(crashed.byId("overlay-link").hidden, false);
  assert.strictEqual(crashed.byId("overlay-link").click(), true);
  assert.strictEqual(crashed.sessionStore.has("mr.take_back"), false);
}

// 6e. The start it leads to: the mark is out of the storage before anything else runs, counts
// once, and only for a few seconds.
{
  const now = 1700000000;
  const start = (at, env = {}) => runScaffold({ clock: now, session: { "mr.take_back": at }, ...env });
  const fresh = start(String(now * 1000 - 1500));
  assert.strictEqual(fresh.sessionStore.has("mr.take_back"), false, "gone before it is asked for");
  assert.strictEqual(fresh.api.takeBackAsked(), true);
  assert.strictEqual(fresh.api.takeBackAsked(), false, "once");
  for (const [at, counts] of [
    [String(now * 1000), true], [String(now * 1000 - 10000), true], [String(now * 1000 - 10001), false],
    // The clock was set back, or it is no time at all.
    [String(now * 1000 + 1), false], ["", false], ["1", false], ["true", false],
    ["-5", false], [`${now * 1000} `, false], ["9".repeat(40), false],
  ]) {
    const run = start(at);
    assert.strictEqual(run.sessionStore.has("mr.take_back"), false, at);
    assert.strictEqual(run.api.takeBackAsked(), counts, at);
  }
  assert.strictEqual(runScaffold({ clock: now }).api.takeBackAsked(), false, "no mark");
  // One that stays in the storage would count for the next start too.
  assert.strictEqual(start(String(now * 1000), { sessionKeeps: true }).api.takeBackAsked(), false);
  // The start that says that the login ended elsewhere starts nothing, and uses it up as well.
  const ended = start(String(now * 1000), { session: { "mr.take_back": String(now * 1000), "mr.logged_out_elsewhere": "1" } });
  assert.strictEqual(ended.api.showLoggedOutElsewhere(), true);
  assert.strictEqual(ended.sessionStore.size, 0);
}

Promise.all([checkBarReload(), checkRegisterStop(), checkOrder()]).catch((err) => { console.error(err); process.exit(1); });

// 7. "Copy unsent draft" copies the text the module left on the button (a property,
//    never shown) and says "Copied"; where the browser refuses, or has no clipboard, it
//    says so and shows the text, selected, for a copy by hand.
(async () => {
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  {
    const { byId, getClip } = runScaffold();
    const button = byId("overlay-draft");
    button.textContent = "Copy unsent draft";
    button.click();
    await settle();
    assert.strictEqual(getClip(), null, "nothing left on the button: nothing copied");
    button.__mrDraft = "half a sentence";
    button.click();
    await settle();
    assert.strictEqual(getClip(), "half a sentence");
    assert.strictEqual(button.textContent, "Copied");
    assert.strictEqual(byId("overlay-draft-status").hidden, true);
    assert.strictEqual(byId("overlay-draft-text").hidden, true);
    assert.strictEqual(byId("overlay-draft-text").value, "");
  }
  for (const clipboard of ["refuse", "none"]) {
    const { byId, getClip, getActive } = runScaffold({ clipboard });
    const button = byId("overlay-draft");
    // As after an earlier copy that went.
    button.textContent = "Copied";
    button.__mrDraft = "half a sentence";
    button.click();
    await settle();
    assert.strictEqual(getClip(), null, clipboard);
    assert.strictEqual(button.textContent, "Copy unsent draft", clipboard);
    const status = byId("overlay-draft-status");
    assert.strictEqual(status.hidden, false, clipboard);
    assert.strictEqual(status.textContent, "Couldn't copy; select the text and copy it by hand");
    const field = byId("overlay-draft-text");
    assert.strictEqual(field.hidden, false, clipboard);
    assert.strictEqual(field.value, "half a sentence", clipboard);
    assert.strictEqual(field.selected, true, clipboard);
    assert.deepStrictEqual(field.selection, [0, "half a sentence".length], clipboard);
    assert.strictEqual(getActive().id, "overlay-draft-text", clipboard);
  }
  // Refused, then copied (the user allowed it): the failure and the text shown for it go.
  {
    const { byId, getClip } = runScaffold({ clipboard: "refuse-once" });
    const button = byId("overlay-draft");
    button.__mrDraft = "half a sentence";
    button.click();
    await settle();
    assert.strictEqual(byId("overlay-draft-status").hidden, false);
    assert.strictEqual(byId("overlay-draft-text").hidden, false);
    button.click();
    await settle();
    assert.strictEqual(getClip(), "half a sentence");
    assert.strictEqual(button.textContent, "Copied");
    assert.strictEqual(byId("overlay-draft-status").hidden, true);
    assert.strictEqual(byId("overlay-draft-status").textContent, "");
    assert.strictEqual(byId("overlay-draft-text").hidden, true);
    assert.strictEqual(byId("overlay-draft-text").value, "");
  }
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"""
        env = dict(os.environ, SCAFFOLD_JS=post_build.load_crash_overlay(REPO_ROOT))
        res = subprocess.run(
            [node, "-e", harness],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")

    def test_the_loader_and_the_module_say_the_same_of_a_refused_write(self) -> None:
        page = (Path(post_build.__file__).resolve().parents[1] / "src/page.rs").read_text(encoding="utf-8")
        said = re.search(r'const RELOAD_TO_CONTINUE: &str = "(.*?)";', page, re.S)
        self.assertIsNotNone(said)
        self.assertEqual(re.sub(r"\\\n\s*", "", said.group(1)), post_build.RELOAD_TO_CONTINUE_MSG)
        self.assertIn(post_build.RELOAD_TO_CONTINUE_MSG, post_build.CRASH_STOPPED_MESSAGES)

    def test_the_gate_before_the_stores_refuses_writes_only_while_it_is_shut(self) -> None:
        """web/db_gate.js in Node, on stand-ins for the browser's databases: nothing is wrapped
        before `arm`, a shut gate refuses at once and lets reading through, writes under way
        are undone, and after a refusal it does not open again."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        harness = r"""
const assert = require("assert");
const vm = require("vm");

function page() {
  class Target {
    constructor() { this.on = new Map(); }
    addEventListener(type, fn) {
      if (!this.on.has(type)) this.on.set(type, []);
      this.on.get(type).push(fn);
    }
    fire(type) {
      let stopped = false;
      const ev = { type, target: this, stopImmediatePropagation() { stopped = true; } };
      for (const fn of this.on.get(type) || []) {
        if (stopped) return;
        fn(ev);
      }
    }
  }
  class Tx extends Target {
    constructor(mode) { super(); this.mode = mode; this.aborted = 0; this.committing = false; }
    abort() {
      if (this.committing) throw new Error("InvalidStateError");
      this.aborted += 1;
    }
  }
  // What reached the browser, whichever of its functions it was.
  const made = [];
  class IDBDatabase {
    transaction(stores, mode, options) {
      const tx = new Tx(mode === undefined ? "readonly" : mode);
      tx.asked = [this, stores, mode, options];
      made.push(tx);
      return tx;
    }
  }
  class IDBFactory {
    open(name, version) {
      const request = new Target();
      request.asked = [this, name, version];
      request.transaction = null;
      made.push(request);
      return request;
    }
    deleteDatabase(name) {
      const request = { asked: [this, name] };
      made.push(request);
      return request;
    }
  }
  const window = {};
  const ctx = { window, IDBDatabase, IDBFactory, DOMException, Reflect };
  const plain = {
    transaction: IDBDatabase.prototype.transaction,
    open: IDBFactory.prototype.open,
    deleteDatabase: IDBFactory.prototype.deleteDatabase,
  };
  vm.runInNewContext(process.env.GATE_JS, ctx);
  return { gate: window.__mrDbGate, db: new IDBDatabase(), factory: new IDBFactory(), Tx, IDBDatabase, IDBFactory, plain, made };
}
const refusedWith = (fn) => assert.throws(fn, (err) => err.name === "AbortError");

// Not armed (the demo, a page without the app): the browser's own functions, whatever is called.
{
  const { gate, db, IDBDatabase, IDBFactory, plain } = page();
  assert.strictEqual(Object.isFrozen(gate), true);
  gate.shutForNew();
  gate.shut();
  assert.strictEqual(IDBDatabase.prototype.transaction, plain.transaction);
  assert.strictEqual(IDBFactory.prototype.open, plain.open);
  assert.strictEqual(IDBFactory.prototype.deleteDatabase, plain.deleteDatabase);
  assert.strictEqual(db.transaction("a", "readwrite").mode, "readwrite");
  assert.strictEqual(gate.reopen(), true);
  assert.strictEqual(gate.refused(), false);
}
// Armed and open: the calls go through as they were made. Armed again, it is wrapped once.
{
  const { gate, db, factory, IDBDatabase, IDBFactory, plain, made } = page();
  const now = () => [IDBDatabase.prototype.transaction, IDBFactory.prototype.open, IDBFactory.prototype.deleteDatabase];
  gate.arm();
  const once = now();
  assert.ok(once.every((fn, i) => fn !== [plain.transaction, plain.open, plain.deleteDatabase][i]));
  gate.arm();
  assert.ok(now().every((fn, i) => fn === once[i]));
  const options = { durability: "relaxed" };
  assert.deepStrictEqual(db.transaction(["a", "b"], "readwrite", options).asked, [db, ["a", "b"], "readwrite", options]);
  assert.strictEqual(db.transaction("a").mode, "readonly");
  assert.deepStrictEqual(factory.open("x", 3).asked, [factory, "x", 3]);
  assert.deepStrictEqual(factory.deleteDatabase("x").asked, [factory, "x"]);
  assert.strictEqual(made.length, 4);
}
// Shut and nothing asked for: it opens again, and writes go through.
{
  const { gate, db } = page();
  gate.arm();
  gate.shut();
  assert.strictEqual(db.transaction("a").mode, "readonly");
  assert.strictEqual(db.transaction("a", "readonly").mode, "readonly");
  assert.strictEqual(gate.refused(), false);
  assert.strictEqual(gate.reopen(), true);
  assert.strictEqual(db.transaction("a", "readwrite").mode, "readwrite");
}
// Shut: a write, an open and a delete are refused at once, before the browser hears of them;
// it stays shut, also after another freeze.
for (const ask of [
  ({ db }) => db.transaction("a", "readwrite"),
  ({ factory }) => factory.open("x"),
  ({ factory }) => factory.deleteDatabase("x"),
]) for (const how of ["shut", "shutForNew"]) {
  const it = page();
  it.gate.arm();
  ask(it);
  assert.strictEqual(it.made.length, 1);
  it.made.length = 0;
  it.gate[how]();
  refusedWith(() => ask(it));
  assert.strictEqual(it.made.length, 0);
  assert.strictEqual(it.gate.refused(), true);
  assert.strictEqual(it.gate.reopen(), false);
  it.gate.shut();
  assert.strictEqual(it.gate.reopen(), false);
  refusedWith(() => ask(it));
}
// A write under way is undone and counts as refused; one that ended before does not.
{
  const { gate, db } = page();
  gate.arm();
  const [done, undone, reading, under] = [
    db.transaction("a", "readwrite"), db.transaction("a", "readwrite"),
    db.transaction("a"), db.transaction("a", "readwrite"),
  ];
  done.fire("complete");
  undone.fire("abort");
  gate.shut();
  assert.deepStrictEqual([done, undone, reading, under].map((tx) => tx.aborted), [0, 0, 0, 1]);
  assert.strictEqual(gate.refused(), true);
  assert.strictEqual(gate.reopen(), false);
}
// One the browser is finishing already is stored: nothing was refused.
{
  const { gate, db } = page();
  gate.arm();
  db.transaction("a", "readwrite").committing = true;
  gate.shut();
  assert.strictEqual(gate.refused(), false);
  assert.strictEqual(gate.reopen(), true);
}
// Going into the back-forward cache: what is under way may finish, nothing new begins.
{
  const { gate, db } = page();
  gate.arm();
  const draft = db.transaction("a", "readwrite");
  gate.shutForNew();
  assert.strictEqual(draft.aborted, 0);
  refusedWith(() => db.transaction("a", "readwrite"));
}
// An open that was asked for before is not let through to its upgrade then either.
{
  const { gate, factory, Tx } = page();
  gate.arm();
  const request = factory.open("x", 2);
  let upgraded = 0;
  request.addEventListener("upgradeneeded", () => { upgraded += 1; });
  gate.shutForNew();
  request.transaction = new Tx("versionchange");
  request.fire("upgradeneeded");
  assert.deepStrictEqual([request.transaction.aborted, upgraded], [1, 0]);
  assert.deepStrictEqual([gate.refused(), gate.reopen()], [true, false]);
}
// An upgrade that comes up after it shut is undone, and the caller's own is not run; one
// under way as it shuts is undone too.
{
  const { gate, factory, Tx } = page();
  gate.arm();
  const request = factory.open("x", 2);
  let upgraded = 0;
  request.addEventListener("upgradeneeded", () => { upgraded += 1; });
  gate.shut();
  assert.strictEqual(gate.refused(), false);
  request.transaction = new Tx("versionchange");
  request.fire("upgradeneeded");
  assert.deepStrictEqual([request.transaction.aborted, upgraded], [1, 0]);
  assert.strictEqual(gate.refused(), true);
}
{
  const { gate, factory, Tx } = page();
  gate.arm();
  const request = factory.open("x", 2);
  let upgraded = 0;
  request.addEventListener("upgradeneeded", () => { upgraded += 1; });
  request.transaction = new Tx("versionchange");
  request.fire("upgradeneeded");
  assert.deepStrictEqual([request.transaction.aborted, upgraded], [0, 1]);
  gate.shut();
  assert.strictEqual(request.transaction.aborted, 1);
  assert.deepStrictEqual([gate.refused(), gate.reopen()], [true, false]);
}
// An upgrade the browser gives no transaction for has nothing to follow or undo; the
// caller's own is not run behind a shut gate all the same.
for (const [shutBefore, runs] of [[false, 1], [true, 0]]) {
  const { gate, factory } = page();
  gate.arm();
  const request = factory.open("x", 2);
  let upgraded = 0;
  request.addEventListener("upgradeneeded", () => { upgraded += 1; });
  if (shutBefore) gate.shut();
  request.fire("upgradeneeded");
  gate.shut();
  assert.strictEqual(upgraded, runs);
  assert.strictEqual(gate.refused(), false);
}
// Shut for good before it was armed (the page was stopped before its start): armed, it is shut.
{
  const { gate, db, made } = page();
  gate.shutForGood();
  gate.arm();
  refusedWith(() => db.transaction("a", "readwrite"));
  assert.strictEqual(made.length, 0);
  assert.strictEqual(gate.reopen(), false);
}
// Shut for good: it opens no more, and what it refuses an ended page is of no account.
{
  const { gate, db } = page();
  gate.arm();
  const under = db.transaction("a", "readwrite");
  gate.shutForGood();
  assert.strictEqual(under.aborted, 1);
  refusedWith(() => db.transaction("a", "readwrite"));
  assert.strictEqual(gate.refused(), false);
  assert.strictEqual(gate.reopen(), false);
}
"""
        env = dict(os.environ, GATE_JS=post_build.load_db_gate(REPO_ROOT))
        res = subprocess.run([node, "-e", harness], capture_output=True, text=True, env=env, check=False)
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")

    def test_the_browser_is_asked_for_its_time_zone_once_and_others_get_its_own_answer(self) -> None:
        """web/time_zone.js in Node: who names nothing gets what was kept, for five minutes, and
        everybody else the browser's own object. A page whose `Intl` is locked starts all the same."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        harness = r"""
const assert = require("assert");
const vm = require("vm");

// A page of its own: `asked` counts what reaches the browser, `clock` is the page's.
function page(before = "") {
  const seen = { made: 0, options: 0 };
  const clock = { now: 0 };
  const ctx = vm.createContext({ seen, performance: { now: () => clock.now } });
  vm.runInContext(`{
    const own = Intl.DateTimeFormat;
    const { resolvedOptions } = own.prototype;
    own.prototype.resolvedOptions = function () { seen.options++; return resolvedOptions.call(this); };
    Intl.DateTimeFormat = new Proxy(own, {
      construct(...what) { seen.made++; return Reflect.construct(...what); },
    });
  }`, ctx);
  vm.runInContext(before, ctx);
  vm.runInContext(process.env.TIME_ZONE_JS, ctx);
  return { seen, clock, run: (code) => vm.runInContext(code, ctx) };
}
const ZONE = "new Intl.DateTimeFormat([], {}).resolvedOptions().timeZone";
process.env.TZ = "Europe/Berlin";

// As the app asks, and in the other ways to name nothing.
{
  const { seen, run } = page();
  for (let i = 0; i < 1000; i++) assert.strictEqual(run(ZONE), "Europe/Berlin");
  for (const names of ["", "[]", "undefined", "undefined, undefined", "undefined, {}"]) {
    assert.strictEqual(run(`new Intl.DateTimeFormat(${names}).resolvedOptions().timeZone`), "Europe/Berlin");
  }
  assert.deepStrictEqual(seen, { made: 1, options: 1 });
  // Whoever writes into the answer does not write into the next one's.
  run("new Intl.DateTimeFormat().resolvedOptions().timeZone = 'elsewhere'");
  assert.strictEqual(run(ZONE), "Europe/Berlin");
}

// Somebody who travels: a new answer after five minutes.
{
  const { seen, clock, run } = page();
  assert.strictEqual(run(ZONE), "Europe/Berlin");
  process.env.TZ = "Asia/Tokyo";
  clock.now = 299999;
  assert.strictEqual(run(ZONE), "Europe/Berlin");
  clock.now = 300000;
  assert.strictEqual(run(ZONE), "Asia/Tokyo");
  assert.strictEqual(seen.made, 2);
  process.env.TZ = "Europe/Berlin";
}

// Who names something gets an object of their own, with what they named.
{
  const { seen, run } = page();
  run(ZONE);
  const named = {
    "'de'": ["locale", "de"],
    "['ja'], {}": ["locale", "ja"],
    "[], { timeZone: 'Asia/Tokyo' }": ["timeZone", "Asia/Tokyo"],
    "undefined, Object.create({ timeZone: 'Asia/Tokyo' })": ["timeZone", "Asia/Tokyo"],
  };
  for (const [names, [key, value]] of Object.entries(named)) {
    const before = seen.made;
    assert.strictEqual(run(`new Intl.DateTimeFormat(${names}).resolvedOptions().${key}`), value, names);
    assert.strictEqual(run(`new Intl.DateTimeFormat(${names}) === new Intl.DateTimeFormat(${names})`), false, names);
    assert.strictEqual(seen.made, before + 3, names);
  }
  assert.throws(() => run("new Intl.DateTimeFormat([], null)"), { name: "TypeError" });
  assert.throws(() => run("new Intl.DateTimeFormat('no locale')"), { name: "RangeError" });
}

// It is still what it was: the class, its static function, a class that extends it, a plain call.
{
  const { run } = page();
  assert.ok(run("new Intl.DateTimeFormat() instanceof Intl.DateTimeFormat"));
  assert.ok(run("new Intl.DateTimeFormat('de') instanceof Intl.DateTimeFormat"));
  assert.ok(run("typeof new Intl.DateTimeFormat().format(new Date(0)) === 'string'"));
  assert.strictEqual(run("Intl.DateTimeFormat.supportedLocalesOf(['de', 'xx']).join()"), "de");
  assert.ok(run(`{
    class Mine extends Intl.DateTimeFormat { mine() { return true; } }
    const [one, other] = [new Mine(), new Mine()];
    one !== other && one.mine() && one instanceof Intl.DateTimeFormat;
  }`));
  assert.ok(run("Intl.DateTimeFormat() !== Intl.DateTimeFormat()"));
}

// Locked by an extension of the browser's: left as it is, and nothing is thrown.
{
  const { seen, run } = page(
    "Object.defineProperty(Intl, 'DateTimeFormat', { value: Intl.DateTimeFormat, writable: false, configurable: false })");
  assert.strictEqual(run(ZONE), "Europe/Berlin");
  assert.strictEqual(run(ZONE), "Europe/Berlin");
  assert.strictEqual(seen.made, 2);
}
"""
        # A module is strict, so it is run as one here: what would be thrown there is thrown here.
        script = '"use strict";\n' + post_build.load_page_script(post_build.TIME_ZONE, REPO_ROOT)
        res = subprocess.run(
            [node, "-e", harness],
            capture_output=True,
            text=True,
            env=dict(os.environ, TIME_ZONE_JS=script),
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")
        # In the page it is there before the app is loaded.
        wrapped = post_build.wrap_loader("await init();\n")
        self.assertLess(wrapped.index('"DateTimeFormat"'), wrapped.index("await init();"))

    def test_the_loader_starts_nothing_after_a_logout_in_another_tab(self) -> None:
        """The start a stopped page's own reload leads to: the overlay's words, no app."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        shell = (Path(post_build.__file__).resolve().parents[1] / "src/shell.rs").read_text(encoding="utf-8")
        self.assertIn(f'const OPEN_ROOM_KEY: &str = "{post_build.OPEN_ROOM_STORAGE_KEY}";', shell)
        self.assertIn(f'const LOAD_AGAIN_KEY: &str = "{post_build.LOAD_AGAIN_STORAGE_KEY}";', shell)
        tab_lock = (Path(post_build.__file__).resolve().parents[1] / "src/tab_lock.rs").read_text(encoding="utf-8")
        self.assertIn(f'const PEER_STORAGE_OWNER: &str = "{post_build.PEER_OWNER_STORAGE_KEY}";', tab_lock)
        wrapped = post_build.wrap_loader("globalThis.__started += 1;\n")
        harness = r"""
const assert = require("assert");
const vm = require("vm");

async function start(mark) {
  const els = new Map();
  const byId = (id) => {
    if (!els.has(id)) {
      els.set(id, { id, hidden: true, textContent: "", value: "", setAttribute() {}, getAttribute() { return null; },
        removeAttribute() {}, addEventListener() {}, focus() {}, blur() {} });
    }
    return els.get(id);
  };
  const storage = (entries) => {
    const map = new Map(entries);
    return { map, getItem: (k) => map.get(k) ?? null, setItem: (k, v) => map.set(k, String(v)), removeItem: (k) => map.delete(k) };
  };
  const sessionStorage = storage(mark ? [["mr.logged_out_elsewhere", "1"]] : []);
  const ctx = {
    __started: 0,
    window: { addEventListener() {} },
    document: { getElementById: byId, querySelector: () => null, querySelectorAll: () => [] },
    localStorage: storage([]),
    sessionStorage,
    console: { log() {} },
    location: { href: "https://example.invalid/app/", search: "" },
    navigator: {},
    WebAssembly,
  };
  vm.runInNewContext(process.env.WRAPPED_JS, ctx);
  await new Promise((r) => setImmediate(r));
  return { started: ctx.__started, overlay: !byId("overlay").hidden, marks: sessionStorage.map.size };
}

(async () => {
  assert.deepStrictEqual(await start(false), { started: 1, overlay: false, marks: 0 });
  assert.deepStrictEqual(await start(true), { started: 0, overlay: true, marks: 0 });
})().catch((e) => { console.error(e); process.exit(1); });
"""
        res = subprocess.run(
            [node, "-e", harness],
            capture_output=True,
            text=True,
            env=dict(os.environ, WRAPPED_JS=wrapped),
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")

    def test_wrap_loader_catch_unhides_reload_link_and_records_module_load_failed(self) -> None:
        """A7-9: startup loader catch sets #overlay-link href, unhides it, and calls recordTrap."""
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")

        raw_trunk_loader = (
            "throw globalThis.__TEST_LOAD_ERR;\n"
            'dispatchEvent(new CustomEvent("TrunkApplicationStarted", {detail: {}}));\n'
        )
        wrapped = post_build.wrap_loader(raw_trunk_loader)

        harness = r"""
const assert = require("assert");
const vm = require("vm");

async function runLoaderCatch(err) {
  const els = new Map();
  const makeEl = (id, hidden) => {
    const attrs = new Map();
    const el = {
      id,
      hidden,
      textContent: "",
      value: "",
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      addEventListener() {},
      focus() {},
      blur() {},
    };
    els.set(id, el);
    return el;
  };
  for (const id of [
    "bar", "bar-update", "bar-update-text", "bar-reload",
    "field", "field-line", "field-secret", "video-overlay", "video-player",
    "overlay", "overlay-text", "overlay-note", "overlay-hint",
    "overlay-actions", "overlay-copy", "overlay-clear", "overlay-reset-cache",
    "overlay-link", "overlay-button",
  ]) {
    makeEl(id, id !== "overlay-text");
  }
  const storage = new Map();
  const ctx = {
    __TEST_LOAD_ERR: err,
    window: { addEventListener() {} },
    document: {
      getElementById: (id) => els.get(id) || null,
      querySelector: () => ({ getAttribute: () => "1.7.0+717c556" }),
      querySelectorAll: () => [],
    },
    localStorage: {
      getItem: (k) => storage.get(k) ?? null,
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    console: { log() {} },
    location: { href: "https://example.invalid/app/#room" },
    navigator: {},
    WebAssembly,
  };
  vm.runInNewContext(process.env.WRAPPED_JS, ctx);
  await new Promise((r) => setImmediate(r));
  return { els, storage };
}

(async () => {
  // Generic load error: module-load-failed note + unhidden Reload link pointing to href sans #frag,
  // and #overlay-reset-cache stays hidden (L5).
  const generic = await runLoaderCatch(new Error("CANARY_NETWORK_URL https://secret.example/x"));
  assert.strictEqual(generic.els.get("overlay").hidden, false);
  assert.strictEqual(generic.els.get("overlay-link").hidden, false);
  assert.strictEqual(generic.els.get("overlay-reset-cache").hidden, true);
  assert.strictEqual(generic.els.get("overlay-link").textContent, "Reload");
  assert.strictEqual(generic.els.get("overlay-link").getAttribute("href"), "https://example.invalid/app/");
  assert.strictEqual(
    generic.els.get("overlay-text").textContent,
    "matrix-rat could not start. Reload the page to try again.",
  );
  const note = generic.storage.get("mr.crash_note") || "";
  assert.ok(note.includes("where: module-load-failed\n"), note);
  assert.ok(!note.includes("CANARY_NETWORK_URL"));

  // CompileError (old browser without SIMD): old-browser message + unhidden Reload link,
  // and #overlay-reset-cache stays hidden (L5).
  const old = await runLoaderCatch(new WebAssembly.CompileError("CANARY_SIMD_ERR"));
  assert.strictEqual(old.els.get("overlay").hidden, false);
  assert.strictEqual(old.els.get("overlay-link").hidden, false);
  assert.strictEqual(old.els.get("overlay-reset-cache").hidden, true);
  assert.strictEqual(old.els.get("overlay-link").getAttribute("href"), "https://example.invalid/app/");
  assert.ok(old.els.get("overlay-text").textContent.includes("Safari 16.4"));
})().catch((e) => { console.error(e); process.exit(1); });
"""
        env = dict(os.environ, WRAPPED_JS=wrapped)
        res = subprocess.run(
            [node, "-e", harness],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")

    def test_real_index_html_has_csp_clean_hidden_crash_note_overlay_elements_and_exact_hints(self) -> None:
        html = (REPO_ROOT / "web" / "index.html").read_text(encoding="utf-8")
        inspector = check_dist.IndexInspector()
        inspector.feed(html)
        inspector.close()
        self.assertEqual(inspector.inline_handlers, [])
        self.assertEqual(inspector.inline_style_attrs, [])
        self.assertEqual(inspector.style_tags, 0)

        by_id = {
            attrs.get("id"): (tag, attrs)
            for tag, attrs in inspector.events
            if attrs.get("id")
        }
        # Finding #21: #overlay announces crashes with role="alert".
        self.assertEqual(by_id["overlay"][0], "div")
        self.assertEqual(by_id["overlay"][1].get("role"), "alert")
        self.assertIn("hidden", by_id["overlay"][1])
        self.assertEqual(by_id["overlay-note"][0], "pre")
        self.assertIn("hidden", by_id["overlay-note"][1])
        self.assertEqual(by_id["overlay-hint"][0], "p")
        self.assertIn("hidden", by_id["overlay-hint"][1])
        self.assertEqual(by_id["overlay-actions"][0], "div")
        self.assertIn("hidden", by_id["overlay-actions"][1])
        self.assertEqual(by_id["overlay-copy"][0], "button")
        self.assertEqual(by_id["overlay-copy"][1].get("type"), "button")
        self.assertEqual(by_id["overlay-clear"][0], "button")
        self.assertEqual(by_id["overlay-clear"][1].get("type"), "button")
        self.assertEqual(by_id["overlay-secondary"][0], "button")
        self.assertEqual(by_id["overlay-secondary"][1].get("type"), "button")
        self.assertIn("hidden", by_id["overlay-secondary"][1])
        self.assertEqual(by_id["overlay-reset-cache"][0], "button")
        self.assertEqual(by_id["overlay-reset-cache"][1].get("type"), "button")
        self.assertIn("hidden", by_id["overlay-reset-cache"][1])
        self.assertIn("Reload &amp; reset message cache", html)
        # The unsent draft's button, and what a refused copy shows, hidden at first.
        self.assertEqual(by_id["overlay-draft"][0], "button")
        self.assertEqual(by_id["overlay-draft"][1].get("type"), "button")
        self.assertIn("hidden", by_id["overlay-draft"][1])
        self.assertEqual(by_id["overlay-draft-status"][0], "p")
        self.assertIn("hidden", by_id["overlay-draft-status"][1])
        self.assertEqual(by_id["overlay-draft-text"][0], "textarea")
        self.assertIn("hidden", by_id["overlay-draft-text"][1])
        self.assertIn("readonly", by_id["overlay-draft-text"][1])
        self.assertIn(f'type="button" hidden>{post_build.DRAFT_COPY_LABEL}</button>', html)
        # Hidden, the button takes no room: no paragraph of its own around it.
        self.assertNotRegex(html, r'<p>\s*<button id="overlay-draft"')
        # On a phone: a finger-sized button, and a field iOS Safari does not zoom into.
        css = (REPO_ROOT / "web" / "style.css").read_text(encoding="utf-8")
        coarse = re.findall(r"@media \(pointer: coarse\) \{(.*?)\n\}", css, re.S)
        self.assertTrue(
            any("#overlay-draft" in block and "min-height: 44px" in block for block in coarse),
            coarse,
        )
        draft_text = re.search(r"\n#overlay-draft-text \{(.*?)\}", css, re.S)
        self.assertIsNotNone(draft_text)
        self.assertIn("font-size: var(--mr-field-font-size, 16px);", draft_text.group(1))
        self.assertRegex(css, r"\n#overlay-draft-status \{[^}]*font-size: 13px;")
        unsent_rs = (REPO_ROOT / "web" / "src" / "unsent.rs").read_text(encoding="utf-8")
        self.assertIn(f'const LABEL: &str = "{post_build.DRAFT_COPY_LABEL}";', unsent_rs)

        # Finding #22: exact single-source-of-truth match across index.html, crash.rs, and post_build.py.
        hint_match = re.search(r'<p id="overlay-hint"[^>]*>([^<]+)</p>', html)
        self.assertIsNotNone(hint_match, "missing <p id='overlay-hint'> in web/index.html")
        html_hint = hint_match.group(1)

        crash_rs = (REPO_ROOT / "engine" / "src" / "crash.rs").read_text(encoding="utf-8")
        def rust_const_str(name: str) -> str:
            m = re.search(rf'pub const {name}: &str = "((?:[^"\\]|\\.)*)"\s*;', crash_rs, re.S)
            self.assertIsNotNone(m, f"missing Rust const {name} in engine/src/crash.rs")
            # Evaluate Rust line-continuation `\` + newline + leading spaces.
            return re.sub(r"\\\n[ \t]*", "", m.group(1))

        rust_browser_hint = rust_const_str("BROWSER_HINT")
        rust_unsaved_hint = rust_const_str("BROWSER_UNSAVED_HINT")

        self.assertEqual(html_hint, rust_browser_hint)
        self.assertEqual(post_build.CRASH_NOTE_SAVED_HINT, rust_browser_hint)
        self.assertEqual(post_build.CRASH_NOTE_UNSAVED_HINT, rust_unsaved_hint)

    def test_check_dist_requires_simd128_in_wasm_target_features(self) -> None:
        cases = [
            ("missing_section", make_wasm(features=()), False),
            ("only_mutable_globals", make_wasm(features=(("+", "mutable-globals"),)), False),
            ("disallowed_simd128", make_wasm(features=(("-", "simd128"),)), False),
            ("enabled_simd128", make_wasm(features=(("+", "mutable-globals"), ("+", "simd128"))), True),
        ]
        for label, wasm_bytes, expect_ok in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as td:
                root = Path(td) / "repo"
                stage = Path(td) / "dist"
                make_fake_repo(root)
                make_staged_site(stage)
                wasm_file = stage / "matrix-rat-web-12345678_bg.wasm"
                wasm_file.write_bytes(wasm_bytes)
                html_file = stage / "index.html"
                html_file.write_text(
                    html_file.read_text(encoding="utf-8").replace(
                        post_build.sri(VALID_WASM), post_build.sri(wasm_bytes)
                    ),
                    encoding="utf-8",
                )
                post_build.run_post_build(
                    stage,
                    root,
                    fake_build_env(root),
                )
                check_dist.write_sums(stage)
                ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
                self.assertEqual(ok, expect_ok, msg="\n".join(errors))
                if not expect_ok:
                    self.assertTrue(
                        any("missing simd128" in e for e in errors),
                        msg="\n".join(errors),
                    )

    def test_check_dist_enforces_low_memory_unused_invariants(self) -> None:
        cases = [
            ("default_1mib", make_wasm(), True, ""),
            ("exact_1024_boundary", make_wasm(stack_pointer=1024, data_offsets=(1024, 2048)), True, ""),
            ("stack_below_1024", make_wasm(stack_pointer=1023), False, "stack pointer starts in low memory"),
            ("stack_zero", make_wasm(stack_pointer=0), False, "stack pointer starts in low memory"),
            ("data_below_1024", make_wasm(data_offsets=(2048, 1023)), False, "active data segment starts in low memory"),
            ("missing_globals", make_wasm(stack_pointer=None), False, "missing wasm global section"),
            ("missing_data", make_wasm(data_offsets=None), False, "missing active wasm data segment"),
            ("empty_data", make_wasm(data_offsets=()), False, "missing active wasm data segment"),
            ("imported_global", make_wasm(imported_global=True), False, "imported global shifts stack pointer"),
        ]
        for label, wasm_bytes, expect_ok, expected_err in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as td:
                root = Path(td) / "repo"
                stage = Path(td) / "dist"
                make_fake_repo(root)
                make_staged_site(stage)
                wasm_file = stage / "matrix-rat-web-12345678_bg.wasm"
                wasm_file.write_bytes(wasm_bytes)
                html_file = stage / "index.html"
                html_file.write_text(
                    html_file.read_text(encoding="utf-8").replace(
                        post_build.sri(VALID_WASM), post_build.sri(wasm_bytes)
                    ),
                    encoding="utf-8",
                )
                post_build.run_post_build(stage, root, fake_build_env(root))
                check_dist.write_sums(stage)
                ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
                self.assertEqual(ok, expect_ok, msg="\n".join(errors))
                if not expect_ok:
                    self.assertTrue(
                        any(expected_err in e for e in errors),
                        msg=f"expected {expected_err!r} in {errors}",
                    )

    def test_lazy_syntaxes_excluded_from_sw_files_and_verified_on_demand(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            post_build.run_post_build(stage, root, fake_build_env(root))
            check_dist.write_sums(stage)
            packs = list(stage.glob("syntaxes-*.packdump"))
            self.assertEqual(len(packs), 1)
            pack_name = packs[0].name

            # Must be excluded from sw.js install FILES and present in ON_DEMAND with exact SRI.
            sw_text = (stage / "sw.js").read_text(encoding="utf-8")
            files_list = json.loads(check_dist.SW_FILES_RE.search(sw_text).group(1))
            on_demand_list = json.loads(check_dist.SW_ON_DEMAND_RE.search(sw_text).group(1))
            self.assertNotIn(f"./{pack_name}", [p for p, _ in files_list])
            self.assertEqual(on_demand_list, [[f"./{pack_name}", post_build.sri(FAKE_SYNTAXES)]])

            # Tampering with the packdump breaks both index.html meta SRI and sw.js ON_DEMAND SRI.
            packs[0].write_bytes(FAKE_SYNTAXES + b"x")
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("syntaxes meta SRI mismatch", joined)
            self.assertIn("sw.js ON_DEMAND SRI mismatch", joined)

    def test_resolve_syntaxes_packdump_finds_the_vendored_grammars(self) -> None:
        data = post_build.resolve_syntaxes_packdump(REPO_ROOT, {})
        self.assertGreater(len(data), 200_000)

    def test_encode_worker_staged_precached_and_checked(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            post_build.run_post_build(stage, root, fake_build_env(root))
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertTrue(ok, msg="\n".join(errors))

            workers = list(stage.glob("encode-worker-*.js"))
            self.assertEqual(len(workers), 1)
            worker_name = workers[0].name
            self.assertEqual(
                workers[0].read_bytes(), (REPO_ROOT / "web" / "encode_worker.js").read_bytes()
            )
            html_path = stage / "index.html"
            html = html_path.read_text(encoding="utf-8")
            self.assertIn(f'<meta name="encode-worker" content="{worker_name}" />', html)

            sw_text = (stage / "sw.js").read_text(encoding="utf-8")
            files_list = json.loads(check_dist.SW_FILES_RE.search(sw_text).group(1))
            on_demand_list = json.loads(check_dist.SW_ON_DEMAND_RE.search(sw_text).group(1))
            self.assertIn(f"./{worker_name}", [p for p, _ in files_list])
            self.assertNotIn(f"./{worker_name}", [p for p, _ in on_demand_list])

            # Mismatched meta fails check_dist.
            html_path.write_text(
                html.replace(worker_name, "encode-worker-0000000000000000.js"), encoding="utf-8"
            )
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("does not match dist worker script", "\n".join(errors))

            # Malformed meta fails check_dist.
            html_path.write_text(
                html.replace(worker_name, "../encode_worker.js"), encoding="utf-8"
            )
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("unexpected encode-worker meta file name", "\n".join(errors))

            # Debug symbol inside worker script fails release hygiene check.
            html_path.write_text(html, encoding="utf-8")
            workers[0].write_bytes(workers[0].read_bytes() + b"\n// smoke_download\n")
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn(f"smoke_download found in {worker_name}", "\n".join(errors))

    def test_encode_worker_script_behavior_and_cleanup(self) -> None:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        worker_src = (REPO_ROOT / "web" / "encode_worker.js").read_text(encoding="utf-8")
        harness = r"""
const assert = require("assert");
const vm = require("vm");

const makeBitmap = (w = 800, h = 600) => {
  const b = { width: w, height: h, closed: 0, close() { this.closed++; } };
  return b;
};

const runWorker = async (opts, payload) => {
  const posted = [];
  let created = [];
  const ctx = {
    self: {
      onmessage: null,
      postMessage(msg, transfer) { posted.push({ msg, transfer }); },
    },
  };
  if (opts.hasOffscreen !== false) {
    function FakeOffscreen(w, h) {
      this.width = w;
      this.height = h;
      this.opts = null;
      created.push(this);
    }
    if (opts.hasConvert !== false) {
      FakeOffscreen.prototype.convertToBlob = async function (encodeOpts) {
        this.opts = encodeOpts;
        if (opts.convert) return opts.convert(encodeOpts);
        return {
          size: 4,
          type: encodeOpts.type,
          arrayBuffer: async () => new Uint8Array([1, 2, 3, 4]).buffer,
        };
      };
    }
    FakeOffscreen.prototype.getContext = function () {
      if (opts.noCtx) return null;
      return {
        drawImage() {
          if (opts.throwDraw) throw new Error("draw failed");
        },
      };
    };
    ctx.OffscreenCanvas = FakeOffscreen;
  }
  vm.runInNewContext(process.env.WORKER_JS, ctx);
  await ctx.self.onmessage({ data: payload });
  return { posted, created };
};

(async () => {
  // 1. JPEG success passes quality, closes bitmap, zeroes canvas, transfers ArrayBuffer.
  let bmp = makeBitmap(640, 480);
  let res = await runWorker({}, { id: 7, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
  assert.strictEqual(res.posted.length, 1);
  assert.strictEqual(res.posted[0].msg.id, 7);
  assert.strictEqual(res.posted[0].msg.status, "ok");
  assert.strictEqual(res.posted[0].transfer.length, 1);
  assert.strictEqual(res.posted[0].transfer[0], res.posted[0].msg.buf);
  assert.strictEqual(res.created[0].opts.quality, 0.8);
  assert.strictEqual(bmp.closed, 1);
  assert.strictEqual(res.created[0].width, 0);
  assert.strictEqual(res.created[0].height, 0);

  // 2. PNG omits quality.
  bmp = makeBitmap(96, 96);
  res = await runWorker({}, { id: 8, bitmap: bmp, mime: "image/png", quality: 0.9, maxBytes: 100 });
  assert.strictEqual(res.posted[0].msg.status, "ok");
  assert.strictEqual("quality" in res.created[0].opts, false);
  assert.strictEqual(bmp.closed, 1);

  // 3. Oversized blob skips arrayBuffer() and posts oversized.
  let abCalled = false;
  bmp = makeBitmap();
  res = await runWorker({
    convert: async (o) => ({ size: 101, type: o.type, arrayBuffer: async () => { abCalled = true; return new ArrayBuffer(101); } }),
  }, { id: 9, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
  assert.strictEqual(res.posted[0].msg.status, "oversized");
  assert.strictEqual(abCalled, false);
  assert.strictEqual(bmp.closed, 1);
  assert.strictEqual(res.created[0].width, 0);

  // 4. MIME mismatch posts error.
  bmp = makeBitmap();
  res = await runWorker({
    convert: async () => ({ size: 4, type: "image/png", arrayBuffer: async () => new Uint8Array([1, 2, 3, 4]).buffer }),
  }, { id: 10, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
  assert.strictEqual(res.posted[0].msg.status, "error");
  assert.strictEqual(bmp.closed, 1);

  // 5. Missing OffscreenCanvas / convertToBlob / 2d ctx posts unsupported and closes bitmap.
  for (const cfg of [{ hasOffscreen: false }, { hasConvert: false }, { noCtx: true }]) {
    bmp = makeBitmap();
    res = await runWorker(cfg, { id: 11, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
    assert.strictEqual(res.posted[0].msg.status, "unsupported");
    assert.strictEqual(bmp.closed, 1);
    if (res.created[0]) {
      assert.strictEqual(res.created[0].width, 0);
      assert.strictEqual(res.created[0].height, 0);
    }
  }

  // 6. Invalid dimensions, draw exception, and convert exception close bitmap & zero canvas.
  bmp = makeBitmap(0, 100);
  res = await runWorker({}, { id: 12, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
  assert.strictEqual(res.posted[0].msg.status, "error");
  assert.strictEqual(bmp.closed, 1);

  bmp = makeBitmap();
  res = await runWorker({ throwDraw: true }, { id: 13, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
  assert.strictEqual(res.posted[0].msg.status, "error");
  assert.strictEqual(bmp.closed, 1);
  assert.strictEqual(res.created[0].width, 0);

  bmp = makeBitmap();
  res = await runWorker({ convert: async () => { throw new Error("boom"); } }, { id: 14, bitmap: bmp, mime: "image/jpeg", quality: 0.8, maxBytes: 100 });
  assert.strictEqual(res.posted[0].msg.status, "error");
  assert.strictEqual(bmp.closed, 1);
  assert.strictEqual(res.created[0].width, 0);
})().catch((err) => { console.error(err); process.exit(1); });
"""
        res = subprocess.run(
            [node, "-e", harness],
            capture_output=True,
            text=True,
            env=dict(os.environ, WORKER_JS=worker_src),
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")


class NotificationTextTests(unittest.TestCase):
    """What the page (web/src/notify.rs) and the service worker (web/sw.js) take out of a
    notification's names and text."""

    # What Rust's `char::is_control` answers yes to.
    CONTROL = {*range(0x20), *range(0x7F, 0xA0)}

    def _of_the_page(self) -> set[int]:
        source = (REPO_ROOT / "web/src/notify.rs").read_text(encoding="utf-8")
        body = re.search(r"\nfn is_unsafe_char\(c: char\) -> bool \{\n(.*?)\n\}\n", source, re.S)
        self.assertIsNotNone(body)
        one = r"'\\u\{([0-9a-f]+)\}'"
        listed = rf"{one}(?:\.\.={one})?"
        found = set(self.CONTROL)
        for first, last in re.findall(listed, body.group(1)):
            found.update(range(int(first, 16), int(last or first, 16) + 1))
        # Nothing else is asked there, so nothing is missed here.
        rest = re.sub(r"[\s|]+", "", re.sub(listed, "", body.group(1)))
        self.assertEqual(rest, "c.is_control()matches!(c,)")
        return found

    def _of_the_worker(self) -> set[int]:
        source = (REPO_ROOT / "web/sw.js").read_text(encoding="utf-8")
        body = re.search(r"\nconst UNSAFE = /\[(.*?)\]/g;\n", source)
        self.assertIsNotNone(body)
        one = r"\\u([0-9a-f]{4})"
        listed = rf"{one}(?:-{one})?"
        found = set()
        for first, last in re.findall(listed, body.group(1)):
            found.update(range(int(first, 16), int(last or first, 16) + 1))
        self.assertEqual(re.sub(listed, "", body.group(1)), "")
        return found

    def test_the_page_and_the_worker_take_the_same_characters_out(self) -> None:
        page, worker = self._of_the_page(), self._of_the_worker()
        only = lambda chars: [f"U+{char:04X}" for char in sorted(chars)]
        self.assertEqual(only(page - worker), [], "only web/src/notify.rs takes these out")
        self.assertEqual(only(worker - page), [], "only web/sw.js takes these out")
        # The joiners stay: emoji and Persian, Arabic or Indic names need them.
        self.assertFalse(page & {0x200C, 0x200D})


class KeptPageTests(unittest.TestCase):
    """The page the service worker keeps: without its preload of the wasm (web/sw.js)."""

    PUBLIC_URL = "/matrix-rat/"

    def _stage(self, td: Path, change=lambda html: html) -> tuple[Path, Path]:
        """A staged site with the real sw.js as the template; `change` edits its page."""
        root = td / "repo"
        stage = td / "dist"
        make_fake_repo(root)
        shutil.copy2(REPO_ROOT / "web" / "sw.js", root / "web" / "sw.js")
        make_staged_site(stage, public_url=self.PUBLIC_URL)
        page = stage / "index.html"
        page.write_text(change(page.read_text(encoding="utf-8")), encoding="utf-8")
        return root, stage

    def _tag(self, stage: Path) -> str:
        (tag,) = [
            line.strip()
            for line in (stage / "index.html").read_text(encoding="utf-8").splitlines()
            if 'as="fetch"' in line
        ]
        return tag

    def test_the_page_s_preload_of_the_wasm_is_written_into_the_worker_as_it_stands(self) -> None:
        # As trunk 0.21 writes it too: its attributes in another order, on one line with the
        # modulepreload, and not closed by "/>".
        def as_trunk(html: str) -> str:
            (line,) = [line for line in html.splitlines() if 'as="fetch"' in line]
            sri = re.search(r'integrity="([^"]+)"', line).group(1)
            return html.replace(
                line,
                f'<link rel="modulepreload" href="{self.PUBLIC_URL}matrix-rat-web-12345678.js" crossorigin="anonymous">'
                f'<link rel="preload" href="{self.PUBLIC_URL}matrix-rat-web-12345678_bg.wasm" crossorigin="anonymous" '
                f'integrity="{sri}" as="fetch" type="application/wasm"></head>',
            )

        for change in (lambda html: html, as_trunk):
            with tempfile.TemporaryDirectory() as td:
                root, stage = self._stage(Path(td), change)
                post_build.run_post_build(stage, root, fake_build_env(root))
                check_dist.write_sums(stage)
                sw_text = (stage / "sw.js").read_text(encoding="utf-8")
                tag = json.loads(check_dist.SW_WASM_PRELOAD_RE.search(sw_text).group(1))
                self.assertTrue(tag.startswith('<link rel="preload" href="/matrix-rat/matrix-rat-web-12345678_bg.wasm"'))
                self.assertTrue(tag.endswith(">"))
                self.assertEqual(tag.count("<"), 1)
                # The page as it is served still has it: a first visit does not change.
                html = (stage / "index.html").read_text(encoding="utf-8")
                self.assertEqual(html.count(tag), 1)
                ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
                self.assertTrue(ok, msg="\n".join(errors))

    def test_a_page_without_one_preload_of_the_wasm_fails_the_build(self) -> None:
        def drop(html: str) -> str:
            return "\n".join(line for line in html.splitlines() if 'as="fetch"' not in line)

        def twice(html: str) -> str:
            (line,) = [line for line in html.splitlines() if 'as="fetch"' in line]
            return html.replace(line, f"{line}\n{line}")

        def another(html: str) -> str:
            return html.replace("</head>", '<link rel="preload" href="other.bin" as="fetch" /></head>')

        def not_the_wasm(html: str) -> str:
            return html.replace("_bg.wasm", ".bin")

        for change in (drop, twice, another, not_the_wasm):
            with self.subTest(change.__name__), tempfile.TemporaryDirectory() as td:
                root, stage = self._stage(Path(td), change)
                with self.assertRaises(post_build.PostBuildError) as ctx:
                    post_build.run_post_build(stage, root, fake_build_env(root))
                self.assertIn("one preload of the wasm", str(ctx.exception))
                self.assertFalse((stage / "sw.js").exists())

    def test_check_dist_finds_a_worker_whose_tag_is_not_the_page_s_preload(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root, stage = self._stage(Path(td))
            post_build.run_post_build(stage, root, fake_build_env(root))
            sw_path = stage / "sw.js"
            built = sw_path.read_text(encoding="utf-8")
            tag = self._tag(stage)
            literal = json.dumps(tag)
            self.assertEqual(built.count(literal), 1)
            font = '<link rel="preload" href="fonts/DejaVuSansMono.woff2" as="font" type="font/woff2" crossorigin />'
            self.assertIn(font, (stage / "index.html").read_text(encoding="utf-8"))
            cases = (
                # Another build's: no browser could install this worker.
                (json.dumps(tag.replace("12345678", "87654321")), "is in index.html 0 times"),
                # In the page once, but not the wasm's.
                (json.dumps(font), "is not one preload of the wasm"),
                # More than the one tag.
                (json.dumps(f"{font}\n    {tag}"), "is not one preload of the wasm"),
                # The tag with what stands around it in the page: the worker would take that
                # out as well.
                (json.dumps(f"{tag}</head>"), "is not one preload of the wasm"),
                (json.dumps(f"<!-- x -->{tag}"), "is not one preload of the wasm"),
                (json.dumps(f"{tag}\n"), "is not one preload of the wasm"),
                ('""', "is not one preload of the wasm"),
                ('/* wasm_preload */ ""', "unfilled post_build placeholders"),
                ("null", "is missing const WASM_PRELOAD"),
            )
            for value, error in cases:
                with self.subTest(error=error, value=value[:30]):
                    sw_path.write_text(built.replace(literal, value), encoding="utf-8")
                    check_dist.write_sums(stage)
                    ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
                    self.assertFalse(ok)
                    self.assertIn(error, "\n".join(errors))
            # A page that has the tag twice.
            sw_path.write_text(built, encoding="utf-8")
            page = stage / "index.html"
            page.write_text(page.read_text(encoding="utf-8").replace(tag, tag + tag), encoding="utf-8")
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("is in index.html 2 times", "\n".join(errors))
            # A page that preloads something else for a fetch, too.
            other = '<link rel="preload" href="other.bin" as="fetch" />'
            page.write_text(page.read_text(encoding="utf-8").replace(tag + tag, tag + other), encoding="utf-8")
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            self.assertIn("index.html has 2 preloads for fetch", "\n".join(errors))

    def test_the_worker_keeps_the_page_without_the_tag_and_with_its_headers(self) -> None:
        node = shutil.which("node")
        self.assertIsNotNone(node, "node must be on PATH")
        with tempfile.TemporaryDirectory() as td:
            root, stage = self._stage(Path(td))
            post_build.run_post_build(stage, root, fake_build_env(root))
            harness = r"""
const assert = require("assert");
const fs = require("fs");
const vm = require("vm");
const { worker, page, tag } = JSON.parse(fs.readFileSync(0, "utf8"));
const SCOPE = "https://example.org/matrix-rat/";
const PAGE = SCOPE + "index.html";
// As the live host sends the page, and what other hosts say of a file's bytes or have the
// browser load beside it.
const SECURITY = {
  "content-type": "text/html; charset=utf-8",
  "cache-control": "no-cache",
  "content-security-policy": "default-src 'none'; frame-ancestors 'none'",
  "referrer-policy": "no-referrer",
  "x-content-type-options": "nosniff",
  "x-robots-tag": "noindex",
};
const BYTES = {
  "content-encoding": "br",
  "content-length": "3441",
  "etag": '"abc"',
  "last-modified": "Fri, 25 Dec 2026 01:21:00 GMT",
  "accept-ranges": "bytes",
  "content-range": "bytes 0-3440/3441",
  "content-digest": "sha-256=:YWJj:",
  "repr-digest": "sha-256=:YWJj:",
  "digest": "sha-256=YWJj",
  "content-md5": "YWJj",
  "link": "</matrix-rat/matrix-rat-web-12345678_bg.wasm>; rel=preload; as=fetch",
};
// The worker with a cache and a network of its own, installed with `text` as the page: the
// caches it made, what the network gave, and the error the install ended with.
const install = async (text) => {
  const caches = new Map();
  const asked = new Map();
  const handlers = {};
  const context = {
    URL, Headers, Response, Map, Set, Promise,
    self: {
      registration: { scope: SCOPE },
      location: { origin: "https://example.org" },
      addEventListener: (name, handler) => { handlers[name] = handler; },
    },
    fetch: async (url) => {
      const response = new Response(url === PAGE ? text : `file ${url}`, {
        headers: url === PAGE ? { ...SECURITY, ...BYTES } : { "content-encoding": "br" },
      });
      asked.set(url, response);
      return response;
    },
    caches: {
      open: async (name) => {
        if (!caches.has(name)) caches.set(name, new Map());
        return { put: async (url, response) => { caches.get(name).set(url, response); } };
      },
      delete: async (name) => caches.delete(name),
    },
  };
  vm.runInNewContext(worker, context);
  let done = null;
  handlers.install({ waitUntil: (promise) => { done = promise; } });
  const error = await done.then(() => null, (e) => e);
  return { caches: [...caches.values()], asked, error };
};
(async () => {
  assert.strictEqual(page.split(tag).length, 2);
  const { caches, asked, error } = await install(page);
  assert.strictEqual(error, null);
  assert.strictEqual(caches.length, 1);
  const [kept] = caches;
  const own = kept.get(PAGE);
  assert.strictEqual(own.status, 200);
  assert.strictEqual(await own.text(), page.replace(tag, ""));
  assert.deepStrictEqual(Object.fromEntries(own.headers), SECURITY);
  // Every other file is kept as it came.
  assert.ok(kept.size > 5);
  for (const [url, response] of kept) if (url !== PAGE) assert.strictEqual(response, asked.get(url));
  // A page without the tag, or with two, is not as built: nothing is installed.
  for (const text of [page.replace(tag, ""), page.replace(tag, tag + tag)]) {
    const refused = await install(text);
    assert.strictEqual(refused.error?.message, "the page is not as built");
    assert.strictEqual(refused.caches.length, 0);
  }
})().catch((err) => { console.error(err); process.exit(1); });
"""
            res = subprocess.run(
                [node, "-e", harness],
                input=json.dumps(
                    {
                        "worker": (stage / "sw.js").read_text(encoding="utf-8"),
                        "page": (stage / "index.html").read_text(encoding="utf-8"),
                        "tag": self._tag(stage),
                    }
                ),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, msg=f"stdout={res.stdout}\nstderr={res.stderr}")


if __name__ == "__main__":
    unittest.main()
