#!/usr/bin/env python3
"""Unit tests for web/tools/{check_versions,post_build,check_dist}.py."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_dist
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


class CheckVersionsTests(unittest.TestCase):
    def test_real_repo_pins_agree(self) -> None:
        ok, lines = check_versions.check_versions(
            REPO_ROOT, expect_wbg="0.2.130", expect_wasm_opt="version_133"
        )
        self.assertTrue(ok, msg="\n".join(lines))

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


class PostBuildAndCheckDistTests(unittest.TestCase):
    def _build_and_check(self, env_extra: dict[str, str], **check_kwargs):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            public_url = env_extra.get("TRUNK_PUBLIC_URL", "/matrix-rat/")
            make_staged_site(stage, public_url=public_url)
            env = {
                "TRUNK_PUBLIC_URL": public_url,
                "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4",
                "MATRIX_RAT_BUILD_TIME": "2026-11-28T20:00Z",
                **env_extra,
            }
            post_build.run_post_build(stage, root, env)
            check_dist.write_sums(stage)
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

    def test_post_build_manifest_uses_public_url(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage, public_url="/")
            post_build.run_post_build(
                stage,
                root,
                {"TRUNK_PUBLIC_URL": "/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
            )
            manifest = json.loads((stage / "manifest.webmanifest").read_text(encoding="utf-8"))
            self.assertEqual(manifest["id"], "/")
            self.assertEqual(manifest["start_url"], "/")
            self.assertEqual(manifest["scope"], "/")

    def test_check_dist_detects_unlisted_file_and_tampered_sums(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            post_build.run_post_build(
                stage,
                root,
                {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
            )
            check_dist.write_sums(stage)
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
            root = Path(td) / "repo"
            stage = Path(td) / "dist"
            make_fake_repo(root)
            make_staged_site(stage)
            post_build.run_post_build(
                stage,
                root,
                {"TRUNK_PUBLIC_URL": "/matrix-rat/", "MATRIX_RAT_BUILD_COMMIT": "1a2b3c4"},
            )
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


if __name__ == "__main__":
    unittest.main()
