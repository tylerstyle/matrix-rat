# matrix-rat 1.6.1

Three changes for the browser app, from using 1.6.0 on an iPhone and an iPad: room pictures
stay right after a room is opened and left quickly, the keyboard's bar and the space it
took go away with the keyboard, and files from 20 MB take the new upload path, which
needs far less memory.

## Before you upgrade

- **Nothing changes in your profile or your browser's data.** 1.6.1 reads and writes them
  as 1.6.0 did; going back to 1.6.0 works.
- **For packagers:** no new crate and no changed one; `matrix-sdk`, `matrix-sdk-ui`,
  `matrix-sdk-base` and `matrix-sdk-indexeddb` stay pinned at `=0.20.0`.
- **The terminal app** is the same as in 1.6.0 apart from its version.

## Tried on a real iPhone

The 1.6.0 notes said that two things had not been tried on a phone yet. Both have now,
in the app added to the iPhone's Home Screen, against a server that runs
`matrix-rat push-gateway` and takes uploads of 100 MiB:

- **Notifications when the app is closed** arrive, with the room's name and the sender.
- **A 79 MB video** sent from the iPhone went out whole; it downloads and plays on a
  computer and plays in the chat on an iPad.

## Changed

- **Files over 20 MB go the new way** (it was 50 MB). Since 1.6.0 a big file is read,
  encrypted and uploaded in slices, and takes about 2 MB of the app's memory whatever its
  size. The old way, through the Matrix library's send queue, holds some five times the
  file at once: a 50 MB file took the app's memory to 273 MB in our browser check, and
  iPhone Safari can close a page well before 1 GB. What a file of 20 to 50 MB gives up:
  if its upload fails, **Try sending again** works while the page stays open; after a
  reload you attach it again. Text you write while it uploads goes out at once.

## Fixed

- **Room pictures no longer show other rooms' pictures.** In Safari on iOS, opening a room
  and going straight back could leave pictures in the room list belonging to other rooms,
  one of them torn across, until the app was closed and opened again. Each picture was
  drawn onto a canvas of its own, and Safari seems to mix up canvases that are made again
  in quick succession. Room and people pictures are now ordinary images, made once per
  picture and kept, so nothing is redrawn when you come back to the list. Leaving a room
  also lets go of the pictures in its messages in a safer order.
- **The keyboard's bar goes with the keyboard.** On iOS the bar above the keyboard
  (`^ v ✓`) could stay on screen with no keyboard, and after the keyboard closed, an empty
  band of its height could stay at the bottom until the next change of screen. The app no
  longer moves the cursor in the text field while the field is not in use, which could
  bring the bar back, and it checks the screen's size again after the field lets go and
  a few times a second, so a missed change is caught.

Neither could be made to happen on demand, and neither happens outside Safari on iOS. Both
fixes were checked in a desktop browser made to behave as iOS does at that point; they
were not tried on an iPhone or iPad before this release.
