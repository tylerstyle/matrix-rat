# matrix-rat 1.9.5

Sending, from the ground up: what you write goes out in the order you wrote it, waits where it should, and comes back
to you when it cannot go.

## Before you upgrade

- **Your profile stays as it is.** Going back to 1.9.4 works, but 1.9.4 does not bring back the drafts of a session
  that has ended. (In the terminal app they are there again with 1.9.5. In the browser they are gone once 1.9.4 has
  run.) It also leaves alone the files that 1.9.5 may keep beside `pending-drafts.json`: it neither reads them nor
  deletes them when you log out.
- **Restart `matrix-rat serve`** if you use agents or scripts. Retry keys (below) need 1.9.5 for `matrix-rat mcp` and
  for `serve`.

## Better than before

- **What you send in a room goes out in the order you sent it,** whatever it is: a text behind a picture waits until
  the picture is read. Other rooms do not wait for it. If something takes longer than a second, the lower edge of the
  message box says what is waited for.
- **What does not go out comes back.** A file that cannot be read any further, an answer or a change whose message the
  server does not give, a change that was refused: matrix-rat tells you, and it is in the message box again. Where it
  cannot know whether something went, it says so.
- **New devices can read your first message after an outage.** After an outage, a pause or a sleep matrix-rat asks who
  is in the room, and with which devices, before the first message goes out. Once the connection is back that takes
  four seconds at most.
- **When you return to matrix-rat, or wake your computer, every message that failed is tried again at once.** When the
  connection comes back by itself, everything that failed during the outage is.
- **Drafts survive the end of a session.** If it ends without a logout of yours, because you signed it out from
  another device, say, your drafts are back in their rooms and threads after the next login with the same account. The
  question before a logout counts them.
- **Agents and scripts can send again without sending twice.** With a retry key the room gets the message once,
  however often it is tried. See `docs/AUTOMATION.md`, "Sending again, but only once".

## Fixed

### Sending

- **Forwarding a message or ending a poll once more,** within ten minutes after matrix-rat could not tell whether it
  went, has it there only once.
- **What was refused only because your session had run out** goes out by itself after you have logged in again.
- **In a room you are not in any more** nothing is sent, and a reaction, a deletion or another try is answered in
  words. If somebody removed you, or you left it in another app, what still waited there goes out once you are back
  in.
- **What waits in a room is shown in the order you wrote it,** also after a restart or a reload of the page. Until now
  a text could stand above the photo it was waiting for.
- **A deletion, an edit or a reaction that waits behind something that failed** says so. Until now a message looked
  deleted while the others could still read it. And a reaction that was refused says why.
- **Drafts that the terminal app had to write to a file** because it could not reach its store are kept when another
  account uses the same profile. Until now they were written over.

### Rooms and people

- **A chat that the other person has not accepted yet** has that person's name in the room list, and the picture, not
  "2 people". A group without a name has the names of its people.
- **Roles and permissions in a room you have just joined** count right away, also while the connection is still
  catching up.
- **Marking a chat as a direct one** goes by who is in it on the server.
- **The question before you leave a room** says when older versions of it go along.
- **Declining an invitation and taking back a request to join** are called that everywhere, and no longer "left".
- **"Suggested" in Space info** changes once the server has confirmed it, and no longer while you are offline.

### The browser app in two tabs

- **A tab that gives its place to another** no longer asks the server for what it would have to store: whether a room
  is encrypted, and who is in it. It asks again when it has its place back.

### Lists and help

- **Code in a message gets its colours on a slow phone, too.** If the first block in a language took too long to
  colour, it stayed plain; after three such blocks, all new ones did.
- **A click goes to what you see.** If something new came in at the very moment you clicked, the message or the room
  beside it could be taken.
- **Letters that are keys in the room list** can be typed into its filter.
- **The browser's emoji window** leaves out an emoji with a skin tone that your fonts can only draw as two pictures.
- **What the app found here** begins with **Encryption** when the server no longer has this device's keys. There and
  in `matrix-rat doctor` the keys are named as you have bound them.

## Good to know

- **Known:** with a clock that runs ahead, your own vote changed shortly before a poll ends can show the first answer
  until the next start.
- **Known:** the first login with thousands of rooms is slow, in the browser about 105 seconds for 5,000 rooms on a
  fast computer. Later starts take about a second.
- **Known:** a draft may be there twice after the next login if matrix-rat could not be sure that it was saved as the
  session ended. An edit you had open and not sent does not come back.
- **Known:** a message that had failed before an outage may wait up to a minute from when it failed, unless you switch
  back to matrix-rat or try it again.
- **Known:** (Continuwuity) if a session asks you to log in again, and you delete just that device from another one
  before you do, the server brings its old keys back and tells nobody. New messages then stay unreadable until you log
  out and in again.
- **Tests:** 6,208 unit tests, 189 tests against a real homeserver, all of them on Continuwuity and on
  Tuwunel, 664 checks in a headless Chromium, 215 in Firefox on Linux, 8 scenarios of the part that
  talks to the server in a real browser on both servers, 18 fuzz targets for 30 minutes each, and a round on an
  Android phone.

## For packagers and server operators

- `matrix-sdk` stays at `=0.21.0`, and no dependency has changed. The minimum Rust version (1.99), the content
  security policy and the supported browsers are unchanged.
- The first visit loads 5.30 MiB (5.21 MiB with 1.9.4).
- Small extra requests: after an outage, `/keys/query` for the people of encrypted rooms where something waits, and
  `/members` where the list of such a room is missing or out of date; a room's `m.room.create` when its permissions
  are needed before the sync has brought it; `/members` before a chat is marked as a direct one.
