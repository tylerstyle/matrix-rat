# The browser app on phones: pictures, keys, storage sizes

This page goes on from [WEB-PHASE-2.md](WEB-PHASE-2.md) with the reasons behind the phone version. It
began as the plan of 1.3.0 ("phase 3", hence the name of the file) and keeps what is still true.

## The screen of a phone

- **The page's own bar is hidden while the app runs.** The grid has the whole height, as in the
  terminal. Notes and the offer of an update stand in the app's status line, where they can be tapped
  and reached from the palette. The bar comes back only when the app has stopped, since then nothing
  else can be drawn.
- **Nothing hides or moves when the keyboard opens;** the screen only gets shorter. A layout that hid
  bars at that moment was built and dropped by the user: it twitched, for a few pixels.
- **The key bar** has keys three rows high with one empty row above and below, so that a finger hits
  them and a missed tap does nothing. `☰` is on the far left, away from Send, because a missed tap on
  Send opened the palette. On narrow or low screens keys and margins go in a fixed order
  (`engine/src/ui/keybar.rs`). The keys never shift when the focus changes: `Paste` keeps its place
  while it cannot be used.
- **"Paste text"** stands in every window with a password or a recovery key, since a phone's own menu for
  pasting does not reach the grid.

## Enter on phones

A phone's Return makes a line break, and only Send sends. A setting turns Return into Send. The key bar's
`↵` does the same as Return.

- It counts only in the message box, with a finger as the pointer and no hardware keyboard.
- The setting exists in the browser only: its row, its palette entry and its line in the help are absent
  in the terminal, and a value in a native configuration file is read and ignored.
- Keyboards that report Return only as a change of the text (`insertLineBreak`, `insertParagraph`) are
  treated the same.
- With the setting on, a line break stays reachable while the keyboard is up: Alt on the key bar and
  then Return, or "Line break" in the palette. A long press on the box is no way then, as it belongs to
  the phone's own text selection.

## Text size by pinching

A pinch over the chat changes the text size in steps and saves it, as in Termux; "Text size" in the
settings writes the same value. The browser's own zoom stays off there, so the page is never left zoomed
over the chat. In the picture viewer the browser's pinch works, so that a photo can be zoomed. The text
size is the zoom for people who need one, so its upper end is generous.

## Pictures

- **The pixels of a message's picture never go through wasm.** The memory of wasm never shrinks, so a
  large picture decoded there would raise the tab's memory for good. The worker hands the compressed
  bytes to the page, the browser decodes them at the size that is shown (`createImageBitmap`), and a
  canvas over the grid's cells draws from that.
- **The size is read from the file's header first,** by the `imagesize` crate, and a picture beyond the
  limits (`DecodeLimits` in `engine/src/images/limits.rs`) is refused before the browser decodes anything:
  `createImageBitmap` knows no limit of ours. A file whose size cannot be read is not given to it.
- **HEIC** is decoded by Safari only. Elsewhere such a picture stays a file to save.
- **A canvas never lies above a window.** A picture clears its cells, and at the end of each frame a
  picture whose cells were drawn over is dropped.
- **Bitmaps are closed** when they are evicted, when the room changes and on logout. Coloured blocks are
  the fallback while a picture decodes or where a canvas cannot be made.
- **Pictures of rooms and people** are `<img>` elements instead of canvases, since Safari on iOS showed
  the wrong ones after quick changes of rooms.
- **Image packs:** the SDK reads only the stable events. Our own loader (`engine/src/matrix/emotes.rs`)
  stays beside it, for the `im.ponies.*` packs that other clients still write, and for limits, of which
  the SDK has none.

## B4. The doctor: disk the caches take

- On SQLite the SDK tells the size of every store. On IndexedDB it tells only that of the media store. So
  the browser's doctor shows what there is and adds the browser's own estimate for the whole origin
  (`navigator.storage.estimate()`).
- The SDK's `media_metrics` walks the stored events of every room, in the browser on its only thread. So it
  runs only when the doctor is opened, with "measuring…" meanwhile, and an old answer is dropped.
- It shows totals and counts, nothing else.
- `matrix-rat doctor` on the command line opens no store, so these rows are in the app's doctor only.

## Input methods

- Safari sends the end of a composition before the Enter that confirmed it, without marking that Enter. So
  an Enter right after the end of a composition is not taken.
- Whether the text field is used follows the pointer that was used last, not only what the device says it
  has: an iPad with a trackpad and a laptop with a touchscreen are both.
- The cell under a tap is taken when the finger comes down, so a keyboard that rises under it cannot move
  the tap.

## Dropped

- **Blocking invitations** (`m.invite_permission_config`, MSC4380): dropped by the user. The SDK has the
  calls. Should it return: a server's support shows in its version (1.18 or later) or in the flag
  `org.matrix.msc4380.stable`, and matrix.org gave only the flag.
