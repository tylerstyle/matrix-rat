//! The stored draft of a conversation comes after the user has done something there: tests
//! with a store that does what the worker does (`matrix::drafts`), so that they see what is
//! left in it whatever comes first.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::{App, ComposeMode, PendingDraft, Scope};
use crate::action::{Action, Pane};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, below_stored};
use crate::model::{ItemRef, Message};
use crate::platform::Platform;

const ME: &str = "@alice:x";
const OLD: &str = "the old draft";

/// The worker's store, as far as drafts go.
#[derive(Default)]
struct Store {
    held: HashMap<Scope, String>,
    /// What it held for a conversation before anything was written there in this session.
    first: HashMap<Scope, String>,
}

impl Store {
    fn first(&mut self, scope: &Scope) -> String {
        let held = self.held.get(scope).cloned().unwrap_or_default();
        self.first.entry(scope.clone()).or_insert(held).clone()
    }

    fn save(&mut self, scope: Scope, text: String, below: bool) {
        let text = if below {
            below_stored(&self.first(&scope), &text)
        } else {
            self.first.remove(&scope);
            text
        };
        self.held.insert(scope, text);
    }

    fn held(&self, scope: &Scope) -> &str {
        self.held.get(scope).map_or("", String::as_str)
    }
}

/// The app and its worker.
struct Run {
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,
    store: Store,
    /// The messages sent so far.
    sent: Vec<String>,
    /// The conversation it is about.
    scope: Scope,
}

fn listed(id: &str) -> crate::matrix::RoomSummary {
    crate::matrix::RoomSummary {
        id: id.to_owned(),
        name: id.to_owned(),
        category: crate::matrix::RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }
}

impl Run {
    /// Room `!a:x` is open, or a thread in it, for which the store holds `OLD`; nobody was
    /// told yet.
    fn new(thread: bool) -> Self {
        let thread = thread.then(|| "$e0".to_owned());
        let scope = ("!a:x".to_owned(), thread);
        let store = Store {
            held: [(scope.clone(), OLD.to_owned())].into(),
            ..Store::default()
        };
        Self::on(store, scope)
    }

    /// A start with `store`.
    fn on(store: Store, scope: Scope) -> Self {
        let (handle, commands) = MatrixHandle::for_test();
        let app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        let mut run = Self {
            app,
            commands,
            store,
            sent: Vec::new(),
            scope,
        };
        run.app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        run.log_in();
        run
    }

    fn log_in(&mut self) {
        self.app.on_matrix(MatrixEvent::LoggedIn {
            user_id: ME.to_owned(),
        });
        self.app
            .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
        let message = |n: usize, own: bool| Message {
            id: n.to_string(),
            item: Some(ItemRef::Event(format!("$e{n}"))),
            sender: if own { "me" } else { "ann" }.to_owned(),
            body: format!("line {n}"),
            own,
            ..Message::default()
        };
        self.app.rooms[0].messages = vec![message(0, false), message(1, true)];
        if self.scope.1.is_some() {
            self.app.open_thread(0);
        }
        self.app.perform(Action::Focus(Pane::Composer));
        self.app.after_a_pause();
    }

    /// The worker does what it was asked for: drafts are stored, messages sent.
    fn work(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            let (thread, command) = match command {
                MatrixCmd::InThread { root, command } => (Some(root), *command),
                command => (None, command),
            };
            match command {
                MatrixCmd::SaveDraft {
                    room_id,
                    text,
                    below_stored,
                } => self.store.save((room_id, thread), text, below_stored),
                MatrixCmd::Send { send, message, .. } => {
                    let Outgoing::Text { plain, .. } = message else {
                        panic!("a text was sent");
                    };
                    self.sent.push(plain);
                    self.app.on_matrix(MatrixEvent::TextQueued(send));
                }
                MatrixCmd::Edit { message, .. } => {
                    let Outgoing::Text { plain, .. } = message else {
                        panic!("a text was sent");
                    };
                    self.sent.push(plain);
                }
                _ => {}
            }
        }
    }

    /// The worker's answer, with what it does after it.
    fn answer(&mut self) {
        let text = self.store.first(&self.scope);
        self.app.on_matrix(MatrixEvent::Draft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text,
        });
        self.work();
    }

    /// The user does nothing for a moment.
    fn pause(&mut self) {
        self.app.after_a_pause();
        self.app.save_idle_draft(Duration::ZERO);
        self.work();
    }

    fn key(&mut self, code: KeyCode) {
        self.app
            .on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// Ctrl-C, which empties the composer.
    fn clear(&mut self) {
        self.app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
    }

    fn composer(&self) -> &str {
        self.app.composer.text()
    }

    fn held(&self) -> &str {
        self.store.held(&self.scope)
    }

    /// Quits, and starts again: the draft of the conversation as it is shown then.
    fn after_a_restart(mut self) -> String {
        // The answers to what was sent are waited for (`wait_for_text_answers`).
        self.work();
        self.app.shut_down_worker();
        self.work();
        let mut store = self.store;
        store.first.clear();
        let mut next = Self::on(store, self.scope);
        next.answer();
        next.composer().to_owned()
    }

    fn crash(&mut self) {
        self.app.on_worker_crashed(true);
        self.store.first.clear();
    }

    /// The worker is there again, with the session of before.
    fn worker_is_back(&mut self) {
        let (handle, commands) = MatrixHandle::for_test();
        self.app.attach_worker(handle);
        self.commands = commands;
        self.app.on_matrix(MatrixEvent::LoggedIn {
            user_id: ME.to_owned(),
        });
        self.work();
    }

    /// The session has to be confirmed with the password, and is.
    fn soft_logout(&mut self) {
        self.app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: ME.into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        self.work();
        self.store.first.clear();
        self.app.modal = None;
        self.log_in();
        self.work();
    }
}

/// What the user does before the answer, and what of it is a draft after that.
struct Way {
    name: &'static str,
    does: fn(&mut Run),
    written: &'static str,
    sent: &'static [&'static str],
}

/// The four ways a stored draft was lost.
const WAYS: [Way; 5] = [
    Way {
        name: "a command is typed and run",
        does: |run| {
            run.type_text("/poll Lunch?");
            run.key(KeyCode::Enter);
            assert!(run.app.modal.is_some(), "the poll is being written");
            run.app.modal = None;
        },
        written: "",
        sent: &[],
    },
    Way {
        name: "a file is asked for with a command (in the browser)",
        does: |run| {
            run.app.set_platform(Platform::Browser);
            run.type_text("/upload ");
            run.key(KeyCode::Enter);
        },
        written: "",
        sent: &[],
    },
    Way {
        name: "a letter is typed and deleted",
        does: |run| {
            run.type_text("x");
            run.key(KeyCode::Backspace);
        },
        written: "",
        sent: &[],
    },
    Way {
        name: "a text is typed",
        does: |run| run.type_text("a new one"),
        written: "a new one",
        sent: &[],
    },
    Way {
        name: "a message is typed and sent",
        does: |run| {
            run.type_text("hello");
            run.key(KeyCode::Enter);
        },
        written: "",
        sent: &["hello"],
    },
];

impl Way {
    /// What is the draft of the conversation in the end.
    fn left(&self) -> String {
        below_stored(OLD, self.written)
    }
}

/// Whatever the user does before the stored draft comes, it is still there after that: above
/// what they wrote, or alone in the composer, and in the store as it is there; also at the
/// next start. In a room as in a thread.
#[test]
fn whatever_is_done_before_the_stored_draft_comes_it_is_still_there() {
    for thread in [false, true] {
        for way in &WAYS {
            // The pauses before and after the answer in which a draft is stored.
            for (before, after) in [(false, true), (true, true), (true, false)] {
                let said = format!("{}, thread: {thread}, stored: {before} {after}", way.name);
                let mut run = Run::new(thread);
                (way.does)(&mut run);
                if before {
                    run.pause();
                    assert!(run.held().contains(OLD), "{said}: {}", run.held());
                }
                run.answer();
                assert_eq!(run.composer(), way.left(), "{said}");
                if after {
                    run.pause();
                    assert_eq!(run.held(), way.left(), "{said}");
                }
                assert_eq!(run.sent, way.sent, "{said}");
                assert_eq!(run.after_a_restart(), way.left(), "{said}");
            }
        }
    }
}

/// The answer never comes: the user quits, or leaves the conversation and it comes then.
#[test]
fn a_conversation_left_before_its_stored_draft_comes_keeps_it() {
    for thread in [false, true] {
        for way in &WAYS {
            let said = format!("{}, thread: {thread}", way.name);
            let mut run = Run::new(thread);
            (way.does)(&mut run);
            assert_eq!(run.after_a_restart(), way.left(), "{said}: quit");

            let mut run = Run::new(thread);
            (way.does)(&mut run);
            run.app.perform(Action::OpenRoom(1));
            run.work();
            run.answer();
            assert_eq!(
                run.composer(),
                "",
                "{said}: it is not for the room open now"
            );
            assert_eq!(run.held(), way.left(), "{said}: left");
            run.app.perform(Action::OpenRoom(0));
            if thread {
                run.app.open_thread(0);
            }
            assert_eq!(run.composer(), way.left(), "{said}: opened again");
            // Told once: opened a second time it is what is here.
            run.answer();
            assert_eq!(run.composer(), way.left(), "{said}: told again");
            assert_eq!(run.after_a_restart(), way.left(), "{said}: quit after that");
        }
    }
}

/// While an earlier message is being changed the stored draft waits behind that, above what
/// was written before, and is in the composer once the change is sent.
#[test]
fn a_stored_draft_that_comes_during_an_edit_is_there_after_it() {
    for written in ["", "mine"] {
        let mut run = Run::new(false);
        run.type_text(written);
        run.app.timeline.selected = Some(1);
        run.app.perform(Action::Edit);
        assert_eq!(run.app.compose_mode, ComposeMode::Edit(1));
        run.type_text(" changed");
        run.answer();
        assert_eq!(run.composer(), "line 1 changed");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["line 1 changed"]);
        assert_eq!(run.composer(), below_stored(OLD, written));
        assert_eq!(run.after_a_restart(), below_stored(OLD, written));
    }
}

/// Enter in the moment in which the stored draft comes sends what the user wrote, and
/// nothing else: the draft is in the composer after it.
#[test]
fn a_stored_draft_is_not_sent_by_an_enter_that_was_pressed_as_it_came() {
    // Typed without a stop, with letters after the answer as well.
    let mut run = Run::new(false);
    run.type_text("see you la");
    run.answer();
    run.type_text("ter");
    assert_eq!(run.composer(), format!("{OLD}\n\nsee you later"));
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["see you later"]);
    assert_eq!(run.composer(), OLD);
    // The key is held a moment too long.
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["see you later"]);
    // Seen, it goes as any draft does.
    run.pause();
    assert_eq!(run.held(), OLD);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["see you later", OLD]);
    assert_eq!(run.composer(), "");
    assert_eq!(run.held(), "");

    // The last key was a while ago as the answer came: Enter was on its way.
    let mut run = Run::new(false);
    run.type_text("yes");
    run.pause();
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["yes"]);
    assert_eq!(run.composer(), OLD);

    // Into a composer in which nothing was written yet.
    let mut run = Run::new(false);
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), OLD);
    // Typed in that moment, it is the message all the same.
    run.type_text("hi");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hi"]);
    assert_eq!(run.composer(), OLD);

    // Both were looked at: both go.
    let mut run = Run::new(false);
    run.type_text("and this");
    run.answer();
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [format!("{OLD}\n\nand this")]);
    assert_eq!(run.composer(), "");
    assert_eq!(run.held(), "");
}

/// So does an Enter pressed as a command ends: what was kept aside for it has just come.
#[test]
fn a_stored_draft_that_comes_back_after_a_command_is_not_sent_by_the_same_enter() {
    let mut run = Run::new(false);
    run.type_text("/poll Lunch");
    run.answer();
    assert_eq!(run.composer(), "/poll Lunch");
    run.pause();
    run.type_text("?");
    run.key(KeyCode::Enter);
    run.app.modal = None;
    assert_eq!(run.composer(), OLD);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), OLD);
}

/// With files attached Enter asks to look at the caption first, as where it changes while
/// they are read.
#[test]
fn a_stored_draft_does_not_become_the_caption_of_files_unseen() {
    let mut run = Run::new(false);
    run.app.attach_files(vec![crate::upload::Chosen {
        name: "notes.txt".to_owned(),
        size: 5,
        source: crate::upload::Source::Path("notes.txt".into()),
    }]);
    run.type_text("mine");
    run.answer();
    run.key(KeyCode::Enter);
    assert_eq!(run.app.attachments().len(), 1);
    assert_eq!(
        run.app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Press Enter again to send the files")
    );
    assert_eq!(run.composer(), format!("{OLD}\n\nmine"));
}

/// The key that empties the composer means what the user saw there.
#[test]
fn emptying_the_composer_as_the_stored_draft_comes_leaves_that() {
    let mut run = Run::new(false);
    run.type_text("mine");
    run.answer();
    run.clear();
    assert_eq!(run.composer(), OLD);
    run.app.after_a_pause();
    run.key(KeyCode::Left);
    run.clear();
    assert_eq!(run.composer(), "");
    run.pause();
    assert_eq!(run.held(), "");
}

/// A browser's text field in which a word is being composed holds the text without the
/// draft that came, and brings that with the next letter: it is written anew.
#[test]
fn a_field_of_the_shells_own_is_written_anew_when_a_stored_draft_comes() {
    let mut run = Run::new(false);
    run.app.on_event(InputEvent::Edit {
        text: "hel".to_owned(),
        cursor: 3,
    });
    let _ = run.app.take_field_stale();
    run.app
        .on_matrix(MatrixEvent::Sync(crate::matrix::SyncStatus::Synced));
    assert!(!run.app.take_field_stale(), "nothing changed there");
    run.answer();
    assert!(run.app.take_field_stale());
    assert!(!run.app.take_field_stale(), "once");
}

/// The worker goes before it has answered, and with it what it was asked to store. Started
/// again it tells the draft, with or without what went below it, and it is there once.
#[test]
fn a_worker_restarted_before_the_stored_draft_came_loses_neither() {
    for stored in [false, true] {
        for more in ["", " and more"] {
            let mut run = Run::new(false);
            run.type_text("mine");
            run.app.save_idle_draft(Duration::ZERO);
            if stored {
                run.work();
                assert_eq!(run.held(), format!("{OLD}\n\nmine"));
            }
            run.crash();
            run.type_text(more);
            run.app.save_idle_draft(Duration::ZERO);
            run.worker_is_back();
            assert!(run.held().contains(OLD), "{}", run.held());
            run.answer();
            // Written on after the store had it, it is a text of its own there: the worker
            // that knew which part is the user's is gone. Twice is better than not at all.
            let both = match (stored, more) {
                (true, " and more") => format!("{OLD}\n\nmine\n\nmine and more"),
                _ => format!("{OLD}\n\nmine{more}"),
            };
            assert_eq!(run.composer(), both, "stored: {stored}");
            run.pause();
            assert_eq!(run.held(), both, "stored: {stored}");
        }
    }
}

/// Seen and deleted, it does not come back with a restarted worker, nor after the session
/// was confirmed again, whether the store had taken that or not.
#[test]
fn a_stored_draft_seen_and_deleted_stays_gone_over_a_restart_of_the_worker() {
    let seen_and_deleted = || {
        let mut run = Run::new(false);
        run.answer();
        assert_eq!(run.composer(), OLD);
        run.pause();
        run.key(KeyCode::Left);
        run.clear();
        run
    };
    let mut run = seen_and_deleted();
    run.crash();
    run.app.save_idle_draft(Duration::ZERO);
    run.worker_is_back();
    assert_eq!(run.held(), "");
    run.answer();
    assert_eq!(run.composer(), "");

    // Written over, and the session ends.
    let mut run = seen_and_deleted();
    run.type_text("new");
    run.soft_logout();
    run.answer();
    assert_eq!(run.composer(), "new");
    assert_eq!(run.held(), "new");
}

/// A session that ends (and is confirmed again) before the stored draft came: what was
/// written goes below it.
#[test]
fn a_session_confirmed_again_before_the_stored_draft_came_keeps_both() {
    let mut run = Run::new(false);
    run.type_text("mine");
    run.soft_logout();
    assert_eq!(run.held(), format!("{OLD}\n\nmine"));
    run.answer();
    assert_eq!(run.composer(), format!("{OLD}\n\nmine"));
    assert_eq!(run.after_a_restart(), format!("{OLD}\n\nmine"));
}

/// A draft stored a while before the session had to be confirmed again is shown after that.
/// Before, the composer was empty, and the store was emptied with it when the room was left.
#[test]
fn a_draft_stored_long_before_the_session_is_confirmed_again_is_shown() {
    let mut run = Run::new(false);
    run.answer();
    run.type_text("!");
    run.pause();
    let text = format!("{OLD}!");
    assert_eq!(run.held(), text);
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.soft_logout();
    run.answer();
    assert_eq!(run.composer(), text);
    run.app.perform(Action::OpenRoom(1));
    run.work();
    assert_eq!(run.held(), text);
}

/// Quit while the worker is down, before the stored draft came: the file written then says
/// that the text goes below what is stored, and the next start does that.
#[test]
fn a_drafts_file_written_before_the_stored_draft_came_goes_below_it() {
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    let file = run
        .app
        .take_unsaved_drafts_for_quit()
        .expect("the text is kept");
    let json = serde_json::to_string(&file).expect("it can be written");
    assert!(json.contains("below_stored"), "{json}");
    let drafts: Vec<PendingDraft> = serde_json::from_str::<super::PendingDraftsFile>(&json)
        .expect("and read")
        .drafts;

    // Read before the store has answered, or after.
    for answered in [false, true] {
        let store = Store {
            held: run.store.held.clone(),
            ..Store::default()
        };
        let mut next = Run::on(store, run.scope.clone());
        if answered {
            next.answer();
        }
        assert!(
            next.app
                .restore_and_flush_pending_drafts(ME, drafts.clone())
        );
        next.work();
        assert_eq!(next.held(), format!("{OLD}\n\nmine"), "{answered}");
        next.answer();
        assert_eq!(next.composer(), format!("{OLD}\n\nmine"), "{answered}");
        assert_eq!(next.after_a_restart(), format!("{OLD}\n\nmine"));
    }
}

/// One written with the stored draft in view replaces it, as before, and files of earlier
/// versions, which say nothing, are read so.
#[test]
fn a_drafts_file_written_with_the_stored_draft_in_view_replaces_it() {
    let mut run = Run::new(false);
    run.answer();
    run.crash();
    run.type_text(", longer");
    let file = run
        .app
        .take_unsaved_drafts_for_quit()
        .expect("the text is kept");
    let json = serde_json::to_string(&file).expect("it can be written");
    assert!(!json.contains("below_stored"), "{json}");
    let drafts = serde_json::from_str::<super::PendingDraftsFile>(&json)
        .expect("and read")
        .drafts;
    let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
    next.app.restore_and_flush_pending_drafts(ME, drafts);
    next.work();
    next.answer();
    let longer = format!("{OLD}, longer");
    assert_eq!(next.composer(), longer);
    assert_eq!(next.after_a_restart(), longer);
}
