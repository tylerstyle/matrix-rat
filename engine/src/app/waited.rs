//! What still waited to be sent when an earlier session ended for good. The worker has put its
//! texts into the store as drafts (`matrix::waited`); once there are rooms to name, the user is
//! told, once.

use std::time::Duration;

use super::App;
use super::rooms::TELL_LATER_MAX;
use crate::matrix::{MatrixCmd, UNNAMED_ROOM, Unsent, Waited};
use crate::modal::Modal;
use crate::model::Room;
use crate::text::join_and;
use crate::time::Instant;

/// The most rooms that are named.
const NAMED: usize = 3;
/// The most of a room's name, in columns.
const NAME: usize = 40;
/// So long it waits for those to be listed with their names: the server sends a long list bit
/// by bit.
const LISTED: Duration = Duration::from_secs(10);

/// What was not told yet, and when it came; then what was said, until it was on the screen.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ToTell {
    pub(super) waits: Option<(Waited, Instant)>,
    /// The store has noted it.
    noted: bool,
    said: Option<Said>,
}

#[derive(PartialEq)]
struct Said {
    text: String,
    /// The store has it noted, and says it again until it hears that the user knows.
    noted: bool,
    /// In a window that stays, which may have to wait for its turn ([`App::tell_until_read`]).
    until_read: bool,
    drawn: bool,
}

/// Hand-written: it names rooms.
impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Said")
            .field("until_read", &self.until_read)
            .field("drawn", &self.drawn)
            .finish_non_exhaustive()
    }
}

impl ToTell {
    /// Whether something waits to be told, or to be read.
    pub(super) fn is_busy(&self) -> bool {
        self.waits.is_some() || self.said.is_some()
    }
}

impl App {
    /// The worker says what its store has noted.
    pub(super) fn on_waited(&mut self, mut waited: Waited) {
        self.ended.worker_has_told();
        // (With what it could not note.)
        if let Some(me) = &self.user_id {
            waited.unsent.add(&self.ended.of(me));
        }
        self.waited.noted = true;
        if waited.is_empty() {
            // There is nothing to see. The worker is answered all the same, once the drafts
            // file is done with ([`Self::waited_tick`]).
            self.waited.said = Some(Said {
                text: String::new(),
                noted: true,
                until_read: false,
                drawn: true,
            });
            return;
        }
        self.waited.waits = Some((waited, Instant::now()));
        self.tell_waited();
    }

    /// The same of what no store has noted.
    pub(super) fn tell_unnoted(&mut self, unsent: Unsent) {
        let waited = Waited {
            unsent,
            ..Waited::default()
        };
        self.waited.noted = false;
        self.waited.waits = Some((waited, Instant::now()));
        self.tell_waited();
    }

    /// Tells what waited, once the rooms to name are listed. It stays until it is read if not
    /// all of it came back, or if the status line has no place for all of it
    /// ([`Self::notice_is_drawn`]).
    pub(super) fn tell_waited(&mut self) {
        let named = |room: &Room| room.name != UNNAMED_ROOM;
        let listed = |id: &str| self.rooms.iter().any(|room| room.id == id && named(room));
        let ready = |(waited, since): &mut (Waited, Instant)| {
            let mut named = waited.rooms.iter().take(NAMED);
            named.all(|(id, _)| listed(id)) || since.elapsed() >= LISTED
        };
        let Some((waited, _)) = self.waited.waits.take_if(ready) else {
            return;
        };
        let words = words(&waited, |id| {
            let room = self.rooms.iter().find(|room| room.id == id)?;
            // (Else what is not shown counts for its width.)
            let name = crate::text::sanitize_line(&room.name);
            Some(crate::text::truncate(&name, NAME))
        });
        // (As it will be shown.)
        let text = crate::text::sanitize_line(&words);
        let until_read = !waited.unsent.is_empty();
        // (What was said before and is still to be shown is a part of this.)
        if let Some(before) = self.waited.said.take().filter(|said| !said.drawn) {
            self.tell_later.retain(|other| *other != before.text);
        }
        match until_read {
            false => self.show_toast(text.as_str()),
            true => self.tell_until_read(&text),
        }
        self.waited.said = Some(Said {
            text,
            noted: self.waited.noted,
            until_read,
            drawn: false,
        });
    }

    /// A frame is drawn, with whatever notice there is.
    pub(crate) fn notice_is_drawn(&mut self) {
        let Some(said) = &mut self.waited.said else {
            return;
        };
        let there = match (&self.modal, &self.toast) {
            (Some(Modal::Toast(popup)), _) if said.until_read => popup.text == said.text,
            (_, Some((toast, _))) if !said.until_read => *toast == said.text,
            _ => false,
        };
        // Cut off, the line does not come to what became of them, nor where they are: the next
        // tick sees to a window.
        if there && !said.until_read && self.toast_truncated {
            said.until_read = true;
            return;
        }
        if there && !said.drawn {
            said.drawn = true;
            // Not before: a session that ends until then has it still to tell, with its own.
            if let Some(me) = &self.user_id {
                self.ended.take(me);
            }
        }
    }

    /// Every tick. Once the user could see it, no start says it again. (Is it not shown in this
    /// run, for the app ends before its turn has come, the next one says it.) From then on no
    /// start knows either where drafts came back, so the drafts file has to be done with: a text
    /// in there may be older than what came back, and would take its place.
    pub(super) fn waited_tick(&mut self) {
        self.tell_waited();
        let Some(said) = &self.waited.said else {
            return;
        };
        if said.drawn {
            if !said.noted {
                self.waited.said = None;
            } else if self.offline_drafts.file_is_settled() {
                self.waited.said = None;
                self.send_matrix(MatrixCmd::WaitedTold);
            }
            return;
        }
        // Something else may have come in its place before a frame was drawn.
        let text = said.text.clone();
        if !said.until_read {
            if self.toast.as_ref().is_none_or(|(toast, _)| *toast != text) {
                self.show_toast(text);
            }
            return;
        }
        let there = matches!(&self.modal, Some(Modal::Toast(popup)) if popup.text == text)
            || self.tell_later.contains(&text);
        // (With so many others waiting it would push one of them out.)
        if !there && self.tell_later.len() < TELL_LATER_MAX {
            // (The line that was cut off, if it is that: beside the window it says nothing.)
            self.toast.take_if(|(toast, _)| *toast == text);
            self.tell_until_read(&text);
        }
    }
}

fn words(waited: &Waited, name: impl Fn(&str) -> Option<String>) -> String {
    let when = match waited.earlier {
        true => "when an earlier session ended",
        false => "when the session ended",
    };
    let here = waited.rooms.iter().map(|(_, texts)| texts).sum::<usize>();
    let texts = here.saturating_add(waited.gone);
    let mut said = String::new();
    if texts > 0 {
        said = match texts {
            1 => format!("A message was still waiting {when}"),
            n => format!("{n} messages were still waiting {when}"),
        };
        if here > 0 {
            let place = places(waited, name);
            said.push_str(&match (here, waited.gone) {
                (1, 0) => format!(": it is back as a draft in {place}."),
                (_, 0) => format!(": they are back as drafts in {place}."),
                (1, _) => format!(": one is back as a draft in {place}."),
                (n, _) => format!(": {n} are back as drafts in {place}."),
            });
            said.push_str(&match waited.gone {
                0 => String::new(),
                1 => " One is for a room you are not in any more: its draft is there if you join \
                      again."
                    .to_owned(),
                n => format!(
                    " {n} are for rooms you are not in any more: their drafts are there if you \
                     join again."
                ),
            });
        } else {
            said.push_str(match texts {
                1 => {
                    ", for a room you are not in any more: it is there as a draft if you join again."
                }
                _ => {
                    ", for rooms you are not in any more: they are there as drafts if you join \
                     again."
                }
            });
        }
    }
    if !waited.unsent.is_empty() {
        let left = unsent(&waited.unsent);
        said = match said.is_empty() {
            true => format!("Still waiting {when}, and not sent: {left}."),
            false => format!("{said} Not sent: {left}."),
        };
    }
    said
}

/// The rooms by their names, as far as they are listed yet.
fn places(waited: &Waited, name: impl Fn(&str) -> Option<String>) -> String {
    let count = waited.rooms.len();
    let first = waited.rooms.iter().take(NAMED);
    let names: Option<Vec<String>> = first.map(|(id, _)| name(id)).collect();
    match (names.as_deref(), count) {
        (None, 1) => "1 room".to_owned(),
        (Some(names), n) if n <= NAMED => join_and(names),
        (Some(names), n) => format!("{} and {} more", names.join(", "), n - names.len()),
        (None, n) => format!("{n} rooms"),
    }
}

fn unsent(unsent: &Unsent) -> String {
    // Every field is named, so that a new one is not left out.
    let Unsent {
        voice,
        files,
        changes,
        deletions,
        reactions,
        votes,
        polls,
        stickers,
        others,
        texts,
    } = *unsent;
    [
        (voice, "voice message", "voice messages"),
        (files, "file", "files"),
        (changes, "change", "changes"),
        (deletions, "deletion", "deletions"),
        (reactions, "reaction", "reactions"),
        (votes, "vote", "votes"),
        (polls, "poll", "polls"),
        (stickers, "sticker", "stickers"),
        (
            texts,
            "message there was no room for (the old store still has it)",
            "messages there was no room for (the old store still has them)",
        ),
        (others, "other thing", "other things"),
    ]
    .into_iter()
    .filter(|(count, _, _)| *count > 0)
    .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
    .collect::<Vec<_>>()
    .join(", ")
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::app::drafts::PendingDraft;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomSummary};

    fn app() -> (App, UnboundedReceiver<MatrixCmd>) {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 80, 24);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".into(),
        });
        app.no_pending_drafts_file("@alice:x");
        app.toast = None;
        (app, commands)
    }

    fn room(id: &str, name: &str) -> RoomSummary {
        RoomSummary {
            name: name.to_owned(),
            ..crate::app::drafts::late::listed(id)
        }
    }

    /// A frame, and the tick after it.
    fn frame(app: &mut App) {
        frame_of(app, 80, 24);
    }

    fn frame_of(app: &mut App, columns: u16, rows: u16) {
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        app.on_tick();
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text)
    }

    /// How often the worker was told that the user knows.
    fn told(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
        let all = std::iter::from_fn(|| commands.try_recv().ok());
        all.filter(|command| matches!(command, MatrixCmd::WaitedTold))
            .count()
    }

    fn in_rooms(rooms: &[(&str, usize)]) -> Waited {
        Waited {
            rooms: rooms
                .iter()
                .map(|(id, texts)| ((*id).to_owned(), *texts))
                .collect(),
            ..Waited::default()
        }
    }

    /// The rooms are named, so it waits for them; and it is said once.
    #[test]
    fn what_waited_is_told_once_there_are_rooms_to_name() {
        let (mut app, mut commands) = app();
        app.on_matrix(MatrixEvent::Waited(in_rooms(&[("!a", 1), ("!b", 2)])));
        // The server sends a long list bit by bit.
        for unnamed in [vec![], vec![room("!b", UNNAMED_ROOM)]] {
            let ann = vec![room("!a", "Ann")];
            app.on_matrix(MatrixEvent::Rooms([ann, unnamed].concat()));
            app.on_tick();
            assert_eq!((toast(&app), told(&mut commands)), ("", 0));
        }
        let rooms = || vec![room("!a", "Ann"), room("!b", "The\u{202e} club")];
        app.on_matrix(MatrixEvent::Rooms(rooms()));
        assert_eq!(
            toast(&app),
            "3 messages were still waiting when the session ended: they are back as drafts in \
             Ann and The club."
        );
        assert!(app.modal.is_none());
        // Something else is said before a frame was drawn: so nobody has seen it.
        app.show_toast("Copied");
        app.on_tick();
        assert!(toast(&app).starts_with("3 messages"));
        assert_eq!(told(&mut commands), 0);
        frame(&mut app);
        assert_eq!(told(&mut commands), 1);
        app.toast = None;
        app.on_matrix(MatrixEvent::Rooms(rooms()));
        frame(&mut app);
        assert_eq!((toast(&app), told(&mut commands)), ("", 0));
    }

    /// Only drafts came back: that is nothing to say, but the worker has to hear that the app
    /// knows where they are.
    #[test]
    fn of_drafts_alone_nothing_is_said_and_the_worker_is_answered_once() {
        let (mut app, mut commands) = app();
        app.on_matrix(MatrixEvent::Rooms(vec![room("!a", "Ann")]));
        app.on_matrix(MatrixEvent::Waited(Waited::default()));
        assert_eq!((toast(&app), app.modal.is_none()), ("", true));
        app.on_tick();
        assert_eq!(told(&mut commands), 1);
        frame(&mut app);
        assert_eq!((toast(&app), app.modal.is_none()), ("", true));
        assert_eq!(told(&mut commands), 0);
    }

    /// A start that does not hear of it any more goes by the drafts file as it is then. So as long
    /// as that is not read, or its text would take the place of what came back, the next start
    /// has to hear of it.
    #[test]
    fn what_waited_is_not_told_before_the_drafts_file_is_done_with() {
        for in_file in [None, Some(false), Some(true)] {
            let (mut app, mut commands) = app();
            app.offline_drafts.file_due_for("@alice:x");
            app.on_matrix(MatrixEvent::DraftsCameBack {
                places: Some(vec![("!a".to_owned(), None)]),
                note: Some(1),
            });
            app.on_matrix(MatrixEvent::Rooms(vec![room("!a", "Ann")]));
            app.on_matrix(MatrixEvent::Waited(in_rooms(&[("!a", 1)])));
            frame(&mut app);
            frame(&mut app);
            assert_eq!(told(&mut commands), 0, "{in_file:?}: it is not read");
            match in_file {
                None => app.no_pending_drafts_file("@alice:x"),
                Some(below_stored) => {
                    let draft = PendingDraft {
                        room_id: "!a".to_owned(),
                        thread: None,
                        text: "of the file".to_owned(),
                        below_stored,
                    };
                    assert!(app.restore_and_flush_pending_drafts("@alice:x", vec![draft]));
                }
            }
            if in_file == Some(false) {
                frame(&mut app);
                assert_eq!(told(&mut commands), 0, "it says that it replaces the draft");
                let left = app.take_pending_drafts_left().unwrap();
                assert!(left.drafts.iter().all(|draft| draft.below_stored));
                frame(&mut app);
                assert_eq!(told(&mut commands), 0, "that is being written");
                // (The shell asks again once it is.)
                assert!(app.take_pending_drafts_left().is_none());
            }
            assert!(toast(&app).starts_with("A message"));
            app.toast = None;
            app.on_tick();
            assert_eq!(told(&mut commands), 1, "{in_file:?}");
            assert_eq!(toast(&app), "", "{in_file:?}: it is not shown again");
        }
    }

    /// It does not wait for ever for one that is not listed.
    #[test]
    fn what_waited_is_told_without_names_after_a_while() {
        let (mut app, mut commands) = app();
        app.on_matrix(MatrixEvent::Waited(in_rooms(&[("!a", 1), ("!b", 2)])));
        app.on_matrix(MatrixEvent::Rooms(vec![room("!a", "Ann")]));
        let Some((_, since)) = &mut app.waited.waits else {
            panic!("it waits");
        };
        *since = since.checked_sub(LISTED).unwrap();
        app.on_tick();
        assert_eq!(
            toast(&app),
            "3 messages were still waiting when the session ended: they are back as drafts in 2 \
             rooms."
        );
        frame(&mut app);
        assert_eq!(told(&mut commands), 1);
    }

    /// On a phone the line is cut off before it says that they are drafts now, and where: so it
    /// comes in a window, at once or after the one that is open, and is told with that.
    #[test]
    fn what_waited_is_told_in_a_window_where_the_line_is_cut_off() {
        for another_is_open in [false, true] {
            let (mut app, mut commands) = app();
            app.screen = ratatui::layout::Rect::new(0, 0, 41, 30);
            app.help_open = another_is_open;
            app.on_matrix(MatrixEvent::Waited(in_rooms(&[("!a", 1), ("!b", 2)])));
            app.on_matrix(MatrixEvent::Rooms(vec![
                room("!a", "Ann"),
                room("!b", "Bob"),
            ]));
            let text = "3 messages were still waiting when the session ended: they are back as \
                        drafts in Ann and Bob.";
            assert_eq!(toast(&app), text);
            frame_of(&mut app, 41, 30);
            if another_is_open {
                assert!(app.modal.is_none());
                assert_eq!(toast(&app), text, "announced");
                frame_of(&mut app, 41, 30);
                app.help_open = false;
                app.on_tick();
            } else {
                assert_eq!(toast(&app), "", "the window has all of it");
            }
            let Some(Modal::Toast(popup)) = &app.modal else {
                panic!("a window, with another one open: {another_is_open}");
            };
            assert_eq!(popup.text, text);
            assert_eq!(told(&mut commands), 0, "it was not on the screen yet");
            frame_of(&mut app, 41, 30);
            assert_eq!(told(&mut commands), 1);
            app.modal = None;
            app.toast = None;
            frame_of(&mut app, 41, 30);
            assert!(app.modal.is_none() && app.toast.is_none(), "once");
            assert_eq!(told(&mut commands), 0);
        }
    }

    /// Where something did not come back, it stays on the screen until the user has read it.
    #[test]
    fn what_did_not_come_back_is_told_until_it_is_read() {
        let (mut app, mut commands) = app();
        let unsent = Unsent {
            files: 1,
            changes: 2,
            ..Unsent::default()
        };
        let waited = Waited {
            unsent,
            ..Waited::default()
        };
        // Another window is open, whose place it does not take. Until it has its own, nobody has
        // read it: should the app end before, the next start says it.
        app.help_open = true;
        app.on_matrix(MatrixEvent::Waited(waited.clone()));
        frame(&mut app);
        frame(&mut app);
        assert!(app.modal.is_none());
        assert_eq!(told(&mut commands), 0);
        app.help_open = false;
        app.on_tick();
        let Some(Modal::Toast(popup)) = &app.modal else {
            panic!("a window");
        };
        assert_eq!(
            popup.text,
            "Still waiting when the session ended, and not sent: 1 file, 2 changes."
        );
        assert_eq!(told(&mut commands), 0);
        frame(&mut app);
        assert_eq!(told(&mut commands), 1);
        frame(&mut app);
        assert_eq!(told(&mut commands), 0);

        // The session ends before its turn: nothing is claimed.
        app.modal = None;
        app.help_open = true;
        app.on_matrix(MatrixEvent::Waited(waited));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.help_open = false;
        frame(&mut app);
        assert_eq!(told(&mut commands), 0);
    }

    /// Something else may come in its place before a frame was drawn: nobody has seen it then,
    /// and it comes again. It pushes out nothing else that is to be read.
    #[test]
    fn what_did_not_come_back_comes_again_if_nobody_could_see_it() {
        const TEXT: &str = "Still waiting when the session ended, and not sent: 1 file.";
        let unsent = Unsent {
            files: 1,
            ..Unsent::default()
        };
        let waited = Waited {
            unsent,
            ..Waited::default()
        };
        let note = |app: &App| match &app.modal {
            Some(Modal::Toast(popup)) => popup.text.clone(),
            _ => String::new(),
        };

        // Another window takes the place of its own.
        let (mut app, mut commands) = app();
        app.on_matrix(MatrixEvent::Waited(waited.clone()));
        assert_eq!(note(&app), TEXT);
        app.modal = None;
        app.tell_until_read("another");
        assert_eq!(note(&app), "another");
        frame(&mut app);
        frame(&mut app);
        assert_eq!((note(&app).as_str(), told(&mut commands)), ("another", 0));
        app.modal = None;
        app.on_tick();
        assert_eq!(note(&app), TEXT);
        frame(&mut app);
        assert_eq!(told(&mut commands), 1);
        app.modal = None;
        frame(&mut app);
        assert_eq!((note(&app).as_str(), told(&mut commands)), ("", 0));

        // So many others wait that it is pushed out.
        app.help_open = true;
        app.on_matrix(MatrixEvent::Waited(waited));
        let others: Vec<String> = (0..TELL_LATER_MAX).map(|n| format!("other {n}")).collect();
        for other in &others {
            app.tell_until_read(other);
        }
        assert!(!app.tell_later.iter().any(|text| text == TEXT));
        frame(&mut app);
        app.help_open = false;
        let mut read = Vec::new();
        for _ in 0..TELL_LATER_MAX + 1 {
            assert_eq!(told(&mut commands), 0, "{read:?}");
            app.on_tick();
            read.push(note(&app));
            frame(&mut app);
            app.modal = None;
        }
        assert_eq!(read[..TELL_LATER_MAX], others);
        assert_eq!(read[TELL_LATER_MAX], TEXT);
        assert_eq!(told(&mut commands), 1);
    }

    /// What a name has in it that is not shown takes nothing of the room for the name.
    #[test]
    fn a_name_is_cut_by_what_is_shown_of_it() {
        let (mut app, _commands) = app();
        let hidden = "\u{202e}\u{7}".repeat(NAME);
        app.on_matrix(MatrixEvent::Rooms(vec![room(
            "!a",
            &format!("{hidden}Ann"),
        )]));
        app.on_matrix(MatrixEvent::Waited(in_rooms(&[("!a", 1)])));
        assert!(
            toast(&app).ends_with("it is back as a draft in Ann."),
            "{}",
            toast(&app)
        );
    }

    /// It names rooms, and nothing prints them.
    #[test]
    fn the_debug_output_of_what_is_to_be_told_names_no_room() {
        let (mut app, _commands) = app();
        app.on_matrix(MatrixEvent::Rooms(vec![room("!a", "Ann's secret")]));
        app.on_matrix(MatrixEvent::Waited(in_rooms(&[("!a", 1)])));
        assert!(app.waited.said.is_some());
        let printed = format!("{:?}", app.waited);
        assert!(!printed.contains("secret"), "{printed}");
    }

    #[test]
    fn what_waited_is_told_in_plain_words() {
        let name = |id: &str| (id != "!late").then(|| id[1..].to_owned());
        let some = |rooms: &[(&str, usize)], gone| Waited {
            gone,
            ..in_rooms(rooms)
        };
        for (waited, text) in [
            (
                some(&[("!a", 1)], 0),
                "A message was still waiting when the session ended: it is back as a draft in a.",
            ),
            (
                some(&[("!a", 2)], 0),
                "2 messages were still waiting when the session ended: they are back as drafts in \
                 a.",
            ),
            (
                some(&[("!a", 1), ("!b", 1), ("!c", 1)], 0),
                "3 messages were still waiting when the session ended: they are back as drafts in \
                 a, b and c.",
            ),
            (
                some(
                    &[("!a", 1), ("!b", 1), ("!c", 1), ("!d", 1), ("!late", 1)],
                    0,
                ),
                "5 messages were still waiting when the session ended: they are back as drafts in \
                 a, b, c and 2 more.",
            ),
            // One that is not listed yet has no name.
            (
                some(&[("!a", 1), ("!late", 1)], 0),
                "2 messages were still waiting when the session ended: they are back as drafts in \
                 2 rooms.",
            ),
            (
                some(&[("!a", 1)], 1),
                "2 messages were still waiting when the session ended: one is back as a draft in \
                 a. One is for a room you are not in any more: its draft is there if you join \
                 again.",
            ),
            (
                some(&[("!a", 2)], 2),
                "4 messages were still waiting when the session ended: 2 are back as drafts in a. \
                 2 are for rooms you are not in any more: their drafts are there if you join \
                 again.",
            ),
            (
                some(&[], 1),
                "A message was still waiting when the session ended, for a room you are not in \
                 any more: it is there as a draft if you join again.",
            ),
            (
                Waited {
                    earlier: true,
                    unsent: Unsent {
                        files: 2,
                        deletions: 1,
                        votes: 1,
                        texts: 1,
                        ..Unsent::default()
                    },
                    ..some(&[("!a", 1)], 0)
                },
                "A message was still waiting when an earlier session ended: it is back as a draft \
                 in a. Not sent: 2 files, 1 deletion, 1 vote, 1 message there was no room for (the \
                 old store still has it).",
            ),
        ] {
            assert_eq!(words(&waited, name), text);
        }
    }
}
