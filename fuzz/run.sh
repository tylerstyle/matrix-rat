#!/usr/bin/env bash
# Runs the fuzzers (fuzz/README.md), inside `nix-shell fuzz/shell.nix`:
#
#   fuzz/run.sh <target|all> <seconds> [--keep-going]
#   fuzz/run.sh --build        # build every target and run none (for fuzz/nightly.sh)
#
# Each target runs for <seconds>, starting from its seeds (fuzz/corpus/<target>/) and what
# earlier runs found (fuzz/work/<target>/, not in git), within a memory limit and a time
# limit per input. What it finds (a panic, an input that takes too long, too much memory)
# libFuzzer writes to fuzz/artifacts/<target>/; this script copies what is new into
# fuzz/regressions/<target>/, which the engine's tests replay on every run (and which
# then fail until the finding is fixed or named in engine/src/fuzz_regressions.rs).
#
# Without --keep-going a target stops at its first finding. With it, the target runs in
# a child process that is started again after each finding, so one run collects them all;
# it finds the same fault many times over, so of the cases that fail at one place (the
# file and line of the panic, what the target calls it in a line `finding: ...`, or the
# kind: a timeout, too much memory) only the smallest
# is kept, and none for a place a case in regressions/ already fails at. What an earlier
# run left in fuzz/artifacts/<target>/ is removed before the target runs again.
#
# A run that ends in failure must leave a case that fails again: one killed from outside,
# one that could not start (a flag, the build) or a fault that does not happen twice says
# nothing about the code, and is reported as a failed run.
# The exit status is 1 when anything new was found, 3 when a run failed like that (the
# new findings of the other targets are still kept and listed), 2 for a usage error.
set -euo pipefail

usage() {
  echo "usage: $(basename "$0") <target|all> <seconds> [--keep-going], or --build" >&2
  exit 2
}
keep_going=0
if [ "${1:-}" = --build ]; then
  [ $# = 1 ] || usage
  which=all
  seconds=
else
  [ $# -ge 2 ] || usage
  which=$1
  seconds=$2
  [ "${3:-}" = --keep-going ] && keep_going=1
  [ $# -le 3 ] || usage
  # At least a second: libFuzzer takes 0 as no limit at all.
  case "$seconds" in '' | *[!0-9]* | 0*) usage ;; esac
fi

cd "$(dirname "$0")/.."
command -v cargo-fuzz >/dev/null || {
  echo "$(basename "$0"): cargo-fuzz is missing: run it inside nix-shell fuzz/shell.nix" >&2
  exit 2
}

all=$(cd fuzz/fuzz_targets && ls -- *.rs | sed 's/\.rs$//')
if [ "$which" = all ]; then
  targets=$all
elif printf '%s\n' "$all" | grep -qx -- "$which"; then
  targets=$which
else
  echo "$(basename "$0"): no target $which (there are: $(echo $all))" >&2
  exit 2
fi

# The release build with the overflow and debug checks of a test build, without a
# sanitizer: nixpkgs' rustc brings no sanitizer runtimes (fuzz/README.md). Rust's own
# checks (bounds, slicing, overflow) and the assertions of each target are what find.
flags=(--fuzz-dir fuzz --release --debug-assertions --sanitizer none)
if [ "$which" = all ]; then
  cargo fuzz build "${flags[@]}"
else
  cargo fuzz build "${flags[@]}" "$which"
fi
[ -n "$seconds" ] || exit 0
bin_dir="${CARGO_TARGET_DIR:-fuzz/target}/$(rustc -vV | sed -n 's/^host: //p')/release"

# Where one case fails, in the limits of its target's run: the place of its panic (the
# engine's file and line), the kind of failure libFuzzer saw, or `passes`.
fails_at() {
  local out place
  out=$("$bin_dir/$1" -timeout="$timeout" -rss_limit_mb=2048 "$2" 2>&1) && { echo passes; return; }
  # A target whose one rule can be broken in many ways says which, in a line of its own.
  place=$(printf '%s\n' "$out" | grep -m1 '^finding: ' | cut -c10-200) || true
  [ -z "$place" ] || { echo "$place"; return; }
  # No panic (a timeout, too much memory) is a place too: grep finds nothing then.
  place=$(printf '%s\n' "$out" | grep -m1 -o 'panicked at [^ ]*' | sed 's/^panicked at //; s/:$//; s|^.*/engine/|engine/|') || true
  if [ -n "$place" ]; then echo "$place"
  elif printf '%s\n' "$out" | grep -q 'memory allocation of'; then echo "an allocation over the cap"
  elif printf '%s\n' "$out" | grep -q 'ERROR: libFuzzer: timeout'; then echo "a timeout"
  elif printf '%s\n' "$out" | grep -q 'ERROR: libFuzzer: out-of-memory'; then echo "out of memory"
  else echo "another failure"
  fi
}

found=()
failed=()
for target in $targets; do
  # Time per input: highlighting may legitimately take its time budget (and colours
  # nothing after it), pictures decode for longer; everything else is quick.
  case "$target" in
    images) timeout=10 max_len=65536 ;;
    # Twelve small frames at most, made twice over; and a second is all they are given.
    animation) timeout=5 max_len=65536 ;;
    highlight) timeout=5 max_len=16384 ;;
    syntax_pack) timeout=5 max_len=65536 ;;
    addresses) timeout=2 max_len=4096 ;;
    # A string of at most 166 characters, and a small picture.
    blurhash) timeout=2 max_len=4096 ;;
    keys | osc11) timeout=2 max_len=256 ;;
    # A frame after each of at most eighty events (MOST_BYTES in engine/src/app/random.rs).
    app_events) timeout=5 max_len=244 ;;
    *) timeout=2 max_len=65536 ;;
  esac
  options=(
    -max_total_time="$seconds" -timeout="$timeout" -max_len="$max_len"
    -rss_limit_mb=2048 -malloc_limit_mb=512 -print_final_stats=1
  )
  [ $keep_going = 0 ] || options+=(-fork=1 -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1)
  # Only this run's cases explain how it ended.
  rm -rf -- "fuzz/artifacts/$target"
  mkdir -p "fuzz/work/$target" "fuzz/artifacts/$target" "fuzz/regressions/$target"
  echo "== $target: $seconds s (log: fuzz/work/$target.log)"
  status=0
  cargo fuzz run "${flags[@]}" "$target" "fuzz/work/$target" "fuzz/corpus/$target" -- \
    "${options[@]}" >"fuzz/work/$target.log" 2>&1 || status=$?
  # The last count of runs (of the child processes, with --keep-going), and the first
  # failure.
  { grep -E '^#[0-9]+: cov|^Done [0-9]+ runs' "fuzz/work/$target.log" | tail -1
    grep -m1 'ERROR: libFuzzer' "fuzz/work/$target.log"; } | sed 's/^/   /' || true
  # The places the kept cases fail at, then the new cases, smallest first.
  known=$'\n'
  for kept in fuzz/regressions/"$target"/*; do
    [ -f "$kept" ] && known+="$(fails_at "$target" "$kept")"$'\n'
  done
  failing=0
  new=0
  while read -r _ artifact; do
    name=$(basename "$artifact")
    case "$name" in crash-* | timeout-* | oom-* | leak-* | slow-unit-*) ;; *) continue ;; esac
    place=$(fails_at "$target" "$artifact")
    [ "$place" = passes ] && continue
    failing=$((failing + 1))
    [ -e "fuzz/regressions/$target/$name" ] && continue
    case "$known" in *$'\n'"$place"$'\n'*) continue ;; esac
    known+="$place"$'\n'
    new=$((new + 1))
    cp -- "$artifact" "fuzz/regressions/$target/$name"
    found+=("fuzz/regressions/$target/$name  ($place)")
  done < <(find fuzz/artifacts/"$target" -maxdepth 1 -type f -printf '%s %p\n' | sort -n)
  if [ "$status" != 0 ] && [ $failing = 0 ]; then
    echo "   the fuzzer ended with status $status, and no case of this run fails again: see the log" >&2
    failed+=("$target  (fuzz/work/$target.log)")
  elif [ "$status" != 0 ] && [ $new = 0 ] && [ $keep_going = 0 ]; then
    echo "   it stopped at a fault a case in fuzz/regressions/$target/ shows (--keep-going looks past it)"
  fi
done

if [ ${#found[@]} -gt 0 ]; then
  echo "New findings (replay one with: cargo fuzz run --fuzz-dir fuzz ${flags[*]:2} <target> <file>):"
  printf '  %s\n' "${found[@]}"
fi
if [ ${#failed[@]} -gt 0 ]; then
  echo "These runs failed, and no case of theirs fails again (nothing is known of them):" >&2
  printf '  %s\n' "${failed[@]}" >&2
  exit 3
fi
[ ${#found[@]} = 0 ] || exit 1
echo "Nothing new found."
