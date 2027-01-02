# matrix-rat 1.9.7

matrix-rat says more clearly what waits to be sent, what the server refused, and what went wrong, also on a small screen. In the
browser, paging back through a long chat no longer makes the page stand still.

## Before you upgrade

- **Your profile stays as it is,** and going back to 1.9.6 works.

## Better than before

- **You see what waits to be sent, and why.** Edits, deletions and reactions made without a connection have a mark in the chat, and the
  lower edge of the message box says how much waits and for what: `2 messages wait: no connection`.
- **One key leads to what was not sent.** If something that failed holds up the rest, the message box says so, and a click there or `Alt-X`
  takes you to it, also into a thread or out of one.
- **An edit, a vote or a reaction that the server refused** says so on the message, with the reason, also after a restart. With an edit you
  see the text you wanted until you try again or discard it.
- **Room info shows each part as soon as it is there.** A server that is slow with the list of members no longer holds up the rest.
- **After your session has ended,** the next login tells you once how many files, voice messages and changes were not sent. The question
  before you log out names your saved messages, too, and counts drafts to people you have no chat with yet.
- **A login is called "refused" only if the server said no.** If the server has a problem or too much to do, it says that, and the browser
  login is no longer said to be missing then.
- **If the server cannot be reached, the list of your sessions and the preview of a room say so in plain words,** where the words of a
  program stood until now.

## Fixed

### Encryption
- **When encryption is turned on in a room, matrix-rat asks the server again who is in it,** so that what you write goes to exactly the people
  who are there.

### Messages
- **A change that is lost on its way comes back into the message box.** If you deleted a message and that failed, an edit of it that was still
  waiting comes back, too.
- **After matrix-rat was ended by force,** a text no longer stands both in the chat and in the message box.
- **A message that waits can be edited from its menu,** as with the key. What matrix-rat tries again by itself still counts as waiting.

### Pictures and files
- **A picture is no longer called damaged because the server answered with nothing for a moment.** It comes from its next source, or can be
  asked for again. An empty file says that it is empty.
- **A picture with a long name says that it could not be loaded.** Until now a long name pushed these words off the line.

### Windows
- **An error stays in sight in a small window.** Where there is no other room it takes the place of the title or the last line.
- **"Turning on encryption cannot be undone" stands there whole,** also in a narrow window, and buttons are no longer cut.
- **Room info and user info keep saying why something could not be loaded,** and the rows stay where they are when you press one.
- **The question before you ban or remove somebody** keeps in sight who it is, also in a small window.
- **Pinned messages** stay in sight while matrix-rat connects again, and a room with more than 50 of them shows the newest ones.
- **The question before you remove a keyword for notifications** leaves the keyword in sight.

### The browser app and the phone
- **Paging back in a long chat no longer makes the page stand still.** On a phone with 1,600 messages loaded, it
  stood still for 1.2 seconds at each further page. Now that is less than a tenth of a second.
- **The cross of an attached file** can be touched anywhere on Android, also when the file has a short name.
- **An arrow in the key bar goes on for as long as you hold it.** Other keys count once.
- **A tap on the upper edge of a room or a message** takes that one, not the one above it.
- **"Space info" no longer opens with "Leave space" highlighted,** and without a connection it says why names and members are missing.
- **The picture viewer** shows the whole reason when a picture cannot be loaded, and touching the key bar no longer moves the picture.

## For packagers and server operators

- Room info asks a server that has no rules for how long messages are kept only once per session, not each time it opens.
- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the content security policy and the supported browsers are unchanged.
- The first visit loads 5.38 MiB (5.34 MiB with 1.9.6).

## For developers

- The tidying up inside is nearly done: no file of the program is longer than 2,000 lines any more, the heads of the
  folders that were divided say what is where, and the links in the comments are checked.

## Good to know
- **Known:** the first login with thousands of rooms still takes its time, in the browser about 75 seconds for 5,000 rooms on a
  fast computer. Later starts take about a second.
- **Known:** with a clock that runs ahead, your own vote changed shortly before a poll ends can show the first answer
  until the next start.
- **Known:** a draft may be there twice after the next login if matrix-rat could not be sure that it was saved as the
  session ended. An edit you had open and not sent does not come back.
- **Known:** a message that had failed before an outage may wait up to a minute from when it failed, unless you switch
  back to matrix-rat or try it again.
- **Known:** a vote that waits for the connection has no mark yet, and a poll that you edit before it was sent shows the old text until
  it goes out. What is sent is right.
- **Known:** on a narrow screen a few lines are still cut, such as the one that the server's list of threads could not be loaded.
- **Known:** (Continuwuity) if a session asks you to log in again, and you delete just that device from another one
  before you do, the server brings its old keys back and tells nobody. New messages then stay unreadable until you log
  out and in again.
- **Tests:** 7,021 unit tests, 172 tests against a real homeserver, all of them on Continuwuity and on
  Tuwunel, 691 checks in a headless Chromium, 227 in Firefox on Linux, 8 scenarios of the part that
  talks to the server in a real browser on both servers, 18 fuzz targets for 30 minutes each, and a round on an
  Android phone.
