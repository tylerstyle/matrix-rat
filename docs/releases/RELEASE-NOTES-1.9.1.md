# matrix-rat 1.9.1

No new features, only fixes. After 1.9.0 we went through the whole app: a check of its security,
two real apps that verify each other, a test that presses random keys in windows of any size, an
iPhone and an Android phone.

**Please update.** Several fixes concern security: what counts as verified, where past messages
go, where your text and photos end up when the screen changes, and what a message, a link or a
file from somebody else can do. We found these ourselves and know of nobody who used one. 1.9.0 has
all of them, and older versions most.

## Before you upgrade

- **Your profile stays as it is.** Going back to 1.9.0 works.
- **This device may say "not verified" after the update**, although it did not before. That
  happens where it was only ever approved by hand from another app, without comparing emoji and
  without the recovery key: your account's identity was never confirmed on it. Click the notice in
  the status line (or choose **Encryption / Verify device** with `Ctrl-P`) and compare the emoji
  with a verified device, or enter your recovery key. Once is enough, and nothing is lost.
- **Restart `matrix-rat serve`** if you use agents or scripts.

## Fixed

### Verification and encryption

- **"Verified" means confirmed on this device.** matrix-rat shows a session or a person as
  verified only once this device knows your account's identity for sure. What could not be checked
  says so ("checking…", "unknown") and is not shown as good.
- **You are told when your own encryption identity was replaced**, in the status line and in the
  settings, with what to check first. If you had verified people, their rooms say that it was not
  they who changed anything.
- **Verifying works in more cases, and says what went wrong in the others**: which device to use,
  that the other side does not count as verified, or that the request was answered elsewhere. A new
  device says "verified" only once the other one has confirmed it.
- **"Try again" after an approval works.** If you logged in through your server's web page, setting
  up encryption opens that page for your approval, never asks for a password, and goes on once you
  have approved.
- **Encryption that another app set up meanwhile is never overwritten.**
- **Your recovery key verifies this device, however fast you enter it.** If it came before the
  device's own keys had reached the server, the device stayed "not verified" although the key was
  right. A device this happened to is put right shortly after the next start, by itself.
- **The list of people whose identity changed** stays right while it is open: an answer goes to the
  person you saw, and one who changes again is asked about again.

### Inviting people

- **Past messages go only to the identity you know.** Before they are shared, matrix-rat asks the
  server which encryption identity the person has now. If it changed, or the server does not say,
  sharing goes off and the window says why. You decide.
- **Accepting a request to join** says beforehand if whoever you accept can read what was written
  before. If the person's identity changed or could not be checked, it asks you first, too.
- **The answer is what the server has.** If it got lost, matrix-rat asks whether the person is
  invited, and says so if it cannot find out.

### Typing

- **What you type stays where you typed it.** If the screen changes by itself while you type (you
  were removed from the room, or the session ended), what you still type goes nowhere until you
  pause for 3 seconds or click. A window with a text field stays until you close it.
- **No window opens by itself over something you have typed.** Requests to verify and notices wait
  in the status line until you have sent or cleared it, or click them.

### Messages, links and files

- **A link shows where it really leads** if its text names another address. The real one stands
  behind it on the same line.
- **In the browser, photos and files go to the chat you chose them for.** One that takes a while to
  load waits there, even if you have opened another chat by then, and a note says so.
- **Messages with formatting have limits** on their size and depth. One that goes beyond them is
  shown as plain text.
- **Files from encrypted chats are checked** against their message each time, also when they come
  from the disk. JPEG pictures have a time limit, and the programs that play sound for the terminal
  app (`mpv`, `ffplay`) open only the one file they are given.

### Logging in

- **`https://` unless you typed `http://`.** If a server's settings lead to an unencrypted address,
  matrix-rat stays with the one you typed, or stops and says why. A session already saved with
  `http://` goes on as it is.
- **No leftovers.** A login that is not kept is logged out again on the server, and you are told.
  An expired session can only be logged in again as the account it belongs to.
- **After a login the topmost room opens**, not whichever arrived first. If you have already begun
  to do something, the room on screen stays.

### Phones and small windows

- **iPhone: the empty strip above the keyboard is gone**, in the app on the Home Screen and in a
  Safari tab.
- **A button that asks to be pressed again stays under your finger**, for example **Log out**,
  **Leave room** and **Ignore user**.
- **In low and narrow windows**, buttons, questions and the new recovery key stay readable and in
  reach, long texts scroll, and the filter of the member list keeps its place when the keyboard
  opens.

### In the browser

- **A page that was frozen** in the background saves the login's new tokens when it wakes up.
- **Logging out closes the notifications** of that login.
- **A tab that has stopped** clears its screen, and loads itself again once its login ended in
  another tab.

### Agents and scripts

- **Nothing is missed in silence.** `read_messages` and `wait_for_message` report `"gap": true` if
  there is a part of the room they could not look at.
- **Older messages are checked for later edits** before they count as yours.
- **Characters that nobody sees are taken out** of what an agent reads, and marked with
  `"hidden_characters": true`.
- **`--media-dir` and `--send-dir` refuse a folder of another user** of the machine (root is fine).
- **What looks like a room's address** is only looked for among addresses, never among names.

All of it is described in [docs/AUTOMATION.md](../AUTOMATION.md).

## Good to know

- **Still open, for 1.9.2:** if you use the browser app in two tabs, and the browser freezes one of
  them in the middle of saving, that one can still finish its write after the other has taken over.
  We have seen it only in a test that forces it. One tab at a time avoids it.
- **Size of the browser app:** the first visit loads 5.23 MiB (5.18 MiB with 1.9.0), or 7.45
  MiB from a server that compresses on the fly (7.38 MiB).
- **Tests:** 4,560 unit tests, 134 tests against a real homeserver, all of them on
  Continuwuity and on Tuwunel, 531 checks in a headless browser, 18 fuzz targets for 30
  minutes each, and a round on an Android phone.

## For packagers and server operators

- **`ruma-html` 0.10.0 is a patched copy** in `engine/vendor/ruma-html` (MIT), for the limits on
  formatted messages. What was changed is in its `PATCHES.md`.
- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the profile format, the content
  security policy and the supported browsers are unchanged.
