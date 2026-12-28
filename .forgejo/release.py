#!/usr/bin/env python3
"""The release's steps on Forgejo, for .forgejo/workflows/release.yml (stdlib only).

A release is a draft until everything is in it and checked: `preflight` makes the draft
(or takes up the draft a failed run left); each build job checks its archives
(`check-archives`: the checksums and the archives' contents; it records each file's size
and sha256) and `upload`s them into it; `verify` checks that the draft holds exactly those
assets at their recorded sizes, and `finalize` publishes it, downloads every asset of the
now public release and compares it with the record (on any difference the release goes
back to a draft). Forgejo serves a draft's files only to who may write the releases, which
the job's token is not on web paths, so nothing reads a draft's bytes. `take` copies a
build's output out of the build user's home for root to pack, following no link. A
`workflow_dispatch` on an existing `vX.Y.Z` tag with `--retry true` retries a failed
release (reusing its draft and never touching a published release). Any other run (not
a tag push and not a tag retry) is a rehearsal: it does the same with a draft for a
made-up tag, `rehearsal-<run>`, and `finalize` deletes it: a draft makes no tag, so
nothing of a rehearsal stays behind.

Reads SERVER, REPOSITORY and TOKEN (the job's automatic token) from the environment.
Prints no token, no response body beyond Forgejo's error message, and nothing secret.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pwd
import re
import secrets
import shutil
import stat
import sys
import tarfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
VERSION_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.]+)?$")
WORKSPACE_VERSION_RE = re.compile(r'^\[workspace\.package\]\s*$(?:(?!^\[).)*?^version\s*=\s*"([^"]+)"', re.M | re.S)
REHEARSAL_PREFIX = "rehearsal-"
GIT_CONTROL = {".git", ".gitattributes", ".gitignore", ".gitmodules", ".lfsconfig"}


def die(message: str) -> None:
    print(f"release: {message}", file=sys.stderr)
    sys.exit(1)


def output(**values: str) -> None:
    """Hands values to later steps and jobs ($GITHUB_OUTPUT) and shows them."""
    lines = []
    for key, value in values.items():
        if "\n" in value or "\r" in value:
            die(f"output {key} has a line break")
        lines.append(f"{key}={value}\n")
        print(f"{key}: {value}")
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a", encoding="utf-8") as f:
            f.writelines(lines)


def binary_dirs(top: str) -> set[str]:
    """The folders among a binary archive's members (`binary_inventory`)."""
    return {top, f"{top}/share", f"{top}/docs"}


def binary_inventory(top: str) -> set[str]:
    """Every member of a binary archive (its folders too), as release.yml packs it."""
    share = ("matrix-rat.desktop", "icon.svg", "icon-outline.svg", "icon-256.png")
    docs = ("AUTOMATION.md", "BROWSER.md", "ENCRYPTION.md", "GUIDE.md", "INSTALL.md", "KEYS.md",
            "NOTIFICATIONS.md", "PUSH-GATEWAY.md", "README.md", "SETTINGS.md", "TROUBLESHOOTING.md")
    return binary_dirs(top) | {
        f"{top}/{n}" for n in ("matrix-rat", "README.md", "LICENSE", "NOTICE")} | {
        f"{top}/share/{n}" for n in share} | {f"{top}/docs/{n}" for n in docs}


def part_assets(version: str, part: str) -> list[str]:
    """The assets one build job makes: `binaries` or `web`."""
    if part == "binaries":
        names = []
        for target in TARGETS:
            names += [f"matrix-rat-{version}-{target}.tar.gz", f"matrix-rat-{version}-{target}.tar.gz.sha256"]
        return names
    return [f"matrix-rat-web-{version}.tar.gz", f"matrix-rat-web-{version}.tar.gz.sha256",
            f"matrix-rat-web-{version}.sha256"]


def expected_assets(version: str) -> list[str]:
    return part_assets(version, "binaries") + part_assets(version, "web")


# --- Forgejo's API ---------------------------------------------------------------------


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect would carry the token to wherever it points: refuse it."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        raise urllib.error.HTTPError(req.full_url, code, "redirect refused", headers, fp)


OPENER = urllib.request.build_opener(NoRedirect)


class ApiError(Exception):
    """A request that failed for good; its text names the method, path and status only."""


class Api:
    def __init__(self) -> None:
        server = os.environ.get("SERVER", "").rstrip("/")
        repository = os.environ.get("REPOSITORY", "")
        self.token = os.environ.get("TOKEN", "")
        if not server.startswith("https://") or not re.fullmatch(r"[\w.-]+/[\w.-]+", repository):
            die("SERVER (https://…) and REPOSITORY (owner/name) are needed")
        if not self.token:
            die("TOKEN is empty")
        self.server = server
        self.repo = f"{server}/api/v1/repos/{repository}"

    def request(self, method: str, url: str, body: bytes | None = None, content_type: str | None = None,
                retries: int = 3, missing_ok: bool = False) -> tuple[int, bytes]:
        """Sends a request; retries a refused connection or a 5xx answer `retries` times
        in all (a POST that may not run twice passes 1). Returns (status, body) for 2xx (and
        for 404 with `missing_ok`) and raises ApiError else."""
        if not url.startswith(self.server + "/"):
            raise ApiError("refusing to send the token to another server")
        path = urllib.parse.urlsplit(url).path
        for attempt in range(1, retries + 1):
            req = urllib.request.Request(url, data=body, method=method)
            req.add_header("Authorization", f"token {self.token}")
            req.add_header("Accept", "application/json")
            if content_type:
                req.add_header("Content-Type", content_type)
            try:
                with OPENER.open(req, timeout=300) as resp:
                    return resp.status, resp.read()
            except urllib.error.HTTPError as err:
                detail = ""
                try:
                    detail = json.loads(err.read() or b"{}").get("message", "")[:200]
                except (ValueError, AttributeError):
                    pass
                if err.code == 404 and missing_ok:
                    return 404, b""
                if err.code >= 500 and attempt < retries:
                    print(f"release: {method} {path}: {err.code}, again in {10 * attempt} s", file=sys.stderr)
                    time.sleep(10 * attempt)
                    continue
                raise ApiError(f"{method} {path}: {err.code} {detail}".rstrip()) from None
            except (urllib.error.URLError, TimeoutError, ConnectionError) as err:
                if attempt < retries:
                    print(f"release: {method}: no connection ({type(err).__name__}), again in {10 * attempt} s", file=sys.stderr)
                    time.sleep(10 * attempt)
                    continue
                raise ApiError(f"{method} {path}: no connection ({type(err).__name__})") from None
        raise AssertionError("unreachable")

    def json(self, method: str, path: str, payload: object | None = None, retries: int = 3) -> object:
        body = None if payload is None else json.dumps(payload).encode()
        _, data = self.request(method, self.repo + path, body, "application/json" if body else None, retries)
        return json.loads(data) if data else None

    def all_releases(self) -> list[dict]:
        """Every release, drafts too (read in full before anything is deleted)."""
        found: list[dict] = []
        for page in range(1, 50):
            batch = self.json("GET", f"/releases?limit=50&page={page}")
            if not batch:
                return found
            found += batch
        die("more than 2500 releases?")
        return found

    def releases_for(self, tag: str) -> list[dict]:
        """Every release (drafts too) whose tag is `tag`."""
        return [r for r in self.all_releases() if r.get("tag_name") == tag]

    def release(self, release_id: int) -> dict:
        return self.json("GET", f"/releases/{release_id}")

    def tag_commit(self, tag: str) -> str | None:
        """The commit the tag points at, or None if there is no such tag."""
        status, data = self.request("GET", f"{self.repo}/tags/{urllib.parse.quote(tag, safe='')}", missing_ok=True)
        if status == 404:
            return None
        sha = (json.loads(data).get("commit") or {}).get("sha", "")
        if not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise ApiError("GET tag: no commit in the answer")
        return sha

    def upload(self, release_id: int, path: Path) -> None:
        """Uploads a file as an asset, replacing one of the same name (left by a failed
        attempt or run); three attempts."""
        name = path.name
        data = path.read_bytes()
        url = f"{self.repo}/releases/{release_id}/assets?name={urllib.parse.quote(name)}"
        for attempt in range(1, 4):
            try:
                for asset in self.release(release_id).get("assets", []):
                    if asset["name"] == name:
                        self.json("DELETE", f"/releases/{release_id}/assets/{asset['id']}")
                boundary = "matrix-rat-" + secrets.token_hex(16)
                body = (
                    f"--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"{name}\"\r\n"
                    f"Content-Type: application/octet-stream\r\n\r\n"
                ).encode() + data + f"\r\n--{boundary}--\r\n".encode()
                _, answer = self.request("POST", url, body, f"multipart/form-data; boundary={boundary}", retries=1)
            except ApiError as err:
                if attempt == 3:
                    raise
                print(f"release: upload of {name}: {err}; again in {20 * attempt} s", file=sys.stderr)
                time.sleep(20 * attempt)
                continue
            asset = json.loads(answer)
            if asset.get("name") != name or asset.get("size") != len(data):
                raise ApiError(f"{name}: the upload does not match the file")
            print(f"uploaded {name} ({len(data)} bytes)")
            return

    def download_public(self, url: str, out: Path, retries: int = 3) -> tuple[int, str]:
        """Downloads a public file into `out` (new) as anyone would: without the token, no
        redirect followed, from this server only. Returns its size and sha256."""
        if not url.startswith(self.server + "/"):
            raise ApiError("refusing to download from another server")
        path = urllib.parse.urlsplit(url).path
        for attempt in range(1, retries + 1):
            try:
                digest, size = hashlib.sha256(), 0
                with OPENER.open(urllib.request.Request(url, method="GET"), timeout=300) as resp, \
                        open(out, "wb") as f:
                    while chunk := resp.read(1 << 20):
                        digest.update(chunk)
                        f.write(chunk)
                        size += len(chunk)
                return size, digest.hexdigest()
            except urllib.error.HTTPError as err:
                err.close()
                if err.code >= 500 and attempt < retries:
                    print(f"release: GET {path}: {err.code}, again in {10 * attempt} s", file=sys.stderr)
                    time.sleep(10 * attempt)
                    continue
                raise ApiError(f"GET {path}: {err.code}") from None
            except (urllib.error.URLError, TimeoutError, ConnectionError) as err:
                if attempt < retries:
                    print(f"release: GET: no connection ({type(err).__name__}), again in {10 * attempt} s", file=sys.stderr)
                    time.sleep(10 * attempt)
                    continue
                raise ApiError(f"GET {path}: no connection ({type(err).__name__})") from None
        raise AssertionError("unreachable")


# --- the steps -------------------------------------------------------------------------


def read_version(root: Path) -> str:
    match = WORKSPACE_VERSION_RE.search((root / "Cargo.toml").read_text(encoding="utf-8"))
    if not match or not VERSION_RE.fullmatch(match.group(1)):
        die("Cargo.toml has no valid [workspace.package] version")
    return match.group(1)


def notes_file(root: Path, version: str) -> Path:
    """docs/RELEASE-NOTES-<version>.md; for x.y.0 (and its pre-releases) also -x.y.md."""
    candidates = [root / "docs" / f"RELEASE-NOTES-{version}.md"]
    match = re.fullmatch(r"(\d+)\.(\d+)\.0(-.+)?", version)
    if match:
        candidates.append(root / "docs" / f"RELEASE-NOTES-{match.group(1)}.{match.group(2)}.md")
    for path in candidates:
        if path.is_file():
            return path
    die("no release notes: " + " or ".join(str(p.relative_to(root)) for p in candidates))
    raise AssertionError("unreachable")


def preflight(args: argparse.Namespace) -> None:
    root = Path.cwd()
    version = read_version(root)
    notes = notes_file(root, version)
    body = notes.read_text(encoding="utf-8")
    if not body.strip():
        die(f"{notes.relative_to(root)} is empty")
    prerelease = "-" in version
    commit = args.sha[:7]
    if not re.fullmatch(r"[0-9a-f]{40}", args.sha):
        die("the commit is no full sha")
    retry = args.retry == "true"
    if retry:
        if args.event != "workflow_dispatch":
            die("--retry is only for workflow_dispatch")
        if args.ref_type != "tag":
            die(f"retry needs an existing vX.Y.Z tag (got {args.ref_type or 'no ref type'} {args.ref_name!r})")
        tag = args.ref_name
        if not tag.startswith("v") or not VERSION_RE.fullmatch(tag[1:]):
            die(f"retry needs a vX.Y.Z tag, got {tag!r}")
        if tag != f"v{version}":
            die(f"tag {tag}, but Cargo.toml says {version}")
        mode = "release"
    elif args.event == "push" and args.ref_type == "tag":
        mode, tag = "release", args.ref_name
        if tag != f"v{version}":
            die(f"tag {tag}, but Cargo.toml says {version}")
    else:
        mode, tag = "rehearsal", f"{REHEARSAL_PREFIX}{args.run_id}"
        if not re.fullmatch(r"\d+", args.run_id):
            die("the run id is no number")
    api = Api() if not args.offline else None
    release_id = "0"
    if api:
        if mode == "release":
            # The tag (from a push or a retry), at the commit this run builds.
            tag_sha = api.tag_commit(tag)
            if tag_sha is None:
                die(f"the tag {tag} does not exist")
            if tag_sha != args.sha:
                die(f"the tag {tag} does not point at the commit this run builds")
        else:
            # The drafts of rehearsals that failed before their end (rehearsals run one at a
            # time: release.yml's concurrency group), all read before any is deleted.
            stale = [r for r in api.all_releases()
                     if r.get("draft") and r.get("tag_name", "").startswith(REHEARSAL_PREFIX) and r["tag_name"] != tag]
            for r in stale:
                api.json("DELETE", f"/releases/{r['id']}")
                print(f"deleted the draft of an earlier rehearsal ({r['tag_name']})")
        existing = api.releases_for(tag)
        if any(not r.get("draft") for r in existing):
            die(f"{tag} is published already: a published release is never changed (ship a new point release)")
        if len(existing) > 1:
            die(f"{len(existing)} drafts for {tag}: delete all but one by hand")
        name = f"matrix-rat {version}" if mode == "release" else f"Rehearsal of matrix-rat {version} (deleted at its end)"
        fields = {"name": name, "body": body, "draft": True, "prerelease": prerelease}
        if existing:
            release_id = str(existing[0]["id"])
            api.json("PATCH", f"/releases/{release_id}", fields)
            # It starts empty: what a failed run uploaded is built again.
            left = api.release(int(release_id)).get("assets", [])
            for asset in left:
                api.json("DELETE", f"/releases/{release_id}/assets/{asset['id']}")
            print(f"taking up the draft a failed run left (its {len(left)} assets deleted)")
        else:
            # Once only: a repeated POST could make a second draft.
            created = api.json("POST", "/releases", {"tag_name": tag, "target_commitish": args.sha, **fields}, retries=1)
            release_id = str(created["id"])
    output(mode=mode, version=version, tag=tag, commit=commit, prerelease=str(prerelease).lower(),
           release_id=release_id, notes=str(notes.relative_to(root)))


def upload(args: argparse.Namespace) -> None:
    api = Api()
    release = api.release(args.release_id)
    if not release.get("draft"):
        die("the release is no draft any more")
    for name in args.files:
        path = Path(name)
        if not path.is_file() or path.is_symlink():
            die(f"{name}: no regular file")
        api.upload(args.release_id, path)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def check_sidecar(archive: Path, sidecar: Path) -> None:
    text = sidecar.read_text(encoding="utf-8")
    match = re.fullmatch(r"([0-9a-f]{64})  (\S+)\n", text)
    if not match or match.group(2) != archive.name:
        die(f"{sidecar.name}: not one line `<sha256>  {archive.name}`")
    if match.group(1) != sha256(archive):
        die(f"{archive.name}: the checksum does not match")


def check_members(archive: Path, top: str) -> list[tarfile.TarInfo]:
    """Only plain files and folders, all under `top/`, each once; no absolute path, no `..`,
    no backslash or control character, no git."""
    with tarfile.open(archive, "r:gz") as tar:
        members = tar.getmembers()
    if not members:
        die(f"{archive.name} is empty")
    names = [m.name for m in members]
    if len(set(names)) != len(names):
        die(f"{archive.name}: a path twice")
    for m in members:
        if any(part in ("", ".") for part in m.name.split("/")):
            die(f"{archive.name}: a path with an empty or . part")
        if "\\" in m.name or any(ord(c) < 0x20 or ord(c) == 0x7F for c in m.name):
            die(f"{archive.name}: a path with a backslash or a control character")
        parts = Path(m.name).parts
        if m.name.startswith("/") or ".." in parts or not parts or parts[0] != top:
            die(f"{archive.name}: a path outside {top}/")
        if not (m.isfile() or m.isdir()):
            die(f"{archive.name}: something that is no plain file or folder")
        if GIT_CONTROL & set(parts):
            die(f"{archive.name}: a git control path")
    return members


def check_binaries(folder: Path, version: str) -> None:
    for target in TARGETS:
        archive = folder / f"matrix-rat-{version}-{target}.tar.gz"
        check_sidecar(archive, folder / f"{archive.name}.sha256")
        top = f"matrix-rat-{version}-{target}"
        members = {m.name: m for m in check_members(archive, top)}
        if set(members) != binary_inventory(top):
            die(f"{archive.name}: not exactly the files a release packs")
        dirs = binary_dirs(top)
        for name, member in members.items():
            if member.isdir() != (name in dirs):
                die(f"{archive.name}: {name} is {'not ' if name in dirs else ''}a folder")
        if not members[f"{top}/matrix-rat"].isfile() or not members[f"{top}/matrix-rat"].mode & 0o111:
            die(f"{archive.name}: matrix-rat is no executable file")


def check_web(folder: Path, version: str, extract: Path) -> Path:
    """Checks the web archive and its SHA256SUMS; unpacks it into `extract` (new) and returns
    the app's folder there."""
    web = folder / f"matrix-rat-web-{version}.tar.gz"
    check_sidecar(web, folder / f"{web.name}.sha256")
    top = f"matrix-rat-web-{version}"
    check_members(web, top)
    extract.mkdir(parents=True, exist_ok=False)
    with tarfile.open(web, "r:gz") as tar:
        if hasattr(tarfile, "data_filter"):
            tar.extractall(extract, filter="data")
        else:
            tar.extractall(extract)  # noqa: S202 - the members were checked above
    site = extract / top
    sums = site / "SHA256SUMS"
    if not sums.is_file():
        die("the web archive has no SHA256SUMS")
    if sums.read_bytes() != (folder / f"matrix-rat-web-{version}.sha256").read_bytes():
        die(f"matrix-rat-web-{version}.sha256 is not the archive's SHA256SUMS")
    listed = {}
    for line in sums.read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([^\x00]+)", line)
        if not match:
            die("SHA256SUMS: a malformed line")
        if match.group(2) in listed:
            die("SHA256SUMS: a file twice")
        listed[match.group(2)] = match.group(1)
    present = {str(p.relative_to(site)) for p in site.rglob("*") if p.is_file()} - {"SHA256SUMS"}
    if present != set(listed):
        die("the web archive's files are not exactly those of SHA256SUMS")
    for rel, digest in listed.items():
        if sha256(site / rel) != digest:
            die(f"web: {rel} does not match SHA256SUMS")
    print(f"checked the web archive's {len(listed)} files")
    return site


def check_archives(args: argparse.Namespace) -> None:
    """In a build job, on root's packed files before the upload: the folder holds exactly
    this job's assets, and each archive passes its checks. Hands on `built` (name: [size,
    sha256]) for the publish job, which cannot read a draft's files (Forgejo serves them only
    to who may write the releases, which the job's token is not on web paths)."""
    version = args.version
    if not VERSION_RE.fullmatch(version):
        die("invalid version")
    folder = Path(args.dir)
    expected = sorted(part_assets(version, args.part))
    entries = sorted(folder.iterdir())
    if [p.name for p in entries] != expected:
        die("the folder does not hold exactly this job's assets:\n  have: " + " ".join(p.name for p in entries)
            + "\n  want: " + " ".join(expected))
    for path in entries:
        if path.is_symlink() or not path.is_file():
            die(f"{path.name}: no regular file")
    extra = {}
    if args.part == "binaries":
        check_binaries(folder, version)
    else:
        if not args.extract:
            die("the web part needs --extract")
        extra["web_dist"] = str(check_web(folder, version, Path(args.extract)))
    built = {path.name: [path.stat().st_size, sha256(path)] for path in entries}
    output(built=json.dumps(built, sort_keys=True, separators=(",", ":")), **extra)


def read_built(values: list[str], version: str) -> dict[str, list]:
    """The build jobs' records (check-archives' `built`), merged; exactly the expected assets."""
    built: dict[str, list] = {}
    for value in values:
        try:
            part = json.loads(value)
        except ValueError:
            die("--built is no JSON")
        if not isinstance(part, dict):
            die("--built is no JSON object")
        for name, entry in part.items():
            if name in built:
                die("--built: an asset recorded twice")
            ok = (isinstance(entry, list) and len(entry) == 2 and type(entry[0]) is int and entry[0] >= 0
                  and isinstance(entry[1], str) and re.fullmatch(r"[0-9a-f]{64}", entry[1]))
            if not ok:
                die("--built: a malformed record")
            built[name] = entry
    if sorted(built) != sorted(expected_assets(version)):
        die("the builds did not record exactly the expected assets")
    return built


def verify(args: argparse.Namespace) -> None:
    """The draft holds exactly the expected assets, each of the size its build job checked
    and recorded. (The bytes are compared once the release is public: finalize.)"""
    api = Api()
    version = args.version
    if not VERSION_RE.fullmatch(version):
        die("invalid version")
    built = read_built(args.built, version)
    release = api.release(args.release_id)
    if not release.get("draft"):
        die("the release is no draft any more")
    assets = release.get("assets", [])
    names = sorted(a["name"] for a in assets)
    expected = sorted(expected_assets(version))
    if names != expected:
        die("the assets are not exactly the expected ones:\n  have: " + " ".join(names) + "\n  want: " + " ".join(expected))
    for asset in assets:
        if asset.get("size") != built[asset["name"]][0]:
            die(f"{asset['name']}: the draft's file is not the size its build recorded")
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=False)
    (out / "assets.json").write_text(json.dumps(sorted((a["id"], a["name"], a["size"]) for a in assets)))
    (out / "built.json").write_text(json.dumps(built, sort_keys=True))
    output(out=str(out))
    print(f"the draft holds exactly the {len(assets)} assets the builds checked, each of its recorded size")


def check_published(api: Api, published: dict, built: dict[str, list], folder: Path) -> None:
    """Downloads every asset of the now public release; each must be the file its build
    checked (size and sha256)."""
    assets = published.get("assets", [])
    if sorted(a["name"] for a in assets) != sorted(built):
        die("the published release does not hold exactly the built assets")
    folder.mkdir(parents=True, exist_ok=False)
    for asset in assets:
        got = api.download_public(asset["browser_download_url"], folder / asset["name"])
        if got != tuple(built[asset["name"]]):
            die(f"{asset['name']}: the published file is not the one its build checked (rerun the whole"
                " workflow: it builds and uploads again; rerunning only this job publishes the same file)")
    print(f"downloaded the {len(assets)} published assets: each is the file its build checked")


def finalize(args: argparse.Namespace) -> None:
    api = Api()
    release = api.release(args.release_id)
    if not release.get("draft"):
        die("the release is no draft any more")
    checked = json.loads((Path(args.out) / "assets.json").read_text())
    built = json.loads((Path(args.out) / "built.json").read_text())
    now = sorted((a["id"], a["name"], a["size"]) for a in release.get("assets", []))
    if [list(x) for x in now] != checked:
        die("the assets changed after they were verified")
    tag = release["tag_name"]
    if args.mode == "rehearsal":
        if not tag.startswith(REHEARSAL_PREFIX):
            die("a rehearsal only deletes its own draft")
        api.json("DELETE", f"/releases/{args.release_id}")
        if api.tag_commit(tag) is not None:
            die(f"the rehearsal left a tag {tag} behind")
        print(f"rehearsal complete; its draft is deleted and no tag {tag} exists")
        return
    if tag.startswith(REHEARSAL_PREFIX):
        die("a release is never published for a rehearsal's tag")
    if api.tag_commit(tag) != args.sha:
        die(f"the tag {tag} does not point at the commit this run built")
    try:
        api.json("PATCH", f"/releases/{args.release_id}", {"draft": False, "prerelease": args.prerelease == "true"})
        published = api.json("GET", f"/releases/tags/{urllib.parse.quote(tag, safe='')}")
        if published.get("id") != args.release_id or published.get("draft"):
            die("the release did not come out as published")
        check_published(api, published, built, Path(args.out) / "published")
    except (Exception, SystemExit):
        # Anything wrong (even a publish whose answer was lost): back to a draft, so nobody
        # downloads it. A rerun of the whole workflow takes the draft up again.
        try:
            api.json("PATCH", f"/releases/{args.release_id}", {"draft": True})
            print("release: the release is a draft again", file=sys.stderr)
        except Exception as err:  # noqa: BLE001 - the first error is the one to raise
            print(f"release: CRITICAL: release {args.release_id} could not be made a draft again ({err});"
                  " hide it by hand", file=sys.stderr)
        raise
    print(f"published {release['name']}: {published.get('html_url', '')}")


def seen_recently(seen: str, max_age: int, now: float) -> bool:
    """Whether the fast runner's last contact (unix seconds) is at most `max_age` old."""
    if not re.fullmatch(r"[0-9]{1,12}", seen or ""):
        return False
    age = now - int(seen)
    return -60 <= age <= max_age


def machine(args: argparse.Namespace) -> None:
    """Where the builds run: on the fast machine (labels *-fast) when its runner was in
    touch with Forgejo within --max-age seconds, else on the always-on one (*-heavy).
    The job's token may not list runners (Forgejo: the owner only), so a timer on the
    Forgejo server writes the fast runner's last contact into the repository variable
    FAST_RUNNER_SEEN, passed here as --seen. `--choose` fast or heavy overrides."""
    choice = args.choose
    if choice == "auto":
        choice = "fast" if seen_recently(args.seen, args.max_age, time.time()) else "heavy"
        if choice == "heavy":
            print("the fast runner was not in touch lately: the builds go to the always-on runner")
    output(machine=choice)


def take(args: argparse.Namespace) -> None:
    """Copies a file or a folder out of `--user`'s home into `dst` (new, root's), following
    no link at any level: every folder and file is opened with O_NOFOLLOW relative to the
    one above it, and must be a plain folder or file of that user's (a hard link shares its
    file's owner, so one to a file of root's is refused too; cargo's own hard links pass).
    Files come out 0644 (0755 with --exec), folders 0755; anything else (a link, a pipe, a
    device) stops the copy, and what was copied by then is removed."""
    user = pwd.getpwnam(args.user)
    take_from(Path(user.pw_dir), user.pw_uid, Path(args.src), Path(args.dst), args.exec)


def take_from(home: Path, uid: int, src: Path, dst: Path, program: bool) -> None:
    """`take` for the home `home` of the user `uid` (separate for the tests)."""
    if not src.is_absolute() or ".." in src.parts:
        die("take: the source must be an absolute path without ..")
    try:
        rel = src.relative_to(home)
    except ValueError:
        die("take: the source is not in the user's home")
        raise
    if not rel.parts:
        die("take: the source is the home itself")
    if os.path.lexists(dst):
        die("take: the destination exists already")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC

    def open_dir(name: str, dir_fd: int | None) -> int:
        try:
            fd = os.open(name, flags | os.O_DIRECTORY, dir_fd=dir_fd)
        except OSError:
            die("take: a folder on the way is a link or missing")
        st = os.fstat(fd)
        if not stat.S_ISDIR(st.st_mode) or (dir_fd is not None and st.st_uid != uid):
            os.close(fd)
            die("take: a folder on the way is not the user's")
        return fd

    def copy_file(dir_fd: int, name: str, to: Path, mode: int) -> int:
        try:
            fd = os.open(name, flags | os.O_NONBLOCK, dir_fd=dir_fd)
        except OSError:
            die("take: a file is a link or cannot be opened")
        try:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode) or st.st_uid != uid:
                die("take: something that is no plain file of the user's")
            out = os.open(to, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, mode)
            os.fchmod(out, mode)
            with os.fdopen(fd, "rb", closefd=False) as f, os.fdopen(out, "wb") as g:
                while chunk := f.read(1 << 20):
                    g.write(chunk)
            return st.st_size
        finally:
            os.close(fd)

    def copy_dir(dir_fd: int, name: str, to: Path) -> int:
        fd = open_dir(name, dir_fd)
        try:
            os.mkdir(to, 0o755)
            os.chmod(to, 0o755)
            count = 0
            for entry in sorted(os.listdir(fd)):
                st = lstat_at(entry, fd)
                if stat.S_ISDIR(st.st_mode):
                    count += copy_dir(fd, entry, to / entry)
                elif stat.S_ISREG(st.st_mode):
                    copy_file(fd, entry, to / entry, 0o644)
                    count += 1
                else:
                    die("take: something that is no plain file or folder")
            return count
        finally:
            os.close(fd)

    def lstat_at(name: str, dir_fd: int) -> os.stat_result:
        try:
            return os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
        except OSError:
            die("take: something is missing or cannot be read")
            raise

    fd = open_dir(str(home), None)
    try:
        for part in rel.parts[:-1]:
            nfd = open_dir(part, fd)
            os.close(fd)
            fd = nfd
        name = rel.parts[-1]
        st = lstat_at(name, fd)
        if stat.S_ISDIR(st.st_mode):
            print(f"took a folder of {copy_dir(fd, name, dst)} files")
        elif stat.S_ISREG(st.st_mode):
            print(f"took a file of {copy_file(fd, name, dst, 0o755 if program else 0o644)} bytes")
        else:
            die("take: the source is no plain file or folder")
    except BaseException:
        # Nothing half-copied stays behind.
        if os.path.isdir(dst) and not os.path.islink(dst):
            shutil.rmtree(dst)
        elif os.path.lexists(dst):
            os.unlink(dst)
        raise
    finally:
        os.close(fd)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="step", required=True)
    p = sub.add_parser("preflight")
    p.add_argument("--event", required=True)
    p.add_argument("--ref-type", default="")
    p.add_argument("--ref-name", default="")
    p.add_argument("--sha", required=True)
    p.add_argument("--run-id", required=True)
    p.add_argument("--retry", choices=("", "false", "true"), default="false")
    p.add_argument("--offline", action="store_true", help="check the version and notes only (no API)")
    p = sub.add_parser("upload")
    p.add_argument("--release-id", type=int, required=True)
    p.add_argument("files", nargs="+")
    p = sub.add_parser("check-archives")
    p.add_argument("--part", choices=("binaries", "web"), required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--dir", required=True)
    p.add_argument("--extract")
    p = sub.add_parser("verify")
    p.add_argument("--release-id", type=int, required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--built", action="append", required=True)
    p.add_argument("--out", required=True)
    p = sub.add_parser("finalize")
    p.add_argument("--release-id", type=int, required=True)
    p.add_argument("--mode", choices=("release", "rehearsal"), required=True)
    p.add_argument("--prerelease", choices=("true", "false"), required=True)
    p.add_argument("--sha", required=True)
    p.add_argument("--out", required=True)
    p = sub.add_parser("machine")
    p.add_argument("--choose", choices=("auto", "fast", "heavy"), default="auto")
    p.add_argument("--seen", default="")
    p.add_argument("--max-age", type=int, default=180)
    p = sub.add_parser("take")
    p.add_argument("--user", required=True)
    p.add_argument("--exec", action="store_true", help="the file is a program (0755)")
    p.add_argument("src")
    p.add_argument("dst")
    args = parser.parse_args()
    try:
        steps = {"preflight": preflight, "upload": upload, "check-archives": check_archives, "verify": verify,
                 "finalize": finalize, "machine": machine, "take": take}
        steps[args.step](args)
    except ApiError as err:
        die(str(err))


if __name__ == "__main__":
    main()
