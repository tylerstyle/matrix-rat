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
  never the sender, the room or the file. What the browser says it cannot play is not
  downloaded: a message names the kind ("This browser can't play Ogg/Opus; use Download
  original", as on Safari before iOS 18.4). The page's Content Security Policy gains
  `media-src blob:`. Videos and recording stay terminal-only for now; in the browser the
  message menu has no "Play in system player" (opening a sound there only downloads it).
