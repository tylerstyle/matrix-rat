# Installing matrix-rat

Every way to get matrix-rat onto your machine, keep it up to date, and take it off again.

| You have | Take |
|---|---|
| no wish to install anything | [the browser app](#in-the-browser) |
| NixOS or Nix | [the NUR](#nix-from-the-nur) (prebuilt) |
| another Linux on x86-64 or ARM64 | [the ready-made binary](#a-ready-made-binary) |
| Rust, and some patience | [Cargo](#with-cargo) |
| Windows | [WSL](#on-windows-with-wsl) |

matrix-rat is made for Linux and tested there. Notifications with pictures, following dark and
light, and the keyring need a Linux desktop. The rest should build wherever there are Rust and a
terminal, but nobody has tested that.

You need a Matrix account that exists already: matrix-rat does not register new ones.

## In the browser

Open **[tergelius.de/matrix-rat/app](https://tergelius.de/matrix-rat/app/)** and log in, or look
around [without an account](https://tergelius.de/matrix-rat/app/?demo). On a phone, add it to the
home screen. [BROWSER.md](BROWSER.md) has the details.

## A ready-made binary

For Linux with glibc 2.35 or newer: Ubuntu 22.04, Debian 12, Fedora 36 and later. Download the
`.tar.gz` for your machine and the `.sha256` next to it from the
[releases page](https://git.tergelius.de/tylerstyle/matrix-rat/releases) (the same files are on
[GitHub](https://github.com/tylerstyle/matrix-rat/releases)). Then, in the download folder:

```sh
f=matrix-rat-1.9.7-x86_64-unknown-linux-gnu   # the archive you downloaded, without .tar.gz
sha256sum -c $f.tar.gz.sha256                 # the file is the one that was built
tar -xzf $f.tar.gz
install -Dm755 $f/matrix-rat ~/.local/bin/matrix-rat
```

The archive for ARM64 ends in `aarch64-unknown-linux-gnu`. If your shell does not find `matrix-rat`
afterwards, `~/.local/bin` is not on your `PATH` yet.

## Nix, from the NUR

matrix-rat is in the [Nix User Repository](https://nur.nix-community.org) as
`nur.repos.tylerstyle.matrix-rat`. A binary cache serves it for the `nixos-unstable` and
`nixpkgs-unstable` channels, so nothing is compiled.

```nix
# configuration.nix
{ pkgs, ... }:
let
  nur-tylerstyle = import (builtins.fetchTarball
    "https://github.com/tylerstyle/nur-packages/archive/main.tar.gz") { inherit pkgs; };
in {
  nix.settings = {
    extra-substituters = [ "https://tylerstyle.cachix.org" ];
    extra-trusted-public-keys =
      [ "tylerstyle.cachix.org-1:LPNllLpkzqd8U9T9LE7zj7CjXShPpapyTruShQ3V8hw=" ];
  };
  environment.systemPackages = [ nur-tylerstyle.matrix-rat ];
}
```

- **The first time, rebuild twice.** The cache has to be known before the package is installed:
  rebuild once with only the `nix.settings` lines, then with the rest.
- **If you use the NUR already**, `pkgs.nur.repos.tylerstyle.matrix-rat` is the same package. Pin the
  tarball as you pin your other sources.
- **It needs Rust 1.99 or newer**, so it is not offered for `nixos-26.05`. If your nixpkgs is older
  than the cache's, Nix builds matrix-rat on your machine instead, which takes about 20 minutes.

Hype it, like it, use it and when traction hits critical, we'll go to nixpkgs.

## Nix, from the source

The repository is the package. No flake is needed.

```sh
git clone https://git.tergelius.de/tylerstyle/matrix-rat && cd matrix-rat
nix-build                     # ./result/bin/matrix-rat
nix-env -if .                 # or install into your profile
# or on NixOS, in your configuration:
#   environment.systemPackages = [ (pkgs.callPackage /path/to/matrix-rat { }) ];
```

## With Cargo

You need Rust 1.99 or newer, a C compiler, `make`, `cmake`, `perl` and `pkg-config`.

```sh
git clone https://git.tergelius.de/tylerstyle/matrix-rat && cd matrix-rat
cargo install --path .        # installs to ~/.cargo/bin
```

To look at it first, `cargo run -- --demo` starts it with made-up rooms. That needs no account, and
nothing you change there is saved.

## On Windows, with WSL

There is no Windows build and none is planned. matrix-rat runs in
[WSL](https://learn.microsoft.com/windows/wsl/install), the Linux environment that Windows ships.
Nobody here has tried it, so take this as a starting point.

```powershell
wsl --install -d Ubuntu-24.04      # once, in PowerShell; then open "Ubuntu" from the Start menu
```

Inside Ubuntu, install [the ready-made binary](#a-ready-made-binary) and run `matrix-rat` in Windows
Terminal. What to expect:

- **Pictures** are drawn with coloured blocks.
- **Notifications** come through the terminal, not as Windows notifications.
- **Links** (`o`) open in your Windows browser after `sudo apt install xdg-utils wslu`.
- **Files** do not open in a Windows program (`O`). Save them with `s`: Windows reaches the download
  folder through `\\wsl$` in the Explorer.
- **Copying** works. Pasting a picture (`Alt-I`) needs `wl-clipboard` and may not see the Windows
  clipboard.
- **Your login and messages** stay inside the Linux environment, in `~/.local/share/matrix-rat`.

## Which terminal

Any modern one works. For real pictures take one with the kitty graphics protocol, such as
[kitty](https://sw.kovidgoyal.net/kitty/) or [Ghostty](https://ghostty.org), and run matrix-rat
directly in it. Inside tmux, zellij or screen, and in WezTerm and Konsole, pictures are drawn with
coloured blocks.

## Programs it can use

matrix-rat runs without any of these. Each adds something if it is on your `PATH`.

| For | Install |
|---|---|
| opening links and files | `xdg-utils` |
| pasting a picture | `wl-clipboard` on Wayland, `xclip` on X11 |
| playing voice messages | `mpv` (best: pause, jump, speed), or `ffplay`, `pw-play`, `paplay`, `aplay` |
| recording voice messages | `parec`, `parecord`, `pw-record`, `ffmpeg` or `arecord`; and `opusenc` (package `opus-tools`) or `ffmpeg` |
| converting iPhone videos before sending | `ffmpeg` 4.4 or later, with `libx264` |
| transcripts and translations | a program of your choice: see [SETTINGS.md](SETTINGS.md#transcripts-and-translations) |
| summaries of a room | a program of your choice: see [Catch up](GUIDE.md#catch-up) |

`matrix-rat doctor` says what it found and what is missing.

## Launcher entry and icon

With an entry, matrix-rat shows up in your application launcher, opens in your terminal, and can be
chosen as the program for `matrix:` links. The Nix packages install it. With the ready-made binary,
copy it from the archive (`$f` as above):

```sh
install -Dm644 $f/share/matrix-rat.desktop ~/.local/share/applications/matrix-rat.desktop
install -Dm644 $f/share/icon.svg ~/.local/share/icons/hicolor/scalable/apps/matrix-rat.svg
install -Dm644 $f/share/icon-outline.svg \
  ~/.local/share/icons/hicolor/symbolic/apps/matrix-rat-symbolic.svg
```

In the source, the same three files are `contrib/matrix-rat.desktop`, `assets/icon.svg` and
`assets/icon-outline.svg`.

## Updating

Your login, messages and settings stay. Start matrix-rat again afterwards.

- **Binary:** download the new archive and repeat the four lines.
- **NUR:** update the tarball or your pin, then rebuild.
- **Source:** `git pull`, then `nix-build` or `cargo install --path .` again.
- **Browser:** the status line offers **Reload** when a new version is there.

Going back to an older version can fail: if the newer one has changed how your data is stored, the
older one leaves it alone and names the version you need.

## Removing it

Have your recovery key at hand, then choose **Log out** in the settings (`F2`). That ends the session
on the server and deletes the messages and encryption keys on this machine, with your drafts and whatever
has not been sent yet. The keys may exist nowhere else: [ENCRYPTION.md](ENCRYPTION.md) says how to back
them up first.

Then delete the program. What is left are your settings in `~/.config/matrix-rat`, logs in
`~/.local/state/matrix-rat`, and a small rest in `~/.local/share/matrix-rat`. If you use
[several accounts](SETTINGS.md#several-accounts), log out of each first.
