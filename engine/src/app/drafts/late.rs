//! The stored draft of a conversation comes after the user has done something there: tests
//! with a store that does what the worker does (`matrix::drafts`), so that they see what is
//! left in it whatever comes first.
//!
//! In here is what they share: that store ([`Store`]), and an app with a user at it ([`Run`]).

mod after_the_end;
mod begun;
mod coming;
mod commands;
mod drafts_file;
mod interrupted;
mod left_by_a_page;
mod unanswered;
mod unseen;
mod waited;

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use super::{App, PendingDraft, PendingDraftsLoad, Scope};
use crate::action::{Action, Pane};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{
    ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, below_stored,
};
use crate::model::{ItemRef, Message};

pub(super) const ME: &str = "@alice:x";
pub(super) const OLD: &str = "the old draft";

/// The worker's store, as far as drafts go.
#[derive(Default)]
pub(super) struct Store {
    pub(super) held: HashMap<Scope, String>,
    /// What it held for a conversation before anything was written there in this session.
    pub(super) first: HashMap<Scope, String>,
    /// It takes nothing (a full disk).
    pub(super) full: bool,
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
pub(super) struct Run {
    pub(super) app: App,
    pub(super) commands: UnboundedReceiver<MatrixCmd>,
    pub(super) store: Store,
    /// The messages sent so far.
    sent: Vec<String>,
    /// The captions of the files sent so far.
    captions: Vec<String>,
    /// The conversation it is about.
    pub(super) scope: Scope,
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
    pub(super) fn new(thread: bool) -> Self {
        let thread = thread.then(|| "$e0".to_owned());
        let scope = ("!a:x".to_owned(), thread);
        Self::on(Self::old_one(&scope), scope)
    }

    /// A start with `store`.
    fn on(store: Store, scope: Scope) -> Self {
        let mut run = Self::not_logged_in(store, scope);
        run.log_in();
        run
    }

    /// A start with `store` that finds `file`, each text and whether it goes below the stored one,
    /// in the drafts file for the conversation `scope`.
    pub(super) fn with_file(store: Store, scope: Scope, file: &[(&str, bool)]) -> Self {
        let mut run = Self::not_logged_in(store, scope);
        run.finds_file(file);
        run.log_in();
        run
    }

    /// The drafts file is read, for a login that the app hears of next.
    pub(super) fn finds_file(&mut self, file: &[(&str, bool)]) {
        let draft = |(text, below_stored): &(&str, bool)| PendingDraft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text: (*text).to_owned(),
            below_stored: *below_stored,
        };
        let loaded = PendingDraftsLoad::Ready(file.iter().map(draft).collect());
        self.app.drafts_file_was_read(ME, Some(loaded));
    }

    /// The store of one who has [`OLD`] for the conversation `scope`.
    pub(super) fn old_one(scope: &Scope) -> Store {
        Store {
            held: [(scope.clone(), OLD.to_owned())].into(),
            ..Store::default()
        }
    }

    /// The same, before the worker has said who is logged in.
    pub(super) fn not_logged_in(store: Store, scope: Scope) -> Self {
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
        run
    }

    pub(super) fn log_in(&mut self) {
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
    pub(super) fn work(&mut self) -> Vec<String> {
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
                    save,
                } => {
                    if self.store.full || !["!a:x", "!b:x"].contains(&room_id.as_str()) {
                        self.app.on_matrix(MatrixEvent::DraftNotSaved {
                            room_id,
                            thread,
                            save,
                        });
                        continue;
                    }
                    let scope = (room_id.clone(), thread.clone());
                    self.store.save(scope, text, below_stored);
                    self.app.on_matrix(MatrixEvent::DraftSaved {
                        room_id,
                        thread,
                        save,
                    });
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
    pub(super) fn answer(&mut self) {
        let text = self.store.first(&self.scope);
        self.app.on_matrix(MatrixEvent::Draft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text,
        });
        self.work();
    }

    /// The user does nothing for a moment.
    pub(super) fn pause(&mut self) {
        self.app.after_a_pause();
        self.app.save_idle_draft(Duration::ZERO);
        self.work();
    }

    pub(super) fn key(&mut self, code: KeyCode) {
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

    pub(super) fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
    }

    /// The browser's text field has `text` now, with the caret at its end.
    pub(super) fn field(&mut self, text: &str) {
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

    pub(super) fn composer(&self) -> &str {
        self.app.composer.text()
    }

    /// Whether the drafts file is to be removed now.
    pub(super) fn file_goes(&mut self) -> bool {
        let left = self.app.take_pending_drafts_left();
        left.is_some_and(|left| left.drafts.is_empty())
    }

    /// What a quit now writes into the drafts file for the conversation.
    pub(super) fn quit_file(&mut self) -> Option<PendingDraft> {
        let file = self.app.take_unsaved_drafts_for_quit()?;
        file.drafts
            .into_iter()
            .find(|draft| (&draft.room_id, &draft.thread) == (&self.scope.0, &self.scope.1))
    }

    /// The app is closed before it has read the drafts file, which has `file` for the
    /// conversation: each text, and whether it goes below the stored one. What it has after
    /// that, if the worker does nothing any more.
    pub(super) fn quit_before_the_file_is_read(
        &mut self,
        file: &[(&str, bool)],
    ) -> Vec<(String, bool)> {
        let draft = |(text, below_stored): &(&str, bool)| PendingDraft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text: (*text).to_owned(),
            below_stored: *below_stored,
        };
        let mut file: Vec<PendingDraft> = file.iter().map(draft).collect();
        if let Some(owner) = self.app.pending_drafts_to_read_before_quit() {
            let loaded = PendingDraftsLoad::Ready(file.clone());
            self.app.drafts_file_was_read_at_quit(&owner, Some(loaded));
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

    /// The same; what waited to be sent when the session ended is a draft in the new store, and
    /// the app hears where before all else (`matrix::waited`).
    fn new_device_with(&mut self, waited: &str) {
        self.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        self.app.modal = None;
        self.store.held.clear();
        self.store.first.clear();
        if !waited.is_empty() {
            self.store
                .held
                .insert(self.scope.clone(), waited.to_owned());
            self.app.on_matrix(MatrixEvent::DraftsCameBack {
                places: Some(vec![self.scope.clone()]),
                note: None,
            });
        }
        self.log_in();
        self.work();
    }

    fn toast(&self) -> Option<&str> {
        self.app.toast.as_ref().map(|(text, _)| text.as_str())
    }

    pub(super) fn held(&self) -> &str {
        self.store.held(&self.scope)
    }

    /// Quits, and starts again: the draft of the conversation as it is shown then.
    pub(super) fn after_a_restart(mut self) -> String {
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

    pub(super) fn crash(&mut self) {
        self.app.on_worker_crashed(true);
        self.store.first.clear();
    }

    /// The worker is there again, with the session of before.
    pub(super) fn worker_is_back(&mut self) {
        let (handle, commands) = MatrixHandle::for_test();
        self.app.attach_worker(handle);
        self.commands = commands;
        self.app.on_matrix(MatrixEvent::LoggedIn {
            user_id: ME.to_owned(),
        });
        self.work();
    }

    /// The worker has gone and is back. The drafts file could not be read as the app started, and
    /// it can now.
    fn worker_is_back_with_file(&mut self, file: &[(&str, bool)]) {
        self.crash();
        self.finds_file(file);
        self.worker_is_back();
    }

    /// The session has to be confirmed with the password, and is.
    pub(super) fn must_log_in_again(&mut self) {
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

/// What an earlier run left in the drafts file, which this run has not seen.
const KEPT: &str = "the old draft, and more";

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
