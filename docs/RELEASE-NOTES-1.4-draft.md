# matrix-rat 1.4.0 (draft)

## New

- **Voice and audio messages play in the browser.** A tap on a voice or audio message's
  `▶`, or `x` on it, plays it in the page with the waveform and clock the terminal app
  shows; `Space` pauses, `←` `→` go 5 seconds back or on, `x` (or another sound, another
  room, logging out, deleting the message) stops it. It plays in the page's own `<audio>`
  element from a `Blob` of the decrypted bytes (no decoding of our own), which is readied
  inside the tap or key that starts it, so iPhones and Safari let it play once the bytes
  are there. It goes on while the screen is locked; the lock screen (Media Session) gets
  play, pause, seek and stop, and names only "Voice message" or "Audio" by "matrix-rat",
  never the sender, the room or the file. While it plays, the bottom bar shows it
  ("▶ voice 0:03 / 0:12", "‖ voice" when paused) in any room; a tap there pauses it or
  goes on (and stops one that is still loading). What the browser says it cannot play is not
  downloaded: a message names the kind ("This browser can't play Ogg/Opus; use Download
  original", as on Safari before iOS 18.4). The page's Content Security Policy gains
  `media-src blob:`. Videos and recording stay terminal-only for now; in the browser the
  message menu has no "Play in system player" (opening a sound there only downloads it).
- **A video sent from the browser carries a poster.** Before it goes out, the page reads the
  video's size and length and draws one frame of it (at most 800×600, as a JPEG) in a
  hidden `<video>` and `<canvas>`, so other apps show a preview of the right shape before
  anyone plays it. Where the browser has no frame ready (always on an iPhone, now and then
  in Chrome on Android), the hidden video plays without sound until one comes; a frame that
  is still black is never sent. It gets 3 seconds: a video the browser cannot read goes out
  as before, and one whose frame does not come in time (or whose playback the browser
  refuses, as iOS does in Low Power Mode) keeps its size and length. The video is read
  from the file the user picked (a `blob:` address that is let go at once); nothing new
  in the Content Security Policy.

## Fixed

- A picture or video still being sent no longer makes the app ask the homeserver for a
  small version of it: the send queue's own copy is shown, as the SDK does.
- Room info on phones: the `◂` and `▸` of Notifications are easier to hit (they reach
  across the gap and to the row's end).
