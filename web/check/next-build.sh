#!/usr/bin/env bash
# A second build of the page as another version, for the headless check's update from one
# build to the next (check/smoke.sh with SMOKE_NEXT). The workspace is copied into a
# temporary directory, its version there gets "-next" (1.2.0 -> 1.2.0-next), and trunk
# builds that copy into <dir>. Nothing in the checkout changes; the build reuses the
# checkout's target directory (or CARGO_TARGET_DIR), so only the workspace's own crates
# are built again.
#
#   nix-shell --run 'check/next-build.sh <dir>'
set -euo pipefail
[ $# -eq 1 ] || { echo "usage: check/next-build.sh <dir>" >&2; exit 2; }
out="$(realpath -m "$1")"
cd "$(dirname "$0")/../.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tar --exclude=./target --exclude=./.git --exclude=./.claude --exclude=./result \
  --exclude=./web/dist -cf - . | tar -xf - -C "$work"
# The first `version = "…"` of the workspace's Cargo.toml is [workspace.package]'s (each
# crate takes it with `version.workspace = true`). Cargo.lock follows it: no --locked.
sed -i -E '0,/^version = "([^"]+)"/s//version = "\1-next"/' "$work/Cargo.toml"
grep -q '^version = ".*-next"' "$work/Cargo.toml" || { echo "next-build: no version found" >&2; exit 1; }
cd "$work/web"
trunk build --release --cargo-profile web --dist "$out"
