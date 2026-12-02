#!/usr/bin/env python3
"""Unit tests for web/tools/{check_versions,post_build,check_dist}.py and maskable icon."""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time
import unicodedata
import unittest
import zlib
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_dist
import check_live_version
import check_versions
import post_build

VALID_PNG = post_build.PNG_MAGIC + b"\x00\x00\x00\rIHDR" + b"\x00" * 16
VALID_WASM = check_dist.WASM_MAGIC + b"\x01\x00\x00\x00" + b"\x00" * (120 * 1024)
SW_TEMPLATE = (
    '"use strict";\n'
    'const BUILD = /* build */ "";\n'
    "const FILES = /* files */ [];\n"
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
    <title>matrix-rat</title>
    <link rel="manifest" href="manifest.webmanifest" />
    <link rel="icon" type="image/png" sizes="192x192" href="icons/icon-192.png" />
    <link rel="apple-touch-icon" sizes="180x180" href="icons/apple-touch-icon.png" />
    <link rel="preload" href="fonts/DejaVuSansMono.woff2" as="font" type="font/woff2" crossorigin />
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


def communicate_after_stdin_closed(
    proc: subprocess.Popen[str], timeout: float
) -> tuple[str, str]:
    """`proc.communicate()` for a process whose stdin is already closed or still open.

    Python 3.12's communicate() flushes stdin first and raises "I/O operation on closed
    file" when it is closed (3.13 ignores that); GitHub's Ubuntu runner has 3.12. If
    stdin is still open, close it cleanly first, then drop the reference so
    communicate() only reads stdout and stderr to the end and waits."""
    if proc.stdin is not None:
        if not proc.stdin.closed:
            proc.stdin.close()
        proc.stdin = None
    return proc.communicate(timeout=timeout)


def pages_workflow_pin(name: str) -> str:
    """The value of `name` in the Pages workflow's `env:`, as the workflow passes it to
    check_versions.py (`--expect "$WASM_BINDGEN_VERSION"`, `--expect-wasm-opt
    "$BINARYEN_VERSION"`), so a change there alone fails here on every push, not only when
    the Pages workflow runs."""
    text = (REPO_ROOT / ".github" / "workflows" / "pages.yml").read_text(encoding="utf-8")
    found = re.findall(rf'^  {re.escape(name)}: "([^"]+)"$', text, re.MULTILINE)
    if len(found) != 1:
        raise AssertionError(f"pages.yml: expected one {name}, found {len(found)}")
    return found[0]


class CheckVersionsTests(unittest.TestCase):
    def test_real_repo_pins_agree(self) -> None:
        ok, lines = check_versions.check_versions(
            REPO_ROOT,
            expect_wbg=pages_workflow_pin("WASM_BINDGEN_VERSION"),
            expect_wasm_opt=pages_workflow_pin("BINARYEN_VERSION"),
        )
        self.assertTrue(ok, msg="\n".join(lines))

    def test_pages_workflow_pins_are_read(self) -> None:
        self.assertRegex(pages_workflow_pin("WASM_BINDGEN_VERSION"), r"^\d+\.\d+\.\d+$")
        self.assertRegex(pages_workflow_pin("BINARYEN_VERSION"), r"^version_\d+$")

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
        env = {
            "TRUNK_PUBLIC_URL": public_url,
            "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4",
            "MATRIX_RAT_BUILD_TIME": "2026-11-28T20:00Z",
            **(env_extra or {}),
        }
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
            base_env = {
                "TRUNK_PUBLIC_URL": "/matrix-rat/",
                "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4",
                "MATRIX_RAT_BUILD_TIME": "2026-11-28T20:00Z",
                # nix-shell sets SOURCE_DATE_EPOCH=315532800 (1980); post_build must ignore it.
                "SOURCE_DATE_EPOCH": "315532800",
            }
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
                post_build.run_post_build(
                    stage,
                    root,
                    {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
                )
            self.assertIn("apple-touch-icon.png", str(ctx.exception))

    def test_post_build_rejects_missing_notification_badge(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            (stage / "icons" / "badge-96.png").unlink()
            with self.assertRaises(post_build.PostBuildError) as ctx:
                post_build.run_post_build(
                    stage,
                    root,
                    {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
                )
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
                    {"TRUNK_PUBLIC_URL": public_url, "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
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
            wasm_file.write_bytes(VALID_WASM + b"smoke_download\x00/home/alice/src/lib.rs\x00")
            html_file = stage / "index.html"
            old_sri = post_build.sri(VALID_WASM)
            new_sri = post_build.sri(wasm_file.read_bytes())
            html_file.write_text(
                html_file.read_text(encoding="utf-8").replace(old_sri, new_sri),
                encoding="utf-8",
            )
            post_build.run_post_build(
                stage,
                root,
                {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
            )
            check_dist.write_sums(stage)
            ok, errors, _ = check_dist.check_dist(stage, require_sums=True)
            self.assertFalse(ok)
            joined = "\n".join(errors)
            self.assertIn("debug/test symbol smoke_download", joined)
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
                wasm_file.write_bytes(VALID_WASM + extra)
                html_file = stage / "index.html"
                html_file.write_text(
                    html_file.read_text(encoding="utf-8").replace(
                        post_build.sri(VALID_WASM), post_build.sri(wasm_file.read_bytes())
                    ),
                    encoding="utf-8",
                )
                post_build.run_post_build(
                    stage,
                    root,
                    {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
                )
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
            post_build.run_post_build(
                stage,
                root,
                {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
            )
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
            oversize_wasm = check_dist.WASM_MAGIC + b"\x01\x00\x00\x00" + b"\x00" * (20 * 1024 * 1024)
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
            post_build.run_post_build(
                stage,
                root,
                {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
            )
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


class CheckLiveVersionTests(unittest.TestCase):
    @staticmethod
    def _html(build: str | None = None, preview: str | None = None) -> str:
        metas = []
        if build is not None:
            metas.append(f'<meta name="build" content="{build}" />')
        if preview is not None:
            metas.append(f'<meta name="preview" content="{preview}" />')
        return f"<!doctype html><html><head>{''.join(metas)}</head><body></body></html>"

    def test_release_mode_newer_equal_older(self) -> None:
        live = self._html(build="1.2.0+abc1234", preview="")
        ok, msg = check_live_version.check_live_html(live, "1.2.1", mode="release")
        self.assertTrue(ok, msg)
        ok, msg = check_live_version.check_live_html(live, "1.2.0", mode="release")
        self.assertTrue(ok, msg)
        ok, msg = check_live_version.check_live_html(live, "1.1.9", mode="release")
        self.assertFalse(ok, msg)
        self.assertIn("refusing to replace", msg)

    def test_prerelease_ordering(self) -> None:
        self.assertLess(check_live_version.cmp_semver("1.2.0-rc.1", "1.2.0"), 0)
        self.assertGreater(check_live_version.cmp_semver("1.2.0", "1.2.0-rc.1"), 0)
        self.assertLess(check_live_version.cmp_semver("1.2.0-alpha.2", "1.2.0-alpha.10"), 0)
        self.assertGreater(check_live_version.cmp_semver("1.2.0-alpha.10", "1.2.0-alpha.2"), 0)
        self.assertLess(check_live_version.cmp_semver("1.2.0-alpha", "1.2.0-alpha.1"), 0)
        self.assertLess(check_live_version.cmp_semver("1.2.0-alpha", "1.2.0-beta"), 0)
        self.assertLess(check_live_version.cmp_semver("1.2.0-1", "1.2.0-alpha"), 0)
        self.assertEqual(check_live_version.cmp_semver("1.2.0-rc.1+aaa", "1.2.0-rc.1+bbb"), 0)

        live_rc = self._html(build="1.2.0-rc.1+abc1234", preview="")
        ok, msg = check_live_version.check_live_html(live_rc, "1.2.0", mode="release")
        self.assertTrue(ok, msg)
        live_rel = self._html(build="1.2.0+abc1234", preview="")
        ok, msg = check_live_version.check_live_html(live_rel, "1.2.0-rc.1", mode="release")
        self.assertFalse(ok, msg)

    def test_missing_empty_or_dev_meta_allowed(self) -> None:
        for html in (self._html(), self._html(build=""), self._html(build="dev")):
            for mode in ("release", "preview"):
                ok, msg = check_live_version.check_live_html(html, "1.0.0", mode=mode)
                self.assertTrue(ok, f"{mode}: {msg}")

    def test_malformed_build_meta_refused_with_manual_fix_hint(self) -> None:
        bad_htmls = [
            self._html(build="not-a-version"),
            self._html(build="1.2"),
            self._html(build="1.2.x"),
            self._html(build="01.2.3"),
            self._html(build="1.2.3-"),
            self._html(build="1.2.3-01"),
            self._html(build="1.2.3+"),
            '<!doctype html><html><head><meta name="build" content="1.2.0" />'
            '<meta name="build" content="1.3.0" /></head></html>',
        ]
        for html in bad_htmls:
            for mode in ("release", "preview"):
                ok, msg = check_live_version.check_live_html(html, "2.0.0", mode=mode)
                self.assertFalse(ok, f"should refuse {html!r} in {mode} mode")
                self.assertIn("gh-pages must be fixed by hand", msg)

    def test_preview_mode_protects_live_release_but_allows_replacing_preview(self) -> None:
        live_release = self._html(build="1.2.0+abc1234", preview="")
        live_release_no_preview_tag = self._html(build="1.2.0+abc1234")
        live_preview = self._html(build="1.2.0+abc1234", preview="abc1234")

        for rel in (live_release, live_release_no_preview_tag):
            ok, msg = check_live_version.check_live_html(rel, "1.1.0", mode="preview")
            self.assertFalse(ok, msg)
            self.assertIn("refusing to replace live gh-pages release", msg)
            ok, msg = check_live_version.check_live_html(rel, "1.2.0", mode="preview")
            self.assertTrue(ok, msg)
            ok, msg = check_live_version.check_live_html(rel, "1.3.0", mode="preview")
            self.assertTrue(ok, msg)

        # Any version preview may replace an existing live preview.
        for target in ("0.9.0", "1.1.0", "1.2.0", "2.0.0"):
            ok, msg = check_live_version.check_live_html(live_preview, target, mode="preview")
            self.assertTrue(ok, f"target={target}: {msg}")

        # A live preview's version still binds releases (store schema may be newer).
        live_130_preview = self._html(build="1.3.0+abc1234", preview="abc1234")
        ok, msg = check_live_version.check_live_html(live_130_preview, "1.2.1", mode="release")
        self.assertFalse(ok, msg)
        self.assertIn("refusing to replace", msg)

    def test_cli_isolated_mode(self) -> None:
        script = TOOLS_DIR / "check_live_version.py"
        live_rel = self._html(build="1.2.0+abc1234", preview="")
        res_bad = subprocess.run(
            [sys.executable, "-I", str(script), "--mode", "preview", "1.1.0"],
            input=live_rel,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(res_bad.returncode, 1)
        self.assertIn("refusing to replace live gh-pages release", res_bad.stderr)

        res_ok = subprocess.run(
            [sys.executable, "-I", str(script), "--mode", "release", "1.2.0"],
            input=live_rel,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
        self.assertIn("version check ok", res_ok.stdout)


def _git_version() -> tuple[int, int] | None:
    try:
        res = subprocess.run(
            ["git", "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        return None
    if res.returncode != 0:
        return None
    m = re.search(r"git version (\d+)\.(\d+)", res.stdout)
    if not m:
        return None
    return int(m.group(1)), int(m.group(2))


_GIT_VERSION = _git_version()


@unittest.skipIf(
    _GIT_VERSION is None or _GIT_VERSION < (2, 42),
    "PublishPreviewScriptTests requires git >= 2.42 for `git worktree add --orphan` "
    f"(found {f'{_GIT_VERSION[0]}.{_GIT_VERSION[1]}' if _GIT_VERSION else 'none'})",
)
class PublishPreviewScriptTests(unittest.TestCase):
    @staticmethod
    def _git(cwd: Path, *args: str) -> str:
        res = subprocess.run(
            ["git", "-C", str(cwd), *args],
            capture_output=True,
            text=True,
            check=True,
        )
        return res.stdout.strip()

    def _init_mini_repo(self, td: Path, *, version: str) -> tuple[Path, Path, Path, Path]:
        import shutil

        origin = td / "origin.git"
        self._git(td, "init", "--bare", "-q", str(origin))
        repo = td / "repo"
        make_fake_repo(repo)
        cargo_toml = repo / "Cargo.toml"
        cargo_toml.write_text(
            re.sub(
                r'^version = "[^"]+"',
                f'version = "{version}"',
                cargo_toml.read_text(encoding="utf-8"),
                count=1,
                flags=re.MULTILINE,
            ),
            encoding="utf-8",
        )
        tools_dst = repo / "web" / "tools"
        tools_dst.mkdir(parents=True, exist_ok=True)
        for name in ("check_versions.py", "check_dist.py", "check_live_version.py", "post_build.py"):
            shutil.copy2(TOOLS_DIR / name, tools_dst / name)
        script_dst = repo / "web" / "publish-preview.sh"
        shutil.copy2(REPO_ROOT / "web" / "publish-preview.sh", script_dst)

        self._git(repo, "init", "-q", "-b", "main")
        self._git(repo, "config", "user.name", "Test")
        self._git(repo, "config", "user.email", "test@example.invalid")
        self._git(repo, "remote", "add", "origin", str(origin))
        self._git(repo, "add", "-A")
        self._git(repo, "commit", "-q", "-m", "init")

        rev = self._git(repo, "rev-parse", "--short=7", "HEAD")
        stage = td / "built-dist"
        make_staged_site(stage, public_url="/matrix-rat/")
        post_build.run_post_build(
            stage,
            repo,
            {
                "TRUNK_PUBLIC_URL": "/matrix-rat/",
                "MATRIX_RAT_BUILD_COMMIT": rev,
                "MATRIX_RAT_BUILD_TIME": "2026-11-28T20:00Z",
                "MATRIX_RAT_PREVIEW": rev,
            },
        )
        check_dist.write_sums(stage)
        return origin, repo, script_dst, stage

    def _seed_origin_gh_pages(self, td: Path, origin: Path, html: str) -> str:
        seed = td / "seed-pages"
        if seed.exists():
            import shutil

            shutil.rmtree(seed)
        seed.mkdir()
        self._git(seed, "init", "-q", "-b", "gh-pages")
        self._git(seed, "config", "user.name", "Test")
        self._git(seed, "config", "user.email", "test@example.invalid")
        (seed / "index.html").write_text(html, encoding="utf-8")
        self._git(seed, "add", "index.html")
        self._git(seed, "commit", "-q", "-m", "live gh-pages")
        self._git(seed, "push", "-q", "--force", str(origin), "gh-pages:refs/heads/gh-pages")
        return self._git(seed, "rev-parse", "HEAD")

    def test_trailing_slash_symlink_and_worktree_hint_and_downgrade_guard(self) -> None:
        with tempfile.TemporaryDirectory() as td_str:
            td = Path(td_str)
            origin, repo, script, stage = self._init_mini_repo(td, version="1.1.0")

            # Trailing-slash symlink rejected for --dist-only and --from-dist.
            real_dir = td / "real"
            real_dir.mkdir()
            link = td / "link"
            link.symlink_to(real_dir)
            r = subprocess.run(
                [str(script), "--dist-only", f"{link}/"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 2)
            self.assertIn("cannot be a symlink", r.stderr)

            # Missing --worktree suggests --orphan -b when local gh-pages branch is absent.
            missing_wt = td / "wt-gh-pages"
            r = subprocess.run(
                [str(script), "--from-dist", str(stage), "--worktree", str(missing_wt)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 1)
            self.assertIn("worktree add --orphan -b gh-pages", r.stderr)

            # Create linked gh-pages worktree; missing another path now suggests without --orphan.
            self._git(repo, "worktree", "add", "-q", "--orphan", "-b", "gh-pages", str(missing_wt))
            # Make one commit on local gh-pages so refs/heads/gh-pages exists.
            self._git(missing_wt, "config", "user.name", "Test")
            self._git(missing_wt, "config", "user.email", "test@example.invalid")
            (missing_wt / ".nojekyll").write_bytes(b"")
            self._git(missing_wt, "add", ".nojekyll")
            self._git(missing_wt, "commit", "-q", "-m", "empty")
            r = subprocess.run(
                [str(script), "--from-dist", str(stage), "--worktree", str(td / "other-wt")],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 1)
            self.assertNotIn("--orphan", r.stderr)
            self.assertIn("worktree add", r.stderr)
            self.assertIn("gh-pages", r.stderr)

            # Live release 1.2.0 on origin/gh-pages blocks preview 1.1.0.
            self._seed_origin_gh_pages(
                td,
                origin,
                '<!doctype html><html><head><meta name="build" content="1.2.0+abc1234" />'
                '<meta name="preview" content="" /></head></html>',
            )
            r = subprocess.run(
                [str(script), "--from-dist", str(stage), "--worktree", str(missing_wt)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 1)
            self.assertIn("refusing to replace live gh-pages release 1.2.0 with older preview 1.1.0", r.stderr)

            # Live preview 1.2.0 on origin/gh-pages allows preview 1.1.0 and pins --force-with-lease.
            live_sha = self._seed_origin_gh_pages(
                td,
                origin,
                '<!doctype html><html><head><meta name="build" content="1.2.0+abc1234" />'
                '<meta name="preview" content="abc1234" /></head></html>',
            )
            r = subprocess.run(
                [str(script), "--from-dist", str(stage), "--worktree", str(missing_wt)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 0, msg=r.stderr)
            self.assertIn(f"--force-with-lease=refs/heads/gh-pages:{live_sha}", r.stdout)

            # Dist containing .gitattributes is rejected before touching worktree.
            (stage / ".gitattributes").write_text("* text=auto\n", encoding="utf-8")
            r = subprocess.run(
                [str(script), "--from-dist", str(stage), "--worktree", str(missing_wt)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 1)
            self.assertIn("git control path", r.stderr)

            # Inside web/, --dist-only allows only web/dist or web/dist-*, not web/distro.
            r = subprocess.run(
                [str(script), "--dist-only", str(repo / "web" / "distro")],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 2)
            self.assertIn("web/dist or web/dist-*", r.stderr)

            # Help output documents cleaning ~/mr-preview in one command.
            r = subprocess.run(
                [str(script), "--help"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r.returncode, 0)
            self.assertIn("rm -rf ~/mr-preview", r.stdout)

    def test_remote_holder_token_and_pgid_starttime_guards(self) -> None:
        if not Path("/proc/self/stat").is_file():
            self.skipTest("/proc/<pid>/stat unavailable on this platform")
        text = (REPO_ROOT / "web" / "publish-preview.sh").read_text(encoding="utf-8")
        lock_m = re.search(r"lock_script='\n(.*?)\n'\n", text, re.S)
        self.assertIsNotNone(lock_m, "lock_script not found in publish-preview.sh")
        lock_script = lock_m.group(1)
        remote_m = re.search(r"<<'REMOTE'\n(.*?)\nREMOTE\n", text, re.S)
        self.assertIsNotNone(remote_m, "REMOTE build script not found in publish-preview.sh")
        remote_script = remote_m.group(1)

        def proc_starttime(pid: int) -> str:
            stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
            return stat.rsplit(") ", 1)[1].split()[19]

        with tempfile.TemporaryDirectory() as td_str:
            td = Path(td_str)
            fake_home = td / "home"
            fake_home.mkdir()
            remote_run = "mr-preview/run/slot"
            run_dir = fake_home / remote_run
            pgid_file = run_dir / "build.pgid"
            token_file = run_dir / "holder.token"
            env = {**os.environ, "HOME": str(fake_home)}

            def start_holder() -> tuple[subprocess.Popen[str], str]:
                proc = subprocess.Popen(
                    ["bash", "-c", lock_script, "--", remote_run, "10"],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=env,
                )
                assert proc.stdout is not None
                line = proc.stdout.readline().strip()
                parts = line.split()
                self.assertEqual(len(parts), 2, msg=f"unexpected holder ack: {line!r}")
                self.assertEqual(parts[0], "LOCKED")
                self.assertRegex(parts[1], r"^[0-9a-f]{32}$")
                self.assertEqual(token_file.read_text(encoding="utf-8").strip(), parts[1])
                return proc, parts[1]

            # 0. Leftover build.pgid.tmp.<pid> files from killed builds are cleaned on lock acquire.
            run_dir.mkdir(parents=True, exist_ok=True)
            stale_tmp1 = run_dir / "build.pgid.tmp.12345"
            stale_tmp2 = run_dir / "build.pgid.tmp.67890"
            stale_tmp1.write_text("12345 1\n", encoding="utf-8")
            stale_tmp2.write_text("67890 2\n", encoding="utf-8")

            # 1. Reused PGID guard: wrong starttime in build.pgid must NOT signal the group.
            bystander = subprocess.Popen(["sleep", "30"], start_new_session=True)
            try:
                holder, _ = start_holder()
                self.assertFalse(stale_tmp1.exists(), "holder must remove stale build.pgid.tmp.* on lock")
                self.assertFalse(stale_tmp2.exists(), "holder must remove stale build.pgid.tmp.* on lock")
                real_start = proc_starttime(bystander.pid)
                wrong_start = str(int(real_start) + 1)
                pgid_file.write_text(f"{bystander.pid} {wrong_start}\n", encoding="utf-8")
                holder.communicate(timeout=5)
                self.assertFalse(token_file.exists())
                self.assertFalse(pgid_file.exists())
                self.assertIsNone(
                    bystander.poll(),
                    "holder must not signal a process group whose leader starttime differs",
                )

                # 2. Matching PGID + starttime MUST terminate the build process group.
                holder2, _ = start_holder()
                pgid_file.write_text(f"{bystander.pid} {real_start}\n", encoding="utf-8")
                assert holder2.stdin is not None
                holder2.stdin.close()
                # Reap bystander as soon as holder2 signals it so it does not linger as a zombie.
                bystander.wait(timeout=5)
                self.assertIsNotNone(bystander.poll())
                communicate_after_stdin_closed(holder2, timeout=5)
                self.assertFalse(token_file.exists())
                self.assertFalse(pgid_file.exists())
            finally:
                if bystander.poll() is None:
                    bystander.kill()
                    bystander.wait(timeout=5)

            # 3. Holder token race guard: remote build exits with code 75 and the token-mismatch
            #    diagnostic before nix-shell if token is missing or mismatched (both pre-write
            #    and in the post-write re-check window).
            remote_dir = "mr-preview/src/slot"
            (fake_home / remote_dir / "web").mkdir(parents=True)
            fake_bin = td / "bin"
            fake_bin.mkdir()
            marker = td / "nix-shell-called"
            fake_nix = fake_bin / "nix-shell"
            fake_nix.write_text(f"#!/usr/bin/env bash\ntouch {marker}\n", encoding="utf-8")
            fake_nix.chmod(0o755)
            build_env = {**env, "PATH": f"{fake_bin}:{env.get('PATH', '')}"}

            # 3a. Missing token file (pre-write check) -> exit 75, specific message, no nix-shell, no build.pgid.
            r_missing = subprocess.run(
                ["bash", "-s", "--", remote_dir, remote_run, "/matrix-rat/", "abc1234", "a" * 32],
                input=remote_script,
                capture_output=True,
                text=True,
                env=build_env,
                check=False,
            )
            self.assertEqual(r_missing.returncode, 75, msg=f"stderr={r_missing.stderr!r}")
            self.assertIn(
                "lock holder token missing or mismatched before recording build.pgid",
                r_missing.stderr,
            )
            self.assertFalse(marker.exists(), "build must not start when holder.token is missing")
            self.assertFalse(pgid_file.exists())

            # 3b. Mismatched token (pre-write check) -> exit 75, preserves newer pgid.
            token_file.write_text("b" * 32 + "\n", encoding="utf-8")
            pgid_file.write_text("999999 42\n", encoding="utf-8")
            r_mismatch = subprocess.run(
                ["bash", "-s", "--", remote_dir, remote_run, "/matrix-rat/", "abc1234", "a" * 32],
                input=remote_script,
                capture_output=True,
                text=True,
                env=build_env,
                check=False,
            )
            self.assertEqual(r_mismatch.returncode, 75, msg=f"stderr={r_mismatch.stderr!r}")
            self.assertIn(
                "lock holder token missing or mismatched before recording build.pgid",
                r_mismatch.stderr,
            )
            self.assertFalse(marker.exists(), "build must not start when holder.token mismatches")
            self.assertEqual(pgid_file.read_text(encoding="utf-8").strip(), "999999 42")

            # 3c. Post-write race window: holder removes holder.token AFTER build writes build.pgid
            #     and BEFORE the post-write re-check -> build deletes its own build.pgid and exits 75.
            pause_dir = td / "pause-remove"
            pause_dir.mkdir()
            expected_tok = "c" * 32
            token_file.write_text(expected_tok + "\n", encoding="utf-8")
            pgid_file.unlink(missing_ok=True)
            proc_post = subprocess.Popen(
                ["bash", "-s", "--", remote_dir, remote_run, "/matrix-rat/", "abc1234", expected_tok],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=True,
                env={**build_env, "PUBLISH_PREVIEW_TEST_PAUSE_DIR": str(pause_dir)},
            )
            try:
                assert proc_post.stdin is not None
                proc_post.stdin.write(remote_script)
                proc_post.stdin.close()
                deadline = time.monotonic() + 5.0
                while not (pause_dir / "pgid-written").exists():
                    self.assertIsNone(
                        proc_post.poll(),
                        f"build exited before post-write pause: rc={proc_post.returncode}",
                    )
                    self.assertLess(time.monotonic(), deadline, "timed out waiting for pgid-written")
                    time.sleep(0.02)
                self.assertTrue(pgid_file.exists(), "build.pgid must exist during post-write pause")
                recorded = pgid_file.read_text(encoding="utf-8").strip()
                self.assertEqual(recorded, f"{proc_post.pid} {proc_starttime(proc_post.pid)}")
                # Simulate holder cleanup removing holder.token right before the post-write re-check.
                token_file.unlink()
                (pause_dir / "resume").write_text("", encoding="utf-8")
                _, stderr_post = communicate_after_stdin_closed(proc_post, timeout=5)
                self.assertEqual(proc_post.returncode, 75, msg=f"stderr={stderr_post!r}")
                self.assertIn(
                    "lock holder token missing or mismatched after recording build.pgid",
                    stderr_post,
                )
                self.assertFalse(marker.exists(), "build must not start when token vanishes after pgid write")
                self.assertFalse(pgid_file.exists(), "build must remove its own build.pgid on post-write abort")
            finally:
                if proc_post.poll() is None:
                    proc_post.kill()
                    proc_post.wait(timeout=5)

            # 3d. Post-write race where a newer run took over (replaced both token and build.pgid)
            #     -> build exits 75 without invoking nix-shell AND without deleting the newer build.pgid.
            pause_dir2 = td / "pause-replace"
            pause_dir2.mkdir()
            token_file.write_text(expected_tok + "\n", encoding="utf-8")
            proc_post2 = subprocess.Popen(
                ["bash", "-s", "--", remote_dir, remote_run, "/matrix-rat/", "abc1234", expected_tok],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=True,
                env={**build_env, "PUBLISH_PREVIEW_TEST_PAUSE_DIR": str(pause_dir2)},
            )
            try:
                assert proc_post2.stdin is not None
                proc_post2.stdin.write(remote_script)
                proc_post2.stdin.close()
                deadline = time.monotonic() + 5.0
                while not (pause_dir2 / "pgid-written").exists():
                    self.assertIsNone(
                        proc_post2.poll(),
                        f"build exited before post-write pause: rc={proc_post2.returncode}",
                    )
                    self.assertLess(time.monotonic(), deadline, "timed out waiting for pgid-written")
                    time.sleep(0.02)
                token_file.write_text("d" * 32 + "\n", encoding="utf-8")
                pgid_file.write_text("888888 99\n", encoding="utf-8")
                (pause_dir2 / "resume").write_text("", encoding="utf-8")
                _, stderr_post2 = communicate_after_stdin_closed(proc_post2, timeout=5)
                self.assertEqual(proc_post2.returncode, 75, msg=f"stderr={stderr_post2!r}")
                self.assertIn(
                    "lock holder token missing or mismatched after recording build.pgid",
                    stderr_post2,
                )
                self.assertFalse(marker.exists())
                self.assertEqual(pgid_file.read_text(encoding="utf-8").strip(), "888888 99")
            finally:
                if proc_post2.poll() is None:
                    proc_post2.kill()
                    proc_post2.wait(timeout=5)


class CommunicateHelperTests(unittest.TestCase):
    def test_communicate_after_stdin_closed_handles_closed_and_open_stdin(self) -> None:
        script = "import sys; sys.stdout.write(sys.stdin.read())"
        for close_first in (True, False):
            with self.subTest(close_first=close_first):
                proc = subprocess.Popen(
                    [sys.executable, "-c", script],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                try:
                    assert proc.stdin is not None
                    proc.stdin.write("hello\n")
                    proc.stdin.flush()
                    if close_first:
                        proc.stdin.close()
                    out, err = communicate_after_stdin_closed(proc, timeout=5)
                    self.assertEqual(proc.returncode, 0)
                    self.assertEqual(out, "hello\n")
                    self.assertEqual(err, "")
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait(timeout=5)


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


def scan_engine_ui_non_ascii_glyphs() -> set[str]:
    """Scans non-test UI string/char literals in `engine/src/{ui/,keybar,images/store,manage,modal}`."""
    src_root = REPO_ROOT / "engine" / "src"
    paths = sorted((src_root / "ui").glob("*.rs")) + [
        src_root / "keybar.rs",
        src_root / "images" / "store.rs",
        src_root / "manage.rs",
        src_root / "modal.rs",
    ]
    glyphs: set[str] = set()
    for path in paths:
        src = path.read_text(encoding="utf-8")
        test_mod = re.search(r"^\s*#\[cfg\(test\)\]\s*\n\s*mod\s+tests\b", src, re.MULTILINE)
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

    def test_bundled_fonts_cover_ui_glyphs(self) -> None:
        fonts_dir = REPO_ROOT / "web" / "assets" / "fonts"
        scanned = scan_engine_ui_non_ascii_glyphs()
        self.assertTrue(scanned, "expected non-ASCII glyphs scanned from engine UI sources")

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


if __name__ == "__main__":
    unittest.main()
