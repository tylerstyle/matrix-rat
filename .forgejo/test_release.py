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
import re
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
        self.assertEqual(len(inventory), 22)
        self.assertIn(f"{top}/share/icon-256.png", inventory)
        self.assertIn(f"{top}/share", inventory)
        # The pages for users, which the README links to.
        self.assertIn(f"{top}/docs", inventory)
        self.assertIn(f"{top}/docs/PUSH-GATEWAY.md", inventory)
        self.assertIn(f"{top}/docs/AUTOMATION.md", inventory)

    def test_the_workflow_packs_the_pages_of_the_inventory(self) -> None:
        workflow = (Path(release.__file__).parent / "workflows" / "release.yml").read_text()
        loop = re.search(r"for page in ([A-Z\\\s-]+); do\n\s+cp \"docs/\$page\.md\"", workflow)
        assert loop is not None
        pages = loop.group(1).replace("\\", " ").split()
        inventory = {n for n in release.binary_inventory("top") if n.startswith("top/docs/")}
        self.assertEqual({f"top/docs/{page}.md" for page in pages}, inventory)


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
        dirs = release.binary_dirs(top)
        entries = [(name, "dir", b"") for name in sorted(dirs)]
        for name in sorted(release.binary_inventory(top) - dirs):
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

    def test_a_binary_archive_has_its_folders_as_folders(self) -> None:
        top = f"matrix-rat-{VERSION}-x86_64-unknown-linux-gnu"
        name = f"{top}.tar.gz"
        dirs = release.binary_dirs(top)
        files = sorted(release.binary_inventory(top) - dirs)
        for wrong, as_dir in ((f"{top}/docs", False), (f"{top}/README.md", True)):
            with self.subTest(wrong=wrong):
                entries = [(n, "dir", b"") for n in sorted(dirs) if n != wrong]
                entries += [(n, "exe" if n.endswith("/matrix-rat") else "file", n.encode())
                            for n in files if n != wrong]
                entries.append((wrong, "dir" if as_dir else "file", b"" if as_dir else wrong.encode()))
                archive = tar_of(self.binaries / name, entries)
                (self.binaries / f"{name}.sha256").write_text(f"{release.sha256(archive)}  {name}\n")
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


class FakePreflightApi:
    """Fake Forgejo API for preflight and published-release guard tests."""

    def __init__(self, tags: dict[str, str] | None = None, releases: list[dict] | None = None) -> None:
        self.tags = dict(tags or {})
        self.releases = [dict(r, assets=list(r.get("assets", []))) for r in (releases or [])]
        self.calls: list[tuple[str, str, object | None, int]] = []
        self.next_id = 100

    def mutating_calls(self) -> list[tuple[str, str, object | None, int]]:
        return [c for c in self.calls if c[0] in ("POST", "PATCH", "DELETE", "UPLOAD")]

    def tag_commit(self, tag: str) -> str | None:
        self.calls.append(("GET", f"/tags/{tag}", None, 3))
        return self.tags.get(tag)

    def all_releases(self) -> list[dict]:
        self.calls.append(("GET", "/releases", None, 3))
        return list(self.releases)

    def releases_for(self, tag: str) -> list[dict]:
        return [r for r in self.all_releases() if r.get("tag_name") == tag]

    def release(self, release_id: int) -> dict:
        self.calls.append(("GET", f"/releases/{release_id}", None, 3))
        for r in self.releases:
            if r["id"] == release_id:
                return r
        raise release.ApiError(f"GET /releases/{release_id}: 404")

    def json(self, method: str, path: str, payload: object | None = None, retries: int = 3) -> object:
        self.calls.append((method, path, payload, retries))
        if method == "DELETE" and re.fullmatch(r"/releases/\d+", path):
            rid = int(path.rsplit("/", 1)[1])
            self.releases = [r for r in self.releases if r["id"] != rid]
            return None
        if method == "DELETE" and (m := re.fullmatch(r"/releases/(\d+)/assets/(\d+)", path)):
            rid, aid = int(m.group(1)), int(m.group(2))
            for r in self.releases:
                if r["id"] == rid:
                    r["assets"] = [a for a in r.get("assets", []) if a["id"] != aid]
            return None
        if method == "PATCH" and (m := re.fullmatch(r"/releases/(\d+)", path)):
            rid = int(m.group(1))
            for r in self.releases:
                if r["id"] == rid and isinstance(payload, dict):
                    r.update(payload)
                    return r
            raise release.ApiError(f"PATCH {path}: 404")
        if method == "POST" and path == "/releases":
            assert isinstance(payload, dict)
            self.next_id += 1
            created = {"id": self.next_id, "assets": [], **payload}
            self.releases.append(created)
            return created
        raise AssertionError(f"unexpected call: {method} {path}")

    def upload(self, release_id: int, path: Path) -> None:
        self.calls.append(("UPLOAD", f"/releases/{release_id}/assets", str(path), 1))


class Preflight(unittest.TestCase):
    SHA = "a" * 40

    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = Path(self.dir.name)
        (self.root / "docs").mkdir()
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.4.0"\n')
        (self.root / "docs" / "RELEASE-NOTES-1.4.md").write_text("notes\n")
        self.outputs = self.root / "outputs"
        self.env = dict(os.environ)
        self.cwd = os.getcwd()
        self.real_api = release.Api
        self.real_argv = list(sys.argv)
        os.environ["GITHUB_OUTPUT"] = str(self.outputs)
        os.chdir(self.root)

    def tearDown(self) -> None:
        release.Api = self.real_api
        sys.argv = self.real_argv
        os.chdir(self.cwd)
        os.environ.clear()
        os.environ.update(self.env)
        self.dir.cleanup()

    def run_cli(self, *argv: str, offline: bool = True, sha: str | None = None) -> dict[str, str]:
        self.outputs.write_text("")
        args = ["release.py", "preflight", "--sha", sha or self.SHA, "--run-id", "8"]
        if offline:
            args.append("--offline")
        args.extend(argv)
        sys.argv = args
        with quiet():
            release.main()
        return dict(line.split("=", 1) for line in self.outputs.read_text().splitlines())

    def assert_dies(self, *argv: str, offline: bool = True, expect_err: str | None = None) -> None:
        args = ["release.py", "preflight", "--sha", self.SHA, "--run-id", "8"]
        if offline:
            args.append("--offline")
        args.extend(argv)
        sys.argv = args
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            with self.assertRaises(SystemExit) as caught:
                release.main()
        self.assertNotEqual(caught.exception.code, 0)
        if expect_err is not None:
            self.assertIn(expect_err, err.getvalue())

    def test_offline(self) -> None:
        # workflow_dispatch on branch without --retry, with --retry false, and with --retry "" -> rehearsal
        for extra in ((), ("--retry", "false"), ("--retry", "")):
            with self.subTest(extra=extra):
                out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "branch", "--ref-name", "main", *extra)
                self.assertEqual(out["mode"], "rehearsal")
                self.assertEqual(out["tag"], "rehearsal-8")

        # Started by hand on a tag without --retry or with --retry false is still a rehearsal.
        for extra in ((), ("--retry", "false")):
            with self.subTest(tag_no_retry=extra):
                out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0", *extra)
                self.assertEqual(out["mode"], "rehearsal")
                self.assertEqual(out["tag"], "rehearsal-8")

        # Tag push releases.
        out = self.run_cli("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.0")
        self.assertEqual(out["mode"], "release")
        self.assertEqual(out["tag"], "v1.4.0")

        # Tag push mismatch dies; empty notes die.
        self.assert_dies("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.1")
        (self.root / "docs" / "RELEASE-NOTES-1.4.md").write_text("  \n")
        self.assert_dies("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.0")

    def test_offline_retry(self) -> None:
        # Valid release retry on matching tag.
        out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                           "--retry", "true")
        self.assertEqual(out["mode"], "release")
        self.assertEqual(out["tag"], "v1.4.0")
        self.assertEqual(out["version"], "1.4.0")
        self.assertEqual(out["commit"], self.SHA[:7])
        self.assertEqual(out["prerelease"], "false")

        # Prerelease retry when Cargo.toml matches.
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.4.0-rc.1"\n')
        out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0-rc.1",
                           "--retry", "true")
        self.assertEqual(out["mode"], "release")
        self.assertEqual(out["tag"], "v1.4.0-rc.1")
        self.assertEqual(out["version"], "1.4.0-rc.1")
        self.assertEqual(out["prerelease"], "true")

        # Restore 1.4.0 for failure cases.
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.4.0"\n')

        # Retry on branch or missing ref_type dies with clear message (never falls back to rehearsal).
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "branch", "--ref-name", "main",
                         "--retry", "true", expect_err="retry needs an existing vX.Y.Z tag")
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "", "--ref-name", "v1.4.0",
                         "--retry", "true", expect_err="retry needs an existing vX.Y.Z tag")
        self.assert_dies("--event", "workflow_dispatch", "--ref-name", "v1.4.0",
                         "--retry", "true", expect_err="retry needs an existing vX.Y.Z tag")

        # Retry on non-vX.Y.Z tag dies.
        for bad_tag in ("foo", "1.4.0", "v01.4.0"):
            with self.subTest(bad_tag=bad_tag):
                self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", bad_tag,
                                 "--retry", "true", expect_err="retry needs a vX.Y.Z tag")

        # Retry on mismatched tag dies.
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.1",
                         "--retry", "true", expect_err="Cargo.toml says 1.4.0")

        # Push with --retry true dies.
        self.assert_dies("--event", "push", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", expect_err="--retry is only for workflow_dispatch")

        # Invalid --retry value dies.
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "yes")

        # Missing or empty release notes die.
        (self.root / "docs" / "RELEASE-NOTES-1.4.md").write_text("  \n")
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", expect_err="is empty")
        (self.root / "docs" / "RELEASE-NOTES-1.4.md").unlink()
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", expect_err="no release notes")

    def test_api_retry_and_guards(self) -> None:
        # 1. Existing draft with stale assets -> PATCHes draft, DELETEs stale assets.
        api = FakePreflightApi(
            tags={"v1.4.0": self.SHA},
            releases=[{
                "id": 7,
                "tag_name": "v1.4.0",
                "draft": True,
                "assets": [{"id": 11, "name": "old.tar.gz"}, {"id": 12, "name": "old.sha256"}],
            }],
        )
        release.Api = lambda: api
        out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                           "--retry", "true", offline=False)
        self.assertEqual(out["mode"], "release")
        self.assertEqual(out["tag"], "v1.4.0")
        self.assertEqual(out["release_id"], "7")
        self.assertEqual(
            [(m, p) for m, p, _, _ in api.mutating_calls()],
            [("PATCH", "/releases/7"), ("DELETE", "/releases/7/assets/11"), ("DELETE", "/releases/7/assets/12")],
        )

        # 2. Existing tag with no draft yet -> POSTs new draft with retries=1.
        api = FakePreflightApi(tags={"v1.4.0": self.SHA}, releases=[])
        release.Api = lambda: api
        out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                           "--retry", "true", offline=False)
        self.assertEqual(out["mode"], "release")
        self.assertEqual(out["tag"], "v1.4.0")
        self.assertEqual(out["release_id"], "101")
        self.assertEqual(len(api.mutating_calls()), 1)
        method, path, payload, retries = api.mutating_calls()[0]
        self.assertEqual((method, path, retries), ("POST", "/releases", 1))
        self.assertEqual(payload["tag_name"], "v1.4.0")
        self.assertTrue(payload["draft"])

        # 3. Already published release -> dies with "published already", zero mutating calls.
        api = FakePreflightApi(
            tags={"v1.4.0": self.SHA},
            releases=[{"id": 9, "tag_name": "v1.4.0", "draft": False, "assets": []}],
        )
        release.Api = lambda: api
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", offline=False, expect_err="published already")
        self.assertEqual(api.mutating_calls(), [])

        # 4. Both published release and draft -> dies with "published already", zero mutating calls.
        api = FakePreflightApi(
            tags={"v1.4.0": self.SHA},
            releases=[
                {"id": 9, "tag_name": "v1.4.0", "draft": False, "assets": []},
                {"id": 10, "tag_name": "v1.4.0", "draft": True, "assets": []},
            ],
        )
        release.Api = lambda: api
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", offline=False, expect_err="published already")
        self.assertEqual(api.mutating_calls(), [])

        # 5. Multiple drafts -> dies, zero mutating calls.
        api = FakePreflightApi(
            tags={"v1.4.0": self.SHA},
            releases=[
                {"id": 10, "tag_name": "v1.4.0", "draft": True, "assets": []},
                {"id": 11, "tag_name": "v1.4.0", "draft": True, "assets": []},
            ],
        )
        release.Api = lambda: api
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", offline=False, expect_err="2 drafts for v1.4.0")
        self.assertEqual(api.mutating_calls(), [])

        # 6. Nonexistent tag -> dies with "does not exist", zero mutating calls.
        api = FakePreflightApi(tags={}, releases=[])
        release.Api = lambda: api
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", offline=False, expect_err="does not exist")
        self.assertEqual(api.mutating_calls(), [])

        # 7. Tag pointing at a different commit -> dies with "does not point at the commit", zero mutating calls.
        api = FakePreflightApi(tags={"v1.4.0": "b" * 40}, releases=[])
        release.Api = lambda: api
        self.assert_dies("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                         "--retry", "true", offline=False, expect_err="does not point at the commit")
        self.assertEqual(api.mutating_calls(), [])

        # 8. Dispatch on v1.4.0 WITHOUT retry when v1.4.0 is published and rehearsal-1 draft exists:
        #    deletes only rehearsal-1, creates rehearsal-8, never touches v1.4.0.
        api = FakePreflightApi(
            tags={"v1.4.0": self.SHA},
            releases=[
                {"id": 1, "tag_name": "v1.4.0", "draft": False, "assets": []},
                {"id": 2, "tag_name": "rehearsal-1", "draft": True, "assets": []},
            ],
        )
        release.Api = lambda: api
        out = self.run_cli("--event", "workflow_dispatch", "--ref-type", "tag", "--ref-name", "v1.4.0",
                           "--retry", "false", offline=False)
        self.assertEqual(out["mode"], "rehearsal")
        self.assertEqual(out["tag"], "rehearsal-8")
        self.assertEqual(
            [(m, p) for m, p, _, _ in api.mutating_calls()],
            [("DELETE", "/releases/2"), ("POST", "/releases")],
        )
        published_v140 = [r for r in api.releases if r.get("tag_name") == "v1.4.0"]
        self.assertEqual(len(published_v140), 1)
        self.assertFalse(published_v140[0]["draft"])

    def test_published_release_guard_in_upload_verify_finalize(self) -> None:
        api = FakePreflightApi(
            tags={"v1.4.0": self.SHA},
            releases=[{"id": 5, "tag_name": "v1.4.0", "draft": False, "name": "matrix-rat 1.4.0", "assets": []}],
        )
        release.Api = lambda: api

        dummy = self.root / "asset.tar.gz"
        dummy.write_bytes(b"data")
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err), \
                self.assertRaises(SystemExit):
            release.upload(argparse.Namespace(release_id=5, files=[str(dummy)]))
        self.assertIn("no draft any more", err.getvalue())
        self.assertEqual(api.mutating_calls(), [])

        built_json = release.json.dumps({
            name: [1, "0" * 64] for name in release.expected_assets("1.4.0")
        })
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err), \
                self.assertRaises(SystemExit):
            release.verify(argparse.Namespace(release_id=5, version="1.4.0", built=[built_json],
                                              out=str(self.root / "verified")))
        self.assertIn("no draft any more", err.getvalue())
        self.assertEqual(api.mutating_calls(), [])

        fin_dir = self.root / "fin"
        fin_dir.mkdir()
        (fin_dir / "assets.json").write_text("[]")
        (fin_dir / "built.json").write_text("{}")
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err), \
                self.assertRaises(SystemExit):
            release.finalize(argparse.Namespace(release_id=5, mode="release", prerelease="false",
                                                sha=self.SHA, out=str(fin_dir)))
        self.assertIn("no draft any more", err.getvalue())
        self.assertEqual(api.mutating_calls(), [])

    def test_workflow_wiring(self) -> None:
        checks = (HERE / "workflows" / "checks.yml").read_text(encoding="utf-8")
        # web/tools/test_tools.py requires `node` on as-builder's minimal PATH (/usr/bin)
        # to syntax-check and exercise the generated crash-overlay loader scaffold.
        self.assertRegex(
            checks,
            r"apt-get install[^\n]*\bnodejs\b[\s\S]*sh \.forgejo/as-builder\.sh node --version[\s\S]*sh \.forgejo/as-builder\.sh sh scripts/test-tools\.sh",
            "checks.yml must install nodejs and verify it via as-builder.sh before running scripts/test-tools.sh",
        )

        workflow = (HERE / "workflows" / "release.yml").read_text(encoding="utf-8")
        self.assertRegex(
            workflow,
            r"(?ms)workflow_dispatch:\s+inputs:.*?^\s+retry:\s*\n\s+description:.*?\n\s+type:\s*boolean\s*\n\s+default:\s*false",
        )
        conc_match = re.search(r"(?m)^concurrency:\s*\n\s+group:\s*(.+)$", workflow)
        self.assertIsNotNone(conc_match)
        group_expr = conc_match.group(1)
        for token in (
            "github.event_name == 'push'",
            "github.event_name == 'workflow_dispatch'",
            "inputs.retry",
            "github.event.inputs.retry",
            "github.ref_type == 'tag'",
            "github.ref_name",
            "'rehearsal'",
        ):
            self.assertIn(token, group_expr)
        draft_match = re.search(r"(?s)-\s+name:\s+The draft release\b.*?(?=\n\s+- name:|\n\s+binaries:)", workflow)
        self.assertIsNotNone(draft_match)
        draft_step = draft_match.group(0)
        self.assertIn("RETRY:", draft_step)
        self.assertIn("inputs.retry", draft_step)
        self.assertIn("github.event.inputs.retry", draft_step)
        self.assertRegex(draft_step, r'(?s)release\.py preflight\b.*--retry "\$RETRY"')
        # Web job precompresses dist assets and enforces --require-precompressed on every check_dist.
        self.assertIn("web/tools/precompress.py", workflow)
        self.assertEqual(workflow.count("--require-precompressed"), 3)

    def test_rust_installer_is_shared_by_both_workflows(self) -> None:
        import subprocess

        installer_path = HERE / "install-rust.sh"
        installer = installer_path.read_text(encoding="utf-8")
        self.assertEqual(
            subprocess.run(["sh", "-n", str(installer_path)], check=False).returncode,
            0,
            "install-rust.sh failed sh -n syntax check",
        )
        rust_ver = re.search(r'(?m)^RUST_VERSION="(\d+\.\d+\.\d+)"$', installer)
        rustup_ver = re.search(r'(?m)^RUSTUP_VERSION="(\d+\.\d+\.\d+)"$', installer)
        rustup_sha = re.search(r'(?m)^RUSTUP_SHA256="([0-9a-f]{64})"$', installer)
        self.assertIsNotNone(rust_ver)
        self.assertIsNotNone(rustup_ver)
        self.assertIsNotNone(rustup_sha)
        # (tomllib is newer than the Python that these tests run with, too: scripts/image-tools.nix.)
        cargo = (HERE.parent / "Cargo.toml").read_text(encoding="utf-8")
        msrvs = re.findall(r'(?m)^rust-version = "([\d.]+)"$', cargo)
        self.assertEqual(len(msrvs), 1, "Cargo.toml says rust-version once")
        msrv = msrvs[0]
        self.assertTrue(
            rust_ver.group(1) == msrv or rust_ver.group(1).startswith(f"{msrv}."),
            f"install-rust.sh RUST_VERSION {rust_ver.group(1)!r} does not match Cargo.toml rust-version {msrv!r}",
        )
        self.assertIn("sh .forgejo/as-builder.sh setup", installer)
        self.assertIn("sha256sum -c", installer)
        self.assertIn('sh .forgejo/as-builder.sh /home/builder/rustup-init', installer)

        checks = (HERE / "workflows" / "checks.yml").read_text(encoding="utf-8")
        workflow = (HERE / "workflows" / "release.yml").read_text(encoding="utf-8")
        self.assertIn("sh .forgejo/install-rust.sh -c clippy -c rustfmt -t wasm32-unknown-unknown", checks)
        self.assertIn("sh .forgejo/install-rust.sh -t aarch64-unknown-linux-gnu", workflow)
        self.assertIn("sh .forgejo/install-rust.sh -t wasm32-unknown-unknown", workflow)
        for name, text in (("checks.yml", checks), ("release.yml", workflow)):
            code_lines = "\n".join(
                line for line in text.splitlines() if not line.lstrip().startswith("#")
            )
            for var in ("RUST_VERSION", "RUSTUP_VERSION", "RUSTUP_SHA256", "rustup-init"):
                self.assertNotIn(
                    var, code_lines, f"{name} should delegate Rust setup to .forgejo/install-rust.sh"
                )

    def test_ci_runs_every_tool_test_the_local_gate_runs(self) -> None:
        import subprocess

        gate = (HERE.parent / "scripts" / "check.sh").read_text(encoding="utf-8")
        checks = (HERE / "workflows" / "checks.yml").read_text(encoding="utf-8")
        runner_path = HERE.parent / "scripts" / "test-tools.sh"
        runner = runner_path.read_text(encoding="utf-8")
        self.assertEqual(
            subprocess.run(["sh", "-n", str(runner_path)], check=False).returncode,
            0,
            "scripts/test-tools.sh failed sh -n syntax check",
        )
        self.assertIn("sh scripts/test-tools.sh", gate)
        self.assertIn("sh .forgejo/as-builder.sh sh scripts/test-tools.sh", checks)
        tool_tests = re.findall(r"(?m)^python3 -I -B (\S+)$", runner)
        self.assertGreaterEqual(len(tool_tests), 4)
        for expected in (
            "web/tools/test_tools.py",
            ".forgejo/test_release.py",
            "fuzz/test_run.py",
            "scripts/test_typing_latency.py",
        ):
            self.assertIn(expected, tool_tests)
        for path in tool_tests:
            self.assertTrue((HERE.parent / path).is_file(), f"missing tool test {path}")


if __name__ == "__main__":
    unittest.main()
