# The fuzzers' shell: the project's toolchain (../shell.nix, one nixpkgs for rustc,
# clippy and rustfmt) and cargo-fuzz from the same nixpkgs.
#
#   nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800'
#
# nixpkgs' rustc is a stable one: it has no sanitizer runtimes, so the fuzzers are built
# with `--sanitizer none` (fuzz/run.sh), and for that cargo-fuzz needs no nightly
# compiler and no nightly flag.
{ pkgs ? import <nixpkgs> { } }:
(import ../shell.nix { inherit pkgs; }).overrideAttrs (old: {
  nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.cargo-fuzz ];
})
