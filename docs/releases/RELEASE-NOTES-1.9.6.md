# matrix-rat 1.9.6

You can take back files that are still on their way, and matrix-rat tells you what would be lost before you leave. Under the hood, the
code has been divided into small parts by subject, so that others can find their way in it.

## Before you upgrade

- **Your profile stays as it is,** and going back to 1.9.5 works.

## Better than before

- **Every file you send can be taken back while it is on its way.** What takes longer than a second stands in the chat as
  "sending", then "uploading", and `Del` takes it back, also while the file is read or a picture is made ready.
- **Before you leave a room or log out, matrix-rat says what would be lost:** messages, voice messages and files that have not been sent,
  and drafts.
- **The terminal app asks before it quits with a pasted picture that has not been sent.**
- **"Previous space", "Transcribe again" and "Translate again"** are in the command palette, also without a key of your own.
- **A click on the time of a running recording stops it,** now in a terminal that is wider than 80 columns, too.
- **The first login in the browser is faster if you are in very many rooms.** In our measurements it took
  10 to 40 percent less time with 1,000 rooms, and about half to two thirds less with 10,000. The terminal app takes as long as before.

## Fixed

### Rooms and invitations
- **Accept an invitation the moment it comes,** and you can still read the encrypted messages from before you came, where the room
  shares them. matrix-rat waits up to two seconds until it has read who invited you: only that person can hand over the keys. Until now
  such messages could stay locked for good.
- **Join a lively room, and you are told only of what is written from then on.** On some servers (Continuwuity) and a busy computer,
  notifications could also come for messages from before you joined.
- **New messages are counted after a short outage, too,** while you read further up.
- **The mark "(pinned)" beside a message** comes and goes at once when somebody pins or unpins it. Until now it did so only with the
  next change in the room.

### Lists and windows
- **A click in a window whose list has just changed** goes to the entry you saw there, or matrix-rat asks you to try again.
- **After the connection had to start again, open windows ask once more by themselves:** details of a message, the gallery, the preview of
  a room, emoji and stickers, a search in all messages. Until now they waited for good.
- **The windows for the archive and for the summary say that `Esc` closes them,** at every step.
- **On a phone, a room in "Space info" has its buttons in a row beneath it.** Until now there were none.
- **The status line in a small terminal** says a reminder in short words before anything else gives way.
- **Room pictures and custom emoji** that could not be shown at once come by themselves later.
- **Setting up encryption on a phone or in a low terminal** shows at once why it did not go on: that the password was not accepted, say.
  Until now the reason could be out of sight, on a phone with the keyboard open for instance.

### On a phone
- **The room you touch is the one that opens,** also while the room list moves because others are writing. Until now, a finger that rested a
  moment could open the room that had just moved to its place. In the same way, "Send" and the key bar only act if your finger came
  down on them.
- **A quick double tap on a key of the key bar** no longer hits what the window that has just opened shows there. In the settings, that
  could switch something off without a word.
- **Lines that were cut off just where they say what to do** say it in fewer words now: in the gallery, the preview of a room, the find
  bar and the picture viewer.
- **A space after a word** no longer keeps the room filter and the filter of a room's members from finding anything. Phone keyboards add
  one after every word that they offer.
- **"Paste" in the key bar** says "No text in the clipboard" when there is only a picture. Until now it called the clipboard empty.

### Text fields
- **Pasting into a list of roles or into a room's addresses you may not change** does nothing any more.
- **Pasting nothing leaves an error message where it is.**

### When something goes wrong
- **If a task inside matrix-rat fails, you hear of it:** pinning a message, a link preview, notifications in the browser. A
  recovery key that was made is shown even if a step after it fails.
- **In the browser nothing waits for good for a server that has stopped answering:** setting up or using a recovery key, jumping to a
  message, marking all rooms as read, loading the pinned messages. After a while matrix-rat says so.
- **Agents and scripts get an answer at once** when their request fails inside `serve`, not after two minutes.
- **After Ctrl-Z in a terminal** a picture from the clipboard and the converting of a video go on where they were.

### The browser app
- **A picture that waited more than two minutes behind a large download or video comes by itself** once there is room again. Until now it
  said "waiting for another download" until you opened it.
- **Two tabs:** a tab that gives its place to another one, or that the browser freezes, now also gives up its questions about devices, about
  who somebody is, and about the messages around a place in a chat. It asks again once it has its place back.
- **The name of the last video is gone from the page** once its window is closed. A notification that waited while a login ended is not
  shown any more.

## For packagers and server operators

- `zbus` is 6.10.0 (RUSTSEC-2026-0740). A program running on the same computer under your account could cut matrix-rat off from
  notifications, the password store and the light or dark setting of the desktop, or fill its memory. This concerns the terminal app only.
- One request less for a new room: matrix-rat asks for its members only if the sync did not already say that you are in it.
- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the content security policy and the supported browsers are
  unchanged.
- The first visit loads 5.34 MiB (5.30 MiB with 1.9.5).

## Good to know
- **Known:** the first login with thousands of rooms still takes its time, in the browser about 75 seconds for 5,000 rooms on a
  fast computer (105 with 1.9.5). Later starts take about a second.
- **Known:** with a clock that runs ahead, your own vote changed shortly before a poll ends can show the first answer
  until the next start.
- **Known:** a draft may be there twice after the next login if matrix-rat could not be sure that it was saved as the
  session ended. An edit you had open and not sent does not come back.
- **Known:** a message that had failed before an outage may wait up to a minute from when it failed, unless you switch
  back to matrix-rat or try it again.
- **Known:** (Continuwuity) if a session asks you to log in again, and you delete just that device from another one
  before you do, the server brings its old keys back and tells nobody. New messages then stay unreadable until you log
  out and in again.
- **Known:** on a phone, a key of the key bar that you hold longer than half a second does nothing, apart from `Ctrl` and `Alt`: tap it.
  The cross of an attached file with a short name is hard to hit: touch its upper edge.
- **Tests:** 6,713 unit tests, 170 tests against a real homeserver, all of them on Continuwuity and on
  Tuwunel, 671 checks in a headless Chromium, 215 in Firefox on Linux, 8 scenarios of the part that
  talks to the server in a real browser on both servers, 18 fuzz targets for 30 minutes each, and a round on an
  Android phone.
