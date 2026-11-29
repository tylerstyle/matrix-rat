#!/usr/bin/env python3
"""Downgrade guard for GitHub Pages (`gh-pages` branch).

Reads the currently live `gh-pages` `index.html` and compares its `<meta name="build">`
version against the version about to be published.

Modes:
- `release` (default, used by `.github/workflows/pages.yml`):
  - Missing `<meta name="build">`, empty content, or `"dev"` (legacy previews) are allowed.
  - Multiple `<meta name="build">` tags or a malformed semver value are refused with an
    explicit message explaining that `gh-pages` must be fixed by hand.
  - Publishing `target < live` is refused; equal or newer is allowed. A live preview's
    version binds releases too (e.g. a 1.2.1 hotfix is refused while a 1.3.0 preview is
    live) on purpose because of the client store schema; to proceed, take the preview down
    before publishing the older release, or bump the release version.
- `preview` (used by `web/publish-preview.sh`):
  - Missing/empty/`"dev"` build meta is allowed; malformed build meta is still refused
    saying `gh-pages` must be fixed by hand.
  - If the live page carries a non-empty `<meta name="preview" content="...">`, it is a
    live preview and may be replaced by a preview of any version.
  - If the live page is a release (no non-empty `<meta name="preview">`), a preview with
    `target < live` is refused; equal or newer is allowed.
"""

from __future__ import annotations

import argparse
import re
import sys
from html.parser import HTMLParser
from pathlib import Path

_PRERELEASE_ID_RE = re.compile(r"^[0-9A-Za-z-]+$")
_BUILD_META_RE = re.compile(r"^[0-9A-Za-z.+-]+$")


class MetaFinder(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.builds: list[str] = []
        self.previews: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag.lower() != "meta":
            return
        amap = {k.lower(): v for k, v in attrs}
        name = (amap.get("name") or "").strip().lower()
        if name == "build":
            self.builds.append((amap.get("content") or "").strip())
        elif name == "preview":
            self.previews.append((amap.get("content") or "").strip())


def parse_semver(raw: str) -> tuple[tuple[int, int, int], list[str]]:
    if not raw or raw != raw.strip():
        raise ValueError(f"invalid semver: {raw!r}")
    if "+" in raw:
        core_and_pre, build_meta = raw.split("+", 1)
        if not build_meta or not _BUILD_META_RE.fullmatch(build_meta):
            raise ValueError(f"invalid semver build metadata: {raw!r}")
    else:
        core_and_pre = raw

    if "-" in core_and_pre:
        core_s, pre_s = core_and_pre.split("-", 1)
        if not pre_s:
            raise ValueError(f"invalid semver prerelease: {raw!r}")
        pre = pre_s.split(".")
        for ident in pre:
            if not ident or not _PRERELEASE_ID_RE.fullmatch(ident):
                raise ValueError(f"invalid semver prerelease identifier: {raw!r}")
            if ident.isascii() and ident.isdigit() and len(ident) > 1 and ident.startswith("0"):
                raise ValueError(f"leading zero in numeric prerelease identifier: {raw!r}")
    else:
        core_s, pre = core_and_pre, []

    parts = core_s.split(".")
    if len(parts) != 3:
        raise ValueError(f"invalid semver core: {raw!r}")
    nums: list[int] = []
    for p in parts:
        if not p or not (p.isascii() and p.isdigit()):
            raise ValueError(f"invalid semver core part: {raw!r}")
        if len(p) > 1 and p.startswith("0"):
            raise ValueError(f"leading zero in semver core: {raw!r}")
        nums.append(int(p))
    return (nums[0], nums[1], nums[2]), pre


def cmp_semver(a: str, b: str) -> int:
    ac, ap = parse_semver(a)
    bc, bp = parse_semver(b)
    if ac != bc:
        return -1 if ac < bc else 1
    if not ap and not bp:
        return 0
    if not ap:
        return 1
    if not bp:
        return -1
    for x, y in zip(ap, bp):
        if x == y:
            continue
        xd = x.isascii() and x.isdigit()
        yd = y.isascii() and y.isdigit()
        if xd and yd:
            return -1 if int(x) < int(y) else 1
        if xd != yd:
            return -1 if xd else 1
        return -1 if x < y else 1
    if len(ap) == len(bp):
        return 0
    return -1 if len(ap) < len(bp) else 1


def check_live_html(live_html: str, target: str, *, mode: str = "release") -> tuple[bool, str]:
    if mode not in ("release", "preview"):
        raise ValueError(f"unsupported mode: {mode!r}")
    try:
        parse_semver(target)
    except ValueError:
        return False, f"invalid target version: {target!r}"

    parser = MetaFinder()
    parser.feed(live_html)
    parser.close()

    if not parser.builds:
        return True, 'live gh-pages has no <meta name="build"> (legacy preview); allowing publish'
    if len(parser.builds) > 1:
        return (
            False,
            'live gh-pages has multiple <meta name="build"> tags; '
            "refusing publish — gh-pages must be fixed by hand",
        )

    live_raw = parser.builds[0]
    if not live_raw or live_raw == "dev":
        return True, "live gh-pages has an unfilled build meta; allowing publish"

    try:
        parse_semver(live_raw)
    except ValueError:
        return (
            False,
            f'live gh-pages has malformed <meta name="build"> ({live_raw!r}); '
            "refusing publish — gh-pages must be fixed by hand",
        )

    live_ver = live_raw.split("+", 1)[0]
    is_live_preview = any(p != "" for p in parser.previews)

    if mode == "preview":
        if is_live_preview:
            return (
                True,
                f"version check ok: replacing live preview ({live_ver}) with preview {target}",
            )
        if cmp_semver(target, live_ver) < 0:
            return (
                False,
                f"refusing to replace live gh-pages release {live_ver} with older preview {target}",
            )
        return (
            True,
            f"version check ok: publishing preview {target} over live release {live_ver}",
        )

    if cmp_semver(target, live_ver) < 0:
        return (
            False,
            f"refusing to replace live gh-pages version {live_ver} with older release {target}",
        )
    return True, f"version check ok: publishing {target} over live {live_ver}"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Verify live gh-pages version before publishing.")
    ap.add_argument(
        "--mode",
        choices=("release", "preview"),
        default="release",
        help="Publish mode: 'release' refuses downgrades over any live version; "
        "'preview' allows replacing live previews of any version but refuses downgrading a live release.",
    )
    ap.add_argument("target", help="Workspace version about to be published (SemVer).")
    ap.add_argument(
        "html_file",
        nargs="?",
        default="-",
        help="Path to live gh-pages index.html, or '-' to read from stdin (default).",
    )
    args = ap.parse_args(argv)

    if args.html_file == "-":
        live_html = sys.stdin.read()
    else:
        live_html = Path(args.html_file).read_text(encoding="utf-8")

    ok, msg = check_live_html(live_html, args.target, mode=args.mode)
    stream = sys.stdout if ok else sys.stderr
    print(msg, file=stream)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
