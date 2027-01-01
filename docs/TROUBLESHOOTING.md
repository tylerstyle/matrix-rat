# When something does not work

What to try first, what the status line tells you, and what to send along when you report a problem.

## Ask matrix-rat first

matrix-rat can tell you what it found on your computer: the terminal, pictures, notifications, clipboard, sound, and settings it did not
understand. There are two ways to ask:

- In the app: `Ctrl-P`, type `doctor`, choose **What the app found here**. In the settings (`F2`) it is **What the app found**. `c` copies
  the report.
- In a shell: `matrix-rat doctor`. It needs no login, and also works while matrix-rat runs. Run it in the terminal you use, since it asks
  that terminal what it can do.

In the app, the report begins with **Encryption** when others cannot encrypt for this device. What to do then is
[here](ENCRYPTION.md#when-the-server-lost-this-devices-keys).

Lines marked `!` need seeing to. `~` marks a limit worth knowing. Nothing private is in the report: no account, server, room, path or
file name. So you can paste it into a bug report.

## Common problems

| Problem | What to do |
|---|---|
| **Pictures are coloured blocks** | Real pictures need a terminal with the kitty graphics protocol, such as [kitty](https://sw.kovidgoyal.net/kitty/) or [Ghostty](https://ghostty.org), and matrix-rat directly in it. In tmux, zellij, screen, WezTerm and Konsole they are blocks. `O` opens a picture in your system's viewer. |
| **GIFs stand still** | They move in kitty and in Ghostty 1.4 or later, while you see them and the window has the focus. A very large one stays still, with a `GIF` badge. |
| **`Shift-Enter` sends the message** | Your terminal does not tell it from `Enter`. Use `Alt-Enter` for a new line. |
| **A key does nothing** | The terminal or the desktop may keep it for itself. The report names bindings in your settings that took a key away. [Change the key](KEYS.md), or use the command palette. |
| **I cannot select text with the mouse** | matrix-rat takes the mouse. `c` copies a message. Or switch **Mouse** off in the settings. |
| **Copied text does not arrive** | Copying goes through the terminal (OSC 52), which has to allow it. |
| **Pasting a picture fails** | Install `wl-clipboard` (Wayland) or `xclip` (X11). |
| **Links and files do not open** | Install `xdg-utils`; matrix-rat needs `xdg-open`. |
| **No notifications** | Look whether **Do not disturb** is on. There are none for the room you are reading. More in [Notifications](NOTIFICATIONS.md). |
| **Voice messages do not play or record** | Install `mpv` to play. See [Programs for sound](SETTINGS.md#programs-for-sound). |
| **Colours look wrong over SSH** | Set `COLORTERM=truecolor` on the far side, if your terminal can show it. |
| **There are no colours** | The variable `NO_COLOR` is set. |
| **`matrix-rat is already running with profile …`** | It is open in another window, or `matrix-rat serve` runs on that profile. For a second account use [another profile](SETTINGS.md#several-accounts). |
| **A message cannot be decrypted** | It says why. See [Encryption](ENCRYPTION.md#in-place-of-a-message). |
| **A message says `✕ not sent`** | Select it: `Enter` tries again, `Del` discards it and gives you its text back. See [When a message does not go out](GUIDE.md#when-a-message-does-not-go-out). |
| **I was logged out** | Your session ended, on your server or from another device of yours. Log in again with the same account. Your [drafts](GUIDE.md#drafts) are there again. If the session had only expired, whatever still waited to be sent goes out then. If it ended for good, texts that waited come back as drafts, and files and the like are lost. In both cases a file or a voice message in a message box is lost, and so is a change to a message that was not done. After the login the app tells you once how many there were. More in [When a message does not go out](GUIDE.md#when-a-message-does-not-go-out). |

## When it is stuck

`Ctrl-Q` quits and `Ctrl-Z` suspends to the shell, also from behind a popup. If the keys do not get through, `Ctrl-P` and **Quit** does the
same. In the browser, reload the page.

**In GNU screen,** `Ctrl-Q` and `Ctrl-S` do not reach matrix-rat. The line `defflow off` in your `~/.screenrc` lets them through.

## Network trouble

The status line says how the connection is:

| It says | It means |
|---|---|
| `synced` | your server has answered |
| `connecting…` | the first answer is still to come |
| `no answer` | nothing from the server for 40 seconds |
| `offline` | the connection is lost, or the server has a problem; matrix-rat keeps trying |

You do not have to do anything. matrix-rat connects again by itself, also when your computer wakes up. Messages that failed because of
the connection say `trying again` and go out once the server answers.

- **`older messages could not be loaded`** is not the beginning of the room. They are asked for again when you scroll up or the connection
  is back.
- **A change that got no answer in time** (a room setting, an invitation) may have been made all the same. matrix-rat says when it does not
  know. Look before you repeat it.
- **Downloads** that hardly move are given up. One saved to your download folder goes on as long as data comes, up to 4 GB and one day.
- **`The file is empty`** after you saved one: nothing came, and the message does not say that there is more. Your server can answer so
  for a moment. Save it again; if it stays empty, so is the file.
- **`could not be loaded` in place of a picture:** click it, and matrix-rat asks your server once more.
- **`session not saved: trying again`**: your login could not be written to the disk, which may be full. Mend that before you quit, or the
  next start may ask you to log in.

## "Connection stopped"

If the part of matrix-rat that talks to your server fails, the app stays open and starts it again by itself, up to three times in five
minutes. What was being sent comes back into the message box.

After that the status line says `✕ connection stopped`, with a **Restart** button; the command palette has **Restart connection**. If it
asks you to restart matrix-rat instead, quit and start it again. If you quit while the connection is down, your unsent
[drafts](GUIDE.md#drafts) are kept, **but in a file that is not encrypted**, until the account connects again.

## The saved session does not open

The login screen then says why, for example that your keyring is locked or a file cannot be read. **Mend that and press Try again.**

Logging in anew makes this a new device. Do that only if nothing else helps, and have your recovery key ready. The earlier login is set
aside and not deleted, so you can [get it back](SETTINGS.md#getting-an-earlier-login-back).

If it says that a newer matrix-rat used this profile, start a version that is at least as new. This one changes nothing.

If only the kept copies of messages or pictures are damaged, matrix-rat starts with empty ones and says so. You do not have to log in
again.

## Over SSH, and in tmux, zellij or screen

**Over SSH,** matrix-rat runs on the far computer:

- Notifications go through your terminal.
- Voice messages are not played; `s` saves one. They are recorded only if you [name a recorder](SETTINGS.md#programs-for-sound) yourself.
- Whether your desktop is dark or light is looked up only once, at the start.
- Pasting a picture does not work, unless the X display is forwarded.

**In tmux, zellij and screen,** pictures are coloured blocks and emoji stay small, whatever the terminal around them can do.

## Logs and crash notes

Both stay on your computer. Nothing is sent by itself.

**Logs** are in `~/.local/state/matrix-rat/<profile>/`, one file a day, for 14 days. They hold matrix-rat's own notes, without message
text, passwords, keys, or the IDs of rooms and people. For more detail on a problem with the connection, start it once like this:

```sh
MATRIX_RAT_LOG=matrix_rat=info,matrix_sdk=warn matrix-rat
```

**Then IDs of rooms and people can be in the log.** Read it before you give it to anybody.

**A crash note** is written when matrix-rat crashes: version, system, the place in the program, and the time. No messages, IDs or paths.
**View last crash note** in the command palette shows it, and `matrix-rat doctor` prints it. On your disk it is `last-crash.txt`, beside the
logs. What the browser app offers after a crash is in [In the browser](BROWSER.md#when-the-app-crashes).

## Reporting a problem

Write to the [issues on GitHub](https://github.com/tylerstyle/matrix-rat/issues). It helps to add what you did, what happened, the report of
`matrix-rat doctor`, and the crash note if there is one.
