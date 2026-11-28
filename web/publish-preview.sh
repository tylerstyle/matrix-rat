#!/usr/bin/env bash
# Builds a browser preview for GitHub Pages (default `/matrix-rat/`), runs the same
# version checks, post-build step, SHA256SUMS generation and publish checks as
# `.github/workflows/pages.yml`, and creates a LOCAL orphan commit on the `gh-pages`
# worktree. It NEVER pushes and NEVER calls `gh`: it prints the exact fetch and
# `--force-with-lease` push commands at the end (docs/WEB-PHASE-2.md §5).
#
# Usage:
#   web/publish-preview.sh                              # local build in web/shell.nix
#   web/publish-preview.sh --build-host <ssh-host>      # build on a remote Nix build host
#   web/publish-preview.sh --dist-only <dir>            # build & check only (no git commit)
#   web/publish-preview.sh --from-dist <dir>            # check & commit an existing dist dir
#
# Options:
#   --public-url URL    Public URL path (default: $PUBLIC_URL or /matrix-rat/)
#   --worktree DIR      Target gh-pages worktree (default: $PAGES_WORKTREE or
#                       <main-repo>/.claude/worktrees/gh-pages)
#   --branch NAME       Target branch name (default: gh-pages)
#   --build-host HOST   Build on a remote SSH host (default: $BUILD_HOST if set)
#   --dist-only DIR     Write and check built files in DIR; do not touch any worktree
#   --from-dist DIR     Skip trunk build; verify and commit files from DIR
#   --no-nix            Run trunk directly instead of wrapping in `nix-shell web/shell.nix`
#   -h, --help          Show this help
set -euo pipefail

usage() {
  sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
}

web="$(cd "$(dirname "$0")" && pwd)"
repo="$(git -C "$web" rev-parse --show-toplevel)"
main="$(cd "$(git -C "$web" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"

public_url="${PUBLIC_URL:-/matrix-rat/}"
pages="${PAGES_WORKTREE:-$main/.claude/worktrees/gh-pages}"
branch="gh-pages"
build_host="${BUILD_HOST:-}"
dist_only=""
from_dist=""
use_nix=1

while [ $# -gt 0 ]; do
  case "$1" in
    --public-url)
      [ $# -ge 2 ] || { echo "publish-preview: --public-url requires a value" >&2; exit 2; }
      public_url="$2"; shift 2 ;;
    --worktree)
      [ $# -ge 2 ] || { echo "publish-preview: --worktree requires a path" >&2; exit 2; }
      pages="$2"; shift 2 ;;
    --branch)
      [ $# -ge 2 ] || { echo "publish-preview: --branch requires a name" >&2; exit 2; }
      branch="$2"; shift 2 ;;
    --build-host)
      [ $# -ge 2 ] || { echo "publish-preview: --build-host requires a host" >&2; exit 2; }
      build_host="$2"; shift 2 ;;
    --dist-only)
      [ $# -ge 2 ] || { echo "publish-preview: --dist-only requires a path" >&2; exit 2; }
      dist_only="$2"; shift 2 ;;
    --from-dist)
      [ $# -ge 2 ] || { echo "publish-preview: --from-dist requires a path" >&2; exit 2; }
      from_dist="$2"; shift 2 ;;
    --no-nix)
      use_nix=0; shift ;;
    -h|--help)
      usage; exit 0 ;;
    *)
      echo "publish-preview: unknown option: $1" >&2
      usage >&2
      exit 2 ;;
  esac
done

if [ -n "$dist_only" ] && [ -n "$from_dist" ]; then
  echo "publish-preview: --dist-only and --from-dist cannot be combined" >&2
  exit 2
fi

case "$public_url" in
  /*) ;;
  *) public_url="/$public_url" ;;
esac
case "$public_url" in
  */) ;;
  *) public_url="$public_url/" ;;
esac

# 1. Check wasm-bindgen version pins before building.
python3 "$web/tools/check_versions.py" --repo "$repo"

# 2. Refuse uncommitted changes in inputs that affect the browser build so every preview
# traces cleanly to a commit (never "+dirty").
if [ -n "$(git -C "$repo" status --porcelain -- Cargo.toml Cargo.lock engine web themes contrib)" ]; then
  echo "publish-preview: uncommitted changes in web build inputs; commit first" >&2
  exit 1
fi

source_rev="$(git -C "$repo" rev-parse --short=7 HEAD)"
version="$(python3 -c '
import pathlib, sys, tomllib
data = tomllib.loads((pathlib.Path(sys.argv[1]) / "Cargo.toml").read_text(encoding="utf-8"))
print(data["workspace"]["package"]["version"])
' "$repo")"
[ -n "$version" ] || { echo "publish-preview: could not read workspace version" >&2; exit 1; }

work_tmp=""
cleanup() {
  if [ -n "$work_tmp" ] && [ -d "$work_tmp" ]; then
    rm -rf "$work_tmp"
  fi
}
trap cleanup EXIT

if [ -n "$from_dist" ]; then
  [ -d "$from_dist" ] || { echo "publish-preview: --from-dist directory does not exist" >&2; exit 2; }
  work_tmp="$(mktemp -d)"
  dist_dir="$work_tmp/dist"
  cp -a "$from_dist/." "$dist_dir/"
else
  if [ -n "$dist_only" ]; then
    mkdir -p "$dist_only"
    dist_dir="$(cd "$dist_only" && pwd)"
    rm -rf "${dist_dir:?}"/* "${dist_dir:?}"/.[!.]* "${dist_dir:?}"/..?* 2>/dev/null || true
  else
    work_tmp="$(mktemp -d)"
    dist_dir="$work_tmp/dist"
    mkdir -p "$dist_dir"
  fi

  if [ -n "$build_host" ]; then
    slot="preview-$(basename "$repo")"
    remote_dir="mr-check/$slot"
    ssh -o BatchMode=yes -o ConnectTimeout=8 "$build_host" "mkdir -p $(printf %q "$remote_dir")"
    rsync -a --delete \
      --exclude /target \
      --exclude /.git \
      --exclude /.claude \
      --exclude /result \
      --exclude '/web/dist*' \
      "$repo/" "$build_host:$remote_dir/"

    ssh -o BatchMode=yes "$build_host" bash -s -- "$remote_dir" "$slot" "$public_url" "$source_rev" <<'REMOTE'
set -euo pipefail
remote_dir="$1"
slot="$2"
public_url="$3"
source_rev="$4"
cd "$HOME/$remote_dir/web"
mkdir -p -m 700 "$HOME/mr-check/run-$slot"
unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY
export XDG_RUNTIME_DIR="$HOME/mr-check/run-$slot"
export CARGO_TARGET_DIR="$HOME/mr-check/target-$slot"
held=""
for t in target-matrix-rat target-pool-2 target-pool-3; do
  exec 9>"$HOME/mr-check/lock-$t"
  if flock -n 9; then held="$t"; break; fi
done
if [ -z "$held" ]; then
  held=target-pool-3
  echo "publish-preview: waiting for build pool lock on remote host" >&2
  flock 9
fi
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
repo_root="$HOME/$remote_dir"
export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$repo_root=/src"
export MATRIX_RAT_BUILD_COMMIT="$source_rev"
export MATRIX_RAT_PREVIEW="$source_rev"
rm -rf dist-preview
nix-shell shell.nix --arg browser false --run \
  "trunk build --release --cargo-profile web --locked --public-url $(printf %q "$public_url") --dist dist-preview"
REMOTE
    rsync -a --delete "$build_host:$remote_dir/web/dist-preview/" "$dist_dir/"
  else
    unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY
    cargo_home="${CARGO_HOME:-$HOME/.cargo}"
    export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$repo=/src"
    export MATRIX_RAT_BUILD_COMMIT="$source_rev"
    export MATRIX_RAT_PREVIEW="$source_rev"
    trunk_cmd=(trunk build --release --cargo-profile web --locked --public-url "$public_url" --dist "$dist_dir")
    if [ "$use_nix" -eq 1 ]; then
      printf -v quoted_cmd '%q ' "${trunk_cmd[@]}"
      (cd "$web" && nix-shell shell.nix --arg browser false --run "$quoted_cmd")
    else
      (cd "$web" && "${trunk_cmd[@]}")
    fi
  fi
fi

# 3. Write .nojekyll + SHA256SUMS and run the exact publish checks shared with pages.yml.
python3 "$web/tools/check_dist.py" "$dist_dir" \
  --public-url "$public_url" \
  --expect-version "$version" \
  --expect-commit "$source_rev" \
  --expect-preview "$source_rev" \
  --forbid-path "$repo" \
  --write-sums
(cd "$dist_dir" && sha256sum -c --strict SHA256SUMS >/dev/null)

if [ -n "$dist_only" ]; then
  echo "Preview build verified in $dist_dir (no worktree touched)."
  exit 0
fi

# 4. Commit an orphan snapshot into the target gh-pages worktree (never pushes).
if [ ! -e "$pages/.git" ]; then
  if git -C "$main" show-ref --verify --quiet "refs/heads/$branch"; then
    git -C "$main" worktree add "$pages" "$branch"
  else
    git -C "$main" worktree add --orphan -b "$branch" "$pages"
  fi
fi

current_branch="$(git -C "$pages" branch --show-current)"
if [ "$current_branch" != "$branch" ]; then
  echo "publish-preview: worktree is on branch '$current_branch', expected '$branch'" >&2
  exit 1
fi

find "$pages" -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +
cp -a "$dist_dir/." "$pages/"

git -C "$pages" add -A
new_tree="$(git -C "$pages" write-tree)"
old_tree="$(git -C "$pages" rev-parse --verify -q 'HEAD^{tree}' 2>/dev/null || true)"
if [ -n "$old_tree" ] && [ "$old_tree" = "$new_tree" ]; then
  echo "$branch already has this exact build."
else
  commit_msg="matrix-rat web preview ${version} from ${source_rev} (public URL ${public_url})"
  new_commit="$(git -C "$pages" commit-tree "$new_tree" -m "$commit_msg")"
  git -C "$pages" update-ref "refs/heads/$branch" "$new_commit"
  git -C "$pages" reset -q --hard "$new_commit"
  echo "Committed orphan snapshot on $branch: $(git -C "$pages" log --oneline -1)"
fi

echo
echo "Not pushed. To publish after verifying:"
echo "  git -C $main fetch origin $branch"
echo "  old=\$(git -C $main rev-parse refs/remotes/origin/$branch)"
echo "  git -C $main push --force-with-lease=refs/heads/$branch:\"\$old\" origin $branch"
echo
echo "On the very first push (before origin/$branch exists):"
echo "  git -C $main push origin $branch"
