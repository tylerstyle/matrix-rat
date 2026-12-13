# matrix-rat 1.6.2

One fix, from using 1.6.1 on an Android phone: when the encrypted link between a sender's
device and yours had broken, that sender's messages stayed marked "sender not confirmed",
and the sender never sent its key again. matrix-rat now repairs such a link itself.

## Before you upgrade

- **Nothing changes in your profile or your browser's data.** 1.6.2 reads and writes them
  as 1.6.1 did; going back to 1.6.1 works.
- **For packagers:** no new crate and no changed one; in `Cargo.lock` only the version of
  matrix-rat's own three crates changes. `matrix-sdk` is built with its
  `experimental-send-custom-to-device` feature as well, which only adds functions. `matrix-sdk`, `matrix-sdk-ui`, `matrix-sdk-base` and
  `matrix-sdk-indexeddb` stay pinned at `=0.20.0`.
- **The fix is in all three:** the terminal app, the browser app and `matrix-rat serve`.

## Fixed

- **A broken encrypted link to another device is repaired.** The keys that open a room's
  messages travel from the sender's device to yours over a one-to-one encrypted link. If
  one side loses or rolls back its part of that link, your device can't open the next key
  the sender sends: it drops it and reads the messages from your key backup instead, which
  is why they show "sender not confirmed". The sender believes the key arrived and never
  sends it again. The Matrix library matrix-rat uses (matrix-sdk 0.20.0) is meant to
  repair such a link, but its repair message never goes out, and it does nothing when the
  link is missing altogether (upstream issues #7488 and #3427). matrix-rat now takes that
  step itself: when a message sent straight to your device can't be opened, it sets up a
  new link to the sending device and sends an empty message over it. The sender sees the
  new link and sends its current key again with its next message, and the label goes from
  every message of that key. At most one repair per device an hour, and at most ten in
  ten minutes overall.

What the repair can't do:

- **Keys lost before 1.6.2** come back only if the sender sends your device another key,
  for any room, while it still uses the lost one: that new key failing is what starts the
  repair. Messages under a key the sender has already moved on from keep the label.
- **A link set up less than an hour before it broke** is left alone by the library on
  purpose; the next failed key after that hour repairs it.
- **One rarer kind of break**, where the library looks up the wrong account, needs a fix
  in the library itself.

The label stays as it was: it says that a message's key came from your backup, not from
the sender. The fix was tested by breaking the link on purpose, in headless Chromium
and in a server-backed test of the native app, against Tuwunel 2.1 and Continuwuity. What broke the link
on the phone is not known, and the fix has not been tried there yet.
