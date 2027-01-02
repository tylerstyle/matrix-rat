# Adding a command, a window, a setting, a message

Which places a new thing needs, in the order in which you meet them: what you write, what the compiler
then asks for, and what a test asks for. A test that fails says in plain words what is missing, and in
which file. What nobody asks for is little, and is named with why. How the parts belong together is in
[ARCHITECTURE.md](ARCHITECTURE.md). Paths here start at `engine/src/` unless they name another folder.

**The compiler asks** because a `match` on one of our own enums names every variant (the lint
`wildcard_enum_match_arm`). So add the variant first and follow the errors. Many arms are long lists of
variants for which nothing is to be done. Do not just join the list that is nearest: read what the
function decides. The compiler does not ask where the code picks a few variants with `matches!` or
`if let`, or matches on an `Option` of the enum with a `_`. If you write such a place, and something
forgotten there would do harm, write the test that asks for it too: one that goes through all commands, or
all windows, and finds by what they do that one is missing. Those named here show how.

To see every place that an example has, search for it: `grep -rn 'Modal::Keywords' engine/src`.

## Add a command

The example is `Action::Doctor`, which opens "What the app found here".

**You write:**

1. `action.rs`: the variant.
2. `action/table.rs`: its row, with its name for the config, where it holds, what it is about (the open
   chat, the selected message, or neither), what its key does while it is held, how it gets into the
   palette, its description, which the help, the key editor and the palette show, and the words it is
   found by. The head of that file explains the columns. A default key is a `bind` in
   `keymap/defaults.rs`.
3. The function in `app/<subject>.rs` that does it.

**The compiler asks:**

| Where | What you decide |
|---|---|
| `action/table.rs` | the row. An action that no key can be bound to is named in the second half of the table. |
| `App::carry_out` in `app/perform.rs` | which function does it |
| `why_not` in `palette/actions.rs` | when the palette greys it, and the reason it gives when it is chosen |

**The tests ask:**

- `app/needs.rs`: whether what it does agrees with what its row says it is about. The test carries it out
  with no chat open, with one, and with a message selected. If it does something only in a special
  situation, add that to `SITUATIONS`.
- `app/inventory/phone_ways.rs`: a way to it on a phone (`every_action_has_a_way_without_esc_ctrl_or_alt`).
- `palette/tests.rs`: whether the palette lists it as its row says. With `Listed` it is there by itself;
  with `Own`, like this one, it needs a line in `collect_actions` (`palette/actions.rs`). Another test
  there finds it by each of its words.
- `app/decided.rs`: whether it belongs into the menu of a message, a room or the composer
  (`menu/entries.rs`), and whether both apps can do it (`platform.rs`). A command that is in no menu, or
  that both apps offer, is named there: so somebody has decided it. It asks about all that a key can be
  bound to, except steps such as "the next message". Where only one app can do something that has no key
  (the second half of the table), nobody asks for its line in `platform.rs`.
- `app/once/steps.rs`: whether its row is right about a held key. What goes one step farther with every
  press goes on while the key is held, and nothing else does.
- `pages.rs`: its line in `docs/KEYS.md`.

**Nobody asks:**

- `keeps_viewer` in `app/palette.rs`, if a picture or a video stays open when the command is picked in
  the palette above it. That is a matter of taste, and without it the command is done all the same.

A **slash command** is a `RoomCommand` in `app/commands.rs`: its name, its usage line and what it does.
Add it to the completions in `complete.rs` as well; a test fails if it is missing there.

## Add a window

Read `doctor.rs`, `app/doctor.rs` and `ui/doctor.rs` for a small one, and the three files called
`keywords.rs` for one with a list, a text field and a question.

**You write:**

1. `modal.rs`: a variant of `Modal`. What the window holds is a type of its own, in `<subject>.rs` or in
   `modal/<subject>.rs`.
2. `app/<subject>.rs`: open it with `App::open_modal`, handle its keys, take its answers.
3. `ui/<subject>.rs`: a `draw` function. What can be clicked gets a `HitId`.
   - Words, fields and buttons: a list of these parts for `draw_form` (`ui/form.rs`), or a `Dialog`
     (`ui/dialog.rs`) where they stand in the usual order. The window is as high as they are, and what
     gives way on a low screen is the same in all of them. `ui/report.rs` is a small one. A row that is
     like none of the parts is left free for you to draw (`Part::Own`).
   - Only a text that scrolls: `text_popup` (`ui/text_popup.rs`).
   - Anything else, a list for example: `centered` and `popup` from `ui/modal.rs` draw the frame and the
     hint line, whose `Esc` can be tapped. A text field is drawn by `form_field` (`ui/field.rs`), which
     takes its clicks and sets the cursor, and a row of buttons by `pill_row` (`ui/pills.rs`): it leaves
     none out where it is narrow. If they have shorter words for that, `in_one_row` picks them. What
     became of something is drawn by `draw_last_row`, and where a low window has no row for it by
     `popup_told`, in the title. A question about the selected row must not cover it: `ask`
     (`ui/row_words.rs`) says where it stands. Fields and buttons that have no row in a low window have
     to come into sight by a swipe, and not only as the focus goes to them: `Controls`
     (`scroll/controls.rs`) is told what there is, and says where to begin. Whatever the user does but
     scroll brings what has the focus back into sight. So a button takes the focus as it is clicked, in
     what the click does or in `app/clicked.rs`: else it goes out of sight where it is refused. (One that
     does not count yet, or waits for an answer, does not: there the click moves nothing.)

A window scrolls when it does not fit, keeps its hint line, and works at 80x24 and in the 40 columns of
a phone.

**The compiler asks:**

| Where | What you decide |
|---|---|
| `draw` in `ui/modal.rs` | who draws it |
| `App::on_modal_key` | its keys |
| `App::close_modal` | what `Esc` does: close it, or go one step back in it |
| `App::binds` | which chords it takes for itself. The browser keeps the others. |
| `App::closes_with_the_session` in `app/reset.rs` | whether it goes when the session ends. What shows rooms or messages does. |
| `App::clear_in_flight_for_restart` | what it waits for. After a restart of the worker that answer never comes, so let go of it here. |
| `list_keys` in `app/lists.rs` | which keys move in its list |
| `page_of` in `app/held.rs` | whether it has pages, each as good as a window of its own |
| `enter_in` in `app/held.rs` | what Enter does. `Shows`: it only opens or shows something. `Acts`: it changes something. `Settles`: it answers a question, or sends at once what others see. This keeps an Enter that was meant for the window before from doing harm. |
| `focused_text` in `app/text_field/focused.rs` | which of its text fields has the keys |
| `of` and `put` in `app/random/errors.rs` | where it keeps what went wrong, and how that comes there. The random events look whether it can be seen, on the lowest screen too. |

**With a text field** it needs an `InputTarget` (`ui/hit.rs`) too. The compiler then asks three things in
`app/text_field/line.rs`: where the field is and when it takes text (`line_mut`), what follows when its
text has changed (`line_changed`), and what brings the keys to it (`focus_line`). Pasting, clicks and a
phone's keyboard work with that. Your key function hands the keys on with `App::type_in`. Do not name such a
window among those without a field in `focused_text`: it compiles, and nothing can be pasted there, nor
typed on a phone.

**With a new `HitId`** it asks in `App::on_mouse` (what a click does), `App::cursor_kind_at` (the
pointer in the browser), `HitId::message_mut` (`ui/hit.rs`: is it a part of a message in the list) and
`Names::of` (`app/rows_seen/names.rs`: which entry of a list it is, by its id and not by its number, so that
a click on a list that has just changed does nothing to another entry). If it lies on another one, a test
asks for the pair in `is_allowed_parent_child_hit` (`app/inventory/hits.rs`).

**With rows** the tests in `app/rows_seen/tests.rs` ask how news can change the list (`change`), or why it
cannot change (`HELD_OTHERWISE`). In a list whose keys act at once `clicked_row` (`app/rowguard.rs`) says
which row a click is for.

**The tests ask:**

- `modal/tests.rs`: a line in `kinds!`, with the name of its stored screen, and a sample with private
  words in `every_popup`. The test that windows keep their content out of `Debug` reads it, and so does
  the one that draws each in tiny sizes.
- `app/stored_screens.rs`: that stored screen, at 80x24 ([TESTING.md](TESTING.md#stored-screens)), so
  that nobody breaks its look without having seen it.
- `app/inventory.rs`: a name in `modal_variant` and its state in `popup_state`; and an entry in `fixtures`
  (`app/inventory/windows.rs`). If the window has pages, `app/inventory/every_page.rs` asks for a name for
  each in `pages!`, and for an entry for each.
- `app/random/windows.rs`: a number for each entry of `fixtures`, at the end of `WINDOWS`, by which the
  random runs open it. In `focused_button` in `app/random.rs` the compiler asks which of its buttons has
  the focus.

The tests in this table open every window of `fixtures`, press keys and look at what comes of it. So they
know a new one as soon as it is there:

| Test | What it asks for |
|---|---|
| `app/lists/tests/every_window.rs` | for a list: `open_place` in `app/lists.rs` (or an arm of its own in `App::move_in_list`), so that its keys and the wheel move it, a line in `TABLE` in `app/lists/tests.rs`, and one in `LISTS` in `ui/rows_in_view.rs` if it is in `open_place`. For a text: `App::modal_text`, so that the wheel scrolls it. |
| `app/once/tests/every_window.rs` | `shows_a_text` in `app/once.rs`, if letters scroll it: a held `j` goes on. `deletes_a_row` there, if Del takes a row away: a held Del takes one. |
| `app/worker_restart/open_window.rs` | for what it asks the worker as it opens, at its last row or for what is typed into it, also after an answer: `App::resume_after_restart`, which asks again once another worker is there, and `App::clear_in_flight_for_restart` for what it waits for. The test opens it during a restart too, so ask only where `App::worker_live` says that somebody can answer. For what it does not ask for again its last row has to go on, or it says so itself, and the question and the sentence are named in `SAYS` there. |
| `app/inventory/swipes.rs` | that a swipe in a low window brings every field and button into sight that `Tab` does: `Controls` in `scroll/controls.rs`, which `draw_form` asks by itself |
| `app/text_field/tests/every_window.rs` | a case for each of its text fields in `cases` in `app/text_field/tests/cases.rs`, which the tests type, paste and click into |

**With a question** ("Press again"), its kind is an `About` in `app/question.rs`. The compiler asks
there which window it `stands_in`, and in `app/again/every_kind.rs` for a name. The tests there ask for
the rest: how it comes to be asked (`everything_that_asks` in `app/again/everywhere.rs`), that the
question is still there once it has been drawn (`App::question_is_shown`), that the key that asked it
does not answer it too while it is held (none does that is asked by `App::pressed`), and that its words
fit into the window (`question_words` in `ui/asked.rs`).

## Say something in the status line

**You write** a variant of `Thing` in `ui/status/items.rs`. **The compiler asks** in `item`, below it, for
its long words, its short ones and what a click does. **A test asks** (`ui/status/items/tests.rs`) who
says it, and at which place: `THINGS` in `ui/status/terminal.rs` and in `ui/status/browser.rs`.

## Add a setting

The example is `typing_notices`, `Setting::TypingNotices`.

**You write:**

1. `config.rs`: the field of `Config` with its default, and its line in `Config::parse`. A value that is
   not understood keeps the default and is told to the user.
2. `modal/settings.rs`: a line in `settings!`, at its place in the menu, with which of the two apps has it.
3. `app.rs`: a field of `App`. `app/start.rs`: its first value, from the config.

**The compiler asks:**

| Where | What you decide |
|---|---|
| `Debug` of `Config` | whether its value may be in a log |
| `group`, `kind`, `label` and `hint_for` in `modal/settings.rs` | its group in the menu, its kind (`SettingKind`: a switch, a choice, a text and others), its name and its hint |
| `App::setting_value` | what its row shows |
| `App::change_setting` | how it changes. Save it there with `save_setting`. |
| `App::reset_session` in `app/reset.rs` | that the field of `App` stays when the session ends, as every setting of the device does: it names all fields, and this one with a `_` |

**The tests ask:**

- `config.rs`: `all_fields_round_trip_through_toml_edit_parser` names every field. Give it a value other
  than the default in `EVERY_SETTING_CHANGED`.
- `app/fresh/fields.rs`: the field in `fields!` for `App`, which does not compile without it.
  `app/fresh/stays.rs`: its name in the list `STAYS`.
- `palette/settings.rs`: its entry in `collect_settings`, with the words it is found by.
- `app/settings/kept.rs`: that a changed value is there at the next start, so that the name in
  `save_setting` is the one in `Config::parse`, and its row in the table of `docs/SETTINGS.md`.
- `app/kept_rows.rs`: if messages look different with it, its value in `RowKey` (`ui/timeline/cache.rs`).
  Otherwise the open room is drawn as before until its next message.

## Add a message to the worker

The example is `matrix/keywords.rs`. A subject with several messages has enums of its own, as this one
has `KeywordsCmd` and `KeywordsEvent`, and is one variant of `MatrixCmd` and of `MatrixEvent`. A further
message for a subject that is there needs less: its `Debug` and its arm in the subject's `handle`, its
arm in `app/<subject>.rs`, a sample in `app/samples.rs`, and a word on whether it is heard without a
session (`app/late_news.rs`, below). What follows is for a new variant of the
big two.

**You write:**

1. The variants of `MatrixCmd` (`matrix/protocol/commands.rs`) and `MatrixEvent`
   (`matrix/protocol/events.rs`).
2. `matrix/<subject>.rs`: the work. **Keep the arm in the worker's loop
   (`matrix/session_loop.rs`) small:** a request runs in a task of its own (`rt::spawn`), or the loop
   stands still for as long as the server takes. Every request ends with one answer, also when it
   fails, panics or takes too long: start it by a function of `matrix/answer.rs`, which sees to that. Work that asks the server gets a limit
   (`matrix/requests.rs` has the usual ones): the browser's SDK gives no request up by itself. What is
   only put in order once the server has done it stays outside of that limit (`afterwards` in
   `matrix/answer.rs`), or something that is done is told as failed. Why something failed is said by
   `matrix/reason.rs`; the text of a library's error is not for the user.
3. `app/<subject>.rs`: what the app does with the answer. Check the number that the answer quotes.

Before you call something of the SDK, look at [SDK-WORKAROUNDS.md](SDK-WORKAROUNDS.md).

**The compiler asks for a command:**

| Where | What you decide |
|---|---|
| `name_and_parts` in `matrix/protocol/commands.rs` | what `Debug` and the logs may say of it |
| `home` in `matrix/home.rs` | which part of the worker handles it |
| `refuse_command_during_restart` in `matrix/between_sessions.rs` | what becomes of it while the worker starts anew: the user is told, or it is dropped because it is asked again anyway |
| `App::in_thread` in `app/thread.rs` | whether it is about a message, which can be in the open thread |

**And for an event:**

| Where | What you decide |
|---|---|
| `shown` in `matrix/protocol/events.rs` | what `Debug` and the logs may say of it |
| `App::on_matrix_event` in `app/matrix_events.rs` | which function takes it in |
| `snapshot_of` in `shell/held_events.rs` | whether a newer one replaces it while it waits |
| `on_event` in `agent/serve/hub.rs` | whether `serve` cares |

**The tests ask:**

- `matrix/home.rs`: a line in `one_of_each!`. The test sends each command to a session and fails if the
  part that `home` names has no arm for it. The compiler does not see that, and a release goes on
  without the command.
- `matrix/outbox/sdk_tests/ways.rs`: whether it goes through the send queue, past it, or writes nothing.
  If it writes, also who knows that it is not sent yet: the questions before a logout and before a room is
  left say it. Where only the worker knows (`Beside`, a lane's `Answer::alone`), the test in
  `matrix/rooms/order/alone.rs` wants a line, too. Where the app knows, it calls `Seen::went_over`
  (`app/queued.rs`) as it hears that the queue has it, or the questions miss it for a second.
- `app/samples.rs`: a sample of the event, for the tests that let the app hear everything a worker can
  say.
- `app/worker_restart/every_request.rs`: `App::clear_in_flight_for_restart`, for a field of `App` that
  waits for the answer. After a restart of the worker the answer never comes, and what waits for it
  waits for good. The test asks for everything twice, with a restart between, and once more where the
  first time was during a restart. It goes through all actions, rows of the palette and buttons.
- `app/worker_restart/refusals.rs`: who hears the refusal while the worker starts anew. Where the
  window that asked asks again by itself, it has to miss the refusal, which would look like an answer
  (nothing found, or an error that stays): name the event in `App::is_refusal` in
  `app/matrix_events.rs`. Where nobody asks again, name it in `HEARD` in the test with who tells the
  user. For a subject with commands of its own that are refused each in its own way, `every_command` in
  `matrix/home.rs` needs all of them.
- `app/late_news.rs`: whether the app has to hear the event although no session is there
  (`App::heard_while_logged_out`). Every other one is dropped then. That is right for most; add such a
  one to `by_hand` there. An event of a subject that has enums of its own is asked about too: its name
  goes to `OF_THE_SESSION`.
