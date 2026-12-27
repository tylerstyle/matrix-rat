# matrix-rat 1.9.0

GIFs play in the chat, emoji get a new picker and can be big, and a new device logs in with a
QR code instead of a password. In the browser app much was made for phones. Coding agents can
now receive and send files. One fix matters to everybody: **a single message could freeze the
app** in every version from 0.5.0 to 1.8.0.

## Please update: a message could freeze the app

A message with a certain kind of code block kept the syntax colouring busy forever. Whoever
opened the room had a frozen app, in the terminal and in the browser, and again each time.
Anyone who can write in a room with you could send one, by accident or on purpose.
Nothing could be read or stolen that way. The fault is in the library that colours code
(`syntect`); matrix-rat 1.9 brings a corrected copy, and colouring now has a time limit that
holds in the middle of a line too. We found it with our own tests and know of nobody who
used it.

## Before you upgrade

- **There is no way back to 1.8 with the same profile.** The new `matrix-sdk` 0.21 saves
  invitations in a form that older versions cannot read. 1.9 takes over a 1.8 profile as it
  is, without a new login. After that, 1.8.0 stops at the profile without touching it and
  names the version to use. The same holds for the browser app.
- **Restart `matrix-rat serve` after the update.** Agents need a `serve` of version 1.9 for
  replies, edits, reactions and files; with an older one the tools say so.
- **`r` on a message works differently.** It opens a small bar with seven quick reactions;
  `+` or a letter goes on to the full picker. The seven can be changed (`quick_reactions` in
  `config.toml`).
- **New settings**, all in **Settings** (`F2`) as well, except the first: `quick_reactions`,
  `skin_tone`, `big_emoji` (on), `animated_images` (`"auto"`) and `remove_picture_metadata`
  (off). No setting or key binding was removed.

## New

### Pictures and emoji

- **GIFs and animated stickers play in the chat** and in the picture viewer: in the browser,
  and in terminals that can show moving pictures (kitty, Ghostty 1.4 or later). They pause when
  they are out of sight or the window is not in use. `animated_images` is `"auto"`, `"click"`
  (they start when you click them) or `"off"`. In the browser, a system set to reduced motion
  counts as `"click"`. `matrix-rat doctor` says what your terminal can do.
- **A new emoji picker.** One list to scroll through: recent ones, custom emoji by pack, then
  all the others in their groups, with a search over everything. In the browser it is a window
  of its own, and on phones a sheet at the bottom that stays open for several emoji. A **skin
  tone** can be set once for all.
- **Big emoji.** A message of one to five emoji and nothing else is drawn big: in the browser
  and in kitty. Custom emoji are big wherever their pictures are shown, in Ghostty too.
- **A blurred preview** stands where a picture is still loading, if its sender's app sent one.
  matrix-rat sends one with your larger pictures and videos.
- **Pictures without their metadata**, if you want (off by default). Photos often hold the
  place where they were taken, the time and the camera. With **Remove picture metadata** on,
  all of that goes before a picture is sent, and its pixels stay as they are. A picture it
  cannot be removed from, such as HEIC, is not sent, and you are told. Videos and other files
  are not covered.

### Logging in, devices and encryption

- **Log in with a QR code** (terminal app). Choose it on the login screen and scan the code with
  a device that is logged in and verified. That device shows two digits: type them into
  matrix-rat, then approve the login on the other device. No password and no recovery key are
  needed: the new session is verified and has all your keys.
- **Add a device with a QR code** (both apps). The other way round: matrix-rat shows the code,
  and a new phone or computer scans it. This needs a matrix-rat that was logged in by the
  browser or by a QR code, and is verified.
- Both need a homeserver with a login service (OAuth) that offers it, such as Tuwunel or
  Continuwuity with their own one switched on, or Synapse with Matrix Authentication Service.
  matrix-rat asks the server and says what is missing.
- **Catch messages while you are logged out everywhere** (off by default). What was sent to you
  in encrypted rooms while no device of yours was logged in could never be read. If you turn
  this on, your homeserver keeps a locked device that receives the keys, and matrix-rat fetches
  them after your next login. It needs a server that supports it (MSC3814): Tuwunel does, many
  others do not yet.

### Rooms

- **Invitations say what the other person will be able to read.** In an encrypted room with an
  open history, the keys to past messages went out with every invitation without a word. The
  invitation window now says so and has a switch, **Share past messages** (on by default).
  `/invite` opens this window instead of inviting at once.
- **More room settings:** guest access, listing the room in your homeserver's public directory,
  and letting the members of chosen spaces join without an invitation.

### The browser app, above all on phones

- **Android's Back button** closes the open menu, picture or video instead of the whole app.
- **The keyboard fits the field:** a search key for searches, an address layout for addresses,
  no autocorrect in codes. Password managers can fill in your password wherever it is asked for.
- **Menus over a picture** cover only what they lie on. Before, the whole picture vanished.
- **On a narrow screen** the list of your sessions shows names in full and every button, and
  the settings of a room are found in the command palette (`Ctrl-P`) by their names.
- **With the phone held sideways,** very flat windows keep the lines that matter. Before, "Sign
  out" or "Accept" could be there without the session or the person it was about. Upright, every
  button for a room's addresses can be reached now, and the warning before encryption is turned on
  can be read to its end.
- **While it starts** you see a start screen in your theme's colours and "Connecting…" instead
  of an empty page. The mouse pointer shows what can be clicked, scrollbars are slimmer, and the
  page keeps clear of camera notches and rounded corners.

### Agents and scripts

- **Files in both directions.** An agent can fetch the pictures and files you send it, only from
  your verified, encrypted messages and only into a folder you name (`--media-dir`). It can send
  you files too, only from folders you name (`--send-dir`), and never hidden files or links.
  For scripts there are `matrix-rat download` and `matrix-rat send-file`.
- **Replies, edits, reactions and reading back.** Agents can answer a certain message, correct
  their own messages, react, and read older ones. A reaction never counts as your answer,
  because reactions are not encrypted in Matrix. Answer in words.
- **[docs/AUTOMATION.md](../AUTOMATION.md)** describes the tools, their limits and what a
  homeserver could still do to mislead an agent.

## Fixed

- **"Verified" although it was not.** When both people confirmed the emoji at the same moment,
  matrix-rat could say "verified" although nobody was: the person was not trusted later, and an
  agent refused their messages. That is now completed, or it says that nothing was verified.
  "Verified" also appears only once your server has stored it. **If somebody you verified is not
  shown as verified, please verify once more.**
- **Verifying somebody you have no chat with yet** got stuck, because matrix-rat asked before they
  had joined the new chat. It now says that they have to accept the invitation first, and asks
  them once they are in. In a chat just made, the other person could also be left without the key
  to your messages; they get it now. The other way round, their request showed only as text, with
  nothing to accept, if it arrived a moment before its key. matrix-rat now asks you as soon as the
  key is there.
- **Your recovery key and the browser's password manager** (browser app). If you logged in with a
  password and typed the recovery key next, Chrome could offer to save the key as a password.
  The key has a field of its own now. **If you ever tapped "Save" there, delete that entry in
  your password manager.**
- **Log in with the browser:**
  - servers with Tuwunel's own login service refused matrix-rat;
  - on servers like matrix.org the session could end after a restart, because it was saved as
    one with a password.
- **An older copy of a profile put back** no longer stays "offline" for good. matrix-rat now asks
  you to log in again and keeps your messages and keys
  ([GitHub #8](https://github.com/tylerstyle/matrix-rat/issues/8)).
- **A login being saved is finished** even if you press `Esc` or quit in that moment. Before, it
  could be cut off halfway. The login screen also warns when an address starts with `http://`,
  where others on the network can read your password.
- **A login stopped with `Esc`** right after the password was sent left a session without keys in
  your list of sessions. matrix-rat now logs it out again.
- **New messages after a fresh login** were counted too low on servers like Continuwuity, and
  mentions among them were missing.
- **Inviting from a device that is not verified** works in encrypted rooms with an open history.
- **Emoji and text in the terminal:** some emoji, such as ❤️, could vanish and shift the text
  beside them.
- **kitty and Ghostty:** where a popup or a mark lay over a picture, the rest of the picture in
  those rows was missing too.
- **GNU screen:** the message field began with stray characters (`11;rgb:…`), which went out with
  the next message. The README says how to let `Ctrl-Q` through screen.
- **Reloading the page** opens the room you were in, with what you were writing. Before, it
  opened the topmost room.
- **While you search in a room,** a phone's menu button, `Ctrl-P` and `F2` open the command palette
  and the settings. They did nothing before.
- **A second browser tab** taking over no longer leaves a false crash note behind.

## Good to know

- **Only in the terminal app:** search across all rooms (`Ctrl-G`), logging matrix-rat itself in
  with a QR code, converting HEVC videos, local transcripts, translations and summaries, your own
  theme files, exporting and importing room keys, and the agent commands. The
  [browser guide](../BROWSER.md) has the full list.
- **Not yet:** calls.
- **Limits for GIFs:** on phones up to 4 MiB each, in desktop browsers 10 MiB, in the terminal
  20 MiB. In terminals such as WezTerm, and inside tmux, zellij or screen, they stand still.
- **Size of the browser app:** the first visit loads 5.18 MiB (4.91 MiB with 1.8.0), or 7.38 MiB
  from a server that compresses on the fly (6.97 MiB). Later visits start from the browser's
  cache.
- **Testing:** 4,152 unit tests, 122 tests against a real homeserver (all of them on Continuwuity
  and on Tuwunel), 474 checks in a headless browser and 13 more around a deliberate crash, and
  17 fuzz targets run for 30 minutes each. What they found is fixed. Two rounds on an Android
  phone found most of the small things listed above.

## For packagers and server operators

- `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base` and `matrix-sdk-indexeddb` move from 0.20.1 to
  0.21.0 (pinned exactly), and with them `vodozemac` to 0.12.0, `hpke` to 0.15.3, `rusqlite` to
  0.43.0 and `libsqlite3-sys` to 0.40.0. New in the lock file is `fs4` 1.1.1; `qrcode` 0.15 is a
  direct dependency now, and so is `flate2`.
- `syntect` 5.3.0 is a patched copy in `engine/vendor/syntect` (MIT; see its `PATCHES.md` and our
  `NOTICE`). It goes again once a release has the fix.
- The profile's format mark goes from 1 to 2 (see **Before you upgrade**).
- `default.nix`, the minimum Rust version (1.99), the page's Content Security Policy and the
  supported browsers are unchanged.
- The QR login asks the server about once a second. Continuwuity takes 30 such requests a minute
  by default, so a code lasts about a minute there. Raise
  `unauthenticated_request_ratelimit` for more time.
