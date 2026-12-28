<div align="center">

<img src="assets/icon.svg" alt="The matrix-rat icon: a rat in a chef's hat looking over a terminal window" width="112">

# matrix-rat

**A Matrix client for the terminal that is as comfortable with a rat, ehm, I mean mouse, as with a keyboard.**

[Try the demo](https://tergelius.de/matrix-rat/app/?demo) ·
[Install](#install) ·
[Documentation](docs/README.md) ·
[Releases](https://git.tergelius.de/tylerstyle/matrix-rat/releases) ·
[Report a problem](https://github.com/tylerstyle/matrix-rat/issues)

<img src="docs/screenshots/chat.svg" alt="matrix-rat showing the room list, a chat with an inline picture, and the composer" width="860">

</div>

Rooms on the left, the conversation in the middle, your message at the bottom. Click anything, or never
leave the keyboard: you start in the message box, `Enter` sends, `↑` walks into the messages.

The same app runs in your browser and on your phone.
**[Try it there](https://tergelius.de/matrix-rat/app/?demo)** with made-up chats: no account, nothing to install.

## Highlights

- 🔐 **Private by default.** End-to-end encryption, devices verified by comparing emoji, key backup and recovery,
  and a clear warning when something cannot be trusted.
- 🖱️ **Mouse and keyboard alike.** Click, scroll, drag the divider, right-click for a menu. Or press `Ctrl-P` and type what you want.
- 🖼️ **Real pictures in the terminal.** Photos, moving GIFs and stickers in kitty and Ghostty, coloured blocks everywhere else.
- 💬 **Everything a chat needs.** Replies, edits, reactions, threads, polls, voice messages, custom emoji, Markdown and code.
- 📬 **Pick up where you left off.** Jump to the first unread message, save messages for later, get reminded.
- 🔎 **Find things fast.** One key each for rooms, this chat, and all chats together, encrypted ones too.
- 📱 **One app, any size.** A narrow split, an SSH session, a browser tab, or an icon on your phone's home screen.
- 🎨 **Yours to shape.** Thirteen themes, or the colours of your desktop. Every key can be changed.
- 🤖 **A line to your scripts.** Let a script or a coding agent write to you in a room and wait for your answer.

<div align="center">

<img src="docs/screenshots/narrow-chat.svg" alt="A narrow terminal window: one chat fills it, with a bar above it for the other rooms with new messages" width="430">
<img src="docs/screenshots/browser-phone.png" alt="The browser app on a phone: a chat with reactions, a row of keys above the message box, and the send button" width="230">

</div>

## Install

**In the browser or on a phone:** open **[tergelius.de/matrix-rat/app](https://tergelius.de/matrix-rat/app/)** and log in.
It runs on your device and talks straight to your homeserver; there is no server of ours in between.

**On Linux**, take the one that suits you:

| | |
|---|---|
| **Ready-made** | Download the archive for x86-64 or ARM64 from the [releases](https://git.tergelius.de/tylerstyle/matrix-rat/releases), unpack it, and put `matrix-rat` in your `PATH`. |
| **Nix** | `nur.repos.tylerstyle.matrix-rat` from the [NUR](https://nur.nix-community.org), prebuilt with [our cache](docs/INSTALL.md). |
| **Cargo** | Clone this repository and run `cargo install --path .` in it (Rust 1.99 or newer, and a few [build tools](docs/INSTALL.md)). |

Checksums, the cache, updating and Windows (by way of WSL) are in **[Installing matrix-rat](docs/INSTALL.md)**.
Hype it, like it, use it and when traction hits critical, we'll go to nixpkgs.

Any modern terminal will do. For real pictures, use [kitty](https://sw.kovidgoyal.net/kitty/) or
[Ghostty](https://ghostty.org), without tmux in between.

## First steps

You need a Matrix account; matrix-rat does not create one.

1. Start `matrix-rat`, type your homeserver, and log in with your password, in the browser, or with a QR code.
2. If you use encryption elsewhere, enter your **recovery key** when asked. That opens your older messages and verifies this device.
3. Press `Ctrl-K`, pick a room, type, press `Enter`.

| Key | Does |
|---|---|
| `F1` | shows every key |
| `Ctrl-P` | finds any command by its name |
| `Ctrl-K` · `Ctrl-F` · `Ctrl-G` | find a room · search this chat · search all chats |
| `↑` | into the messages: `Enter` replies, `e` edits, `r` reacts |
| `Esc` | one step back |
| `F2` | settings |

## Read on

- **[Using matrix-rat](docs/GUIDE.md)**: rooms, messages, pictures, voice, search, and all the rest of the daily use
- **[Keys](docs/KEYS.md)** and **[settings and themes](docs/SETTINGS.md)**
- **[Encryption and your devices](docs/ENCRYPTION.md)**: recovery, backup, and what the warnings mean
- **[In the browser and on phones](docs/BROWSER.md)** · **[Notifications](docs/NOTIFICATIONS.md)**
- **[For agents and scripts](docs/AUTOMATION.md)** · **[A push gateway for your server](docs/PUSH-GATEWAY.md)**
- **[When something does not work](docs/TROUBLESHOOTING.md)**
- **[For developers](docs/developers/README.md)**: building, testing, and how it is made

## Good to know

matrix-rat is used every day by its author and tested against real homeservers before each release. It is developed on Linux.
For two things it sends you elsewhere: calls open in your browser, and a lost encryption identity is reset in another client.

Its home is [git.tergelius.de](https://git.tergelius.de/tylerstyle/matrix-rat), with a mirror on
[GitHub](https://github.com/tylerstyle/matrix-rat). Problems and wishes are welcome in the
[issues on GitHub](https://github.com/tylerstyle/matrix-rat/issues).

## Licence and credits

[Apache-2.0](LICENSE). Built on [ratatui](https://ratatui.rs),
[matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk) and, in the browser,
[ratzilla](https://github.com/ratatui/ratzilla).

The spark came from [iamb](https://github.com/ulyssa/iamb), a Matrix client in the terminal that is vim through and
through. matrix-rat is the take for people who would rather click, press a few plain shortcuts, and look at pictures.
