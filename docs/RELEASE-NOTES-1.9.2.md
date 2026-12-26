# matrix-rat 1.9.2

Smaller, quicker and easier on memory, above all in the browser, and more careful with what you
type. No new features.

## Before you upgrade

- **Your profile stays as it is.** Going back to 1.9.1 works.
- **Browser: old ended logins are cleaned up.** When a session ends, its messages and keys stay in
  the browser. From now on matrix-rat keeps the newest one of each account, until you log out. Older
  ones are deleted for good, keys and all, 30 days after they were set aside; for those that are
  there already the 30 days begin with the update.
- **Restart `matrix-rat serve`** if you use agents or scripts.

## Faster and smaller

- **Coming back to the browser app is faster** in Chromium on a computer, which now always uses the compiled
  code it has kept from the last visit; before, it often did not. With the processor slowed down four times
  the first messages were there after 1.1 seconds instead of 1.7. On a fast computer the difference is
  small. A first visit takes as long as before, and so did the start on the Android phone we tried.
- **The first visit loads 5.14 MiB** (5.23 MiB with 1.9.1), or about 7.1 MiB (7.45 MiB) where the web server compresses
  the files itself.
- **Saving and playing big files in the browser** goes in small pieces: saving 50 MB takes about 1 MB
  of the app's memory instead of 50.
- **The terminal app keeps less memory** after a busy start (Linux with glibc): on an account with 200
  rooms about 102 MB a minute later, instead of 165.
- **Photos on Android**: getting one ready takes about 0.3 seconds. In Chrome it could take 5 seconds
  for each photo.

## Fixed

### Encrypted rooms

- **Whoever joins an encrypted room later can read what you write from then on.** On some servers
  (Continuwuity) they could not, as matrix-rat did not notice that somebody had joined; on others it could
  happen with a message sent right after a start. matrix-rat now notices on every server who comes to a room
  and who leaves it. Messages they could not read before stay that way.
- **Right after a start, and when the connection comes back,** a message waits until the server has said what
  is new. That takes a second or two as a rule, and ten at most.

### Typing

- **What you type while a new chat is being made** lands in that chat and in no other. The window has a
  **Message** field for it, and closing it asks first if there is something in it.
- **A draft from last time never gets lost behind what you type now.** If it comes a moment later, it
  goes above your text, in the browser once you stop typing for a moment, and `Enter` does not send it
  before you could see it.
- **Terminal: what you wrote without a connection** is there after the next start, also when you have
  already begun to write something else, when you had to log in again, or when the store could not take
  it for a while. If matrix-rat cannot tell whether it already has a text, it shows it twice rather than
  lose it.
- **`/upload` with a text below it** says what to do instead of taking the text for a file's name.

### Notifications and the room list

- **A message that comes just before matrix-rat knows that you are in its room** gets its notification a
  moment later, once, by the same rules as any other.
- **A room that shows no latest message after a login** gets it, and its place in the list, about three
  seconds later.

### Sending files and pictures

- **One file of several that cannot be sent** is named, with the reason, and is back in the message box of
  its chat. `Enter`, `Ctrl-C` and `Backspace` leave it alone until you could see it.
- **Terminal: a fifth message with files**, while four are still being read, waits for its turn ("◌ waiting",
  `Del` takes it off) instead of being refused.
- **Files that waited while the connection started again** are back in the message box and are no longer
  told of as lost as well.
- **Photos in CMYK** (made for printing) have their right colours when they are shown small. They were nearly
  black. Some rare photos that came out as green stripes are right, too.
- **A damaged or hostile picture** no longer keeps a processor busy for up to a minute.

### In the browser

- **Accents and input methods on a computer.** `´` and then `e` gives "é" wherever you type, also in
  passwords. The Compose key, input methods such as those for Chinese, Japanese or Korean, and the system's
  emoji window work, too; in passwords input methods stay off. Until now the browser app on a computer lost
  them.
- **Two tabs:** a page the browser froze in the middle of saving no longer writes over what another tab
  did meanwhile. It loads itself again if nothing is lost by that, and otherwise asks. This was the
  point still open in 1.9.1. A page you come back to with the browser's **Back** loads itself again.
  A page that stopped because another tab took over names what its **Reload** would lose, such as an
  open edit or attached files.
- **"Later" right after a login**, when matrix-rat asks for the recovery key, opens the topmost room on slow
  devices too.

### Logging in and verifying

- **Terminal: a login in the browser or by QR code that the server gave to another device** is not kept.
  matrix-rat logs it out again, says so, and leaves the session you had as it was.
- **A login by QR code that is not kept leaves nothing behind** on the disk.
- **Verifying two of your own devices** also ends well if both say "They match" in the same moment. The new
  one could end up without its keys, or not verified at all.
- **If the encryption identity of somebody you have verified changes** in the very moment in which matrix-rat
  saves the verified one, the change is no longer lost, and the warning comes at once.
- **A request to verify in a chat** shows what became of it: completed, timed out, cancelled, or the
  emoji or the keys did not match.
- **"synced" means that the server has answered.** After 40 seconds of silence the status line says
  "no answer", and the browser shows "offline" as soon as the device has no network.
- **A message that cannot be read** offers the recovery key where that is what may help.

### Windows and lists

- **Finding people:** a line says when more people match than are shown, `▲` and `▼` show where there are
  more, and the mouse wheel or a swipe goes through them.
- **A key or a click only acts on the entry you saw.** If somebody takes back a request to join in the
  moment you press `Enter`, the next person is not let in instead: nothing is highlighted until you
  choose again. It is the same for a space's rooms, image packs, pinned and saved messages, ignored users
  and a room's addresses, also after you removed an entry yourself: to remove several, press `↓` before
  the next `Del`.
- **Buttons, questions and notes** fit narrow phone screens and say "tap" where you tap. Requests to join
  show the whole reason.
- **A new recovery key is asked about twice**, because the old one stops working. `Enter` alone keeps the
  old key. If matrix-rat was closed before you confirmed that you saved a new one, the page says so.
- **On phones the key bar rests for a moment** (0.7 seconds) when matrix-rat itself closes the text field and
  the keyboard goes away, so that a tap meant for a letter does not hit a key of the bar.
- **With text selected on a phone, the key bar works on that text:** `Ctl` and backspace delete it, `Pst`
  replaces it, and an arrow puts the cursor at its start or end. Before, they acted where the cursor had
  been, and after an arrow the next letter could replace all that had been selected.
- **A mistyped server address** is named before anything is asked of it.

## Good to know

- **On a Mac, in the browser,** Option with `E`, `U`, `I`, `N` or `` ` `` begins an accent while you write, and
  is no shortcut there. In the room list these stay shortcuts until you type into its filter, and a key you
  set yourself in `[keys]` always comes first. The command palette has all of these actions.
- **Accents were tried in Firefox and Chromium on Linux,** not on a Mac, on Windows or in Safari. If typing goes
  wrong for you, please tell us. The entry `mr.text_field` with the value `never` in the page's local
  storage (developer tools of the browser), and a reload, bring back the old way.
- **Known: some very large photos are sent without a small version**, for example a progressive JPEG of more
  than about 42 megapixels. The photo itself goes out as it is.
- **Tests:** 5,062 unit tests, 138 tests against a real homeserver, all of them on Continuwuity and
  on Tuwunel, 609 checks in a headless Chromium, 211 in Firefox on Linux with real key presses,
  18 fuzz targets for 30 minutes each, and a round on an Android phone. From now on a round in Firefox
  comes before every release.

## For packagers and server operators

- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the profile format, the content
  security policy and the supported browsers are unchanged.
- `toml` is no longer a direct dependency: settings and themes are read with `toml_edit` alone.
