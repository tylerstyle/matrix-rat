#!/bin/sh
# Sets up the unprivileged build user (.forgejo/as-builder.sh) and installs the
# pinned Rust toolchain as that user via sha256-verified rustup-init.
# Extra arguments are passed to rustup-init (e.g. -c clippy -t wasm32-unknown-unknown).
set -eu

# rust-version in Cargo.toml, and the toolchain of scripts/check.sh's nix-shell.
RUST_VERSION="1.99.0"
RUSTUP_VERSION="1.29.3"
RUSTUP_SHA256="b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55"

sh .forgejo/as-builder.sh setup
init=$(mktemp)
trap 'rm -f "$init"' EXIT
curl -fsSL --proto '=https' --tlsv1.2 -o "$init" \
  "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/x86_64-unknown-linux-gnu/rustup-init"
printf '%s  %s\n' "$RUSTUP_SHA256" "$init" | sha256sum -c --quiet -
install -o builder -g builder -m 0755 "$init" /home/builder/rustup-init
rm -f "$init"
sh .forgejo/as-builder.sh /home/builder/rustup-init -y -q --no-modify-path --profile minimal \
  --default-toolchain "$RUST_VERSION" "$@"
