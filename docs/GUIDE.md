# Using matrix-rat

What you can do with matrix-rat from day to day, and how. For the keys alone, see [KEYS.md](KEYS.md).

- [The screen](#the-screen)
- [Logging in](#logging-in)
- [Rooms and spaces](#rooms-and-spaces)
- [Writing](#writing)
- [Messages](#messages)
- [Pictures and files](#pictures-and-files)
- [Voice messages](#voice-messages)
- [Search](#search)
- [Saved messages and reminders](#saved-messages-and-reminders)
- [Polls](#polls)
- [Archive a room](#archive-a-room)
- [Catch up](#catch-up)
- [People](#people)
- [Running a room](#running-a-room)

## The screen

Rooms are on the left, the conversation is next to them, and the message box is below it. Open a room and
type: `Enter` sends. `↑` takes you into the messages, where one letter does one thing: `r` reacts, `t`
opens the thread. The bottom line shows the keys for where you are.

Whatever you want to do, there are three ways:

- **a key**: `F1` shows them all;
- **the mouse**: click it, or right-click a message or a room for its menu;
- **the command palette**: `Ctrl-P`, then type what you want. What cannot be done now is grey, and says why when
  you choose it.

<img src="screenshots/palette.svg" alt="The command palette, filtered by typing" width="720">

**In a narrow window** (below 60 columns) one pane fills it: the room list, or the chat. `Ctrl-B` hides
the room list in a window of any size.

**The rooms bar** is the line above the chat while the room list is out of sight: `☰ Rooms R ³ D ¹²`
(`‹ Rooms` in the browser). A click on **Rooms** brings the list back. The letters are rooms with new
notifications, the newest first, and the small numbers say how many. Click one, or press `Alt-N`. **Rooms
bar** in the settings turns the line off.

<div align="center">
<img src="screenshots/narrow-rooms.svg" alt="A narrow window showing only the room list, with unread counts" width="400">
<img src="screenshots/narrow-chat.svg" alt="The same window after opening a room: the chat fills it, and the rooms bar above it shows the other rooms with new messages" width="400">
</div>

## Logging in

You need a Matrix account that exists already.

1. **Start `matrix-rat`**, or open the browser app. Enter your homeserver, for example `matrix.org`.
   Then log in with your password, or choose **Log in with browser** if your server uses single sign-on,
   as matrix.org does.
2. **Unlock your old messages.** If you use encryption elsewhere, matrix-rat asks for your recovery key
   (or passphrase). It also marks this device as verified. No key at hand? Click
   `⚠ unverified device — verify` in the bottom line and compare emoji with another of your devices.
   Press "They match" on the other device first.
3. **Pick a room** with the mouse or `Ctrl-K`, and write.

If your account has no key backup yet, matrix-rat offers to set one up. Take the offer: without it, old
encrypted messages are lost with your last device. [ENCRYPTION.md](ENCRYPTION.md) explains all of this.

### With a QR code

If another device of yours is logged in and verified, you need neither password nor recovery key. This
works in the terminal app, and only if your server offers it. If not, matrix-rat says so.

1. Have the other device ready: a code lasts a few minutes at most. Enter your homeserver and choose
   **Log in with a QR code**.
2. Scan the code with the other device. In Element X that is "Link new device" in the settings.
3. The other device shows two digits. Type them into matrix-rat.
4. Approve the login on the other device. If it asks for a code, or shows one to compare, matrix-rat
   shows it as well.

You are then logged in, verified, and have your keys. `Esc` stops at any step. While your keys are being
fetched, it asks first.

**Let only a device of your own scan the code.** Whoever scans it logs this app in to *their* account.

### Good to know when logging in

- **A server address that begins with `http://` is not safe.** Others on the network can read your
  password, your login, and who you write to and when. Encrypted messages stay unreadable. The login
  screen warns you. Without `http://` typed, matrix-rat goes over `https://` only.
  A session that you began on `http://` stays on it. The browser app does not take such addresses.
- **If your session expires**, log in again with the same account. For another account, choose
  **Log out** first, or [use a second profile](SETTINGS.md#several-accounts). **Log out** drops
  [what has not been sent](#when-a-message-does-not-go-out).
- **If a login cannot be completed**, matrix-rat logs it out again, so that no stray device stays on
  your account. If that fails, too, it says so. Sign the device out in your list of sessions then.

## Rooms and spaces

### Finding your way

`Ctrl-K` and a few letters find any room. `Alt-N` goes to the next room with something new, `Alt-P` back
to the one before. `Alt-O` shows only unread rooms, `Alt-D` only people.
The same key again shows all, and so does `Esc` in the room list.

Right-click a room to make it a favourite or move it to low priority, to mark it as read or unread, or to
choose what notifies you: all messages, mentions only, or nothing. Your other clients see a room that you
mark as unread. **Mark all rooms as read** is in `Ctrl-P`. More on notifications is in
[NOTIFICATIONS.md](NOTIFICATIONS.md).

A line marked `new` stands above the first unread message. If a lot has happened, the chat opens there.
`Alt-U` jumps back to it.

`Esc` closes the chat when there is nothing else to step back from. With no room open, nothing counts as
read, and new messages in that room notify you again. What you had begun to write waits there.

### Joining, starting, creating

`Ctrl-N` offers four things:

- **Join a room.** Search the public rooms of your server or another one by name. Or paste an address
  (`#room:server`) or a link. You see a preview before you join or ask to join. If your own
  server finds nothing, matrix.org's list is searched as well.
- **Start a direct chat.** Search a person by name, or type the full ID (`@name:server`). While the
  server makes the chat, you can begin to write. The text goes into the message box, for you to send.
  Until the chat opens, it is stored nowhere.
- **Create a room.**
- **Create a space.**

**An invitation** has **Accept** and **Decline**. **A room you asked to join** has **Withdraw**. Decline
and Withdraw ask before they do it.

### Spaces

A space is a group of rooms. `Alt-S`, or a click on the line above the room list, narrows the list to one
space after the other.

Right-click that line for **Space info**: name, members, settings, and the rooms in it. There, `Enter`
opens a room, or shows a preview if you are not in it. If you may change the space, `Space` marks a room
as suggested, `Del` twice takes it out, and **Add a room…** puts one in. The room you pick has buttons for
all of this, on a phone in a row beneath it. The menu of a room has **Add to a space…** as well.

### Rooms that moved

A room that was replaced says `This room continues in …`. **Go to new room** joins the new one, and
nothing else does. The old room then leaves the list. **Go to old room**, in the first line of the new one,
brings it back, with the drafts you have there. If you leave the new room, you leave the old one with it.

### Calls

matrix-rat makes no calls itself. A room with a running call shows `● call`, and `V` opens it in your
browser. When a call rings, you can decline it here.

### Bridged chats

A chat that comes over a bridge says so in its title, for example `via Signal`. A `⚠` next to a sender's
name means that somebody other than the bridge sent the message on their behalf. Look closer with `i`.

## Writing

### Formatting

Write Markdown: `**bold**`, `*italic*`, `` `code` ``, `||spoiler||`, `> quote`, lists, tables and links.
The message box shows it as you typed it. The sent message shows the result.

While you type, these open a list to pick from with `Tab` or `Enter`:

| Type | For |
|---|---|
| `@` | people, and `@room` for everybody |
| `:` | emoji, also your custom ones |
| `#` | rooms |
| `/` | commands |

### Commands for writing

| Command | Does |
|---|---|
| `/me waves` | says what you do: `* you waves` |
| `/notice text` | sends a muted message, as bots do |
| `/spoiler text` | hides the text until its message is selected |
| `/plain text` | sends without formatting |
| `/html text` | sends HTML |
| `/code [language] text` | sends a code block |
| `/rainbow text` | in all colours |
| `/shrug`, `/tableflip`, `/lenny` | puts the face in front of your text |
| `/poll [question]` | [starts a poll](#polls) |
| `/sticker [words]` | sends a sticker |
| `/upload path`, `/file path` | attaches a file |

To send a text that starts with a slash, begin it with two: `//`. The commands for rooms and people are
[further down](#commands-for-rooms-and-people).

### Code

For one line, `/code bash ls -la /tmp` needs no backticks at all. The language can be left out. For more
lines, put three backticks before and after, with the language behind the first three:

````
```rust
fn main() {
    println!("hi");
}
```
````

`Shift-Enter` makes a line break. Pasted code keeps its own.

When you read, a block keeps its indentation and is never wrapped. It is coloured if its language was
named and is one of the 75 or so that matrix-rat knows. Click `copy` in its first line, or press `C`, and
you get exactly the code.

### Writing in your editor

`Alt-V` opens `$VISUAL`, or else `$EDITOR`, with what you have typed. Save and close it, and the text is
back in the message box, not sent yet.

- The editor has to stay open until you are done. For VS Code that means `code --wait`.
- People you picked with `@` become plain text. Pick them again if you want to mention them.
- A text of more than 1 MiB is not taken over. matrix-rat keeps the file and tells you where. Delete it
  when you no longer need it.

### Drafts

What you have not sent stays with its room or thread, also after a restart. A reply comes back as its text
alone, without what it answered. `Ctrl-C` clears the box.

Your text is saved as soon as you stop typing for a second, and about every 5 seconds while you type on. So if
matrix-rat crashes, the battery runs out or a phone throws the page away, you lose the last seconds at most.

If your session ends without a logout of yours, because you signed it out from another device, say, your drafts
are back in their rooms and threads after the next login with the same account. As many as 500 of them come
back; if there are more, or one is far too long for a message, matrix-rat tells you how many texts are not
there. It does this for sessions that end while version 1.9.5 or a later one runs. A draft that an older version
left in a thread is found once you have opened that thread.

Drafts are kept in the encrypted store. **There are two exceptions.** In the browser, what you typed right
before you closed or reloaded the page may wait outside of it, as plain text in the browser's storage, until the
next start has put it in. That is 500 drafts and 1 MiB at most, and the one you were writing goes before all others.

And if the terminal app ends while it cannot reach that store, because the connection had stopped or the disk was
full, it writes them to `pending-drafts.json` in the profile's data folder. That is **plain text**, readable by your
user only. The next start with the same account puts the drafts back and removes the file. The file holds one
account. If another one has to write it, the drafts of the first are kept beside it until that account is back.

It also holds no more than 500 drafts and 16 MiB. The longest ones beyond that are not put back: they are in
`pending-drafts.json.kept` beside it, and matrix-rat tells you so at the next start. Copy out what you need and
delete that file.

**Log out** deletes all of these files, also those of another account that was in this profile before, and what
waits in the browser's storage.

If the screen changes by itself while you type, because your session ended, say, the rest of what you type
goes nowhere until you pause for two seconds or click. That way it does not end up in the wrong place.

### When a message does not go out

What you send in a room goes out in the order you sent it, whatever it is: a text behind a picture waits until
the picture is read. Other rooms do not wait for it. If something takes longer than a second before it goes out,
the lower edge of the message box says so, and why: `2 messages wait: reading holiday.jpg`. A file is shown in the
chat by then, with `◌ sending` behind it.

It does not wait forever. A file that cannot be read any further for 15 seconds, or takes more than 30 seconds to
be made ready after that, is given back to you. So is an answer or a change if the message it is about does not
come from the server within 10 seconds. What is behind them goes on.

A change of a message that could not be sent comes back into the message box as a change, once the box is empty and
the message is on the screen. Until then only the running matrix-rat has it: it is gone when you close it, when
your session ends, when you leave the room, or when the message is deleted. If you deleted the message yourself and
that fails, the change comes back. There is room for 20 changes that are on their way or wait for you. One more
stays in the message box.

If the connection stops while something is being sent, matrix-rat may not know whether it went, and says so: look
in the chat before you send it again. You get a text back, and files if none of them went. If some did, attach the
others again. A sticker, a poll or a vote does not come back. A big file in the browser stays in the chat with a
`✕`, and you can try it again.

| Behind the message | Means |
|---|---|
| `◌ sending`, `◌ waiting` | It is on its way, or waits: for the connection, or for one before it |
| `◌ encrypting…`, `◌ uploading…` | A file on its way, with the percentage where it is known |
| `✕ not sent: … · trying again` | The network or the server had trouble. It goes out by itself |
| `✕ not sent: …` | It failed, for the reason that stands there. You decide |

While something waits, the lower edge of the message box says why, too: `2 messages wait: no connection`. If it says
that something was not sent, a click on these words or `Alt-X` leads there, also into a thread of the room or out
of one. It says so before you write anything there, as that would wait as well.

If you are offline, messages wait and go out once you are back, even after a restart.

You can still change a message or a poll that has not gone out: with `e`, or with **Edit** in its menu. It goes out
as if you had written it that way. One with a `✕` is sent again with the new text. A file cannot be changed. (The
chat goes on showing a poll as it was until the server has it.)

After an outage, a pause or a sleep the first message in an encrypted room waits a moment more, four seconds at
most: matrix-rat asks who is in the room, and with which devices, so that new ones can read it, too. If messages
could go out but nothing new comes in, they wait ten seconds, once for each outage.

When you return to matrix-rat, everything that failed for now is tried again at once. If the connection comes back
by itself, a message that had failed before the outage may wait for up to a minute from when it failed. `Enter` on it
tries at once.

In a room you are not in any more nothing is sent, and matrix-rat says so when you try again, react or delete
something there. If you were removed, or left the room in another app, what still waited goes out once you are in it
again; what has a `✕` by then stays until you press `Enter` or `Del` on it.

When you leave a room in matrix-rat, what waited there is gone, and so are your drafts there. The same goes for
the older versions of the room that you leave with it. The question before it says what you lose, in the same
way as the one before you log out. If the window is too small to show that, matrix-rat asks you to enlarge it
and does not leave.

On a `✕`, press `Enter` to try again or `Del` to throw it away. `Del` puts the text of a message back into
the message box, but not a file, a sticker, a poll or an edit. A message whose edit was not sent shows you the
new text, or the new poll, until then: `Enter` sends it, `Del` brings the old one back. **Until you have dealt
with it, what you send after it in that room waits.**

`Del` on a file that is still on its way cancels it, also while matrix-rat reads it or prepares a picture. In the
moment in which it is handed over for sending you are told to press it again.

An edit, a deletion, a reaction or a vote can fail in the same way, also on somebody else's message. While an edit,
a deletion or a reaction waits, for the connection or behind something with a `✕`, it says so (`◌ deletion
waiting`): you see it already, the others do not. The `✕` may be in another conversation of the room, a thread, say:
they share one line.

If your session ends for good while messages wait, because you signed it out from another device, say, they
are not sent. After the next login with the same account, each text is a draft in its room or thread again.
Files, reactions, edits and the like cannot come back, nor more text than fits into a draft. matrix-rat
tells you how many there were. If the session had only expired and you log in again, everything goes out as
usual. (On a Tuwunel server up to version 2.1.1, a session you signed out counts as expired, too.)
In both cases, what matrix-rat had not handed over yet is lost: files and voice messages in a message box or still
being read or uploaded, a voice message you were recording, and changes to messages that you were still writing or
that had not gone out yet. After the login matrix-rat tells you once how many there were.

**Logging out drops what has not been sent**, in every room, and your drafts with it. The question before it
says how many messages wait and how many drafts there are, also in rooms you have not opened since the start,
and how many files and voice messages are still in a message box. If matrix-rat cannot tell, it says that some
messages may wait.

Others see that you are typing only while you really type. Typing notices and read receipts can be turned
off in the [settings](SETTINGS.md).

## Messages

Press `↑` in the message box to select a message, then a key. Or right-click it, or press `m`, for the
menu.

### Answer, edit, delete

- **Reply** with `Enter`. `p` on a reply goes to the message it answers.
- **Edit** your own message with `e`. It then says `(edited)`. The earlier versions do not go away: `i`
  shows them, to you and to others.
- **Delete** your own message with `Del`, at once and without a question. **Delete with a reason…** in the
  menu lets you say why, for all to read: `Message deleted: sent to the wrong room`.
- **Copy** the text with `c`. Copying goes through the terminal, which has to allow it.

### Reactions, emoji and stickers

`r` offers seven quick reactions: press `1` to `7`, or `+` for all emoji. `Alt-E` opens the same picker for
your message. Which seven, and the skin tone, are in the [settings](SETTINGS.md).

**Custom emoji and stickers** come from image packs: yours, the room's, and those of other rooms that you
switch on with **all rooms** in the picker (`Tab`). Packs are made in another client, such as Cinny or
FluffyChat. In a terminal without kitty graphics you see their names instead, like `:party_rat:`.

A message of one to five emoji and nothing else is drawn big, in the browser and in kitty 0.40 or later.
**Big emoji** in the settings turns that off.

### Threads

`t` on a message opens its thread, or starts one. `Esc` leaves it. `T` lists all threads of the room,
newest first. Type to filter, or press `Tab` to see only those you took part in.

### Links

`o` opens the link in a message.

**Link previews** show the title and a few words of the page under a message. They are off, for a reason:
**your homeserver fetches the page, so it learns which links you are shown.** The site learns the server's
address, not yours. If you turn them on in the settings, you have two choices:

- **unencrypted rooms**: links in encrypted rooms are never given to the server.
- **all rooms**: they are.

### Forward, pin, details

- **Forward…** in the menu sends a copy to another room, without the thread or the message it answered.
  Into a room that is not encrypted, the copy goes unencrypted.
  It goes out at once and needs a connection: nothing waits for later. If matrix-rat says that it does not
  know whether the copy went, forward the message once more within ten minutes: it is there only once.
- **Pin** is in the menu, too, if the room lets you. `P` lists what is pinned.
- **Details** (`i`) show who wrote it and when, whether it was encrypted, who has read it, who reacted, and
  the earlier versions of an edited message. `v` there shows the raw event.
- **Report…** tells the administrators of your homeserver about a message.

### Signs in the chat

| Sign | Means |
|---|---|
| `·` before a message | same person as above |
| `· notice` | written by a bot or a bridge |
| `(edited)` | changed later; `i` shows how |
| `(saved)` | on your [list of saved messages](#saved-messages-and-reminders) |
| `⚠` by a name | sent on their behalf by somebody else; `i` says more |
| "Unable to decrypt" | the key is missing: `d` tries again. See [ENCRYPTION.md](ENCRYPTION.md) |

A table that is too wide for the window is shown as `Header: value` lines, and a very long one is cut. It
says so at its end.

## Pictures and files

### Sending

- **Drop a file** on the window, or press `Alt-A` and type its path. `Tab` completes it.
- **Paste a picture** from the clipboard with `Alt-I`. That needs `wl-clipboard` on Wayland or `xclip` on
  X11. In the browser, paste as usual.

The files wait above the message box. Add a caption if you like, then press `Enter`. The `✕` on a file, or
`Backspace` in an empty box, takes it off again.

A picture that you pasted and have not sent goes when you quit the terminal app, because its only file is there. So
matrix-rat asks once before you quit, and names whatever else would be lost. A file that you attached stays where it
was, but you have to attach it again.

You can go on writing at once: what you send next goes out after the files, in the
[order you sent it](#when-a-message-does-not-go-out).

A file that takes longer than a second stands in the chat with `◌ sending`, then `◌ uploading…`. `Del` on it
[takes it back](#when-a-message-does-not-go-out).

A file can be as large as your server allows, and up to 100 MiB in the browser. If you close the
browser page during a large upload, you have to attach the file again. The caption is kept, and the next start
tells you.

**A photo can hold the place where it was taken.** matrix-rat sends it as it is, unless you turn on **Remove
picture metadata**. Videos and other files keep theirs in any case. See
[Picture metadata](SETTINGS.md#picture-metadata).

### Sending a video

Some bridges refuse the `.mov` files of an iPhone. matrix-rat sends them as `.mp4` where it can, without
changing the picture. The terminal app also converts HEVC videos, which not every device plays, to H.264.
That needs `ffmpeg` with `libx264`, and `Enter` sends nothing in that chat until it is done. Click `✕` to
stop it. If a video cannot be converted, it goes as it is.

### Looking

`o`, `v` or a click opens a picture. `←` and `→` go to older and newer ones, `s` saves, `Esc` goes back.

**Media and files** in a room's menu or in `Ctrl-P` lists all pictures, videos and files of the room, newest
first. `Enter` on the last row looks further back.

Elsewhere in the chat:

- `s` saves a file to your download folder.
- `O` opens it in your desktop's program.
- A video opens in your system's player with `o`. In the browser it plays in the page.
- A shared place opens in your map program with `o`.

Real pictures need a terminal with kitty graphics, or the browser. Others show coloured blocks.

### Pictures that move

GIFs and moving stickers play in the browser, in kitty, and in Ghostty 1.4 or later. They stop when you look
elsewhere. One that is too large stays still, with a `GIF` badge. Over SSH, a large one can take a minute to
start. With **Animated pictures** in the settings, they play only on a click, or never.

## Voice messages

### Listening

`x`, or a click on `▶`, plays a voice or audio message, and stops it again. It goes on while you scroll and
read. It stops when you open another room.

| Player | Can also |
|---|---|
| `mpv`, or the browser | pause (`Space`), jump 5 seconds (`←`, `→`), change the speed while playing (`X`) |
| `ffplay` | change the speed, from the next play on |
| `pw-play`, `paplay`, `aplay` | nothing more |

The terminal app needs one of these programs, and takes the first it finds in this order. Files over 100 MB
are not played in the app: save them with `s`, or open them in your system's player with `o`.

### Recording

`Alt-M`, or a click on 🎤 in the message box, starts, and the same again stops. You can also hold the 🎤 down
while you speak. A click on the running time at the bottom of the screen stops, too, in the terminal if that is wider
than 80 columns.

**Nothing is sent by itself.** The recording waits above the message box. `Alt-L` plays it to you, `Enter`
sends it, `✕` throws it away. `Esc` while you record throws it away, too.

- If you open another room or your editor, the recording ends and waits in the chat where you began.
- Quitting or logging out loses it, and so does leaving the room. matrix-rat warns you once before you quit, and
  names it in the question before the other two.
- The longest is 5 minutes in the terminal and 10 in the browser. Then it stops and waits.
- The terminal app records with a program that you have. [INSTALL.md](INSTALL.md#programs-it-can-use) names
  those it knows. The browser needs **Record voice messages** switched on in the settings.

**Over SSH** neither playing nor recording is offered, because speakers and microphone would be those of the
other machine. Save a message with `s` instead. A recorder that you name in the
[settings](SETTINGS.md#programs-for-sound) is used all the same.

### As text

`W` turns a voice message into text and `L` translates a message, once you have set up a program for it. Only
you see the result. See [Transcripts and translations](SETTINGS.md#transcripts-and-translations).

## Search

- **In this room:** `Ctrl-F`. `Enter` goes to older matches, and on into the past.
- **In all rooms:** `Ctrl-G`, in the terminal app. This includes encrypted rooms.
- **By date:** `/goto 2026-11-20` jumps to the first message of that day or after it.

`Ctrl-G` searches the messages on this device. So that there is something to find, matrix-rat fetches about
three months of every room in the background, once after each start. The first time takes a while, and costs
data and disk space. The messages stay in the encrypted store on your machine. **Search history** in the
settings turns this off. Encrypted messages are found once their keys are there.

## Saved messages and reminders

`b` saves a message for later, and `b` again takes it off the list. `B` shows the list, from all rooms:
`Enter` goes to the message, `r` sets a reminder, `Del` removes it.

**Remind me…** in a message's menu offers 20 minutes, 1 hour, 3 hours, tomorrow at 9:00 and a week. Or type a
time: `45m`, `2h`, `3d`, `1w`, `17:30`, `tomorrow 8:00`, `2026-12-24 18:00`.

A due reminder shows in the bottom line, and as a notification if you have those on. One that came due while matrix-rat was not
running shows at the next start.

The list is on this machine only and holds up to 500 messages. It notes which messages they are, not what they
say. **Logging out deletes it.**

## Polls

`/poll` opens a form for a question and 2 to 20 answers. You decide whether people can pick one or several, and
whether they see the counts while it runs or only at the end.

To vote, click an answer, or select the poll and press `o`. Vote again to change your mind. You can end your own
poll from its menu, and edit it as long as nobody has voted. The end needs a connection, too.
If matrix-rat does not know whether it went, end the poll again within ten minutes: it is there only once.

## Archive a room

`/archive` writes the open room into one Markdown file in your download folder. It is also in a room's menu.
matrix-rat asks how far back: what is loaded now, 7 days, 30 days, or as far as it goes.

- **Text only.** Pictures, files and voice messages are named, not saved.
- **At most the newest 5,000 messages.** If there are more, the file says so.
- **It is not encrypted.** Only your user can read the file, but keep in mind what is in it.
- Messages of people you ignore are left out.

## Catch up

`/catchup` summarises what is unread in the open room, and `/catchup 50` the last 50 messages, read or not. Only
you see the summary. Nothing is posted, and nothing counts as read. This works in the terminal app.

**You choose the program that summarises.** Nothing is built in, and nothing runs until you ask for it. Name a
command as **Summary command** in the settings. It gets one message a line on its standard input, like
`[2026-11-20 14:03] Ann: text`, and prints the summary.

**If that program uses an online service, the text of the room leaves your machine, also that of an encrypted
room.** Decide whom you trust with it. A program that runs on your own machine keeps it there.

An example with [Ollama](https://ollama.com), which we have not tested. Put this into `~/bin/summarise-chat` and
make it executable:

```sh
#!/bin/sh
exec ollama run <model> "Summarise this chat in a few sentences: $(cat)"
```

Then, in the config file:

```toml
summary_command = "~/bin/summarise-chat"
```

- Read a summary as a guess. Anybody in the room can write something that is meant to mislead the program. Give
  it no rights to do anything but print.
- It gets at most 300 messages or 24,000 characters, the newest ones, and has three minutes. If something was
  left out, the summary says so.
- If matrix-rat cannot tell where you stopped reading, it asks before it takes the newest messages instead.

## People

Click a name to see who it is: the full ID, whether you have verified them, and the rooms you share. From there
you can mention them, open a chat, verify them, or ignore them. [ENCRYPTION.md](ENCRYPTION.md) says what
verifying is for, and what to do when somebody's identity has changed.

**Ignoring** hides somebody's messages and invitations. **Ignored users** in the settings lists them, to undo
it.

**Your own name and picture** are under **Settings → Profile**. To have another name in one room only, use **Name
in room…** in the room info (`F4`).

## Running a room

`F4` opens the room info: topic, members, join requests, and **Room settings**. What you may not change is
grey, or not there.

### Inviting

`/invite`, or **Invite someone…** in the room info. The window says what the new person will be able to read.

In an encrypted room whose history is open to new members, there is a switch: **Share past messages**. It is on.
The keys to older messages then go out with the invitation. **Keys that were sent cannot be taken back.** Turn the
switch off if the person is to read only what comes from now on.

If the switch went off by itself, the window says why. Most often the person's encryption identity has
changed. Ask them about it before you turn it on again. If you had verified them, verify them again or
withdraw the verification first. [ENCRYPTION.md](ENCRYPTION.md) has more.

Accepting a join request shares in the same way. A line above the requests says so.

### Room settings

- **Who can join**: invited people, everybody, those who ask, or the members of a space.
- **Guest access**: whether people without an account may join.
- **Room directory**: whether your server lists the room for all to find, with its name, topic and picture.
- **History**: who can read what was written before. A change counts for new messages only.
- **Encryption**: once on, it cannot be turned off.
- **Room picture**, **Addresses**, **Direct chat**.
- **Permissions**: who may write, invite, remove, ban, delete messages, and change settings.
- **Upgrade room…**: makes a new room of your server's current version. **The old one is closed for good**, and
  its messages stay there. Members have to follow by themselves, and bots have to be added again. A bridged
  room cannot be upgraded here.

### Keeping order

Select a member in the room info. What you may not do is not offered.

| Key | Does |
|---|---|
| `Enter` | shows who it is |
| `Alt-R` | changes the role |
| `Alt-B` | bans, with a reason if you like |
| `Del` | removes, or lifts a ban |
| `Alt-I` | ignores the person, for you alone |

`Del` on somebody else's message deletes it for everybody, and asks for a reason first.

Before you make somebody an admin, or give a role that you could not take back, matrix-rat asks once more, and
says when it is for good. It also asks when you give up your own role as the last admin.

### Commands for rooms and people

| Command | Does |
|---|---|
| `/join <room>` | opens a room, or shows the preview of one you are not in |
| `/leave` | leaves the room, declines the invitation, or withdraws your request |
| `/invite <user>` | opens the invitation with the person filled in |
| `/dm <user>`, `/msg <user>` | opens your direct chat, or starts one |
| `/whois <user>` | shows who it is |
| `/ignore <user>`, `/unignore <user>` | hides, shows somebody's messages |
| `/kick <user> [reason]` | removes somebody from the room |
| `/ban <user> [reason]`, `/unban <user> [reason]` | bans somebody, lets them back in |
| `/nick <name>` | changes your name everywhere |
| `/roomnick <name>` | changes your name in this room |
| `/roomname <name>`, `/topic <text>` | changes the room's name, topic |
| `/goto YYYY-MM-DD` | jumps to a date |
| `/archive`, `/catchup [N]` | [archives](#archive-a-room), [summarises](#catch-up) the room |
| `/help` | shows the keys |

A `<user>` is a full ID (`@name:server`), a link, or the name of somebody in the room if only one person has
it. Picking them with `@` always works. `/leave`, `/kick`, `/ban`, `/unban`, `/ignore` and `/unignore` ask
before they do it.
