//! UI state and handlers for ignoring users, reporting content, and finding people.

use crate::input::{KeyCode, KeyModifiers};
use crate::time::Instant;

use super::{NOT_CONNECTED, bump_search_gen, search_debounce_deadline, take_due_search_debounce};
use crate::lineedit::EditKeys;
use crate::manage::Stage;
use crate::matrix::{MatrixCmd, UserMatch};
use crate::modal::{IgnoredUsersPopup, Modal, ReportForm};
use crate::model::ItemRef;
use crate::ui::hit::InputTarget;

impl super::App {
    /// Whether `user_id` is currently in the session's ignored user list.
    pub(crate) fn is_user_ignored(&self, user_id: &str) -> bool {
        self.ignored_users.contains(user_id)
    }

    /// Sends an ignore or unignore request for `user_id`.
    pub(super) fn send_ignore_user(&mut self, user_id: String, ignore: bool) {
        if user_id.trim().is_empty() {
            return;
        }
        if self.logged_out {
            return self.show_toast("Log in first to manage ignored users");
        }
        if self.is_demo() {
            return self.show_toast("The demo has no account to do this with.");
        }
        if !self.worker_live() {
            return self.show_toast("Not connected; cannot update ignored users right now");
        }
        let request = self.next_request();
        let cmd = if ignore {
            MatrixCmd::IgnoreUser { request, user_id }
        } else {
            MatrixCmd::UnignoreUser { request, user_id }
        };
        self.send_matrix(cmd);
    }

    pub(super) fn open_ignored_users(&mut self) {
        self.open_modal(Modal::IgnoredUsers(IgnoredUsersPopup::new(
            &self.ignored_users,
        )));
    }

    pub(super) fn open_report_modal(&mut self, index: usize) {
        let Some(room_id) = self.room_id() else {
            return;
        };
        let Some(message) = self.messages().get(index) else {
            return;
        };
        let Some(ItemRef::Event(event_id)) = &message.item else {
            return self.show_toast("Only sent messages can be reported");
        };
        if message.own {
            return self.show_toast("You cannot report your own message");
        }
        let sender_id = message.sender_id.clone();
        // With the user ID where someone else goes by the same name.
        let sender_name = message.sender_name().into_owned();
        let already_ignored = sender_id
            .as_deref()
            .is_some_and(|id| self.is_user_ignored(id));
        self.open_modal(Modal::Report(ReportForm::new(
            room_id,
            event_id.clone(),
            sender_id,
            sender_name,
            already_ignored,
        )));
    }

    pub(super) fn on_ignored_users_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        match (code, mods) {
            (KeyCode::Enter, _) => self.unignore_selected(),
            (KeyCode::Delete, m) if m.is_empty() => self.unignore_selected(),
            _ => {
                let keys = EditKeys {
                    delete: false,
                    ..EditKeys::FULL
                };
                self.edit_line(InputTarget::IgnoredFilter, |field| {
                    field.handle_key(code, mods, keys)
                });
            }
        }
    }

    pub(super) fn unignore_selected(&mut self) {
        if !self.row_key_counts() {
            return;
        }
        let user_id = match &self.modal {
            Some(Modal::IgnoredUsers(popup)) => popup.selected_user().map(str::to_owned),
            _ => None,
        };
        if let Some(user_id) = user_id {
            self.send_ignore_user(user_id, false);
        }
    }

    /// A click on a user in the list highlights them, and the next key acts on them.
    pub(super) fn click_ignored_user(&mut self, row: usize) {
        if self.row_click_counts(Some(row))
            && let Some(Modal::IgnoredUsers(popup)) = &mut self.modal
        {
            popup.point_at(row);
        }
    }

    pub(super) fn unignore_at(&mut self, row: usize) {
        if !self.row_click_counts(Some(row)) {
            return;
        }
        let user_id = match &self.modal {
            Some(Modal::IgnoredUsers(popup)) => popup.user_at(row).map(str::to_owned),
            _ => None,
        };
        if let Some(user_id) = user_id {
            self.send_ignore_user(user_id, false);
        }
    }

    pub(super) fn on_report_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Report(form)) = &mut self.modal else {
            return;
        };
        match (code, mods) {
            (KeyCode::Tab, m) if m.is_empty() => form.step(1),
            (KeyCode::BackTab, _) => form.step(-1),
            (KeyCode::Down, m) if m.is_empty() => form.step(1),
            (KeyCode::Up, m) if m.is_empty() => form.step(-1),
            (KeyCode::Char(' '), m) if m.is_empty() && form.focus != ReportForm::REASON => {
                if Some(form.focus) == form.toggle_slot() {
                    form.flip_ignore();
                } else if form.focus == form.submit_slot() {
                    self.submit_report();
                }
            }
            (KeyCode::Enter, _) => self.submit_report(),
            _ if form.focus == ReportForm::REASON => {
                self.type_in(InputTarget::ReportReason, code, mods);
            }
            _ => {}
        }
    }

    pub(super) fn submit_report(&mut self) {
        let is_demo = self.is_demo();
        let worker_live = self.worker_live();
        let Some(Modal::Report(form)) = &mut self.modal else {
            return;
        };
        if self.logged_out {
            form.error = Some("Log in first to report messages".to_owned());
            return;
        }
        if is_demo {
            form.error = Some("The demo has no account to do this with.".to_owned());
            return;
        }
        if !worker_live {
            form.error = Some(NOT_CONNECTED.to_owned());
            return;
        }
        let reason_text = form.reason.as_str().trim().to_owned();
        let reason = (!reason_text.is_empty()).then_some(reason_text);
        let cmd = MatrixCmd::ReportContent {
            room_id: form.room_id.clone(),
            event_id: form.event_id.clone(),
            reason,
        };
        let also_ignore = form.also_ignore;
        let sender_id = form.sender_id.clone();
        self.modal = None;
        self.send_matrix(cmd);
        if also_ignore && let Some(user_id) = sender_id {
            self.send_ignore_user(user_id, true);
        } else {
            self.show_toast("Sending report…");
        }
    }

    pub(super) fn on_ignored_users_list(&mut self, users: Vec<String>) {
        self.ignored_users = users.into_iter().collect();
        self.sync_ignored_modal();
        self.prune_ignored_from_user_search();
        self.refresh_unread_line_for_ignored();
    }

    pub(super) fn on_ignore_result(
        &mut self,
        request: u64,
        user_id: String,
        ignored: bool,
        result: Result<(), String>,
    ) {
        self.person_ignored(request, ignored, &result);
        match result {
            Ok(()) => {
                if ignored {
                    self.ignored_users.insert(user_id);
                    self.show_toast("User ignored");
                } else {
                    self.ignored_users.remove(&user_id);
                    self.show_toast("Removed from ignored list");
                }
                self.sync_ignored_modal();
                self.prune_ignored_from_user_search();
                self.refresh_unread_line_for_ignored();
            }
            Err(err) => {
                let verb = if ignored { "ignore" } else { "unignore" };
                self.show_toast(format!("Could not {verb} user: {err}"));
            }
        }
    }

    pub(super) fn on_report_result(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.show_toast("Message reported"),
            // (As a toast alone the reason is cut on a phone, or gone before it is read.)
            Err(err) => self.tell_until_read(&format!("Could not report message: {err}")),
        }
    }

    fn sync_ignored_modal(&mut self) {
        if let Some(Modal::IgnoredUsers(popup)) = &mut self.modal {
            popup.sync_users(&self.ignored_users);
        }
    }

    fn prune_ignored_from_user_search(&mut self) {
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.drop_people_found(|user_id| self.ignored_users.contains(user_id));
        }
    }

    pub(super) fn on_user_search_input_changed(&mut self) {
        let has_matrix = self.worker_live();
        let (next_gen, was_debouncing) =
            bump_search_gen(&mut self.user_search_gen, &mut self.user_search_debounce);

        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        let had_worker_task = popup.user_searching && !was_debouncing;
        popup.person_edited();
        if !matches!(popup.stage, Stage::Direct | Stage::Invite) {
            popup.clear_user_search();
            if has_matrix && had_worker_task {
                self.send_matrix(MatrixCmd::CancelUserSearch);
            }
            return;
        }
        let query = popup.user.as_str().trim().to_owned();
        if query.is_empty() {
            popup.clear_user_search();
            if has_matrix && had_worker_task {
                self.send_matrix(MatrixCmd::CancelUserSearch);
            }
            return;
        }
        popup.user_selected = None;
        popup.user_searching = has_matrix;
        popup.user_search_gen = Some(next_gen);
        if has_matrix {
            if had_worker_task {
                self.send_matrix(MatrixCmd::CancelUserSearch);
            }
            self.user_search_debounce = Some(Instant::now());
        }
    }

    pub(super) fn cancel_user_search(&mut self) {
        let (_, was_debouncing) =
            bump_search_gen(&mut self.user_search_gen, &mut self.user_search_debounce);
        let had_worker_task = match &mut self.modal {
            Some(Modal::New(popup)) => {
                let active = popup.user_searching && !was_debouncing;
                popup.clear_user_search();
                active
            }
            _ => false,
        };
        if had_worker_task && self.worker_live() {
            self.send_matrix(MatrixCmd::CancelUserSearch);
        }
    }

    pub(super) fn user_search_deadline(&self) -> Option<Instant> {
        search_debounce_deadline(self.user_search_debounce)
    }

    pub(super) fn tick_user_search(&mut self) {
        if !take_due_search_debounce(&mut self.user_search_debounce) {
            return;
        }
        let dispatch = match &self.modal {
            Some(Modal::New(popup))
                if matches!(popup.stage, Stage::Direct | Stage::Invite) && popup.busy.is_none() =>
            {
                let query = popup.user.as_str().trim().to_owned();
                popup
                    .user_search_gen
                    .filter(|_| !query.is_empty())
                    .map(|generation| (generation, query))
            }
            _ => None,
        };
        if let Some((generation, query)) = dispatch
            && self.worker_live()
        {
            self.send_matrix(MatrixCmd::SearchUsers { generation, query });
        }
        self.check_person();
    }

    /// `more`: the server has more people who match than are in `results`.
    pub(super) fn on_user_search_results(
        &mut self,
        generation: u64,
        mut results: Vec<UserMatch>,
        more: bool,
    ) {
        let own = self.user_id.as_deref();
        let ignored = &self.ignored_users;
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if !matches!(popup.stage, Stage::Direct | Stage::Invite)
            || popup.busy.is_some()
            || popup.user_search_gen != Some(generation)
        {
            return;
        }
        results.retain(|person| {
            !ignored.contains(&person.user_id) && own != Some(person.user_id.as_str())
        });
        popup.user_searching = false;
        popup.user_search_gen = None;
        popup.user_results = results;
        popup.user_more = more;
        popup.user_selected = None;
        popup.user_in_view = None;
        popup.user_scroll = 0;
    }

    pub(super) fn pick_user_search(&mut self, index: usize) {
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        if !matches!(popup.stage, Stage::Direct | Stage::Invite) || popup.busy.is_some() {
            return;
        }
        let Some(picked) = popup.user_results.get(index).cloned() else {
            return;
        };
        // (With a message written to them already, the window stays: only whom it is to
        // changes.)
        if popup.stage == Stage::Direct && !popup.message_written() {
            self.open_user_info_from_search(index);
            return;
        }
        popup.user.set(&picked.user_id);
        popup.error = None;
        popup.person_edited();
        self.cancel_user_search();
        self.check_person();
    }
}

#[cfg(test)]
mod tests {
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::time::Instant;
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use crate::action::Action;
    use crate::app::App;
    use crate::config::Config;
    use crate::manage::{Click, Confirm, NewPopup, Stage};
    use crate::matrix::{
        ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole, NotifyLevel,
        RoomCategory, RoomDetails, RoomMember, RoomSummary, UserMatch,
    };
    use crate::modal::{IgnoredUsersPopup, Modal, ReportForm};
    use crate::model::{ItemRef, Message, MsgKind};
    use crate::time::given::GivenClock;
    use crate::ui;
    use crate::verify::GUARD;

    const ROOM: &str = "!room:example.org";
    const BOB: &str = "@bob:example.org";
    const CAROL: &str = "@carol:example.org";

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, mods))
    }

    fn click(col: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn find(text: &str, needle: &str) -> (u16, u16) {
        for (row, line) in text.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                let col = crate::text::width(&line[..byte]);
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{text}");
    }

    fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (handle, commands) = MatrixHandle::for_test();
        let config = Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            encrypted: false,
            id: ROOM.into(),
            name: "Rats".into(),
            category: RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM.into(),
            generation: app.generation,
            messages: vec![Message {
                id: "e1".into(),
                item: Some(ItemRef::Event("$ev1:example.org".into())),
                sender: "bob".into(),
                sender_id: Some(BOB.into()),
                body: "hello from bob".into(),
                day: "Today".into(),
                time: "12:00".into(),
                kind: MsgKind::Text,
                own: false,
                ..Message::default()
            }],
            reached_start: false,
            detached: None,
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        (app, terminal, commands)
    }

    fn drain_cmds(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
        let mut out = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            out.push(cmd);
        }
        out
    }

    fn open_room_info_with_members(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
        app.on_event(key(KeyCode::F(4)));
        drain_cmds(commands);
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                name: "Rats".into(),
                topic: "Topic".into(),
                alias: Some("#rats:example.org".into()),
                encrypted: Some(true),
                direct: false,
                joined: 3,
                invited: 0,
                favourite: false,
                low_priority: false,
                notify: Some(NotifyLevel::All),
                can_rename: false,
                can_set_topic: false,
                can_invite: true,
                members: vec![
                    RoomMember {
                        user_id: "@alice:example.org".into(),
                        name: "alice".into(),
                        role: MemberRole::Admin,
                        invited: false,
                        own: true,
                        removable: false,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: BOB.into(),
                        name: "bob".into(),
                        role: MemberRole::User,
                        invited: false,
                        own: false,
                        removable: true,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: CAROL.into(),
                        name: "carol".into(),
                        role: MemberRole::Moderator,
                        invited: false,
                        own: false,
                        removable: false,
                        ..RoomMember::default()
                    },
                ],
                members_error: None,
                members_loading: false,
                members_partial: false,
                ..RoomDetails::default()
            })),
        }));
    }

    #[test]
    fn message_menu_ignore_unignore_confirm_and_toggle() {
        let clock = GivenClock::start();
        let (mut app, mut terminal, mut commands) = connected();
        drain_cmds(&mut commands);

        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Ignore user");
        // First click asks for confirmation without sending a command.
        app.on_event(click(col, row));
        assert!(drain_cmds(&mut commands).is_empty());
        let text = screen(&mut app, &mut terminal);
        find(&text, "Again to ignore");
        // Second click confirms and closes menu cleanly.
        app.clicks_apart();
        app.on_event(click(col, row));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::IgnoreUser { user_id, .. }] if user_id == BOB
        ));

        // After worker reports user is ignored, menu offers "Stop ignoring" with confirm.
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        app.perform(Action::ContextMenu);
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Stop ignoring");
        // (No key of the user's has opened this menu: for the app it is news.)
        clock.pass(GUARD);
        app.on_event(click(col, row));
        assert!(drain_cmds(&mut commands).is_empty());
        let text = screen(&mut app, &mut terminal);
        find(&text, "Again to stop ignoring");
        app.clicks_apart();
        app.on_event(click(col, row));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::UnignoreUser { user_id, .. }] if user_id == BOB
        ));
    }

    #[test]
    fn room_info_ignore_unignore_confirm_shortcut_and_click() {
        let (mut app, mut terminal, mut commands) = connected();
        open_room_info_with_members(&mut app, &mut commands);
        type_text(&mut app, "alice");
        // Own account cannot be ignored.
        app.on_event(key_mod(KeyCode::Char('i'), KeyModifiers::ALT));
        let text = screen(&mut app, &mut terminal);
        find(&text, "You cannot ignore your own account.");
        assert!(drain_cmds(&mut commands).is_empty());

        // Filter to bob; first Alt-I arms confirm, Esc clears confirm without closing modal.
        for _ in 0..5 {
            app.on_event(key(KeyCode::Backspace));
        }
        type_text(&mut app, "bob");
        app.on_event(key_mod(KeyCode::Char('i'), KeyModifiers::ALT));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Confirm ignore");
        assert!(drain_cmds(&mut commands).is_empty());

        app.on_event(key(KeyCode::Esc));
        assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("Confirm ignore"));

        // Press Alt-I twice -> sends IgnoreUser.
        app.on_event(key_mod(KeyCode::Char('i'), KeyModifiers::ALT));
        app.is_seen();
        app.on_event(key_mod(KeyCode::Char('i'), KeyModifiers::ALT));
        let sent = drain_cmds(&mut commands);
        let [MatrixCmd::IgnoreUser { request, user_id }] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        assert_eq!(user_id, BOB);

        // The window waits for the answer.
        app.on_matrix(MatrixEvent::IgnoreResult {
            request: *request,
            user_id: BOB.into(),
            ignored: true,
            result: Ok(()),
        });
        // Ignored list sync updates member tag + " unignore " pill; a second click unignores.
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        let text = screen(&mut app, &mut terminal);
        find(&text, "ignored");
        let (col, row) = find(&text, " unignore ");
        app.on_event(click(col + 1, row));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Confirm unignore");
        app.clicks_apart();
        app.on_event(click(col + 1, row));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::UnignoreUser { user_id, .. }] if user_id == BOB
        ));
    }

    #[test]
    fn settings_ignored_users_filter_unignore_and_live_sync() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![CAROL.into(), BOB.into()]));
        drain_cmds(&mut commands);

        app.on_event(key(KeyCode::F(2)));
        // From the first row up to the last: the menu scrolls down to the account's rows.
        app.on_event(key(KeyCode::Up));
        let text = screen(&mut app, &mut terminal);
        find(&text, "2 users");
        let (col, row) = find(&text, "Ignored users");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::IgnoredUsers(_))));

        // Sorted order: bob then carol.
        if let Some(Modal::IgnoredUsers(popup)) = &app.modal {
            assert_eq!(popup.all, vec![BOB.to_owned(), CAROL.to_owned()]);
        } else {
            panic!("expected IgnoredUsers modal");
        }
        // Snapshot the Ignored users modal cleanly before filtering.
        insta::assert_snapshot!("ignored_users_popup", screen(&mut app, &mut terminal));

        // Filter narrows cleanly to carol and unignores on Delete.
        type_text(&mut app, "car");
        let text = screen(&mut app, &mut terminal);
        find(&text, CAROL);
        assert!(!text.contains(BOB));
        drain_cmds(&mut commands);
        app.on_event(key(KeyCode::Delete));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::UnignoreUser { user_id, .. }] if user_id == CAROL
        ));

        // Worker confirms removal via IgnoredUsers list -> live sync updates open modal.
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        if let Some(Modal::IgnoredUsers(popup)) = &app.modal {
            assert_eq!(popup.all, vec![BOB.to_owned()]);
        }
        // Clear filter and click " unignore " pill on remaining entry.
        for _ in 0..3 {
            app.on_event(key(KeyCode::Backspace));
        }
        let text = screen(&mut app, &mut terminal);
        app.settle_rows();
        let (col, row) = find(&text, " unignore ");
        app.on_event(click(col + 1, row));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::UnignoreUser { user_id, .. }] if user_id == BOB
        ));
    }

    #[test]
    fn report_form_with_and_without_also_ignore() {
        let (mut app, mut terminal, mut commands) = connected();
        drain_cmds(&mut commands);

        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Report…");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Report(_))));

        type_text(&mut app, "Spam link");
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Char(' ')));
        insta::assert_snapshot!("report_form_modal", screen(&mut app, &mut terminal));

        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [
                MatrixCmd::ReportContent {
                    room_id,
                    event_id,
                    reason: Some(reason),
                },
                MatrixCmd::IgnoreUser { user_id, .. }
            ] if room_id == ROOM && event_id == "$ev1:example.org" && reason == "Spam link" && user_id == BOB
        ));

        app.on_matrix(MatrixEvent::ReportResult(Ok(())));
        assert_eq!(
            app.toast.as_ref().map(|t| t.0.as_str()),
            Some("Message reported")
        );

        // If user is already ignored, "Also ignore this user" toggle is omitted.
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        app.open_report_modal(0);
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("Also ignore this user"));
        app.after_a_pause();
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::ReportContent { reason: None, .. }]
        ));
    }

    /// The status line of a phone showed "Could not report message: the serve…", for a moment.
    #[test]
    fn why_a_message_was_not_reported_can_be_read_whole_on_a_phone_too() {
        let said = "The server did not accept it. ".repeat(5);
        let long = format!("not allowed ({})", said.trim());
        for (width, height, phone) in [(41, 23, true), (80, 24, false)] {
            for why in ["the server could not be reached", &long] {
                let at = format!("{width}x{height}");
                let whole = format!("Could not report message: {why}");
                let (mut app, _, _commands) = connected();
                if phone {
                    app.set_platform(crate::platform::Platform::Browser);
                    app.set_key_bar(true);
                }
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                app.on_matrix(MatrixEvent::ReportResult(Err(why.to_owned())));
                screen(&mut app, &mut terminal);
                assert!(matches!(app.modal, Some(Modal::Toast(_))), "{at}");
                let words = crate::app::inventory::words_in_the_window(&app, &terminal);
                assert!(words.contains(&whole), "{at}: {words}");

                // A window over a message that is being written would take its next letters.
                app.modal = None;
                type_text(&mut app, "hello");
                app.on_matrix(MatrixEvent::ReportResult(Err(why.to_owned())));
                assert!(app.modal.is_none(), "{at}");
                assert_eq!(app.toast.as_ref().map(|it| it.0.as_str()), Some(&*whole));
                assert_eq!(app.tell_later, [whole]);
            }
        }
    }

    #[test]
    fn debug_redacts_private_safety_data() {
        let popup = IgnoredUsersPopup::new(&[BOB.to_owned()]);
        let mut form = ReportForm::new(
            ROOM.into(),
            "$secret_event:example.org".into(),
            Some("@secret_user:example.org".into()),
            "Secret Name".into(),
            false,
        );
        form.reason.set("super secret abuse reason");
        let m = UserMatch {
            user_id: "@secret_user:example.org".into(),
            display_name: Some("Secret Name".into()),
            avatar: Some("mxc://example.org/secretavatar".into()),
        };
        let cmds = [
            MatrixCmd::IgnoreUser {
                request: 1,
                user_id: BOB.into(),
            },
            MatrixCmd::UnignoreUser {
                request: 2,
                user_id: BOB.into(),
            },
            MatrixCmd::ReportContent {
                room_id: ROOM.into(),
                event_id: "$secret_event:example.org".into(),
                reason: Some("secret reason".into()),
            },
            MatrixCmd::SearchUsers {
                generation: 9,
                query: "secret query".into(),
            },
        ];
        let events = [
            MatrixEvent::IgnoredUsers(vec![BOB.into()]),
            MatrixEvent::IgnoreResult {
                request: 1,
                user_id: BOB.into(),
                ignored: true,
                result: Ok(()),
            },
            MatrixEvent::UserSearchResults {
                generation: 9,
                results: vec![m.clone()],
                more: true,
            },
        ];
        let confirms = [Confirm::Ignore(BOB.into()), Confirm::Unignore(BOB.into())];
        let combined = format!("{popup:?} {form:?} {m:?} {cmds:?} {events:?} {confirms:?}");
        for secret in [
            BOB,
            "$secret_event",
            "@secret_user",
            "Secret Name",
            "secretavatar",
            "super secret abuse reason",
            "secret reason",
            "secret query",
        ] {
            assert!(!combined.contains(secret), "leaked {secret:?}: {combined}");
        }
    }

    /// Ignoring someone makes the SDK clear the room: the worker says so, then sends
    /// the empty timeline, and the app forgets that the start was reached.
    #[test]
    fn timeline_reset_clears_reached_start() {
        let (mut app, _terminal, _commands) = connected();
        app.timeline.reached_start = true;
        app.timeline.empty_batches = 3;
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: ROOM.into(),
            generation: app.generation,
        });
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM.into(),
            generation: app.generation,
            messages: Vec::new(),
            reached_start: false,
            detached: None,
        });
        assert!(!app.timeline.reached_start);
        assert_eq!(app.timeline.empty_batches, 0);
    }

    #[test]
    fn user_search_debounce_generation_cancel_and_selection() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![
            "@ignored:example.org".into(),
        ]));
        drain_cmds(&mut commands);

        app.perform(Action::Manage(Click::Stage(Stage::Direct)));
        type_text(&mut app, "al");
        // Debounce armed, nothing dispatched immediately.
        assert!(app.user_search_debounce.is_some());
        assert!(drain_cmds(&mut commands).is_empty());

        let g1 = app.user_search_gen;
        app.user_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_user_search();
        assert!(app.user_search_debounce.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::SearchUsers { generation, query }]
                if *generation == g1 && query == "al"
        ));

        // Typing another char cancels g1 and arms g2.
        type_text(&mut app, "i");
        let g2 = app.user_search_gen;
        assert!(g2 > g1);
        let sent = drain_cmds(&mut commands);
        assert!(matches!(sent.as_slice(), [MatrixCmd::CancelUserSearch]));
        app.user_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_user_search();
        assert!(matches!(
            drain_cmds(&mut commands).as_slice(),
            [MatrixCmd::SearchUsers { generation, query }]
                if *generation == g2 && query == "ali"
        ));

        // Late results for stale g1 are discarded cleanly.
        app.on_matrix(MatrixEvent::UserSearchResults {
            generation: g1,
            results: vec![UserMatch {
                user_id: "@stale:example.org".into(),
                display_name: Some("Stale".into()),
                avatar: None,
            }],
            more: false,
        });
        if let Some(Modal::New(popup)) = &app.modal {
            assert!(popup.user_results.is_empty());
            assert!(popup.user_searching);
        }

        // Results for g2 filter out own user and ignored user IDs.
        app.on_matrix(MatrixEvent::UserSearchResults {
            generation: g2,
            results: vec![
                UserMatch {
                    user_id: "@alice:example.org".into(),
                    display_name: Some("Alice".into()),
                    avatar: None,
                },
                UserMatch {
                    user_id: "@ignored:example.org".into(),
                    display_name: Some("Ignored".into()),
                    avatar: None,
                },
                UserMatch {
                    user_id: BOB.into(),
                    display_name: Some("Bob".into()),
                    avatar: None,
                },
                UserMatch {
                    user_id: CAROL.into(),
                    display_name: Some("Carol".into()),
                    avatar: None,
                },
            ],
            more: false,
        });
        app.on_event(key(KeyCode::Down));
        insta::assert_snapshot!("user_search_dropdown", screen(&mut app, &mut terminal));

        // Navigate back up to None, then down twice -> Enter opens User Info for Carol in Direct stage.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::FetchUserProfile { user_id, .. }] if user_id == CAROL
        ));
        assert!(matches!(
            &app.modal,
            Some(Modal::UserInfo(popup)) if popup.user_id == CAROL
        ));

        // Return to Stage::Direct; Stage::Invite still fills the field when picking a result.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Manage(Click::Stage(Stage::Invite)));
        if let Some(Modal::New(popup)) = &mut app.modal {
            popup.user.set("car");
        }
        app.on_user_search_input_changed();
        let gi = app.user_search_gen;
        app.user_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_user_search();
        drain_cmds(&mut commands);
        app.on_matrix(MatrixEvent::UserSearchResults {
            generation: gi,
            results: vec![UserMatch {
                user_id: CAROL.into(),
                display_name: Some("Carol".into()),
                avatar: None,
            }],
            more: false,
        });
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(drain_cmds(&mut commands).is_empty());
        if let Some(Modal::New(popup)) = &app.modal {
            assert_eq!(popup.user.as_str(), CAROL);
            assert!(popup.user_results.is_empty());
            assert_eq!(popup.user_selected, None);
        } else {
            panic!("expected New modal");
        }

        // Back to Direct stage: direct @user:server submits immediately without waiting for lookup timer.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Manage(Click::Stage(Stage::Direct)));
        if let Some(Modal::New(popup)) = &mut app.modal {
            popup.user.set("@eve:example.org");
        }
        app.on_user_search_input_changed();
        drain_cmds(&mut commands);
        assert!(app.user_search_debounce.is_some());
        app.on_event(key(KeyCode::Enter));
        assert!(app.user_search_debounce.is_none());
        let sent = drain_cmds(&mut commands);
        let req1 = sent
            .iter()
            .find_map(|c| match c {
                MatrixCmd::Manage(ManageCmd::DirectChat {
                    request,
                    user_id,
                    create: true,
                }) if user_id == "@eve:example.org" => Some(*request),
                _ => None,
            })
            .expect("expected direct chat command for eve");

        // CancelUserSearch is sent if submitted while worker lookup is in flight.
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: req1,
            result: Err("Cancelled".into()),
        }));
        app.after_a_pause();
        if let Some(Modal::New(popup)) = &mut app.modal {
            popup.user.set("@frank:example.org");
        }
        app.on_user_search_input_changed();
        app.user_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_user_search();
        drain_cmds(&mut commands);
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(
            sent.iter()
                .any(|c| matches!(c, MatrixCmd::CancelUserSearch))
        );
        let req2 = sent
            .iter()
            .find_map(|c| match c {
                MatrixCmd::Manage(ManageCmd::DirectChat {
                    request,
                    user_id,
                    create: true,
                }) if user_id == "@frank:example.org" => Some(*request),
                _ => None,
            })
            .expect("expected direct chat command for frank");

        // Empty results / disabled user directory degrade silently without error banner.
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: req2,
            result: Err("Cancelled".into()),
        }));
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Manage(Click::Stage(Stage::Direct)));
        type_text(&mut app, "nobody");
        let g = app.user_search_gen;
        app.user_search_debounce = Instant::now().checked_sub(Duration::from_millis(300));
        app.tick_user_search();
        drain_cmds(&mut commands);
        app.on_matrix(MatrixEvent::UserSearchResults {
            generation: g,
            results: Vec::new(),
            more: false,
        });
        if let Some(Modal::New(popup)) = &app.modal {
            assert!(popup.error.is_none());
            assert!(popup.user_results.is_empty());
            assert!(!popup.user_searching);
        }
        // Emptying input clears searching state and notifies worker.
        for _ in 0..6 {
            app.on_event(key(KeyCode::Backspace));
        }
        assert!(app.user_search_debounce.is_none());
    }

    /// Where the server has more people than the ten it was asked for, the windows that show
    /// them say so in a line below, which is no person: the arrow keys and a click pass it.
    /// Before, somebody not among the ten was just not there.
    #[test]
    fn the_people_found_say_when_the_server_has_more() {
        const HINT: &str = "More people match: type more";
        for (stage, shot) in [
            (Stage::Direct, "user_search_more_direct"),
            (Stage::Invite, "user_search_more_invite"),
        ] {
            let (mut app, mut terminal, mut commands) = connected();
            app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
            app.perform(Action::Manage(Click::Stage(stage)));
            let answer = |app: &mut App, results: &[&str], more| {
                app.on_user_search_input_changed();
                app.on_matrix(MatrixEvent::UserSearchResults {
                    generation: app.user_search_gen,
                    results: results
                        .iter()
                        .map(|id| UserMatch {
                            user_id: (*id).into(),
                            display_name: None,
                            avatar: None,
                        })
                        .collect(),
                    more,
                });
            };
            let popup = |app: &App| match &app.modal {
                Some(Modal::New(popup)) => (popup.user_selected, popup.user.as_str().to_owned()),
                _ => panic!("the window is gone"),
            };
            type_text(&mut app, "a");
            answer(&mut app, &[CAROL, "@carl:example.org"], false);
            assert!(!screen(&mut app, &mut terminal).contains(HINT), "{stage:?}");

            answer(&mut app, &[CAROL, BOB, "@carl:example.org"], true);
            insta::assert_snapshot!(shot, screen(&mut app, &mut terminal));
            // Down stops on the last person.
            for _ in 0..4 {
                app.on_event(key(KeyCode::Down));
            }
            assert_eq!(popup(&app), (Some(1), "a".into()), "{stage:?}");
            // A click on the line does nothing.
            drain_cmds(&mut commands);
            let (column, row) = find(&screen(&mut app, &mut terminal), HINT);
            app.on_event(click(column, row));
            assert_eq!(popup(&app), (Some(1), "a".into()), "{stage:?}");
            assert!(drain_cmds(&mut commands).is_empty(), "{stage:?}");

            // It goes by what the server said, not by who is left of the ten.
            answer(&mut app, &[BOB], true);
            let view = screen(&mut app, &mut terminal);
            assert!(view.contains(HINT), "{stage:?}:\n{view}");
            assert!(!view.contains("Searching…"), "{stage:?}:\n{view}");
            // The next search says that it runs, and the line goes with the text.
            app.on_event(key(KeyCode::Char('b')));
            let view = screen(&mut app, &mut terminal);
            assert!(view.contains("Searching…"), "{stage:?}:\n{view}");
            assert!(!view.contains(HINT), "{stage:?}:\n{view}");
            answer(&mut app, &[BOB], true);
            for _ in 0..2 {
                app.on_event(key(KeyCode::Backspace));
            }
            assert!(!screen(&mut app, &mut terminal).contains(HINT), "{stage:?}");
        }
    }

    /// Five of the people found are in view at a time, fewer on a low screen. The wheel and a
    /// swipe go through the others, and marks say on which side there are more; whom the keys
    /// are on and what is in the field stay as they are. Before, only the arrow keys got to
    /// the sixth person, and nothing said that there is one.
    #[test]
    fn the_wheel_and_a_swipe_go_through_the_people_found() {
        let turn = |kind| {
            InputEvent::Mouse(MouseEvent {
                kind,
                column: 20,
                row: 6,
                modifiers: KeyModifiers::NONE,
            })
        };
        let swipe = |lines| InputEvent::Scroll {
            column: 20,
            row: 6,
            lines,
        };
        let id = |n: usize| format!("@p{n}:example.org");
        let marks = |view: &str| (view.contains('▲'), view.contains('▼'));
        for stage in [Stage::Direct, Stage::Invite] {
            for (width, height) in [(100, 30), (41, 30), (36, 12), (41, 9)] {
                let (mut app, _, mut commands) = connected();
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                app.perform(Action::Manage(Click::Stage(stage)));
                type_text(&mut app, "p");
                app.on_matrix(MatrixEvent::UserSearchResults {
                    generation: app.user_search_gen,
                    results: (0..10)
                        .map(|n| UserMatch {
                            user_id: id(n),
                            display_name: None,
                            avatar: None,
                        })
                        .collect(),
                    more: true,
                });
                drain_cmds(&mut commands);
                let popup = |app: &App| match &app.modal {
                    Some(Modal::New(popup)) => {
                        (popup.user_selected, popup.user.as_str().to_owned())
                    }
                    _ => panic!("the window is gone"),
                };
                // Who is in view: the first of them, and how many.
                let shown = |view: &str| {
                    let all: Vec<_> = (0..10).filter(|n| view.contains(&id(*n))).collect();
                    assert!(all.windows(2).all(|two| two[0] + 1 == two[1]), "{view}");
                    (*all.first().expect("somebody"), all.len())
                };
                let size = format!("{stage:?}, {width}x{height}");
                let top = screen(&mut app, &mut terminal);
                let (first, page) = shown(&top);
                assert_eq!((first, marks(&top)), (0, (false, true)), "{size}:\n{top}");
                if height == 30 {
                    assert_eq!(page, 5, "{size}:\n{top}");
                }

                // One at a time, down to the tenth and up again; no further.
                let ways = [
                    (
                        turn(MouseEventKind::ScrollDown),
                        turn(MouseEventKind::ScrollUp),
                    ),
                    (swipe(1), swipe(-1)),
                ];
                for (down, up) in ways {
                    for at in 1..=10 - page {
                        app.on_event(down.clone());
                        let view = screen(&mut app, &mut terminal);
                        assert_eq!(shown(&view), (at, page), "{size}:\n{view}");
                        assert_eq!(marks(&view), (true, at + page < 10), "{size}:\n{view}");
                    }
                    app.on_event(down);
                    let end = screen(&mut app, &mut terminal);
                    assert_eq!(shown(&end), (10 - page, page), "{size}:\n{end}");
                    for _ in 0..10 {
                        app.on_event(up.clone());
                    }
                    assert_eq!(screen(&mut app, &mut terminal), top, "{size}");
                }
                assert_eq!(popup(&app), (None, "p".into()), "{size}");

                // With the first person highlighted: upwards they stay, and out of sight too.
                app.on_event(key(KeyCode::Down));
                let first = screen(&mut app, &mut terminal);
                app.on_event(turn(MouseEventKind::ScrollUp));
                app.on_event(swipe(-3));
                assert_eq!(popup(&app), (Some(0), "p".into()), "{size}");
                assert_eq!(screen(&mut app, &mut terminal), first, "{size}");
                app.on_event(swipe(20));
                let end = screen(&mut app, &mut terminal);
                assert_eq!(shown(&end), (10 - page, page), "{size}:\n{end}");
                assert_eq!(popup(&app), (Some(0), "p".into()), "{size}");
                // The keys go on from there, in sight.
                app.on_event(key(KeyCode::Down));
                assert_eq!(popup(&app).0, Some(1), "{size}");
                let view = screen(&mut app, &mut terminal);
                assert!(view.contains(&id(1)), "{size}:\n{view}");
                // So they do where they cannot go further.
                app.on_event(key(KeyCode::Up));
                app.on_event(key(KeyCode::Up));
                app.on_event(key(KeyCode::Up));
                assert_eq!(popup(&app).0, Some(9), "{size}");
                screen(&mut app, &mut terminal);
                app.on_event(swipe(-20));
                app.on_event(key(KeyCode::Down));
                assert_eq!(popup(&app).0, Some(9), "{size}");
                let view = screen(&mut app, &mut terminal);
                assert!(view.contains(&id(9)), "{size}:\n{view}");
                assert!(drain_cmds(&mut commands).is_empty(), "{size}");

                // A click is on whom it shows.
                app.on_event(swipe(-20));
                app.on_event(swipe(20));
                let (column, row) = find(&screen(&mut app, &mut terminal), &id(9));
                app.on_event(click(column, row));
                let picked = match &app.modal {
                    Some(Modal::UserInfo(popup)) => popup.user_id.clone(),
                    Some(Modal::New(popup)) => popup.user.as_str().to_owned(),
                    _ => panic!("{size}: the window is gone"),
                };
                assert_eq!(picked, id(9), "{size}");
                let profile = matches!(app.modal, Some(Modal::UserInfo(_)));
                assert_eq!(profile, stage == Stage::Direct, "{size}");
            }
        }
    }

    /// The highlighted person stays in view when the window gets lower, as it does when a
    /// phone's keyboard comes up, and new people are shown from the first.
    #[test]
    fn the_highlighted_person_stays_in_view_in_a_lower_window() {
        let (mut app, _, _commands) = connected();
        let mut high = Terminal::new(TestBackend::new(41, 30)).unwrap();
        let mut low = Terminal::new(TestBackend::new(41, 9)).unwrap();
        app.perform(Action::Manage(Click::Stage(Stage::Direct)));
        let answer = |app: &mut App| {
            app.on_user_search_input_changed();
            app.on_matrix(MatrixEvent::UserSearchResults {
                generation: app.user_search_gen,
                results: (0..10)
                    .map(|n| UserMatch {
                        user_id: format!("@p{n}:example.org"),
                        display_name: Some(format!("Person {n}")),
                        avatar: None,
                    })
                    .collect(),
                more: true,
            });
        };
        let highlighted = |view: &str| {
            let row = view.lines().find(|line| line.contains('›'));
            row.is_some_and(|row| row.contains("@p3:example.org"))
        };
        type_text(&mut app, "p");
        answer(&mut app);
        screen(&mut app, &mut high);
        for _ in 0..4 {
            app.on_event(key(KeyCode::Down));
        }
        let view = screen(&mut app, &mut high);
        assert!(highlighted(&view), "{view}");
        let view = screen(&mut app, &mut low);
        assert!(highlighted(&view), "{view}");
        insta::assert_snapshot!("user_search_scrolled_low", view);
        let view = screen(&mut app, &mut high);
        assert!(highlighted(&view), "{view}");
        insta::assert_snapshot!("user_search_scrolled", view);

        answer(&mut app);
        let view = screen(&mut app, &mut high);
        assert!(view.contains("@p0:") && !view.contains('▲'), "{view}");
    }

    /// `@p0:…` to `@p{count}:…` found for "p", in the window at `stage`.
    fn with_people_found(
        stage: Stage,
        count: usize,
    ) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, terminal, mut commands) = connected();
        app.perform(Action::Manage(Click::Stage(stage)));
        type_text(&mut app, "p");
        app.on_matrix(MatrixEvent::UserSearchResults {
            generation: app.user_search_gen,
            results: (0..count)
                .map(|n| UserMatch {
                    user_id: format!("@p{n}:example.org"),
                    display_name: None,
                    avatar: None,
                })
                .collect(),
            more: false,
        });
        drain_cmds(&mut commands);
        (app, terminal, commands)
    }

    /// The ways to learn that somebody is ignored: the account's list (another session did
    /// it), and the answer to what was asked for here.
    fn ways_to_be_ignored(user_id: &str) -> [MatrixEvent; 2] {
        [
            MatrixEvent::IgnoredUsers(vec![user_id.to_owned()]),
            MatrixEvent::IgnoreResult {
                request: 1,
                user_id: user_id.to_owned(),
                ignored: true,
                result: Ok(()),
            },
        ]
    }

    /// Who is highlighted on the screen.
    fn highlighted_person(view: &str) -> Option<usize> {
        let row = view.lines().find(|line| line.contains('›'))?;
        (0..10).find(|n| row.contains(&format!("@p{n}:")))
    }

    /// Somebody found goes from the list as they are ignored: the highlight stays with its
    /// person wherever their row is then, and Enter means them.
    #[test]
    fn the_highlight_stays_with_its_person_as_somebody_else_found_is_ignored() {
        for stage in [Stage::Direct, Stage::Invite] {
            for (gone, way) in [(0, 0), (0, 1), (3, 0), (3, 1)] {
                let case = format!("{stage:?}, {gone} gone, way {way}");
                let (mut app, mut terminal, mut commands) = with_people_found(stage, 4);
                for _ in 0..3 {
                    app.on_event(key(KeyCode::Down));
                }
                let view = screen(&mut app, &mut terminal);
                assert_eq!(highlighted_person(&view), Some(2), "{case}\n{view}");

                let [list, answer] = ways_to_be_ignored(&format!("@p{gone}:example.org"));
                app.on_matrix(if way == 0 { list } else { answer });
                let view = screen(&mut app, &mut terminal);
                assert!(!view.contains(&format!("@p{gone}:")), "{case}\n{view}");
                assert_eq!(highlighted_person(&view), Some(2), "{case}\n{view}");
                app.on_event(key(KeyCode::Enter));
                match &app.modal {
                    Some(Modal::UserInfo(popup)) if stage == Stage::Direct => {
                        assert_eq!(popup.user_id, "@p2:example.org", "{case}");
                    }
                    Some(Modal::New(popup)) if stage == Stage::Invite => {
                        assert_eq!(popup.user.as_str(), "@p2:example.org", "{case}");
                    }
                    _ => panic!("{case}: Enter did not pick the highlighted person"),
                }
                drain_cmds(&mut commands);
            }
        }
    }

    /// The highlighted person goes from the list as they are ignored: nobody is highlighted
    /// then, not whoever has their row, and Enter picks nobody.
    #[test]
    fn nobody_is_highlighted_after_the_highlighted_person_found_is_ignored() {
        for stage in [Stage::Direct, Stage::Invite] {
            for (gone, way) in [(1, 0), (1, 1), (3, 0), (3, 1)] {
                let case = format!("{stage:?}, {gone} gone, way {way}");
                let (mut app, mut terminal, mut commands) = with_people_found(stage, 4);
                for _ in 0..=gone {
                    app.on_event(key(KeyCode::Down));
                }
                let view = screen(&mut app, &mut terminal);
                assert_eq!(highlighted_person(&view), Some(gone), "{case}\n{view}");

                let [list, answer] = ways_to_be_ignored(&format!("@p{gone}:example.org"));
                app.on_matrix(if way == 0 { list } else { answer });
                let view = screen(&mut app, &mut terminal);
                assert_eq!(highlighted_person(&view), None, "{case}\n{view}");
                app.on_event(key(KeyCode::Enter));
                let Some(Modal::New(popup)) = &app.modal else {
                    panic!("{case}: Enter opened somebody");
                };
                assert_eq!(popup.user.as_str(), "p", "{case}");
                let sent = drain_cmds(&mut commands);
                assert!(
                    !sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Manage(_))),
                    "{case}: {sent:?}"
                );
            }
        }
    }

    /// Somebody goes who is above the people in view: those stay where they are, also with
    /// the highlighted person scrolled away.
    #[test]
    fn the_people_in_view_stay_as_somebody_above_them_is_ignored() {
        let (mut app, _, _commands) = with_people_found(Stage::Direct, 10);
        let mut low = Terminal::new(TestBackend::new(41, 9)).unwrap();
        let shown = |view: &str| -> Vec<usize> {
            (0..10)
                .filter(|n| view.contains(&format!("@p{n}:")))
                .collect()
        };
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        screen(&mut app, &mut low);
        for _ in 0..2 {
            app.on_event(InputEvent::Scroll {
                column: 20,
                row: 6,
                lines: 2,
            });
        }
        let before = shown(&screen(&mut app, &mut low));
        assert!(!before.contains(&1), "{before:?}");
        assert!(before.last().is_some_and(|last| *last < 9), "{before:?}");
        app.on_matrix(MatrixEvent::IgnoredUsers(vec!["@p0:example.org".into()]));
        assert_eq!(shown(&screen(&mut app, &mut low)), before);
        let Some(Modal::New(popup)) = &app.modal else {
            panic!("the window is gone");
        };
        assert_eq!(popup.user_selected, Some(0), "the second of before");
    }

    /// The marks take their columns only from the rows they stand on, and never read as a part
    /// of an address.
    #[test]
    fn a_mark_for_more_people_stands_apart_from_a_long_address() {
        for height in 6..=30 {
            for highlighted in [false, true] {
                let (mut app, _, _commands) = connected();
                let mut terminal = Terminal::new(TestBackend::new(41, height)).unwrap();
                app.perform(Action::Manage(Click::Stage(Stage::Direct)));
                type_text(&mut app, "p");
                app.on_matrix(MatrixEvent::UserSearchResults {
                    generation: app.user_search_gen,
                    results: (0..10)
                        .map(|n| UserMatch {
                            user_id: format!("@p{n}_who_has_a_long_name:example.org"),
                            display_name: None,
                            avatar: None,
                        })
                        .collect(),
                    more: false,
                });
                screen(&mut app, &mut terminal);
                for _ in 0..3 {
                    if highlighted {
                        app.on_event(key(KeyCode::Down));
                    } else {
                        app.on_event(InputEvent::Scroll {
                            column: 20,
                            row: 6,
                            lines: 1,
                        });
                    }
                }
                let view = screen(&mut app, &mut terminal);
                let rows: Vec<&str> = view.lines().filter(|row| row.contains("@p")).collect();
                assert!(height < 10 || !rows.is_empty(), "{height}:\n{view}");
                for row in rows {
                    let marked = row.split(['▲', '▼']).next().unwrap_or_default();
                    if marked != row {
                        assert!(marked.ends_with(' '), "{height}:\n{view}");
                    } else if !row.contains('›') {
                        assert!(
                            row.contains("@p") && row.contains("name:exa"),
                            "{height}:\n{view}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reset_session_clears_safety_state() {
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        app.open_ignored_users();
        app.user_search_debounce = Some(Instant::now());
        let before_gen = app.user_search_gen;
        app.reset_session();
        assert!(app.ignored_users.is_empty());
        assert!(app.user_search_debounce.is_none());
        assert!(app.user_search_gen > before_gen);
        assert!(app.modal.is_none());

        app.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Direct))));
        if let Some(Modal::New(popup)) = &mut app.modal {
            popup.user_results.push(UserMatch {
                user_id: BOB.into(),
                display_name: None,
                avatar: None,
            });
            popup.user_searching = true;
            popup.user_more = true;
        }
        app.reset_session();
        if let Some(Modal::New(popup)) = &app.modal {
            assert!(popup.user_results.is_empty());
            assert!(!popup.user_more);
            assert!(!popup.user_searching);
        }
    }

    #[test]
    fn suppressed_notice_prevents_count_fallback_notification_while_click_still_opens_room() {
        let (mut app, _terminal, mut commands) = connected();
        app.notify_mode = crate::notify::NotifyMode::Terminal;
        app.window_focused = false;
        app.session_started = Some(Instant::now() - Duration::from_secs(25));

        let base_room = |id: &str, name: &str, count: u64| RoomSummary {
            encrypted: false,
            id: id.into(),
            name: name.into(),
            category: RoomCategory::Room,
            notifications: count,
            server_notifications: count,
            mention: false,
            mentions: 0,
            unread: count > 0,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        };
        app.on_matrix(MatrixEvent::Rooms(vec![
            base_room(ROOM, "Rats", 0),
            base_room("!other:example.org", "Other", 0),
        ]));

        // Server bumps notification count for `!other`, queueing a fallback
        // count-based notice, while the worker reports that the detailed notice
        // was suppressed because its sender is ignored.
        app.on_matrix(MatrixEvent::Rooms(vec![
            base_room(ROOM, "Rats", 0),
            base_room("!other:example.org", "Other", 1),
        ]));
        assert_eq!(app.count_notices.len(), 1);
        app.on_matrix(MatrixEvent::SuppressedNotice {
            room_id: "!other:example.org".into(),
        });
        assert!(app.count_notices.is_empty());
        app.release_count_notices(Duration::ZERO);
        assert!(
            app.pending_notices.is_empty(),
            "count fallback must not fire desktop notice for suppressed ignored sender"
        );

        // If a normal non-ignored notification is clicked, NoticeClicked still opens
        // its target room cleanly.
        drain_cmds(&mut commands);
        app.on_matrix(MatrixEvent::NoticeClicked {
            room_id: "!other:example.org".into(),
            event: None,
        });
        assert_eq!(app.active, 1);
        assert_eq!(app.room_id().as_deref(), Some("!other:example.org"));
        assert!(drain_cmds(&mut commands).iter().any(
            |c| matches!(c, MatrixCmd::OpenRoom { room_id, .. } if room_id == "!other:example.org")
        ));
    }

    #[test]
    fn jump_to_ignored_message_shows_clear_toast_and_keeps_current_view() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![BOB.into()]));
        // Add a non-ignored message replying to an ignored message (`$ev_ignored`),
        // mirroring `convert.rs` (`reply_event` still points to the ignored id).
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM.into(),
            generation: app.generation,
            messages: vec![Message {
                id: "reply1".into(),
                item: Some(ItemRef::Event("$ev_reply:example.org".into())),
                sender: "carol".into(),
                sender_id: Some("@carol:example.org".into()),
                body: "see above".into(),
                day: "Today".into(),
                time: "12:01".into(),
                kind: MsgKind::Text,
                reply_to: Some((String::new(), "message from ignored user".into())),
                reply_event: Some("$ev_ignored:example.org".into()),
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        });
        app.timeline.selected = Some(0);
        drain_cmds(&mut commands);

        app.jump_to_reply(0);
        let cmd = drain_cmds(&mut commands)
            .into_iter()
            .find_map(|c| match c {
                MatrixCmd::OpenEvent {
                    room_id,
                    event_id,
                    generation,
                    ..
                } => Some((room_id, event_id, generation)),
                _ => None,
            })
            .expect("expected OpenEvent command for ignored parent");
        assert_eq!(cmd.0, ROOM);
        assert_eq!(cmd.1, "$ev_ignored:example.org");
        assert!(app.pending_jump.is_some());

        // Worker rejects opening an event from an ignored sender with a clear reason.
        app.on_matrix(MatrixEvent::JumpFailed {
            generation: cmd.2,
            reason: "That message is from an ignored user.".into(),
        });
        assert!(app.pending_jump.is_none());
        assert_eq!(
            app.toast.as_ref().map(|t| t.0.as_str()),
            Some("That message is from an ignored user.")
        );
        // Active room and selection stay intact.
        assert_eq!(app.room_id().as_deref(), Some(ROOM));
        assert_eq!(app.timeline.selected, Some(0));
    }
}
