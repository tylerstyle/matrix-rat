# matrix-rat 1.5.0

Videos play in the browser, and the browser records voice messages once you turn that on.
An iPhone's video gets through to bridged rooms: a `.mov` goes as an MP4, and the terminal
app converts an HEVC video to H.264 with ffmpeg. **Media and files** lists a room's
pictures, videos and files, in both apps. And a few things from use: room pictures stay
while the message menu is open, a person's shared rooms fill in on a fresh login, and a
message you have read no longer notifies a second time.

## Before you upgrade

- **The terminal app: nothing changes in your profile.** 1.5.0 reads and writes the profile
  as 1.4.3 did (`matrix-sdk` is still 0.20.0, so its stores are not migrated); going back
  to 1.4.3 with the same profile works. One folder is new: `videos` in the profile's data
  folder (`~/.local/share/matrix-rat/<profile>/videos`), made owner-only the first time a
  video is converted (see **New**). It holds a converted copy only until it is sent; what a
  killed run left there is removed at the next start. 1.4.3 leaves the folder alone. The
  terminal app has no new setting; the browser's new one (`record_voice`) is read and
  ignored by the terminal app. One new action, `gallery` (**Media and files of this
  room**), has no default key; a key you give it under `[keys]` is skipped by 1.4.3 with a
  warning.
- **ffmpeg is optional.** To convert HEVC videos, the terminal app looks for `ffmpeg` on
  `PATH` when such a video is attached. It needs ffmpeg 4.4 or later (for `-fpsmax`, see
  **New**) with the `libx264` encoder, and for HDR videos also the `zscale` and `tonemap`
  filters. Without it an HEVC video goes unconverted (a `.mov` still as an MP4); with an
  older ffmpeg converting fails at once and the original goes as it is, with the notice that
  says so. `matrix-rat doctor` says what it found, under **Converting HEVC videos** (it asks
  for the encoder and the filters, not for the version).
- **The browser app: nothing to do.** The page offers the update in its status line as
  always. Recording voice messages stays off, and the page never asks for the microphone,
  until you turn on **Settings → Record voice messages**. The site's headers do not change:
  a video plays from a `blob:` address, which the page's policy allows since 1.4
  (`media-src blob:`).
- **For packagers:** no new crate name; `matrix-sdk`, `matrix-sdk-ui` and `matrix-sdk-base`
  stay pinned at `=0.20.0`. `matrix-rat-engine` uses `jiff` itself now (it was in
  `Cargo.lock` already, through `matrix-sdk-ui`) in place of `chrono`, which stays in the
  tree only through `oauth2`. The browser build names `matrix-sdk-indexeddb` (`=0.20.0`)
  directly now, for its own media store in front of the library's (it was in `Cargo.lock`
  already, through `matrix-sdk`). The terminal app reads the system's time zone (`TZ`,
  `/etc/localtime`) and the system's time zone database, as before; none is bundled. ffmpeg
  is needed neither to build nor to run. The browser build turns on more `web-sys` features
  (`MediaRecorder`, `MediaStream`, `AudioContext`, `AnalyserNode` and their kin). The lock
  file was refreshed within its declared ranges (see **Dependencies**).

## New

- **Videos play in the browser.** A tap or a click on a video, or `o` on it, plays it in the
  page: one `<video>` over the chat with the browser's own controls (play, seek, sound, full
  screen). **Close**, `Esc` or a click beside it closes it; on a phone the key bar stays
  free below it. The video is downloaded and decrypted in the page and played from a `blob:`
  address; it is readied inside the tap or key that opens it, as voice messages are, so
  iPhones let it play with sound (tried on an iPhone). "Loading video…" shows until the
  first frame, and where the browser will not start it by itself, "Tap Play to start the
  video." It pauses when the page is hidden (another tab, a locked phone) and stays open at
  its end, to be played again. **Download original** (or `s`) saves it; while it plays, from
  the copy the page holds, without a second download. Closing it while it loads stops the
  download. The lock screen names only "Video" by "matrix-rat", never the sender, the room
  or the file.
  - **How large:** up to 100 MB on a phone or tablet (a touch screen) and 250 MB on a
    computer, as the whole video sits in the page's memory. A larger one is not downloaded:
    "holiday.mp4 is 312 MB, too large for the browser (limit 250 MB). Open it in the
    terminal app or another Matrix client instead.", without **Download original**, which
    could not work either (see **Changed**).
  - **What plays:** a kind the browser says it cannot play is not downloaded ("This browser
    cannot play AVI videos. Use Download original to save it."). A QuickTime video
    (`.mov`) plays where the browser plays MP4, a Matroska one where it plays WebM. A video
    the browser fails on after all (a codec it lacks, sound without a picture) says "This
    browser cannot play this video. Use Download original to save it." instead of showing
    a black box.
  - **One at a time:** a video stops a voice or audio message that plays, and a recording.
    It closes when its message is deleted or edited into something that is not a video,
    and when you leave its room.
- **Voice messages recorded in the browser, behind a setting**, off by default. **Settings →
  Record voice messages** turns it on; it says "not available" where the browser cannot
  record (it needs `MediaRecorder` with WebM/Opus; on an iPhone, iOS 18.4 or later; tried on
  an iPhone). Then the message box has 🎤 as in the terminal app, the phone's key bar a `Rec`
  key left of `Paste`, and `Alt-M` or **Record a voice message** in the command palette
  starts a recording. A tap starts it and a tap on ■ (or `Alt-M`) ends it; nothing is held
  down. The microphone is asked for at the first recording. While it records, the message
  box shows the time and the level ("● 0:12 ▃ · Alt-M stops · Esc discards") and the bottom
  bar "● 0:12", which stops it when tapped or clicked. The doctor says what the browser can
  do, under **Videos** and **Voice recording**. It stops by itself at 10 minutes: 30 seconds
  before, a notice says "30 seconds left before recording stops" and the message box counts
  the seconds down. However it ends, nothing is sent by itself: the recording waits in the
  message box with its waveform, to be listened to (its `▶`, or `Alt-L`), sent with `Enter`,
  or thrown away ("10-minute limit reached: recording stopped — listen, send, or discard
  it"). It is recorded without the processing meant for calls (echo cancellation, noise
  suppression, automatic gain: on an iPhone that narrows the sound to a phone call's), so
  background noise is not filtered out, at 64 kbit/s. It goes out as Ogg/Opus, rewritten
  from the browser's WebM without re-encoding, with its length and waveform; ten minutes
  come to about 4.8 MB.
  - **When it stops:** the browser keeps recording while another window has focus, and
    stops when the page is hidden (a tab switch, a locked phone, and in Chrome on Windows
    and macOS a window covered completely, by Chrome's own rule, which we have not tried);
    what was recorded until then waits to be sent. Opening another room or thread
    ends it too, and it waits in the chat it was begun in.
  - **Never together with a video or a sound:** starting a recording closes the video and
    stops the sound; a sound asked for during a recording says "Stop the recording before
    playing a sound"; opening a video ends the recording (which is kept).
  - **The microphone:** a refusal says how to allow it ("Microphone access was denied: allow
    microphone permission for this site in your browser settings, then try again"). On an
    iPhone the app on the home screen asks again at the first recording after each launch,
    as WebKit does (tried: only when you start a recording, not when the app opens).
- **Media and files** (both apps): a room's pictures, videos and files, newest first, each
  with its kind, name, size, sender and date; on a phone's 41 columns the name gives way
  first. It opens from **Media and files** in the room info (`F4`), in a room's menu (a
  right click, or a long press on a phone; also with no chat open), and as **Media and
  files of this room** in the command palette (`Ctrl-P`; the action `gallery` has no
  default key). The list shows at once what the app holds of the room and grows while it
  looks further back through the room's history. It stops after about 5,000 messages, and
  its last row, **Look further back (40 so far)**, goes on (`Enter` or a click), until
  "That is all, back to the room's start". Deleted messages drop out, an edited one shows
  its new file, and voice messages and stickers are left out.
  - `Enter` on a picture or a video opens the viewer, which steps through the room's
    pictures and videos in the list's order with `←` `→` or a click on its sides (`‹`
    `›`), and says so at either end ("This is the oldest picture or video"). `Enter` or
    **▶ Play** plays a video: in the browser in its player over the chat, which closes back
    to the viewer; in the terminal in the desktop's player, as `o` does. A video without a
    still picture says "no still picture; play it to see it".
  - `Enter` on a file opens it (the browser downloads it). `s` saves any entry, and
    **Download original** in the viewer the picture's or video's original. `Esc` goes back
    to the list, and closes it.
- **An iPhone's video gets through to bridged rooms** (both apps). The mautrix bridges
  refuse a video sent as QuickTime (`video/quicktime`; the Signal bridge takes only MP4, Ogg
  and WebM), and an iPhone's `.mov` is QuickTime. A QuickTime file whose contents an MP4
  holds (H.264, HEVC, AV1 or MPEG-4 video; AAC, AC-3, E-AC-3, Opus or FLAC sound, or none)
  now goes out as an MP4: only the type named at the file's start is rewritten, in place,
  nothing is re-encoded, and `IMG_0042.MOV` goes as `IMG_0042.mp4`. ProRes, or a camera's
  PCM sound, stays QuickTime, untouched. A `.qt` file counts as a `.mov`, and one picked in
  the browser gets its poster frame too. Tried on two clips of an iPhone 16 Pro (HEVC Main
  10, 4K HDR (HLG) at 60 and at 120 frames a second, stereo AAC, a 4-channel spatial sound
  track and six Apple metadata tracks): relabelled, both decode in ffmpeg without an error,
  and MP4Box reads every track (Apple's own sound and metadata boxes it names unknown,
  without an error). Sent from the terminal app (and so converted to H.264, see below), two
  real iPhone clips, one of them 4K at 120 frames a second, arrived in a Signal-bridged room
  and played.
- **An HEVC video is converted to H.264 in the terminal app.** An iPhone set to "High
  Efficiency" films HEVC (H.265), which Signal Desktop does not play everywhere. A video
  attached in the terminal app (dropped, pasted, `/upload`) is looked at in the
  background; if it is HEVC and an ffmpeg 4.4 or later with `libx264` is on `PATH`, it is
  converted to an H.264 MP4 without asking, while its chip shows how far it got:
  `📎 IMG_0042.MOV  converting ▕████░░░░░░▏ 42%`. One video is converted at a time (ffmpeg
  takes every core); the others say "waiting to convert". Meanwhile `Enter` sends nothing
  in that chat and keeps your text and files ("IMG_0042.MOV is still being converted
  (42%)"). Once done, the chip is the converted `IMG_0042.mp4` with its size.
  - **What it keeps:** what the file says of itself, the place it was filmed included
    (photos and videos go as you attached them; nothing is stripped). The frames are turned
    upright as the file says, and at most 60 a second come out: a 4K video at 120 (as an
    iPhone 16 Pro films) would otherwise become H.264 that many phones cannot decode; one at
    30 or 60 is unchanged. An HDR video (an iPhone's "HDR video" is HLG) is tone-mapped to
    ordinary colours where ffmpeg has `zscale` and `tonemap`, else converted plainly (its
    colours then come out pale, and the doctor says so). AAC sound is copied, other sound
    made AAC; only the first sound track is kept (an iPhone 16 adds its spatial sound as a
    second one). Tried on an iPhone 16 Pro clip: 37 MB of 4K HDR HEVC came out as 8 MB of 4K
    H.264 in ordinary colours, the place kept.
  - **When it does not work out:** ✕ on the chip, logging out or quitting stops ffmpeg and
    removes its file. When converting fails (as with an ffmpeg older than 4.4), or ffmpeg
    gets no further for two minutes, the original goes as it is ("Could not convert
    IMG_0042.MOV; it goes as it is"); so it does when the converted copy would be larger
    than the server takes ("IMG_0042.mp4 would be larger than the server takes; IMG_0042.MOV
    goes as it is"). ffmpeg is stopped at that limit, or at 100 MB while the server's is not
    known yet.
- **A video sent from the terminal app carries its size and length**, read from the file
  (turned upright as the file says), so other apps show it in the right shape before it is
  played. The browser read them already.

## Changed

- **Voice messages sound fuller in the terminal app too:** Opus at 64 kbit/s instead of 24,
  as in the browser; its five minutes at most come to about 2.4 MB instead of 0.9 MB.
- **Browser downloads up to 250 MB on a computer.** **Download original** and `s` take up
  to 250 MB on a computer, as much as a video plays, and 100 MB on a touch screen as
  before; archiving a room stays at 100 MB. A download is now checked
  while it comes, so a file that states no size stops as soon as it passes the limit, and
  an encrypted file is decrypted in slices, between which the page goes on (closing a
  video stops its download half-way).
- **Sending from the browser: 64 MB per file on a phone or tablet**, 100 MB on a computer
  as before (the terminal app is unchanged). A larger file is refused before it
  is read, with its size and what to do ("holiday.mp4 is 80 MB, too large to send from a
  phone or tablet (limit 64 MB). Send it from a computer instead."); when the server takes
  less, its limit is the one named. Why: even after the fix below, the page holds about
  five times a file while it sends it, and a phone's browser allows a page only so much.
- **Room pictures stay while the message menu is open** (the browser; seen on the iPad). A
  long press or a right click on a message took every picture away (rooms', people's and
  the chat's, leaving the letter tiles) until the menu closed. The menu dims nothing and
  covers a small box, so now only the pictures under it go, as with the completion popup.
  Popups that dim the chat keep the old rule, and so does the terminal app (a picture drawn
  there under something drawn later never arrives).
- **Dates and times come from `jiff`** instead of `chrono`, which is declared unmaintained
  (RUSTSEC-2026-0543). Nothing shown or stored changes: the same formats, the same today
  and yesterday, and reminders and saved messages of 1.4 read back as they were. The
  terminal app reads the system's time zone, and a change of it shows within 5 minutes.
  The browser asks its own clock for the offset of each moment, so no time zone database
  is shipped in the page (it grows by about 25 kB instead of 269 kB).
- **For contributors.** `scripts/check.sh` runs `cargo deny` with CI's flags right after
  formatting, so an advisory is caught before a release; it needs the network for the
  advisory database. The server tests run against Tuwunel 2.1 too
  (`scripts/dev-homeserver.sh tuwunel-2.1`, from nixos-26.11), and
  `scripts/dev-homeserver-clean.sh` registers the two test users on a new server and
  makes the shared Test Lounge that two tests wait for.

## Fixed

- **No second notification for a message you have read.** When the sync started over
  (as it does after a failure, or when a tab takes the session over), a message you had
  read, if under 2 minutes old, could notify again, and its room's 5-second pause between
  notifications then swallowed the next new message. A message at or before your own read
  receipt never notifies now (judged by its place in the room, not by clocks: bridged
  messages keep the phone's send time), and opening a room ends its pause. In both apps;
  found by the headless check.
- **A person's shared rooms on a fresh login.** Right after a login the app knows few
  rooms' members, so a person's info (**Shared rooms (2, maybe more)**) asked the same
  first rooms again each time it opened. It now remembers for 5 minutes which rooms it
  checked, so each look gets further, and asks a room whose size it does not know yet only
  about that person, not for all its members; a join, a leave or a gap in the sync makes
  it ask again. A person's name and picture missing there, and your own name in a room's
  info, now come from the room's member list. And a space you share with someone is no
  longer listed among their shared rooms.
- **A reminder for a time the clocks skip** (02:30 on the night they go forward) was set an
  hour early in the browser and came at 01:30. It is refused now, as in the terminal app:
  "That time does not exist on that day (the clocks change)". `/goto` to a day whose
  midnight is skipped goes to that day's first hour, not to the day before. (1.4 had both,
  through `chrono`.)
- **An `.m4v` video goes as a video.** Apple's name for an MP4 was missing from the table of
  endings, so the terminal app sent an `.m4v` as a file, not a video. It goes as `video/mp4`
  now, with its size and length (and an HEVC one is converted, see **New**); so does one
  picked in a browser that names no type for it.
- **Marking a room as read clears its mentions too.** "Mark as read" and "Mark all rooms as
  read" cleared the unread count but not the mentions, so the status line's `@` went on
  counting them until the server's next room list. In both apps.
- **`Ctrl-C` while you edit a message** gives up the edit, as `Esc` does, and keeps the
  files that wait with the draft put aside for it; it threw them away with the edit. A
  second `Ctrl-C` clears the draft, files and all.
- **Opening a room from "Forwarded to …" while a thread is open.** A click on that notice
  did not leave the thread properly: the room it was in kept the thread's messages as its
  own and got the thread's draft as the room's. The thread is now left as when you open any
  other room.
- **The recovery key asked for again right after it was entered.** The Matrix library works
  the recovery state out with requests to the server and keeps what the last one to end
  found; one begun before the recovery (the recovery signs this device, which starts one)
  could end after it and put back "incomplete", and the app asked for the key it had just
  been given. Recovery now counts as set up once every cross-signing key is here and the key
  backup is in use, as the library itself defines it. Found by the server tests.
- **Sending a video in the browser could make an iPhone reload the page** (a 50 MB video
  from the home-screen app; 37 MB went through). The library's encrypted browser store wrote
  a file waiting to be sent at about 21 times its size in the page's memory, which a page
  never gives back. Now a file over 1 MiB waiting to be sent is held once, as it is, and
  never written to the browser's storage; what is stored there stays encrypted. Sending a 50
  MB video took about 1.26 GB of the browser's memory at its peak and takes about 0.72 GB
  now (measured in headless Chromium), and the upload starts about a second after `Enter`.
  Two things follow: a file that was still waiting when the page reloaded cannot be sent any
  more; its message says so ("the file was lost when the page reloaded. Discard this
  message, then attach the file again.") and offers no retry. And nothing downloaded over 1
  MiB (a full-size picture, a file) is kept in the browser's storage any more, so it is
  downloaded again after a reload. A large file 1.4.3 left waiting there (over 16 MiB as
  stored) is removed unread at the start.

## Good to know (the browser)

- **What only the terminal app does**: search across all rooms (`Ctrl-G`), converting HEVC
  videos, local transcripts, translations and catch-up summaries, writing in `$EDITOR`,
  opening a picture or file in the system's viewer (`O`; the browser downloads the
  original), theme files of your own, exporting and importing room keys to a file, and
  `serve` and `mcp`. In the browser an HEVC video goes as it is (a `.mov` as an MP4): Safari
  on an iPhone hands the page the original HEVC video, also one picked from Photos, and
  converting it is the terminal app's. Some installations of Signal Desktop do not play
  HEVC.
- **Not yet**: notifications while the page is closed (push) and calls, planned for 1.6.
- **Size**: the first visit loads about 7.24 MiB compressed (6.93 MiB for the 17.84 MiB
  WebAssembly module; 18.36 MiB uncompressed across 16 published files); later visits
  start from the browser's cache.
- **Testing**: 2,503 unit tests (`matrix-rat`, `matrix-rat-engine`, `matrix-rat-web`, plus 3
  unit and 6 doc-tests in vendored `ratzilla`), 86 tests against a real homeserver (the
  whole server suite passing in one run on Continuwuity 26.11, in one on Tuwunel 2.0 and in
  one on Tuwunel 2.1), 37 browser-tool tests and 27 tests of the release workflow, and 346
  headless Chromium checks (0 CSP violations, 0 console errors), plus live testing on an
  iPhone (videos, voice messages, the 64 MB limit) and in a Signal-bridged room. New among
  them: a fake ffmpeg (progress, waiting in line, stops, failures, the limit) and, where
  ffmpeg has `libx265` and `libx264`, real conversions of a turned SDR, an HLG and a 120 fps
  HEVC clip (60 come out); iPhone-shaped QuickTime files, cut and garbled at every byte; a
  real Firefox recording for the WebM to Ogg rewrite; the gallery's walk through edits,
  deletions and locked messages; and headless checks that play a real H.264 `.mov` and a
  gallery video in the page's player and record with a fake microphone.

## Dependencies

- No new crate name in `Cargo.lock`. `jiff` is a direct dependency of `matrix-rat-engine`
  now (it was in the tree through `matrix-sdk-ui`), with the system time zone on the
  terminal and its `js` feature in the browser; `chrono` stays in the tree only through
  `oauth2` (through `matrix-sdk`), and `deny.toml`'s note on it says so.
  `matrix-sdk-indexeddb` is a direct dependency of the browser build now, pinned at
  `=0.20.0` as the rest of the SDK (it was in the tree through `matrix-sdk`).
- The lock file was refreshed within the declared ranges, 29 crates: 27 move to a newer
  version, among them rustls 0.23.48, http 1.6.0, zbus 6.6.0, comrak 1.3.0, jiff 1.1.0
  and nix 0.32.0 (through mac_address 1.2.2), and `windows-sys` and `windows-link` 0.101
  come in beside their older versions (Windows only, never built). `gloo-timers` 0.3
  drops out (0.4 stays). `serde_json` stays at 1.0.157.
- `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base` and `matrix-sdk-indexeddb` are pinned at
  `=0.20.0`.
