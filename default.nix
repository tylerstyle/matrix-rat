# Builds matrix-rat with Nix, without flakes:
#
#   nix-build              # result/bin/matrix-rat
#   nix-env -if .          # install into your profile
#
# or in a NixOS / home-manager configuration:
#
#   environment.systemPackages = [ (pkgs.callPackage /path/to/matrix-rat { }) ];
{ pkgs ? import <nixpkgs> { }, lib ? pkgs.lib, rustPlatform ? pkgs.rustPlatform }:
rustPlatform.buildRustPackage {
  pname = "matrix-rat";
  # One version for the workspace's crates (Cargo.toml, [workspace.package]).
  version = (lib.importTOML ./Cargo.toml).workspace.package.version;

  # Only what the build reads, so a 10 GB target/ directory is never copied: the app
  # (src/), the engine (engine/), and the files they build in or install. The browser's
  # crate (web/) is a member of the workspace, so cargo reads its manifest and sources,
  # but builds only the default members (the app and the engine); its page, fonts and
  # built files stay out.
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./engine
      ./web/Cargo.toml
      ./web/src
      ./themes
      ./contrib
      ./assets
    ];
  };
  cargoLock = {
    lockFile = ./Cargo.lock;
    # Crates from git (web/Cargo.toml): ratzilla's revision, until a crates.io release.
    outputHashes."ratzilla-0.3.1" = "sha256-eiMkqJ6qEzyGSIJGo8tJ/suEVESnesBxgBb/9kezT/w=";
  };

  # aws-lc-rs (TLS) and the bundled SQLite compile C code.
  nativeBuildInputs = with pkgs; [ pkg-config cmake perl ];
  # nixpkgs tells the -sys crates to link the system libraries instead of building
  # their bundled copies.
  # (zstd is used by the message search index.)
  buildInputs = [ pkgs.aws-lc pkgs.sqlite pkgs.zstd ];

  # The test suite runs in scripts/check.sh; skipping it here halves the build time.
  doCheck = false;

  # A launcher entry (it also makes matrix-rat a choice for `matrix:` links) and the icon:
  # in colour, and as a line drawing for places that want a symbolic one.
  postInstall = ''
    install -Dm644 contrib/matrix-rat.desktop $out/share/applications/matrix-rat.desktop
    install -Dm644 assets/icon.svg $out/share/icons/hicolor/scalable/apps/matrix-rat.svg
    for size in 64 128 256 512; do
      install -Dm644 assets/icon-$size.png \
        $out/share/icons/hicolor/''${size}x''${size}/apps/matrix-rat.png
    done
    install -Dm644 assets/icon-outline.svg \
      $out/share/icons/hicolor/symbolic/apps/matrix-rat-symbolic.svg
  '';

  meta = {
    description = "A mouse-friendly, themeable Matrix client for the terminal";
    homepage = "https://github.com/tylerstyle/matrix-rat";
    license = lib.licenses.asl20;
    mainProgram = "matrix-rat";
    platforms = lib.platforms.linux;
  };
}
