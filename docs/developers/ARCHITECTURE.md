# How the program fits together

Read this before you change more than one file. It says who owns what, follows one message out and one
message in, and lists the places a new window, setting or command needs. Which folder holds what is in
[README.md](README.md#where-things-are). Paths here start at `engine/src/` unless they name another
folder.

## The two halves

| | The app | The worker |
|---|---|---|
| Where | `app.rs`, `app/`, `ui/` | `matrix/` |
| Owns | everything that is on the screen: `App` | the Matrix library (`matrix-sdk`), its stores, the connection |
| Runs | on one thread, and never waits | on tokio; in the browser on the page's one thread |
| Never | calls `matrix-sdk` | draws, or decides what a key means |

They share no state. The app sends a `MatrixCmd`, the worker answers with a `MatrixEvent`; both are
enums in `matrix/mod.rs`. Types of the SDK stay in the worker. What the app gets are plain types of our
own (`model.rs`).

**An answer may come late.** The user can have left the room by then. So a request carries a number
(`request`, `generation`, `watch`), the answer quotes it, and the app drops an answer whose number is
not the current one.

**Around both is a shell.** What the app wants of the machine it runs on, it asks for, and the shell
does it: `shell/terminal.rs` in the terminal, `web/src/shell.rs` in the browser. Requests are `App`'s
`take_…` functions and `OsRequest`. What the app wants to know of the machine goes through `probes.rs`,
what it keeps through `storage.rs`. Tasks and timers come from `rt.rs`, the clock from `time.rs`:
tokio's runtime and the clocks of `std` do not exist in the browser. Actions and settings that the
browser does not have are listed in `platform.rs`, and nowhere else.

**The worker has a second user.** `matrix-rat serve` (`agent/`) drives it with the same commands and
events, without a screen. A new event has to be placed there, too.

## One way in

Whatever a user can do is an `Action` (`action.rs`). A key, a click, an entry of a menu or of the
palette all lead to the same action, and `App::perform` carries it out. So a second way to do something
never gets code of its own, and has the same questions and the same check of rights.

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

1. **The shell hears it.** `shell/terminal.rs` reads the terminal's events; in the browser the listeners
   in `web/src/listen.rs` hand theirs to `web/src/shell.rs`. Both make an `InputEvent` (`input.rs`) of
   it and call `App::on_event`.
2. **The app finds out who gets the key:** the open window first, then a video or a picture, then the
   pane with the focus. There the keymap turns the key into an `Action`. In the message box a character
   without an action is typed into the draft (`composer.rs`).
3. **Enter is `Action::Send`.** The app looks for a slash command, a poll and files that wait. What is
   left is text, and `format.rs` makes a message of its Markdown and mentions.
4. **The app sends `MatrixCmd::Send`** with a number for this message. The text stays stored as a draft
   until the worker says that it is safe (`app/drafts.rs`).
5. **The worker looks up whose command it is.** `matrix/home.rs` names the part that handles each
   command. This one goes to `matrix/rooms/sending.rs`.
6. **The message waits for its turn.** Each room has a lane (`matrix/lanes.rs`), so that what was
   written first goes first. `matrix/rooms/to_send.rs` makes the content, for a reply with the message
   it answers.
7. **It goes into the SDK's send queue,** which is kept on disk. The app hears `TextQueued` and lets go
   of the draft. If that did not work it hears `TextNotSent` and puts the text back, or `TextUnsure` and
   says so (`app/unsure.rs`).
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
   Answers to requests are all kept, in their order.
5. **`App::on_matrix` takes it in.** A timeline of a room that is no longer open is dropped. If
   something changed, the app is marked as dirty.
6. **The shell draws a frame** when the app is dirty: `ui::draw` (`ui/mod.rs`), the messages in
   `ui/timeline.rs`. The `HitMap` is made anew with it.

## Who decides

Some rules have many callers and must have one owner. If you need one of these, ask the owner. Do not
write the rule a second time next to your code.

| What | The owner |
|---|---|
| The end of a session in the app | `App::reset_session`. It names every field of `App`, so a new one does not compile until you say what becomes of it. `app/fresh.rs` compares the result with a new app. |
| Its end in the worker | `matrix/ended.rs`, and `matrix/waited.rs` for what still waited to be sent |
| Whether a room may send now | `matrix/outbox/`. Only its `gate.rs` turns a send queue on. Tell the `Outbox` what happened, not what to do. |
| The order in a room | `matrix/lanes.rs` |
| What goes to the server past the queue (forwarding, the end of a poll, an agent's message) | the `Door` in `matrix/direct.rs` |
| Loading who is in a room | `Door::load_members` in `matrix/direct/members.rs` |
| Which page may write the browser's stores | the write fence, `matrix/fence.rs`. Which tab has the session is settled in `web/src/lock.rs`. |
| Levels and permissions of a room | `matrix/levels.rs` |
| What may be done to a person in a room | `person.rs` |
| "Press again to confirm" | `app/question.rs` |
| Which keys move in a window's list | `App::list_move` in `app/lists.rs` |
| Rows that change while the user aims at one | `rowguard.rs` |

`clippy.toml` refuses many calls that would go around an owner, and names the owner in the message.

## Whatever comes from the network is hostile

- **Count and length have a limit.** Every list has a largest size, and what is more is only counted
  (`MAX_KEYWORDS` in `matrix/keywords.rs`).
- **Text is cleaned** before it is stored for the screen: `text::sanitize`, or `sanitize_line` for
  names. Otherwise it could carry commands for the terminal.
- **Addresses are checked** before they are opened or fetched.
- **Work has a time limit,** and memory has one: a request goes by `matrix/requests.rs`, a picture
  through `images::decode_pixels`.
- **A file that the user names** is read on a thread of its own (`user_fs.rs`): a network drive that is
  gone would hold up whoever opens it.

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

In the lists below **the compiler finds most places for you.** A `match` on one of our own enums names
every variant (the lint `wildcard_enum_match_arm`), so add the variant first and follow the errors. The
lists name the places where you have to decide something, and those that nothing points at.

## Add a command

The example is `Action::Doctor`, which opens "What the app found here".

1. `action.rs`: the variant. Say whether it goes on while its key is held, and whether it needs an open
   chat.
2. `keymap.rs`: a line in the table of actions with its name for the config, where it holds, and its
   description, which the help, the key editor and the palette show. A default key is a `bind` in the
   same file.
3. `App::perform`: one arm that calls a function in `app/<subject>.rs`.
4. `palette.rs`: when it is greyed, and the words it is found by. An action with a default key is listed
   by itself; one without, like this one, needs an entry of its own there. `menu.rs`, if it belongs into
   the menu of a message or a room.
5. `platform.rs`, if the browser cannot do it.
6. `docs/KEYS.md`.

`every_action_has_a_way_without_esc_ctrl_or_alt` (`app/inventory.rs`) fails if a phone has no way to it.

A **slash command** is a `RoomCommand` in `app/commands.rs`: its name, its usage line and what it does.
Add it to the completions in `complete.rs` as well; a test fails if it is missing there.

## Add a window

The example is the same: `doctor.rs`, `app/doctor.rs`, `ui/doctor.rs`.

1. `modal.rs`: a variant of `Modal`, and a sample with private words in `every_popup`, which the privacy
   test and the tests of small screens use.
2. `app/<subject>.rs`: open it with `App::open_modal`, handle its keys, take its answers.
3. `ui/<subject>.rs`: a `draw` function, called from `ui/modal.rs`. Use `centered` and `popup` from
   there: they draw the frame and the hint line, whose `Esc` can be tapped. What can be clicked gets a
   `HitId`.
4. Then the compiler asks the rest: does it close when the session ends (`app.rs`), which keys move in
   its list (`app/lists.rs`), does Enter act or only show (`app/held.rs`), what does a held key do
   (`app/once.rs`), what does a paste do. It does not ask for `App::modal_text`: name a window there
   that only scrolls a text, or the wheel does nothing in it.
5. `app/inventory.rs`: a line in the table of windows for each page it has. From there the tests, and
   the random runs of `app/random.rs`, open it.
6. A stored screen at 80x24 ([TESTING.md](TESTING.md#stored-screens)).

A window scrolls when it does not fit, keeps its hint line, and works at 80x24 and in the 40 columns of
a phone.

## Add a setting

The example is `typing_notices`.

1. `config.rs`: the field of `Config` with its default, its line in `Config::parse` and in `Debug`, and
   a changed value in `EVERY_SETTING_CHANGED`, which the tests read. A value that is not understood
   keeps the default and is told to the user.
2. `modal.rs`: a line in `settings!`, then its group, its kind (`SettingKind`: a switch, a choice, a
   text), its label and its hint.
3. The field of `App`: filled from the config, shown in `App::setting_value`, changed and saved in
   `App::change_setting`.
4. `App::reset_session` and the list `STAYS` in `app/fresh.rs`: a setting of the device stays when the
   session ends.
5. `palette.rs`: the words it is found by. `platform.rs`, if one of the two apps does not have it.
6. `docs/SETTINGS.md`: the table.

## Add a message to the worker

1. `matrix/mod.rs`: the variants of `MatrixCmd` and `MatrixEvent`, with what may be said of them in
   `Debug`.
2. `matrix/home.rs`: which part of the worker handles it.
3. `matrix/<subject>.rs`: the work. **Keep the arm in the worker's loop small:** a request runs in a
   task of its own (`rt::spawn`), or the loop stands still for as long as the server takes. Every
   request ends with an answer, also when it fails; `reply_guard.rs` sees to that if the task panics.
4. `App::on_matrix` leads to a function in `app/<subject>.rs`. Check the number that the answer quotes.
5. `app/samples.rs`: a sample of the event, for the tests that let the app hear everything a worker can
   say.
6. `agent/serve.rs` and `shell/held_events.rs`: whether `serve` cares, and whether a newer one replaces
   an older one.

Before you call something of the SDK, look at [SDK-WORKAROUNDS.md](SDK-WORKAROUNDS.md).

## The browser app

The same engine, compiled to wasm32. `web/` holds the page around it. [WEB-PHASE-2.md](WEB-PHASE-2.md)
says how the page is made and why (the text field, files, the service worker, security),
[WEB-PHASE-3.md](WEB-PHASE-3.md) the same for phones and pictures. The rules for a change there are in
[web/AGENTS.md](../../web/AGENTS.md).
