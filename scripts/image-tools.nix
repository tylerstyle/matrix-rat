# The Node and Python of the images that the repository's workflows run in, for the tool tests in
# scripts/check.sh: what the scripts use has to exist in all of them. From the last nixpkgs that has
# them ready built, which stays as it is. When a workflow gets another image, this gets its versions.
let
  nixpkgs = fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/b134951a4c9f3c995fd7be05f3243f8ecd65d798.tar.gz"; # 24.05
    sha256 = "0zydsqiaz8qi4zd63zsb2gij2p614cgkcaisnk11wjy3nmiq0x1s";
  };
  pkgs = import nixpkgs {
    config = { };
    overlays = [ ];
  };
in
{
  # .forgejo/workflows/checks.yml, and the most of release.yml: ubuntu-24.04.
  checks = [
    pkgs.nodejs_18
    pkgs.python312
  ];
  # The binaries of release.yml, which only .forgejo/release.py packs and uploads: ubuntu-22.04.
  binaries = pkgs.python310;
}
