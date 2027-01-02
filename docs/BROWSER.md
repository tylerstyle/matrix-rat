# matrix-rat in the browser and on phones

What is different when matrix-rat runs in a browser: installing it as an app, tabs, files, sound, typing, and what stays on your device.

It is at **[tergelius.de/matrix-rat/app](https://tergelius.de/matrix-rat/app/)**. [Try it](https://tergelius.de/matrix-rat/app/?demo) with
made-up chats, without an account.

The app runs on your device and talks straight to your homeserver. There is no server of ours in between, no analytics, and nothing is
loaded from anywhere else. You need Safari 16.4 (also on iPhone and iPad), Chrome or Edge 91, Firefox 89, or a later one, and a
homeserver on `https://`.

<div align="center">
<img src="screenshots/browser-phone.png" alt="The browser app on a phone, from the demo: a chat with emoji reactions, the key bar with Esc, Tab, Ctrl, Alt and arrow keys above the message box, and the send button beside it" width="300">
</div>

## Install it as an app

- **iPhone and iPad:** open the page in Safari, tap **Share**, then **Add to Home Screen**. **Do this if you want to stay logged in:** in a
  normal tab, Safari deletes what a page has stored after 7 days without a visit. Notifications for the closed app need it, too.
- **Android:** open Chrome's menu, then **Install app**.
- **Computer:** Chrome and Edge offer **Install** in the address bar or the menu. In Firefox it runs in a tab.

## One tab at a time

Your login and your messages are stored in this browser, one account per browser profile. Only one tab can use them at a time.

- **A second tab** offers **Use here**, which moves the session over. The first tab then shows nothing of your chats any more. **Reload**
  there takes the session back.
- **If the other tab is asleep** and does not answer within 12 seconds, you get **Retry** and **Cancel**. Switch to that tab or close it, then
  try again.
- **What was not sent:** the stopped tab offers **Copy unsent draft**, and says what you have to do again after a reload.
- **"Open matrix-rat in one tab only"** stands at the top when your browser cannot keep tabs apart, for example on a plain `http` address in
  your own network. Then see to it yourself.

## Offline, and new versions

Without a network the app still opens and shows the rooms it has stored.

When there is a new version, the status line offers **Reload**. It waits until messages and uploads on their way are out. If you have files
or a voice message that are not sent yet, or have begun a message for a chat that does not exist yet, it asks once more before it goes
on without them. A new recovery key that is on the screen has to be saved first. `F1` shows which version runs.

## When the app crashes

The page says so and offers **Reload**. Nothing is sent anywhere. **Copy note** gives you a short note for a
[bug report](TROUBLESHOOTING.md#reporting-a-problem), without messages, names or addresses.

If it crashes again after that, choose **Reload & reset message cache**. It deletes only the stored copies of messages, which are fetched
again. Your login and your encryption keys stay. Close other matrix-rat tabs first. After two crashes within a minute the app does this
by itself.

## Pictures, sound and video

- **Pictures** are real pictures here. **Download original**, in the viewer or the message's menu, saves the file: up to 250 MB on a
  computer, 100 MB on phones and tablets.
- **Voice and audio messages** play with a tap on `▶`, also with the screen locked. The lock screen shows "Voice message" or "Audio" and
  "matrix-rat", never who or where. Speed (`X`) and seeking (`←` `→`) work as in the terminal with mpv.
- **Older iPhones:** Safari before iOS 18.4 cannot play most voice messages (Ogg/Opus). Download them instead.
- **Videos** play over the chat with a tap. `Esc`, **Close** or a tap beside them ends it. The same size limits hold.
- **GIFs** move while you see them. If your system asks for reduced motion, they wait for a click.

## Voice messages

Switch on **Settings → Record voice messages** first. The browser asks for the microphone at your first recording.

Start and stop with 🎤 in the message box, `Alt-M`, or `Rec` on a phone's key bar. A click on the running time at the bottom stops, too.
The recording waits in the message box: listen to it (`Alt-L`), send it (`Enter`), or throw it away (`✕`). It stops by itself after 10
minutes, or when you switch to another tab or app. What was recorded until then waits in the message box.

## Sending files

Pick, paste or drop files of up to **100 MiB** each, or less if your server takes less. Large ones are encrypted and sent one after the
other, with their progress in the chat, while you go on writing.

- `Del` on an upload stops it. If it had just finished, it is sent all the same, and the app says so.
- While a picture is prepared, the page does not react for a moment. `Del` cancels it right after that.
- A failed upload can be tried again while the page stays open. After a reload, attach the file again.
- HEVC videos, as iPhones film them, go as they are. Not every app plays them.
- With [Remove picture metadata](SETTINGS.md#picture-metadata) on, pictures over 20 MB are not sent.

## Typing on a computer

Dead keys (`´`, then `e`), the Compose key, input methods for Chinese, Japanese, Korean and others, and the system's emoji window work
wherever you type. In password fields, input methods stay off.

**On a Mac,** Option with `E`, `U`, `I`, `N` or `` ` `` begins an accent in text fields. In the room list these are matrix-rat's shortcuts,
until you type into its filter. A key you set yourself always comes first.

**Your browser's spell check** reads what you write. With some settings, such as Chrome's "Enhanced spell check", it sends the text to the
browser's maker. You can turn that off in the browser.

## On a phone

You type with your phone's own keyboard. The square **➤** beside the message box sends. The keyboard opens when you tap the box, and when
you begin something to write there, such as **Edit** or **Reply**. It closes when you tap a message or a room. An opened room waits for a tap
into the box: you will mostly want to read first.

**The key bar** above the message box has the keys a phone lacks:

| Key | Does |
|---|---|
| `☰` | opens the command palette, which has every action |
| `Esc`, `Tab`, arrows | as on a keyboard: an arrow goes on while you hold it |
| `Ctrl`, `Alt` | a tap holds it for the next key, a long press until you tap it again |
| `↵` | Enter: opens or switches what the arrows reached. In the message box it makes a new line |
| `Paste`, `Rec` | pastes text; records, once that is switched on |

**Enter** makes a new line, unless you set **Settings → Enter on phones** to `send`. Then `Alt` and Enter, or **Line break** in `☰`, make
one.

**Your phone's Back** closes the keyboard first. The next one closes the window that is open, as `Esc` does. What you typed there stays
until then.

**Fingers:** two fingers on the chat change the text size. In the picture viewer they zoom, and a swipe sideways goes to the next picture.
In a window with more fields and buttons than there is room for above the keyboard, a swipe brings the others into sight.
A quick swipe goes on by itself. The finger that stops it does nothing else: it opens no picture and gives no vote.

**At the bottom** you see only what is going on, such as a sound, an upload or a reminder. The state of the connection is in **Settings →
Connection**. A message that does not fit there is cut, and a tap shows all of it. Of a failure you still see
the reason.

## What only the terminal app does

- logging in with a QR code that matrix-rat shows (adding another device with one works here, too)
- searching all rooms at once (`Ctrl-G`)
- transcripts, translations and summaries
- writing in your own editor, and opening files in other programs
- exporting and importing message keys; use your recovery key or another device instead
- converting HEVC videos, theme files of your own, and [the commands for agents](AUTOMATION.md)

Notifications, also while the app is closed, are explained in [Notifications](NOTIFICATIONS.md).

## What is stored, and who can read it

Your login, your messages and your keys are in this browser's storage. **Whoever can use your browser profile can use your account.** On a
computer that is not yours, [log out](SETTINGS.md#logging-out-and-removing-a-profile) when you are done; closing the tab does not do that.

An earlier login that ended without a logout is [kept aside with its keys](SETTINGS.md#getting-an-earlier-login-back): the newest of each
account until you log out, the others for at least 30 days.

**Other pages of the same site** could read the storage as well. So no other page on `tergelius.de` runs any script, and the app itself
takes scripts from its own address only.

**To check a release yourself:** it is built from its git tag by [a public workflow](../.forgejo/workflows/release.yml), as
`matrix-rat-web-<version>.tar.gz`, with checksums of every file in `matrix-rat-web-<version>.sha256`. The site serves that archive,
pinned by its hash in the [NUR](https://github.com/tylerstyle/nur-packages).
