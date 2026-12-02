#!/usr/bin/env python3
"""Tests of .forgejo/release.py's checks that need no server (stdlib only):

    python3 -I -B .forgejo/test_release.py
"""

from __future__ import annotations

import argparse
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
    def test_the_fast_machine_only_when_its_runner_was_in_touch_lately(self) -> None:
        now = 1_800_000_000.0
        self.assertTrue(release.seen_recently(str(int(now) - 60), 180, now))
        self.assertTrue(release.seen_recently(str(int(now) + 30), 180, now))  # a clock a little ahead
        self.assertFalse(release.seen_recently(str(int(now) - 181), 180, now))
        self.assertFalse(release.seen_recently(str(int(now) + 3600), 180, now))
        for bad in ("", "0x10", "-5", "1e9", " 1800000000", "1800000000.5", "9" * 13):
            with self.subTest(bad=bad):
                self.assertFalse(release.seen_recently(bad, 180, now))

    def test_the_choice_is_an_output(self) -> None:
        args = argparse.Namespace(choose="auto", seen="", max_age=180)
        self.assertEqual(outputs_of(release.machine, args), {"machine": "heavy"})
        args.seen = str(int(__import__("time").time()))
        self.assertEqual(outputs_of(release.machine, args), {"machine": "fast"})
        args.choose = "heavy"
        self.assertEqual(outputs_of(release.machine, args), {"machine": "heavy"})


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


VERSION = "1.4.0"


def pack_release(root: Path) -> tuple[Path, Path]:
    """The folders the two build jobs upload: (binaries, web), each with its assets."""
    binaries, web = root / "out-binaries", root / "out-web"
    binaries.mkdir()
    web.mkdir()
    for target in release.TARGETS:
        top = f"matrix-rat-{VERSION}-{target}"
        entries = [(name, "dir", b"") for name in (top, f"{top}/share")]
        for name in sorted(release.binary_inventory(top) - {top, f"{top}/share"}):
            entries.append((name, "exe" if name.endswith("/matrix-rat") else "file", name.encode()))
        archive = tar_of(binaries / f"{top}.tar.gz", entries)
        (binaries / f"{top}.tar.gz.sha256").write_text(f"{release.sha256(archive)}  {archive.name}\n")
    top = f"matrix-rat-web-{VERSION}"
    page = b"<!doctype html>"
    sums = f"{__import__('hashlib').sha256(page).hexdigest()}  index.html\n"
    archive = tar_of(web / f"{top}.tar.gz", [(top, "dir", b""), (f"{top}/index.html", "file", page),
                                             (f"{top}/SHA256SUMS", "file", sums.encode())])
    (web / f"{top}.tar.gz.sha256").write_text(f"{release.sha256(archive)}  {archive.name}\n")
    (web / f"{top}.sha256").write_text(sums)
    return binaries, web


def outputs_of(fn, args: argparse.Namespace) -> dict[str, str]:
    with tempfile.NamedTemporaryFile("r", suffix=".out") as out:
        old = os.environ.get("GITHUB_OUTPUT")
        os.environ["GITHUB_OUTPUT"] = out.name
        try:
            with quiet():
                fn(args)
        finally:
            if old is None:
                del os.environ["GITHUB_OUTPUT"]
            else:
                os.environ["GITHUB_OUTPUT"] = old
        return dict(line.split("=", 1) for line in out.read().splitlines())


class FakeApi:
    """Forgejo for verify and finalize: a draft whose assets are `files`; `served` replaces
    what a download of a published asset returns."""

    def __init__(self, files: dict[str, bytes], served: dict[str, bytes] | None = None) -> None:
        self.files, self.served = files, served or {}
        self.draft, self.calls = True, []

    def assets(self) -> list[dict]:
        return [{"id": i, "name": n, "size": len(b),
                 "browser_download_url": f"https://forge.example/o/r/releases/download/v{VERSION}/{n}"}
                for i, (n, b) in enumerate(sorted(self.files.items()))]

    def release(self, release_id: int) -> dict:
        return {"id": release_id, "draft": self.draft, "tag_name": f"v{VERSION}", "name": f"matrix-rat {VERSION}",
                "assets": self.assets()}

    def json(self, method: str, path: str, payload: object | None = None, retries: int = 3) -> object:
        self.calls.append((method, payload))
        if method == "PATCH" and payload == {"draft": True} and getattr(self, "revert_fails", False):
            raise release.ApiError("PATCH: no connection")
        if method == "PATCH":
            self.draft = payload["draft"]
            return {}
        return {"id": 5, "draft": self.draft, "assets": self.assets(), "html_url": ""}

    def tag_commit(self, tag: str) -> str:
        return "a" * 40

    def download_public(self, url: str, out: Path) -> tuple[int, str]:
        data = self.served.get(url.rsplit("/", 1)[1], self.files[url.rsplit("/", 1)[1]])
        out.write_bytes(data)
        return len(data), __import__("hashlib").sha256(data).hexdigest()


class CheckThenPublish(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.d = Path(self.dir.name)
        self.binaries, self.web = pack_release(self.d)
        self.real_api = release.Api

    def tearDown(self) -> None:
        release.Api = self.real_api
        self.dir.cleanup()

    def check(self, part: str, folder: Path, extract: str | None = None) -> dict[str, str]:
        return outputs_of(release.check_archives,
                          argparse.Namespace(part=part, version=VERSION, dir=str(folder), extract=extract))

    def records(self) -> list[str]:
        return [self.check("binaries", self.binaries)["built"],
                self.check("web", self.web, str(self.d / "x" / "web"))["built"]]

    def test_build_jobs_check_and_record_their_assets(self) -> None:
        out = self.check("web", self.web, str(self.d / "x" / "web"))
        self.assertTrue((Path(out["web_dist"]) / "index.html").is_file())
        self.assertEqual(sorted(release.json.loads(out["built"])), sorted(release.part_assets(VERSION, "web")))
        binaries = release.json.loads(self.check("binaries", self.binaries)["built"])
        name = f"matrix-rat-{VERSION}-x86_64-unknown-linux-gnu.tar.gz"
        self.assertEqual(binaries[name], [(self.binaries / name).stat().st_size, release.sha256(self.binaries / name)])
        (self.binaries / "extra").write_text("x")
        dies(self, self.check, "binaries", self.binaries)
        (self.binaries / "extra").unlink()
        (self.binaries / f"{name}.sha256").write_text("0" * 64 + f"  {name}\n")
        dies(self, self.check, "binaries", self.binaries)

    def test_records_must_be_whole_and_well_formed(self) -> None:
        good = self.records()
        self.assertEqual(sorted(release.read_built(good, VERSION)), sorted(release.expected_assets(VERSION)))
        for bad in ([good[0]], [good[0], good[0]], ["[]", good[1]], ['{"a": [1, "x"]}', *good],
                    [good[0], good[1].replace('[', '[true, ', 1)]):
            with self.subTest(bad=bad[0][:20]):
                dies(self, release.read_built, bad, VERSION)

    def files(self) -> dict[str, bytes]:
        return {p.name: p.read_bytes() for folder in (self.binaries, self.web) for p in folder.iterdir()}

    def verify(self, api: FakeApi, records: list[str]) -> Path:
        release.Api = lambda: api
        out = self.d / f"verified-{len(api.calls)}-{id(api)}"
        with quiet():
            release.verify(argparse.Namespace(release_id=5, version=VERSION, built=records, out=str(out)))
        return out

    def finalize(self, api: FakeApi, out: Path) -> None:
        release.Api = lambda: api
        with quiet():
            release.finalize(argparse.Namespace(release_id=5, mode="release", prerelease="false", sha="a" * 40,
                                                out=str(out)))

    def test_publish_when_the_public_files_are_the_checked_ones(self) -> None:
        records = self.records()
        api = FakeApi(self.files())
        self.finalize(api, self.verify(api, records))
        self.assertFalse(api.draft)
        self.assertEqual(api.calls, [("PATCH", {"draft": False, "prerelease": False}), ("GET", None)])

    def test_a_draft_that_differs_from_the_records_is_refused(self) -> None:
        records = self.records()
        files = self.files()
        name = f"matrix-rat-web-{VERSION}.tar.gz"
        dies(self, self.verify, FakeApi({**files, name: files[name] + b"x"}), records)
        dies(self, self.verify, FakeApi({n: b for n, b in files.items() if n != name}), records)

    def test_a_public_file_that_differs_makes_it_a_draft_again(self) -> None:
        records = self.records()
        files = self.files()
        name = f"matrix-rat-{VERSION}-aarch64-unknown-linux-gnu.tar.gz"
        api = FakeApi(files, served={name: bytes(len(files[name]))})
        out = self.verify(api, records)
        with self.assertRaises(SystemExit):
            self.finalize(api, out)
        self.assertTrue(api.draft)
        self.assertEqual(api.calls[-1], ("PATCH", {"draft": True}))

    def test_a_failed_revert_says_so_and_keeps_the_first_error(self) -> None:
        records = self.records()
        files = self.files()
        name = f"matrix-rat-web-{VERSION}.sha256"
        api = FakeApi(files, served={name: b"x" * len(files[name])})
        out = self.verify(api, records)
        api.revert_fails = True
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err), \
                self.assertRaises(SystemExit):
            release.Api = lambda: api
            release.finalize(argparse.Namespace(release_id=5, mode="release", prerelease="false", sha="a" * 40,
                                                out=str(out)))
        self.assertIn("the published file is not the one its build checked", err.getvalue())
        self.assertIn("CRITICAL", err.getvalue())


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

                run("--event", "workflow_dispatch", "--ref-type", "branch", "--ref-name", "main")
                text = outputs.read_text()
                self.assertIn("mode=rehearsal\n", text)
                self.assertIn("tag=rehearsal-8\n", text)
                # Started by hand on a tag it is still a rehearsal (only a tag's push releases).
                outputs.write_text("")
                run("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0")
                self.assertIn("mode=rehearsal\n", outputs.read_text())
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
