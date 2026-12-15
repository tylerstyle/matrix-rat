#!/usr/bin/env python3
"""Generates precompressed Brotli (.br) and Zstandard (.zst) sidecars for web/dist.

Used by `.forgejo/workflows/release.yml` (and opt-in locally; omitted from trunk's
post_build hook so local dev/smoke builds never pay ~60 s of brotli -q 11 per cycle).

- Writes `<file>.br` (`brotli -q 11`) and `<file>.zst` (`zstd -19`, window <= 8 MiB per
  RFC 9659) for every compressible runtime asset in `dist/` (wasm, js, css, html,
  webmanifest, and `fonts/LICENSE`). Skips already-compressed `.woff2`/`.png` and
  metadata (`SHA256SUMS`, `.nojekyll`).
- Validates every `.zst` frame header declares a window <= 8 MiB before committing.
- Never echoes host paths in error output.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_dist


class PrecompressError(Exception):
    """Error carrying only relative paths and failure kinds."""


def _require_tool(name: str) -> str:
    found = shutil.which(name)
    if not found:
        raise PrecompressError(f"required compression tool not found in PATH: {name}")
    return found


def _compress_one(
    dist_dir: Path,
    rel: str,
    *,
    brotli_bin: str,
    zstd_bin: str,
    brotli_quality: int,
    zstd_level: int,
) -> tuple[int, int, int]:
    src = dist_dir / rel
    raw_size = src.stat().st_size

    br_dst = dist_dir / f"{rel}.br"
    br_tmp = dist_dir / f"{rel}.br.tmp.{os.getpid()}"
    try:
        res = subprocess.run(
            [brotli_bin, f"-q", str(brotli_quality), "-f", "-o", str(br_tmp), str(src)],
            capture_output=True,
            check=False,
        )
        if res.returncode != 0 or not br_tmp.is_file():
            raise PrecompressError(f"brotli compression failed for {rel}")
        os.replace(br_tmp, br_dst)
    finally:
        if br_tmp.exists():
            br_tmp.unlink(missing_ok=True)

    zst_dst = dist_dir / f"{rel}.zst"
    zst_tmp = dist_dir / f"{rel}.zst.tmp.{os.getpid()}"
    try:
        res = subprocess.run(
            [
                zstd_bin,
                f"-{zstd_level}",
                "--no-check",
                "-q",
                "-f",
                "-o",
                str(zst_tmp),
                str(src),
            ],
            capture_output=True,
            check=False,
        )
        if res.returncode != 0 or not zst_tmp.is_file():
            raise PrecompressError(f"zstd compression failed for {rel}")
        try:
            window = check_dist.zstd_window_bytes(zst_tmp.read_bytes())
        except ValueError as exc:
            raise PrecompressError(f"invalid zstd frame produced for {rel}: {exc}") from exc
        if window > check_dist.MAX_ZSTD_WINDOW_BYTES:
            raise PrecompressError(
                f"zstd window for {rel} exceeds 8 MiB browser limit ({window} bytes)"
            )
        os.replace(zst_tmp, zst_dst)
    finally:
        if zst_tmp.exists():
            zst_tmp.unlink(missing_ok=True)

    return raw_size, br_dst.stat().st_size, zst_dst.stat().st_size


def precompress_dist(
    dist_dir: Path,
    *,
    brotli_quality: int = 11,
    zstd_level: int = 19,
) -> list[str]:
    """Generates `.br` and `.zst` sidecars in `dist_dir`; returns summary lines."""
    if not dist_dir.is_dir():
        raise PrecompressError("dist directory does not exist")
    if not (0 <= brotli_quality <= 11):
        raise PrecompressError(f"invalid brotli quality: {brotli_quality}")
    if not (1 <= zstd_level <= 19):
        raise PrecompressError(
            f"zstd level must be 1..=19 to keep window <= 8 MiB (got {zstd_level})"
        )

    brotli_bin = _require_tool("brotli")
    zstd_bin = _require_tool("zstd")

    files, walk_errors = check_dist.collect_files(dist_dir)
    if walk_errors:
        raise PrecompressError("; ".join(walk_errors))

    targets = [
        rel
        for rel in files
        if not rel.endswith(check_dist.PRECOMPRESS_SUFFIXES)
        and check_dist.is_compressible_asset(rel)
    ]
    if not targets:
        raise PrecompressError("no compressible assets found in dist")

    report: list[str] = []
    for rel in targets:
        raw_size, br_size, zst_size = _compress_one(
            dist_dir,
            rel,
            brotli_bin=brotli_bin,
            zstd_bin=zstd_bin,
            brotli_quality=brotli_quality,
            zstd_level=zstd_level,
        )
        report.append(
            f"  {rel}: raw={raw_size} br={br_size} ({br_size * 100.0 / raw_size:.1f}%) "
            f"zst={zst_size} ({zst_size * 100.0 / raw_size:.1f}%)"
        )
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=Path, help="built dist directory to precompress")
    parser.add_argument(
        "--brotli-quality",
        type=int,
        default=11,
        help="brotli quality 0..11 (default: 11)",
    )
    parser.add_argument(
        "--zstd-level",
        type=int,
        default=19,
        help="zstd level 1..19 (default: 19; never --ultra/--long)",
    )
    args = parser.parse_args(argv)
    try:
        report = precompress_dist(
            args.dist,
            brotli_quality=args.brotli_quality,
            zstd_level=args.zstd_level,
        )
    except PrecompressError as exc:
        print(f"precompress: FAIL: {exc}", file=sys.stderr)
        return 1
    for line in report:
        print(line)
    print(f"precompress: ok ({len(report)} files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
