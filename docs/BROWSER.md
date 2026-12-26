# matrix-rat in the browser and on phones

matrix-rat compiles to WebAssembly and runs directly in desktop and mobile browsers at **[https://tergelius.de/matrix-rat/app/](https://tergelius.de/matrix-rat/app/)** (try it without an account at [`?demo`](https://tergelius.de/matrix-rat/app/?demo)). Everything runs locally in your browser and talks directly to your homeserver — there is no backend of ours, no analytics, and nothing loaded from another origin. One thing is the browser's own: its spell check reads what you write in the message box, and with some settings (Chrome's "Enhanced spell check", for example) it sends that text to the browser's maker, which you can turn off in the browser's settings.

**Supported browsers:** **Safari 16.4+** (iOS/iPadOS 16.4+), **Chrome/Edge 91+**, or **Firefox 89+** (WebAssembly SIMD is required; older devices stuck below iOS/iPadOS 16.4 cannot run the browser app).

*(Up to 1.3 the browser app lived at `tylerstyle.github.io/matrix-rat/`, which now redirects here. Because a new domain is a new browser origin, log in once at the new address and re-add it to your home screen.)*

---

## Installing as an app

- **iPhone and iPad (Safari):** Open the app in Safari, tap **Share → Add to Home Screen**. Safari deletes site storage after 7 days without a visit in a regular tab (logging you out), whereas a Home Screen app is exempt — and iOS Web Push also requires a Home Screen app.
- **Android (Chrome):** Open the menu, then **Install app**.
- **Desktop:** Chrome and Edge offer **Install** from the address bar or menu; Firefox runs it in a tab.

---

## Session, offline use, updates, and crash recovery

- **One tab owns your session.** Your login, store passphrase, and encrypted message store live in browser storage (one account per browser profile). Where the browser supports the Web Locks API (HTTPS and `localhost`), opening a second tab offers **Use here** to hand the session over cleanly without splitting keys or refresh tokens. The tab that stopped shows nothing of your chats any more and offers to copy an unsent draft; when you log out in the other tab, or that login ends there in another way, it loads itself again and forgets that draft too. One tap on its **Reload** takes the session back without asking again. The tap counts for that one start, for 10 seconds: loaded again in any other way, or as a copy of the tab, it asks like any second tab. Waiting for the other tab to finish stopping is bounded to 12 seconds: if the other tab is asleep and does not answer in time, the overlay offers **Retry** or **Cancel** (returning to a stopped state with **Reload**). On **Chromium** (which implements Page Lifecycle `freeze`/`resume`), a frozen tab write-fences itself, pauses sync, writes nothing more to its message store, and releases its worker lock so another tab can take over immediately without touching shared storage on resume (note that desktop Chromium's automatic background-tab policy ordinarily exempts pages holding Web Locks or blocking IndexedDB locks, while explicit or mobile suspension can still freeze them); **Safari/iOS and Firefox** do not implement `freeze`/`resume` and rely on the 12-second takeover bound with **Retry** / **Cancel**. On origins without Web Locks (such as plain LAN HTTP), the app falls back to best-effort tab coordination (`BroadcastChannel` and a `localStorage` heartbeat) and shows `"Open matrix-rat in one tab only"` — keep only one tab open there, as the fallback is best-effort rather than strict mutual exclusion. A tab that wakes there goes on only if the browser's storage still names it as the running one; if another tab took over meanwhile, even one that is closed by now, it stops.
- **After a frozen tab wakes (Chromium).** If another tab took the session over meanwhile, the tab that wakes stops and leaves the store as the other one left it. If the session is still its own, it goes on where it was. Only if it wanted to store something before that was clear, and was refused, it says so and loads itself again after at most a few seconds: with the same room open, your draft, and what was waiting to be sent, which is not sent twice. It does so at most twice within 30 seconds (`mr.load_again` in `sessionStorage` holds the times), and never where a reload would lose something: when something you wrote is not stored yet (such as a message you are editing), or wherever the browser would ask before you leave the page (files or a recording that are not sent yet, a message begun for a chat that is not there yet, a message or an upload on its way, a recovery key that is shown or being made, a room archive being made). It then stops with **Reload to continue**, says what has to be done again after that, and offers to copy the text. A recovery key you did not save is not shown again: the next start offers to make a new one, and so does Settings → Key backup. **Not covered:** a browser that stops a tab without telling it (`freeze`), as Safari and Firefox do. There the tab cannot shut its store beforehand, and only the locks and the 12-second bound above stand between two tabs. A page that the browser keeps for the back button starts nothing new in its store either; shown again, it always loads itself again, without asking whether to leave.
- **Full viewport, offline start, and safe updates.** While running, the top bar hides so the grid fills the viewport (the build version is in Help `F1` and Doctor). Offline, the app still opens and shows stored rooms (Matrix itself needs the network). When a new build is ready — including on a first visit or fresh Home Screen install — the status line offers **Reload**, waiting until nothing would be lost by it: outgoing sends and big uploads finish first, and with files that wait to be sent, or a message begun for a chat that is not there yet, a second **Reload** goes ahead without them (and if the page has stopped or crashed, the top bar's **Reload** can still activate a waiting update directly).
- **Crash notes and message-cache recovery.** If the browser app panics or hits a JavaScript/WebAssembly trap, it arms a write fence, stops the worker before releasing session locks (bounded to 3 seconds if Wasm cannot make progress), wipes any password field, pauses playing media, stops active microphone tracks, and records a sanitized local crash note (`mr.crash_note` in `localStorage` — version, build, sanitized location or trap kind, and UTC time only, never message text, IDs, or URLs; nothing is sent automatically) with **Copy note** and **Clear note**. A tab that had already stopped because another one took over records none, whatever still ends in it. On a session crash, the overlay also offers **Reload & reset message cache** (which remains available even after clearing the note); two runtime crashes (WebAssembly/stack traps or Rust panics) within 60 seconds trigger the same reset automatically on the next load. The reset deletes only the local message cache (`{store}::event_cache`) and reports the outcome on restart — keeping your login, device ID, encryption keys, and passphrase intact. The reset runs only while holding an exclusive lock confirming no other tab uses IndexedDB: if another matrix-rat tab still holds the database open, the browser lacks Web Locks, or checking times out, the reset is skipped cleanly with an honest notice and normal startup continues (and if an external connection still blocks the delete, opening the store is bounded to 5 seconds instead of hanging).

---

## Media, voice, video, and uploads

- **Pictures and downloads:** Inline pictures and the picture viewer draw real images into `<canvas>` overlays (with half-blocks as fallback). Use `"Download original"` in the viewer or message menu to download and decrypt files up to **250 MB** on desktop and **100 MB** on phones/tablets (decrypted in pieces that the browser holds; a file that does not match its check sum is not saved).
- **Voice and audio playback:** Tap `▶` (or select and press `x`) to play with waveform and clock; `Space` pauses, `←`/`→` seek 5 seconds, `X` (or clicking the speed on the audio bar, or **Settings → Playback speed**) switches between `1×`, `1.25×`, `1.5×`, and `2×`, and `x` stops. Playback continues with the screen locked, showing only `"Voice message"` / `"Audio"` by `"matrix-rat"` on the lock screen (never sender or room). Formats the browser cannot play are not downloaded (Safari before iOS 18.4 does not play Ogg/Opus; use `"Download original"` there).
- **Voice recording:** Off until you enable **Settings → Record voice messages** (`"not available"` where unsupported). Microphone permission is requested on your first recording. Start and stop with `Alt-M`, 🎤 in the composer, or `Rec` on a phone's key bar; recordings wait in the composer to preview (`Alt-L`), send (`Enter`), or discard. Stops automatically at 10 minutes (warning 30 seconds prior) or when the page is hidden, leaving whatever was recorded up to that point waiting in the composer.
- **Inline video player:** Tap a video (or `o` / **Play video**) to play it over the chat with native browser controls (`Close`, `Esc`, or tapping outside closes it; pauses when hidden). Subject to the download size limits above — a video that is too large or in a format the browser says it cannot play is not downloaded, and the player says so. QuickTime `.mov` plays wherever the browser plays MP4.
- **Files up to 100 MiB (streaming encrypted uploads):** Attach via picker, paste, or drag-and-drop — up to **100 MiB** per file on phones and desktops alike (or less if your server's limit is lower). Files over 20 MB — and extra files in a batch once cumulative in-memory attachments pass 20 MB — are never held whole in Wasm memory: they are read and encrypted in slices and uploaded one at a time in pick order (`sending` while queued → `encrypting…` → `uploading 45%`), while any in-memory files picked behind them wait their turn (`waiting`, also cancellable with `Del`) and text messages keep sending immediately. `Del` (or **Cancel upload**) cancels a queued, waiting, or in-flight upload and sends nothing (if an active upload had just finished uploading, it is sent all the same, and the app says so); failed uploads can be retried with the reply key (**Try sending again**) while the page stays open, whereas after a reload you attach the file again. Leaving the page while an upload runs triggers a browser confirmation. Videos you send get dimensions, duration, and a poster frame read locally within 3 seconds (a video the browser cannot read goes out as before, without them). Archiving a room downloads a Markdown file (up to 100 MB).

---

## Typing on a computer

- **Accents and input methods:** Dead keys (`´`, then `e`), the Compose key, input methods such as those for Chinese, Japanese or Korean, and the system's emoji window work wherever you type. For passwords and the recovery key, dead keys and the Compose key work and input methods stay off.
- **On a Mac:** Option with `E`, `U`, `I`, `N` or `` ` `` begins an accent while a text field has the focus. In the room list these stay shortcuts until you type into its filter, and a key you set yourself in `[keys]` always comes first. Everything they do is in the command palette, too.

---

## On phones

- **Native keyboard and selection:** Type with your phone's own keyboard (autocorrect, dictation, IME, tap-to-caret selection). The square `➤` Send button beside the message box sends without dismissing the keyboard.
- **Touch key bar:** Above the composer sits `☰ · Esc Tab Ctrl Alt · ↵ ← ↑ ↓ → · Paste` (plus `Rec` when **Record voice messages** is on):
  - `☰` opens the command palette, giving access to every action.
  - `↵` acts as Enter, so anything the arrow keys reach opens or toggles with the keyboard closed (and in the composer it inserts a newline by default, like the keyboard's Return).
  - `Ctrl` and `Alt` latch for the next key on a short tap, lock across keys on a long-press (≥ 450 ms, shown inverted and underlined), and release on a tap.
  - Password and recovery-key popups also offer a `"Paste text"` button.
- **Enter key behaviour:** **Settings → Enter on phones** (`new line` by default, or `send`) controls whether Return and `↵` insert a newline or send. In `send` mode, insert a line break with `Alt` + Return/`↵`, or **Line break** from `☰` / the composer menu. Hardware keyboards are unaffected.
- **Bars and gestures:** On a monitor, the bottom bar's left shows active status (mentions in other rooms, playing sound, recording, uploads, due reminders, Do not disturb, and connection when not synced) and its right shows `Ctrl-P`, `F1`, `F2`, and `F3`; clicking mentions, an upload, or a due reminder opens it, clicking the sound pauses or resumes it, and clicking the recording indicator (`● 0:12`) stops recording (on phones too). On phones the bottom bar shows only active indicators centred clear of screen corners, connection status lives in **Settings → Connection**, and the rooms bar reads `‹ Rooms`. Swipe inertia glides scrolls; two-finger pinch resizes the grid text (`10`–`24` px, synced with **Settings → Text size**) or zooms and pans inside the picture viewer, and a single-finger horizontal swipe at `1×` zoom steps to the older (swipe right) or newer (swipe left) picture (or, from Media and files, video).

---

## Encryption and notifications

- **Key backup and recovery:** Set up key backup and recovery directly in the browser (**Settings → Key backup**; `"Save as .txt"` downloads your recovery key). Room key export/import files are terminal-only — in the browser, unlock history with your recovery key or by verifying from another device.
- **Notifications and Web Push:** Open-tab notifications, app icon badges, and closed-tab Web Push (including iPhone/iPad 16.4+ Home Screen requirements and privacy details) are covered in [Notifications in matrix-rat](NOTIFICATIONS.md).

---

## Terminal-only features

These remain in the Linux terminal app: logging matrix-rat itself in with a QR code, HEVC video conversion, local transcripts, message translations and room summaries, editing in `$EDITOR`, cross-room search (`Ctrl-G`), opening files in external desktop viewers (`O`; the browser offers `"Download original"`), custom theme files on disk, room key export/import files, the agent commands (`serve`, `mcp`), and [`push-gateway`](PUSH-GATEWAY.md).

---

## Origin security and build verification

- **Origin security (CSP):** Because browsers scope storage per origin (`https://tergelius.de`), any script running on another page of that origin could read session tokens and encrypted stores. No other page on `tergelius.de` runs any script (enforced via `Content-Security-Policy`), and `/matrix-rat/app/` is served with strict HTTP security headers (same-origin scripts only, no inline code or styles, no framing).
- **Release archives and verification:** Each release is built from its git tag by [`.forgejo/workflows/release.yml`](../.forgejo/workflows/release.yml) (build steps hold no token and verify pinned build tools by SHA-256) and attached as `matrix-rat-web-<version>.tar.gz` alongside `matrix-rat-web-<version>.sha256` (`SHA256SUMS` covering every served file). The hosted site serves that exact archive pinned by hash in the [NUR](https://github.com/tylerstyle/nur-packages) — nothing deploys directly from CI.

---

See also: [Notifications in matrix-rat](NOTIFICATIONS.md) · [A push gateway for your server](PUSH-GATEWAY.md) · [README](../README.md)
