#!/bin/sh
# Runs a command as the unprivileged user `builder` in a Forgejo job container, with an
# environment of its own. Every step of a job runs as root and sees the automatic token
# (FORGEJO_TOKEN, GITHUB_TOKEN), which may push to the repository and make releases
# (measured on this Forgejo). Crate code (build scripts, proc-macros) and anything that
# fetches crates runs only through this: as another user it cannot read root's environment
# (/proc/<pid>/environ is the owner's), it starts with no token at all, and it cannot gain
# privileges (no setuid, no sudo).
#
#   .forgejo/as-builder.sh setup                 root: makes the user, copies the source to ~/src
#   .forgejo/as-builder.sh [NAME=value…] cmd…    runs cmd in ~builder/src as builder, with only
#                                                HOME, USER, PATH, LANG and the NAME=value given
set -eu
home=/home/builder
if [ "${1:-}" = setup ]; then
  id builder >/dev/null 2>&1 || useradd --create-home --home-dir "$home" --shell /bin/sh builder
  rm -rf "$home/src"
  cp -a . "$home/src"
  chown -R builder:builder "$home"
  exit 0
fi
cd "$home/src"
exec setpriv --reuid=builder --regid=builder --init-groups --no-new-privs --reset-env -- \
  env -i HOME="$home" USER=builder LOGNAME=builder LANG=C.UTF-8 \
  PATH="$home/.cargo/bin:/usr/local/bin:/usr/bin:/bin" CARGO_TERM_COLOR=never "$@"
