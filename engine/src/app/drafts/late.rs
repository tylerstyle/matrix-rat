//! The stored draft of a conversation comes after the user has done something there: tests
//! with a store that does what the worker does (`matrix::drafts`), so that they see what is
//! left in it whatever comes first.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::{App, ComposeMode, PendingDraft, Scope};
use crate::action::{Action, Pane};
use crate::complete::MentionMark;
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{
    LastDraft, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget,
    below_stored,
};
use crate::model::{ItemRef, Message};
use crate::platform::Platform;

pub(super) const ME: &str = "@alice:x";
const OLD: &str = "the old draft";

/// The worker's store, as far as drafts go.
#[derive(Default)]
struct Store {
    held: HashMap<Scope, String>,
    /// What it held for a conversation before anything was written there in this session.
    first: HashMap<Scope, String>,
    /// It takes nothing (a full disk).
    full: bool,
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
    /// The captions of the files sent so far.
    captions: Vec<String>,
    /// The conversation it is about.
    scope: Scope,
}

pub(in crate::app) fn listed(id: &str) -> crate::matrix::RoomSummary {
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
            captions: Vec::new(),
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

    /// The worker does what it was asked for: drafts are stored, messages sent. Returns who
    /// was mentioned.
    fn work(&mut self) -> Vec<String> {
        let mut mentioned = Vec::new();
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
                    tell,
                } => {
                    if self.store.full || !["!a:x", "!b:x"].contains(&room_id.as_str()) {
                        self.app
                            .on_matrix(MatrixEvent::DraftNotSaved { room_id, thread });
                        continue;
                    }
                    let scope = (room_id.clone(), thread.clone());
                    self.store.save(scope, text, below_stored);
                    if tell {
                        self.app
                            .on_matrix(MatrixEvent::DraftSaved { room_id, thread });
                    }
                }
                MatrixCmd::Send { send, message, .. } => {
                    let Outgoing::Text {
                        plain, mentions, ..
                    } = message
                    else {
                        panic!("a text was sent");
                    };
                    self.sent.push(plain);
                    let users = mentions.into_iter().flat_map(|mentions| mentions.user_ids);
                    mentioned.extend(users.map(|user| user.to_string()));
                    self.app.on_matrix(MatrixEvent::TextQueued(send));
                }
                MatrixCmd::Edit { message, .. } => {
                    let Outgoing::Text { plain, .. } = message else {
                        panic!("a text was sent");
                    };
                    self.sent.push(plain);
                }
                MatrixCmd::SendFiles { send, caption, .. } => {
                    self.captions.push(match caption {
                        Some(Outgoing::Text { plain, .. }) => plain,
                        _ => String::new(),
                    });
                    self.app.on_matrix(MatrixEvent::FilesSent(send));
                }
                _ => {}
            }
        }
        mentioned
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

    /// The browser's text field has `text` now, with the caret at its end.
    fn field(&mut self, text: &str) {
        self.app.on_event(InputEvent::Edit {
            text: text.to_owned(),
            cursor: text.len(),
        });
    }

    /// Takes the last `n` characters away.
    fn take_back(&mut self, n: usize) {
        for _ in 0..n {
            self.key(KeyCode::Backspace);
        }
    }

    fn composer(&self) -> &str {
        self.app.composer.text()
    }

    /// The drafts file is read, in which an earlier run left `text` for the conversation.
    fn read_file(&mut self, text: &str, below_stored: bool) {
        let draft = PendingDraft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text: text.to_owned(),
            below_stored,
        };
        let merged = self.app.restore_and_flush_pending_drafts(ME, vec![draft]);
        assert!(merged);
    }

    /// Whether the drafts file is to be removed now.
    fn file_goes(&mut self) -> bool {
        let left = self.app.take_pending_drafts_left();
        left.is_some_and(|left| left.drafts.is_empty())
    }

    /// What a quit now writes into the drafts file for the conversation.
    fn quit_file(&mut self) -> Option<PendingDraft> {
        let file = self.app.take_unsaved_drafts_for_quit()?;
        file.drafts
            .into_iter()
            .find(|draft| (&draft.room_id, &draft.thread) == (&self.scope.0, &self.scope.1))
    }

    /// The app is closed without a worker, before it has read the drafts file, which has
    /// `texts` for the conversation. What it has after that.
    fn quit_before_the_file_is_read(&mut self, file: &[(&str, bool)]) -> Vec<(String, bool)> {
        let draft = |(text, below_stored): &(&str, bool)| PendingDraft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text: (*text).to_owned(),
            below_stored: *below_stored,
        };
        let mut file: Vec<PendingDraft> = file.iter().map(draft).collect();
        if let Some(owner) = self.app.pending_drafts_to_read_before_quit() {
            self.app.keep_unmerged_pending_drafts(&owner, file.clone());
        }
        if let Some(written) = self.app.take_unsaved_drafts_for_quit() {
            file = written.drafts;
        }
        if let Some(left) = self.app.take_pending_drafts_at_close() {
            file = left.drafts;
        }
        let each = file.into_iter().map(|it| (it.text, it.below_stored));
        each.collect()
    }

    /// The session has ended for good; the same account logs in again, which is a new device
    /// with an empty store.
    fn new_device(&mut self) {
        self.new_device_with("");
    }

    /// The same; what waited to be sent when the session ended is a draft in the new store,
    /// before the app hears of that (`matrix::waited`).
    fn new_device_with(&mut self, waited: &str) {
        self.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        self.app.modal = None;
        self.store.held.clear();
        self.store.first.clear();
        if !waited.is_empty() {
            self.store
                .held
                .insert(self.scope.clone(), waited.to_owned());
        }
        self.log_in();
        self.work();
    }

    /// What the worker is asked to write into the store of the session that has just ended.
    fn last_drafts(&mut self) -> Vec<LastDraft> {
        let mut last = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            if let MatrixCmd::KeepDrafts { user_id, drafts } = command {
                assert_eq!(user_id, ME);
                last.extend(drafts);
            }
        }
        last
    }

    /// The worker writes the last of the drafts into the store of the session that has just
    /// ended, and says so.
    fn keeps_the_last(&mut self) -> Vec<LastDraft> {
        let last = self.last_drafts();
        for draft in last.clone() {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let there = self.store.held(&scope).to_owned();
            let first = self.store.first.get(&scope).cloned().unwrap_or(there);
            self.store.held.insert(scope, draft.stored(&first));
        }
        self.store.first.clear();
        self.store.held.retain(|_, draft| !draft.is_empty());
        let places = last
            .iter()
            .map(|it| (it.room_id.clone(), it.thread.clone()));
        self.app.on_matrix(MatrixEvent::DraftsKept {
            user_id: ME.to_owned(),
            places: places.collect(),
        });
        last
    }

    /// The same account logs in again, on a new device: its store gets all drafts of the old one
    /// (`matrix::waited`).
    fn new_device_gets_the_old_drafts(&mut self) {
        self.app.modal = None;
        let places = self.store.held.keys().cloned().collect();
        self.store.first.clear();
        self.app
            .on_matrix(MatrixEvent::DraftsCameBack(Some(places)));
        self.log_in();
    }

    /// The session ends for good, and the same account logs in again. `kept`: the store has the
    /// last of the drafts. Else that took nothing any more.
    fn new_device_with_the_drafts(&mut self, kept: bool) {
        self.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        if kept {
            self.keeps_the_last();
        }
        self.last_drafts();
        self.new_device_gets_the_old_drafts();
    }

    fn toast(&self) -> Option<&str> {
        self.app.toast.as_ref().map(|(text, _)| text.as_str())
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
        if next.scope.0 != "!a:x" {
            next.app.perform(Action::OpenRoom(1));
        }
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
    fn must_log_in_again(&mut self) {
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
        self.app.modal = None;
    }

    /// The worker is there again after a crash, and says that the session has ended. The same
    /// account logs in after that.
    fn session_ends_after_a_crash(&mut self, end: MatrixEvent) {
        let (handle, commands) = MatrixHandle::for_test();
        self.app.attach_worker(handle);
        self.commands = commands;
        if matches!(end, MatrixEvent::NeedLogin { .. }) {
            self.store.held.clear();
        }
        self.app.on_matrix(end);
        self.app.modal = None;
        self.log_in();
        self.work();
        self.answer();
    }

    fn soft_logout(&mut self) {
        self.must_log_in_again();
        self.work();
        self.store.first.clear();
        self.log_in();
        self.work();
    }
}

/// What the user does before the answer, and what of it is a draft after that.
struct Way {
    does: fn(&mut Run),
    written: &'static str,
    sent: &'static [&'static str],
}

impl Way {
    /// What is the draft of the conversation in the end.
    fn left(&self) -> String {
        below_stored(OLD, self.written)
    }
}

/// Whatever the user does before the stored draft comes, it is still there after that: above
/// what they wrote, or alone in the composer, and in the store as it is there; also at the
/// next start. In a room as in a thread.
fn it_stays(way: &Way) {
    for thread in [false, true] {
        // The pauses before and after the answer in which a draft is stored.
        for (before, after) in [(false, true), (true, true), (true, false)] {
            let said = format!("thread: {thread}, stored: {before} {after}");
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

        // The answer never comes: the user quits.
        let mut run = Run::new(thread);
        (way.does)(&mut run);
        assert_eq!(run.after_a_restart(), way.left(), "{thread}: quit");

        // Or it comes when they have left the conversation.
        let mut run = Run::new(thread);
        (way.does)(&mut run);
        run.app.perform(Action::OpenRoom(1));
        run.work();
        run.answer();
        assert_eq!(run.composer(), "", "it is not for the room open now");
        assert_eq!(run.held(), way.left(), "{thread}: left");
        run.app.perform(Action::OpenRoom(0));
        if thread {
            run.app.open_thread(0);
        }
        assert_eq!(run.composer(), way.left(), "{thread}: opened again");
        // Told once: opened a second time it is what is here.
        run.answer();
        assert_eq!(run.composer(), way.left(), "{thread}: told again");
        assert_eq!(
            run.after_a_restart(),
            way.left(),
            "{thread}: quit after that"
        );
    }
}

/// A phone's keyboard corrects a word by its place in the text field: nothing is put above
/// what is written there before the typing pauses.
#[test]
fn a_stored_draft_waits_for_a_pause_in_the_browsers_field() {
    for thread in [false, true] {
        let mut run = Run::new(thread);
        run.field("quick");
        run.answer();
        run.app.on_tick();
        assert_eq!(run.composer(), "quick");
        run.field("Quick ");
        run.field("Quick send");
        run.app.on_tick();
        assert_eq!(run.composer(), "Quick send");
        run.app.after_a_pause();
        run.app.on_tick();
        run.work();
        let both = format!("{OLD}\n\nQuick send");
        assert_eq!(run.composer(), both);
        assert_eq!(run.toast(), Some("Restored saved draft above your text"));
        // As one that came at once: Enter sends what the user wrote.
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["Quick send"]);
        assert_eq!(run.composer(), OLD);
        assert_eq!(run.after_a_restart(), OLD);
    }
}

/// It waits only where the user types, and as long as something is written there.
#[test]
fn a_stored_draft_waits_for_nothing_else() {
    // Sent before the pause: it comes into the empty composer.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(
        (run.sent.as_slice(), run.composer()),
        (&["quick".to_owned()][..], "")
    );
    run.app.on_tick();
    assert_eq!(run.composer(), OLD);
    // Another conversation was opened: it is there when the user comes back.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.app.open_room(1);
    run.app.on_tick();
    assert_eq!(run.composer(), "");
    run.app.open_room(0);
    run.work();
    assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
    // Typed on a keyboard with keys, as in the terminal.
    let mut run = Run::new(false);
    run.type_text("quick");
    run.answer();
    assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
}

/// When it comes the screen is drawn: the empty message box, which has it now, and the room
/// list, which marks the conversation that was left. (A tick may draw for other reasons, as
/// after a room was opened. This one is asked by itself.)
#[test]
fn a_stored_draft_that_waited_is_drawn() {
    type Go = fn(&mut Run);
    let ways: [(&str, Go); 2] = [
        ("sent", |run| {
            run.key(KeyCode::Enter);
            run.work();
        }),
        ("left", |run| run.app.open_room(1)),
    ];
    for (way, go) in ways {
        for told in [false, true] {
            let mut run = Run::new(false);
            run.field("quick");
            if told {
                run.answer();
            }
            go(&mut run);
            run.app.take_dirty();
            run.app.hear_late_drafts();
            assert_eq!(run.app.take_dirty(), told, "{way}");
        }
    }
}

/// The end of the session or of its worker does not lose it.
#[test]
fn a_stored_draft_that_waits_is_there_when_the_session_ends() {
    type End = fn(&mut App);
    let ends: [End; 3] = [
        |app| app.on_worker_crashed(false),
        |app| app.on_matrix(MatrixEvent::WorkerCrashed),
        |app| app.on_matrix(MatrixEvent::SessionRestarting),
    ];
    for end in ends {
        let mut run = Run::new(false);
        run.field("quick");
        run.answer();
        assert_eq!(run.composer(), "quick");
        end(&mut run.app);
        assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
    }
    // Logged in again, as a new device: nothing but the app has it.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.new_device();
    assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
    // The room is gone, and comes back: it is told anew.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.app.on_matrix(MatrixEvent::Rooms(vec![listed("!b:x")]));
    assert!(run.app.drafts.late.is_empty());
}

#[test]
fn a_stored_draft_that_comes_after_a_command_was_run_stays() {
    it_stays(&Way {
        does: |run| {
            run.type_text("/poll Lunch?");
            run.key(KeyCode::Enter);
            assert!(run.app.modal.is_some(), "the poll is being written");
            run.app.modal = None;
        },
        written: "",
        sent: &[],
    });
}

/// In the browser, where the command only opens the page's own window.
#[test]
fn a_stored_draft_that_comes_after_a_file_was_asked_for_stays() {
    it_stays(&Way {
        does: |run| {
            run.app.set_platform(Platform::Browser);
            run.type_text("/upload ");
            run.key(KeyCode::Enter);
        },
        written: "",
        sent: &[],
    });
}

#[test]
fn a_stored_draft_that_comes_after_a_letter_was_typed_and_deleted_stays() {
    it_stays(&Way {
        does: |run| {
            run.type_text("x");
            run.key(KeyCode::Backspace);
        },
        written: "",
        sent: &[],
    });
}

#[test]
fn a_stored_draft_that_comes_after_a_text_was_typed_stays_above_it() {
    it_stays(&Way {
        does: |run| run.type_text("a new one"),
        written: "a new one",
        sent: &[],
    });
}

#[test]
fn a_stored_draft_that_comes_after_a_message_was_sent_stays() {
    it_stays(&Way {
        does: |run| {
            run.type_text("hello");
            run.key(KeyCode::Enter);
        },
        written: "",
        sent: &["hello"],
    });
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
/// they are read: also where nothing was written. After a look the files go with it.
#[test]
fn a_stored_draft_does_not_become_the_caption_of_files_unseen() {
    for written in ["", "mine"] {
        let mut run = Run::new(false);
        run.app.attach_files(vec![crate::upload::Chosen {
            name: "notes.txt".to_owned(),
            size: 5,
            source: crate::upload::Source::Bytes {
                name: "notes.txt".to_owned(),
                mime: String::new(),
                data: b"notes"[..].into(),
                video: None,
                small: None,
            },
        }]);
        run.type_text(written);
        run.answer();
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.app.attachments().len(), 1);
        assert_eq!(run.captions, Vec::<String>::new());
        assert_eq!(run.toast(), Some("Press Enter again to send the files"));
        let caption = below_stored(OLD, written);
        assert_eq!(run.composer(), caption);
        run.pause();
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.captions, [caption]);
        assert!(run.app.attachments().is_empty());
        assert_eq!(run.composer(), "");
    }
}

/// A draft with a mention in it that came into the composer by itself, with `written` below
/// it: `@bob` is Bob in the draft, and only a word in what was written.
fn a_mention_came_above(written: &str) -> Run {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.key(KeyCode::Left);
    run.clear();
    run.type_text(written);
    run.app.complete.marks = vec![MentionMark::user("@bob", "@bob:x")];
    run.app.save_room_marks("!a:x");
    run.app
        .merge_saved_draft(&run.scope.clone(), "ask @bob", true);
    assert_eq!(run.composer(), below_stored("ask @bob", written));
    run
}

fn mentions(run: &Run) -> Vec<String> {
    match run.app.format_outgoing(run.composer()) {
        Outgoing::Text { mentions, .. } => mentions
            .map(|mentions| mentions.user_ids.iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        _ => panic!("a text"),
    }
}

/// Who is mentioned in the draft is not mentioned in what goes without it, though it has
/// the same word, and still is in the draft once that is back.
#[test]
fn a_mention_in_a_draft_that_came_by_itself_stays_with_it() {
    let mut run = a_mention_came_above("not @bob");
    run.key(KeyCode::Enter);
    let mentioned = run.work();
    assert_eq!(run.sent, ["not @bob"]);
    assert_eq!(mentioned, Vec::<String>::new());
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);

    // One in what was written goes with that.
    let mut run = a_mention_came_above("and @ann");
    let at = run.composer().find("@ann");
    let ann = MentionMark::user("@ann", "@ann:x").with_at(at);
    run.app.complete.marks.push(ann);
    run.key(KeyCode::Enter);
    assert_eq!(run.work(), ["@ann:x"]);
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);

    // Written on right behind a draft that came into an empty composer.
    let mut run = a_mention_came_above("");
    assert_eq!(run.composer(), "ask @bob");
    run.type_text(" not @bob");
    run.key(KeyCode::Enter);
    assert_eq!(run.work(), Vec::<String>::new());
    assert_eq!(run.sent.len(), 1);
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);

    // Ctrl-C takes what was written, and leaves the draft as it is.
    let mut run = a_mention_came_above("not @bob");
    run.clear();
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);
}

/// `/upload` right behind a draft that has just come: that is in the composer once the
/// command is done, or given up.
#[test]
fn a_stored_draft_is_back_after_an_upload_command_typed_as_it_came() {
    // The browser, where the command opens the page's own window.
    let mut run = Run::new(false);
    run.app.set_platform(Platform::Browser);
    run.answer();
    run.type_text("/upload ");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), OLD);
    run.work();
    assert_eq!(run.after_a_restart(), OLD);

    // The terminal, where the file is looked for meanwhile, and here is not found.
    let mut run = Run::new(false);
    run.answer();
    run.type_text("/upload notes.txt");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), "/upload notes.txt");
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), OLD);
}

/// Where a message cannot go, the user is told why, and nothing else; what they wrote is
/// where it was, below the draft that has just come.
#[test]
fn why_a_message_cannot_go_is_said_also_as_a_stored_draft_comes() {
    // No connection.
    let mut run = Run::new(false);
    run.type_text("hello");
    run.answer();
    run.app.on_worker_crashed(true);
    run.key(KeyCode::Enter);
    assert_eq!(run.toast(), Some("Not connected; your message is kept"));
    assert_eq!(run.composer(), format!("{OLD}\n\nhello"));

    // The message it answers was not sent yet.
    let mut run = Run::new(false);
    run.app.rooms[0].messages[1].item = None;
    run.type_text("hello");
    run.app.compose_mode = ComposeMode::Reply(1);
    run.answer();
    run.key(KeyCode::Enter);
    assert_eq!(run.toast(), Some("That message has not been sent yet"));
    assert_eq!(run.composer(), format!("{OLD}\n\nhello"));

    // A command nobody knows: it stays to be put right, the draft comes back after it.
    let mut run = Run::new(false);
    run.answer();
    run.type_text("/nonsense");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), "/nonsense");
    let said = run.toast().expect("it is said").to_owned();
    assert!(said.contains("/nonsense"), "{said}");
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), OLD);

    // Nothing of it was sent, and once it can go it goes alone.
    let mut run = Run::new(false);
    run.type_text("hello");
    run.answer();
    run.crash();
    run.key(KeyCode::Enter);
    run.worker_is_back();
    assert_eq!(run.sent, Vec::<String>::new());
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hello"]);
    assert_eq!(run.composer(), OLD);
}

/// Typed without a connection before the stored draft came, and deleted again: only the
/// stored one is left, also where it was kept for the worker meanwhile.
#[test]
fn a_text_typed_and_deleted_while_the_worker_is_down_does_not_come_back() {
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    run.app.save_idle_draft(Duration::ZERO);
    run.clear();
    run.app.save_idle_draft(Duration::ZERO);
    run.worker_is_back();
    assert_eq!(run.held(), OLD);
    run.answer();
    assert_eq!(run.composer(), OLD);

    // Nor from the file of a quit.
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    run.app.save_idle_draft(Duration::ZERO);
    run.clear();
    let file = run.app.take_unsaved_drafts_for_quit();
    let kept = file.map(|file| file.drafts).unwrap_or_default();
    assert!(kept.iter().all(|draft| draft.text.is_empty()), "{kept:?}");
}

/// A stored draft of nothing but empty lines (another program's) is none: nothing is said.
#[test]
fn an_empty_stored_draft_is_not_put_above_what_is_written() {
    let mut run = Run::new(false);
    run.store.held.insert(run.scope.clone(), " \n".to_owned());
    run.type_text("mine");
    run.answer();
    assert_eq!(run.composer(), "mine");
    assert_eq!(run.toast(), None);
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
    run.field("hel");
    let _ = run.app.take_field_stale();
    run.app
        .on_matrix(MatrixEvent::Sync(crate::matrix::SyncStatus::Synced));
    assert!(!run.app.take_field_stale(), "nothing changed there");
    run.answer();
    run.app.on_tick();
    assert!(!run.app.take_field_stale(), "not while the user types");
    run.app.after_a_pause();
    run.app.on_tick();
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

    // The session ends before the store was told.
    let mut run = seen_and_deleted();
    run.soft_logout();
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

/// What an earlier run left in the drafts file, which this run has not seen.
const KEPT: &str = "the old draft, and more";

/// Whatever was done in a conversation before the drafts file was read, what that holds is
/// there after it, above what was written meanwhile, and in the store. What the store held as
/// the file was written gives way to it, whether it came before or not.
#[test]
fn the_text_of_the_drafts_file_is_never_dropped_for_what_was_done_meanwhile() {
    let ways: [Way; 4] = [
        Way {
            does: |run| run.type_text("a new one"),
            written: "a new one",
            sent: &[],
        },
        Way {
            does: |run| {
                run.type_text("hello");
                run.key(KeyCode::Enter);
            },
            written: "",
            sent: &["hello"],
        },
        Way {
            does: |run| {
                run.type_text("x");
                run.key(KeyCode::Backspace);
            },
            written: "",
            sent: &[],
        },
        Way {
            does: |run| {
                run.type_text("/poll Lunch?");
                run.key(KeyCode::Enter);
                run.app.modal = None;
            },
            written: "",
            sent: &[],
        },
    ];
    for way in &ways {
        let left = super::above(KEPT, way.written);
        for (thread, told, stored) in [
            (false, false, false),
            (false, false, true),
            (false, true, false),
            (true, false, true),
            (true, true, false),
        ] {
            let said = format!("{left:?}, thread: {thread}, told: {told}, stored: {stored}");
            let mut run = Run::new(thread);
            (way.does)(&mut run);
            if stored {
                run.pause();
            }
            if told {
                run.answer();
            }
            run.read_file(KEPT, false);
            assert_eq!(run.composer(), left, "{said}");
            run.work();
            assert_eq!(run.held(), left, "{said}");
            // Told by now, or never: it is an older one.
            run.answer();
            run.pause();
            assert_eq!(run.composer(), left, "{said}");
            assert_eq!(run.held(), left, "{said}");
            assert_eq!(run.sent, way.sent, "{said}");
            assert_eq!(run.after_a_restart(), left, "{said}");

            // The conversation was left before the file was read.
            let mut run = Run::new(thread);
            (way.does)(&mut run);
            run.app.perform(Action::OpenRoom(1));
            run.work();
            run.read_file(KEPT, false);
            run.work();
            assert_eq!(run.composer(), "", "{said}");
            assert_eq!(run.held(), left, "{said}");
            run.app.perform(Action::OpenRoom(0));
            if thread {
                run.app.open_thread(0);
            }
            assert_eq!(run.composer(), left, "{said}");
        }
    }
}

/// What the user had a look at is theirs: it stays below the text of the file.
#[test]
fn a_stored_draft_seen_and_written_on_stays_below_the_text_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("!");
    run.read_file("from the file", false);
    let both = format!("from the file\n\n{OLD}!");
    assert_eq!(run.composer(), both);
    run.work();
    assert_eq!(run.held(), both);
    assert_eq!(run.after_a_restart(), both);
}

/// Behind a command or an edit the text of the file waits as a stored draft does; an Enter
/// pressed as it comes sends neither.
#[test]
fn the_text_of_the_drafts_file_is_not_sent_unseen() {
    let mut run = Run::new(false);
    run.type_text("yes");
    run.read_file(KEPT, false);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["yes"]);
    assert_eq!(run.composer(), KEPT);

    // Both came behind a command: the stored one and that of the file.
    let mut run = Run::new(false);
    run.type_text("/poll Lunch?");
    run.answer();
    run.read_file("from the file", false);
    run.pause();
    run.key(KeyCode::Enter);
    run.app.modal = None;
    let both = format!("from the file\n\n{OLD}");
    assert_eq!(run.composer(), both);
    run.key(KeyCode::Enter);
    run.type_text("hi");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hi"]);
    assert_eq!(run.composer(), both);

    // While an earlier message is changed.
    let mut run = Run::new(false);
    run.type_text("mine");
    run.app.timeline.selected = Some(1);
    run.app.perform(Action::Edit);
    run.type_text(" changed");
    run.read_file(KEPT, false);
    assert_eq!(run.composer(), "line 1 changed");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1 changed"]);
    assert_eq!(run.composer(), format!("{KEPT}\n\nmine"));
    assert_eq!(run.after_a_restart(), format!("{KEPT}\n\nmine"));
}

/// An earlier run stored the text and ended before the file was removed: what the user did
/// with it since stays so. It does not come back, nor stand there twice.
#[test]
fn a_text_that_was_stored_before_does_not_come_back_from_the_drafts_file() {
    for kept in [OLD, "the first part"] {
        for sent in [false, true] {
            let mut run = Run::new(false);
            let stored = match kept {
                OLD => OLD.to_owned(),
                part => format!("{part}\n\n{OLD}"),
            };
            run.store.held.insert(run.scope.clone(), stored.clone());
            run.answer();
            run.pause();
            if sent {
                run.key(KeyCode::Enter);
            } else {
                run.key(KeyCode::Left);
                run.clear();
            }
            run.pause();
            run.read_file(kept, false);
            run.work();
            assert_eq!(run.composer(), "", "{kept}, sent: {sent}");
            assert_eq!(run.held(), "");
            assert!(run.file_goes());

            // Not touched, it is as it was.
            let mut run = Run::new(false);
            run.store.held.insert(run.scope.clone(), stored.clone());
            run.answer();
            run.read_file(kept, false);
            run.work();
            assert_eq!(run.composer(), stored);
            assert_eq!(run.after_a_restart(), stored);
        }
    }
}

/// The user deleted the draft without a connection, and quit: it is gone, and nothing is in
/// the way of what they write now.
#[test]
fn a_draft_deleted_without_a_connection_is_gone_after_the_drafts_file_was_read() {
    for told in [false, true] {
        for written in ["", "mine"] {
            let mut run = Run::new(false);
            run.type_text(written);
            if told {
                run.answer();
            }
            run.read_file("", false);
            run.work();
            run.answer();
            assert_eq!(run.composer(), written, "told: {told}");
            assert_eq!(run.held(), written, "told: {told}");
        }
    }
}

/// The stored draft had not been seen as the file was written: it is above the text of that,
/// and what is written now below both.
#[test]
fn a_text_kept_below_the_stored_draft_goes_between_that_and_what_is_written_now() {
    for told in [false, true] {
        for written in ["", "mine"] {
            let all = super::above(&format!("{OLD}\n\nkept"), written);
            let mut run = Run::new(false);
            run.type_text(written);
            if told {
                run.answer();
            }
            run.read_file("kept", true);
            run.work();
            assert_eq!(run.held(), all, "told: {told}");
            run.answer();
            assert_eq!(run.composer(), all, "told: {told}");
            assert_eq!(run.after_a_restart(), all, "told: {told}");
        }
    }
}

/// The drafts file goes once the store has said that it holds what was in it, and not
/// before: not while it refuses it, nor as the worker went before it could say so. A quit
/// meanwhile writes the file again, as the drafts are then.
#[test]
fn the_drafts_file_stays_until_the_store_holds_what_was_in_it() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    assert!(!run.file_goes());
    run.work();
    assert!(run.file_goes());
    assert!(!run.file_goes(), "once");
    assert!(run.quit_file().is_none(), "nothing in plain text any more");

    // Refused, and written on: tried again until it is stored.
    let mut run = Run::new(false);
    run.store.full = true;
    run.read_file(KEPT, false);
    run.work();
    run.app.after_a_pause();
    run.type_text("!");
    assert!(!run.file_goes());
    let kept = run.quit_file().expect("it is not in the store");
    assert_eq!((kept.text, kept.below_stored), (format!("{KEPT}!"), false));
    run.pause();
    run.store.full = false;
    run.pause();
    assert_eq!(run.held(), format!("{KEPT}!"));
    assert!(run.file_goes());
    assert!(run.quit_file().is_none());

    // The worker goes before it has stored it: a quit then, or the next worker.
    let mut run = Run::new(false);
    run.type_text("mine");
    run.read_file(KEPT, false);
    let both = format!("{KEPT}\n\nmine");
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.crash();
    assert_eq!(run.quit_file().expect("it is kept").text, both);
    let mut run = Run::new(false);
    run.type_text("mine");
    run.read_file(KEPT, false);
    run.crash();
    assert!(!run.file_goes());
    run.worker_is_back();
    assert_eq!(run.held(), both);
    assert!(run.file_goes());
    assert_eq!(run.composer(), both);

    // The session has to be confirmed again while the store takes nothing.
    let mut run = Run::new(false);
    run.store.full = true;
    run.read_file(KEPT, false);
    run.work();
    run.app.perform(Action::OpenRoom(1));
    run.work();
    run.store.full = false;
    run.soft_logout();
    assert_eq!(run.held(), KEPT);
    assert!(run.file_goes());
    assert_eq!(run.composer(), KEPT);
}

/// The store takes one draft of the file and refuses the other: only that one stays in it. If
/// the first stayed there too, it would replace what the user made of it since, once this run
/// is killed.
#[test]
fn a_stored_draft_leaves_the_drafts_file_though_another_one_waits() {
    let two = || {
        ["!nowhere:x", "!a:x"].map(|room| PendingDraft {
            room_id: room.to_owned(),
            thread: None,
            text: format!("for {room}"),
            below_stored: false,
        })
    };
    let rooms = |file: Option<super::PendingDraftsFile>| {
        let drafts = file.expect("it changes").drafts.into_iter();
        drafts.map(|draft| draft.room_id).collect::<Vec<_>>()
    };
    let mut run = Run::new(false);
    let merged = run.app.restore_and_flush_pending_drafts(ME, two().to_vec());
    assert!(merged);
    assert!(run.app.take_pending_drafts_left().is_none());
    run.work();
    assert_eq!(run.held(), "for !a:x");
    assert_eq!(rooms(run.app.take_pending_drafts_left()), ["!nowhere:x"]);
    assert!(run.app.take_pending_drafts_left().is_none(), "once");
    assert_eq!(
        rooms(run.app.take_unsaved_drafts_for_quit()),
        ["!nowhere:x"]
    );

    // Quit with a draft that is only in the file by then: what is stored as the app closes
    // does not take that along.
    let mut run = Run::new(false);
    let merged = run
        .app
        .restore_and_flush_pending_drafts(ME, two()[1..].to_vec());
    assert!(merged);
    run.app.perform(Action::OpenRoom(1));
    run.type_text("typed since");
    run.must_log_in_again();
    let kept = rooms(run.app.take_unsaved_drafts_for_quit());
    assert_eq!(kept, ["!a:x", "!b:x"]);
    run.work();
    assert!(run.app.take_pending_drafts_left().is_none());
}

/// A room the account does not list keeps its text in the file, until it is listed. One that
/// is left takes its draft along, as ever.
#[test]
fn the_drafts_file_keeps_the_text_of_a_room_that_is_not_listed_yet() {
    let listing = |run: &mut Run, rooms: &[&str]| {
        let rooms = rooms.iter().map(|id| listed(id)).collect();
        run.app.on_matrix(MatrixEvent::Rooms(rooms));
    };
    let mut run = Run::new(false);
    listing(&mut run, &["!a:x"]);
    run.scope.0 = "!b:x".to_owned();
    run.store.full = true;
    run.read_file(KEPT, false);
    run.work();
    run.pause();
    assert!(!run.file_goes());
    run.store.full = false;
    listing(&mut run, &["!a:x", "!b:x"]);
    run.work();
    assert_eq!(run.held(), KEPT);
    assert!(run.file_goes());
    run.app.perform(Action::OpenRoom(1));
    assert_eq!(run.composer(), KEPT);

    let refused = || {
        let mut run = Run::new(false);
        run.scope.0 = "!b:x".to_owned();
        run.store.full = true;
        run.read_file(KEPT, false);
        run.work();
        run
    };
    let mut run = refused();
    assert_eq!(run.quit_file().expect("it is kept").text, KEPT);
    let mut run = refused();
    listing(&mut run, &["!a:x"]);
    assert!(run.file_goes());
    assert!(run.quit_file().is_none());
}

/// Quit while the worker is down, with the file read but not merged: what it holds is
/// written back above what this run wrote. Its own draft of a conversation that is not open
/// is in the store since a while, and not written in plain text: the text of the file goes
/// below that one.
#[test]
fn a_quit_without_a_worker_writes_back_what_the_drafts_file_held() {
    let read_while_down = |run: &mut Run, text: &str| {
        let draft = PendingDraft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: text.to_owned(),
            below_stored: false,
        };
        let merged = run.app.restore_and_flush_pending_drafts(ME, vec![draft]);
        assert!(!merged, "there is no worker");
    };
    let mut run = Run::new(false);
    run.crash();
    read_while_down(&mut run, KEPT);
    run.type_text("mine");
    let kept = run.quit_file().expect("both are kept");
    assert_eq!(kept.text, format!("{KEPT}\n\nmine"));
    assert!(!kept.below_stored, "the older one was in view");

    for elsewhere in [false, true] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text("!");
        run.pause();
        run.app.perform(Action::OpenRoom(1));
        run.work();
        run.app
            .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        run.crash();
        if elsewhere {
            run.type_text("elsewhere");
        }
        read_while_down(&mut run, "from the file");
        let kept = run
            .quit_file()
            .expect("it says now that it goes below the stored one");
        assert_eq!(kept.text, "from the file");
        assert!(kept.below_stored);
        let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
        next.read_file(&kept.text, kept.below_stored);
        next.work();
        next.answer();
        assert_eq!(next.composer(), format!("{OLD}!\n\nfrom the file"));
    }

    // Stored before this run, and deleted in it.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.key(KeyCode::Left);
    run.clear();
    run.pause();
    run.crash();
    read_while_down(&mut run, OLD);
    let kept = run.quit_file();
    assert!(kept.is_none_or(|draft| draft.text.is_empty()));
}

/// A file of 1.9.1 is read as it was meant there, and 1.9.1 reads one of this version, also
/// with what it does not know: it has the text.
#[test]
fn the_drafts_file_is_read_by_the_version_before_and_the_other_way_round() {
    let file = r#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"mine"},{"room_id":"!b:x","thread":"$e0","text":"yours"}]}"#;
    let read: super::PendingDraftsFile = serde_json::from_str(file).expect("it is read");
    assert_eq!(read.version, 1);
    assert_eq!(read.drafts.len(), 2);
    assert!(read.drafts.iter().all(|draft| !draft.below_stored));
    assert_eq!(serde_json::to_string(&read).expect("it is written"), file);

    // The types 1.9.1 reads the file with (`app/drafts.rs`, tag v1.9.1).
    #[derive(serde::Deserialize)]
    struct Draft191 {
        room_id: String,
        thread: Option<String>,
        text: String,
    }
    #[derive(serde::Deserialize)]
    struct File191 {
        version: u32,
        owner: String,
        drafts: Vec<Draft191>,
    }
    let mut run = Run::new(true);
    run.crash();
    run.type_text("mine");
    let file = run.app.take_unsaved_drafts_for_quit().expect("it is kept");
    let json = serde_json::to_string(&file).expect("it is written");
    assert!(json.contains("below_stored"), "{json}");
    let read: File191 = serde_json::from_str(&json).expect("it is read");
    assert_eq!((read.version, read.owner.as_str()), (1, ME));
    let [draft] = &read.drafts[..] else {
        panic!("one draft");
    };
    assert_eq!(draft.room_id, "!a:x");
    assert_eq!(draft.thread.as_deref(), Some("$e0"));
    assert_eq!(draft.text, "mine");
}

#[test]
fn a_text_holds_the_drafts_it_was_put_together_from() {
    use super::{above, holds};

    assert_eq!(above("a", "b"), "a\n\nb");
    assert_eq!(above("", "b"), "b");
    assert_eq!(above("a", " \n"), "a");
    let all = "one\n\ntwo\n\nthree";
    for part in ["one", "two", "three", "one\n\ntwo", all, " two\n"] {
        assert!(holds(all, part), "{part}");
    }
    for other in ["on", "ne\n\ntwo", "wo", "four", "", "one\ntwo"] {
        assert!(!holds(all, other), "{other}");
    }
    assert!(holds("", ""));
    // Blanks at the ends of a part stay in the whole, and make no difference.
    for (upper, lower) in [
        ("a word ", "mine"),
        ("mine", " a word"),
        ("mine", "a word \n"),
    ] {
        let all = above(upper, lower);
        assert!(holds(&all, upper) && holds(&all, lower), "{all:?}");
        assert!(holds(&all, "a word"), "{all:?}");
        assert!(!holds(&all, "word"), "{all:?}");
    }
    // Nothing is no part of anything, whatever empty lines there are.
    assert!(!holds("a\n\n\n\nb", ""));
}

/// `text` is written in the "New chat" window, and the conversation this is about opens with
/// it: the chat with that person is there already.
fn begun_for_the_chat(run: &mut Run, text: &str) {
    run.app.perform(Action::Manage(crate::manage::Click::Stage(
        crate::manage::Stage::Direct,
    )));
    run.type_text("@ann:x");
    run.key(KeyCode::Enter);
    run.type_text(text);
    run.app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
        request: run.app.manage.requests_for_test(),
        result: Ok(run.scope.0.clone()),
    }));
    assert!(run.app.modal.is_none(), "{:?}", run.app.modal);
    assert_eq!(run.app.open_room_id(), Some(run.scope.0.as_str()));
    // An Enter in the moment in which it opens still breaks the line.
    run.app.time_passes(Duration::from_secs(1));
}

/// Room `!b:x`, for which the store holds `OLD`, is the chat that will be opened; the room
/// open now is another one.
fn another_room() -> Run {
    let scope = ("!b:x".to_owned(), None);
    let store = Store {
        held: [(scope.clone(), OLD.to_owned())].into(),
        ..Store::default()
    };
    Run::on(store, scope)
}

/// A message begun in the "New chat" window goes alone with an Enter pressed as the chat
/// opens, also where that has a draft: one that is known, or one that comes from the store a
/// moment later. The draft is above it, stays when the message went, and is in the store all
/// the time.
#[test]
fn a_message_begun_for_a_chat_goes_without_the_draft_the_chat_has() {
    for known in [true, false] {
        let begun = |looked: bool| {
            let mut run = another_room();
            if known {
                run.app.perform(Action::OpenRoom(1));
                run.answer();
                assert_eq!(run.composer(), OLD);
                run.app.perform(Action::OpenRoom(0));
                run.pause();
            }
            begun_for_the_chat(&mut run, "hello ann");
            if !known {
                assert_eq!(run.composer(), "hello ann");
                run.app.save_idle_draft(Duration::ZERO);
                run.work();
                assert_eq!(run.held(), format!("{OLD}\n\nhello ann"));
                run.answer();
            }
            assert_eq!(run.composer(), format!("{OLD}\n\nhello ann"), "{known}");
            if looked {
                run.pause();
                assert_eq!(run.held(), format!("{OLD}\n\nhello ann"));
            }
            run.key(KeyCode::Enter);
            run.work();
            run
        };
        let mut run = begun(false);
        assert_eq!(run.sent, ["hello ann"], "{known}");
        assert_eq!(run.composer(), OLD, "{known}");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(
            run.sent,
            ["hello ann"],
            "{known}: the key was held too long"
        );
        run.pause();
        assert_eq!(run.held(), OLD);
        assert_eq!(run.after_a_restart(), OLD);

        let run = begun(true);
        assert_eq!(run.sent, [format!("{OLD}\n\nhello ann")], "{known}");
        assert_eq!(run.composer(), "");
        assert_eq!(run.after_a_restart(), "");
    }
}

/// The same where a message is being changed in that chat: what was written before waits
/// behind the change with what was begun, and the user sees both only after it.
#[test]
fn a_message_begun_during_an_edit_goes_without_the_draft_that_waits_there() {
    let edited = |written: &str| {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.clear();
        run.type_text(written);
        run.app.timeline.selected = Some(1);
        run.app.perform(Action::Edit);
        begun_for_the_chat(&mut run, "hello ann");
        run.app.after_a_pause();
        assert_eq!(run.composer(), "line 1");
        assert_eq!(run.app.compose_mode, ComposeMode::Edit(1));
        run.type_text("!");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["line 1!"]);
        assert_eq!(run.composer(), below_stored(written, "hello ann"));
        run
    };
    let mut run = edited("mine");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1!", "hello ann"]);
    assert_eq!(run.composer(), "mine");
    assert_eq!(run.after_a_restart(), "mine");

    let mut run = edited("mine");
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1!", "mine\n\nhello ann"]);
    assert_eq!(run.after_a_restart(), "");

    // Nothing waited there.
    let mut run = edited("");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1!", "hello ann"]);
    assert_eq!(run.after_a_restart(), "");
}

/// The chat is open and an answer to one of its messages is half written: that stays an
/// answer. What was begun does not go alone in its place; both go once they were seen.
#[test]
fn a_message_begun_during_a_reply_does_not_become_the_reply() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.clear();
    run.app.timeline.selected = Some(0);
    run.app.perform(Action::Reply);
    assert_eq!(run.app.compose_mode, ComposeMode::Reply(0));
    run.type_text("I think");
    begun_for_the_chat(&mut run, "hello ann");
    let both = "I think\n\nhello ann";
    assert_eq!(run.composer(), both);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), both);
    assert_eq!(run.app.compose_mode, ComposeMode::Reply(0));
    assert_eq!(run.toast(), Some("Press Enter again to send the reply"));
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [both]);
    assert_eq!(run.composer(), "");
}

/// A command that waits in the chat is a draft as any other: it is not run by an Enter for
/// what was begun, takes nothing of it, and is there again after it.
#[test]
fn a_message_begun_for_a_chat_goes_without_the_command_that_waits_there() {
    for command in ["/poll Lunch?", "/upload photo", "/me waves"] {
        let mut run = another_room();
        run.app.perform(Action::OpenRoom(1));
        run.answer();
        run.pause();
        run.clear();
        run.type_text(command);
        run.app.perform(Action::OpenRoom(0));
        run.pause();
        begun_for_the_chat(&mut run, "hello ann");
        assert_eq!(run.composer(), format!("{command}\n\nhello ann"));
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["hello ann"], "{command}");
        assert!(run.app.modal.is_none(), "{command}: {:?}", run.app.modal);
        assert_eq!(run.composer(), command);
    }
}

/// The browser's page loads again by itself only where its new start finds what is written:
/// a stored draft that has not come yet is above it there, and one that has just come is
/// stored with it before that counts.
#[test]
fn a_page_that_loads_again_loses_neither_the_stored_draft_nor_what_is_written() {
    let both = format!("{OLD}\n\nmine");
    // Not come yet.
    let mut run = Run::new(false);
    assert!(run.app.drafts_stored(), "the store has all there is");
    run.type_text("mine");
    assert!(!run.app.drafts_stored(), "typed, not saved yet");
    run.app.save_idle_draft(Duration::ZERO);
    run.work();
    assert!(run.app.drafts_stored());
    assert_eq!(run.held(), both);
    assert_eq!(run.after_a_restart(), both);

    // It comes before what was typed is saved.
    let mut run = Run::new(false);
    run.type_text("mine");
    run.answer();
    assert_eq!(run.composer(), both);
    assert!(!run.app.drafts_stored(), "the store has only the old one");
    run.app.save_idle_draft(Duration::ZERO);
    run.work();
    assert!(run.app.drafts_stored());
    assert_eq!(run.held(), both);

    // It waits behind a command, which is no draft; or a message went without it.
    let mut run = Run::new(false);
    run.type_text("/me waves");
    run.answer();
    run.app.save_idle_draft(Duration::ZERO);
    run.work();
    assert!(!run.app.drafts_stored(), "the command is stored nowhere");
    run.clear();
    let mut run = Run::new(false);
    run.type_text("mine");
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!((run.composer(), run.held()), (OLD, OLD));
    assert!(run.app.drafts_stored());
}

/// Written before the drafts file was read, and the session has to be confirmed again
/// meanwhile: what the login brings back is the user's own, not a copy of the store. It stays
/// below the text of the file.
#[test]
fn what_was_written_before_the_drafts_file_came_outlives_a_new_login() {
    let both = "from yesterday\n\nwritten today";
    let mut run = Run::new(false);
    run.store.held.clear();
    run.answer();
    run.type_text("written today");
    run.soft_logout();
    assert_eq!(run.composer(), "written today");
    run.read_file("from yesterday", false);
    run.pause();
    assert_eq!(run.composer(), both);
    assert_eq!(run.held(), both);
    assert_eq!(run.after_a_restart(), both);

    // Stored long before that, so that only the store knows it.
    for told in [false, true] {
        let mut run = Run::new(false);
        run.store.held.clear();
        if told {
            run.answer();
        }
        run.type_text("written today");
        run.pause();
        run.app
            .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        run.soft_logout();
        run.answer();
        run.read_file("from yesterday", false);
        run.pause();
        assert_eq!(run.composer(), both, "told: {told}");
        assert_eq!(run.after_a_restart(), both, "told: {told}");
    }
}

/// A change of the drafts file was due, and the app is quit before it began: what the quit
/// writes is what the file holds from then on. Nor does another account's end change it.
#[test]
fn a_change_of_the_drafts_file_that_was_due_does_not_undo_what_a_quit_wrote() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    run.work();
    run.crash();
    run.app.after_a_pause();
    run.type_text(" and more");
    let kept = run.quit_file().expect("the store has only a part");
    assert_eq!(kept.text, format!("{KEPT} and more"));
    assert!(run.app.take_pending_drafts_left().is_none());

    for refused in [false, true] {
        let mut run = Run::new(false);
        run.store.full = refused;
        run.read_file(KEPT, false);
        run.work();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        let bob = "@bob:x".to_owned();
        run.app.on_matrix(MatrixEvent::LoggedIn { user_id: bob });
        run.app.on_matrix(MatrixEvent::Rooms(vec![listed("!a:x")]));
        run.app.perform(Action::OpenRoom(0));
        run.app.perform(Action::Focus(Pane::Composer));
        run.app.after_a_pause();
        // Bob's worker has stored a draft of his for the same room: Alice's file still waits.
        run.app.take_pending_drafts_left();
        let waits = run.app.offline_drafts.file_waits.len();
        run.app.on_matrix(MatrixEvent::DraftSaved {
            room_id: "!a:x".to_owned(),
            thread: None,
        });
        assert_eq!(waits, usize::from(refused));
        assert_eq!(run.app.offline_drafts.file_waits.len(), waits, "{refused}");
        assert!(run.app.take_pending_drafts_left().is_none(), "{refused}");
        run.crash();
        run.type_text("bob's");
        let file = run.app.take_unsaved_drafts_for_quit().expect("bob's");
        assert_eq!(file.owner, "@bob:x");
        assert_eq!(file.drafts.len(), 1);
        assert!(file.drafts[0].text.ends_with("bob's"));
        // (The worker of before says its last.)
        run.app.on_matrix(MatrixEvent::DraftSaved {
            room_id: "!a:x".to_owned(),
            thread: None,
        });
        assert!(run.app.take_pending_drafts_left().is_none(), "{refused}");
    }
}

/// Nothing is written down for a thread whose room is not listed, or that has no draft.
#[test]
fn a_thread_without_a_draft_gets_no_empty_one_from_the_drafts_file() {
    let mut run = Run::new(false);
    let nowhere = ("!nowhere:x".to_owned(), Some("$e0".to_owned()));
    assert!(run.app.waiting_text(&nowhere).is_none());
    let thread = ("!b:x".to_owned(), Some("$e0".to_owned()));
    assert_eq!(run.app.take_untouched(&nowhere, false), "");
    assert_eq!(run.app.take_untouched(&thread, false), "");
    assert!(run.app.threads.drafts.is_empty());
}

/// An answer to a message is half written, a message begun for this chat is below it, and the
/// text of the drafts file comes above both: the answer is one still, and does not go out as
/// a message, nor does what was begun go in its place.
#[test]
fn a_half_written_reply_stays_one_below_the_text_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.store.held.clear();
    run.answer();
    run.app.timeline.selected = Some(0);
    run.app.perform(Action::Reply);
    run.type_text("I think");
    begun_for_the_chat(&mut run, "hello ann");
    run.read_file("from the file", false);
    let all = "from the file\n\nI think\n\nhello ann";
    assert_eq!(run.composer(), all);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), all);
    assert_eq!(run.toast(), Some("Press Enter again to send the reply"));
}

/// The store refuses a draft (a full disk) of a conversation that is not open any more: it is
/// there after a new login, in the file of a quit, and also where the refusal comes only as
/// the app closes.
#[test]
fn a_draft_the_store_has_refused_is_kept_for_the_next_session() {
    let written = format!("{OLD}!");
    let refused = |heard: bool| {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text("!");
        run.store.full = true;
        run.app.perform(Action::OpenRoom(1));
        if heard {
            run.work();
        }
        run
    };
    let mut run = refused(true);
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.store.full = false;
    run.soft_logout();
    assert_eq!(run.held(), written);

    // Refused in the open conversation, and there is nothing left of it: the store still
    // holds what the user has deleted.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.store.full = true;
    run.key(KeyCode::Left);
    run.clear();
    run.pause();
    run.store.full = false;
    run.soft_logout();
    assert_eq!(run.held(), "");

    let mut run = refused(true);
    let kept = run.quit_file().expect("the store does not have it");
    assert_eq!((kept.text, kept.below_stored), (written.clone(), false));

    let mut run = refused(false);
    assert!(run.quit_file().is_none(), "it is on its way to the store");
    run.app.shut_down_worker();
    run.work();
    let file = run.app.take_pending_drafts_at_close().expect("refused");
    assert_eq!(file.drafts.len(), 1);
    assert_eq!(file.drafts[0].text, written);
}

/// The drafts file was read while there was no worker, and the app is quit right after that
/// is back, with a store that takes nothing: both what was in the file and what was written
/// are in it afterwards.
#[test]
fn a_quit_right_after_the_worker_is_back_loses_nothing_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.crash();
    let draft = || PendingDraft {
        room_id: "!b:x".to_owned(),
        thread: None,
        text: "from the file".to_owned(),
        below_stored: false,
    };
    let merged = run.app.restore_and_flush_pending_drafts(ME, vec![draft()]);
    assert!(!merged, "there is no worker");
    run.type_text("!");
    run.store.full = true;
    run.worker_is_back();
    let mut texts = Vec::new();
    let mut now = |file: Option<super::PendingDraftsFile>| {
        if let Some(file) = file {
            texts = file.drafts.into_iter().map(|draft| draft.text).collect();
        }
    };
    // (As `PendingDraftsIo::finish_at_quit` does.)
    if run.app.pending_drafts_to_read_before_quit().is_some() {
        run.app.keep_unmerged_pending_drafts(ME, vec![draft()]);
    }
    now(run.app.take_unsaved_drafts_for_quit());
    run.app.shut_down_worker();
    run.work();
    now(run.app.take_pending_drafts_at_close());
    texts.sort();
    assert_eq!(texts, ["from the file".to_owned(), format!("{OLD}!")]);
}

/// Typed without a connection and deleted again, and the conversation left: the draft of
/// before is there, with nothing kept of what was typed.
#[test]
fn a_draft_written_on_and_put_right_without_a_connection_is_as_before() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.crash();
    run.type_text("x");
    run.app.save_idle_draft(Duration::ZERO);
    run.key(KeyCode::Backspace);
    run.app.save_idle_draft(Duration::ZERO);
    run.app.perform(Action::OpenRoom(1));
    run.worker_is_back();
    assert_eq!(run.held(), OLD);
    assert_eq!(run.after_a_restart(), OLD);
}

/// A draft comes from the store behind a command, or for a conversation that was left with
/// one: opened again, that shows the command, and an Enter pressed as the draft comes back
/// does not send it.
#[test]
fn a_draft_behind_a_command_is_not_seen_by_opening_its_conversation() {
    for left_first in [false, true] {
        let mut run = Run::new(false);
        run.type_text("/poll Lunch?");
        if !left_first {
            run.answer();
        }
        run.app.perform(Action::OpenRoom(1));
        run.pause();
        if left_first {
            run.answer();
        }
        run.app.perform(Action::OpenRoom(0));
        run.app.perform(Action::Focus(Pane::Composer));
        run.app.after_a_pause();
        assert_eq!(run.composer(), "/poll Lunch?");
        run.key(KeyCode::Enter);
        run.app.modal = None;
        assert_eq!(run.composer(), OLD, "left first: {left_first}");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, Vec::<String>::new(), "left first: {left_first}");
        run.pause();
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, [OLD], "left first: {left_first}");
    }
}

/// A draft was put aside for a command, and the conversation left with that. The stored one,
/// or that of the drafts file, comes above what is aside.
#[test]
fn a_draft_for_a_conversation_left_with_a_command_goes_above_what_is_aside_there() {
    for of_the_file in [false, true] {
        for command in ["/poll ", "/upload "] {
            let mut run = Run::new(false);
            if of_the_file {
                run.store.held.clear();
                run.answer();
            }
            run.type_text("mine");
            run.app.stash_draft_for_command(command);
            run.type_text("x");
            run.app.perform(Action::OpenRoom(1));
            run.pause();
            match of_the_file {
                true => run.read_file(OLD, false),
                false => run.answer(),
            }
            run.app.perform(Action::OpenRoom(0));
            run.app.perform(Action::Focus(Pane::Composer));
            run.app.after_a_pause();
            assert_eq!(run.composer(), format!("{command}x"));
            run.key(KeyCode::Esc);
            let said = format!("{command}, of the file: {of_the_file}");
            assert_eq!(run.composer(), format!("{OLD}\n\nmine"), "{said}");
        }
    }
}

/// A message could not be sent, and comes back above a stored draft that has just come: that
/// was not seen yet, and an Enter pressed as it comes sends neither.
#[test]
fn a_message_that_comes_back_above_an_unseen_draft_is_not_sent_with_it() {
    let mut run = Run::new(false);
    run.type_text("hello");
    run.key(KeyCode::Enter);
    let mut sent = None;
    while let Ok(command) = run.commands.try_recv() {
        if let MatrixCmd::Send { send, .. } = command {
            sent = Some(send);
        }
    }
    let send = sent.expect("it is on its way");
    run.answer();
    assert_eq!(run.composer(), OLD);
    run.app.on_matrix(MatrixEvent::TextNotSent {
        send,
        reason: "no".to_owned(),
    });
    let both = format!("hello\n\n{OLD}");
    assert_eq!(run.composer(), both);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), both);
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [both]);
}

/// The chat opens with what was begun while a command is written there, for which a draft is
/// aside: all of it is there, the message goes alone, and the rest stays.
#[test]
fn a_message_begun_over_a_command_keeps_the_draft_that_is_aside_for_it() {
    for edited in [false, true] {
        for command in ["/poll ", "/upload "] {
            let mut run = Run::new(false);
            run.store.held.clear();
            run.answer();
            run.type_text("mine");
            run.app.stash_draft_for_command(command);
            run.type_text("x");
            if edited {
                run.app.timeline.selected = Some(1);
                run.app.perform(Action::Edit);
            }
            begun_for_the_chat(&mut run, "hello ann");
            if edited {
                run.app.after_a_pause();
                run.type_text("!");
                run.key(KeyCode::Enter);
                run.work();
                assert_eq!(run.sent, ["line 1!"]);
                run.sent.clear();
            }
            let rest = format!("mine\n\n{command}x");
            let said = format!("{command}, edited: {edited}");
            assert_eq!(run.composer(), format!("{rest}\n\nhello ann"), "{said}");
            run.key(KeyCode::Enter);
            run.work();
            assert_eq!(run.sent, ["hello ann"], "{said}");
            assert_eq!(run.composer(), rest, "{said}");
            run.pause();
            assert_eq!(run.held(), rest, "{said}");
        }
    }
}

/// The stored draft comes as the caption of an `/upload` that is being written, and the key
/// that empties the composer is pressed in that moment: the draft was not meant.
#[test]
fn emptying_an_upload_command_as_the_stored_draft_comes_leaves_that() {
    let mut run = Run::new(false);
    run.type_text("/upload photo");
    run.answer();
    run.clear();
    assert_eq!(run.composer(), OLD);
    run.pause();
    assert_eq!(run.held(), OLD);

    // In view now, it goes with the next one.
    run.clear();
    assert_eq!(run.composer(), "");
    run.pause();
    assert_eq!(run.held(), "");
}

/// With a text below it a command is not run: what to do is said, and nothing is taken away.
#[test]
fn an_upload_command_with_a_text_below_it_says_why_it_does_not_run() {
    let mut run = another_room();
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    run.pause();
    run.clear();
    run.type_text("/upload photo");
    run.app.perform(Action::OpenRoom(0));
    run.pause();
    begun_for_the_chat(&mut run, "hello ann");
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.composer(), "/upload photo\n\nhello ann");
    assert_eq!((run.sent.len(), run.captions.len()), (0, 0));
    let said = run.toast().unwrap_or_default();
    assert!(said.contains("the text below it"), "{said}");
}

/// Written on in the stored draft and put right again, it is as it came: the text of the
/// drafts file replaces it, and does not stand above it.
#[test]
fn a_stored_draft_put_right_again_is_replaced_by_the_text_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("x");
    run.pause();
    run.key(KeyCode::Backspace);
    run.pause();
    assert_eq!(run.held(), OLD);
    run.read_file("from the file", false);
    assert_eq!(run.composer(), "from the file");
    run.work();
    assert_eq!(run.after_a_restart(), "from the file");
}

/// What is begun starts with the same words as the draft the chat has just got: the draft is
/// still that alone, and the whole message goes.
#[test]
fn a_message_begun_with_the_words_of_the_draft_goes_whole() {
    let mut run = another_room();
    run.store.held.insert(run.scope.clone(), "Hi".to_owned());
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    assert_eq!(run.composer(), "Hi");
    begun_for_the_chat(&mut run, "Hi ann");
    assert_eq!(run.composer(), "Hi\n\nHi ann");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["Hi ann"]);
    assert_eq!(run.composer(), "Hi");
}

/// The stored draft stands above a command that was written on after it went aside for a
/// message. Were it taken away for the text of the drafts file, that command would be all
/// there is, and no draft.
#[test]
fn a_text_with_a_command_in_it_stays_whole_as_the_drafts_file_comes() {
    let mut run = Run::new(false);
    run.answer();
    run.app.after_a_pause();
    run.app.stash_draft_for_command("/poll ");
    run.type_text("Lunch?");
    begun_for_the_chat(&mut run, "hello ann");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hello ann"]);
    run.type_text(" Today");
    let written = format!("{OLD}\n\n/poll Lunch? Today");
    assert_eq!(run.composer(), written);
    run.read_file("from the file", false);
    let all = format!("from the file\n\n{written}");
    assert_eq!(run.composer(), all);
    run.work();
    assert_eq!(run.after_a_restart(), all);
}

/// Something was typed and deleted without a connection, and the conversation left. The new
/// worker tells the stored draft before the session is there: it stays in the store.
#[test]
fn a_stored_draft_told_before_the_session_is_back_is_not_deleted() {
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    run.app.save_idle_draft(Duration::ZERO);
    run.clear();
    run.app.save_idle_draft(Duration::ZERO);
    let (handle, commands) = MatrixHandle::for_test();
    run.app.attach_worker(handle);
    run.commands = commands;
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    let user_id = ME.to_owned();
    run.app.on_matrix(MatrixEvent::LoggedIn { user_id });
    run.work();
    assert_eq!(run.held(), OLD);
    assert_eq!(run.after_a_restart(), OLD);
}

/// A message went without the command that waits in its chat, and the stored draft comes in
/// that moment. It waits for the command, and is not taken for seen as that is run.
#[test]
fn a_stored_draft_that_waits_for_a_command_nobody_looked_at_is_not_seen_either() {
    let mut run = Run::new(false);
    run.type_text("/poll Lunch?");
    begun_for_the_chat(&mut run, "hello ann");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), "/poll Lunch?");
    run.answer();
    run.app.after_a_pause();
    run.type_text("!");
    run.key(KeyCode::Enter);
    run.app.modal = None;
    assert_eq!(run.composer(), OLD);
    run.clear();
    assert_eq!(run.composer(), OLD);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hello ann"]);
}

/// Nothing that waits for a command is out of reach once that is none any more, however it
/// came to that: it is above what is written, stays stored all the while, and is not sent
/// unseen if it had only just come.
#[test]
fn a_draft_that_waits_for_an_upload_is_back_once_that_is_no_command_any_more() {
    type Way = (&'static str, fn(&mut Run), &'static str);
    let ways: [Way; 6] = [
        (
            "a text typed below it",
            |run| {
                run.app.perform(Action::Newline);
                run.app.perform(Action::Newline);
                run.type_text("hello");
            },
            "/upload photo\n\nhello",
        ),
        (
            "a pasted text with two paragraphs",
            |run| run.app.on_event(InputEvent::Paste(" x\n\nhello".into())),
            "/upload photo x\n\nhello",
        ),
        (
            "taken away, and another text",
            |run| {
                run.take_back("/upload photo".len());
                run.pause();
                run.type_text("hello");
            },
            "hello",
        ),
        (
            "half taken away",
            |run| {
                run.take_back("ad photo".len());
                run.pause();
                run.take_back("/uplo".len());
                run.type_text("hello");
            },
            "hello",
        ),
        (
            "without its slash",
            |run| {
                run.app.composer.set_text_with_cursor("/upload photo", 0);
                run.key(KeyCode::Delete);
            },
            "upload photo",
        ),
        (
            "another command, taken away as well",
            |run| {
                run.take_back("/upload photo".len());
                run.type_text("/me");
                run.pause();
                run.take_back("/me".len());
                run.type_text("hello");
            },
            "hello",
        ),
    ];
    for (name, way, below) in ways {
        for came_late in [false, true] {
            for thread in [false, true] {
                let why = format!("{name}, came late: {came_late}, thread: {thread}");
                let mut run = Run::new(thread);
                if came_late {
                    run.type_text("/upload photo");
                    run.answer();
                } else {
                    run.answer();
                    run.pause();
                    run.app.perform(Action::Attach);
                    run.type_text("photo");
                }
                assert_eq!(run.composer(), "/upload photo", "{why}");
                assert_eq!(run.held(), OLD, "{why}");
                way(&mut run);
                let both = format!("{OLD}\n\n{below}");
                assert_eq!(run.composer(), both, "{why}");
                if came_late {
                    // (An `/upload` with a text below it is not run at all.)
                    run.key(KeyCode::Enter);
                    run.work();
                    assert!(run.sent.iter().all(|sent| sent == below), "{why}");
                    assert!(run.app.draft_text(&run.scope).starts_with(OLD), "{why}");
                } else {
                    run.pause();
                    assert_eq!(run.held(), both, "{why}");
                    assert_eq!(run.after_a_restart(), both, "{why}");
                }
            }
        }
    }
}

/// While the command is taken away, letter by letter, the draft stays in the store; and it is
/// in the message box again after Esc, or after the conversation was left.
#[test]
fn a_draft_is_stored_all_the_while_a_command_above_it_is_taken_away() {
    for thread in [false, true] {
        for escape in [false, true] {
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.app.perform(Action::Attach);
            for _ in 0.."/upload ".len() {
                run.take_back(1);
                run.pause();
                assert_eq!(run.held(), OLD);
                assert!(
                    !run.composer().contains(OLD),
                    "another Backspace is for that"
                );
            }
            if escape {
                run.key(KeyCode::Esc);
            } else {
                run.app.perform(Action::OpenRoom(1));
                run.app.perform(Action::OpenRoom(0));
                if thread {
                    run.app.rooms[0].messages = vec![Message {
                        item: Some(ItemRef::Event("$e0".to_owned())),
                        ..Message::default()
                    }];
                    run.app.open_thread(0);
                }
            }
            assert_eq!(run.composer(), OLD, "thread: {thread}, Esc: {escape}");
        }
    }
}

/// Asking for a file again, over what was written below the last `/upload`, puts that and the
/// draft behind the new one; and a caption that is a command itself is not dropped beside a
/// draft that is aside.
#[test]
fn asking_for_a_file_twice_keeps_every_draft() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.app.perform(Action::Attach);
    run.app.perform(Action::Newline);
    run.app.perform(Action::Newline);
    run.type_text("hello");
    run.app.perform(Action::Attach);
    assert_eq!(run.composer(), "/upload ");
    run.pause();
    let all = format!("{OLD}\n\n/upload \n\nhello");
    assert_eq!(run.held(), all);
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), all);

    // Whatever has put a text in the place of the command.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.app.perform(Action::Attach);
    run.app.composer.set_text("hello");
    assert_eq!(
        run.app.draft_text(&run.scope),
        format!("{OLD}\n\nhello"),
        "whatever is in the message box"
    );
    run.app.perform(Action::Attach);
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), format!("{OLD}\n\nhello"));

    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.app.stash_draft_for_command("/me waves");
    run.app.perform(Action::Attach);
    run.pause();
    let all = format!("{OLD}\n\n/me waves");
    assert_eq!(run.held(), all);
    assert_eq!(run.after_a_restart(), all);
}

/// Another command over an `/upload`: what waits for that waits for the other one, and the
/// `/upload` itself is no draft.
#[test]
fn another_command_over_an_upload_keeps_the_draft_that_waits() {
    let mut run = Run::new(false);
    run.type_text("/upload photo");
    run.answer();
    run.app.stash_draft_for_command("/me ");
    run.type_text("waves");
    assert_eq!(run.app.draft_text(&run.scope), OLD);
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), OLD);
}

/// The app is closed without a worker, before the drafts file was read. This run has stored a
/// newer draft a while ago, and has nothing to write: the file does not stay as it was, or
/// the next start would put its text in the place of that, or above it.
#[test]
fn a_drafts_file_that_a_quit_has_read_is_written_anew_or_goes() {
    for (file, below_stored) in [("", false), (OLD, false), (OLD, true), ("", true)] {
        for logged_out in [false, true] {
            let why = format!("{file:?}, below: {below_stored}, logged out: {logged_out}");
            let mut run = Run::new(false);
            run.answer();
            run.pause();
            run.clear();
            run.type_text("the new draft");
            run.pause();
            assert_eq!(run.held(), "the new draft", "{why}");
            run.app.perform(Action::OpenRoom(1));
            run.app
                .age_sent_draft_for_test("!a:x", Duration::from_secs(11));
            match logged_out {
                true => run.must_log_in_again(),
                false => run.crash(),
            }
            let left = run.quit_before_the_file_is_read(&[(file, below_stored)]);
            assert_eq!(left, [], "{why}");
            let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
            next.answer();
            assert_eq!(next.composer(), "the new draft", "{why}");
        }
    }

    // What this run knows nothing of is in it afterwards.
    let mut run = Run::new(false);
    run.crash();
    let left = run.quit_before_the_file_is_read(&[(KEPT, true)]);
    assert_eq!(left, [(KEPT.to_owned(), true)]);

    // A file that is left alone is neither.
    let mut run = Run::new(false);
    run.crash();
    run.app.mark_pending_drafts_file_locked();
    assert!(run.app.pending_drafts_to_read_before_quit().is_none());
    assert!(run.app.take_unsaved_drafts_for_quit().is_none());
    assert!(run.app.take_pending_drafts_at_close().is_none());
}

/// The file of one account was to be changed as its session ended for good, and another
/// account finds one there that is left alone (of a newer version, or it cannot be read).
#[test]
fn a_drafts_file_that_is_left_alone_is_not_changed_for_the_account_before() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    run.work();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    let bob = "@bob:x".to_owned();
    run.app.on_matrix(MatrixEvent::LoggedIn { user_id: bob });
    run.app.mark_pending_drafts_file_locked();
    assert!(run.app.take_pending_drafts_left().is_none());
    run.app.clear_pending_drafts_file_locked();
    assert!(run.app.take_pending_drafts_at_close().is_none());
}

/// The drafts file is looked for, and the session ends for good; another account logs in before
/// the answer comes. That there is none for the first says nothing of the file of the second:
/// it is still to be read, and what was stored as its session began is known until then.
#[test]
fn that_one_account_has_no_drafts_file_says_nothing_of_the_next() {
    const BOB: &str = "@bob:x";
    let mut run = Run::new(false);
    assert_eq!(run.app.take_pending_drafts_load_user().as_deref(), Some(ME));
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    run.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: BOB.to_owned(),
    });
    run.app
        .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
    run.app.perform(Action::OpenRoom(0));
    run.answer();
    run.pause();
    run.type_text("!");
    run.pause();

    run.app.no_pending_drafts_file(ME);
    assert!(!run.app.offline_drafts.file_is_settled());
    let to_read = run.app.pending_drafts_to_read_before_quit();
    assert_eq!(to_read.as_deref(), Some(BOB));
    // An earlier run was killed after it had stored this, before it could remove the file.
    let draft = PendingDraft {
        room_id: run.scope.0.clone(),
        thread: None,
        text: OLD.to_owned(),
        below_stored: false,
    };
    assert!(
        run.app
            .restore_and_flush_pending_drafts(BOB, vec![draft.clone()])
    );
    run.pause();
    assert_eq!(run.composer(), format!("{OLD}!"));
    assert_eq!(run.held(), format!("{OLD}!"));

    // His own answer settles it.
    let mut run = Run::new(false);
    assert!(!run.app.offline_drafts.file_is_settled());
    run.app.no_pending_drafts_file(ME);
    assert!(run.app.offline_drafts.file_is_settled());
    assert!(run.app.pending_drafts_to_read_before_quit().is_none());
}

/// The session ends for good, and its store goes with it: the drafts the app was told of are
/// all there is of them. They are there after a new login, and in the file of a quit before
/// that; what was deleted in the last moment is not.
#[test]
fn a_session_that_ends_for_good_takes_no_draft_with_it() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.new_device();
    assert_eq!((run.composer(), run.held()), (OLD, OLD));

    // Of a conversation that was left.
    let mut run = Run::new(false);
    run.answer();
    run.app.perform(Action::OpenRoom(1));
    run.new_device();
    assert_eq!(run.held(), OLD);

    // Written long ago.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("!");
    run.pause();
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let kept = run.quit_file().expect("nothing else has it");
    assert_eq!(kept.text, format!("{OLD}!"));

    // Deleted, and the store was not told yet. The drafts file has it still, or never had.
    for of_the_file in [false, true] {
        let mut run = Run::new(false);
        if of_the_file {
            run.store.held.clear();
            run.store.full = true;
            run.read_file(KEPT, false);
            run.pause();
            assert!(!run.file_goes(), "the store has not taken it");
            run.store.full = false;
        } else {
            run.answer();
            run.pause();
        }
        run.key(KeyCode::Left);
        run.clear();
        assert_eq!(run.composer(), "");
        run.new_device();
        assert_eq!((run.composer(), run.held()), ("", ""), "{of_the_file}");
        assert_eq!(run.file_goes(), of_the_file);
        assert!(run.quit_file().is_none(), "{of_the_file}");
    }
}

/// A draft is deleted, and the session ends for good before the store was told: that is gone,
/// so nothing is kept to delete there. Not for a quit to write, nor for the drafts file to wait
/// for, be it the draft of the open conversation or of one that was left.
#[test]
fn a_draft_deleted_as_its_store_goes_leaves_no_empty_one_behind() {
    for of_the_file in [false, true] {
        for left in [false, true] {
            let ended = || {
                let mut run = Run::new(false);
                if of_the_file {
                    run.store.held.clear();
                    run.store.full = true;
                    run.read_file(KEPT, false);
                    run.pause();
                } else {
                    run.answer();
                    run.pause();
                }
                run.key(KeyCode::Left);
                run.clear();
                assert_eq!(run.composer(), "");
                if left {
                    run.app.perform(Action::OpenRoom(1));
                }
                run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
                run
            };
            let said = format!("of the file: {of_the_file}, left: {left}");
            let kept = &ended().app.offline_drafts;
            let bucket = kept.by_owner.get(ME);
            assert!(bucket.is_none() && kept.file_waits.is_empty(), "{said}");
            assert_eq!(ended().file_goes(), of_the_file, "{said}");
            assert!(ended().quit_file().is_none(), "{said}");
        }
    }
}

/// Nobody has touched the stored draft that the text of the drafts file is to replace: so it
/// is also after a new login, whether its room is listed by then or not, and at a quit.
#[test]
fn an_untouched_draft_is_replaced_by_the_drafts_file_also_after_a_new_login() {
    let ended = || {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.store.held.clear();
        run.store.first.clear();
        run
    };
    let mut run = ended();
    run.log_in();
    run.work();
    run.read_file(KEPT, false);
    run.work();
    assert_eq!((run.composer(), run.held()), (KEPT, KEPT));

    let mut run = ended();
    let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
    // (The next login has a new store, of which the file knows nothing.)
    assert_eq!(left, [(KEPT.to_owned(), true)]);

    // The new store has it since a while, and the session has ended once more. (Unless it told
    // what it had before, that may be anything.)
    for file in [KEPT, "another draft", ""] {
        for told in [false, true] {
            let mut run = ended();
            run.log_in();
            run.work();
            assert_eq!(run.held(), OLD);
            if told {
                run.answer();
            }
            run.app
                .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
            run.must_log_in_again();
            let left = run.quit_before_the_file_is_read(&[(file, false)]);
            assert_eq!(left, [(file.to_owned(), !told)]);
        }
    }

    for refused in [false, true] {
        let mut run = ended();
        run.store.full = refused;
        run.app
            .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
        run.work();
        run.read_file(KEPT, false);
        run.store.full = false;
        run.app
            .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
        run.pause();
        assert_eq!((run.composer(), run.held()), (KEPT, KEPT), "{refused}");
    }
}

/// Two drafts wait for their rooms to be listed, and one of them is: the other one waits on.
#[test]
fn a_draft_waits_for_its_room_also_as_another_one_is_put_back() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("!");
    run.app.perform(Action::OpenRoom(1));
    run.type_text("for b");
    run.pause();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    // (The client does not know the rooms yet, and so the store takes nothing for them.)
    run.store = Store {
        full: true,
        ..Store::default()
    };
    run.app
        .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    run.work();
    run.store.full = false;
    run.app.on_matrix(MatrixEvent::Rooms(vec![listed("!a:x")]));
    run.app
        .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
    run.work();
    assert_eq!(run.held(), format!("{OLD}!"));
    assert_eq!(run.store.held(&("!b:x".to_owned(), None)), "for b");
}

/// The stored draft has just come, and is taken away at once: what is written then is the
/// user's, also where it begins with the same letters.
#[test]
fn a_text_that_begins_like_a_draft_just_deleted_goes_whole() {
    let mut run = Run::new(false);
    run.answer();
    run.take_back(OLD.len());
    assert_eq!(run.composer(), "");
    run.type_text(KEPT);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [KEPT]);
    assert_eq!(run.composer(), "");
}

/// A stored draft has just come and waits for a command, unseen, as its conversation is left.
/// Then the connection stops, and the last message there, which nobody has confirmed, comes
/// back above it: neither is given up with the command. Whatever the user does in between.
#[test]
fn a_message_that_comes_back_above_an_unseen_draft_leaves_it_unseen() {
    for command in ["/upload ", "/me "] {
        for at_once in [true, false] {
            let mut run = Run::new(false);
            run.type_text("hi");
            run.key(KeyCode::Enter);
            let text = run.store.first(&run.scope);
            run.app.on_matrix(MatrixEvent::Draft {
                room_id: "!a:x".to_owned(),
                thread: None,
                text,
            });
            assert_eq!(run.composer(), OLD);
            match command {
                "/upload " => run.app.perform(Action::Attach),
                _ => run.app.stash_draft_for_command(command),
            }
            run.app.perform(Action::OpenRoom(1));
            if !at_once {
                run.type_text("elsewhere");
            }
            run.crash();
            run.app.perform(Action::OpenRoom(0));
            assert_eq!(run.composer(), command);
            run.clear();
            let both = format!("hi\n\n{OLD}");
            let left = run.app.draft_text(&run.scope);
            assert_eq!(left, both, "{command}, at once: {at_once}");
            if command != "/upload " {
                // (Ctrl-C takes only the command away: what is aside for it waits for Esc.)
                assert_eq!(run.composer(), "");
                run.key(KeyCode::Esc);
            }
            assert_eq!(run.composer(), both, "{command}, at once: {at_once}");
        }
    }

    // A message alone is the user's own, and goes with the command.
    let mut run = Run::new(false);
    run.store.held.clear();
    run.answer();
    run.type_text("hi");
    run.key(KeyCode::Enter);
    run.app.perform(Action::Attach);
    run.app.perform(Action::OpenRoom(1));
    run.crash();
    run.app.perform(Action::OpenRoom(0));
    assert_eq!(run.app.draft_text(&run.scope), "hi");
    run.clear();
    assert_eq!(run.composer(), "");
}

/// The text of the drafts file comes right after the conversation was left, where a stored
/// draft waits unseen for a command.
#[test]
fn the_drafts_file_above_an_unseen_draft_leaves_it_unseen() {
    let mut run = Run::new(false);
    run.answer();
    run.app.perform(Action::Attach);
    run.app.perform(Action::OpenRoom(1));
    run.read_file("of the file", true);
    run.app.perform(Action::OpenRoom(0));
    assert_eq!(run.composer(), "/upload ");
    run.clear();
    assert_eq!(run.composer(), format!("of the file\n\n{OLD}"));
}

/// The connection stops, and as it is back the session has ended: with the password asked for,
/// for good, or with a store that cannot be opened. What the user deleted or put right in the
/// last moment is not brought back by what was kept for the connection.
#[test]
fn a_text_taken_away_just_before_the_session_ends_without_a_worker_stays_away() {
    let ends: [fn() -> MatrixEvent; 3] = [
        || MatrixEvent::NeedLogin { reason: None },
        || MatrixEvent::Blocked {
            hold: crate::matrix::Hold::Unreadable,
            reason: "not now".into(),
        },
        || MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: ME.into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        },
    ];
    for end in ends {
        let for_good = matches!(end(), MatrixEvent::NeedLogin { .. });
        let said = format!("{:?}", end());

        // Stored just before the connection stopped, or long before, and deleted since.
        for long_ago in [false, true] {
            let mut run = Run::new(false);
            run.answer();
            run.type_text("!");
            run.pause();
            if long_ago {
                run.app
                    .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
            }
            run.crash();
            run.clear();
            assert_eq!(run.composer(), "");
            run.session_ends_after_a_crash(end());
            let there = (run.composer(), run.held());
            assert_eq!(there, ("", ""), "{said}, long ago: {long_ago}");
            assert!(run.quit_file().is_none(), "{said}");
        }

        // Written on without a connection, and put right again.
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.crash();
        run.type_text(" w1");
        run.pause();
        run.take_back(3);
        run.session_ends_after_a_crash(end());
        assert_eq!((run.composer(), run.held()), (OLD, OLD), "{said}");

        // The user was not shown what the store holds.
        let mut run = Run::new(false);
        run.crash();
        run.type_text("w1");
        run.pause();
        run.take_back(2);
        run.session_ends_after_a_crash(end());
        let left = if for_good { "" } else { OLD };
        assert_eq!((run.composer(), run.held()), (left, left), "{said}");

        // What is still there is kept.
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.crash();
        run.type_text(" w1");
        run.pause();
        run.type_text(" w2");
        run.session_ends_after_a_crash(end());
        let kept = format!("{OLD} w1 w2");
        assert_eq!((run.composer(), run.held()), (&*kept, &*kept), "{said}");
    }

    // Written below a draft the user was not shown, and stored long before: the store is gone,
    // and with it all there was of the two.
    let mut run = Run::new(false);
    run.type_text("w1");
    run.pause();
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.crash();
    run.take_back(2);
    run.session_ends_after_a_crash(ends[0]());
    assert_eq!((run.composer(), run.held()), ("", ""));
}

/// The same text comes twice for a conversation where a command is being written: from the
/// drafts file and from the store, which had refused that of the file, or as a message that
/// comes back. It is there once, and as little seen as before.
#[test]
fn a_draft_that_comes_twice_behind_a_command_is_still_unseen() {
    for command in ["/upload ", "/me "] {
        for (left_first, message) in [(false, ""), (false, OLD), (true, OLD), (true, "the old ")] {
            let mut run = Run::new(false);
            let text = if message.is_empty() { OLD } else { message };
            let text = text.trim();
            if !message.is_empty() {
                run.store.held.clear();
                run.type_text(message);
                run.key(KeyCode::Enter);
            }
            match command {
                "/upload " => run.app.perform(Action::Attach),
                _ => run.app.stash_draft_for_command(command),
            }
            assert_eq!(run.composer(), command);
            if message.is_empty() {
                run.store.full = true;
                run.read_file(text, true);
                run.work();
                run.store.full = false;
                run.answer();
            } else {
                run.read_file(text, true);
                if left_first {
                    run.app.perform(Action::OpenRoom(1));
                }
                run.crash();
                run.app.perform(Action::OpenRoom(0));
            }
            assert_eq!(run.composer(), command);
            let said = format!("{command}, left first: {left_first}, {message:?}");
            assert_eq!(run.app.draft_text(&run.scope).trim(), text, "{said}");
            if command == "/upload " {
                run.clear();
                assert_eq!(run.composer().trim(), text, "{said}");
                continue;
            }
            // The command becomes a message, which goes without what comes back above it.
            run.take_back(command.len());
            run.type_text("hi");
            assert_eq!(run.composer(), format!("{text}\n\nhi"), "{said}");
            if message.is_empty() {
                run.key(KeyCode::Enter);
                run.work();
                assert_eq!(run.sent, ["hi"], "{said}");
                assert_eq!(run.composer(), text, "{said}");
            }
        }
    }
}

/// A command was deleted, for which a draft is aside. The user opens a thread, by its first
/// message or by a jump into it, and comes back: the draft is in the message box.
#[test]
fn a_draft_aside_for_a_deleted_command_is_back_after_a_look_into_a_thread() {
    for jump in [false, true] {
        for editing in [false, true] {
            let mut run = Run::new(false);
            run.store.held.clear();
            run.answer();
            run.type_text("mine");
            run.app.stash_draft_for_command("/me ");
            run.clear();
            assert_eq!(run.composer(), "");
            if editing {
                run.app.timeline.selected = Some(1);
                run.app.perform(Action::Edit);
                assert!(matches!(run.app.compose_mode, ComposeMode::Edit(_)));
            }
            match jump {
                true => run.app.enter_thread_from_jump("$e0".to_owned()),
                false => run.app.open_thread(0),
            }
            assert!(run.app.thread_open());
            assert_eq!(run.composer(), "");
            run.app.close_thread();
            let said = format!("jump: {jump}, editing: {editing}");
            assert_eq!(run.composer(), "mine", "{said}");
            run.pause();
            assert_eq!(run.held(), "mine", "{said}");
        }
    }
}

/// Two drafts of a conversation, of which the user has not touched the older one: the text of
/// the drafts file goes below it, whether the file is merged or a quit writes it anew.
#[test]
fn a_quit_puts_the_text_of_the_drafts_file_where_merging_it_does() {
    let ended = || {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.store.held.clear();
        run.store.first.clear();
        run
    };
    let both = format!("{OLD}\n\nof the file");
    let mut run = ended();
    run.log_in();
    run.work();
    run.read_file("of the file", true);
    run.work();
    assert_eq!((run.composer(), run.held()), (&*both, &*both));

    let left = ended().quit_before_the_file_is_read(&[("of the file", true)]);
    assert_eq!(left, [(both, true)]);
}

const WAITED: &str = "it waited to be sent";

/// The store of a new session has messages that waited, of which the user has written the last
/// one again before they heard of that: they had missed it. None of them is given for what the
/// session before was told, whose text the drafts file replaces.
#[test]
fn what_waited_stays_though_the_user_has_written_the_last_of_it_again() {
    for waited in ["first\n\nsecond", "second"] {
        for quits in [false, true] {
            let case = format!("{waited:?} {quits}");
            let mut run = Run::on(Store::default(), ("!a:x".to_owned(), None));
            run.new_device_with(waited);
            run.type_text("second");
            run.pause();
            assert_eq!(run.held(), waited, "{case}");
            run.answer();
            assert_eq!(run.composer(), waited, "{case}");
            if quits {
                run.must_log_in_again();
                let left = run.quit_before_the_file_is_read(&[("of the file", false)]);
                let [(text, below_stored)] = &left[..] else {
                    panic!("one draft: {left:?}");
                };
                // (Below what the store has, which is not lost with that.)
                let there = super::holds(text, waited) || *below_stored;
                assert!(there && super::holds(text, "of the file"), "{left:?}");
            } else {
                run.read_file("of the file", false);
                run.pause();
                // (Below what is not known to be the user's, above what is.)
                let all = match waited {
                    "second" => "of the file\n\nsecond",
                    _ => "first\n\nof the file\n\nsecond",
                };
                assert_eq!(run.composer(), all, "{case}");
                assert_eq!(run.held(), run.composer(), "{case}");
            }
        }
    }
}

/// A session that ends for good as well hands on what came back and is still there. It is the
/// same text, and is there once, also with something else that waited above it. What the user
/// has taken away, and does not wait any more, is not there.
#[test]
fn what_waited_is_there_once_after_a_second_end() {
    let more = "and so did this";
    let again = format!("{more}\n\n{WAITED}");
    for (second, taken_away) in [
        (WAITED, true),
        (&*again, true),
        (more, true),
        (WAITED, false),
        (&*again, false),
    ] {
        for quits in [false, true] {
            let case = format!("{second:?} {taken_away} {quits}");
            let mut run = Run::on(Store::default(), ("!a:x".to_owned(), None));
            run.new_device_with(WAITED);
            run.answer();
            assert_eq!(run.composer(), WAITED);
            run.pause();
            if taken_away {
                // The user has seen it, and the store does not hear of this any more.
                run.key(KeyCode::Left);
                run.clear();
                assert_eq!(run.composer(), "");
            }
            run.new_device_with(second);
            run.answer();
            assert_eq!(run.composer(), second, "{case}");
            let all = format!("{second}\n\n{KEPT}");
            if quits {
                run.must_log_in_again();
                let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
                assert_eq!(left, [(all, false)], "{case}");
            } else {
                run.read_file(KEPT, false);
                run.pause();
                assert_eq!((run.composer(), run.held()), (&*all, &*all), "{case}");
            }
        }
    }
}

/// The store of a session that goes on gets drafts, too, when an old one opens only at a later
/// start of the worker. The app has read its draft by then, and changes it: that takes the
/// place of nothing the user has not seen.
#[test]
fn what_comes_back_at_a_later_start_of_the_worker_is_not_written_over() {
    let above = |text: &str| format!("{WAITED}\n\n{text}");
    for (asked_again, more) in [
        (false, ""),
        (false, ", longer"),
        (true, ""),
        (true, ", longer"),
    ] {
        let case = format!("{asked_again} {more:?}");
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        if asked_again {
            run.must_log_in_again();
        } else {
            run.crash();
            run.type_text(more);
        }
        run.store.first.clear();
        run.store.held.insert(run.scope.clone(), above(OLD));
        run.app
            .on_matrix(MatrixEvent::DraftsCameBack(Some(vec![run.scope.clone()])));
        if asked_again {
            run.log_in();
        } else {
            run.worker_is_back();
        }
        run.answer();
        if asked_again {
            run.type_text(more);
        }
        run.pause();
        assert!(
            run.composer().starts_with(WAITED),
            "{case}: {}",
            run.composer()
        );
        assert!(run.composer().ends_with(&format!("{OLD}{more}")), "{case}");
        assert_eq!(run.held(), run.composer(), "{case}");
    }
}

/// So it is with the drafts file, which an earlier run has written with the stored draft in
/// view, but without what came back since.
#[test]
fn a_drafts_file_from_before_drafts_came_back_replaces_nothing() {
    for (answered_first, known) in [(false, false), (false, true), (true, false), (true, true)] {
        let store = Store {
            held: [(("!a:x".to_owned(), None), WAITED.to_owned())].into(),
            ..Store::default()
        };
        let mut run = Run::on(store, ("!a:x".to_owned(), None));
        run.must_log_in_again();
        // (Or the store cannot tell where.)
        let places = known.then(|| vec![run.scope.clone()]);
        run.app.on_matrix(MatrixEvent::DraftsCameBack(places));
        run.log_in();
        if answered_first {
            run.answer();
        }
        run.read_file(KEPT, false);
        run.work();
        if !answered_first {
            run.answer();
        }
        run.pause();
        let both = format!("{WAITED}\n\n{KEPT}");
        assert_eq!(
            (run.composer(), run.held()),
            (&*both, &*both),
            "{answered_first} {known}"
        );
    }
}

/// The app keeps the draft of a conversation over the end of a session, and what waited there
/// to be sent is a draft in the new store by then. The user has not seen it there, whatever
/// they saw of the store before: theirs goes below it, also if the session was first to be
/// confirmed again.
#[test]
fn a_draft_kept_over_the_end_goes_below_what_waited_to_be_sent() {
    for thread in [false, true] {
        for stored in [false, true] {
            for asked_again_first in [false, true] {
                let case = format!("{thread} {stored} {asked_again_first}");
                let mut run = Run::new(thread);
                run.answer();
                run.type_text(", longer");
                if stored {
                    run.pause();
                }
                if asked_again_first {
                    run.must_log_in_again();
                }
                run.new_device_with(WAITED);
                let both = format!("{WAITED}\n\n{OLD}, longer");
                assert_eq!(run.held(), both, "{case}");
                run.answer();
                assert_eq!(run.composer(), both, "{case}");
                assert_eq!(run.after_a_restart(), both, "{case}");
            }
        }
    }
}

/// The same through the drafts file, whichever run reads it: the one that logs in, or, as that
/// one ended before, the next.
#[test]
fn a_draft_the_file_kept_over_the_end_goes_below_what_waited_to_be_sent() {
    let both = format!("{WAITED}\n\n{OLD}, longer");
    for (stored, next_run_reads) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut run = Run::new(false);
        run.answer();
        run.type_text(", longer");
        if stored {
            run.pause();
        }
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let kept = run.quit_file().expect("the text is kept");

        let mut next = Run::on(Store::default(), run.scope.clone());
        next.new_device_with(WAITED);
        if next_run_reads {
            next = Run::on(std::mem::take(&mut next.store), run.scope.clone());
            next.store.first.clear();
        }
        next.read_file(&kept.text, kept.below_stored);
        next.work();
        assert_eq!(next.held(), both, "{stored} {next_run_reads}");
        next.answer();
        assert_eq!(next.composer(), both, "{stored} {next_run_reads}");
        assert_eq!(next.after_a_restart(), both, "{stored} {next_run_reads}");
    }
}

/// A file from before the end (or of 1.9.3, which wrote it so over the end) has its text as
/// what the user made of the stored draft. That store is gone: the text takes the place of
/// nothing in the new one, whether the file is read before the login or after it, or written
/// back at a quit.
#[test]
fn a_drafts_file_from_before_the_end_replaces_nothing_in_the_new_store() {
    let both = format!("{WAITED}\n\n{KEPT}");
    let mut run = Run::new(false);
    run.new_device_with(WAITED);
    run.read_file(KEPT, false);
    run.work();
    assert_eq!(run.held(), both);
    run.answer();
    assert_eq!(run.composer(), both);
    assert_eq!(run.after_a_restart(), both);

    // The new store's was told before the file was read.
    let mut run = Run::new(false);
    run.new_device_with(WAITED);
    run.answer();
    assert_eq!(run.composer(), WAITED);
    run.read_file(KEPT, false);
    run.pause();
    assert_eq!((run.composer(), run.held()), (&*both, &*both));
    assert_eq!(run.after_a_restart(), both);

    // Or it is not read at all.
    let mut run = Run::new(false);
    run.new_device_with(WAITED);
    run.answer();
    run.must_log_in_again();
    let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
    assert_eq!(left, [(both.clone(), false)]);

    // What this run kept from the old store, and the file has a newer version of, is there in
    // that version only.
    for quits in [false, true] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.new_device_with(WAITED);
        run.answer();
        assert_eq!(run.composer(), format!("{WAITED}\n\n{OLD}"));
        if quits {
            run.must_log_in_again();
            let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
            assert_eq!(left, [(both.clone(), false)]);
        } else {
            run.read_file(KEPT, false);
            run.pause();
            assert_eq!((run.composer(), run.held()), (&*both, &*both));
        }
    }

    // Nor as that session has ended for good, too: what waited is only in this run then.
    for again in [false, true] {
        let mut run = Run::new(false);
        run.new_device_with(WAITED);
        run.answer();
        // (Something else waited in that one.)
        if again {
            run.new_device_with("and so did this");
            run.answer();
            run.read_file(KEPT, false);
            run.pause();
            let all = format!("and so did this\n\n{both}");
            assert_eq!((run.composer(), run.held()), (&*all, &*all));

            run = Run::new(false);
            run.new_device_with(WAITED);
            run.answer();
        }
        match again {
            true => {
                run.new_device();
                run.read_file(KEPT, false);
                run.work();
                assert_eq!(run.held(), both);
            }
            false => {
                run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
                let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
                assert_eq!(left, [(both.clone(), true)]);
            }
        }
    }

    // Nor in the next run, if this one is killed before the store has taken it (which takes
    // nothing for a room the client does not know yet).
    for merged_first in [false, true] {
        let mut run = Run::new(false);
        run.store.full = true;
        if merged_first {
            run.read_file(KEPT, false);
            run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        } else {
            run.new_device_with(WAITED);
            run.read_file(KEPT, false);
        }
        let left = run.app.take_pending_drafts_left();
        let left = left.expect("the file is written anew").drafts;
        let left: Vec<_> = left.iter().map(|it| (&*it.text, it.below_stored)).collect();
        assert_eq!(left, [(KEPT, true)], "{merged_first}");
    }

    let mut run = Run::new(false);
    run.crash();
    let draft = PendingDraft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: KEPT.to_owned(),
        below_stored: false,
    };
    run.app.restore_and_flush_pending_drafts(ME, vec![draft]);
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let kept = run.quit_file().expect("the text is kept");
    assert!(kept.below_stored);
}

/// As the server ends a session, for good or until a login again, the app says once what became
/// of the drafts it knows: the store may not have that yet. Of those nobody has touched it says
/// what it was told, or nothing.
#[test]
fn the_last_of_the_drafts_is_said_as_the_session_ends() {
    let is = |last: &LastDraft, text: &str, below_stored| {
        assert_eq!((&*last.text, last.below_stored), (text, below_stored));
    };
    for for_good in [true, false] {
        let ends = |run: &mut Run| {
            run.last_drafts();
            match for_good {
                true => run.app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
                false => run.must_log_in_again(),
            }
            run.last_drafts()
        };
        for thread in [false, true] {
            // Written on after the store has heard of it.
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.type_text(", longer");
            let last = ends(&mut run);
            assert_eq!(last.len(), 1);
            is(&last[0], &format!("{OLD}, longer"), false);
            assert_eq!(
                (&last[0].room_id, &last[0].thread),
                (&run.scope.0, &run.scope.1)
            );

            // Below what the store has, which was not told yet.
            let mut run = Run::new(thread);
            run.type_text("new");
            let last = ends(&mut run);
            assert_eq!(last.len(), 1);
            is(&last[0], "new", true);

            // Deleted.
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.key(KeyCode::Left);
            run.clear();
            let last = ends(&mut run);
            assert_eq!(last.len(), 1);
            is(&last[0], "", false);

            // Sent, and nothing was written after it.
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.key(KeyCode::Enter);
            run.work();
            assert_eq!(run.sent, [OLD]);
            assert!(ends(&mut run).iter().all(|last| last.text.is_empty()));
            assert_eq!(run.held(), "");
        }
        // Nobody has written anything, nor was told anything.
        assert_eq!(ends(&mut Run::new(false)), []);
    }
    // The session has not ended: its stores cannot be read just now.
    let mut run = Run::new(false);
    run.type_text("new");
    run.app.on_matrix(MatrixEvent::Blocked {
        hold: crate::matrix::Hold::Unreadable,
        reason: String::new(),
    });
    assert_eq!(run.last_drafts(), []);
}

/// The store of the session that has ended has the last of a draft, and the app has let go of its
/// own copy. Whatever the user makes of it before the worker has told what is stored, or after
/// that, it is there once, in the composer, in the store and at the next start; on a new device as
/// with the same one.
#[test]
fn a_draft_that_the_store_has_kept_is_there_once() {
    let whole = format!("{OLD}, longer");
    for (thread, stored, for_good) in [
        (false, false, true),
        (false, true, true),
        (true, false, true),
        (true, true, true),
        (false, false, false),
        (true, true, false),
    ] {
        let logs_in_again = |run: &mut Run| {
            if for_good {
                return run.new_device_with_the_drafts(true);
            }
            run.must_log_in_again();
            run.keeps_the_last();
            assert!(run.quit_file().is_none(), "the store has it");
            run.app.modal = None;
            run.log_in();
        };
        for (at_once, more) in [(false, ""), (true, "!"), (false, "!")] {
            let case = format!("{thread} {stored} {for_good} {at_once} {more:?}");
            let mut run = Run::new(thread);
            run.answer();
            run.type_text(", longer");
            if stored {
                run.pause();
            }
            logs_in_again(&mut run);
            assert_eq!(run.held(), whole, "{case}");
            if at_once {
                run.type_text(more);
                run.pause();
            }
            run.answer();
            if !at_once {
                run.pause();
                run.type_text(more);
            }
            run.pause();
            let now = match at_once {
                // The user wrote it before they saw the other.
                true => format!("{whole}\n\n{more}"),
                false => format!("{whole}{more}"),
            };
            assert_eq!((run.composer(), run.held()), (&*now, &*now), "{case}");
            assert_eq!(run.after_a_restart(), now, "{case}");
        }

        // Sent, or taken away.
        for sent in [false, true] {
            let mut run = Run::new(thread);
            run.answer();
            run.type_text(", longer");
            if stored {
                run.pause();
            }
            logs_in_again(&mut run);
            run.answer();
            run.pause();
            match sent {
                true => run.key(KeyCode::Enter),
                false => run.clear(),
            }
            run.pause();
            let case = format!("{thread} {stored} {for_good} {sent}");
            assert_eq!(run.sent.len(), usize::from(sent), "{case}");
            assert_eq!((run.composer(), run.held()), ("", ""), "{case}");
            assert_eq!(run.after_a_restart(), "", "{case}");
        }
    }
}

/// The app lets go of what the store has for certain, and of nothing else: not of the other
/// drafts, nor because of the store of another account, or of a later answer.
#[test]
fn the_app_lets_go_only_of_drafts_that_the_store_has_kept() {
    for for_good in [true, false] {
        let mut run = Run::new(false);
        run.answer();
        run.type_text(", longer");
        run.pause();
        run.app.perform(Action::OpenRoom(1));
        run.type_text("another");
        run.app.note_draft();
        match for_good {
            true => run.app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
            false => run.must_log_in_again(),
        }
        let last = run.last_drafts();
        assert_eq!(last.len(), 2);
        let here = |run: &Run| {
            let mut here: Vec<String> = run
                .app
                .drafts_here(Some(ME))
                .into_iter()
                .filter(|(_, is_one)| *is_one)
                .map(|((room, _), _)| room)
                .collect();
            here.sort();
            here
        };
        let kept = |run: &mut Run, user_id: &str, rooms: &[&str]| {
            let places = rooms.iter().map(|room| ((*room).to_owned(), None));
            run.app.on_matrix(MatrixEvent::DraftsKept {
                user_id: user_id.to_owned(),
                places: places.collect(),
            });
        };
        kept(&mut run, "@bob:x", &["!a:x", "!b:x"]);
        kept(&mut run, ME, &["!elsewhere:x"]);
        assert_eq!(here(&run), ["!a:x", "!b:x"]);
        kept(&mut run, ME, &["!a:x"]);
        assert_eq!(here(&run), ["!b:x"]);
        let file = run.app.take_unsaved_drafts_for_quit().unwrap().drafts;
        let file: Vec<&str> = file.iter().map(|draft| draft.text.as_str()).collect();
        assert_eq!(file, ["another"], "the store does not have it");
    }
}

/// So it is where the new store takes nothing at first: what the user writes meanwhile stays
/// below it.
#[test]
fn a_draft_that_the_store_has_kept_is_there_once_though_the_new_one_is_full() {
    for thread in [false, true] {
        let mut run = Run::new(thread);
        run.answer();
        run.type_text(", longer");
        run.store.full = true;
        run.new_device_with_the_drafts(true);
        run.work();
        run.app.after_a_pause();
        run.type_text("more");
        run.answer();
        let now = format!("{OLD}, longer\n\nmore");
        assert_eq!(run.composer(), now, "{thread}");
        run.store.full = false;
        run.pause();
        run.app.retry_unsaved_drafts(Duration::ZERO);
        run.work();
        assert_eq!(run.held(), now, "{thread}");
        assert_eq!(run.after_a_restart(), now, "{thread}");
    }
}

/// The disk was full as the session ended, or the app was killed: the old store has the draft
/// as it was before, and the app its own. Then both are there, for nothing says which of them
/// the user wants.
#[test]
fn an_earlier_form_that_the_old_store_has_is_not_dropped() {
    let mut run = Run::new(false);
    run.answer();
    run.type_text(", longer");
    run.new_device_with_the_drafts(false);
    run.work();
    run.answer();
    run.pause();
    let both = format!("{OLD}\n\n{OLD}, longer");
    assert_eq!((run.composer(), run.held()), (&*both, &*both));
}

/// The app was closed at the login screen. The drafts file has only what the store does not: if
/// the worker had not answered yet that is all of it, and the same text is still there once.
#[test]
fn a_draft_is_there_once_after_a_quit_at_the_login_screen() {
    let whole = format!("{OLD}, longer");
    for (answered, more, read_first) in [
        (true, "", false),
        (true, "!", false),
        (false, "", false),
        (false, "", true),
        (false, "!", false),
    ] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text(", longer");
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let file = match answered {
            true => {
                run.keeps_the_last();
                run.quit_file()
            }
            false => {
                let kept = run.quit_file();
                run.keeps_the_last();
                kept
            }
        };
        assert_eq!(file.is_some(), !answered);
        let places = vec![run.scope.clone()];
        let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
        next.app
            .on_matrix(MatrixEvent::DraftsCameBack(Some(places)));
        if read_first && let Some(kept) = &file {
            next.read_file(&kept.text, kept.below_stored);
        }
        next.answer();
        if !read_first && let Some(kept) = &file {
            next.read_file(&kept.text, kept.below_stored);
        }
        next.pause();
        next.type_text(more);
        next.pause();
        let now = format!("{whole}{more}");
        let case = format!("{answered} {more:?} {read_first}");
        assert_eq!((next.composer(), next.held()), (&*now, &*now), "{case}");
        assert_eq!(next.after_a_restart(), now, "{case}");
    }
}
