# How the program fits together

Read this before you change more than one file. It says who owns what, and follows one message out and
one message in. The places that a new command, window, setting or message to the worker needs are in
[ADDING.md](ADDING.md). Which folder holds what is in [README.md](README.md#where-things-are). Paths
here start at `engine/src/` unless they name another folder.

## The two halves

| | The app | The worker |
|---|---|---|
| Where | `app.rs`, `app/`, `ui/` | `matrix/` |
| Owns | everything that is on the screen: `App` | the Matrix library (`matrix-sdk`), its stores, the connection |
| Runs | on one thread, and never waits | on tokio; in the browser on the page's one thread |
| Never | calls `matrix-sdk` | draws, or decides what a key means |

They share no state. The app sends a `MatrixCmd`, the worker answers with a `MatrixEvent`; both are
enums in `matrix/protocol/`. Types of the SDK stay in the worker. What the app gets are plain types of our
own (`model.rs`, `model/`).

**An answer may come late.** The user can have left the room by then. So a request carries a number
(`request`, `generation`, `watch`), the answer quotes it, and the app drops an answer whose number is
not the current one.

**An answer always comes, and once.** The app shows that it waits until it hears. So what the worker
does for the app is started by `matrix/answer.rs`, which tells what came of it, also after a panic and
when the time is over.

**Around both is a shell.** What the app wants of the machine it runs on, it asks for, and the shell
does it: `shell/terminal.rs` in the terminal, `web/src/shell.rs` in the browser. Requests are `App`'s
`take_…` functions and `OsRequest`. What the app wants to know of the machine goes through `probes.rs`,
what it keeps through `storage.rs`. Tasks and timers come from `rt.rs`, the clock from `time.rs`:
tokio's runtime and the clocks of `std` do not exist in the browser. Actions and settings that the
browser does not have are listed in `platform.rs`, and nowhere else.

**The worker has a second user.** `matrix-rat serve` (`agent/`) drives it with the same commands and
events, without a screen. A new event has to be placed there, too.

## One way in

Whatever a user can do is an `Action` (`action.rs`), and what is true of it at any time is in its row in
`action/table.rs`. A key, a click, an entry of a menu or of the palette all lead to the same action, and
`App::perform` (`app/perform.rs`) carries it out. So a second way to do something never gets code of
its own, and has the same questions and the same check of rights.

- **Keys** come from the keymap (`keymap.rs`), and so from the user's `[keys]`. Fixed are only the keys
  inside a window (moving in its list, answering, typing, `Esc`), those of the picture viewer and the
  video, and those that edit the draft. A chord that a window takes for itself is also named in
  `App::binds`: every other chord is left to the browser.
- **Clicks** go by what was drawn. While `ui/` draws, it notes what lies where in a `HitMap`
  (`ui/hit.rs`). A click looks up the `HitId` under it.
- **Inside a window** a key and the button beside it call the same function, as `c` and "Copy as text"
  do in `app/doctor.rs`.
- **Slash commands** are in `app/commands.rs`. They use the same functions as the actions.
- What the user has no right to do is left out or greyed, with the reason. It is never offered and then
  refused.

## A key press becomes a sent message

1. **The shell hears it.** `shell/terminal/input.rs` reads the terminal's events; in the browser the
   listeners in `web/src/listen/` hand theirs to `web/src/shell.rs`. Both make an `InputEvent`
   (`input.rs`) of it and call `App::on_event`.
2. **The app finds out who gets the key:** the open window first, then a video or a picture, then the
   pane with the focus. There the keymap turns the key into an `Action`. In the message box a character
   without an action is typed into the draft (`composer.rs`).
3. **Enter is `Action::Send`.** The app looks for a slash command, a poll and files that wait. What is
   left is text, and `format.rs` makes a message of its Markdown and mentions.
4. **The app sends `MatrixCmd::Send`** with a number for this message. The text stays stored as a draft
   until the worker says that it is safe (`app/drafts/sends.rs`).
5. **The worker looks up whose command it is.** `matrix/home.rs` names the part that handles each
   command. This one belongs to the open rooms (`Timelines` in `matrix/rooms.rs`), which hand it to
   `matrix/rooms/sending.rs`.
6. **The message waits for its turn.** Each room has a lane (`matrix/lanes.rs`), so that what was
   written first goes first. `matrix/rooms/to_send.rs` makes the content, for a reply with the message
   it answers.
7. **It goes into the SDK's send queue,** which is kept on disk. The app hears `TextQueued` and lets go
   of the draft. (If it is killed before that, the next session takes the text out of the draft, see
   `matrix/waited/twice.rs`.) If that did not work it hears `TextNotSent`, or `TextUnsure` where nobody
   knows whether the message went into the queue. Both give the text back to its conversation. After
   `TextUnsure` the user is also told to look before sending it again (`app/unsure.rs`).
8. **The queue sends when it may.** `matrix/outbox/` decides that: not while the connection is down, not
   before it is known who is in the room. The SDK encrypts, sends and tries again.

On the screen the message is there since step 7: the SDK adds it to the room's timeline at once, and it
comes back the way that everything comes.

## Something from the server gets on the screen

1. **The SDK syncs** in the worker. `matrix/sync_retry.rs` starts it again when it fails, with growing
   pauses.
2. **The open room has a task** in `matrix/rooms.rs` that hears every change of its timeline. It
   collects them for a moment and makes our own `Message`s of them: `matrix/convert.rs` reads the event,
   `matrix/receipts.rs` adds who has read it, `matrix/bridge.rs` what is special in a bridged room.
3. **It sends `MatrixEvent::Timeline`** with the whole list and the generation of the open room. The
   room list goes the same way, as `MatrixEvent::Rooms`.
4. **The channel keeps only the newest** of such lists (`matrix/channel.rs`, `shell/held_events.rs`).
   Answers to requests are all kept, in their order. The shell gives the app some of them in one go,
   then the screen and the user have their turn (`shell/event_batch.rs`).
5. **`App::on_matrix` takes it in.** A timeline of a room that is no longer open is dropped. If
   something changed, the app is marked as dirty.
6. **The shell draws a frame** when the app is dirty: `ui::draw` (`ui/mod.rs`), the messages in
   `ui/timeline.rs`. The `HitMap` is made anew with it. News can change a list before that: then
   `app/drawn.rs` moves the places of messages and rooms in the last frame along, so that a click still
   means what the user sees. A finger is there for several frames: its tap and its long press go to the
   room or the message it came down on, and to anything else only if that is still what is there
   (`app/finger.rs`). In every other list a click where something else is by now is refused
   (`app/rows_seen.rs`).

## Who decides

Some rules have many callers and must have one owner. If you need one of these, ask the owner. Do not
write the rule a second time next to your code.

| What | The owner |
|---|---|
| The end of a session in the app | `App::reset_session` in `app/reset.rs`. It names every field of `App`, so a new one does not compile until you say what becomes of it. `app/fresh.rs` compares the result with a new app. |
| Its end in the worker | `matrix/ended.rs`, and `matrix/waited.rs` for what still waited to be sent |
| What goes with a session that the server ended, told after the next login | `app/ended.rs` counts what the app had, without the files that the store still names (`app/big_upload/still_noted.rs`). `matrix/ended.rs` writes the numbers into the store of that session, and `app/waited.rs` says them with what `matrix/waited.rs` found in its send queue. |
| Its end in the browser's page, and what a page that stops lets go of | `Shell::let_go_of_session` in `web/src/shell/session.rs`. It names every field of `Shell`. `web/src/held.rs` finds what the page holds outside of it. |
| Whether a room may send now | `matrix/outbox/`. Only its `gate.rs` turns a send queue on. Tell the `Outbox` what happened, not what to do. |
| A change of a message that the SDK may still drop | `matrix/rooms/noted.rs` watches it until it is in the send queue. `app/edits_out.rs` keeps the text for as long, and asks the next session (`MatrixCmd::WatchEdits`) if the worker or its session ends before that. The changes of a message that the user deletes are put aside (`app/edits_out/aside.rs`), and come back if the deletion fails (`MatrixEvent::NotDeleted`, or the user keeps the message). |
| Why nothing goes out of a room, as the user is told it | `matrix/outbox/reasons.rs`. The chat marks what waits (`matrix/rooms/to_show.rs`), and the message box says why and where the reason is (`matrix/held_up.rs`, `app/queue_waits.rs`). What was refused without the timeline knowing it is read from the store (`matrix/held_up/refused.rs`) and marked in the same place (`matrix/rooms/refused.rs`), an edit with what it says (`matrix/convert/unsent_edit.rs`). A vote that waits is found by the same look. There is one for each change of a queue, and no chat waits for it: it shows what was found last. |
| The order in a room | `matrix/lanes.rs` |
| What goes to the server past the queue (forwarding, the end of a poll, an agent's message) | the `Door` in `matrix/direct.rs` |
| Whether a room is encrypted, asked before something goes there | `matrix/direct/encrypted.rs` |
| Loading who is in a room | `Door::load_members` in `matrix/direct/members.rs` |
| Asking which identity somebody has, and which devices | `Door::ask_for_identity` in `matrix/direct/identities.rs` |
| Opening a timeline | `Door::open_timeline` in `matrix/direct/timelines.rs` |
| Which page may write the browser's stores | the write fence, `matrix/fence.rs`, and the gate in front of the databases, `web/db_gate.js`; the head of `fence.rs` says what each is for. Which tab has the session is settled in `web/src/lock.rs`. |
| Adding a listener to the browser's page | `web/src/listener.rs`, which logs one that the browser did not take. `web/src/listen.rs` says in which order they come, and `web/check/smoke/listeners.mjs` lists them all. |
| Which rooms go when one is left | `older_versions` in `replaced.rs`. The worker, which leaves them, and the app, which says what is lost with them, both ask it. |
| What is not sent yet, before a logout or before a room is left | `app/queued.rs`. It adds what the app has itself to what the worker counts (`Queued` in `matrix/waited.rs`); what goes over from one to the other, and the files on their way there: `app/queued/on_their_way.rs`. |
| When the list of rooms is made, and when every room is looked at for it | `RoomsDue` in `matrix/room_list/due.rs`. What ends for one room (a check, a name) goes on from a queue: a look at all rooms for each of them is rooms times rooms. A room waits in such a queue once (`RoomQueue` in `matrix/room_queue.rs`), however often something is said of it. |
| What quitting the terminal app would lose | `app/quitting.rs`. One question names all of it. A new kind of thing that goes with the app is a field of its `Lost`, and where one comes in, `something_came` ends the question that did not name it. |
| Whether the phone's keyboard is open | `KeyboardTracker` in `web/src/viewport.rs`, one for the page. What an iPhone does not say after it was turned is in `web/src/viewport/after_turn.rs`. The margins at the lower edge go by it, and what Enter does in the message box (`HardwareKeyboard` in `web/src/field/routing.rs`). |
| Levels and permissions of a room | `matrix/levels.rs` |
| What may be done to a person in a room | `person.rs` |
| "Press again to confirm" | `app/question.rs` |
| Which keys move in a window's list | `App::list_move` in `app/lists.rs` |
| Changing a text field, and what follows (a list is filtered, an error goes) | `App::edit_line` in `app/text_field/line.rs`. Keys, pastes, clicks and a phone's keyboard all come through it. |
| What a paste puts into a field, passwords and recovery keys too | `App::on_paste` in `app/text_field/paste.rs` |
| Whether a phone's keyboard opens, stays or closes after a tap | `web/src/field/focus.rs`. For the message box it goes by what the app says: `app/text_field/writing.rs`. What gives the box the keys for the user to write uses `App::write_in_box`, anything else `set_focus`. |
| What a phone's Back closes, the keyboard or a window | `web/src/back.rs`. The page is asked in `web/src/shell/overlays.rs`, by a `CloseWatcher` or by an entry in the history. |
| When a low window goes back to the field or the button with the focus | `App::on_event` in `app/input.rs`, for every window: with whatever the user does but scroll. Where a window begins otherwise is in `scroll/controls.rs`. |
| Rows that change while the user aims at one | Clicks, in every window: `app/rows_seen.rs`. Keys too, where a key acts at once: `rowguard.rs` |
| Saying that something has not come from the server yet | `not_yet.rs` has the sentences. `App::or_unreached` in `app/status.rs` says instead that the server could not be reached, where the app knows that: every notice goes by it, and so does a window where it draws why something cannot be done. What is kept stays as it is. |
| Asking the server again for what it could not be asked for without a connection | `matrix/sync_back.rs`, for a task of the worker that asks again now and then: it tells as soon as the sync is back. The sessions and the key backup (`matrix/devices/list.rs`) and how the encryption stands (`matrix/verify/status.rs`) go by it. |
| What a click is for, and why it is refused | `App::what_is_meant` in `app/meant.rs`, which asks all of the above. The browser asks it before it hands over a tap, as its keyboard stays with one that is refused. |

`clippy.toml` refuses many calls that would go around an owner, and names the owner in the message.

## Whatever comes from the network is hostile

- **Count and length have a limit.** Every list has a largest size, and what is more is only counted
  (`MAX_KEYWORDS` in `matrix/keywords.rs`).
- **Text is cleaned** before it is stored for the screen: `text::sanitize`, or `sanitize_line` for
  names. Otherwise it could carry commands for the terminal.
- **Addresses are checked** before they are opened or fetched.
- **Work has a time limit,** and memory has one: a request goes by `matrix/requests.rs`, a picture
  through `images::decode_pixels`.
- **A file that the user names** is read on a thread of its own: a network drive that is gone would hold
  up whoever opens it. The top of `user_fs.rs` says which three parts of the code do this, and in which
  order to read them.

A new reader of foreign data gets a [fuzz target](../../fuzz/README.md), too.

## Nothing private in logs

No message text, typed text, name, id, path, address or key goes into a log or into `Debug` output, nor
the text of an error of the SDK or the server, which can hold all of these. Log the kind of an error:
`logsafe::kind`. A type that holds private data has a `Debug` written by hand.
`the_debug_output_of_the_app_holds_nothing_private` (`app/tests.rs`) fills the whole app and looks for
private words in its output. Extend it when you add a field.

## One subject, four files

A feature usually has the same name in each layer. The notification keywords are a good one to read
first:

| File | Holds |
|---|---|
| `keywords.rs` | the state of the window, and the rules that need neither screen nor server |
| `app/keywords.rs` | opening it, its keys, the worker's answers |
| `ui/keywords.rs` | drawing it |
| `matrix/keywords.rs` | its commands and events, and the worker's side |

`app/keywords.rs` is an `impl App` block. A child module sees the private fields of its parent, so `App`
can be divided into files without making anything public.

[ADDING.md](ADDING.md) goes through all the places.

## The browser app

The same engine, compiled to wasm32. `web/` holds the page around it. [WEB-PHASE-2.md](WEB-PHASE-2.md)
says how the page is made and why (the text field, files, the service worker, security),
[WEB-PHASE-3.md](WEB-PHASE-3.md) the same for phones and pictures. The rules for a change there are in
[web/AGENTS.md](../../web/AGENTS.md).
