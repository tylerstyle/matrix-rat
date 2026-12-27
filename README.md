<div align="center">

<img src="assets/icon.svg" alt="The matrix-rat icon: a rat in a chef's hat looking over a terminal window" width="112">

# matrix-rat

**A Matrix client for the terminal that is as comfortable with a rat, ehm, I mean mouse, as with a keyboard.**

[![Built With Ratatui](https://ratatui.rs/built-with-ratatui/badge.svg)](https://ratatui.rs/)
[![Matrix](https://img.shields.io/badge/chat-Matrix-0dbd8b?logo=matrix&logoColor=white)](https://matrix.org)
[![Rust 1.99+](https://img.shields.io/badge/rust-1.99%2B-b7410e?logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-blue)](LICENSE)

<img src="docs/screenshots/chat.svg" alt="matrix-rat showing the room list, a chat with an inline picture, and the composer" width="860">

</div>

Rooms on the left, the conversation in the middle, your message at the bottom. Click
anything to focus it, or never leave the keyboard: you start in the composer, `Enter`
sends, `↑` walks into the messages. Encrypted chats, pictures and GIFs in the terminal, threads,
notifications and themes that follow your desktop are all there.

> **Status: 1.9.** Used every day by its author, and checked against a real homeserver
> before each release. Some things are still done in another client (resetting your
> encryption identity, see below); please report what breaks in the
> [issues on GitHub](https://github.com/tylerstyle/matrix-rat/issues).

## Highlights

| | |
|---|---|
| 🔐 **Private by default** | End-to-end encryption, device verification by emoji comparison, recovery key, and warnings on messages or changed encryption identities that cannot be fully trusted. Log in with a QR code, or log another device in with one, where your server offers it. See where your account is logged in and sign sessions out, set up key backup and recovery (or make a new recovery key) and check the backup, move message keys between devices in a file, follow upgraded rooms, and read why a message could not be decrypted. |
| 🖼️ **Pictures** | Inline images and a full-window viewer: real graphics in terminals with the kitty graphics protocol, and in the browser via `<canvas>` overlays (with `"Download original"` in the viewer and message menu); coloured half-blocks as fallback elsewhere. Room pictures in the list and sharp picture avatars in the browser; custom emoji in text (kitty graphics in the terminal; `:names:` otherwise). GIFs and animated stickers play in the chat (in the browser, kitty and Ghostty 1.4; a setting), and your pictures can go out without their metadata, such as the place (a setting). A picture still loading, or loading again, shows as a small blurred preview of itself where its sender's app sent one (BlurHash); so do your own larger pictures for others. |
| 💬 **Everything a chat needs** | Replies, edits (with edit history in message details), quick reactions and an emoji picker with skin tones, big emoji for messages of nothing else, threads, polls, stickers and custom emoji, muted bot/bridge notices (`/notice`), voice messages (record, and play at `1×`–`2×` speed, plus optional local transcripts and translations) and inline browser video, mentions, read markers, typing notices; Markdown, aligned tables and `\|\|spoilers\|\|` are applied when you send. |
| 📬 **Pick up where you left off** | A "new" line above the first unread message, with the view starting there when a lot has happened; `Alt-U` jumps back to it. Mark a room as unread (your other clients see that too) or everything as read, save messages for later with reminders (`b`, `B`), summarise what is unread or the last messages (`/catchup [N]`), or archive a room as Markdown (`/archive`). |
| 📎 **Files both ways** | Drop a file into the terminal to attach it, or `Alt-I` for the picture in the clipboard (and in the browser, attach or paste files up to 100 MiB via streaming encrypted uploads); `Enter` sends it; `s` on a selected message saves its attachment to your download folder. |
| 🔎 **Find things fast** | `Ctrl-K` for rooms, `Ctrl-F` inside a room, `Ctrl-G` across all rooms (encrypted ones too, three months back), `Ctrl-P` for every command. Completions for `@people`, `:emoji:`, `#rooms` and `/commands`. |
| 🖱️ **Mouse-friendly** | Click to focus, scroll anything, drag the divider, right-click for a menu of what applies. |
| 📐 **Fits any window** | Below 60 columns the room list steps aside and one pane fills the window: the chat while you read and write, the room list when you go to it (`Alt-1`, `Alt-←`, or `Ctrl-K`). Popups scroll and keep their hints on small terminals, so it stays usable in a narrow split or a phone-sized SSH session. `Ctrl-B` puts the room list away the same way in a window of any size. While the list is out of sight, a **rooms bar** above the chat leads back to it and shows the rooms with new notifications (see Good to know). |
| 🎨 **Yours to shape** | Thirteen built-in themes, dark/light pairing, live theme files for Noctalia, matugen, wallust and pywal, and every key rebindable. |
| 🔔 **Notifications** | Desktop notifications with the chat's picture (click one to open its room), terminal fallback over SSH, browser notifications & app icon badges while open, and optional Web Push when closed (with your server's push gateway). Keywords of your own count like a mention. See [docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md). |
| 🤖 **A channel for agents** | `matrix-rat serve` runs without the screen on a bot account; scripts send and read with `matrix-rat send`, `read` and `listen`, and a coding agent asks you a question, waits for your answer, downloads the pictures and files you send it and sends you its own through `matrix-rat mcp`. See [docs/AUTOMATION.md](docs/AUTOMATION.md). |

<div align="center">

<img src="docs/screenshots/narrow-rooms.svg" alt="A narrow window of 56 columns showing only the room list, with unread counts" width="420">
<img src="docs/screenshots/narrow-chat.svg" alt="The same narrow window after opening a room: the room list has stepped aside, the chat fills the window, and the rooms bar above it shows the other rooms with new messages" width="420">

</div>

In a narrow window (here 56 columns) one pane fills it: the room list, and once a room is
open, the chat, with the rooms bar above it for the rooms that have something new.

## Install

matrix-rat is developed and tested on Linux. The desktop features (notifications with
pictures, following dark/light, the keyring) use D-Bus and are Linux-only; the rest should
build wherever Rust and a terminal are, but that is untested.

**With Nix, from the NUR** (prebuilt, nothing is compiled): matrix-rat is in the
[Nix User Repository](https://nur.nix-community.org) as `nur.repos.tylerstyle.matrix-rat`,
and a binary cache serves it for the `nixos-unstable` and `nixpkgs-unstable` channels.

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

If you already use the NUR, `pkgs.nur.repos.tylerstyle.matrix-rat` is the same package; pin
the tarball as you pin your other sources. Two things to know: the cache settings must be
active before the package is installed, so on a first setup rebuild once with only the
`nix.settings` lines; and matrix-rat needs Rust 1.99 or newer, so it is not offered for
`nixos-26.05`. If your nixpkgs is older than the cache's, Nix builds it locally instead
(about 20 minutes).

**With Nix, from the source** (the repository is the package; no flake needed):

```sh
git clone https://git.tergelius.de/tylerstyle/matrix-rat && cd matrix-rat
nix-build                     # ./result/bin/matrix-rat
nix-env -if .                 # or install into your profile
# or on NixOS, in your configuration:
#   environment.systemPackages = [ (pkgs.callPackage /path/to/matrix-rat { }) ];
```
Hype it, like it, use it and when traction hits critical, we'll go to nixpkgs.

**A ready-made binary** (Linux on x86-64 or ARM64, glibc 2.35 or newer, which means
Ubuntu 22.04, Debian 12, Fedora 36 and later): releases from 0.7.0 on carry a
`matrix-rat-<version>-<target>.tar.gz` and its `.sha256` on the
[releases page](https://git.tergelius.de/tylerstyle/matrix-rat/releases) (the same files
are on [GitHub](https://github.com/tylerstyle/matrix-rat/releases)).

```sh
f=matrix-rat-1.9.3-x86_64-unknown-linux-gnu   # the archive you downloaded, without .tar.gz
sha256sum -c $f.tar.gz.sha256                 # the file is the one that was built
tar -xzf $f.tar.gz
install -Dm755 $f/matrix-rat ~/.local/bin/matrix-rat
```

The archive also holds the launcher entry and the icon (`share/`), to copy if you want
them: see [`assets/`](assets/README.md). The binaries are built from the tagged source by
the workflow in [`.forgejo/workflows/release.yml`](.forgejo/workflows/release.yml).

**With Cargo** (Rust 1.99 or newer, plus a C compiler, `make`, `cmake`, `perl` and `pkg-config`):

```sh
git clone https://git.tergelius.de/tylerstyle/matrix-rat && cd matrix-rat
cargo install --path .        # installs to ~/.cargo/bin
```

The Nix package also installs a launcher entry and the icon, so matrix-rat shows up in
application launchers (it opens in your terminal) and can be chosen as the program for
`matrix:` links. With Cargo, copy them yourself if you want them: see
[`assets/`](assets/README.md).

**On Windows**: there is no Windows build and none is planned, but matrix-rat runs in
[WSL](https://learn.microsoft.com/windows/wsl/install), the Linux environment Windows
ships. Nobody here has tried it, so take this as a starting point:

```powershell
wsl --install -d Ubuntu-24.04      # once, in PowerShell; then open "Ubuntu" from the Start menu
```

Inside Ubuntu, install the ready-made binary as described above (it needs Ubuntu 22.04
or newer), and run `matrix-rat` in Windows Terminal. What to expect there:

- Pictures are drawn with coloured blocks (Windows Terminal has no kitty graphics).
- Notifications come through the terminal, not as Windows notifications: there is no
  Linux desktop to send them to.
- Opening a link (`o`) in your Windows browser needs two packages:
  `sudo apt install xdg-utils wslu`.
- Opening a picture or a file in a Windows program (`O`) is not set up by that. They
  are saved to your download folder all the same (`s`, or `O` and then the message
  that it was saved), and Windows reaches that folder through `\\wsl$` in the Explorer.
- Copying (`c`, `C`) works through the terminal. Pasting a picture (`Alt-I`) needs
  `wl-clipboard` and may not see the Windows clipboard.
- Your login and message store stay inside the Linux environment
  (`~/.local/share/matrix-rat`).

**Just try it**, without an account and without installing:

```sh
cargo run -- --demo           # built-in demo data; nothing you change there is saved
```

Any modern terminal works. For real pictures use a terminal with the kitty graphics
protocol, such as [kitty](https://sw.kovidgoyal.net/kitty/) or Ghostty, and run matrix-rat
directly in it: inside tmux, zellij or screen (and in WezTerm and Konsole) pictures are
drawn with coloured blocks instead.

## In the browser

matrix-rat also runs in a browser and on phones at
**[https://tergelius.de/matrix-rat/app/](https://tergelius.de/matrix-rat/app/)**
(try it with no account at
[`?demo`](https://tergelius.de/matrix-rat/app/?demo)). Up to 1.3 it lived at
`tylerstyle.github.io/matrix-rat/`, which now points here: a new address is a new origin to
the browser, so log in once at the new one (and add it to the home screen again). Everything runs locally in your
browser as WebAssembly and talks directly to your homeserver — there is no backend of ours,
no analytics, and nothing loaded from another origin. It needs Safari 16.4 (iOS and iPadOS
16.4), Chrome or Edge 91, or Firefox 89, or later.

<div align="center">

<img src="docs/screenshots/browser-phone.png" alt="The browser app on a phone, from the demo: a chat with emoji reactions, the key bar with Esc, Tab, Ctrl, Alt and arrow keys above the message box, and the send button beside it" width="300">

</div>

**Install it as an app**

- **iPhone and iPad (Safari):** open the link in Safari, tap **Share**, then **Add to Home
  Screen** (exempts storage from Safari's 7-day cleanup, and required on iOS 16.4+ for Web Push).
- **Android (Chrome):** open the menu, then **Install app**.
- **Desktop:** Chrome and Edge offer **Install** from the address bar or menu; Firefox runs
  it in a tab.

**Highlights in the browser**

- **Single-tab session, crash recovery & offline start:** Your login and encrypted store
  live locally; a second tab offers **Use here** to hand the session over cleanly (with a
  12-second timeout offering **Retry** / **Cancel**, Chromium `freeze`/`resume` fencing,
  and a best-effort tab-channel fallback with a one-tab warning where Web Locks are
  absent), and one tap on **Reload** in the tab that stopped takes it back. If a session
  crashes, the overlay offers **Reload & reset message cache** (and resets the message
  cache automatically after two runtime crashes within a minute) while keeping your login
  and encryption keys intact.
- **Media, voice, video & 100 MiB uploads:** Real `<canvas>` pictures, voice/audio playback
  (with `1×`–`2×` speed and lock-screen privacy), opt-in voice recording, inline video
  playback, and streaming encrypted uploads up to **100 MiB** (large files and multi-file
  batches past 20 MB are read and encrypted in slices one at a time so normal messages never wait).
- **Accents and input methods on a computer:** Dead keys (`´`, then `e`), the Compose key, input
  methods (Japanese, Chinese, Korean and others) and the system's emoji window type wherever
  you type; for a password dead keys and the Compose key do, and input methods stay off, as in
  any password field. On a Mac, Option with `E`, `U`, `I`, `N` or `` ` `` begins an accent in the message
  box and in other text fields; in the room list `Option-N`, `-U`, `-E` and `-I` stay shortcuts
  until you type into its filter, and a key you set yourself in `[keys]` always comes first.
- **Phones:** Native soft keyboard, square `➤` Send button, touch key bar (`☰ · Esc Tab Ctrl Alt · ↵ ← ↑ ↓ → · Paste`), swipe inertia, pinch-to-resize text, and pinch-zoom plus horizontal swipe (at `1×` zoom) in the picture viewer.
- **Notifications & Web Push:** Open-tab notifications and app icon badges via **Settings →
  Notifications → Allow**, plus opt-in **Settings → Notifications when closed** (Web Push,
  showing only room and sender, never message text) when your server runs a push gateway.
- **Recovery & security:** Key backup and recovery setup right in the browser, strict HTTP
  Content Security Policy (no scripts on any other page of `tergelius.de`), and hash-pinned
  release archives built from git tags.

For the full browser & phone reference (size limits, phone key bar, terminal-only features,
origin security and build verification), see **[docs/BROWSER.md](docs/BROWSER.md)**; for
notifications and Web Push, see **[docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md)** (and
**[docs/PUSH-GATEWAY.md](docs/PUSH-GATEWAY.md)** for server admins).

## First steps

You need an existing Matrix account; matrix-rat does not register new ones.

1. **Start it:** `matrix-rat` (or open the browser app). Enter your homeserver (for example `matrix.org`), then log in
   with your password, or choose **Log in with browser** for servers with single sign-on.
   With another device at hand that is logged in, **Log in with a QR code** needs neither
   a password nor a recovery key (see below).
2. **Unlock your history:** if you use encryption elsewhere, matrix-rat asks for your
   **recovery key** (or recovery passphrase), but not while you type or a message is not sent
   yet, so that nothing you type ends up in it. Entering it also verifies this device. No key
   at hand? Click "⚠ unverified device — verify" in the status line and compare emoji with
   another of your devices. Press "They match" on the other device first, then on the
   new one: the emoji screen reminds you. An account with no key backup at all is
   offered one once, after login ("Not now" puts the offer away for that login; it is
   in **Settings → Key backup** any time).
3. **Chat:** pick a room with the mouse or `Ctrl-K`, type, press `Enter`. If the screen changes by
   itself while you type (the session ended, or you were removed from the room), what you still
   type goes nowhere until you pause for 3 seconds or click, so that it never ends up somewhere else.

`Esc` stops a login with a password or by the browser. Once matrix-rat has begun to save it,
or to log one out again that failed, it is too late for that, and the login screen says so.
Closing the app at that moment waits for it as well, a few seconds at most.

A new login that cannot be saved (the disk is full, or the keyring refuses), or that the server
gave to another device than the one asked for, does not stay on your account: matrix-rat logs it
out again and says so. Where that could not be done, it names
the account whose list of devices may still have it, where you can sign it out. An expired
session that you log in again keeps its device, also when that cannot be saved: signing it out
would lose its keys. Try again then.

An expired session is logged in again as the account it belongs to. If you come back as
another one (your browser may still be signed in there), matrix-rat says so, logs that login
out again and changes nothing. To use another account in this profile, choose **Log out**
first.

A homeserver typed with `http://` is not encrypted on the way: others on the network can read
your password, the key of your login, who you write to and when (messages in encrypted rooms
stay unreadable). The login screen says so under the address, unless the server is on this
machine, and lets you go on; so does the form that logs an expired session in again. The
browser app reaches only `https://` servers and says that.

Without `http://` typed, everything goes over `https://`: nothing is sent to an address on
`http://` that you did not type, even if your server's own settings or one of its answers lead
there. If your server cannot be reached any other way, the login stops and says so; to log in
at that address all the same, type it yourself. A session that was saved with an `https://`
address keeps to that as well, and one saved with `http://` goes on as it is.

**Log in with a QR code** (the terminal app; the browser app does not have it yet): enter
your homeserver and choose it, and matrix-rat shows a QR code. Scan it with a device that
is logged in and verified (in Element X: "Link new device" in its settings). That device
shows two digits: type them into matrix-rat. Then approve the login on the other device;
if its page shows a code to compare, or asks for one, matrix-rat shows it as well. After that
matrix-rat is logged in as a new, verified device with all your keys, so there is no
second step, and older messages come from your key backup. It needs a server with a login
service (OAuth) that lets a device show such a code before it is logged in; matrix-rat asks
the server when you choose it and says if it does not. A code works for a few minutes. On
a server that counts requests (Continuwuity by default takes 30 a minute) have the other
device ready before you make the code. `Esc` stops it at any step: nothing is left behind,
and a device the server had let in already is logged out again. So is one that is not the
device matrix-rat asked for, even if the other device says that all went well: matrix-rat
says that nothing was kept. Where a device could not be logged out, matrix-rat says that a new device may be left, which you can sign out in the list of
sessions on the other device. An earlier login in the same profile stays as it is until
the new one is complete.

`F1` shows every key, `F2` opens the settings, `Ctrl-P` finds any command by name. Where the keys do
not all fit, `↑` `↓` (or `k` `j`), `PgUp` `PgDn` (or `Space`), `Home` `End` and the wheel move the
list, and its title says which lines are in sight.

## Everyday keys

| Key | Does |
|---|---|
| `Enter` / `Shift-Enter` | send / line break |
| `↑` from the composer | walk into the messages (from the first line of the composer); then `Enter` reply, `e` edit, `r` react, `t` thread, `p` replied message, `P` pinned messages, `T` the room's threads, `b` save for later, `B` saved messages and reminders, `o` open, `v` view picture, `V` open call in browser, `s` save, `O` open a picture or file in the system's viewer, `x` play or stop a voice or audio message (`X` playback speed 1×/1.25×/1.5×/2×; with mpv or in the browser: `Space` pause, `←` `→` 5 seconds back or on), `W` transcribe a voice or audio message, `L` translate a message (both only once set up, see Good to know), `c` copy, `C` copy a code block, `d` try decrypting again, `i` details, `m` menu, `Del` delete, `End` newest |
| `Tab`, `Alt-1`…`3`, `Alt-←→↑↓` | move between room list, messages and composer |
| `Ctrl-↑` / `Ctrl-↓` | previous / next room |
| `Alt-N` | open the room with the newest notifications (the first one in the rooms bar); again for the next one, round through all of them |
| `Alt-P` | switch back to the last visited room |
| `Ctrl-N` / `Ctrl-P` in a list | down / up, like the arrows, in every window that lists something (in the command palette `Alt-P` goes up: `Ctrl-P` closes it, unless you bound another key to it; most browsers keep `Ctrl-N` for a new window). Where the letters are free `j` / `k` do the same, and `Home` / `End` go to the first and the last row unless a text field has them |
| `Esc` | one step back at a time: closes the help or a popup, clears the room list's filter, goes back to the composer, gives up a reply or an edit, leaves a thread. In the composer with nothing left to cancel it closes the chat: no room is open (nothing in it counts as read, and its messages notify you like any other room's), your draft waits there, and the room list has the focus; `Enter` or a click opens a room again. Set `esc_closes_chat = false` (or switch off "Esc closes the chat" in the settings) to have `Esc` stop at the composer |
| `Alt-U` | jump to the first unread message (the "new" line) |
| `Ctrl-K` · `Ctrl-F` · `Ctrl-G` · `Ctrl-P` | find a room · find in this room · search all rooms · command palette |
| `Ctrl-N` | join a room (search public rooms, or an address or a link), start a chat (search people by name or ID: ten at most, and the keys of a list, the wheel or a swipe go through them; a line below them says when the server has more), create a room or a space (`info` or `Enter` for User info) |
| `F4` | room details, Room settings (join rule, guest access, room directory, history, encryption, picture, addresses, direct chat, permissions, upgrade), join requests, members (`Enter` on a member for User info) |
| `Alt-S` | step through your spaces (header shows unread counts; or pick a space in `Ctrl-P`); right-click the header for the space's info and its rooms (see Spaces below) |
| `Alt-O` · `Alt-D` | filter the room list to unread rooms · direct chats (`Esc` clears filters) |
| `Alt-E` / `Alt-A` | emoji picker / attach a file |
| `Alt-M` | record a voice message; `Alt-M` again ends it and the recording waits in the composer to be sent (`Esc` throws it away). Also the 🎤 in the composer: hold it to record, let go to stop, or click it once to start and once more to stop. Shown where the machine can record: see `audio_recorder` (in the browser: once **Record voice messages** is on in the settings, and a tap starts and ends it) |
| `Alt-L` | listen to the waiting voice message in the composer before sending, or stop it (also clicking `▶` / `■` on its chip) |
| `Alt-I` | attach the picture in the clipboard (a screenshot, a picture copied in the browser); needs `wl-clipboard` on Wayland or `xclip` on X11 |
| `Alt-V` | write the message in your editor (`$VISUAL`, else `$EDITOR`); what you save comes back into the composer, unsent |
| `Ctrl-B` | hide the room list, or show it again (while hidden, going to it with `Alt-1` or `Ctrl-K` shows it in place of the chat, and so does closing the chat with `Esc`, or a click on **Rooms** in the rooms bar above the chat) |
| `F2` / `F3` | settings / next theme |
| `Ctrl-Q` | quit |

What you type is sent as Markdown: `**bold**`, `*italic*`, `` `code` ``, `||spoiler||`,
`> quote`, lists, tables and links (the composer shows the plain text; the formatting appears in
the sent message). `/me`, `/notice`, `/spoiler`, `/plain`, `/shrug` and friends work as commands,
`/code` sends a code block, `/poll` starts a poll and `/sticker` picks a sticker to send; `@`, `:`, `#` and `/` open
completions (`:` offers your custom emoji too). Notices from bots and bridges (and server
notices) are shown in muted text with a `· notice` mark beside the sender's name; `/notice <text>`
(or **Send a notice** in `Ctrl-P`) sends one yourself.

`t` on a message opens its thread; `T` (or **Threads** in a room's menu, or `Ctrl-P`) lists
all of the room's threads, newest activity first, also those whose first message is far
up: type to filter by text or sender, `Tab` shows only the ones you started or answered
in, `Enter` opens one.

GIFs and other pictures that move play in the chat by themselves, in the browser and in
terminals that can (kitty, Ghostty 1.4); with `animated_images = "click"` (or when
`prefers-reduced-motion: reduce` is enabled in the browser) the first `o`, `v` or click
plays one, and the next opens it. See Good to know.

Opening a picture from a chat message (`o`, `v`, or a click/tap) opens the picture viewer,
where `←` `→` (or `h` `l`, clicking/tapping `‹` `›` on its sides, or a horizontal swipe in
the browser at `1×` zoom) step through the room's pictures in time order (`←` older, `→`
newer; pictures only — videos, files and stickers are skipped), paging further back on
demand at the oldest loaded picture until the room's start is reached. Opened from inside
a thread, it stays within that thread's pictures; `Esc` returns straight to the chat on
the picture shown last.

**Media and files** in room info (or in a room's menu, or in `Ctrl-P`) lists the room's
pictures, videos and files, newest first, as far back as the room goes: the list grows
while it looks further back and stops after a stretch, for `Enter` on its last row to go
on. `Enter` opens an entry: a picture or a video's still picture in the viewer, where
`←` `→` (or `h` `l`, clicking/tapping `‹` `›`, or a horizontal swipe in the browser at `1×`
zoom) step through the pictures and videos (`←` older, `→` newer) and `Enter` (or
**Play**) plays a video: in the desktop's player, or in the browser in its own player,
which `Esc` closes back to the viewer; `Esc` in the viewer returns to the list. A file
opens, `s` saves it. Voice messages and stickers are left out. Each entry shows the time
it was sent today, else its date as the `date_style` setting writes dates (`16 Dec` where
that is `off`: the list has no day lines).

Commands for rooms and people do what the menus and popups do, and ask the same questions before
anything changes. The `Enter` that runs a command does not answer its question, however long it is
held down: press it again a moment after the question is there. The same goes for every window that
an `Enter` opens, from the palette or a menu, and for every page it leads to in a window, such as a
setting of the room: while that one is down it does nothing there. A second `Enter` right after it
runs the first entry of a menu, or changes the setting, at once in the browser, which tells it from
a held one. Most terminals do not, and there it counts after that moment, as it does everywhere for
a question, a sticker, a reaction, a vote and the room to forward a message to. The key that asks
before a large file is saved is another press only after a moment, too. Where the browser or the
terminal tells a held key from one that is pressed again, no question at all is answered by the key
that asked it, be it `Enter`, `Del` or another, and a key does what it does once, however long it is
held: it opens a window and does nothing more in that, opens a call, or saves a file. Only what
moves, scrolls, or writes and deletes text goes on until you let go. Where a window is too small to
show its question, nothing is done, and the status line says so. An `Enter` that closed a window, began a reply or
opened a room does not send what stands in the message box, nor run a command there, while it is
still down; the next one does, in the same way. So it is in the terminal with the `Enter` that
started the app, brought it back with `fg` or ended the editor, and with the one that ran
`/upload`: the file waits to be sent by another.

A double click, or a tap that lands twice, answers no question either: another click at the same
place, or on the same button, counts 0.7 seconds after the one that asked. Elsewhere it counts at
once.

| Command | Does |
|---|---|
| `/join <room>` | opens a room you are in, or shows the preview of one you are not in, to join from; `<room>` is `#name:server`, a room ID or a link |
| `/leave` | asks, then leaves the open room, declines the invitation or withdraws your request to join |
| `/invite <user>` | opens the invitation to the open room with that person filled in: `Enter` sends it, once it says what of the past goes along |
| `/kick <user> [reason]` | asks (with the reason filled in), then removes someone from the open room |
| `/ban <user> [reason]` | asks, then bans someone from the open room |
| `/unban <user> [reason]` | asks, then lets a banned person back in |
| `/ignore <user>` | asks in their User info, then hides their messages and invitations |
| `/unignore <user>` | asks in their User info, then shows them again |
| `/dm <user>` or `/msg <user>` | opens your direct chat with someone, or starts one |
| `/whois <user>` | shows someone's User info |
| `/nick <name>` | changes your display name |
| `/roomnick <name>` | changes your name in the open room only |
| `/topic <text>` | changes the open room's topic, where you may |
| `/roomname <name>` | renames the open room, where you may |
| `/archive` | asks how far back, then writes the open room's messages to a Markdown file (text only) |
| `/catchup [N]` | summarises what is unread in the open room with your `summary_command`, for you alone; with a number from 1 to 300, its last N messages instead, read or not |
| `/goto YYYY-MM-DD` | jumps to the first message on or after that date |
| `/help` | shows the keys |

A `<user>` is a full ID (`@name:server`), a link to them, or the display name or the part
before the colon of someone in the open room, as long as only one person fits; picking them
from the `@` completions always does.

Unsent text stays with its room or thread and is still there after a restart (it is kept
in the encrypted session store, a second after you stop typing; if the store refuses it,
you are told, and it is kept and tried again). A crash of the terminal app stores what
you were writing before it ends; a browser page that stops (a crash, or another tab taking
over) offers **Copy unsent draft**, which puts what you were writing on the clipboard
without showing it (and says **Copied**; where the browser refuses, it shows the text,
selected, for you to copy by hand). Where another tab took over, the page also names
what its **Reload** would lose, such as a file you had not sent or a message you were
editing. A reply comes back as its text, without what it
answered.
After a restart you need not wait for it: whatever you write, send, run or delete in a room
or thread before its stored text has come, that text is put above what you are writing (in the
browser once you stop typing for a moment), or into the composer once that is empty again;
while you change an earlier message or write a command it waits until that is done. Enter sends it only once you could see it: until then only
what you wrote yourself goes, and with files attached, whose caption it would be, Enter asks you
to press it again.
A message you send stays stored that way until it is in the send queue, which keeps it
across a restart too (also while you are offline: it goes out once you are back); one that
could not get there (no session to send it in, as while signing in again; too much
waiting already while a browser tab is paused; or the message it answers could not be
fetched) comes back into the composer, above anything written
since, with the reason. The caption of a big file the browser uploads stays stored the same way until
the file's message is in the send queue (a page closed meanwhile loses the file, not the
text: the next start that lists your rooms says which upload did not finish, where, and
how many did, so you can attach them again), and comes back if you cancel or discard the upload; so does the caption of files
sent while a big upload is on its way, which wait behind it (it comes back if you take
them off; a page closed meanwhile has the next start tell of them too). Files sent with
no session
to send them in come back the same way; several files sent at once whose sending stops
part-way (the session ended: you were signed out, or it expired) go as far as they got, and
you are told how many were not sent, to attach them again. If the connection itself stops
unexpectedly (and restarts), the messages and files on their way come back at once, the
oldest message on top: of files sent together, those that did not go are attached again
(their caption went with the first).
Of files sent together one may turn out not to be sendable when its turn comes: gone, not
readable, too large. If it is the first, none is sent, and all of them come back with their
caption. Any other goes back into the composer by itself, with a word on which one and why,
and the rest is sent (of several, one line counts them and names the first). What you have
begun there meanwhile stays as it is: new files stay in front, with their caption. Until you
could see that the file is back, Enter sends what you wrote without it, and clearing the
draft or `Backspace` leaves it there.
The terminal app reads files from the disk for four sends at a time. What you send beyond
that (large videos from a slow network share, say) says `◌ waiting` until one of them is
through, and then goes in the order you sent it, `◌ sending` while it is read. `Del` takes a
waiting file off, and with the last one its caption comes back. Sixteen sends can wait; one
more stays in the composer. If the app ends before their turn came, the next start tells you
of them.
Messages still waiting in the
send queue from an earlier run go out once the app has caught up, without opening their
room. If the session ends for good while they wait (you signed it out from another device,
say), they are not sent: after the next login of the same account each text is a draft in its
room or thread again, the oldest on top and above a draft you have there. Send it, change it
or delete it. You are told once how many there were and in which rooms, and what else waited,
which cannot be a draft: how many files, changes, deletions, reactions, votes, polls, stickers
and other things, and how many messages there was no room for in the drafts (64 KB from one
session for a room or thread, 256 KB in one draft, 500 rooms and threads). Another account
that logs in before learns nothing of it. After a login again of the same session (it had only
expired; with Tuwunel up to 2.1.1 also if you signed it out) they go out as usual. Others see
that you are typing only while you type: not for text that comes back into the composer (a
discarded message, the editor's, a draft), nor while you scroll or click with a draft waiting.
To ignore or report someone, use the message menu (`m` or right-click) or Room info (`F4`, `Alt-I`);
you can manage ignored users under **Settings → Ignored users** (`F2`). Where your room
permissions allow, the message menu and Room info also let you pin or delete other members'
messages with a reason, ban users (`Alt-B`; `Del` on a banned member lifts the ban), and change
roles (`Alt-R`; the list opens at the level they have, whatever it is). Before somebody becomes an
admin, or gets a role that you could not take back from them, it asks once more, and says when it
is for good; giving up your own role as the last admin asks, too. `P` opens pinned messages, and
`Forward…` copies a message to another room without its reply or thread context.
`Del` deletes a message of yours at once; **Delete with a reason…** in its menu (or the command
palette) asks for a reason first. A deleted message says why, when a reason was given, and who
deleted it when that was not the sender: "Deleted by carol: spam link", or "Deleted by you";
`i` (details) shows the whole reason and the user ID of whoever deleted it.

**Saved messages and reminders.** `b` on a message (or **Save for later** in its menu or the
command palette) saves it for later and marks it `(saved)`; `b` again takes it off the list.
`B` opens **Saved messages**: what you saved in all rooms, newest first, with the room, the
sender, the start of the text, when it was saved and its reminder. `Enter` or a click goes to
the message, `Del` (or `remove`) takes it off the list, `r` (or `remind`) sets or removes a
reminder. Removing a message whose reminder has not come due yet asks once: do it again to
remove both. **Remind me…** in a message's menu sets a reminder directly (and saves the
message): in 20 minutes, in 1 hour, in 3 hours, tomorrow at 9:00, in a week, or a time you
type: `45m`, `2h`, `3d`, `1w`, `17:30`, `tomorrow 8:00`, `2026-12-24 18:00`. Minutes and hours
are a wait of that length; days, weeks, times of day and dates go by the clock on the wall
(a time the clocks skip when they change is refused). When a reminder comes due, the status
line shows `1 reminder due` (click it to go to the message) and a desktop notification is
shown, unless notifications are off or *do not disturb* is on; a click on it goes to the
message. With notification previews off it says only that a reminder is due. More than three
reminders that come due together (after the machine slept, say) get one notification with
their number. A reminder that came due while matrix-rat was not running is shown as due at
the next start. After you went to the message, the reminder stays in the list as done until
you remove it.

The list belongs to the account and is kept on this machine only, in `saved.json` in the
profile's data folder (readable by you alone). It holds which messages and when, never their
text, which is read from the encrypted session store when shown. It is read once you are
logged in, and **logging out removes it** (a session the server ended, after which you log in
again, keeps it). A file that is damaged, or that another account left there, is put aside
next to it (`saved.json.damaged`, `saved.json.other-account`) and the list starts empty; one
written by a newer matrix-rat is left untouched and nothing can be saved until it is gone. At
most 500 messages can be saved.

`i` on a message (or **Message details** in its menu) shows who sent it, when to the
second (and when it was last edited), its event ID, whether it was encrypted and any doubt
about who sent it, how far a message of yours got, who has read up to it, who reacted
per emoji, and—for an edited message—its current and previous versions newest first with
the original marked (up to 50 versions, edits by the original sender only). `v` there shows
the event as the server sent it, or as this device decrypted it, which `c` copies.

Click a sender's name, choose **User info** from the message menu (`m` or palette
`Ctrl-P`), press `Enter` on a member in Room info (`F4`), or open a `matrix.to` user link
or user-search result to view their profile, verification state and shared rooms (press
`Enter` to jump to one, `c` to copy their ID), mention them, open a chat, verify or ignore
them, or change their role / remove / ban them in the current room. Open **Settings → Profile**
(`F2`, `Ctrl-P`, or click your name badge on the message box's top border) to update your
display name or avatar picture (`Tab` completes file paths, or drop an image file onto the
window), and use **Name in room…** in Room info (`F4`) to set or clear a per-room display name.
In `Ctrl-N`, **Join a room** searches your homeserver's (or another server's) list of public
rooms, and matrix.org's when yours has nothing for the search; a room's address
(`#room:server`) or a matrix.to link goes straight to that room, a person's (`@name:server`) to
their profile. Rooms are previewed before joining or knocking; opening an unjoined room link
uses the same preview. While the server makes a new direct chat, its window has a **Message**
field for the first message: what you type there (`Enter` makes a new line) goes into the chat's
message box as the chat opens, for you to send. If the chat cannot be started, or your login ends
meanwhile, the text waits for the next try. It is stored nowhere until the chat opens: `Esc` asks
before it drops what you wrote (press it again), **Quit** asks too, and so does the browser before
the page closes or loads again.
In Room info (`F4`), see which spaces the room belongs to (`In spaces`), the server's
message retention policy when advertised (`Retention`), and any room image packs (with
**"Use this pack in all rooms"** on stable packs); moderators can accept, decline, or ban
incoming join requests, and expand **Room settings** above Members to inspect or (where
allowed) change who can join, whether guests (people without an account) may, whether the room
is listed in your homeserver's public directory, read future history, turn encryption on, set
the room picture, manage main/alternate/local addresses, mark direct chats, or adjust action
permissions. **Who can join** also has "Members of a space" (from room version 8) and "Space
members or knock" (from version 10): tick with `Space` or a click the spaces whose members may
join without an invitation, then **Save**; conditions matrix-rat does not know stay in the rule
as they are. Listing a room in the public directory asks first, since anyone on the server can
then find its name, topic and picture there; taking it off does not, and the server may refuse
either. **Upgrade room…** there moves the room to a new room of the server's current
version (after a confirmation: the old room is closed for good, members follow by themselves);
it is greyed with the reason for those without the power to close the room, and in bridged
rooms ("A bridged room can't be upgraded here."). A room that was replaced shows a banner
`"This room continues in …"` with `" Go to new room "`: only that joins the new room (never by
itself), and once you are in the new room the old one leaves the room list (a link to it, or
**Go to old room**, brings it back). Leaving the new room leaves the older ones it replaced
with it, if you are still in them. The new room's first line leads back with
`"↖ Go to the old room"`; both ways are in the command palette too. Rooms with an active call show `● call` in the list and a `"call in progress"`
banner with `" Open call "` (`V` opens the room's verified `matrix.to` link in the browser);
incoming calls show a ringing banner/notice with `" Decline "`.

**Lists that change while you look at them.** In Room info (join requests, a space's rooms, image
packs, addresses), the ignored users, the pinned and the saved messages, the highlight stays with
its entry, wherever that moves. When the entry itself goes, because someone took back a request to
join, say, or because you just removed it, nothing is highlighted until you choose: `↓` goes to the
entry that has come to its place, `↑` to the one above. So `Enter` or `Del`, pressed twice or a
moment late, never acts on another one. For a moment after a change nothing else does either: a
click is not taken where something else stood just before, nor a key right after such a click, nor
one where the same steps would have led to another entry in the list you saw. The status line then
says that the list just changed.

**An invitation to you** has **Accept** and **Decline**. Decline asks first, in the invitation's Room
info: `Enter` or a tap there declines it, `Esc` keeps it. **A room you asked to join** has **Withdraw**,
which asks the same way before it takes your request back.

**Inviting someone** (`/invite`, "Invite someone…" in Room info, or the command palette) says
what they will be able to read of the past. In an encrypted room whose history is open to new
members there is a switch, **Share past messages**, on by default: with it on, the keys to what
was written before go out with the invitation, and the person reads it as soon as they join; with
it off (`Tab`, then `Space`, or a click) they read only what is written from then on. Keys once
sent cannot be taken back. In a room where you are not allowed to invite anybody, that is said
before the popup opens (for a room that you have not opened yet, the server says it).
Where there is nothing to choose, a line says what holds in that room:
its **Who can read history** setting shows newcomers only what comes after them, the room is not
encrypted and they can read it all, or this device or account cannot share yet (verify it, or set
up recovery). Accepting a join request shares in the same way: a line above the requests says so
beforehand, and the answer says that it happened.

Before past messages go to someone you have met before, matrix-rat asks the server which
encryption identity they have now. If it changed, the switch goes off and the popup says why: most
people reset it themselves, so ask them, and turn the switch on if you want to share all the same
(which takes the reason on screen and a moment to read it). If the server does not say, the switch
goes off too, and says that instead; if it only cannot reach the person's own server, matrix-rat does
not get to see that, and goes by the identity it knows. Someone you had verified, and whose
verification no longer holds because their identity or yours changed, gets no past messages until
you verify them again or withdraw the verification in their User info. Accepting a join request
opens the same popup in these cases, and `Enter` there accepts it. Where the switch went off by
itself and you left it off, the answer says "without past messages".

**When someone's encryption identity changes** (they reset it, or someone may be listening
in), the room says so above its messages: `"⚠ Bob's identity changed"` with
`" Accept "`, or, for someone you had verified, `"⚠ Bob's verified identity changed"` with
`" Withdraw verification "` (on a narrow screen `"⚠ Verified identity changed"`, and the name and
`" Withdraw "` in the row below); with several people, `"⚠ 3 people's identities changed"` and
`" Details "`, which lists them (`Enter` accepts or withdraws for the selected one, `i` or a
click on the name shows their details). Their details say it too, under **Security**, with
**Accept new identity** or **Withdraw verification**. Nothing is held back meanwhile:
messages still reach them. Ask them another way first; then accept the new identity or
verify them again. The decision is about the person, so it counts in every room at once.
It is also about the identity you were told of: if theirs changes once more before you
decide, matrix-rat does nothing, says so, and warns of the new one. Just after the line or the
list changed, its buttons wait a moment, so that a second press does not meet the next person.
The palette (`Ctrl-P`) offers the same while a room warns.

**When your own encryption identity was replaced** (most often because you reset it with
another app), the people you had verified are not verified any more, though it is not them who
changed anything. For them the room says `"⚠ Bob: your verification no longer counts"` with
`" Details "`, and the status line says `"⚠ your identity was replaced — details"`. Verify this
device again first, then the people. **Withdraw verification** waits until this device is
verified again. If somebody's identity did change meanwhile, the room says that instead. (To
tell the two apart, matrix-rat has to have seen them verified once: as it happened, in an open
room, or in their details.)

**Sessions and keys** live in the settings (`F2`) and the command palette (`Ctrl-P`):

- **Sessions** lists where your account is logged in, with a warning for every session
  that is not verified. `r` renames one, `v` verifies it by emoji comparison (a verified
  one too: that is how it gets your signing keys if it lacks them), `Del` signs
  it out (the server asks for your account password; on servers with single sign-on or an
  account service, matrix-rat shows that service's page for it instead), `a` shows the
  addresses the sessions were last seen at.
- **Add a device with a QR code** (`n` in Sessions, or "Add a device with a QR code…" in
  the palette): a new phone or computer logs in without your password or recovery key.
  matrix-rat shows a QR code; scan it with the new device (in Element X: "Sign in with QR
  code" on its login screen). The new device shows two digits: type them here. Then
  approve the login on your server's page, which `o` opens and `c` copies the address of
  (on any device; nothing opens by itself). The new device is then logged in, verified
  and has your keys, and older messages come from your key backup. `Esc` ends it at any
  step, and a code nobody used ends by itself after a few minutes (ten on Tuwunel, five
  on Continuwuity); a login you had approved already may then still go through, without
  the keys, and can be signed out in the list. Continuwuity also counts requests: with its
  default of 30 a minute (`unauthenticated_request_ratelimit`) a code dies after about a
  minute, so have the new device ready. This needs a server with a login service (OAuth)
  that offers it, a matrix-rat that logged in **by the browser** (not with a password),
  and this device verified, with your signing keys; else the entry is greyed and says
  which is missing.
  The code needs a window of 80×24 on current servers (it then takes the whole window);
  where it is larger, matrix-rat says which size it needs.
- **Key backup** says in plain words what the server has (asked when you open it; if it
  cannot be asked, that is what it says), whether this device saves its keys to a backup
  and how far its uploads are, and whether recovery is set up; if this device still
  needs the recovery key, it can be entered from there (`k`). `s` **sets up key backup
  and recovery** on an account that has neither: your message keys are backed up on the
  server, encrypted, and you get a recovery key (an account without an encryption
  identity gets one on the way; the server may ask for your password, or, with an
  account service, for your approval on its web page: an account that logged in there is
  never asked for its password here). **Encryption** in the settings sets up the identity
  alone, in the same way. `r` makes a **new recovery key**
  on a verified device that has all of your keys; the old key stops working, so this is
  asked twice, and Enter alone keeps the old key each time. The key is
  shown once, in groups of four: **Copy** (`c`), **Save as .txt** (`s`: a file only you
  can read, in the download folder unless you name another place, never over an
  existing file) and **I've saved it**, the only way to close it; until then neither
  quitting nor the browser's Reload throws it away (an update started in another tab
  waits for it too). While the key is being made, the
  first Quit (or Reload) waits and says so, and a second one within a few seconds
  leaves anyway, without the key. If matrix-rat ends some other way before
  **I've saved it** (killed, or a phone that drops the page), its next start says so
  and offers **Make a new key**, **I have it**, or **Later** (asked again at the next
  start; until then this page says that the key may not be saved). Both are in the
  command palette too ("Set up key backup and recovery…", "Reset recovery key…"), greyed
  with the reason where they cannot be done. `e` exports all message keys of this device to a file protected
  by a passphrase, `i` imports such a file (from matrix-rat or Element); drop the file
  on the window instead of typing its path.
- **Catch messages** (`c` in **Key backup**, or "Catch messages while logged out…" in the
  command palette; off until you turn it on) is for the time when **no device of yours is
  logged in**. What is sent to you then in encrypted rooms can otherwise never be read,
  because nobody was there to get the keys. Turned on, your homeserver holds a stored
  device that receives them, locked with a key only your recovery key opens. Log in
  again, enter your recovery key, and matrix-rat fetches what waited; messages in rooms
  that are open already turn readable without a restart. (A device that logged in with a
  QR code, or was verified by emoji, never had the recovery key: enter it here, under
  **Catch messages**, to fetch what waited.) Turning it on asks for your
  recovery key once (right after you made a new one it is offered without typing). It
  holds for your account, on every device: any app that knows it takes part, and it is
  turned off for all of them in the same place. It needs recovery to be set up, a
  verified device, and a homeserver with dehydrated devices (MSC3814, not part of the
  Matrix standard yet: Tuwunel has it, many others do not); where something is missing the
  button is grey and says what. When you choose **Log out** in the settings and it is on, the
  question to confirm says that messages are caught.
- A message that could not be decrypted says why. `d` (or "Try decrypting again" in its
  menu) looks for its key once more. Where the recovery key may help, its menu has "Enter
  recovery key…": also on a device that is not verified yet, beside verifying it.

<div align="center">
<img src="docs/screenshots/palette.svg" alt="The command palette, filtered by typing" width="860">
</div>

### Code

**Sending code.** Put a short piece inside a line between single backticks:

```
the fix is `cargo update -p ring`
```

For several lines, put a line of three backticks before and after, with the language
right after the first three. A line break in the composer is `Shift-Enter` (or
`Alt-Enter`); plain `Enter` sends. Pasting code that has line breaks keeps them, so you
can type the first line, paste, and type the last:

````
```rust
fn main() {
    println!("hi");
}
```
````

Two shortcuts, for keyboards where a backtick takes three key presses:

- `/code bash ls -la /tmp` sends a code block without any backticks. The first word is the
  language if it is one (`/code ls -la /tmp` works too); lines after the first, typed with
  `Shift-Enter`, belong to the block.
- All on one line also works: ```` ```bash ls -la /tmp``` ```` is sent as a proper block.

Longer pieces are easier in your editor: `Alt-V` opens it with what you have typed so
far, and what you save comes back into the composer to be sent.

**Reading code.** A block keeps its indentation and is never re-wrapped. If its sender
named the language (`bash`, `sh`, `rust`, `py`, `js`, `ts`, `json`, `yaml`, `c`, `go`, … about
75 are known, though not `nix` or `toml`), it is
coloured: keywords, strings, comments, numbers, types and function names. Without a
language it is shown in one colour.

**Copying code.** A block shows a small `copy` at the right end of its first line: click
it. By keyboard: `↑` from the composer to the message, then `C`. With several blocks in
the message you pick one from a list. You get exactly the code, without the backtick
lines, ready to paste into a terminal or a file. (`c` copies the whole message instead.)

## Make it yours

Everything is optional. The settings menu (`F2`) covers the common choices and writes
them into `~/.config/matrix-rat/config.toml`, keeping your comments; a few settings
exist only in that file (marked below). If `config.toml` is a link (home-manager's, say),
the file it points to is written and the link stays; where that file cannot be written,
a change made in the menu lasts until you quit, and the app says so. A setting whose
value is not understood keeps its default (only `remove_picture_metadata` counts as on)
and is named when the app starts; the rest of the file still counts. Only a file that is
not valid TOML at all stops the start; the browser app sets such settings aside in its
storage instead, says so, and starts with the defaults.

### Themes

Thirteen themes are built in; `F3` cycles them. The default, `rat-dark`, has a light
partner, `rat-light` (flat, newsprint-like), which it turns into when your desktop or
browser is light, unless `theme_light` names another theme. `theme = "terminal"` uses your terminal's own
colours, and `theme = "high-contrast"` is black and white with a few strong colours. With
the environment variable `NO_COLOR` set, every theme is shown without any colour: what is
selected or a badge is reversed, the room-list cursor underlined. Over SSH, `COLORTERM` is
usually not passed on, so themes are approximated in 256 colours; setting
`COLORTERM=truecolor` restores full colour when your terminal supports it. Switch on
**Follow dark/light** in the settings (`theme_dark` and `theme_light` in the file) to use
one theme by day and another by night, following your desktop.

Theme files in `~/.config/matrix-rat/themes/` are reloaded the moment they change, so
wallpaper-driven tools can recolour the app while it runs. Templates for **Noctalia**,
**matugen**, **wallust** and **pywal** are built in:
see [contrib/themes/README.md](contrib/themes/README.md).

<div align="center">
<img src="docs/screenshots/theme.svg" alt="A thread, in another theme" width="860">
</div>

### Keys

Rebind anything in **Settings → Key bindings**: press `Enter` on an action, then the new
key. Or write it down:

<details>
<summary>Key bindings in <code>config.toml</code>, action names and the vim preset</summary>

Open the interactive editor via **Settings → Key bindings** (`F2`) or edit `~/.config/matrix-rat/config.toml` directly (`F1` opens the key overview, unless you bind that to another key):

```toml
# Optional preset: "default" (off by default) or "vim"
preset = "vim"

[keys.global]
settings = "f5"
cycle_theme = "none" # or [] to unbind

[keys.timeline]
reply = ["enter", "R"]
```

Entries placed directly under `[keys]` (outside `[keys.<context>]`) apply to each action's default context. Within one context, duplicate keys warn and the last declaration in the file wins; pane contexts (`sidebar`, `timeline`, `composer`) shadow `global`. Unbinding every `quit` key restores `ctrl-q` automatically so you cannot lock yourself out. Plain printable characters always type into the composer box regardless of global or preset bindings. The settings, the command palette, the find bar, the search of all rooms, a room's info and a menu are closed by the key that opens them, whichever you choose (a plain character is typed where the window takes text).

**Key syntax and terminal limits**

- **Modifiers**: `ctrl-`, `alt-`, `shift-` (case-insensitive, e.g. `ctrl-q`, `alt-up`, `shift-enter`).
- **Named keys**: `enter` (`return`), `esc` (`escape`), `tab`, `backtab`, `space`, `backspace` (`bs`), `del` (`delete`), `ins` (`insert`), `home`, `end`, `pgup` (`pageup`), `pgdn` (`pagedown`), `up`, `down`, `left`, `right`, `menu`, `f1`–`f12`.
- **Characters**: any single non-control character (`e`, `R`, `/`, `?`).
- **Rejected combinations**: `ctrl-i` (Tab), `ctrl-m` (Enter), `ctrl-[` (Esc), and `ctrl-c` (clear draft) are reserved by terminal input/app behaviour; write `"R"` instead of `"shift-r"`, and omit `shift-` with `ctrl-`/`alt-` on characters because legacy and normalized terminal input do not keep them distinct.

**Action names**

- **Everywhere (`global`)**: `quit`, `suspend`, `focus_next`, `focus_prev`, `focus_sidebar`, `focus_timeline`, `focus_composer`, `focus_left`, `focus_right`, `focus_up`, `focus_down`, `focus_room_filter`, `help`, `cycle_theme`, `toggle_sidebar`, `back`, `page_up`, `page_down`, `emoji`, `attach`, `record_voice`, `search`, `search_all`, `space_next`, `space_prev`, `space_info` (unbound by default), `room_prev`, `room_next`, `room_active`, `last_room`, `jump_to_date` (unbound by default), `send_notice` (unbound by default), `settings`, `palette`, `new_room`, `room_info`, `leave_room`, `invite_user`, `accept_invite`, `decline_invite`, `withdraw_knock`, `start_verification`, `close_thread`, `context_menu`, `jump_to_unread`, `toggle_unread`, `mark_all_read`, `close_chat` (unbound by default: close the chat and show the room list, what a click on **Rooms** in the rooms bar does), `doctor`, `gallery`, `archive_room`, `catch_up` (these four unbound by default), `filter_unread`, `filter_people`, `create_poll`, `stickers` (these two unbound by default), `decline_call`, `identity_changes`, `accept_identity`, `withdraw_verification` (these four unbound by default).
- **Room list (`sidebar`)**: `sidebar_up`, `sidebar_down`, `sidebar_top`, `sidebar_bottom`, `sidebar_open`.
- **Messages (`timeline`)**: `select_older`, `select_newer`, `reply`, `edit`, `react`, `delete`, `delete_with_reason` (unbound by default), `copy`, `copy_code`, `save`, `open`, `open_external`, `open_call`, `open_thread`, `jump_to_reply`, `pin_message`, `forward_message`, `user_info` (unbound by default), `message_details`, `open_pinned`, `threads`, `save_for_later`, `remind_me` (unbound by default), `saved_messages`, `retry_decryption`, `jump_to_newest`, `jump_to_oldest`, `play_audio`, `pause_audio`, `audio_back`, `audio_forward`, `audio_speed`, `transcribe`, `translate`, `transcribe_again`, `translate_again` (these two unbound by default), `go_to_new_room`, `go_to_old_room` (these two unbound by default: the banner of a replaced room and the first line of its new room lead there).
- **Composer (`composer`)**: `send`, `newline`, `cancel_compose`, `compose_in_editor`, `paste_picture`, `play_voice_note`, `edit_last` (edit your last message; no key by default, so use "Edit your last message" in the command palette (`Ctrl-P`), or give it one, e.g. `edit_last = "f8"` under `[keys.composer]`; `Esc` cancels the edit, with the `vim` preset `Ctrl-C`).

Many of these have no key by default and are reached from menus or `Ctrl-P` (open `F1` or **Settings → Key bindings** to see which ones are bound); give any of them a key here.

**The `vim` preset**

Setting `preset = "vim"` keeps the default keys and adds:

- **Room list (`sidebar`)**: `j`/`k` move cursor, `g`/`G` top/bottom, `l` focus messages, `i` focus composer, `/` find in room.
- **Messages (`timeline`)**: `j`/`k` select newer/older message, `g`/`G` oldest/newest, `h` focus room list, `l`/`i` focus composer (so `message_details` has no key there unless you give it one), `/` find in room.
- **Composer (`composer`)**: `Esc` goes to the messages (plain letters and symbols always type), and `Esc` in the messages goes back to the composer. So `Esc` does not close the chat with this preset; to have that, give `back` a key of its own under `[keys.composer]`, e.g. `back = "alt-q"`.

</details>

### Other settings

| Setting | What it does |
|---|---|
| `room_previews` | latest message under each room, larger room pictures |
| `link_previews` | `"off"` (default), `"unencrypted"` or `"all"`: a preview (title and two lines) under messages with a link, for the first link. **Your homeserver fetches the link**, see Good to know |
| `date_style` | the date next to the time on messages from an earlier day (yesterday too), as in `14:05 - 16 Dec`; today's messages show the time only. `"day-month"` (default: `16 Dec`, and `16 Dec 2025` from twelve months back), `"dd.mm.yy"` (`16.12.25`), `"iso"` (`2025-12-16`), `"us"` (`12/16/25`) or `"off"` (the time only). Never guessed from the system's language settings; the day lines between days (`Today`, `Yesterday`, `Tue 3 Nov 2026`) stay as they are. In a narrow window the date goes before the time does. At midnight today's messages get their date without a restart. Also **Date style** in the settings (in the browser too) and the command palette |
| `skin_tone` | skin tone applied live to modifiable emoji in the Quick-React Pill, the emoji picker and its recent row: `"default"` (default), `"light"`, `"medium-light"`, `"medium"`, `"medium-dark"` or `"dark"`. Also **Skin tone** in **Settings → Appearance** (`F2`) and the command palette |
| `big_emoji` | `true` (default): a message of one to five emoji and nothing else is drawn big, one or two in three rows, more in two. In the browser, and in terminals with kitty's text sizing protocol ([kitty](https://sw.kovidgoyal.net/kitty/) 0.40 or later); see Good to know. Also **Big emoji** in **Settings → Appearance** and the command palette |
| `animated_images` | GIFs, animated WebP and APNG pictures and stickers, in the browser and in terminals that can play them (kitty, Ghostty 1.4): `"auto"` (default) plays them in the chat and viewer while visible, `"click"` shows a `GIF` badge and plays one when you open it (`o`, `v` or a click; once more opens the viewer), `"off"` shows them still. In the browser, `prefers-reduced-motion: reduce` behaves like `"click"`. See Good to know. Also **Animated pictures** in **Settings → Appearance** and the command palette |
| `quick_reactions` (file only) | up to 7 unique Unicode emoji or `:shortcode:` / `shortcode` names (each at most 64 UTF-8 bytes, no toned duplicates of the same base emoji) for the floating Quick-React Pill, e.g. `["👍", ":rocket:", "fire"]`. Empty, duplicate, over-long or unknown entries fall back to the 7 defaults (`👍`, `❤️`, `😂`, `🎉`, `😮`, `😢`, `🔥`) with a warning |
| `do_not_disturb` | `true`: no notifications for now. The switch "Do not disturb" in the settings and the command palette (type `dnd`) changes it; the status line says when it is on |
| `window_title` | `true` (default): the terminal's title is `matrix-rat (3)` while 3 messages wait, `matrix-rat` when none do: the numbers on the room list's badges added up (messages, not rooms; muted rooms, invitations and join requests do not count; do not disturb changes nothing), never a room's name. The title from before is put back when matrix-rat ends, and around `Ctrl-Z` and the editor, in terminals that keep a stack of titles (xterm, kitty, foot, Alacritty and others; elsewhere the shell usually sets its own again). `false` (or "Unread count in title" in the settings): the title is left alone |
| `sidebar_hidden` | `true`: the room list is put away (`Ctrl-B` changes it) |
| `sidebar_width` | width of the room list (or drag the divider) |
| `rooms_bar` | `true` (default): while the room list is out of sight (put away with `Ctrl-B`, or a chat is open in a window below 60 columns), a line above the chat with **☰ Rooms** and the rooms that have new notifications. `false` (or "Rooms bar" in the settings): no such line, the chat has it |
| `esc_closes_chat` | `true` (default): `Esc` in the composer, with no reply, edit or thread left to step back from, closes the chat and goes to the room list. `false`: `Esc` stops at the composer |
| `read_receipts`, `read_markers`, `typing_notices` | what others see of you, and what you see of them |
| `remove_picture_metadata` | `false` (default). `true`: the pictures you send go without their metadata (the place, the time, the camera, comments), and a picture it cannot be removed from is not sent. **Not videos and other files**, see Good to know. Also **Remove picture metadata** in the settings (in the browser too) and the command palette; `matrix-rat serve` goes by it as well, as it was when `serve` started. A value that is neither `true` nor `false` counts as `true` |
| `search_history` | `true` (default): once a session, shortly after the start, three months of every room's messages are fetched in the background, so that `Ctrl-G` finds them; it costs data and disk (see Good to know). `false` (or "Search history" in the settings): search finds what was loaded while you used matrix-rat |
| `notifications` | on or off in the menu; in the file also `"desktop"` or `"terminal"` instead of `"auto"` |
| `download_dir` | where `s` saves attachments. A file appears there under its name only once it is complete; the hidden `.matrix-rat-….part` file it is written into first is removed at the next start if matrix-rat was killed meanwhile |
| `audio_player` | what plays voice and audio messages in the app (`x`): `"auto"` (default) takes the first of `mpv`, `ffplay`, `pw-play`, `paplay` and `aplay` found on `PATH`; or a command line of your own, such as `"mpv --volume=70"`, to which the file is added at the end (split into words like `$EDITOR`, no shell). It must play the file and end when the sound does. Also **Audio player** in the settings, which says what was found. See Good to know |
| `audio_speed` | voice and audio playback speed: `"1x"` (default), `"1.25x"`, `"1.5x"` or `"2x"`. Also `X`, clicking the speed on the audio bar, or **Playback speed** in the settings |
| `audio_recorder` | what records voice messages: `"auto"` (default) takes the first of `parec`, `parecord`, `pw-record`, `ffmpeg` and `arecord` that is on `PATH` and whose sound server is there (PulseAudio's socket, which PipeWire usually answers on too, PipeWire's own, or an ALSA device that records), and offers recording only where a microphone is plausible (ALSA lists a device that records, or `PULSE_SERVER` names a server; with a server named there, only it is recorded from). **Over SSH** `"auto"` offers nothing, as with playing: the microphone would be the far machine's. Or a capture command of your own, to pick a device or to record over SSH all the same, such as `"parec --device=<your microphone> --raw --format=s16le --rate=48000 --channels=1"` or, with PipeWire 1.4 or newer (older ones cannot write to their output), `"pw-record --target=<your microphone> --raw --format=s16 --rate=48000 --channels=1 -"` (split into words like `$EDITOR`, no shell). It must write raw sound (signed 16-bit little-endian, mono, 48 kHz) to its standard output and end on `SIGTERM`. The sound is encoded to Opus by `opusenc` (the package `opus-tools`), else `ffmpeg`; `opusenc` writes its own name and version into the file, as encoders do, which the room can see, and nothing else of your machine is in it. Nothing is run to find all this out. Also **Voice recorder** in the settings, which says what was found |
| `transcribe_command` | what turns a voice or audio message into text under it (`W`): `"auto"` (default) is `whisper-cli` of [whisper.cpp](https://github.com/ggml-org/whisper.cpp) if it is on `PATH` and `transcribe_model` names a model; or a command line of your own, to which the audio file is added at the end and which writes the text to its standard output (split into words like `$EDITOR`, no shell). Also **Transcribe with** in the settings. See Good to know |
| `transcribe_model` | the model file for `whisper-cli`, e.g. `"~/models/ggml-base.bin"`. Empty (default): `"auto"` transcribes nothing and the button is not shown. Also **Whisper model** in the settings |
| `translate_command` | the command line that translates a message (`L`). Empty (default): translating is not offered. It gets the message's text on its standard input, the language as `{lang}` in its arguments and in the variable `MATRIX_RAT_TRANSLATE_TO`, and writes the translation to its standard output (split into words like `$EDITOR`, no shell). Also **Translate with** in the settings. See Good to know |
| `translate_language` | the language to translate into, handed to your command as you write it (`"en"` by default; a code or a name, whatever your command understands). Also **Translate into** in the settings |
| `keep_notes` | `false` (default): transcripts and translations are gone when matrix-rat ends. `true` keeps them in `notes.json` in the profile's data folder, **as plain text outside the encrypted store** (see Good to know). Also **Keep transcripts** in the settings |
| `summary_command` | the program that summarises unread messages (or the last ones, `/catchup N`) for **Catch up**: a command line of your own (split into words like `$EDITOR`, no shell). It gets their text on its standard input, one message a line, and must print the summary and end with exit code 0. Empty (default): catching up is not offered. Also **Summary command** in the settings. With an online service the text of encrypted rooms leaves your machine: see Good to know |
| `mouse` | turn off to use the terminal's own text selection |
| `images` (file only) | `"auto"`, `"halfblocks"` or `"off"` |
| `notification_icon` (file only) | the program's icon in desktop notifications: `"color"` (default), `"outline"` (a line drawing in one colour) or `"generic"` (the desktop's own new-message icon). matrix-rat's icons are used when they are installed (the Nix package does that, see [`assets/`](assets/README.md)), else the desktop's own |
| `notification_preview` (file only) | `false` hides message text, names and pictures in notifications |
| `notification_click_command` (file only) | a shell command run when a notification is clicked, to bring the terminal window to the front (see [docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md)) |
| `secret_store` (file only) | `"file"` (default), `"keyring"` to keep the store's key in the system keyring, or `"auto"` |

`--profile <name>` keeps several accounts apart (see
[Several accounts](#several-accounts)). Besides the app itself there are
`matrix-rat doctor` (what matrix-rat finds here, see below) and the commands
[for agents and scripts](#for-agents-and-scripts): `serve`, `rooms`, `send`, `read`,
`listen`, `download`, `send-file` and `mcp`, and, for those who run a homeserver,
[`push-gateway`](#a-push-gateway-for-your-server). `matrix-rat --help` lists them all.

## Several accounts

One profile is one account. `matrix-rat --profile work` starts the profile `work`;
without `--profile` it is the profile `default`. A name is made of letters, digits, `-`
and `_`, 64 at most. A profile that has no login yet starts with the login form, like
the very first start.

- **Each profile has its own** login, message store (with its encryption keys), search
  index and log, in `~/.local/share/matrix-rat/<profile>/` and
  `~/.local/state/matrix-rat/<profile>/` (under `XDG_DATA_HOME` and `XDG_STATE_HOME`
  where these are set). With `secret_store = "keyring"` the keyring entry is per profile
  too.
- **All profiles share** the settings file `~/.config/matrix-rat/config.toml` and the
  themes beside it: keys, theme and settings are the same in every profile.
- **Different profiles run side by side**, one window each: `matrix-rat` in one
  terminal and `matrix-rat --profile work` in another.
- **The same profile cannot be opened twice.** Whoever starts first holds the profile
  until it ends (also when it is killed). A second start ends at once with
  `matrix-rat is already running with profile "work"; use --profile <name> to start a
  second account`. `matrix-rat serve` holds its profile exactly like a window does.
  `--demo` runs on a profile of its own, whatever `--profile` says, so it starts beside
  a running matrix-rat; one demo runs at a time. `rooms`, `send`, `read`, `listen`, `download`, `send-file`
  and `mcp` hold nothing themselves, but they only work while a `matrix-rat serve` runs on that
  profile: they talk to it. `matrix-rat doctor` holds nothing and runs anywhere, also
  beside a running matrix-rat.

There is no command that lists or removes profiles; a profile is its two folders.

- **To list them:** `ls ~/.local/share/matrix-rat/`. Every folder there is a profile
  that was started at least once.
- **To remove one:** have your recovery key first. Either way below, the encryption
  keys in the profile's store are gone, and they may exist nowhere else. Then start the
  profile and choose **Log out** in the settings (`F2`), then once more to confirm
  (the confirmation says so when key backup is not on, messages are not sent yet or
  stores of earlier logins of the account go with it). It says how many messages wait, in all
  rooms, also those you have not opened since the start, or that some may wait where
  matrix-rat cannot tell. **Log out** at the login screen says the same.
  Logging out tells the server to end the session and deletes the login, the message
  store with its keys and the search index. Quit, then delete what is left (the lock file
  and the logs):
  `rm -r ~/.local/share/matrix-rat/work ~/.local/state/matrix-rat/work`. Deleting the
  folders without logging out removes the same, but leaves the session listed on your
  account and, with `secret_store = "keyring"`, the profile's entry in the keyring.
- **A session that does not open is kept.** When a start cannot open the saved session
  (the keyring is locked, the store cannot be read), the login screen says why and
  offers **Try again** first: mend the cause, then press it. Logging in instead makes a
  new device. The earlier login's store is not deleted then: it is set aside, with its
  key, in `store.previous.1` (then `.2`, up to 20) of the profile's folder, which holds
  its `store` folder and its `session.json`. To use it again, quit, move the current
  `store` and `session.json` into a folder of their own (rather than deleting them),
  then move the two from `store.previous.<n>` in their place. Messages that waited to be sent
  in that store go out then, also those that came back as drafts after the login since. A
  session the server ended keeps its store and key the same way until the next login.
  **Log out** deletes the set-aside stores of the same account with the rest (its
  confirmation says how many); those of other accounts, and ones whose account is not
  known (an older build's `store.previous`), stay. Where the
  new login takes over the keyring entry of the old one (the same device), the old key
  first gets an entry of its own, named for the folder it was set aside in with a random
  part (its `session.json` names it; with `secret_store = "file"`, or `"auto"` while
  it keeps the key in the file, no entry is taken over, and the old one stays as it
  is).
  While a login with a QR code is under way, its store is in `store.login` beside
  `store`: it takes that place once the login is complete, and is deleted if it is not.
  One that was left (matrix-rat was killed in the middle) is never opened; the next login
  with a QR code or a logout deletes it.
  The browser app keeps them too, in the page's storage (`localStorage`): up to 20, as
  `mr.previous.<n>.session` (the session, without its tokens) and
  `mr.previous.<n>.passphrase` (the key of its stores in IndexedDB), though it has no
  way yet to open one again. Of each account the newest one that still has its stores stays
  until a logout; the others are deleted for good, keys and all, 30 days after they were set
  aside, but not before their account has logged in again and got back what waited in them to be
  sent. A session the server ended stays in `mr.session`, without
  its tokens, until a login sets it aside or a logout deletes it. The stores a logout
  leaves for the next start to delete are listed in `mr.logged_out` until they are
  gone. The room that is open is kept for this tab alone (`mr.open_room` in
  `sessionStorage`, its ID), so that a reload opens it again; closing the tab or a logout
  forgets it. A tab that had stopped and loads itself again because its login ended in another
  tab keeps a mark for that moment there, too (`mr.logged_out_elsewhere`, nothing of the
  account). A tab that loaded itself again because the browser had put it to sleep in the
  middle of its work keeps the times of that there (`mr.load_again`), so that it does not do
  so again and again. A tap on **Reload** in a tab that another one took the session from
  leaves its time there (`mr.take_back`), and the start it leads to takes that out again.
  A profile last used by a newer
  matrix-rat (it marks the profile's form in a `format` file beside `session.json`, in
  the browser under `mr.format`) is left alone: nothing of it is opened or changed, the
  login screen offers only **Try again** and names the version to use, and `serve`
  stops with exit code 78. A store whose key database is missing or empty is never
  opened either (that would give the device new keys); the start says so instead. A
  message or media cache that would not open is no reason to log in again: it is set
  aside in `store/damaged-cache.1` (then `.2`, …), the session starts with an empty
  one, and a notice says so. A session that ends (a logout, an expired session) closes
  its stores and its search index before anything else touches them. A login sets no
  store aside, nor a start a cache, while matrix-rat still has the store open: nothing
  changes then, and the login screen says that the local store is still in use and
  nothing was changed (try again in a moment).

## Good to know

- **The rooms bar.** While the room list is out of sight (put away with `Ctrl-B`, or a
  chat is open in a window below 60 columns) the line above the chat reads
  `☰ Rooms R ³ D ¹²` (`‹ Rooms` in the browser). A click on **Rooms** closes the chat and shows the room list in its
  place (while you edit a message it asks you to finish or cancel the edit first;
  the empty rest of the line does nothing). After it come the rooms with new
  notifications, the newest on the left and never the open one: each with the picture
  or the coloured initial the room list shows for it, and its count in small raised
  digits behind it, in the colours of the list's badge (a mention stands out). They
  are the rooms and the numbers the window title adds up: muted rooms, invitations
  and rooms that are only marked unread are not among them. A click on one opens it,
  a right-click gives the room's menu, and `Alt-N` opens the first of them, pressed again
  the next, and so on round. The line is left out where fewer than three lines would
  stay for the messages. When more
  rooms are active than fit, the line ends in `(4)>` for the four that are not shown;
  a click there shows the room list. "Rooms bar" in the settings (`rooms_bar = false`)
  turns the line off.
- **Spaces** narrow the room list (`Alt-S`, or the line above the list). Right-click
  that line, or `Ctrl-P` "Space info", for the space's info: name, topic, members and
  settings as for a room, and its **Rooms**, marked when you are not in one or when
  the space suggests it. `Enter` opens a room (or previews one you are not in, to join
  from), `Space` marks it suggested or not, `Del` twice takes it out of the space, and
  "Add a room…" picks one of your rooms or spaces to put in. A room's menu, its info
  and `Ctrl-P` offer "Add to a space…" and, while the list is narrowed to a space the
  room is in, "Remove from" that space. `Ctrl-N` creates a space; an invitation to one
  is with the other invitations, and once accepted the space is in the list of spaces.
  Changing what is in a space takes the right to do so there; where you may change the
  room as well, it names the space as its parent too. The demo (`--demo`) has a space to
  try all this on.
- **Several messages in a row** from one person share one line with their name and time
  (`● alice  09:15`); each message after the first starts with a muted `·` under that
  `●`, on its first line only (the further lines of a long one keep the plain indent).
  It takes no row of its own and is there without colours too (`NO_COLOR`). An action
  (`/me`) names its sender itself and has none; after it, after the "new" line, a day's
  line or a line of the room's (a join, say) the name comes again.
- **Search reaches back three months.** `Ctrl-G` searches the messages kept on this
  device. So that it finds older ones too, matrix-rat fetches about three months of
  every room's messages in the background, once a session, starting about ten seconds
  after the room list is in: a room at a time, a second apart, the most recently active
  rooms first, and no more than about 4 000 messages of a room. The search box says how far it
  has got ("Fetching older messages, back to 28 Aug…", then "back to about 28 Aug"); a
  search while it fetches finds what has come so far. The first run fetches the most and
  takes a while; later ones read what is already stored, in seconds, and ask the server
  only for what is missing. What is fetched stays in the encrypted message store and the
  search index (see **Several accounts** for where they are), and takes disk space. If
  matrix-rat is closed before the search index has taken it all in, the next start indexes
  the stored messages again (some CPU, no data). Encrypted messages are found once their
  keys are there (from the key backup or another device).
  "Search history" in the settings (`search_history = false`) turns it off, also in the
  middle of a run; `matrix-rat serve` never fetches.
- **Bridged chats** (Signal, WhatsApp…) name their bridge in the chat's title (`via Signal`)
  and in Room info. Their messages carry no warning, although the bridge encrypts them for
  the people on the other side. A `⚠` by a sender's name means that someone else, not this
  room's bridge, sent the message on their behalf: worth a look (`i` on the message says
  more).
- **A message or a change that could not be sent** says so after the message:
  `✕ not sent`, `✕ edit not sent` or `✕ deletion not sent`, with the reason where there is
  one, or a `✕` on the chip of your reaction. It can be on someone else's message too:
  your reaction, or your deletion as a moderator. Until it is dealt with, what you send
  after it in that room waits (`◌ waiting`). On such a message `Enter` tries again and
  `Del` throws away what did not go out: a discarded message comes back into the composer
  as you would type it again (an action with `/me`, a notice with `/notice`; nothing of a
  file, picture, sticker or poll), a discarded edit brings back the text before it,
  a discarded deletion keeps the message (`Del` once more deletes it), a discarded
  reaction is gone. The status line and the menu say which (`Del discard edit`,
  `keep message`, `remove reaction`). What failed in a way that passes (the connection
  was lost, the server was restarting or asked to slow down) says `trying again` and
  goes out by itself: after a pause of 5 seconds that grows to a minute, once the server
  answers again.
- **When the network is in trouble** the status line says so: `synced` stands there once the
  server has answered, and `no answer` when it has been silent for 40 seconds (one with nothing
  new answers every half minute). A sync that gets no answer for a minute and a half is started
  again and shows as `offline`; the browser shows that as soon as the device has no network. The
  terminal checks the connection at once when you come
  back to its window after a while or the computer wakes from sleep. A sync the server
  itself fails on twice in a row (an error of its own, not a gateway that cannot reach it)
  starts afresh, so that a server stuck on where the app last was does not keep it from
  what came since. Older messages that
  could not be loaded say so (`older messages could not be loaded`) and are asked for
  again when you scroll up or the connection is back, never shown as the start of the
  room; so are newer ones after a jump, when you scroll down or the connection is back.
  A popup that waits on the server (sessions, keywords, ignoring, reporting, room and
  space settings) says when the server did not answer in time. For a change in a room or
  of your own profile that is after half a minute to a minute and a half; joining, making or
  upgrading a room and a new picture may take longer. The server may have made the change all
  the same, so the popup says then that this is not known. The search for people in the new chat and
  invite popups stops after 30 seconds. A download that brings less
  than 4 KiB in 30 seconds is given up; a slow one goes on, within its own time (a picture
  gets a minute, a sound ten minutes, a video in the browser fifteen, a file forwarded
  between an encrypted and an unencrypted room half an hour). Saving an
  attachment into your download folder writes it as it arrives and goes on as long as
  data comes (up to 4 GB, and a day at most); it leaves nothing behind if it fails, and a
  file that says it is larger is refused at once. A disk that is full says so. The
  browser's own downloads get up to 30 minutes.
- **Over SSH** notifications go through the terminal, and the dark/light mode is detected
  once at start.
- **Notifications (terminal, browser, and Web Push):** See
  **[docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md)** for desktop click-focus commands
  (niri, Hyprland, sway), notification keywords (synced with your homeserver), Do not
  disturb, open-tab browser notifications & app badges, and opt-in **Notifications when
  closed** (Web Push, including iPhone/iPad 16.4+ Home Screen requirements and privacy).
- **Link previews** (Settings → Link previews, off by default) show the title and a short
  description of the *first* link of a message, under it, for the messages that are on
  screen. They come from your homeserver (`/_matrix/client/v1/media/preview_url`), which
  means **the homeserver fetches the link: it learns which links you are shown** (and
  the site learns the homeserver's address, not yours). Hence the choices: "unencrypted
  rooms" never asks for a message in an encrypted room (or in a room that is not known
  to be unencrypted yet), so that a link meant for the people in the room is not given
  to the server; only "all rooms" does. Only `http`/`https` links are asked about, never
  `matrix.to` or `matrix:` links, never links in messages from users you ignore, in
  deleted messages or in ones that could not be decrypted. Each address is asked about
  once per session (failures are remembered too), at most three requests are on their
  way at once, each with a ten-second limit, and nothing is shown for a server without
  the feature or with previews turned off, and no error either. What comes back is
  written by the linked site: it is shown as plain text (control characters and
  direction marks removed, lengths capped), never as formatting, and there is no image
  in this version. `o` still opens the link; a preview is part of its message, not
  something to select.
- **Writing in your editor** (`Alt-V`, or "Write in $EDITOR" in the command palette): the
  composer's text goes into a temporary file, matrix-rat gives the terminal to the
  editor (`$VISUAL`, else `$EDITOR`, split into words like a shell does, so `code --wait`
  and `emacsclient -t` work; with neither set you get a hint and no guess is made), and
  when the editor ends the file's text is put into the composer, not sent. The editor
  must stay until you are done (`code` needs `--wait`; one that returns at once gives
  back what you had). The file is named `….md`, readable by you only, kept in a folder
  of its own (with what the editor puts beside it, such as a swap file) in the profile's
  private folder in `$XDG_RUNTIME_DIR/matrix-rat/` (else under your state folder, and in
  the system's
  temporary folder if neither can be used), and removed
  afterwards, also when the editor fails; if it leaves something that is not text, the
  composer stays as it was. An editor that fails (closing its window makes vim end with
  an error) after saving text of its own gives that text back into the composer, and says
  so; one that failed without saving anything new leaves the composer as it was. Saving an
  empty file empties the composer.
  Names you completed with `@` become plain text (they are sent as such unless completed
  again); a reply or an edit stays one. Messages that arrive meanwhile wait and appear
  when the editor closes; matrix-rat keeps syncing in the background. It works the same
  over SSH and in tmux and in the demo. A file grown past 1 MiB is not taken: the draft
  stays as it was, and the file is kept whole, readable by you only, as `edit-….md` in
  the profile's `kept-edits` folder (`~/.local/share/matrix-rat/<profile>/kept-edits/`,
  which matrix-rat never empties: delete what you no longer need), and you are told
  where. Should it not be possible to move it there, it stays where the editor had it,
  in a folder renamed `kept-…` that matrix-rat does not remove either (but the system
  may: copy it from there), and you are told that instead. If matrix-rat is told to end while the editor is open (the terminal
  window is closed, you log out, a plain `kill`), it tells the editor the same, gives it 3
  seconds to save and end (then kills it), and ends after it, as with an editor that
  ended by itself. If you kill matrix-rat outright (`kill -9`), the temporary folder stays
  behind and is removed at the next start (one in the system's temporary folder is not).
- **Drafts kept while disconnected**: unsent message drafts are normally kept inside the
  profile's encrypted store. If the background connection stops and you quit before it
  reconnects, unsent drafts edited while disconnected are written to `pending-drafts.json`
  in the profile's data folder, readable by you only (mode 0600), **as plain text outside
  the encrypted store**, until that account reconnects and hands them back to the
  encrypted store. So are drafts saved in the last 10 seconds before the connection
  stopped (they may not have reached the store), drafts the store could not take until
  you quit (the disk is full), and drafts kept when the session ends without a logout (it
  expired, or another login is asked for). If it ended for good, the next login begins with
  an empty store, so the drafts of all conversations you had open in that session are kept.
  At the next start they go where the drafts are; if you have begun to write there
  meanwhile, above that, with an empty line between. Each stays in the file until the store has it, and then the file is
  removed; if it cannot be, it is renamed `pending-drafts.json.flushed`, or else emptied
  where it is, so it is never applied twice. A file left by an earlier run is read before a
  quit replaces it, and what it holds is kept above this run's edits; one that cannot be
  read within 2 seconds is left as it is, and this run's drafts are then not written. A
  damaged file is put aside next to it
  (`pending-drafts.json.damaged`); a file written by a newer matrix-rat is left
  untouched. A file of another account is kept while you are logged in as a different
  one, but a quit while disconnected that has drafts of its own to write replaces it (the
  file holds one account). Logging out removes it along with anything set aside or
  half-written.
- **Pasting a picture** (`Alt-I`, or "Paste picture from clipboard" in the command
  palette): a terminal pastes only text, so matrix-rat asks the desktop's clipboard tool
  for the picture: `wl-paste` from **wl-clipboard** on Wayland, else `xclip` on X11
  (install the one for your desktop; over SSH there is none to ask unless the X display
  is forwarded). PNG is taken if the clipboard offers it, else JPEG, WebP or GIF. The
  picture is checked, put into a file readable by you only in the profile's private
  folder in `$XDG_RUNTIME_DIR/matrix-rat/` (else under your state folder), named after the
  time in UTC (`pasted-20261115-143012.png`, the name the room sees), and attached like a
  dropped file: `Enter` sends it, its `✕` (or `Backspace` in an empty message) takes it
  off. The file is removed once it is sent or taken off, and when matrix-rat ends (if it
  is killed, the next start removes it). The same size limit as for other files applies,
  and a clipboard that does not answer within five seconds is given up on (quitting does
  not wait for it); what the clipboard tool starts ends with it.
- **Code, the fine print** (how to use it: see [Code](#code) above): what `C` copies is
  the block's text as the sender wrote it, with its indentation and tabs and without the
  one newline that ends the block; control characters and text-direction marks are
  dropped. The `copy` label is left out where the first line has no room for it. Only
  formatted messages have blocks (three-backtick blocks from matrix-rat and other
  clients); a plain message that merely contains backticks is shown as written. Like all
  copying here it goes through the terminal (OSC 52), so the terminal must allow it.
  Blocks in an unknown language, or very large ones (over 600 lines or 48 KB), are not
  coloured. The colours belong to the theme: `code_text`, `code_keyword`, `code_string`,
  `code_comment`, `code_constant`, `code_type` and `code_function` in a theme's `[ui]`
  table (set them all to the same colour to have none).
- **Tables**: Markdown and HTML tables draw as an aligned box-drawing grid (with column
  alignment and cell wrapping) whenever the pane is wide enough; on narrower terminals and
  phones each row falls back to `Header: value` lines. Tables are bounded to 32 columns,
  200 rows per table (400 table rows per message), and 4096 bytes / 32 lines per cell;
  trimmed tables end with `… (N more rows, M more columns omitted)` (or only the rows or
  columns part when only one hit the limit).
- **Polls**: `/poll` (with the question after it, if you like) or "Start a poll…" in the
  command palette opens the form: 2 to 20 answers, one choice or several, counts shown
  while it runs or only at the end. In the timeline, click an answer to vote, or select
  the poll and press `o` (also "Vote in poll…" in the message menu); voting again changes
  your vote. Your own poll can be ended from the message menu, and edited (`e`) as long as
  nobody voted. It is shown as ended once your server has taken the end; without a
  connection it stays open, and you are told. Votes of people you ignore are not counted.
- **Archive a room**: "Archive this room as Markdown…" in the command palette,
  "Archive as Markdown…" in a room's menu, or `/archive` asks how far back (what is
  loaded now, the last 7 days, the last 30 days, or as far back as it goes) and writes
  one Markdown file into your download folder (`download_dir`): the room's name and
  the dates it covers on top, then the messages by day with time, sender and text.
  **Text only**: pictures, files and voice messages appear as a line with their kind
  and file name, they are not in the archive; the popup says so before anything is
  written. Replies name what they answer, edited messages show their current text,
  deleted and undecryptable ones a marker, reactions a count. Times are your local
  time; the file's top says which offset from UTC that is. The file is readable by you
  only, is written in one go, and never replaces one that is there (the new one gets a
  number). Older messages are loaded from the server, which can take a while; the
  popup counts along and `Esc` gives it up (no file is left then). **One archive takes
  at most the newest 5,000 messages**, also with "as far back as it goes", and says so
  in the file and at the end when the room has more. Messages of people you ignore are
  left out. It is of the room under the cursor while the room list has the focus,
  otherwise of the open room; "what is loaded now" is offered for the open room only.
- **Catch up**: "Catch up on unread messages" in the command palette, "Catch up
  (summary)" in the menu of an unread room, or `/catchup` collects what is unread in
  the room (at most the newest 300 messages or 24,000 characters; it says when there
  were more), gives that text to the program you named in `summary_command`, and shows
  what it prints in a popup that **only you see**: nothing is posted, and nothing is
  marked as read. If matrix-rat cannot find where you stopped reading, it gives the
  program nothing and asks first whether to summarise the newest messages instead (as
  many as the room counts as unread, else 50), and the result then says that these
  were the newest, read or not. **`/catchup N`** (N from 1 to 300) summarises the last
  N messages of the open room instead, read or not and without asking: for when
  scrolling through a room has marked everything as read. The same limit of 24,000
  characters applies (the newest that fit are kept, and the result says so), and a
  room with fewer messages gives all it has, which the result says too; it looks no
  further back than the room's newest 600 events. Anything else
  after `/catchup` is refused. `c` copies the summary, `Esc` closes it and stops the
  program if it still runs (it is given 3 minutes; it stops with matrix-rat on
  `Ctrl-Z`, and that while does not count). matrix-rat has no service of its
  own for this and starts nothing until you set a command and ask for a summary.
  **With a command that sends its input to an online service, the text of the room
  leaves your machine, also that of an encrypted room**: decide for yourself whom you
  trust with it. The text is what the people in the room wrote, and any of them may
  have written something meant to steer the program that summarises it: read a summary
  as that program's guess, and give the program no rights to do anything but print.
  A program that runs on your machine keeps the text there. An example (only an
  example: not a recommendation, and not tested by us) with
  [Ollama](https://ollama.com), which runs a model on your machine and takes the
  prompt as an argument (`ollama run <model> "prompt"`, see its CLI reference). As no
  shell is involved, a small script of your own puts the text into the prompt, say
  `~/bin/summarise-chat` (executable):

  ```sh
  #!/bin/sh
  exec ollama run <model> "Summarise this chat in a few sentences: $(cat)"
  ```

  ```toml
  summary_command = "~/bin/summarise-chat"
  ```

  The command gets one message a line, `[2026-11-20 14:03] Ann: text`, and what it
  prints is treated as plain text: control characters are dropped and it is cut at
  8,000 characters.
- **Voice messages, audio, video and places**: a voice message shows its length and
  waveform, audio and video their length and size. `x` on a voice or audio message (or
  a click on its `▶`, or "Play audio" in its menu) plays it **in the app**: its first
  line becomes `■ 0:05 / 0:12`, and the played part of its waveform takes the accent
  colour (a message without a waveform gets a plain bar). `x` again, or a click on the
  `■`, stops it; while it downloads it shows `loading`, and `x` or `Esc` gives that up.
  One sound plays at a time: starting another stops the first. It goes on while you
  scroll, select other messages or open popups, and in a thread of its room; it stops
  when you open another room, close the chat, leave the room, log out, press `Ctrl-Z` or
  quit (`x` with no voice or audio message selected, or "Stop audio" in `Ctrl-P`, stops
  it from anywhere in the room).
  No sound library is built in: a player you have is started, see `audio_player`. With
  **mpv**, the position is mpv's own, on the message that plays `Space` pauses and
  resumes and `←` `→` jump 5 seconds back or on, and `X` anywhere in the messages pane
  (or clicking the speed on the audio bar) changes playback speed (`1×`, `1.25×`, `1.5×`,
  `2×`) while playing with pitch kept (through mpv's control socket). With **ffplay**,
  playback speed applies from the next play (`-af atempo=`); with other players
  (`paplay`, `pw-play`, `aplay`) playback speed is greyed out with the reason. In the
  browser, playback speed changes live with pitch kept and is remembered as the same
  **Playback speed** setting. Other
  players show a position counted from their start, without pause or seek. The file is
  downloaded (and decrypted) into a temporary file readable by you only, in
  `$XDG_RUNTIME_DIR/matrix-rat/<profile>-audio/` (else under your state folder), under
  a random name (never the
  sender's file name), and removed when the sound ends or is stopped; what a killed
  run left there is removed at the next start. Files over 100 MB are not played here
  (`s` saves them). The player is stopped and waited for when the app ends, also when
  the app is killed (the system kills the player with it). **Over SSH** this is not
  offered: the sound would play on the machine matrix-rat runs on, so `s` saves the file
  instead. `o` still downloads a voice message, video or audio and plays it in your
  system's player, `s` only saves it. A video shows its preview picture where the sender
  gave one. A shared place shows its description and opens in your map program with
  `o`.
- **Transcripts and translations** are text under a message that only you see; nothing
  is sent to the room, and nothing runs until you ask for it on that message: the key,
  the small button at the right end of the message (on voice and audio messages always,
  on other messages while they are selected), the message's menu or
  `Ctrl-P`. The same again while the program runs stops it (so does `Esc` on that
  message), on a finished text hides it, and once more shows it again without running
  anything. One program runs per message and two at once. A program gets 15 minutes to
  transcribe and 2 minutes to translate (it stops with matrix-rat on `Ctrl-Z`, and that
  while does not count), and what it writes is cut after 8000 characters. Until a program is set up there is no button, and the entry in `Ctrl-P`
  is greyed and says what is missing; the doctor (see below) says it too.
  - **Transcribing (`W`)** happens on your machine. Install whisper.cpp (its program
    is `whisper-cli`; in nixpkgs the package is `whisper-cpp`), fetch a model (the
    package brings `whisper-cpp-download-ggml-model`; the models are on whisper.cpp's
    page) and name the file in `transcribe_model`. matrix-rat downloads the sound as
    the player does (same private temporary folder, same 100 MB limit) and runs
    `whisper-cli -m <model> -l auto -nt -np -f <file>`. If `ffmpeg` is on `PATH`, the
    sound is first made a 16 kHz mono WAV (the first 30 minutes of it), which every
    build of whisper.cpp reads. Without `ffmpeg` the file is handed over as it came:
    Matrix voice messages are Ogg/Opus, which `whisper-cli` reads only when it was built
    with FFmpeg support (the nixpkgs package on Linux is). Both files are removed when
    the program ends. A command of your own in `transcribe_command` gets the file as it
    came, as its last argument, and must write the text to its standard output and end
    with exit code 0.
  - **Translating (`L`)** has no service built in: you name a command in
    `translate_command`, and whether it runs a model on your machine or asks a service
    is your choice. **With a service, the text of the message leaves your machine, also
    when the room is encrypted**; matrix-rat hands a message's text to the command only
    when you ask for that message. It works on text messages (an edited one: its text
    as it is now), on the caption of a picture or file, and on a voice message once it
    has a transcript; not on deleted messages or ones that could not be decrypted. At
    most 16 000 characters are handed over. When a message is edited, or you set
    another language, its translation is no longer shown and `L` makes a new one;
    "Translate again" and "Transcribe again" in the message's menu (actions
    `translate_again` and `transcribe_again`, without a key by default) make a
    finished one anew. A language must not start with `-`. The command line is shown
    in the settings, so **keep a service's key out of it**: put it into the
    environment matrix-rat is started in, or into a small script of your own that you
    name as the command. Two examples (examples only: neither is
    tested with matrix-rat, and each is another project's program with its own terms):
    - on your machine, [Argos Translate](https://github.com/argosopentech/argos-translate),
      which must be told the language of the message too:
      `translate_command = "argos-translate --from-lang de --to-lang {lang}"` with
      `translate_language = "en"`, after `argospm install translate-de_en`;
    - with a service, [translate-shell](https://github.com/soimort/translate-shell),
      which asks Google Translate by default:
      `translate_command = "trans -b -no-ansi -t {lang}"`.
  - **Keeping them**: by default they last as long as the app runs (also when you open
    another room and come back). With `keep_notes = true` the finished ones (the 200
    newest) are written to `notes.json` in the profile's data folder, readable by you
    only (mode 0600), and read again at the next start. **That file holds the text of
    messages, also of encrypted rooms, in plain form outside the encrypted store.**
    The file belongs to the account: a session the server ended, after which you log in
    again, keeps it, and a file another account left there is removed unread. A
    damaged file is put aside next to it (`notes.json.damaged`) and the notes start
    anew; one written by a newer matrix-rat is left untouched, and new notes are not
    kept until it is gone. Switching the setting off removes the file, and logging out
    removes it with what was put aside. A message that is deleted loses its transcript
    and translation, in the file too.
- **Recording a voice message**: `Alt-M` or the 🎤 at the end of the composer's first
  row starts it; while it runs the composer shows `● 0:07 ▅ · Alt-M stops · Esc
  discards` and the 🎤 is a red `■`. With the mouse, hold the 🎤 while you speak and let
  go to stop; a short click instead starts it and leaves it running until the next click.
  However it ends, **nothing is sent by itself**: the recording waits above the text as
  `🎤 Voice message · 0:12 · 28 kB ▶ ✕` like an attached file, can get a caption, and
  goes with `Enter` (or `✕` / `Backspace` in an empty composer takes it off again). Click
  `▶` on the chip or press `Alt-L` to listen to a waiting voice message before sending
  it (`■` or `Alt-L` again stops it; listening leaves the file intact to send). `Enter`
  while it still records sends nothing. It ends and is kept when you open another room or
  thread, open `$EDITOR`, close the chat, switch to another window or press `Ctrl-Z`; the
  recording then waits in the chat it was begun in. `Esc` (with no popup open, while
  still recording) and logging out throw it away. Quitting would too, so the first Quit
  (`Ctrl-Q`) only says so, and a second one within a few seconds leaves anyway (holding the
  key down does not). In the browser the update's **Reload** asks the same way, an update
  started in another tab waits until the voice message is sent or taken off, and closing
  the tab asks first. At 5 minutes it stops by
  itself and is kept. One plays nothing while recording: a sound that plays (including a
  waiting voice message) is stopped first. A recorder that stops giving sound for 5
  seconds (a microphone unplugged) ends the recording, and it is kept; so does one that
  gives too little to fill it in time. The sound passes from the recorder program
  through matrix-rat to the encoder in memory, and is written once at the end to a file
  readable by you only, in the same temporary folder as played sounds; that file is
  removed when the voice message is sent or taken off. The room gets an Ogg/Opus file
  with its length and waveform, shown as a voice message by other clients. What records
  is a program you have: see `audio_recorder` and `matrix-rat doctor`.
- **Sending a video**: the mautrix bridges refuse a video sent as QuickTime (the Signal
  bridge takes only MP4, Ogg and WebM), and an iPhone's `.mov` is QuickTime. So in both apps
  a `.mov` (or `.qt`) whose contents an MP4 holds (H.264, HEVC, AV1 or MPEG-4 video; AAC,
  AC-3, E-AC-3, Opus or FLAC sound, or none) goes as an MP4: only the type named at the
  file's start is rewritten, nothing is re-encoded, and `IMG_0042.MOV` goes as
  `IMG_0042.mp4`. ProRes, or a camera's PCM sound, stays QuickTime. An iPhone set to "High
  Efficiency" films HEVC, which Signal Desktop does not play everywhere. A video attached in
  the terminal app by its path (dropped, pasted, `/upload`) is looked at in the background,
  and an HEVC one is converted to an H.264 MP4 without asking, by `ffmpeg` 4.4 or later with
  the `libx264` encoder from `PATH`: one at a time, with `converting ▕████░░░░░░▏ 42%` on
  its chip and `Enter` sending nothing in that chat meanwhile (`✕` stops it). It keeps what
  the file says of itself, the place it was filmed included, and at most 60 frames a second
  (a 4K video at 120 would otherwise be H.264 that many phones cannot decode; one at 30 or
  60 is unchanged); an HDR video is tone-mapped where ffmpeg has the `zscale` and `tonemap`
  filters (else its colours come out pale). The converted copy waits, owner-only, in the
  profile's data folder (`videos`) until it is sent. Without such an ffmpeg, when converting
  fails (as with an older ffmpeg) or gets no further for two minutes, or when the copy would
  be larger than the server takes, the original goes as it is. `matrix-rat doctor` says what
  it found ("Converting HEVC videos"). In the browser an HEVC video goes as it is (a `.mov`
  as an MP4), as Safari on an iPhone hands the page the original: converting is the terminal
  app's. A video sent from the terminal app carries its size and length, read from the file,
  so other apps show it in the right shape.
- **Picture metadata**: a photo holds more than the picture: often the place where it was
  taken, the time, the camera, a smaller copy of itself. matrix-rat sends it as it is unless
  you turn on **Remove picture metadata** (`remove_picture_metadata = true`, off by default).
  Then only what is needed to show the picture right stays: how it is turned, and its colour
  information (a colour profile stays whole, and may name the screen of a screenshot).
  Nothing is encoded again, so the picture looks as it did, with two exceptions: the extra
  brightness of an HDR photo (its gain map) goes, and so does the video of a motion photo,
  as both are further files behind the picture. An animation still moves.
  It works for JPEG, PNG, WebP, GIF and BMP. A picture of another kind (HEIC, AVIF, TIFF,
  JPEG XL, SVG, a camera's raw file) or a damaged one is **not sent**: you are told, and the
  files and your text stay in the message box; in the browser that is so for pictures over
  20 MB too. (Of more than 20 MB of files at once the browser reads the later ones only when
  their turn comes: a damaged picture among those shows in the chat as not sent.) It holds
  for all the ways a picture of yours goes out: attached, dropped or pasted, as your profile
  picture or a room's, and what agents and scripts send through `matrix-rat serve` (which
  reads the setting when it starts).
  What it does **not** cover: videos, which can hold the place too, and all other files (a
  PDF, a document or an archive with photos in it); the name of a file; what is to be seen
  in the picture; and forwarding, which passes on the picture as it is in the room, one that
  you sent with its metadata too.
- **Custom emoji and stickers** come from image packs: your own, the open room's, and
  those of other rooms you switched on for everywhere (packs are made in another client,
  such as Cinny or FluffyChat). They are loaded the first time something needs them
  (typing `:` and two letters, the emoji picker, the sticker picker, or a room with a
  reaction made with a custom emoji), not at start. One whose name is longer than the 100
  bytes that Matrix allows (100 plain letters, or fewer with accents and other scripts) is left
  out.
  With the kitty graphics protocol, custom emoji in messages and on reactions show as
  small pictures, two columns wide like any emoji. Until a picture has arrived, when it
  cannot be loaded, in other terminals and with pictures off, an emoji shows as its
  `:shortcode:`, and a reaction with one as its shortcode when your packs know it, else
  `:?:` (in the emoji picker with kitty graphics, unloaded or failed tiles show the first
  two letters of the shortcode, with the full `:shortcode:` and pack name in the footer).
  Nothing is fetched for a message that is deleted, for a spoiler you have not
  uncovered, or for someone you ignore.
- **Big emoji**: a text message of one to five emoji and nothing else (spaces do not count;
  no formatting, link or mention) is drawn big: one or two emoji in three rows, three to five
  in two. Where the chat is too narrow for that, one step smaller, then as ever. The browser
  does it, and terminals that draw text larger with kitty's text sizing protocol: kitty 0.40
  or later.
  matrix-rat asks the terminal at start, so one that learns it later (Ghostty reads the
  sequence, but does not draw it yet) shows them without a new version of matrix-rat; all
  others, and tmux, zellij and screen, show the message as ever. A message of custom emoji
  alone is big wherever their pictures are shown, in Ghostty too. One that is partly behind a
  popup, or in the terminal cut by the edge of the chat, is at normal size until it is free
  again.
  `matrix-rat doctor` says whether your terminal draws them, and `big_emoji = false` (or
  **Big emoji** in the settings) turns them off. Quotes, the room list, search and
  notifications always show normal size.
- **Pictures that move**: GIFs, animated WebP and APNG pictures, and stickers of these kinds,
  play in the chat and in the viewer, in the browser and in terminals whose graphics protocol
  knows frames: kitty and Ghostty 1.4 or later. matrix-rat asks the terminal at start;
  `matrix-rat doctor` says what it answered. Other terminals (WezTerm, everything inside tmux,
  zellij or screen) show the still picture.
  In the browser, animations play in an overlay while visible, focused, uncovered, and (in the
  viewer) unzoomed; scrolling off-screen, hiding the tab, unfocusing the window, or opening a
  dimmed popup swaps back to the still canvas and revokes the `blob:` URL. System
  `prefers-reduced-motion: reduce` behaves like `"click"` (still with a `GIF` badge until
  clicked; `"off"` stays off). Per-file caps are 10 MiB on desktop and 4 MiB on touch screens;
  room pictures stay still on their first frame, and bridged `fi.mau.gif` MP4s loop muted in
  the video player with a `GIF` badge on their timeline thumbnail.
  In terminals, the still picture comes first, as ever. Once it has been on screen for a
  moment the whole file is fetched (up to 20 MiB) and its frames are sent to the terminal,
  once and a little at a time, so that typing is not held up; it plays when all of them are
  there. Over SSH that takes its time: half a megabyte in a second at most, so a large GIF may
  need a minute.
  A picture stops when you do not look at it: scrolled away, in another room, under a popup, or
  while the terminal window does not have the focus.
  The frames are kept in the terminal's memory, so there are limits: 300 frames and 32 MiB for
  one picture, 96 MiB for all together. What counts is the size it is shown at, so it depends
  on your font: of a GIF 480 pixels wide, about 135 frames fit with cells of 8 × 16 pixels, 85
  with 10 × 20 and 60 with 17 × 34. With more frames than that it plays at a lower resolution,
  in the same place and size: down to half of it, which leaves room for four times as many. A
  picture that is over the limits even so stays still, with a `GIF` badge in its corner.
  "GIFs" that a bridge brings as MP4 are videos, and room pictures never move.
- **Quick reactions and the emoji picker**: pressing `r` on a message (or opening its context
  menu when there is room above it) shows the floating **Quick-React Pill** with up to 7
  quick reactions (`1`–`7`, arrows/`Tab` + `Enter`, or click to react immediately; default
  `👍`, `❤️`, `😂`, `🎉`, `😮`, `😢`, `🔥`, changeable with `quick_reactions`, and tinted by
  `skin_tone`). Press `+`, `Space`, or type a letter or `:` on the pill to open the full
  emoji picker right away; when the screen is narrower than 28 columns, `r` opens the full
  picker directly. The full emoji picker (`Alt-E`, or `+` / **React…**) fits up to 55 × 16
  columns and rows on desktop (about 17 × 10 emoji; larger cells and category tabs on touch
  screens) as one continuous sectioned
  list: **Recent**, **Custom** grouped by image pack (each stable `m.room.image_pack` pack
  header has a `[● all rooms]` toggle, also switched with `Tab` in the terminal; in the
  browser, click or activate it directly), and the 9 Unicode groups
  (`Smileys & Emotion` … `Flags`). Clicking a category tab or pressing `Alt-←` / `Alt-→`
  (`Shift-←` / `Shift-→`) jumps to that section, and scrolling updates the active tab.
  Typing searches across all custom and Unicode emoji in a flat ranked list. Choosing an
  emoji reacts with it (closing the picker; a custom emoji sends its shortcode along for
  other clients) or puts it into your message, which, as with the `:` completions, sends
  it as a picture. In compose mode `Shift-Enter` inserts an emoji and keeps the picker
  open (in the browser, `Shift+click` does the same; most terminals keep `Shift+click`
  for text selection), and the mark goes to the emoji you picked. On a phone the browser's
  picker stays open until **Done**: the emoji you tap lights up, and a line above the grid
  shows your message as it grows, with a mark where the next emoji goes in. The recently used
  list (at most 24 emoji, Unicode or custom, never message text) belongs to the account
  and is kept on this machine only, as plain JSON in `recent-emoji.json` in the
  profile's data folder (readable by you alone; `mr.recent_emoji` in `localStorage` in
  the browser), loaded on login and removed on logout. A damaged file is put aside next
  to it (`recent-emoji.json.damaged`); one written by a newer matrix-rat is left
  untouched. Stickers show as small pictures; "Send a sticker…" in the command palette
  (or `/sticker`, with words to filter by) lists yours by name.
- **Key backup and recovery are set up here only where nothing is replaced.** An account
  that has recovery already is not set up again (enter its key, or make a new one from
  a verified device). A key backup that another app made without recovery is neither
  used nor replaced: connect it in that app (Element: Settings → Encryption), or verify
  this device with one that uses it. Setting up needs this device to hold all of the
  account's signing keys (some apps keep the master key to themselves). Resetting your
  whole encryption identity (when every device and the recovery key are lost) is done
  in another app, such as Element.
- **Your recovery key opens your encrypted history** and confirms new devices as yours (if
  your account's main key is kept with it, see "When this device counts as verified"):
  keep it away from the devices it protects. matrix-rat shows it once and wipes it from
  its own memory when its page closes. If the server asks you to log in again while it
  is on screen (an expired session), it comes back after that login; if the session
  ends for good, it is gone, and a new one is made from a verified device. What stays outside its reach: the clipboard
  (and clipboard managers) keep what you copy, the terminal keeps what it showed, and
  the browser keeps the downloaded file where it saves downloads.
- **A key file opens your encrypted history** to whoever has it and its passphrase. It is
  written for you alone (mode 0600), appears under its name only when it is complete,
  never replaces anything that is there, and a passphrase of fewer than 8 characters is
  refused. The folder must be on a file system with hard links (not a FAT-formatted
  stick). Delete the file when it has done its job.
- **"Catch messages" in detail:** the stored device is no login. It is not in the list of
  sessions, cannot verify anything, and the server calls it "Dehydrated device", which
  says nothing about you or your app. Your devices with matrix-rat replace it about once a week, and
  after every login with the recovery key; before that everything in it is fetched, and as
  long as that has not worked to the end, or the server does not take the new one, it
  stays, goes on catching, and is tried again. Only message keys are caught: the messages
  are in the room's history anyway. A **new
  recovery key** made here locks it anew, and the old one opens it no more. When this
  device cannot do that (it was verified with another device and never had the recovery
  key), it says before going on that messages caught and not fetched yet will be lost.
  After a new recovery key from another app, enter the new one under "Catch messages".
  Past messages that somebody shares with an invitation while you are logged out
  everywhere are not caught: the Matrix library matrix-rat builds on does not keep them
  (matrix-rust-sdk issue 7262).
- **Your own verified devices pass keys on to each other:** when one of them sets up a new
  key backup, it sends the backup's key, encrypted, to your other verified devices, so
  that they use the new backup without your recovery key. Such keys are taken from
  devices of your own account that this one has verified, and from nobody else.
- **"Verified" in the session list** is checked on this device only when this device is
  verified itself; until then the list repeats what the server says ("says verified"),
  and nothing is shown as good news. A session's name is whatever that session (or
  anyone logged in to the account) set.
- **The QR code for a new device lets somebody in** once you type the two digits and
  approve: scan it only with a device of your own, and never show it to someone who asks
  you to. If the digits do not fit, it ends and says that somebody else may have scanned
  it. The address of the approval page comes from the new device; matrix-rat takes only
  `https` ones and warns if it is not at the server you log in at. The code is black on white
  whatever the theme (without colours: the terminal's own two, reversed as needed).
  Neither code, digits nor address go into the log.
- **The QR code on matrix-rat's own login screen decides whose account you get:** whoever
  scans it logs this app in to *their* account. Let only a device of your own scan it. The
  digits you type tie the login to the device in your hand; if they do not fit, nothing is
  logged in, and matrix-rat says that somebody else may have scanned the code. The other
  device also names the server to log in at: matrix-rat takes only `https` addresses (plain
  `http` only for a server on this machine that you typed yourself). Your keys come over a
  channel that only the two devices can read, and go straight into this app's encrypted
  store. Neither code, digits nor the code to compare go into the log.
- **What "Share past messages" sends:** the keys this device has, or finds in the key backup,
  for messages that were written while the room's history was open to new members, in an
  encrypted file that only the person's own verified devices can open (someone without
  one is invited and gets nothing, which is said). It can take a while in a big room; the popup
  can be closed meanwhile. If something has to be said about the person first, they are not invited
  yet: a window says so then, with the person and the room, after a note if you are typing or another
  window is open. It closes with `Enter`, `Esc` or a click beside it, not with a key you go on
  writing with. The invitation goes out last: if sharing fails, the person is not invited, and the
  popup stays open to try again or to invite without past messages. If the invitation itself fails,
  their devices may already have the keys, which the popup then says (after a join request, a window
  in place of Room info), and turning sharing off does not take them back; without being in the room
  they cannot get the messages.
  The person's identity is looked at right before that, and watched until the invitation is out: if
  it changes before the keys are sent, nothing is sent and you are asked; if it changes after that,
  the answer says so. When the answer to an invitation gets lost, with past messages or without,
  matrix-rat asks the server whether the person is invited before it says so. Where the server gives
  no answer to that either, that is what is said: the member list shows it.
  History others share with you is read as soon as you accept their invitation.
- **"⚠ Bob's identity changed"** does not stop you from writing to Bob: the Matrix library
  matrix-rat builds on shares a room's keys with all of a person's devices. Accepting a new
  identity only stops the warning, in every room; it does not verify the person. The
  open room is watched when it is encrypted, and it lists at most 50 people by name (the
  rest are counted).
- **When this device counts as verified:** once it knows your account's identity for sure,
  from a comparison with a device that is verified itself, or from your recovery key, if your
  account's main key is kept with it. (Some apps keep that key to themselves. Then the recovery
  key opens your encrypted history, matrix-rat says that the main key was not there, and this
  device still has to be verified with one that is.) That the server shows it as signed is not
  enough. If the emoji match but the other device is not verified, or your encryption was reset
  a short time ago, matrix-rat says that the comparison did not confirm your account's identity,
  and this device stays unverified: verify it again with a device that is verified, or enter
  your recovery key. While your server does not say which identity your account has, the
  settings show "checking…": it is asked again every half minute, and nothing is set up over an
  answer that is missing.
- **Verifying other people** takes a device that is verified itself and has your signing keys.
  Any other says so instead of asking them; when somebody asks you meanwhile, answer on a device
  that is verified, or verify this one and let them ask again. The same goes for the other side:
  if the device they used is not verified itself, they do not count as verified, and matrix-rat
  says so.
  In the chat the request stands as "Asked to verify", with what became of it once it has ended:
  completed, the emoji did not match, the keys did not match, timed out or cancelled. That tells
  of the request alone; whether somebody is verified stands at their name.
- **"⚠ your identity was replaced — details"** in the status line ("⚠ identity replaced" where
  there is less room): your account has another encryption identity than the one this device had
  verified. If you neither reset it nor set up encryption in another app, someone else may have
  access to your account: look at your sessions and change your password before you verify
  anything. If it was you, verify this device again: with a device that is verified, or with your
  new recovery key. It does not show on a device that has not been verified yet, with one
  exception: encryption was being set up here with matrix-rat 1.9.0 or older, that was broken off
  (at the password, say), and then another app set it up. There, too, it goes once this device is
  verified. (matrix-rat never sets encryption up over what another app has set up meanwhile: it
  says so, and this device is to be verified with that app.) In a small window the text scrolls,
  with `↑`/`↓`, `PgUp`/`PgDn` or the wheel.
- **"⚠ keys missing — fix"** in the status line: this device is verified, but it did not
  get your signing keys, so it cannot verify your other devices or other people, and
  older encrypted messages may stay locked. That happens when the other device went
  offline before sending the keys or never sends them; matrix-rat asks again
  automatically if they do not arrive right after verification. Click it: verify this
  device again with another one, or enter your recovery key. Starting a verification of
  this session from the other device works too. matrix-rat waits 30 seconds after a
  verification before it says so: the keys normally come within seconds.
- **"This device had been signed out, and others could not encrypt for it. That is mended now."**
  Once at each start matrix-rat asks your server whether it still has this device's own keys,
  which others need to encrypt messages for it. A server that signed the device out has deleted
  them, and some (Tuwunel up to 2.1.1) let the app log in on the same device again after that.
  matrix-rat then sends the same keys again, once, and says so. The device stays verified. What
  was sent to you while they were missing stays unreadable here, unless your key backup has its
  keys. If the server clearly refuses them, takes them and still does not give them out, or has
  another device's keys in their place, the app says that others cannot encrypt for this device,
  and that only a new login helps: Settings → Log out, then log in. That deletes the keys this
  device has, so messages that are not in your key backup are lost with it: have your recovery key
  ready first. Until it is mended the status line ("⚠ this device's keys are gone"), the settings,
  the encryption status and the list of sessions say so, too, this device cannot verify people or
  vouch for your other devices, and `matrix-rat serve` has a line in its log. If the server does
  not answer the question, nothing is said and nothing is sent; the next start asks again.
- **Passwords, passphrases and the recovery key** are wiped from matrix-rat's own
  memory when they have been sent or their field is closed. A paste goes in as it is,
  spaces included; only its first line that is not empty is taken (a recovery key that
  was copied over several lines is put together), and control characters are dropped.
  What stays outside its reach: the recovery key is shown in the clear while you type
  it (so it is on screen and in the screen's buffer), your terminal and the library
  that reads the keyboard keep their own copies for a while, so do the Matrix
  libraries while a request is on its way, and the system may write memory to swap or
  into a crash dump.
- **Something not working?** (no pictures, `Shift-Enter` sends, no notifications, pasting a
  picture fails, a key does nothing): "What the app found here" in the command palette
  (`Ctrl-P`, type `doctor`), or "What the app found" in the settings (`F2`), shows what
  matrix-rat found: the terminal and its colours, keyboard and mouse, how pictures are shown
  and why, the notification service, the clipboard tool, `xdg-open` and the editor, what
  plays, records, converts videos, transcribes, translates and summarises (or what is
  missing for any of them), where the store's key is kept, store and cache sizes (`Stores`,
  `Cached media`, browser `Site storage`), and key bindings or settings in the config that
  were not understood or took a key away. Lines marked `!` need seeing to, `~` are limits
  worth knowing. `c` (or "Copy as text") copies it for a bug report. Nothing private is in
  it: no account, server, room, path or file name. The same report comes from
  `matrix-rat doctor` in a shell, which needs no login and also runs beside a running
  matrix-rat: it only reads the config, and asks the terminal what the app asks it at start
  (in a terminal only; piped elsewhere, those lines say "not asked"). The popup does not
  open over another one, such as the login form: use the command there.
- **Logs** are in `~/.local/state/matrix-rat/<profile>/`, one file a day
  (`matrix-rat.log.<date>`); the last 14 are kept and older ones deleted (also while
  `serve` runs for weeks). By default they hold only the
  app's own notes, without message text, passwords, keys, or room and user ids; the
  libraries' lines stay out. `MATRIX_RAT_LOG` sets what goes in (for example
  `MATRIX_RAT_LOG=matrix_rat=info,matrix_sdk=warn` to look into a problem of the
  connection); what a library writes then goes in as it came, ids and all.
- **Crash notes** are written locally only (`~/.local/state/matrix-rat/<profile>/last-crash.txt`
  on the terminal, or `mr.crash_note` in the browser's `localStorage`) with version, build,
  target, platform, component, sanitized `file:line` (or closed trap kind in the browser),
  and UTC time — never panic messages, message text, ids, or local paths, and nothing is
  sent automatically. View or clear the last note from the status bar or command palette
  ("View last crash note"); `matrix-rat doctor` also displays it read-only. In the browser,
  session crashes also offer **Reload & reset message cache** (and two runtime crashes
  within 60 seconds reset only the message cache automatically on the next load, keeping
  your login and encryption keys intact).
  For local debugging with `RUST_BACKTRACE=1`, setting `MATRIX_RAT_RAW_PANIC=1` chains
  Rust's default panic hook after the sanitized handler; **this prints the raw panic message
  (which may contain message text, ids, or paths) to stderr** (the saved crash note itself
  stays redacted), so leave it unset for normal use.
- **Background connection stopped (terminal app):** If the background Matrix connection
  crashes or stops, matrix-rat stays open, returns in-flight messages, captions and files
  to the composer (oldest first), and restarts the connection automatically up to 3 times
  within 5 minutes (waiting 2 s, 5 s, then 15 s, and then up to 4 seconds more if the
  previous connection's local stores are still closing). Once those 3 automatic restarts
  are used up, the status line shows `✕ connection stopped [ Restart ]` and the command
  palette offers **Restart connection**; choosing either resets the restart budget and
  reconnects. If the previous connection did not finish shutting down within 4 seconds,
  matrix-rat does not open a second connection on the same stores and asks you to restart
  matrix-rat instead. If you quit while disconnected, drafts are saved in
  `pending-drafts.json` (see **Drafts kept while disconnected** above).
- **Something stuck?** `Ctrl-Q` quits and `Ctrl-Z` suspends to the shell, also from
  behind a popup (unless you have bound those keys to something else). GNU screen keeps
  `Ctrl-Q` and `Ctrl-S` for itself: `defflow off` in your `~/.screenrc` lets them through.
  Without it, **Quit** in the command palette (`Ctrl-P`) does the same.

## For agents and scripts

Scripts and coding agents on your machine can write into a Matrix room and read what you
answer, so an agent can ask you something while you are away from the terminal. One process
stays connected (`matrix-rat serve`); small commands talk to it over a private socket:

| Command | Does |
|---|---|
| `matrix-rat serve` | Runs the Matrix side without the screen on a logged-in profile and listens on a private socket. |
| `matrix-rat rooms` | Prints the rooms the account is in (`id`, `name`, `encrypted`, `direct`). |
| `matrix-rat send --room R TEXT…` | Sends a Markdown message (`-` reads stdin) and prints `{"event_id":"$…"}`. |
| `matrix-rat read --room R [--limit N] [--from @user:server]…` | Prints recent messages as JSON lines (with `--from`, only verified messages from your account(s)). |
| `matrix-rat listen --room R [--from @user:server]…` | Streams incoming messages and updates as JSON lines. |
| `matrix-rat download --room R --from @user:server… --dir DIR EVENT_ID` | Saves the picture or file of one of your verified, encrypted messages in a folder, as a new file (25 MiB at most). |
| `matrix-rat send-file --room R [--caption TEXT] [--reply-to EVENT_ID] FILE` | Sends one picture or file (25 MiB at most, no link, nothing hidden) and prints `{"event_id":"$…"}`. A photo keeps the place its camera wrote into it, unless `remove_picture_metadata` is on. |
| `matrix-rat mcp --room R [--name N] [--from @user:server]… [--media-dir DIR] [--send-dir DIR]…` | An MCP server scoped to one room, requiring verified, encrypted messages for `--from`. Its tools: `send_message` (also as a reply), `edit_message` (the agent's own), `react`, `read_messages`, `wait_for_message`, with `--media-dir` `download_media` (your files only), and with `--send-dir` `send_media` (only files from that folder, and everyone in the room can see them). |

Full setup, systemd user service, `.mcp.json` configuration, JSON schema, exit codes, and
strict sender-verification rules are in **[docs/AUTOMATION.md](docs/AUTOMATION.md)**.

## A push gateway for your server

For those who run a Matrix homeserver and want Web Push (**Settings → Notifications when
closed**) for users of the matrix-rat browser app: `matrix-rat push-gateway` receives
notifications from your homeserver, drops the message body unread, encrypts only **who wrote
in which room** (RFC 8291 + VAPID RFC 8292), and delivers it to Apple, Google, Mozilla, or
Microsoft push services.

Full setup (`keygen`, `run`, reverse-proxy `remote_ip` restriction, `/.well-known/matrix/client`
announcement, limits, and privacy-safe logging) is in **[docs/PUSH-GATEWAY.md](docs/PUSH-GATEWAY.md)**
(and see **[docs/NOTIFICATIONS.md](docs/NOTIFICATIONS.md)** for the user side).

## For developers

```sh
nix-shell                      # toolchain and C dependencies (or bring your own)
scripts/check.sh               # fmt, clippy -D warnings, tests, build
scripts/dev-homeserver.sh      # a throwaway local homeserver (continuwuity default, or `tuwunel`)
MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass \
  cargo test matrix:: -- --ignored --test-threads=1 --skip measure_
cargo test write_screenshots -- --ignored   # regenerate the terminal pictures above
nix-shell fuzz/shell.nix --run 'fuzz/run.sh all 1800'   # the fuzzers, 30 minutes each (fuzz/README.md)
scripts/typing-latency.py target/release/matrix-rat   # key to frame in the demo, in a pty (--help)
```

The code is a Cargo workspace of three packages: the `matrix-rat` command at the root
(`src/main.rs`), the library it runs on, `matrix-rat-engine` in `engine/` (the app, the
drawing, the Matrix worker, the terminal shell, `serve` and the push gateway), and
`matrix-rat-web` in `web/`, the browser's page around the engine. The commands above are run at the root and cover all
three (the browser's package is checked and tested natively, and its code with clippy for
`wasm32-unknown-unknown`); the browser app itself is built with
`nix-shell web/shell.nix --run 'cd web && trunk build --release --cargo-profile web'`.

The UI thread owns all state and talks to a Matrix worker over two channels; keys, status
line hints, menus and palette entries resolve to the same `Action`s. Where the project stands, how it is
built and what comes next are in [docs/PLAN.md](docs/PLAN.md); every code review is listed in
[docs/REVIEW-LOG.md](docs/REVIEW-LOG.md), with the reviews themselves in
[docs/reviews/](docs/reviews/).

## Home and bug reports

matrix-rat's home is [git.tergelius.de](https://git.tergelius.de/tylerstyle/matrix-rat);
[GitHub](https://github.com/tylerstyle/matrix-rat) carries a mirror with the same releases,
and its [issues](https://github.com/tylerstyle/matrix-rat/issues) are the place for bug
reports and wishes.

## Licence and credits

Apache-2.0. Built on [ratatui](https://ratatui.rs) and
[matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk); in the browser on
[ratzilla](https://github.com/ratatui/ratzilla), with the bundled DejaVu Sans Mono font
(its licence in `NOTICE`).

The spark came from trying [iamb](https://github.com/ulyssa/iamb): a Matrix client in the
terminal is a great idea. iamb is modal and vim-like through and through; matrix-rat is
the take for people who would rather click, press a few plain shortcuts, and look at
pictures. It shares no code with iamb.
