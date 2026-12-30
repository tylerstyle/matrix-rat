# Adding a command, a window, a setting, a message

Which places a new thing needs, in the order in which you meet them: what you write, what the compiler
then asks for, what a test asks for, and what nobody asks for. The last group is where things are
forgotten. How the parts belong together is in [ARCHITECTURE.md](ARCHITECTURE.md). Paths here start at
`engine/src/` unless they name another folder.

**The compiler asks** because a `match` on one of our own enums names every variant (the lint
`wildcard_enum_match_arm`). So add the variant first and follow the errors. Many arms are long lists of
variants for which nothing is to be done. Do not just join the list that is nearest: read what the
function decides. **Nobody asks** where the code picks a few variants with `matches!` or `if let`, or
matches on an `Option` of the enum with a `_`.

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
| `App::carry_out` | which function does it |
| `action_enabled` in `palette/actions.rs` | when the palette greys it |

**The tests ask:**

- `app/needs.rs`: whether what it does agrees with what its row says it is about. The test carries it out
  with no chat open, with one, and with a message selected. If it does something only in a special
  situation, add that to `SITUATIONS`.
- `app/inventory.rs`: a way to it on a phone (`every_action_has_a_way_without_esc_ctrl_or_alt`).
- `palette/tests.rs`: whether the palette lists it as its row says. With `Listed` it is there by itself;
  with `Own`, like this one, it needs a line in `collect_actions` (`palette/actions.rs`).

**Nobody asks:**

- `menu/entries.rs`, if it belongs into the menu of a message, a room or the composer.
- `platform.rs`, if the browser or the terminal cannot do it. Otherwise it is offered there too.
- `keeps_viewer` in `app/palette.rs`, if a picture or a video stays open when the command is picked in
  the palette above it.
- Whether the row is right about a held key, if the action goes on: `app/once/tests.rs` has such tests.
- `docs/KEYS.md`.

A **slash command** is a `RoomCommand` in `app/commands.rs`: its name, its usage line and what it does.
Add it to the completions in `complete.rs` as well; a test fails if it is missing there.

## Add a window

Read `doctor.rs`, `app/doctor.rs` and `ui/doctor.rs` for a small one, and the three files called
`keywords.rs` for one with a list, a text field and a question.

**You write:**

1. `modal.rs`: a variant of `Modal`. What the window holds is a type of its own, in `<subject>.rs` or in
   `modal/<subject>.rs`.
2. `app/<subject>.rs`: open it with `App::open_modal`, handle its keys, take its answers.
3. `ui/<subject>.rs`: a `draw` function. Use `centered` and `popup` from `ui/modal.rs`: they draw the
   frame and the hint line, whose `Esc` can be tapped. A window that only scrolls a text is drawn by
   `text_popup` (`ui/text_popup.rs`), and a row of buttons by `pill_row` (`ui/pills.rs`): it leaves none
   out where it is narrow. What can be clicked gets a `HitId`.

A window scrolls when it does not fit, keeps its hint line, and works at 80x24 and in the 40 columns of
a phone.

**The compiler asks:**

| Where | What you decide |
|---|---|
| `draw` in `ui/modal.rs` | who draws it |
| `App::on_modal_key` | its keys |
| `App::close_modal` | what `Esc` does: close it, or go one step back in it |
| `App::binds` | which chords it takes for itself. The browser keeps the others. |
| `App::closes_with_the_session` | whether it goes when the session ends. What shows rooms or messages does. |
| `App::clear_in_flight_for_restart` | what it waits for. After a restart of the worker that answer never comes, so let go of it here. |
| `list_keys` in `app/lists.rs` | which keys move in its list |
| `page_of` in `app/held.rs` | whether it has pages, each as good as a window of its own |
| `enter_in` in `app/held.rs` | what Enter does. `Shows`: it only opens or shows something. `Acts`: it changes something. `Settles`: it answers a question, or sends at once what others see. This keeps an Enter that was meant for the window before from doing harm. |
| `focused_text` in `app/text_field/focused.rs` | which of its text fields has the keys |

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
asks for the pair in `is_allowed_parent_child_hit` (`app/inventory.rs`).

**With rows** the tests in `app/rows_seen/tests.rs` ask how news can change the list (`change`), or why it
cannot change (`HELD_OTHERWISE`).

**The tests ask:**

- `modal/tests.rs`: a sample with private words in `every_popup`, and the count `KINDS`. The test that
  windows keep their content out of `Debug` reads it, and so does the one that draws each in tiny sizes.
- `app/inventory.rs`: a name in `modal_variant`, its state in `popup_state`, and an entry in `fixtures`
  for each page it has. The tests there have a list and a count of all kinds. The random runs in
  `app/random.rs` open it from there, and ask in `focused_button` which button has the focus.

**Nobody asks:**

| Where | What happens without it |
|---|---|
| `open_place` in `app/lists.rs`, for a list (or an arm of its own in `App::move_in_list`) | its keys and the wheel move nothing |
| `TABLE` in `app/lists/tests.rs` and `LISTS` in `ui/rows_in_view.rs`, for a list | no test looks at its keys, or whether the selected row stays in sight |
| `App::modal_text`, if it only scrolls a text | the wheel does nothing |
| `shows_a_text` in `app/once.rs`, if letters scroll it | a held `j` scrolls one line and stops |
| `deletes_a_row` in `app/once.rs`, if Del takes a row away | a held Del can take away row after row |
| `App::resume_after_restart`, if the worker keeps it up to date | nothing new comes into it after a restart of the worker |
| `stands_in` in `app/question.rs`, if it asks "Press again" | the question is over before anybody can answer it. The same if its drawing does not call `App::question_is_shown`. |
| `key_answers` in `app/held.rs`, if another key than Enter asks | the key that asks, held down, answers too |
| `question_words` in `ui/asked.rs`, if it asks | no test sees whether the question fits into the window |
| `cases` in `app/text_field/tests/cases.rs`, for a text field whose `InputTarget` was there before | no test types, pastes or clicks into it |
| a stored screen at 80x24 ([TESTING.md](TESTING.md#stored-screens)) | a later change can break its look |

## Say something in the status line

**You write** a variant of `Thing` in `ui/status/items.rs`. **The compiler asks** in `item`, below it, for
its long words, its short ones and what a click does. **Nobody asks** who says it, and at which place:
`THINGS` in `ui/status/terminal.rs` and in `ui/status/browser.rs`. A thing that is in neither is never said.

## Add a setting

The example is `typing_notices`, `Setting::TypingNotices`.

**You write:**

1. `config.rs`: the field of `Config` with its default, and its line in `Config::parse`. A value that is
   not understood keeps the default and is told to the user.
2. `modal/settings.rs`: a line in `settings!`, at its place in the menu.
3. `app.rs`: a field of `App`, filled from the config in the constructor.

**The compiler asks:**

| Where | What you decide |
|---|---|
| `Debug` of `Config` | whether its value may be in a log |
| `group`, `kind`, `label` and `hint_for` in `modal/settings.rs` | its group in the menu, its kind (`SettingKind`: a switch, a choice, a text and others), its name and its hint |
| `App::setting_value` | what its row shows |
| `App::change_setting` | how it changes. Save it there with `save_setting`. |
| `App::reset_session` | that it stays when the session ends, as every setting of the device does |

**The tests ask:**

- `config.rs`: `all_fields_round_trip_through_toml_edit_parser` names every field. Give it a value other
  than the default in `EVERY_SETTING_CHANGED`.
- `app/fresh.rs`: the field in `fields!` for `App`, which does not compile without it, and its name in
  the list `STAYS`.
- `palette/settings.rs`: its entry in `collect_settings`, with the words it is found by.
- `app/kept_rows.rs`: if messages look different with it, its value in `RowKey` (`ui/timeline/cache.rs`).
  Otherwise the open room is drawn as before until its next message.

**Nobody asks:**

- The name in `save_setting` must be the one in `Config::parse`. Otherwise the change is gone after the
  next start.
- `platform.rs`, if the terminal or the browser cannot do it. Otherwise it is offered there too.
- `docs/SETTINGS.md`: the table.

## Add a message to the worker

The example is `matrix/keywords.rs`. A subject with several messages has enums of its own, as this one
has `KeywordsCmd` and `KeywordsEvent`, and is one variant of `MatrixCmd` and of `MatrixEvent`. A further
message for a subject that is there needs less: its `Debug` and its arm in the subject's `handle`, its
arm in `app/<subject>.rs`, and a sample in `app/samples.rs`. What follows is for a new variant of the
big two.

**You write:**

1. `matrix/mod.rs`: the variants of `MatrixCmd` and `MatrixEvent`.
2. `matrix/<subject>.rs`: the work. **Keep the arm in the worker's loop small:** a request runs in a
   task of its own (`rt::spawn`), or the loop stands still for as long as the server takes. Every
   request ends with one answer, also when it fails, panics or takes too long: start it by a function
   of `matrix/answer.rs`, which sees to that. Work that asks the server gets a limit
   (`matrix/requests.rs` has the usual ones): the browser's SDK gives no request up by itself. What is
   only put in order once the server has done it stays outside of that limit (`afterwards` in
   `matrix/answer.rs`), or something that is done is told as failed.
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
| `App::on_matrix` | which function takes it in |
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

**Nobody asks:**

- `App::clear_in_flight_for_restart`: a field of `App` that waits for the answer. After a restart of the
  worker the answer never comes, and what waits for it waits for good.
- `App::heard_while_logged_out`: an event that the app has to hear although no session is there. Every
  other one is dropped then. That is right for most; name such a one in `late` in `app/late_news.rs`, so
  that a test sees it dropped.
