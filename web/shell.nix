# Tools for the browser's build (docs/developers/WEB-PHASE-2.md §5), all from nixpkgs. In web/:
#
#   nix-shell --run 'trunk build --release --cargo-profile web'
#   nix-shell --arg browser false ...     # without chromium and node (the headless check's)
#
# nixpkgs' rustc already has the wasm32-unknown-unknown std; lld links it. The
# wasm-bindgen CLI must be the exact version of the wasm-bindgen crate in Cargo.lock (and
# web/Cargo.toml's `=` pin, Trunk.toml's [tools]); binaryen's wasm-opt is version_133.
{ pkgs ? import <nixpkgs> { }, browser ? true }:
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    rustc
    cargo
    clippy
    rustfmt
    lld
    trunk
    wasm-bindgen-cli_0_2_130
    binaryen
    # tools/post_build.py, tools/precompress.py, tools/check_dist.py.
    python3
    brotli
    zstd
  ] ++ pkgs.lib.optionals browser [ chromium nodejs ffmpeg ];
}
