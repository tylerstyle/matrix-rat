# matrix-rat 1.9.4

Fixes for what matters most: messages that were never sent, changes that took back other changes, and questions that
could be answered by accident.

## Before you upgrade

- **Your profile stays as it is.** Going back to 1.9.3 works. Where the store of an earlier session of your account was
  set aside, matrix-rat opens that store once, brings it to the form of matrix-sdk 0.21 if it is older, and notes beside
  it that it was read.
- **Restart `matrix-rat serve`** if you use agents or scripts.
- **You may find old drafts in your rooms and threads after the first start.** They are messages that were still waiting
  to be sent when an earlier session ended. Nothing is sent by itself.

## Better than before

- **One rule for every "Are you sure?"** A yes counts only for what you were asked about, only while the question can be
  read in full, and only while that step is still possible. When its row, its reason or its window goes, or shows
  something else, the question is gone, too. Where a window is too small for the question nothing is done, and the
  status line says so.
- **matrix-rat asks before it makes somebody an admin,** or gives any role as high as your own, and says so where you
  cannot take that back.
- **A key you hold down does its step once.** Only what moves, scrolls, seeks, turns a setting, or writes and deletes
  text goes on until you let go. (In the browser, and in terminals that tell a held key.)
- **The key that opened a window closes it again,** whatever you have bound it to. Hints and help name the key that is
  bound.
- **The list of roles opens at the level somebody has,** also when it is none of the usual ones.
- **Where you may not invite anybody,** matrix-rat says so before you fill in the form. Right after joining a room it
  says that the permissions have not arrived yet, and not that you lack them.
- **The archive of a room** says the same as the chat for a request to verify, a room made by an upgrade, and a change
  of membership or profile that was deleted.
- **The documentation is new.** The README is a short page with the highlights. How to install and use matrix-rat is in
  eleven pages in `docs/`, from the first login to every key and setting; the release's archive has them, too. What is
  for developers is in `docs/developers/`.
- **The settings keep the selected row in sight** when the window gets another size, for example when a phone's keyboard
  opens.

## Fixed

### Messages

- **What was still waiting to be sent when a session ended is not lost any more:** it comes back as a draft in its room
  or thread when you log in again with the same account. Before you log out, matrix-rat says how many messages are not
  sent yet, counted in all rooms, also at the login screen.
- **A device whose keys the server has lost mends itself.** That can happen when a session is ended from another device,
  or by a new password, and you log in again: others could then no longer encrypt for it, and new messages stayed
  unreadable. matrix-rat now looks once per start and sends the keys again. Messages from the time in between stay
  unreadable unless the key backup has their keys. If the server refuses the keys, or holds those of another device in
  their place, matrix-rat tells you that only logging out and in again helps, and what to have ready first.

### Rooms and people

- **A change of somebody's role, or of a room's permissions, changes that alone.** Two changes shortly after each other,
  or by two people, could take each other back. The app now reads the room's present state from the server first.
- **Ignoring somebody, marking a chat as a direct one, and accepting, declining or leaving a direct chat** keep
  everybody else on those lists. Right after a login the other entries could be lost.
- **Leaving a room, declining an invitation or taking back a request to join is about that room.** Older versions of a
  room you leave go along where both rooms say that one replaced the other and you are in both.
- **`Enter` in one field no longer answers something else.** With the list of roles or the ban form open in Room info, a
  click on **Rename…** opened the name's field, but `Enter` gave the role or carried out the ban.
- **User info** looks again whether somebody is still in the rooms you share, for a second at most, and leaves out those
  that the server says the person has left. Somebody who has left the room you opened it in is shown so at once.

### On a phone

- **Two quick taps on a key of the key bar** no longer answer a question that the first one asked.
- **The keyboard no longer corrects the name** of a room, a person or a device. It did that at the moment of `Enter`,
  so that another name was saved than the one you had seen.

### Logging in and out

- **Another account on the same app** starts with nothing of the one before: no sound, no open "Are you sure?", no
  registration for notifications that was still waiting. Its transcripts and translations are kept again (they could
  stay unsaved until the next start, also after **Keep transcripts** was switched off and on).
- **"Log out here?" on the login page** is taken back by whatever else you do there.

### Terminal

- **A program on the same Linux computer can no longer cut matrix-rat, or `serve`, off from the keyring and the
  notifications** with a message it does not know (`zbus`, RUSTSEC-2026-0724).
- **An `Enter` still held** from starting the app, from `fg`, from the editor or from `/upload` sends nothing.

## Good to know

- **Known:** with a clock that runs ahead, your own vote changed shortly before a poll ends can show the first answer
  until the next start.
- **Known:** when the server ends a session for good (for example because you signed it out from another device), a text
  you had begun to write and not sent does not come back after the next login if you had not opened its room or thread
  since matrix-rat was last started, nor, in the browser, if the page was loaded again before that login.
- **Known:** the first login with thousands of rooms is slow, in the browser about 105 seconds for 5,000 rooms on a fast
  computer. Later starts take about a second.
- **Tests:** @UNIT@ unit tests, @SERVER@ tests against a real homeserver, all of them on Continuwuity and on Tuwunel,
  @BROWSER@ checks in a headless Chromium, @FIREFOX@ in Firefox on Linux, 18 fuzz targets for 30 minutes each, and a
  round on an Android phone. New: @SCEN@ scenarios of the part that talks to the server, played in a real browser on
  both servers.

## For packagers and server operators

- `matrix-sdk` stays at `=0.21.0`. The minimum Rust version (1.99), the content security policy and the supported
  browsers are unchanged.
- `zbus` is 6.9.0; `zocket` is new with it. That is one package more in `Cargo.lock`.
- The first visit loads @SIZE@ MiB (5.17 MiB with 1.9.3), or about @GZ@ MiB (7.2 MiB) where the web server compresses
  the files itself.
- Small extra requests: one per start (`/keys/query` for the own device); when User info opens, the member event, the
  permissions, and the member events of shared rooms that were not looked at in the last five minutes (twelve at most,
  together with those asked before); and one read before each change of roles, permissions, ignored people or direct
  chats, also before a direct chat is accepted or forgotten. If the sync does not confirm a change to the ignored
  people, that list is read again, five times at most.
