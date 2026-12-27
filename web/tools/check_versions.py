#!/usr/bin/env python3
"""Checks that every wasm-bindgen pin in the repository names the same version.

Compares:
  1. Cargo.lock (the `wasm-bindgen` package version)
  2. web/Cargo.toml (exact `=` pin under `[target.'cfg(target_family = "wasm")'.dependencies]`)
  3. web/Trunk.toml (`[tools] wasm_bindgen`)
  4. web/shell.nix (`wasm-bindgen-cli_<major>_<minor>_<patch>`)
  5. Optional `--expect <version>` (e.g. `.forgejo/workflows/release.yml`'s WASM_BINDGEN_VERSION)

Optionally also checks `--expect-wasm-opt <version>` against `web/Trunk.toml`'s
`[tools] wasm_opt`, and with `--check-installed-wasm-opt` verifies that the `wasm-opt`
binary in PATH reports that same version.

Exits non-zero with a message naming every checked location on any mismatch, so a
`cargo update` cannot quietly produce a broken page (docs/developers/WEB-PHASE-2.md §5).
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from pathlib import Path


def lock_wasm_bindgen_version(lock_path: Path) -> str:
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    versions = [
        pkg["version"]
        for pkg in data.get("package", [])
        if pkg.get("name") == "wasm-bindgen" and isinstance(pkg.get("version"), str)
    ]
    if len(versions) != 1:
        raise ValueError(
            f"expected exactly 1 wasm-bindgen package in Cargo.lock, found {len(versions)}"
        )
    return versions[0]


def cargo_wasm_bindgen_pin(cargo_path: Path) -> str:
    data = tomllib.loads(cargo_path.read_text(encoding="utf-8"))
    targets = data.get("target", {})
    dep = None
    for cfg, table in targets.items():
        if "wasm" in cfg and isinstance(table, dict):
            deps = table.get("dependencies", {})
            if isinstance(deps, dict) and "wasm-bindgen" in deps:
                dep = deps["wasm-bindgen"]
                break
    if dep is None:
        raise ValueError("wasm-bindgen dependency not found under wasm target in web/Cargo.toml")
    if isinstance(dep, str):
        spec = dep
    elif isinstance(dep, dict) and isinstance(dep.get("version"), str):
        spec = dep["version"]
    else:
        raise ValueError("wasm-bindgen version spec in web/Cargo.toml is not a string")
    if not spec.startswith("="):
        raise ValueError(
            f"web/Cargo.toml must pin wasm-bindgen exactly with '=', found {spec!r}"
        )
    version = spec[1:].strip()
    if not version:
        raise ValueError("empty wasm-bindgen pin in web/Cargo.toml")
    return version


def trunk_tool_versions(trunk_path: Path) -> tuple[str, str]:
    data = tomllib.loads(trunk_path.read_text(encoding="utf-8"))
    tools = data.get("tools", {})
    wbg = tools.get("wasm_bindgen")
    wasm_opt = tools.get("wasm_opt")
    if not isinstance(wbg, str) or not wbg.strip():
        raise ValueError("[tools] wasm_bindgen missing in web/Trunk.toml")
    if not isinstance(wasm_opt, str) or not wasm_opt.strip():
        raise ValueError("[tools] wasm_opt missing in web/Trunk.toml")
    return wbg.strip(), wasm_opt.strip()


def shell_nix_wasm_bindgen_version(shell_nix_path: Path) -> str:
    text = shell_nix_path.read_text(encoding="utf-8")
    matches = sorted(set(re.findall(r"\bwasm-bindgen-cli_(\d+)_(\d+)_(\d+)\b", text)))
    if len(matches) != 1:
        raise ValueError(
            f"expected exactly 1 wasm-bindgen-cli_X_Y_Z attribute in web/shell.nix, found {len(matches)}"
        )
    return ".".join(matches[0])


def parse_wasm_opt_version(output: str) -> str:
    """Parses `wasm-opt --version` output (e.g. `wasm-opt version 133`) into `version_133`."""
    match = re.search(r"\bversion[ _](\d+)\b", output)
    if not match:
        raise ValueError(f"could not parse wasm-opt version from {output.strip()!r}")
    return f"version_{match.group(1)}"


def installed_wasm_opt_version(executable: str = "wasm-opt") -> str:
    try:
        result = subprocess.run(
            [executable, "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as exc:
        raise ValueError(f"could not run {executable} --version: {exc.strerror or exc}") from exc
    if result.returncode != 0:
        raise ValueError(f"{executable} --version exited with status {result.returncode}")
    combined = (result.stdout or "") + "\n" + (result.stderr or "")
    return parse_wasm_opt_version(combined)


def check_versions(
    repo_root: Path,
    expect_wbg: str | None = None,
    expect_wasm_opt: str | None = None,
    check_installed_wasm_opt: bool = False,
    wasm_opt_bin: str = "wasm-opt",
) -> tuple[bool, list[str]]:
    errors: list[str] = []
    found: dict[str, str] = {}

    sources = [
        ("Cargo.lock", lambda: lock_wasm_bindgen_version(repo_root / "Cargo.lock")),
        ("web/Cargo.toml", lambda: cargo_wasm_bindgen_pin(repo_root / "web" / "Cargo.toml")),
        ("web/Trunk.toml", lambda: trunk_tool_versions(repo_root / "web" / "Trunk.toml")[0]),
        ("web/shell.nix", lambda: shell_nix_wasm_bindgen_version(repo_root / "web" / "shell.nix")),
    ]
    for label, reader in sources:
        try:
            found[label] = reader()
        except (OSError, tomllib.TOMLDecodeError, ValueError) as exc:
            errors.append(f"{label}: {exc}")

    if expect_wbg is not None:
        found["workflow (--expect)"] = expect_wbg.strip()

    distinct = set(found.values())
    if errors or len(distinct) != 1:
        summary = ", ".join(f"{k}={v}" for k, v in found.items())
        if len(distinct) != 1 and found:
            errors.insert(0, f"wasm-bindgen version mismatch across pins: {summary}")
        elif found:
            errors.append(f"pins read so far: {summary}")

    wasm_opt_found: dict[str, str] = {}
    if expect_wasm_opt is not None or check_installed_wasm_opt:
        try:
            _, trunk_opt = trunk_tool_versions(repo_root / "web" / "Trunk.toml")
            wasm_opt_found["web/Trunk.toml"] = trunk_opt
        except (OSError, tomllib.TOMLDecodeError, ValueError) as exc:
            errors.append(f"web/Trunk.toml (wasm_opt): {exc}")
        if expect_wasm_opt is not None:
            wasm_opt_found["workflow (--expect-wasm-opt)"] = expect_wasm_opt.strip()
        if check_installed_wasm_opt:
            try:
                wasm_opt_found["installed wasm-opt"] = installed_wasm_opt_version(wasm_opt_bin)
            except ValueError as exc:
                errors.append(f"installed wasm-opt: {exc}")
        if len(set(wasm_opt_found.values())) > 1:
            summary = ", ".join(f"{k}={v}" for k, v in wasm_opt_found.items())
            errors.append(f"wasm-opt version mismatch: {summary}")

    if errors:
        return False, errors

    version = next(iter(distinct))
    places = ", ".join(found.keys())
    lines = [f"wasm-bindgen version ok: {version} ({places})"]
    if wasm_opt_found:
        opt_ver = next(iter(wasm_opt_found.values()))
        opt_places = ", ".join(wasm_opt_found.keys())
        lines.append(f"wasm-opt version ok: {opt_ver} ({opt_places})")
    return True, lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parent.parent.parent,
        help="repository root (default: inferred from script location)",
    )
    parser.add_argument(
        "--expect",
        default=None,
        help="expected wasm-bindgen version (e.g. workflow WASM_BINDGEN_VERSION)",
    )
    parser.add_argument(
        "--expect-wasm-opt",
        default=None,
        help="expected binaryen/wasm-opt version (e.g. workflow BINARYEN_VERSION)",
    )
    parser.add_argument(
        "--check-installed-wasm-opt",
        action="store_true",
        help="also verify that `wasm-opt --version` in PATH matches web/Trunk.toml",
    )
    args = parser.parse_args(argv)

    ok, messages = check_versions(
        args.repo,
        expect_wbg=args.expect,
        expect_wasm_opt=args.expect_wasm_opt,
        check_installed_wasm_opt=args.check_installed_wasm_opt,
    )
    stream = sys.stdout if ok else sys.stderr
    for line in messages:
        print(line, file=stream)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
