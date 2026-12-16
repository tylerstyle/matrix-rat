{ pkgs ? import <nixpkgs> { } }:
pkgs.mkShell {
  # The whole Rust toolchain comes from one nixpkgs, so rustc, clippy and rustfmt always
  # match (clippy from a different release than rustc fails with E0514). Plus what the C
  # dependencies need (aws-lc-rs for TLS, bundled SQLite) and the scripts/check.sh test
  # tools (python3, git, dbus for dbus-daemon, util-linux for flock, procps for ps) so
  # `nix-shell --pure --run scripts/check.sh` is self-contained.
  nativeBuildInputs = with pkgs; [
    rustc
    cargo
    clippy
    rustfmt
    cargo-deny
    pkg-config
    cmake
    perl
    gcc
    gnumake
    python3
    nodejs
    git
    dbus
    util-linux
    procps
    woff2
    brotli
    zstd
  ];
}
