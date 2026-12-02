#!/usr/bin/env python3
"""Tests of .forgejo/release.py's checks that need no server (stdlib only):

    python3 -I -B .forgejo/test_release.py
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import sys
import tarfile
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("release", HERE / "release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


@contextlib.contextmanager
def quiet():
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        yield


def dies(test: unittest.TestCase, fn, *args) -> None:
    with quiet(), test.assertRaises(SystemExit):
        fn(*args)


def tar_of(path: Path, entries: list[tuple[str, str, bytes]]) -> Path:
    """A .tar.gz of (name, kind, data) entries: kind is file, dir, symlink, hardlink, fifo."""
    with tarfile.open(path, "w:gz") as tar:
        for name, kind, data in entries:
            info = tarfile.TarInfo(name)
            info.mode = 0o755 if kind in ("dir", "exe") else 0o644
            if kind in ("file", "exe"):
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
                continue
            info.type = {"dir": tarfile.DIRTYPE, "symlink": tarfile.SYMTYPE, "hardlink": tarfile.LNKTYPE,
                         "fifo": tarfile.FIFOTYPE}[kind]
            if kind in ("symlink", "hardlink"):
                info.linkname = data.decode()
            tar.addfile(info)
    return path


class Basics(unittest.TestCase):
    def test_version_and_notes(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "docs").mkdir()
            (root / "Cargo.toml").write_text('[workspace]\n\n[workspace.package]\nedition = "2024"\nversion = "1.4.0"\n')
            self.assertEqual(release.read_version(root), "1.4.0")
            dies(self, release.notes_file, root, "1.4.0")
            (root / "docs" / "RELEASE-NOTES-1.4.md").write_text("notes\n")
            self.assertEqual(release.notes_file(root, "1.4.0").name, "RELEASE-NOTES-1.4.md")
            self.assertEqual(release.notes_file(root, "1.4.0-rc.1").name, "RELEASE-NOTES-1.4.md")
            dies(self, release.notes_file, root, "1.4.1")
            (root / "Cargo.toml").write_text('[workspace.package]\nversion = "01.4.0"\n')
            dies(self, release.read_version, root)

    def test_outputs_refuse_line_breaks(self) -> None:
        os.environ.pop("GITHUB_OUTPUT", None)
        dies(self, lambda: release.output(a="x\ny"))
        dies(self, lambda: release.output(a="x\ry"))
        with quiet():
            release.output(a="x")

    def test_expected_assets(self) -> None:
        names = release.expected_assets("1.4.0")
        self.assertEqual(len(names), 7)
        self.assertIn("matrix-rat-1.4.0-aarch64-unknown-linux-gnu.tar.gz.sha256", names)
        self.assertIn("matrix-rat-web-1.4.0.sha256", names)


class TokenStaysHome(unittest.TestCase):
    def setUp(self) -> None:
        self.env = dict(os.environ)
        os.environ.update(SERVER="https://forge.example", REPOSITORY="owner/repo", TOKEN="t0ken")

    def tearDown(self) -> None:
        os.environ.clear()
        os.environ.update(self.env)

    def test_no_request_to_another_server(self) -> None:
        api = release.Api()
        for url in ("https://elsewhere.example/x", "https://forge.example.elsewhere/x", "http://forge.example/x"):
            with self.assertRaises(release.ApiError):
                api.request("GET", url)

    def test_redirects_are_refused(self) -> None:
        req = urllib.request.Request("https://forge.example/a")
        with self.assertRaises(urllib.error.HTTPError) as caught:
            release.NoRedirect().redirect_request(req, io.BytesIO(), 302, "Found", {}, "https://elsewhere.example/b")
        caught.exception.close()

    def test_needs_https_and_a_token(self) -> None:
        os.environ["SERVER"] = "http://forge.example"
        dies(self, release.Api)
        os.environ["SERVER"] = "https://forge.example"
        os.environ["TOKEN"] = ""
        dies(self, release.Api)


class Machine(unittest.TestCase):
    def test_the_fast_machine_only_when_its_runner_is_online(self) -> None:
        fast = {"labels": ["ubuntu-22.04-fast", "ubuntu-24.04-fast"]}
        heavy = {"labels": ["ubuntu-22.04-heavy", "ubuntu-24.04-heavy"], "status": "idle"}
        label = "ubuntu-22.04-fast"
        self.assertFalse(release.pick_machine([], label))
        self.assertFalse(release.pick_machine([heavy, {**fast, "status": "offline"}], label))
        self.assertTrue(release.pick_machine([heavy, {**fast, "status": "idle"}], label))
        self.assertTrue(release.pick_machine([{**fast, "status": "active"}], label))
        self.assertFalse(release.pick_machine([{"labels": None, "status": "idle"}], label))


class Archives(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.d = Path(self.dir.name)

    def tearDown(self) -> None:
        self.dir.cleanup()

    def test_sidecar(self) -> None:
        archive = self.d / "a.tar.gz"
        archive.write_bytes(b"data")
        sidecar = self.d / "a.tar.gz.sha256"
        sidecar.write_text(f"{release.sha256(archive)}  a.tar.gz\n")
        release.check_sidecar(archive, sidecar)
        sidecar.write_text(f"{release.sha256(archive)}  b.tar.gz\n")
        dies(self, release.check_sidecar, archive, sidecar)
        sidecar.write_text("0" * 64 + "  a.tar.gz\n")
        dies(self, release.check_sidecar, archive, sidecar)

    def test_members(self) -> None:
        good = tar_of(self.d / "good.tar.gz", [("top", "dir", b""), ("top/a", "file", b"1")])
        self.assertEqual(len(release.check_members(good, "top")), 2)
        bad = {
            "outside": [("other/a", "file", b"1")],
            "absolute": [("/top/a", "file", b"1")],
            "dotdot": [("top/../a", "file", b"1")],
            "symlink": [("top/a", "symlink", b"/proc/self/environ")],
            "hardlink": [("top/a", "hardlink", b"top/b")],
            "fifo": [("top/a", "fifo", b"")],
            "git": [("top/.git/config", "file", b"1")],
            "twice": [("top/a", "file", b"1"), ("top/a", "file", b"2")],
            "backslash": [("top/a\\b", "file", b"1")],
            "control": [("top/a\x1bb", "file", b"1")],
            "dot": [("top/./a", "file", b"1")],
            "empty part": [("top//a", "file", b"1")],
        }
        for name, entries in bad.items():
            with self.subTest(name):
                dies(self, release.check_members, tar_of(self.d / f"{name}.tar.gz", entries), "top")

    def test_binary_inventory(self) -> None:
        top = "matrix-rat-1.4.0-x86_64-unknown-linux-gnu"
        inventory = release.binary_inventory(top)
        self.assertEqual(len(inventory), 10)
        self.assertIn(f"{top}/share/icon-256.png", inventory)
        self.assertIn(f"{top}/share", inventory)


class Take(unittest.TestCase):
    """release.py take: a copy out of the build user's home that follows no link."""

    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        base = Path(self.dir.name)
        self.home = base / "home"
        self.out = base / "out"
        self.out.mkdir()
        dist = self.home / "src" / "web" / "dist"
        (dist / "assets").mkdir(parents=True)
        (dist / "index.html").write_text("<html>")
        (dist / "assets" / "app.wasm").write_bytes(b"\0asm")
        os.chmod(dist / "index.html", 0o600)
        target = self.home / "src" / "target" / "release"
        target.mkdir(parents=True)
        (target / "matrix-rat").write_bytes(b"\x7fELF")
        self.secret = base / "secret"
        self.secret.write_text("TOKEN=t0ken")
        self.uid = os.getuid()

    def tearDown(self) -> None:
        self.dir.cleanup()

    def take(self, src: Path, dst: Path, program: bool = False) -> None:
        with quiet():
            release.take_from(self.home, self.uid, src, dst, program)

    def refused(self, src: Path) -> None:
        with quiet(), self.assertRaises(SystemExit):
            release.take_from(self.home, self.uid, src, self.out / "x", False)

    def test_a_folder_and_a_program(self) -> None:
        self.take(self.home / "src" / "web" / "dist", self.out / "site")
        self.assertEqual((self.out / "site" / "index.html").read_text(), "<html>")
        self.assertEqual((self.out / "site" / "index.html").stat().st_mode & 0o777, 0o644)
        self.assertEqual((self.out / "site" / "assets").stat().st_mode & 0o777, 0o755)
        self.take(self.home / "src" / "target" / "release" / "matrix-rat", self.out / "bin", program=True)
        self.assertEqual((self.out / "bin").stat().st_mode & 0o777, 0o755)

    def test_no_link_is_followed(self) -> None:
        exe = self.home / "src" / "target" / "release" / "matrix-rat"
        exe.unlink()
        exe.symlink_to(self.secret)
        self.refused(exe)
        # A link on the way.
        web = self.home / "src" / "web"
        web.rename(self.home / "src" / "web-real")
        web.symlink_to(self.home / "src" / "web-real")
        self.refused(web / "dist")
        # A link inside a folder.
        dist = self.home / "src" / "web-real" / "dist"
        (dist / "leak").symlink_to(self.secret)
        self.refused(self.home / "src" / "web-real" / "dist")

    def test_own_hard_links_pass_but_no_pipe_or_outside_path(self) -> None:
        # Cargo hard-links the binary into deps/: a file of the user's with two links.
        exe = self.home / "src" / "target" / "release" / "matrix-rat"
        os.link(exe, exe.with_name("matrix_rat-0123"))
        self.take(exe, self.out / "bin", program=True)
        self.assertEqual((self.out / "bin").read_bytes(), b"\x7fELF")
        dist = self.home / "src" / "web" / "dist"
        os.mkfifo(dist / "pipe")
        self.refused(dist)
        self.assertFalse(os.path.lexists(self.out / "x"), "a half copy stays behind")
        (dist / "pipe").unlink()
        self.refused(dist / "missing")
        self.refused(self.secret)
        self.refused(self.home / "src" / ".." / ".." / "secret")
        self.refused(self.home)

    def test_the_destination_must_be_new(self) -> None:
        (self.out / "site").mkdir()
        with quiet(), self.assertRaises(SystemExit):
            release.take_from(self.home, self.uid, self.home / "src" / "web" / "dist", self.out / "site", False)

    def test_files_of_another_user_are_refused(self) -> None:
        with quiet(), self.assertRaises(SystemExit):
            release.take_from(self.home, self.uid + 1, self.home / "src" / "web" / "dist", self.out / "site", False)


class Preflight(unittest.TestCase):
    def test_offline(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "docs").mkdir()
            (root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.4.0"\n')
            (root / "docs" / "RELEASE-NOTES-1.4.md").write_text("notes\n")
            outputs = root / "outputs"
            env = dict(os.environ)
            cwd = os.getcwd()
            try:
                os.environ["GITHUB_OUTPUT"] = str(outputs)
                os.chdir(root)

                def run(*argv: str) -> None:
                    sys.argv = ["release.py", "preflight", "--sha", "a" * 40, "--run-id", "8", "--offline", *argv]
                    with quiet():
                        release.main()

                run("--event", "push", "--ref-type", "branch", "--ref-name", "ci-forgejo")
                text = outputs.read_text()
                self.assertIn("mode=rehearsal\n", text)
                self.assertIn("tag=rehearsal-8\n", text)
                run("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.0")
                self.assertIn("mode=release\n", outputs.read_text())
                with self.assertRaises(SystemExit):
                    run("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.1")
                (root / "docs" / "RELEASE-NOTES-1.4.md").write_text("  \n")
                with self.assertRaises(SystemExit):
                    run("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.0")
            finally:
                os.chdir(cwd)
                os.environ.clear()
                os.environ.update(env)


if __name__ == "__main__":
    unittest.main()
