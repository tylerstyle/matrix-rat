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
    ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, below_stored,
};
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
    /// The captions of the files sent so far.
    captions: Vec<String>,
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
                } => self.store.save((room_id, thread), text, below_stored),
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

    fn composer(&self) -> &str {
        self.app.composer.text()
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
