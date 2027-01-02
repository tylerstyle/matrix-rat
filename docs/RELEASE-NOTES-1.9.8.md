# matrix-rat 1.9.8

What you write is safer: drafts are saved while you type, and survive a page or a session that ends at the wrong moment.
On a phone the keyboard and the message box do what you expect, also after you turned it.

## Before you upgrade

- **Your profile stays as it is,** and going back to 1.9.7 works.

## Better than before

- **Your draft is saved every few seconds while you type,** no longer only when you pause.
- **On a phone, `Edit`, `Reply` and `Reply in thread` open the keyboard with the same tap.** It stays open when you take
  away a file, a reply or a change with its cross. Opening a room still opens no keyboard.
- **A vote that waits to be sent has a mark,** and a poll that you changed before it was sent is shown as you changed
  it.

## Fixed

### Drafts
- **In the browser a draft survives** a reload, a closed tab or the way back in the history also when they come right
  after the last letter.
- **When a session ends at a bad moment,** a text you have just written is no longer lost, and one you had sent, deleted
  or replaced does not come back. That holds for the terminal, too, if it is ended right after its start or its disk
  answers slowly.
- **A saved draft stays** if the store had refused a change to it and the connection then had to be started anew.

### Messages
- **A message, file or deletion that the server refused right after another one** is shown as not sent, with the reason,
  and can be tried again or discarded. Until now it could stay "sending" for good.

### Without a connection, or with a server in trouble
- **matrix-rat says what is the matter** where it gave no reason or a wrong one: when you add or remove a keyword,
  change a room's notifications, open the list of threads, report something, preview a room, let it catch messages
  while you are logged out, set up the recovery or change something in a room whose permissions have not arrived.
- **The list of your sessions and the state of the key backup,** looked at without a connection, are right as soon as
  the connection is back. Until now that took up to 30 seconds.
- **A login by the browser says "refused" only if the login service refused.** Otherwise it says that the service has a
  problem, asks you to wait or gave an answer that could not be read.
- **With a server that answers every sync with an error,** forwarding a message and ending a poll are tried, and you see
  the server's own reason. Until now matrix-rat said that it was not connected. The preview of a room keeps its advice
  on how to join, too.
- **If nobody can say whether a keyword counts as a mention,** matrix-rat says just that, and no longer that it does
  not.
- **An entry of the palette that is grey says why** when you choose it, and the palette keeps the message it was opened
  for.

### Windows
- **After a change of the time zone** the times and day lines in your chats are in the new one, without a restart or a
  reload. In a terminal that takes up to five minutes. A window that is open keeps the times it was opened with.
- **In a quiet room** the times at which others have read say "Yesterday" from midnight on.
- **A file that was being saved** as the connection to the server had to be started anew is named as not saved.
- **When you remove a keyword,** the button stays where it is as it asks again.
- **When you take another answer out of a new poll,** the field you were in keeps the focus.
- **If you click "I've saved it" under a new recovery key too early,** a later Enter does not close the window.
- **If you give a key to one place only,** the line says what it no longer does there.

### The browser app and the phone
- **An iPhone that you turn with its keyboard open** keeps the message box above the keyboard, and Enter goes on
  starting a new line.
- **With a real keyboard connected after you used the phone's own,** Enter sends again.
- **A tap or a long press means what your finger came down on,** also if the chat moves at that moment: the message, a
  link, a picture, a button. If a call comes in while your finger is on another button, or takes the place of one from
  another room, you do not turn it down by mistake.
- **A tap no longer votes for what has only just come under your finger.** If the chat moves just before you tap, and
  an answer of a poll or a reaction comes to that place, matrix-rat says that the chat has changed, and you tap again.
  Until now that could take your vote back.
- **A finger that stops a running list does nothing else.** Until now the same tap also opened a picture or gave a vote,
  whatever had come to lie under it.
- **The phone's Back closes the keyboard first,** and a window only with the next press. What you typed into the window
  stays until then.
- **A finger held in the narrow strip just above the phone's keyboard** no longer closes the keyboard.
- **An open message menu stays with its message** when the chat is loaded anew behind it.
- **In a low window with fields,** such as `New room` on a phone on its side, a swipe brings the other fields and the
  buttons into sight, and what you type is always in sight.
- **A tap that comes too late for a list that has just changed** leaves the phone's keyboard open.
- **A message about a failure that does not fit on a phone** keeps the reason and shortens the rest.
- **With a real keyboard on a tablet** the message box keeps the keys when you open a room.

## For packagers and server operators

- zbus 6.12.0, for RUSTSEC-2026-0752. matrix-rat offers no service on D-Bus and was not affected.
- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the content security policy and the supported
  browsers are unchanged.
- The first visit loads 5.40 MiB (5.38 MiB with 1.9.7).

## For developers

- Hundreds of thousands of random orders of events go through the drafts; those that ever failed are replayed in every
  test run.
- Comments no longer point to numbers of old reviews, and a check keeps it so.

## Good to know
- **Known:** the first login with thousands of rooms still takes its time, in the browser about 75 seconds for 5,000
  rooms on a fast computer. Later starts take about a second.
- **Known:** with a clock that runs ahead, your own vote changed shortly before a poll ends can show the first answer
  until the next start.
- **Known:** in rare cases a draft is there twice after the next login, if matrix-rat could not be sure what was saved
  as the session ended. It leaves both, so that nothing is lost. An edit you had open and not sent does not come back.
- **Known:** (browser) if you go back to 1.9.7 right after a page of 1.9.8 was closed while you typed, sent or deleted a
  draft, and then to 1.9.8 again, what was so in that moment can take the place of what 1.9.7 saved in the same chat.
- **Known:** a message that had failed before an outage may wait up to a minute from when it failed, unless you switch
  back to matrix-rat or try it again.
- **Known:** (Android) for about a second after a quick swipe the browser takes the next tap for itself. If the keyboard
  does not come as you tap the message box, tap once more.
- **Known:** nothing shows yet that a low window has more below. A swipe, the mouse wheel or Tab brings it into sight.
- **Known:** (Continuwuity) if a session asks you to log in again, and you delete just that device from another one
  before you do, the server brings its old keys back and tells nobody. New messages then stay unreadable until you log
  out and in again.
- **Tests:** 7,311 unit tests, 173 tests against a real homeserver, all of them on Continuwuity and on
  Tuwunel, 755 checks in a headless Chromium, 229 in Firefox on Linux, 8 scenarios of the part that
  talks to the server in a real browser on both servers, 18 fuzz targets for 30 minutes each, and a round on an
  Android phone.
