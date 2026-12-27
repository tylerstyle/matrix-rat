//! Text selected in a shell's own text field, and what the app does with it. The terminal has
//! no such field: natively only the tests come here.
//!
//! What is typed on a phone's keyboard goes into the shell's field, which replaces what is
//! selected there itself. A key of the key bar and a paste asked for there go to the app, whose
//! cursor stands where it was before anything was selected. The message box knows what is
//! selected ([`App::set_composer_selection`]), and its keys go for that. A [`LineEdit`] does
//! not: here a key for one is preceded by the edit that leaves the cursor where the key is to
//! start from.
//!
//! [`LineEdit`]: crate::lineedit::LineEdit

use super::App;
use super::text_field::{LineTarget, Target};
use super::typed::Input;
use crate::action::Action;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};
use crate::keymap::{self, Context, Keymap};
use crate::manage::NewPopup;
use crate::ui::hit::InputTarget;

/// What is selected in the shell's field: the bytes `start..end` of `text`, all that it holds.
/// It may be a password, so there is no `Debug`.
#[derive(Clone, Copy)]
pub struct SelectedText<'a> {
    pub text: &'a str,
    pub start: usize,
    pub end: usize,
}

impl SelectedText<'_> {
    /// The edit that puts the cursor at an end of it.
    fn cursor_at(self, to_end: bool) -> InputEvent {
        InputEvent::Edit {
            text: self.text.to_owned(),
            cursor: if to_end { self.end } else { self.start },
        }
    }

    /// The edit that deletes it.
    fn deleted(self) -> InputEvent {
        let before = self.text.get(..self.start).unwrap_or(self.text);
        let after = self.text.get(self.end..).unwrap_or("");
        InputEvent::Edit {
            text: [before, after].concat(),
            cursor: before.len(),
        }
    }
}

/// What a key does with the text selected in a field that knows nothing of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Nothing.
    Leave,
    /// The cursor goes to an end of it.
    Go { to_end: bool },
    /// The cursor goes to an end of it, and on from there.
    GoOn { to_end: bool },
    /// It is deleted.
    Delete,
    /// It is deleted, and the key puts something in its place.
    Replace,
}

/// The step of a key in a field with a [`crate::lineedit::LineEdit`]. The arrows up and down
/// are none of its keys: they choose from a list there, if anything.
fn step(code: KeyCode, mods: KeyModifiers) -> Step {
    let ctrl = mods == KeyModifiers::CONTROL;
    let alt = mods == KeyModifiers::ALT;
    let plain = mods.is_empty();
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "any other key, also one added later, leaves the text alone"
    )]
    match code {
        KeyCode::Left if plain => Step::Go { to_end: false },
        KeyCode::Right if plain => Step::Go { to_end: true },
        KeyCode::Left | KeyCode::Char('a' | 'k') if ctrl => Step::GoOn { to_end: false },
        KeyCode::Right | KeyCode::Char('e') if ctrl => Step::GoOn { to_end: true },
        KeyCode::Char('b') if alt => Step::GoOn { to_end: false },
        KeyCode::Char('f') if alt => Step::GoOn { to_end: true },
        KeyCode::Home if plain || ctrl => Step::GoOn { to_end: false },
        KeyCode::End if plain || ctrl => Step::GoOn { to_end: true },
        KeyCode::Backspace | KeyCode::Delete => Step::Delete,
        KeyCode::Char('w') if ctrl => Step::Delete,
        _ => Step::Leave,
    }
}

/// Whether a key breaks the line in the message that is begun while its chat is being made: as
/// in the message box, but that Enter does so too. There is no chat yet to send the message
/// to, and none that the user could see it go to.
pub(super) fn breaks_line_of_begun(keymap: &Keymap, code: KeyCode, mods: KeyModifiers) -> bool {
    code == KeyCode::Enter
        || keymap.lookup(Context::Composer, KeyEvent::new(code, mods)) == Some(Action::Newline)
}

impl App {
    /// [`Self::on_event`] for a key or a button of the key bar, while text is `selected` in the
    /// shell's own field. True if it is selected no more: the shell then puts the caret of its
    /// field to that of [`Self::text_focus`], also where the text is the same as before. A
    /// range left there would be replaced, all of it, by the next letter typed.
    pub fn on_event_selected(&mut self, event: InputEvent, selected: SelectedText<'_>) -> bool {
        let Some(target) = self.line_selected(selected) else {
            return self.with_selected_in_composer(selected, |app| app.on_event(event));
        };
        let step = match &event {
            InputEvent::Key(key) => {
                let (code, mods) = keymap::normalize(*key);
                if target.is_begun_message() && breaks_line_of_begun(&self.keymap, code, mods) {
                    Step::Replace
                } else {
                    step(code, mods)
                }
            }
            InputEvent::Shell(ShellCommand::Enter) if target.is_begun_message() => Step::Replace,
            InputEvent::Shell(_)
            | InputEvent::Mouse(_)
            | InputEvent::Scroll { .. }
            | InputEvent::Paste(_)
            | InputEvent::Edit { .. }
            | InputEvent::Resize(..)
            | InputEvent::FocusGained
            | InputEvent::FocusLost => Step::Leave,
        };
        match step {
            Step::Leave => self.on_event(event),
            Step::Go { to_end } => {
                self.on_event(selected.cursor_at(to_end));
                // (A caret that is elsewhere is no input: a page says so by itself, too. This
                // one was moved by a key.)
                self.done_by_user(Input::Key);
            }
            Step::GoOn { to_end } => {
                self.on_event(selected.cursor_at(to_end));
                self.on_event(event);
            }
            Step::Delete => self.on_event(selected.deleted()),
            Step::Replace => {
                self.on_event(selected.deleted());
                self.on_event(event);
            }
        }
        step != Step::Leave
    }

    /// [`Self::on_clipboard_paste`] while text is `selected` in the shell's own field: the paste
    /// takes its place, and one that puts nothing in leaves it. The answer is that of
    /// [`Self::on_event_selected`].
    pub fn on_clipboard_paste_selected(
        &mut self,
        id: u64,
        text: String,
        selected: SelectedText<'_>,
    ) -> bool {
        if self.line_selected(selected).is_none() {
            return self
                .with_selected_in_composer(selected, |app| app.on_clipboard_paste(id, text));
        }
        let taken = self.takes_clipboard_paste(id, &text);
        if taken {
            self.on_event(selected.deleted());
        }
        self.on_clipboard_paste(id, text);
        taken
    }

    /// Whether [`Self::on_clipboard_paste`] would put `text` into the text field in focus.
    fn takes_clipboard_paste(&self, id: u64, text: &str) -> bool {
        self.current_paste_target().is_some_and(|current| {
            !current.pastes_nothing(text)
                && self
                    .pending_pastes
                    .iter()
                    .any(|(asked, expected)| *asked == id && *expected == current)
        })
    }

    /// The field that takes what is typed and has `selected` in it, unless that is the message
    /// box, or none with this text.
    fn line_selected(&self, selected: SelectedText<'_>) -> Option<LineTarget> {
        let (Target::Line(target), text) = self.target_text()? else {
            return None;
        };
        (text == selected.text).then_some(target)
    }

    /// Does `act` while the message box, if it takes what is typed and holds that text, knows
    /// what is `selected` in it. Whether that is selected no more.
    fn with_selected_in_composer(
        &mut self,
        selected: SelectedText<'_>,
        act: impl FnOnce(&mut Self),
    ) -> bool {
        if self.composer.text() == selected.text {
            self.set_composer_selection(Some((selected.start, selected.end)));
        }
        let known = self.composer.selection().is_some();
        act(self);
        known && self.composer.selection().is_none()
    }

    /// What is selected in the message box, while it takes what is typed and nothing is over it.
    fn selected_in_composer(&self) -> Option<(usize, usize)> {
        self.typing_in_composer()
            .then(|| self.composer.selection())
            .flatten()
    }

    /// Takes the text selected in the message box out of it, as typing or deleting does in any
    /// text field. Whether any was selected.
    pub(super) fn delete_selected(&mut self) -> bool {
        let Some((start, end)) = self.selected_in_composer() else {
            return false;
        };
        self.composer.replace_range(start..end, "");
        self.adjust_marks_for_splice(start, end, start);
        true
    }

    /// Puts the cursor at an end of the text selected in the message box, which is selected no
    /// more. Whether any was.
    pub(super) fn leave_selected(&mut self, to_end: bool) -> bool {
        let Some((start, end)) = self.selected_in_composer() else {
            return false;
        };
        self.composer.set_cursor(if to_end { end } else { start });
        true
    }

    /// What a key of the message box does first with the text selected there. True if that was
    /// all it does.
    pub(super) fn key_on_selected(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "any other key, also one added later, leaves the text alone"
        )]
        match code {
            KeyCode::Backspace | KeyCode::Delete => self.delete_selected(),
            KeyCode::Char('w') if ctrl => self.delete_selected(),
            KeyCode::Char(_) if !ctrl && !alt => {
                self.delete_selected();
                false
            }
            // An arrow goes to that end and no farther.
            KeyCode::Left => self.leave_selected(false) && !ctrl,
            KeyCode::Right => self.leave_selected(true) && !ctrl,
            KeyCode::Home => {
                self.leave_selected(false);
                false
            }
            KeyCode::End | KeyCode::Down => {
                self.leave_selected(true);
                false
            }
            KeyCode::Char('a') if ctrl => {
                self.leave_selected(false);
                false
            }
            KeyCode::Char('e') if ctrl => {
                self.leave_selected(true);
                false
            }
            KeyCode::Char('b') if alt => {
                self.leave_selected(false);
                false
            }
            KeyCode::Char('f') if alt => {
                self.leave_selected(true);
                false
            }
            _ => false,
        }
    }
}

impl LineTarget {
    /// The message that is begun while its chat is being made: it has lines.
    fn is_begun_message(self) -> bool {
        self == Self::Input(InputTarget::NewField(NewPopup::MESSAGE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Pane;
    use crate::app::OsRequest;
    use crate::complete::{MentionKind, MentionMark};
    use crate::manage::Stage;
    use crate::matrix::MatrixHandle;
    use crate::modal::Modal;

    fn demo() -> App {
        let mut app = App::demo();
        let (handle, _) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app
    }

    fn edit(app: &mut App, text: &str, cursor: usize) {
        app.on_event(InputEvent::Edit {
            text: text.to_owned(),
            cursor,
        });
    }

    /// What the field in focus holds, and its cursor.
    fn holds(app: &App) -> (String, usize) {
        let focus = app.text_focus().expect("a field has the focus");
        (focus.text().to_owned(), focus.cursor())
    }

    fn at(text: &str, cursor: usize) -> (String, usize) {
        (text.to_owned(), cursor)
    }

    /// A key while `start..end` is selected in the shell's field, as a phone sends it.
    fn press_on(
        app: &mut App,
        code: KeyCode,
        mods: KeyModifiers,
        (start, end): (usize, usize),
    ) -> bool {
        let (text, _) = holds(app);
        let key = InputEvent::Key(KeyEvent::new(code, mods));
        app.on_event_selected(
            key,
            SelectedText {
                text: &text,
                start,
                end,
            },
        )
    }

    /// `Pst` on the key bar while `start..end` is selected, and what the clipboard has.
    fn paste_on(app: &mut App, clipboard: &str, (start, end): (usize, usize)) -> bool {
        app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let id = app
            .take_os_requests()
            .iter()
            .find_map(|request| match request {
                OsRequest::ReadClipboard { id } => Some(*id),
                _ => None,
            })
            .expect("the clipboard is asked for");
        let (text, _) = holds(app);
        app.on_clipboard_paste_selected(
            id,
            clipboard.to_owned(),
            SelectedText {
                text: &text,
                start,
                end,
            },
        )
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    const SELECTED_IN: &str = "old draft kept here";

    /// The message box with "draft" of [`SELECTED_IN`] selected, the cursor elsewhere.
    fn with_selected() -> App {
        let mut app = demo();
        app.set_focus(Pane::Composer);
        app.composer.set_text_with_cursor(SELECTED_IN, 12);
        app.set_composer_selection(Some((4, 9)));
        assert_eq!(app.composer.selection(), Some((4, 9)));
        app
    }

    fn press_with(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, mods)));
    }

    #[test]
    fn a_key_that_deletes_takes_what_is_selected_and_nothing_else() {
        for (code, mods) in [
            (KeyCode::Backspace, KeyModifiers::NONE),
            (KeyCode::Backspace, KeyModifiers::CONTROL),
            (KeyCode::Backspace, KeyModifiers::ALT),
            (KeyCode::Delete, KeyModifiers::NONE),
            (KeyCode::Delete, KeyModifiers::CONTROL),
            (KeyCode::Char('w'), KeyModifiers::CONTROL),
        ] {
            let mut app = with_selected();
            press_with(&mut app, code, mods);
            assert_eq!(app.composer.text(), "old  kept here", "{code:?} {mods:?}");
            assert_eq!(app.composer.cursor(), 4, "{code:?} {mods:?}");
            assert_eq!(app.composer.selection(), None, "{code:?} {mods:?}");
            // The next one deletes at the cursor again.
            press_with(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
            assert_eq!(app.composer.text(), "old kept here", "{code:?} {mods:?}");
            // All of it.
            app.set_composer_selection(Some((0, 13)));
            press_with(&mut app, code, mods);
            assert_eq!(app.composer.text(), "", "{code:?} {mods:?}");
        }
    }

    #[test]
    fn what_is_typed_or_pasted_takes_the_place_of_what_is_selected() {
        let mut app = with_selected();
        press_with(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(app.composer.text(), "old x kept here");
        // One letter for one: the text is as long as before.
        app.set_composer_selection(Some((4, 5)));
        press_with(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(app.composer.text(), "old y kept here");
        assert_eq!(app.composer.cursor(), 5);

        let mut app = with_selected();
        press_with(&mut app, KeyCode::Enter, KeyModifiers::ALT);
        assert_eq!(app.composer.text(), "old \n kept here");
        assert_eq!((app.composer.cursor(), app.composer.selection()), (5, None));

        let mut app = with_selected();
        app.on_event(InputEvent::Paste("new text".into()));
        assert_eq!(app.composer.text(), "old new text kept here");
        assert_eq!(app.composer.cursor(), 12);
    }

    /// The names in the message go along as they do when the same is typed into the shell's
    /// own field.
    #[test]
    fn mentions_follow_what_is_done_with_selected_text() {
        let text = "ask Bob Ross and Bob Ross today";
        let with_names = || {
            let mut app = demo();
            app.set_focus(Pane::Composer);
            app.composer.set_text(text);
            app.complete.marks = [4, 17]
                .map(|at| MentionMark {
                    kind: MentionKind::User {
                        user_id: "@bob:example.org".into(),
                        label: "Bob Ross".into(),
                    },
                    at: Some(at),
                })
                .to_vec();
            app
        };
        for (start, end) in [
            (0, 4),
            (0, 31),
            (4, 12),
            (6, 8),
            (10, 20),
            (12, 17),
            (25, 31),
        ] {
            for put in ["", "x"] {
                let mut app = with_names();
                app.set_composer_selection(Some((start, end)));
                if put.is_empty() {
                    press_with(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
                } else {
                    app.on_event(InputEvent::Paste(put.into()));
                }
                let mut typed = with_names();
                edit(&mut typed, &[&text[..start], &text[end..]].concat(), start);
                if !put.is_empty() {
                    let all = [&text[..start], put, &text[end..]].concat();
                    edit(&mut typed, &all, start + put.len());
                }
                let marks = |app: &App| app.complete.marks.iter().map(|m| m.at).collect::<Vec<_>>();
                assert_eq!(app.composer.text(), typed.composer.text());
                assert_eq!(marks(&app), marks(&typed), "{start}..{end} {put:?}");
            }
        }
    }

    /// The message box, a one-line field, and the message that is begun in the "New chat"
    /// window, each with `text` and the cursor at its end.
    fn each_field(text: &str) -> [(&'static str, App); 3] {
        let mut composer = demo();
        composer.set_focus(Pane::Composer);
        let mut line = demo();
        line.perform(Action::OpenPalette);
        let mut begun = demo();
        begun.open_new_with(Stage::Direct, |popup| {
            popup.user.set("@bob:example.org");
            popup.busy = Some("Starting the chat");
        });
        let mut all = [("message", composer), ("line", line), ("begun", begun)];
        for (what, app) in &mut all {
            edit(app, text, text.len());
            assert_eq!(holds(app), at(text, text.len()), "{what}");
        }
        all
    }

    #[test]
    fn a_key_goes_for_what_is_selected_in_every_field() {
        let text = "one two three";
        for (code, mods, then) in [
            (KeyCode::Backspace, NONE, at("one  three", 4)),
            (KeyCode::Backspace, CTRL, at("one  three", 4)),
            (KeyCode::Backspace, ALT, at("one  three", 4)),
            (KeyCode::Delete, NONE, at("one  three", 4)),
            (KeyCode::Char('w'), CTRL, at("one  three", 4)),
            // An arrow only gives it up; what goes farther starts there.
            (KeyCode::Left, NONE, at(text, 4)),
            (KeyCode::Right, NONE, at(text, 7)),
            (KeyCode::Left, CTRL, at(text, 0)),
            (KeyCode::Right, CTRL, at(text, 13)),
            (KeyCode::Char('b'), ALT, at(text, 0)),
            (KeyCode::Char('f'), ALT, at(text, 13)),
            (KeyCode::Home, NONE, at(text, 0)),
            (KeyCode::End, NONE, at(text, 13)),
            (KeyCode::Char('a'), CTRL, at(text, 0)),
            (KeyCode::Char('e'), CTRL, at(text, 13)),
        ] {
            for (what, mut app) in each_field(text) {
                assert!(
                    press_on(&mut app, code, mods, (4, 7)),
                    "{what} {code:?} {mods:?}: nothing is selected any more"
                );
                assert_eq!(holds(&app), then, "{what} {code:?} {mods:?}");
            }
        }
        // Where the key deletes to the end of the line.
        for (what, mut app) in each_field(text).into_iter().skip(1) {
            assert!(press_on(&mut app, KeyCode::Char('k'), CTRL, (4, 7)));
            assert_eq!(holds(&app), at("one ", 4), "{what}");
        }
        // What does not touch the text leaves it selected.
        for (what, mut app) in each_field(text) {
            assert!(!press_on(&mut app, KeyCode::F(12), NONE, (4, 7)), "{what}");
            assert_eq!(holds(&app), at(text, 13), "{what}");
        }
    }

    #[test]
    fn a_line_break_takes_the_place_of_what_is_selected() {
        for (what, app) in each_field("one two three") {
            if what == "line" {
                continue;
            }
            let mut by_key = app;
            assert!(press_on(&mut by_key, KeyCode::Enter, ALT, (4, 7)), "{what}");
            assert_eq!(holds(&by_key), at("one \n three", 5), "{what}");
            // The same again: the text is as before, and it is given up all the same.
            assert!(press_on(&mut by_key, KeyCode::Enter, ALT, (4, 5)), "{what}");
            assert_eq!(holds(&by_key), at("one \n three", 5), "{what}");
        }
        let [_, _, (_, mut begun)] = each_field("one two three");
        // There, Enter alone breaks the line too, and so does that of the key bar.
        assert!(press_on(&mut begun, KeyCode::Enter, NONE, (4, 7)));
        assert_eq!(holds(&begun), at("one \n three", 5));
        let enter = InputEvent::Shell(ShellCommand::Enter);
        let selected = SelectedText {
            text: "one \n three",
            start: 0,
            end: 4,
        };
        assert!(begun.on_event_selected(enter, selected));
        assert_eq!(holds(&begun), at("\n\n three", 1));
    }

    #[test]
    fn a_paste_takes_the_place_of_what_is_selected() {
        for (what, mut app) in each_field("one two three") {
            assert!(paste_on(&mut app, "new words", (4, 7)), "{what}");
            assert_eq!(holds(&app), at("one new words three", 13), "{what}");
            // The same text again: the shell is to give its range up here too.
            assert!(paste_on(&mut app, "new words", (4, 13)), "{what}");
            assert_eq!(holds(&app), at("one new words three", 13), "{what}");
            assert!(paste_on(&mut app, "one new words three", (0, 19)), "{what}");
            assert_eq!(holds(&app), at("one new words three", 19), "{what}");
            // Nothing to paste: it stays, and stays selected.
            assert!(!paste_on(&mut app, "", (4, 7)), "{what}");
            assert_eq!(holds(&app), at("one new words three", 19), "{what}");
        }
    }

    #[test]
    fn a_paste_for_another_field_deletes_nothing() {
        for (what, mut app) in each_field("one two three") {
            let (text, _) = holds(&app);
            let selected = SelectedText {
                text: &text,
                start: 4,
                end: 7,
            };
            // Never asked for, or asked for elsewhere.
            assert!(!app.on_clipboard_paste_selected(99, "new".into(), selected));
            assert_eq!(holds(&app), at(&text, 13), "{what}");
        }
    }

    /// The message box in a chat whose people are known: Alice is one.
    fn with_people() -> App {
        // (Without a server, the demo's own people are used.)
        let mut app = App::demo();
        app.set_focus(Pane::Composer);
        app.composer_view.width = 40;
        edit(&mut app, "one @al", 7);
        assert!(app.completion_open());
        app
    }

    /// Up and down go on from an end of what is selected, also where the name at that end
    /// could be completed: the list of names opens only after the key.
    #[test]
    fn up_and_down_go_on_from_what_is_selected() {
        let mut app = with_people();
        edit(&mut app, "@al\nsecond", 3);
        assert!(app.completion_open(), "a cursor there opens the list");
        edit(&mut app, "@al\nsecond", 10);
        assert!(!app.completion_open());
        assert!(press_on(&mut app, KeyCode::Down, NONE, (0, 3)));
        assert_eq!(holds(&app), at("@al\nsecond", 7), "in the second row");

        edit(&mut app, "first\n@al foo", 13);
        assert!(!app.completion_open());
        assert!(press_on(&mut app, KeyCode::Up, NONE, (9, 13)));
        assert_eq!(holds(&app), at("first\n@al foo", 3), "in the first row");
        // In the first row the key goes to its start, and not on to the messages.
        edit(&mut app, "one two", 7);
        assert!(press_on(&mut app, KeyCode::Up, NONE, (4, 7)));
        assert_eq!((holds(&app), app.focus), (at("one two", 4), Pane::Composer));
    }

    #[test]
    fn a_list_of_names_keeps_the_arrows() {
        let mut app = with_people();
        let text = "one @al";
        for code in [KeyCode::Down, KeyCode::Up] {
            assert!(!press_on(&mut app, code, NONE, (0, 3)));
            assert_eq!(holds(&app), at(text, text.len()));
        }
        assert!(app.completion_open());
    }

    /// What is selected in the message box is of no matter while something is over it.
    #[test]
    fn nothing_is_deleted_under_a_window() {
        let mut app = with_selected();
        app.modal = Some(Modal::Toast(crate::modal::ToastPopup::new("Over it")));
        assert!(!app.delete_selected());
        app.modal = None;
        app.help_open = true;
        assert!(!app.leave_selected(true));
        app.help_open = false;
        assert!(app.delete_selected());
        assert_eq!(app.composer.text(), "old  kept here");
    }

    #[test]
    fn a_mention_put_in_for_selected_text_is_marked_where_it_is() {
        let mut app = with_selected();
        app.mention_user_in_composer("@bob:example.org", "Bob Ross");
        let text = app.composer.text().to_owned();
        assert_eq!(text, "old Bob Ross kept here");
        let marks: Vec<_> = app.complete.marks.iter().map(|mark| mark.at).collect();
        assert_eq!(marks, [Some(4)]);
    }
}
