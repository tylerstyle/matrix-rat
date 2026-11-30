#!/usr/bin/env bash
# Builds a browser preview for GitHub Pages (default `/matrix-rat/`), runs the same
# version checks, post-build step, SHA256SUMS generation and publish checks as
# `.github/workflows/pages.yml`, and creates a LOCAL orphan commit on the `gh-pages`
# linked worktree. It NEVER pushes and NEVER calls `gh`: it records `origin/gh-pages`'s
# SHA at commit time and prints the exact `--force-with-lease` push command at the end
# (docs/WEB-PHASE-2.md §5).
#
# Usage:
#   web/publish-preview.sh                              # local build in web/shell.nix
#   web/publish-preview.sh --build-host <ssh-host>      # build on a remote Nix build host
#   web/publish-preview.sh --dist-only <dir>            # build & check only (no git commit)
#   web/publish-preview.sh --from-dist <dir>            # check & commit an existing dist dir
#
# Options:
#   --public-url URL    Public URL path (default: $MR_PUBLIC_URL or /matrix-rat/)
#   --worktree DIR      Target gh-pages linked worktree (default: $MR_PAGES_WORKTREE or
#                       <main-repo>/.claude/worktrees/gh-pages)
#   --build-host HOST   Build on a remote SSH host (default: $MR_BUILD_HOST if set)
#   --dist-only DIR     Write and check built files in DIR; do not touch any worktree
#   --from-dist DIR     Skip trunk build; verify and commit files from DIR
#   --no-nix            Run trunk directly instead of wrapping in `nix-shell web/shell.nix`
#   -h, --help          Show this help
#
# Remote build cache (`--build-host`):
#   Sources sync to `~/mr-preview/src/<worktree>` and share `~/mr-preview/target`.
#   Clean the whole remote cache in one command:
#     ssh <ssh-host> 'rm -rf ~/mr-preview'
set -euo pipefail

usage() {
  sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'
}

strip_trailing_slash() {
  local p="$1"
  while [ "$p" != "/" ] && [ "${p%/}" != "$p" ]; do
    p="${p%/}"
  done
  printf '%s' "$p"
}

reject_unsafe_tree() {
  local dir
  dir="$(strip_trailing_slash "$1")"
  local label="$2"
  if [ -L "$dir" ] || [ ! -d "$dir" ]; then
    echo "publish-preview: refusing non-directory or symlink ${label}: $dir" >&2
    exit 1
  fi
  if [ -n "$(find "$dir" \( -name .git -o -name .gitattributes -o -name .gitignore -o -name .gitmodules -o -name .lfsconfig \) -print -quit)" ]; then
    echo "publish-preview: refusing ${label} containing a git control path" >&2
    exit 1
  fi
  if [ -n "$(find "$dir" -mindepth 1 ! -type f ! -type d -print -quit)" ]; then
    echo "publish-preview: refusing ${label} containing symlinks or non-regular files" >&2
    exit 1
  fi
}

validate_dist_only() {
  local raw
  raw="$(strip_trailing_slash "$1")"
  if [ -L "$raw" ]; then
    echo "publish-preview: --dist-only cannot be a symlink: $raw" >&2
    exit 2
  fi
  local resolved
  resolved="$(python3 -I -c 'import pathlib, sys; print(pathlib.Path(sys.argv[1]).resolve())' "$raw")"
  if ! python3 -I -c '
import os, pathlib, sys

target = pathlib.Path(sys.argv[1])
repo = pathlib.Path(sys.argv[2]).resolve()
main = pathlib.Path(sys.argv[3]).resolve()
web = pathlib.Path(sys.argv[4]).resolve()
home = pathlib.Path(os.environ.get("HOME", "")).resolve() if os.environ.get("HOME") else None

if target == pathlib.Path("/") or (home is not None and target == home):
    sys.exit("refusing root or HOME as --dist-only")
for protected in (repo, main):
    if target == protected or target in protected.parents:
        sys.exit(f"refusing repository or ancestor path as --dist-only: {target}")
if target == web:
    sys.exit("refusing web/ directory itself as --dist-only")
if web in target.parents:
    if target.parent != web or not (target.name == "dist" or target.name.startswith("dist-")):
        sys.exit("inside web/, --dist-only may only target web/dist or web/dist-*")
' "$resolved" "$repo" "$main" "$web"; then
    exit 2
  fi

  if [ -e "$resolved" ]; then
    if [ ! -d "$resolved" ] || [ -L "$resolved" ]; then
      echo "publish-preview: --dist-only exists and is not a regular directory: $resolved" >&2
      exit 2
    fi
    if [ -n "$(find "$resolved" -name .git -print -quit)" ]; then
      echo "publish-preview: refusing --dist-only directory containing .git: $resolved" >&2
      exit 2
    fi
    if [ -n "$(find "$resolved" -mindepth 1 -maxdepth 1 -print -quit)" ]; then
      if [ ! -f "$resolved/index.html" ] || [ ! -f "$resolved/SHA256SUMS" ]; then
        echo "publish-preview: refusing non-empty --dist-only that is not a previous dist (missing index.html or SHA256SUMS): $resolved" >&2
        exit 2
      fi
    fi
  fi
  printf '%s\n' "$resolved"
}

validate_pages_worktree() {
  local raw
  raw="$(strip_trailing_slash "$1")"
  if [ -L "$raw" ] || [ ! -d "$raw" ]; then
    echo "publish-preview: --worktree must be an existing linked gh-pages worktree: $raw" >&2
    if git -C "$main" show-ref --verify --quiet refs/heads/gh-pages; then
      echo "  create it first with: git -C $main worktree add $raw gh-pages" >&2
    else
      echo "  create it first with: git -C $main worktree add --orphan -b gh-pages $raw" >&2
    fi
    exit 1
  fi
  local resolved
  resolved="$(cd "$raw" && pwd -P)"
  local porcelain
  porcelain="$(git -C "$main" worktree list --porcelain)"
  if ! printf '%s\n' "$porcelain" | python3 -I -c '
import pathlib, subprocess, sys

target = pathlib.Path(sys.argv[1]).resolve()
repo = pathlib.Path(sys.argv[2]).resolve()
main = pathlib.Path(sys.argv[3]).resolve()
branch = "refs/heads/gh-pages"

if target == main or target == repo:
    sys.exit("refusing main checkout or current source worktree as --worktree")

entries = []
cur = {}
for line in sys.stdin.read().splitlines():
    if not line.strip():
        if cur:
            entries.append(cur)
            cur = {}
        continue
    key, _, val = line.partition(" ")
    cur[key] = val
if cur:
    entries.append(cur)

# The first entry in git worktree list --porcelain is always the main checkout.
linked = entries[1:]
matched = None
for entry in linked:
    wt = entry.get("worktree")
    if wt and pathlib.Path(wt).resolve() == target:
        matched = entry
        break

if matched is None:
    sys.exit("path is not a linked worktree of this repository")

wt_branch = matched.get("branch", "")
if not wt_branch:
    # Unborn orphan worktree has no commit yet; check its symbolic HEAD directly.
    res = subprocess.run(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
         "-C", str(target), "symbolic-ref", "-q", "HEAD"],
        capture_output=True, text=True, check=False,
    )
    wt_branch = res.stdout.strip() if res.returncode == 0 else ""

if wt_branch != branch:
    sys.exit(f"linked worktree is on {wt_branch!r}, expected {branch!r}")
' "$resolved" "$repo" "$main"; then
    exit 1
  fi
  printf '%s\n' "$resolved"
}

web="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(git -C "$web" rev-parse --show-toplevel)"
main="$(cd "$(git -C "$web" rev-parse --path-format=absolute --git-common-dir)/.." && pwd -P)"

public_url="${MR_PUBLIC_URL:-/matrix-rat/}"
pages="${MR_PAGES_WORKTREE:-$main/.claude/worktrees/gh-pages}"
branch="gh-pages"
build_host="${MR_BUILD_HOST:-}"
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

if [[ ! "$public_url" =~ ^/([A-Za-z0-9._-]+/)*$ ]]; then
  echo "publish-preview: --public-url must match ^/([A-Za-z0-9._-]+/)*$ (got: $public_url)" >&2
  exit 2
fi
case "$public_url" in
  */./*|*/../*)
    echo "publish-preview: --public-url cannot contain '.' or '..' segments: $public_url" >&2
    exit 2 ;;
esac

# Validate target paths up front before doing any build work.
validated_dist_only=""
validated_pages=""
if [ -n "$dist_only" ]; then
  validated_dist_only="$(validate_dist_only "$dist_only")"
else
  validated_pages="$(validate_pages_worktree "$pages")"
fi

# 1. Check wasm-bindgen version pins before building.
python3 -I "$web/tools/check_versions.py" --repo "$repo"

# 2. Refuse uncommitted changes in inputs that affect the browser build so every preview
# traces cleanly to a commit (never "+dirty").
if [ -n "$(git -C "$repo" status --porcelain -- Cargo.toml Cargo.lock engine web themes contrib)" ]; then
  echo "publish-preview: uncommitted changes in web build inputs; commit first" >&2
  exit 1
fi

source_rev="$(git -C "$repo" rev-parse --short=7 HEAD)"
version="$(python3 -I -c '
import pathlib, sys, tomllib
data = tomllib.loads((pathlib.Path(sys.argv[1]) / "Cargo.toml").read_text(encoding="utf-8"))
print(data["workspace"]["package"]["version"])
' "$repo")"
[ -n "$version" ] || { echo "publish-preview: could not read workspace version" >&2; exit 1; }

cleanup_dirs=()
lock_ssh_pid=""
lock_in_fd_open=0
lock_out_fd_open=0
lock_acquired=0
remote_cache_size=""

sh_quote() {
  printf "'%s'" "${1//\'/\'\\\'\'}"
}

release_remote_lock() {
  local abort="${1:-0}"
  if [ "$lock_in_fd_open" -eq 1 ]; then
    exec 7>&-
    lock_in_fd_open=0
  fi
  if [ "$lock_out_fd_open" -eq 1 ]; then
    exec 6<&-
    lock_out_fd_open=0
  fi
  if [ -n "$lock_ssh_pid" ]; then
    if [ "$abort" -eq 1 ] && [ "$lock_acquired" -eq 0 ]; then
      kill -KILL "$lock_ssh_pid" 2>/dev/null || true
    elif [ "$abort" -eq 1 ] && [ "$lock_acquired" -eq 1 ]; then
      # Give the remote lock holder up to 15 s after stdin EOF to TERM/KILL the build
      # process group (build.pgid) and release ~/mr-preview/lock cleanly.
      local waited=0
      while kill -0 "$lock_ssh_pid" 2>/dev/null && [ "$waited" -lt 30 ]; do
        sleep 0.5
        waited=$((waited + 1))
      done
      if kill -0 "$lock_ssh_pid" 2>/dev/null; then
        kill -KILL "$lock_ssh_pid" 2>/dev/null || true
      fi
    fi
    wait "$lock_ssh_pid" 2>/dev/null || true
    lock_ssh_pid=""
    lock_acquired=0
  fi
}

print_remote_cache_note() {
  if [ -n "$build_host" ] && [ -z "$from_dist" ]; then
    if [ -n "$remote_cache_size" ]; then
      echo "Remote build cache on $build_host:~/mr-preview: $remote_cache_size (clean with: ssh $build_host 'rm -rf ~/mr-preview')"
    else
      echo "Remote build cache on $build_host:~/mr-preview (clean with: ssh $build_host 'rm -rf ~/mr-preview')"
    fi
  fi
}

cleanup() {
  release_remote_lock 1
  local d
  if [ "${#cleanup_dirs[@]}" -gt 0 ]; then
    for d in "${cleanup_dirs[@]}"; do
      if [ -n "$d" ] && [ -d "$d" ]; then
        rm -rf "$d"
      fi
    done
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

work_tmp=""

if [ -n "$from_dist" ]; then
  reject_unsafe_tree "$from_dist" "--from-dist"
  work_tmp="$(mktemp -d)"
  cleanup_dirs+=("$work_tmp")
  dist_dir="$work_tmp/dist"
  mkdir -p "$dist_dir"
  cp -a "$from_dist/." "$dist_dir/"
else
  if [ -n "$validated_dist_only" ]; then
    dist_dir="$validated_dist_only"
    mkdir -p "$dist_dir"
    find "$dist_dir" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
  else
    work_tmp="$(mktemp -d)"
    cleanup_dirs+=("$work_tmp")
    dist_dir="$work_tmp/dist"
    mkdir -p "$dist_dir"
  fi

  if [ -n "$build_host" ]; then
    slot="$(basename "$repo")"
    remote_dir="mr-preview/src/$slot"
    remote_run="mr-preview/run/$slot"
    lock_wait_secs=900
    lock_read_timeout=$((lock_wait_secs + 15))

    # Acquire ~/mr-preview/lock before uploading sources and hold it until after
    # dist-preview has been copied back so concurrent preview runs cannot race on
    # the same remote slot or shared target directory. Once locked, the holder writes
    # a random run/<slot>/holder.token; the remote build session writes build.pgid
    # (`<pgid> <starttime>`) and re-checks holder.token before building. On cleanup
    # (normal release, Ctrl-C, or dropped connection), the holder FIRST removes
    # holder.token, THEN verifies the recorded leader start time in /proc/<pgid>/stat
    # before signaling any surviving build process group (TERM, KILL after 10 s).
    lock_tmp="$(mktemp -d)"
    cleanup_dirs+=("$lock_tmp")
    mkfifo "$lock_tmp/in" "$lock_tmp/out"
    # shellcheck disable=SC2016
    lock_script='
set -euo pipefail
remote_run="$1"
lock_wait="$2"
pgid_file="$HOME/$remote_run/build.pgid"
token_file="$HOME/$remote_run/holder.token"
proc_starttime() {
  local pid="$1" stat rest
  [[ "$pid" =~ ^[0-9]+$ ]] || return 1
  [ -r "/proc/$pid/stat" ] || return 1
  IFS= read -r stat <"/proc/$pid/stat" || return 1
  rest="${stat##*) }"
  [ "$rest" != "$stat" ] || return 1
  local -a fields
  read -r -a fields <<< "$rest"
  local st="${fields[19]:-}"
  [[ "$st" =~ ^[0-9]+$ ]] && [ "${#st}" -le 20 ] || return 1
  printf "%s\n" "$st"
}
mkdir -p "$HOME/mr-preview"
mkdir -p -m 700 "$HOME/$remote_run"
exec 9>"$HOME/mr-preview/lock"
if ! flock -n 9; then
  echo "publish-preview: waiting up to ${lock_wait}s for preview build lock on remote host" >&2
  if ! flock -w "$lock_wait" 9; then
    echo TIMEOUT
    exit 1
  fi
fi
rm -f "$pgid_file" "$pgid_file".tmp.* "$token_file" "$token_file.tmp"
cleanup_build() {
  # Remove holder.token FIRST so a build session starting before writing build.pgid
  # sees no matching token after writing build.pgid and exits without building.
  rm -f "$token_file" "$token_file.tmp"
  if [ -f "$pgid_file" ]; then
    pgid=""
    start_time=""
    read -r pgid start_time _ <"$pgid_file" || true
    my_pgid="$(ps -o pgid= -p $$ | tr -d " " || true)"
    # Never 0 (our own group) or 1 (kill -- -1 = every process of this user), never
    # an overlong or non-numeric value; only signal if the recorded group leader
    # still has the exact /proc/<pgid>/stat field-22 start time.
    if [[ "$pgid" =~ ^[0-9]+$ ]] && [ "${#pgid}" -le 9 ] && [ "$pgid" -gt 1 ] \
      && [ "$pgid" != "$my_pgid" ] \
      && [[ "$start_time" =~ ^[0-9]+$ ]] && [ "${#start_time}" -le 20 ]; then
      cur_start="$(proc_starttime "$pgid" || true)"
      if [ -n "$cur_start" ] && [ "$cur_start" = "$start_time" ]; then
        kill -TERM -- "-$pgid" 2>/dev/null || true
        for _ in $(seq 1 20); do
          cur_start="$(proc_starttime "$pgid" || true)"
          if [ -n "$cur_start" ] && [ "$cur_start" != "$start_time" ]; then
            break
          fi
          kill -0 -- "-$pgid" 2>/dev/null || break
          sleep 0.5
        done
        cur_start="$(proc_starttime "$pgid" || true)"
        if { [ -z "$cur_start" ] || [ "$cur_start" = "$start_time" ]; } \
          && kill -0 -- "-$pgid" 2>/dev/null; then
          kill -KILL -- "-$pgid" 2>/dev/null || true
          sleep 0.2
        fi
      fi
    fi
    rm -f "$pgid_file"
  fi
  rm -f "$pgid_file".tmp.*
}
trap cleanup_build EXIT
trap "exit 0" HUP TERM INT
holder_token="$(od -An -tx1 -N16 /dev/urandom | tr -d "[:space:]")"
if [[ ! "$holder_token" =~ ^[0-9a-f]{32}$ ]]; then
  echo "publish-preview: failed to generate preview lock token" >&2
  exit 1
fi
printf "%s\n" "$holder_token" > "$token_file.tmp"
mv -f "$token_file.tmp" "$token_file"
printf "LOCKED %s\n" "$holder_token"
cat >/dev/null || true
'
    q_lock_script="$(sh_quote "$lock_script")"
    q_remote_run="$(sh_quote "$remote_run")"
    q_lock_wait="$(sh_quote "$lock_wait_secs")"
    (
      # Ignore SIGINT/SIGTERM in the lock-holder SSH so Ctrl-C or group TERM lets
      # cleanup() send clean stdin EOF and wait for the remote holder to kill build.pgid
      # and release the lock.
      trap '' INT TERM
      # shellcheck disable=SC2029
      exec ssh -o BatchMode=yes -o ConnectTimeout=8 \
        -o ServerAliveInterval=30 -o ServerAliveCountMax=3 \
        "$build_host" \
        "bash -c $q_lock_script -- $q_remote_run $q_lock_wait"
    ) <"$lock_tmp/in" >"$lock_tmp/out" &
    lock_ssh_pid=$!
    exec 7>"$lock_tmp/in"
    lock_in_fd_open=1
    exec 6<"$lock_tmp/out"
    lock_out_fd_open=1
    lock_ack=""
    holder_token=""
    read_rc=0
    read -r -t "$lock_read_timeout" -u 6 lock_ack holder_token || read_rc=$?
    if [ "$lock_ack" = "TIMEOUT" ] || [ "$read_rc" -gt 128 ]; then
      echo "publish-preview: another preview build holds ~/mr-preview/lock on $build_host for 15 min; if none runs, check 'ssh $build_host \"pgrep -u \\\$USER -a cargo\"' or kill the stale lock holder" >&2
      exit 1
    fi
    if [ "$lock_ack" != "LOCKED" ] || [[ ! "$holder_token" =~ ^[0-9a-f]{32}$ ]]; then
      echo "publish-preview: failed to acquire preview build lock on $build_host" >&2
      exit 1
    fi
    lock_acquired=1

    printf -v q_remote_dir '%q' "$remote_dir"
    # shellcheck disable=SC2029
    ssh -o BatchMode=yes -o ConnectTimeout=8 "$build_host" "mkdir -p -- $q_remote_dir" 6<&- 7>&-
    rsync -a --delete \
      --exclude /target \
      --exclude /.git \
      --exclude /.claude \
      --exclude /result \
      --exclude /web/dist \
      --exclude '/web/dist-*' \
      "$repo/" "$build_host:$remote_dir/" 6<&- 7>&-

    printf -v remote_args '%q ' "$remote_dir" "$remote_run" "$public_url" "$source_rev" "$holder_token"
    # shellcheck disable=SC2029
    ssh -o BatchMode=yes "$build_host" "bash -s -- $remote_args" 6<&- 7>&- <<'REMOTE'
set -euo pipefail
remote_dir="$1"
remote_run="$2"
public_url="$3"
source_rev="$4"
expected_token="$5"
proc_starttime() {
  local pid="$1" stat rest
  [[ "$pid" =~ ^[0-9]+$ ]] || return 1
  [ -r "/proc/$pid/stat" ] || return 1
  IFS= read -r stat <"/proc/$pid/stat" || return 1
  rest="${stat##*) }"
  [ "$rest" != "$stat" ] || return 1
  local -a fields
  read -r -a fields <<< "$rest"
  local st="${fields[19]:-}"
  [[ "$st" =~ ^[0-9]+$ ]] && [ "${#st}" -le 20 ] || return 1
  printf '%s\n' "$st"
}
repo_root="$HOME/$remote_dir"
cd "$repo_root/web"
mkdir -p -m 700 "$HOME/$remote_run"
pgid_file="$HOME/$remote_run/build.pgid"
token_file="$HOME/$remote_run/holder.token"
my_pgid="$(ps -o pgid= -p $$ | tr -d ' ')"
my_start="$(proc_starttime "$my_pgid")"
my_record="$my_pgid $my_start"
if [ ! -f "$token_file" ] || [ "$(cat "$token_file" 2>/dev/null || true)" != "$expected_token" ]; then
  echo "publish-preview: lock holder token missing or mismatched before recording build.pgid" >&2
  exit 75
fi
printf '%s\n' "$my_record" > "$pgid_file.tmp.$$"
mv -f "$pgid_file.tmp.$$" "$pgid_file"
if [ -n "${PUBLISH_PREVIEW_TEST_PAUSE_DIR:-}" ] && [ -d "$PUBLISH_PREVIEW_TEST_PAUSE_DIR" ]; then
  : > "$PUBLISH_PREVIEW_TEST_PAUSE_DIR/pgid-written"
  for _ in $(seq 1 100); do
    [ -e "$PUBLISH_PREVIEW_TEST_PAUSE_DIR/resume" ] && break
    sleep 0.05
  done
fi
if [ ! -f "$token_file" ] || [ "$(cat "$token_file" 2>/dev/null || true)" != "$expected_token" ]; then
  if [ -f "$pgid_file" ] && [ "$(cat "$pgid_file" 2>/dev/null || true)" = "$my_record" ]; then
    rm -f "$pgid_file"
  fi
  echo "publish-preview: lock holder token missing or mismatched after recording build.pgid" >&2
  exit 75
fi
unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY
export XDG_RUNTIME_DIR="$HOME/$remote_run"
export CARGO_TARGET_DIR="$HOME/mr-preview/target"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
trunk_cache="$(mktemp -d)"
cleanup_remote_build() {
  rm -rf "$trunk_cache"
  if [ -f "$pgid_file" ] && [ "$(cat "$pgid_file" 2>/dev/null || true)" = "$my_record" ]; then
    rm -f "$pgid_file"
  fi
}
trap cleanup_remote_build EXIT
export TRUNK_OFFLINE=true
export TRUNK_SKIP_VERSION_CHECK=true
export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$repo_root=/src"
export MATRIX_RAT_BUILD_COMMIT="$source_rev"
export MATRIX_RAT_PREVIEW="$source_rev"
rm -rf dist-preview
printf -v q_public_url '%q' "$public_url"
printf -v q_repo_root '%q' "$repo_root"
printf -v q_trunk_cache '%q' "$trunk_cache"
nix-shell shell.nix --arg browser false --run \
  "python3 -I tools/check_versions.py --repo $q_repo_root --check-installed-wasm-opt && cargo fetch --locked && XDG_CACHE_HOME=$q_trunk_cache trunk build --offline=true --skip-version-check --release --cargo-profile web --locked --public-url $q_public_url --dist dist-preview"
if [ -n "$(find "$trunk_cache" -type f -print -quit)" ]; then
  echo "publish-preview: trunk wrote unexpected downloaded files into cache" >&2
  exit 1
fi
REMOTE
    rsync -a --delete "$build_host:$remote_dir/web/dist-preview/" "$dist_dir/" 6<&- 7>&-
    # shellcheck disable=SC2016
    remote_cache_size="$(ssh -o BatchMode=yes "$build_host" 'du -sh "$HOME/mr-preview" 2>/dev/null | cut -f1' 6<&- 7>&- || true)"
    release_remote_lock 0
  else
    unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY
    cargo_home="${CARGO_HOME:-$HOME/.cargo}"
    trunk_cache="$(mktemp -d)"
    cleanup_dirs+=("$trunk_cache")
    export TRUNK_OFFLINE=true
    export TRUNK_SKIP_VERSION_CHECK=true
    export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$repo=/src"
    export MATRIX_RAT_BUILD_COMMIT="$source_rev"
    export MATRIX_RAT_PREVIEW="$source_rev"
    if [ "$use_nix" -eq 1 ]; then
      printf -v q_repo '%q' "$repo"
      printf -v q_public_url '%q' "$public_url"
      printf -v q_dist_dir '%q' "$dist_dir"
      printf -v q_trunk_cache '%q' "$trunk_cache"
      (cd "$web" && nix-shell shell.nix --arg browser false --run \
        "python3 -I tools/check_versions.py --repo $q_repo --check-installed-wasm-opt && cargo fetch --locked && XDG_CACHE_HOME=$q_trunk_cache trunk build --offline=true --skip-version-check --release --cargo-profile web --locked --public-url $q_public_url --dist $q_dist_dir")
    else
      (
        cd "$web"
        python3 -I tools/check_versions.py --repo "$repo" --check-installed-wasm-opt
        cargo fetch --locked
        XDG_CACHE_HOME="$trunk_cache" trunk build --offline=true --skip-version-check --release --cargo-profile web --locked --public-url "$public_url" --dist "$dist_dir"
      )
    fi
    if [ -n "$(find "$trunk_cache" -type f -print -quit)" ]; then
      echo "publish-preview: trunk wrote unexpected downloaded files into cache" >&2
      exit 1
    fi
  fi
fi

# 3. Verify dist has no git control paths/symlinks/non-regular files, write .nojekyll +
# SHA256SUMS, and run the exact publish checks shared with pages.yml.
reject_unsafe_tree "$dist_dir" "dist"
python3 -I "$web/tools/check_dist.py" "$dist_dir" \
  --public-url "$public_url" \
  --expect-version "$version" \
  --expect-commit "$source_rev" \
  --expect-preview "$source_rev" \
  --forbid-path "$repo" \
  --write-sums
(cd "$dist_dir" && sha256sum -c --strict SHA256SUMS >/dev/null)

if [ -n "$validated_dist_only" ]; then
  echo "Preview build verified in $dist_dir (no worktree touched)."
  print_remote_cache_note
  exit 0
fi

# 4. Guard against downgrading a live gh-pages release with an older preview (live
# previews of any version may be replaced). Record origin/gh-pages's verified SHA for
# the --force-with-lease push command printed at the end.
origin_url="$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false -C "$main" remote get-url origin 2>/dev/null || true)"
remote_sha=""
if [ -n "$origin_url" ]; then
  check_git_dir="$(mktemp -d)"
  cleanup_dirs+=("$check_git_dir")
  g_check() {
    (cd "$main" && GIT_TERMINAL_PROMPT=0 git -c core.hooksPath=/dev/null -c core.fsmonitor=false --git-dir="$check_git_dir" "$@")
  }
  GIT_TERMINAL_PROMPT=0 git -c core.hooksPath=/dev/null -c core.fsmonitor=false init --bare -q "$check_git_dir"
  if ! ls_remote_out="$(g_check ls-remote --heads "$origin_url" "refs/heads/$branch")"; then
    echo "publish-preview: could not query origin/$branch to verify live version" >&2
    exit 1
  fi
  if [ -n "$ls_remote_out" ]; then
    remote_sha="$(printf '%s\n' "$ls_remote_out" | awk '{print $1}')"
    g_check fetch --depth=1 "$origin_url" "refs/heads/$branch:refs/remotes/origin/$branch"
    fetched_sha="$(g_check rev-parse "refs/remotes/origin/$branch")"
    if [ "$fetched_sha" != "$remote_sha" ]; then
      echo "publish-preview: origin/$branch changed between ls-remote ($remote_sha) and fetch ($fetched_sha); re-run" >&2
      exit 1
    fi
    if live_html="$(g_check show "refs/remotes/origin/$branch:index.html" 2>/dev/null)"; then
      printf '%s' "$live_html" | python3 -I "$web/tools/check_live_version.py" --mode preview "$version"
    fi
  fi
fi

# 5. Commit an orphan snapshot into the validated gh-pages linked worktree (never pushes).
reject_unsafe_tree "$dist_dir" "dist"

git_pages() {
  git -c core.hooksPath=/dev/null -c core.fsmonitor=false -C "$validated_pages" "$@"
}

find "$validated_pages" -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf -- {} +
cp -a "$dist_dir/." "$validated_pages/"

git_pages add -A
new_tree="$(git_pages write-tree)"
old_tree="$(git_pages rev-parse --verify -q 'HEAD^{tree}' 2>/dev/null || true)"
if [ -n "$old_tree" ] && [ "$old_tree" = "$new_tree" ]; then
  echo "$branch already has this exact build."
else
  commit_msg="matrix-rat web preview ${version} from ${source_rev} (public URL ${public_url})"
  new_commit="$(git_pages commit-tree "$new_tree" -m "$commit_msg")"
  git_pages update-ref "refs/heads/$branch" "$new_commit"
  git_pages reset -q --hard "$new_commit"
  echo "Committed orphan snapshot on $branch: $(git_pages log --oneline -1)"
fi

echo
if [ -z "$origin_url" ]; then
  echo "Not pushed (no 'origin' remote configured)."
elif [ -n "$remote_sha" ]; then
  echo "Not pushed. Recorded origin/$branch at commit time: $remote_sha"
  echo "To publish after verifying:"
  echo "  git -C $main push --force-with-lease=refs/heads/$branch:$remote_sha origin $branch"
else
  echo "Not pushed. First push (origin/$branch was absent at commit time):"
  echo "  git -C $main push origin $branch"
fi
print_remote_cache_note
