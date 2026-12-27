# The Node and Python of the image that the repository's checks run in (.forgejo/workflows/checks.yml,
# ubuntu-24.04: Node 18, Python 3.12), for the second run of the tool tests in scripts/check.sh: what
# the scripts use has to exist in both. From the last nixpkgs that has the two ready built, which
# stays as it is. When the checks get another image, this gets its versions.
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
[
  pkgs.nodejs_18
  pkgs.python312
]
