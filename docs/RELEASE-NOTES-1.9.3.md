# matrix-rat 1.9.3

Fixes, small things made better, and a tidier inside. The emoji window in the browser shows what you
tapped, and the same keys move in every window with a list.

## Before you upgrade

- **Your profile stays as it is.** Going back to 1.9.2 works.
- **Restart `matrix-rat serve`** if you use agents or scripts.

## Better than before

- **The emoji window in the browser shows what you tapped.** The emoji gets the outline and a short flash, and on
  a phone a line in the window shows your message with it. An emoji your device cannot draw no longer leaves an
  empty tile.
- **The same keys in every window with a list.** `Ctrl-N` and `Ctrl-P` go down and up (most browsers keep `Ctrl-N`
  for themselves), `PgUp` and `PgDn` a page; `Home`, `End`, `j` and `k` work wherever they are not needed for something
  else. In the command palette it is `Alt-P` that goes up, as before: `Ctrl-P` closes it. The arrows together with
  `Ctrl` or `Alt` no longer move a list.
- **A swipe goes as far as your finger.** The highlighted row stays in sight when the window gets lower, for
  example when a phone's keyboard opens. A list you scrolled yourself stays where you left it.
- **Taking a session back from another tab** needs one tap on **Reload**, not two.
- **Declining an invitation and withdrawing a request to join ask first,** wherever you choose them. `/leave`
  does both, too.
- **"Enter recovery key…"** is in the menu of a message that cannot be read, where the key can help, also on a device
  that is not verified yet. A key pasted over several lines is taken whole, and in the browser **Paste** reaches every
  field for a password or key.
- **The "Encryption" row in the settings** is red for everything that needs doing, a replaced identity and missing
  signing keys as well.
- **Help** (`F1`) goes through its text by the page and says which lines you see.

## Fixed

### Messages and notifications

- **A room you just joined, or left and joined again:** messages that came before matrix-rat knew that you are in it
  give their notification, number and mention, once. In a room joined again these could stay away
  until the next start. What was written before you joined is not announced; in a lively room such a message could take
  the place of the first new one.
- **Somebody you just ignored on another device** is quiet at once, also when they call.
- **Edited messages:** search, pinned and saved messages, threads, forwarding, the archive and the room list all go
  by one rule for which edits count.
- **Forwarding a file or sticker, and in the browser sending a file over 20 MB:** matrix-rat first makes sure whether
  the room is encrypted, also right after you joined it. If the server does not say so within five seconds, nothing
  is sent, and matrix-rat tells you. Nor is encryption turned on while the server does not say whether it is on already.
- **Polls:** the votes are counted by the server's clock, so a device whose clock is wrong ends a poll correctly.
  Ending one needs a connection now.
- **A message you wrote without a connection** can be read on a device the other person logged in on meanwhile, too:
  before it goes out, matrix-rat asks the server who has a new device. It waits four seconds at most, and sends it
  then in any case.

### Double clicks, and keys that are held down

- **The second one of a double click, or of a tap that lands twice, answers no question.** Another click there
  counts after 0.7 seconds; elsewhere it counts at once.
- **The `Enter` that opened a window with a question no longer answers it,** however long you hold it: another press
  counts after 0.7 seconds. The same goes for every page an `Enter` leads to in a window, for sending a sticker, a
  reaction or a vote, and for the key that asks before a large file is saved. In menus and settings another press counts
  at once in the browser; in a terminal, which mostly cannot tell a held key, it also takes 0.7 seconds.
- **`Del` held down** no longer answers the question it asked, where the browser or the terminal tells a held key.
- **An `Enter` held a moment too long** in the command palette or a menu no longer sends the draft in the message box.
- **`Ctrl-Q` held down** no longer quits past a question about an unsent voice message or a new recovery key.

### When the server does not answer

- **Changes in a room** that get no answer are told of after 30 to 90 seconds, not after up to three minutes, and
  matrix-rat says "It is not known whether …" where the server may have made the change after all. Joining, making or
  upgrading a room and a new picture may take longer.
- **In the browser,** pinning, forwarding, accepting an invitation and changing your own name or picture no longer wait
  for ever.

### Pictures, videos and windows

- **Videos in the browser's gallery** are the same as in the chat: GIFs from bridges loop in silence, and a kind your
  browser cannot play is refused before it is loaded.
- **When the app stops while a phone's keyboard is open,** the window that says so has the whole page. With the phone on
  its side its buttons were out of sight.
- **Accounts with thousands of rooms that all look the same,** such as a flood of invitations with one name, no longer
  end the app at every start, in the browser and in the terminal.
- **Small windows and phones:** a narrow poll shows every answer when you vote, the window of a room's picture shows its
  **Back** button, and the status line keeps "do not disturb", due reminders and **Restart** in sight.
- **In the pinned and the saved messages** the name on the highlighted row can be read in every theme, and on a phone
  the question before a saved message goes together with its reminder is no longer cut off.
- **Custom emoji and stickers** may have names of up to 100 bytes, as Matrix allows.

### Logging out

- **In the browser, a logout checks right before it goes out whose session it is.** If another tab took it over in the
  meantime, that tab stays logged in.
- **Nothing of an ended session stays in the open app:** the room list's filter and place, windows, sounds and pictures.

## Good to know

- **Known:** with a clock that runs ahead, your own vote changed shortly before a poll ends can show the first answer
  until the next start.
- **Known:** the first login with thousands of rooms is slow, in the browser about 105 seconds for 5,000 rooms on a
  fast computer. Later starts take about a second.
- **Tests:** 5,287 unit tests, 142 tests against a real homeserver, all of them on Continuwuity and on Tuwunel, 658
  checks in a headless Chromium, 215 in Firefox on Linux, 18 fuzz targets for 30 minutes each, and a round on an
  Android phone.

## For packagers and server operators

- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the profile format, the content security policy and
  the supported browsers are unchanged.
- **`eyeball-im-util` 0.11.0 is a patched copy in the repository now** (`engine/vendor/eyeball-im-util`, MPL-2.0,
  named in `NOTICE`), beside `ruma-html`, `syntect` and `ratzilla`.
- Ten packages fewer in `Cargo.lock`: the browser app's copy of `ratzilla` holds only what the app draws with.
- The first visit loads 5.17 MiB (5.14 MiB with 1.9.2), or about 7.2 MiB (7.1 MiB) where the web server compresses
  the files itself.
