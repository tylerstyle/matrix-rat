#!/usr/bin/env bash
# Every fuzz target, side by side, for a night (fuzz/README.md), inside
# `nix-shell fuzz/shell.nix`:
#
#   fuzz/nightly.sh <seconds> [<at once>]
#
# The fuzzing takes <seconds> in all; the build before it, and trying the found cases
# again after it, come on top. As many targets run at once as there are cores to spare
# (those the machine has, less those that are busy as it starts), or <at once>. When that
# is fewer than there are targets, they take turns, and each gets its share of the time.
# Each may take up to 2 GB of memory: on a machine with little of it, give <at once>.
#
# Each target is a run of fuzz/run.sh with --keep-going, which puts what is new into
# fuzz/regressions/<target>/ and keeps its logs in fuzz/work/. At the end comes a line
# for each target and the list of what was found.
#
# The exit status is that of run.sh: 0 for a quiet night, 1 when anything new was found,
# 2 for a usage error, 3 when the build failed or a run failed without a case that shows
# why. Stopped by a signal, it stops the build or its runs and ends with 130 or 143.
set -euo pipefail

usage() {
  echo "usage: $(basename "$0") <seconds> [<at once>]" >&2
  exit 2
}
{ [ $# -ge 1 ] && [ $# -le 2 ]; } || usage
limit=$1
case "$limit" in '' | *[!0-9]* | 0*) usage ;; esac
if [ $# = 2 ]; then
  at_once=$2
  case "$at_once" in '' | *[!0-9]* | 0*) usage ;; esac
else
  # The load of the last minute, rounded up: other work here keeps its cores.
  busy=0
  [ -r /proc/loadavg ] && busy=$(awk '{ print int($1 + 0.99) }' /proc/loadavg)
  at_once=$(($(nproc) - busy))
  [ "$at_once" -ge 1 ] || at_once=1
fi

cd "$(dirname "$0")/.."
mapfile -t targets < <(cd fuzz/fuzz_targets && ls -- *.rs | sed 's/\.rs$//')
count=${#targets[@]}
[ "$at_once" -le "$count" ] || at_once=$count
rounds=$(((count + at_once - 1) / at_once))
seconds=$((limit / rounds))
if [ "$seconds" -lt 1 ]; then
  echo "$(basename "$0"): $limit s are too few for $count targets, $at_once at once" >&2
  exit 2
fi

# The build and every run in a process group of its own, so that stopping this script stops
# what is under it as well.
set -m
declare -A target_of=() status_of=()
stop() {
  trap - INT TERM
  for pid in "${!target_of[@]}"; do
    kill -TERM -- "-$pid" 2>/dev/null || true
  done
  wait || true
  echo "$(basename "$0"): stopped" >&2
  exit "$1"
}
trap 'stop 130' INT
trap 'stop 143' TERM

# Waits for one run to end and writes down how.
reap() {
  local pid='' status=0
  wait -n -p pid "${!target_of[@]}" || status=$?
  status_of[${target_of[$pid]}]=$status
  unset "target_of[$pid]"
}

# One build for all, so that no run waits for another's.
fuzz/run.sh --build </dev/null &
target_of[$!]=--build
reap
case "${status_of[--build]}" in
  0) ;;
  2) exit 2 ;;
  *)
    echo "$(basename "$0"): the targets could not be built" >&2
    exit 3
    ;;
esac

echo "$count targets, $at_once at once, $seconds s each: done in about $((seconds * rounds / 60 + 1)) minutes"
mkdir -p fuzz/work
started=$SECONDS

for target in "${targets[@]}"; do
  [ ${#target_of[@]} -lt "$at_once" ] || reap
  fuzz/run.sh "$target" "$seconds" --keep-going >"fuzz/work/$target.night" 2>&1 </dev/null &
  target_of[$!]=$target
done
while [ ${#target_of[@]} -gt 0 ]; do reap; done
trap - INT TERM

found=()
failed=0
echo
for target in "${targets[@]}"; do
  out=fuzz/work/$target.night
  # The last count libFuzzer gave: "#123: cov: ..." or "Done 123 runs in 60 second(s)".
  runs=$(sed -n -E 's/^ *#([0-9]+): cov.*/\1/p; s/^ *Done ([0-9]+) runs.*/\1/p' "$out" | tail -1)
  mapfile -t new < <(sed -n -E "s|^  (fuzz/regressions/$target/.*)|\1|p" "$out")
  case "${status_of[$target]}" in
    0) says="nothing new" ;;
    1) says="${#new[@]} NEW" ;;
    *)
      says="FAILED: see fuzz/work/$target.log and $out"
      failed=$((failed + 1))
      ;;
  esac
  found+=("${new[@]}")
  printf '  %-18s %12s runs  %s\n' "$target" "${runs:-?}" "$says"
done
echo
took=$(((SECONDS - started + 59) / 60))
if [ ${#found[@]} = 0 ] && [ "$failed" = 0 ]; then
  echo "A quiet night: $count targets in $took minutes, nothing new found."
  exit 0
fi
echo "$count targets in $took minutes: ${#found[@]} new findings, $failed failed runs."
if [ ${#found[@]} -gt 0 ]; then
  echo "New (each fails the engine's tests until it is fixed, or named in OPEN):"
  printf '  %s\n' "${found[@]}"
fi
[ "$failed" = 0 ] || exit 3
exit 1
