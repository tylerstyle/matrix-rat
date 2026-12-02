#!/bin/sh
# Runs a command as the unprivileged user `builder`, in ~builder/src, with nothing of the
# job's environment. Every step of a Forgejo job runs as root with the job's automatic
# token in its environment, and that token may push and make releases; so code from crates
# (build scripts, proc-macros, tests) runs only through here, where it cannot reach the
# token and has no privileges.
#
#   .forgejo/as-builder.sh setup                 root: makes the user, copies the source to ~/src
#   .forgejo/as-builder.sh none-left             fails if a process of builder still runs
#   .forgejo/as-builder.sh [NAME=value…] cmd…    runs cmd in ~builder/src as builder
#
# The runner keeps its step files in /run/act world-writable (envs.txt and pathcmd.txt are
# what the NEXT step, as root and with the token, gets as environment and PATH; forgejo-runner
# 13.2.2, act/runner/step.go). So every call first makes that folder root's only and checks
# that builder can write none of them, and no process of builder outlives a call: between
# calls, nothing of builder runs while root steps read or write anything.
set -eu
home=/home/builder

as_builder() {
  setpriv --reuid=builder --regid=builder --init-groups --no-new-privs \
    --inh-caps=-all --bounding-set=-all --reset-env -- "$@"
}

# Whether a process of builder still runs. A zombie does not count (nothing runs in it): the
# job container's first process (tail -f /dev/null) reaps no child, so a killed process whose
# parent is gone stays a zombie of builder's until the job ends.
alive() {
  ps -u builder -o stat= 2>/dev/null | grep -q -v '^[[:space:]]*Z'
}

# Ends every process of builder (again for any that forked meanwhile) until none is left.
stop() {
  i=0
  while alive; do
    pkill -KILL -u builder 2>/dev/null || true
    i=$((i + 1))
    if [ "$i" -gt 100 ]; then
      echo "as-builder: processes of builder do not end" >&2
      exit 1
    fi
    sleep 0.1
  done
}

# Makes a folder root's only, unless it is a system folder.
private() {
  case "$1" in
    / | /tmp | /var | /var/tmp | /run | /var/run | /home | /root | /usr | /etc | /dev | /proc) ;;
    *) chmod 0700 "$1" ;;
  esac
}

# Makes the runner's step folders root's only and checks that builder can write none of the
# step files whose paths this step was given.
lock() {
  for f in "${GITHUB_ENV:-}" "${GITHUB_PATH:-}" "${GITHUB_OUTPUT:-}" "${GITHUB_STATE:-}" \
    "${GITHUB_STEP_SUMMARY:-}"; do
    if [ -n "$f" ]; then
      # The files' folder (act's workflow/) and act's own folder above it.
      private "$(dirname "$f")"
      private "$(dirname "$(dirname "$f")")"
    fi
  done
  for d in /run/act /var/run/act; do
    if [ -d "$d" ]; then
      chmod 0700 "$d"
    fi
  done
  if ! as_builder /bin/sh -c '
    for f in "$@"; do
      if [ -n "$f" ] && { [ -w "$f" ] || [ -e "$f" ]; }; then exit 1; fi
    done
    for d in /run/act /var/run/act; do
      if ls "$d" >/dev/null 2>&1; then exit 1; fi
    done' sh "${GITHUB_ENV:-}" "${GITHUB_PATH:-}" "${GITHUB_OUTPUT:-}" "${GITHUB_STATE:-}" \
    "${GITHUB_STEP_SUMMARY:-}"; then
    echo "as-builder: builder can reach the runner's step files" >&2
    exit 1
  fi
}

if [ "${1:-}" = none-left ]; then
  if alive; then
    echo "as-builder: a process of builder still runs" >&2
    exit 1
  fi
  exit 0
fi

if [ "${1:-}" = setup ]; then
  id builder >/dev/null 2>&1 || useradd --create-home --home-dir "$home" --shell /bin/sh builder
  stop
  rm -rf "$home/src"
  cp -a . "$home/src"
  chown -R builder:builder "$home"
  lock
  exit 0
fi

stop
lock
status=0
# The folder is entered as builder, not as root; env takes the NAME=value arguments.
as_builder /bin/sh -c '
  home=$1
  shift
  cd "$home/src" || exit 125
  exec env -i HOME="$home" USER=builder LOGNAME=builder LANG=C.UTF-8 \
    PATH="$home/.cargo/bin:/usr/local/bin:/usr/bin:/bin" CARGO_TERM_COLOR=never "$@"' \
  sh "$home" "$@" || status=$?
stop
exit "$status"
