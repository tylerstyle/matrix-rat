//! The app's side of the warnings about changed identities: which room the worker
//! watches, the banner and the list and what they ask for, and the worker's answers.

use super::App;
use crate::identity::{
    Banner, ChangedPerson, Click, Identities, IdentitiesPopup, Pending, Warning, done_note,
};
use crate::input::{KeyCode, KeyEventKind, KeyModifiers};
use crate::matrix::{
    IdentityCmd, IdentityEvent, IdentityWatch, MatrixCmd, OWN_REPLACED, UserVerifyStatus,
};
use crate::modal::Modal;
use crate::people::UserPending;

/// Said where there is nothing to act on.
const NOBODY: &str = "Nobody's identity changed in this room";

impl App {
    /// The room the worker is to watch: the active one, joined and encrypted, while an
    /// account is logged in. The active room, not only
    /// a shown one: a look at the room list on a phone does not end the watch.
    fn identity_room(&self) -> Option<&str> {
        if self.logged_out || self.user_id.is_none() {
            return None;
        }
        let room = self.rooms.get(self.active)?;
        (!room.is_pending() && room.encrypted).then_some(room.id.as_str())
    }

    /// Called after every frame and a few times a second: moves the worker's watch to
    /// the room there is now, or ends it.
    pub(super) fn identity_watch(&mut self) {
        // Without a live worker (the demo, or while reconnecting) there is nothing to watch with.
        if !self.worker_live() {
            return;
        }
        let wanted = self.identity_room().map(str::to_owned);
        let watched = self.identities.watch.as_ref().map(|watch| &watch.room_id);
        if wanted.as_ref() == watched {
            return;
        }
        let watch = match wanted {
            Some(room_id) => Some(IdentityWatch {
                id: self.identities.watch(room_id.clone()),
                room_id,
            }),
            None => {
                self.identities.unwatch();
                None
            }
        };
        self.dirty = true;
        self.send_matrix(MatrixCmd::Identity(IdentityCmd::Watch(watch)));
    }

    pub(super) fn on_identity_event(&mut self, event: IdentityEvent) {
        match event {
            IdentityEvent::Changed {
                watch,
                people,
                total,
            } => {
                if self.relist(|identities| identities.listed(watch, people, total)) {
                    self.dirty = true;
                }
            }
            IdentityEvent::Resolved { request, result } => {
                self.on_identity_resolved(request, result)
            }
            IdentityEvent::WatchEnded { watch, reason } => {
                if self
                    .identities
                    .watch
                    .as_ref()
                    .is_some_and(|w| w.id == watch)
                {
                    self.show_toast(&reason);
                    self.dirty = true;
                }
            }
        }
    }

    /// Changes the list of people. Who is selected in it stays so, wherever they are then;
    /// if they are gone, the row is.
    fn relist<T>(&mut self, change: impl FnOnce(&mut Identities) -> T) -> T {
        let people = &self.identities.people;
        let selected = match &self.modal {
            Some(Modal::Identities(popup)) => popup.current(people.len()),
            _ => None,
        };
        let selected = selected.map(|index| people[index].user_id.clone());
        let changed = change(&mut self.identities);
        let people = &self.identities.people;
        if let Some(Modal::Identities(popup)) = &mut self.modal
            && let Some(selected) = selected
            && let Some(index) = people.iter().position(|person| person.user_id == selected)
        {
            popup.select(index, people.len());
        }
        changed
    }

    fn on_identity_resolved(&mut self, request: u64, result: Result<(), String>) {
        let Some(asked) = self.identities.answered(request) else {
            return;
        };
        self.dirty = true;
        if result.is_ok() {
            self.relist(|identities| identities.resolved(&asked.user_id));
        }
        let note = match &result {
            Ok(()) => done_note(&asked.name, asked.warning),
            Err(error) => error.clone(),
        };
        // The person's details, if they are open, say what it is now.
        if let Some(Modal::UserInfo(popup)) = &mut self.modal
            && popup.user_id == asked.user_id
        {
            popup.answered(UserPending::Identity(request));
            match result {
                Ok(()) => {
                    if let Some(profile) = &mut popup.profile {
                        profile.verify = UserVerifyStatus::Unverified;
                    }
                    popup.error = None;
                    popup.notice = Some(note);
                }
                Err(_) => {
                    popup.error = Some(note);
                    // What they were asked about may not be what there is by now.
                    let (user_id, room_id) = (popup.user_id.clone(), popup.room_id.clone());
                    self.ask_user_info_again(user_id, room_id);
                }
            }
            return;
        }
        self.show_toast(note);
    }

    /// The user's own identity is another one than this device had verified: what to think
    /// of other people's cannot be told before that is settled.
    pub(super) fn own_replaced(&self) -> bool {
        self.verify
            .security
            .is_some_and(|security| security.replaced)
    }

    /// Asks the worker to accept the person's new identity or withdraw their
    /// verification. Returns the request, or `None` where it was not sent: one for
    /// them is under way already, there is no account, or the user's own identity comes
    /// first.
    pub(super) fn resolve_identity(&mut self, person: ChangedPerson) -> Option<u64> {
        if self.is_demo() {
            self.show_toast(super::rooms::NO_ACCOUNT);
            return None;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; try again once reconnected");
            return None;
        }
        if person.warning != Warning::Changed && self.own_replaced() {
            self.show_toast(OWN_REPLACED);
            return None;
        }
        let request = self.next_request();
        let ChangedPerson {
            user_id,
            name,
            warning,
            key,
            number: _,
        } = person;
        if !self.identities.ask(Pending {
            request,
            user_id: user_id.clone(),
            name,
            warning,
        }) {
            return None;
        }
        self.send_matrix(MatrixCmd::Identity(IdentityCmd::Resolve {
            request,
            user_id,
            warning,
            key,
        }));
        Some(request)
    }

    /// The one person the open room's banner names ([`ChangedPerson::number`]), 0 where it
    /// names nobody.
    pub(super) fn banner_person(&self) -> u64 {
        let banner = self
            .room()
            .and_then(|room| self.identities.banner(&room.id));
        match banner {
            Some(Banner::One(person)) => person.number,
            Some(Banner::Many(_) | Banner::Lapsed(_)) | None => 0,
        }
    }

    /// The banner's action from a key or the palette: acts on the one person it names where
    /// that is what they need; otherwise, or if the banner became another one just now, lists
    /// them.
    pub(super) fn resolve_banner_identity(&mut self, wanted: Warning) {
        let Some(room_id) = self.room().map(|room| room.id.clone()) else {
            return;
        };
        match self.identities.banner(&room_id) {
            Some(Banner::One(person)) if person.warning == wanted && self.identities.armed() => {
                let person = person.clone();
                self.resolve_identity(person);
            }
            Some(Banner::One(_) | Banner::Many(_) | Banner::Lapsed(_)) => self.open_identities(),
            None => self.show_toast(NOBODY),
        }
    }

    /// Lists the people of the open room whose identity changed.
    pub(super) fn open_identities(&mut self) {
        let listed = self
            .room()
            .is_some_and(|room| self.identities.banner(&room.id).is_some());
        if !listed {
            self.show_toast(NOBODY);
            return;
        }
        self.identities.rearm();
        self.open_modal(Modal::Identities(IdentitiesPopup::new()));
    }

    /// A control of the list, clicked or chosen by key, or the banner's button.
    pub(super) fn identity_click(&mut self, click: Click) {
        let (Click::Resolve(number) | Click::Details(number)) = click;
        let Some(index) = self.identities.place(number) else {
            return;
        };
        if let Some(Modal::Identities(popup)) = &mut self.modal {
            popup.select(index, self.identities.people.len());
        }
        // Details only show something, and about the very person they were asked for.
        if matches!(click, Click::Resolve(_)) && !self.identities.armed() {
            return;
        }
        let person = self.identities.people[index].clone();
        match click {
            // (Verified again is what someone needs whose verification lapsed: that begins in
            // their details.)
            Click::Resolve(_) if person.warning != Warning::Lapsed => {
                self.resolve_identity(person);
            }
            Click::Resolve(_) | Click::Details(_) => {
                let room_id = self.identities.watch.as_ref().map(|w| w.room_id.clone());
                self.modal = None;
                self.open_user_info(person.user_id, room_id, Some(person.name));
            }
        }
    }

    pub(super) fn on_identities_key(
        &mut self,
        kind: KeyEventKind,
        code: KeyCode,
        mods: KeyModifiers,
    ) {
        let count = self.identities.people.len();
        let Some(Modal::Identities(popup)) = &mut self.modal else {
            return;
        };
        if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return;
        }
        let page = popup.page.max(2) as isize - 1;
        let selected = popup.current(count);
        let selected = selected.map(|index| self.identities.people[index].number);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Up | KeyCode::Char('k') => popup.step(-1, count),
            KeyCode::Down | KeyCode::Char('j') => popup.step(1, count),
            KeyCode::PageUp => popup.step(-page, count),
            KeyCode::PageDown => popup.step(page, count),
            KeyCode::Home => popup.select(0, count),
            KeyCode::End => popup.select(count.saturating_sub(1), count),
            // Held down, it decides nothing. A press that comes too early for a decision
            // counts for that, too: the key may be down until it no longer is.
            KeyCode::Enter => {
                if popup.enter()
                    && kind != KeyEventKind::Repeat
                    && let Some(number) = selected
                {
                    self.identity_click(Click::Resolve(number));
                }
            }
            KeyCode::Char('i') => {
                if let Some(number) = selected {
                    self.identity_click(Click::Details(number));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::identity::IdentityKey;
    use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::people::{UserAction, UserInfoRow};
    use crate::ui::hit::HitId;

    const BOB: &str = "@bob:example.org";
    const CAROL: &str = "@carol:example.org";

    /// The demo, with an account to ask and the person's details at hand.
    fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.user_id = Some("@you:example.org".into());
        (app, commands)
    }

    fn open_room(app: &App) -> String {
        app.room().expect("a room is open").id.clone()
    }

    fn person(user_id: &str, name: &str, warning: Warning) -> ChangedPerson {
        ChangedPerson::new(user_id.into(), Some(name), false, warning)
    }

    /// The worker's list for the watch there is now, and the guard time after it.
    fn listed(app: &mut App, people: Vec<ChangedPerson>) {
        comes(app, people);
        app.identities.settle();
    }

    /// The worker's list, just now.
    fn comes(app: &mut App, people: Vec<ChangedPerson>) {
        let watch = app.identities.watch.as_ref().expect("a watch").id;
        let total = people.len();
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Changed {
            watch,
            people,
            total,
        }));
    }

    fn identity_commands(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<IdentityCmd> {
        let mut out = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::Identity(command) = command {
                out.push(command);
            }
        }
        out
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn click(app: &mut App, hit: HitId) {
        let rect = app
            .hits
            .rect_of(hit)
            .unwrap_or_else(|| panic!("{hit:?} drawn"));
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn key(app: &mut App, code: KeyCode) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// The button for the listed person at `index`: in the list, or in the banner.
    fn decides(app: &App, index: usize) -> HitId {
        let number = app.identities.people[index].number;
        HitId::Do(Action::Identity(Click::Resolve(number)))
    }

    #[test]
    fn the_open_encrypted_room_is_watched_and_the_watch_follows_it_and_ends_with_it() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        let room = open_room(&app);
        let first = match identity_commands(&mut commands).as_slice() {
            [IdentityCmd::Watch(Some(watch))] if watch.room_id == room => watch.id,
            other => panic!("{other:?}"),
        };
        // Nothing new: nothing sent.
        app.on_tick();
        assert!(identity_commands(&mut commands).is_empty());
        // Another room: watched under another number.
        let other = (0..app.rooms.len())
            .find(|&index| index != app.active && !app.rooms[index].is_pending())
            .expect("another room");
        app.show_room(other);
        app.after_draw();
        match identity_commands(&mut commands).as_slice() {
            [IdentityCmd::Watch(Some(watch))]
                if watch.room_id == app.rooms[other].id && watch.id != first => {}
            other => panic!("{other:?}"),
        }
        // A room that is not encrypted: no watch.
        app.rooms[other].encrypted = false;
        app.on_tick();
        assert!(matches!(
            identity_commands(&mut commands).as_slice(),
            [IdentityCmd::Watch(None)]
        ));
        assert!(app.identities.watch.is_none());
        // Logged out: nothing is watched, and nothing waits.
        app.rooms[other].encrypted = true;
        app.on_tick();
        identity_commands(&mut commands);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(app.identities.watch.is_none());
        assert!(app.identities.people.is_empty());
    }

    #[test]
    fn the_demo_without_an_account_watches_nothing() {
        let mut app = App::demo();
        app.on_tick();
        app.after_draw();
        assert!(app.identities.watch.is_none());
    }

    #[test]
    fn a_list_for_a_room_watched_before_is_dropped() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        let old = app.identities.watch.as_ref().unwrap().id;
        let other = (0..app.rooms.len())
            .find(|&index| index != app.active && !app.rooms[index].is_pending())
            .unwrap();
        app.show_room(other);
        app.on_tick();
        identity_commands(&mut commands);
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Changed {
            watch: old,
            people: vec![person(BOB, "Bob", Warning::Changed)],
            total: 1,
        }));
        assert!(app.identities.people.is_empty());
        assert_eq!(app.identities.banner(&open_room(&app)), None);
    }

    #[test]
    fn the_banner_accepts_the_one_person_and_the_warning_goes_at_once() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("⚠ Bob's identity changed"), "{shown}");
        let accept = decides(&app, 0);
        click(&mut app, accept);
        let request = match identity_commands(&mut commands).as_slice() {
            [
                IdentityCmd::Resolve {
                    request,
                    user_id,
                    warning: Warning::Changed,
                    ..
                },
            ] if user_id == BOB => *request,
            other => panic!("{other:?}"),
        };
        // Clicked again while it is on its way: not asked twice.
        click(&mut app, accept);
        assert!(identity_commands(&mut commands).is_empty());
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Ok(()),
        }));
        assert_eq!(app.identities.banner(&open_room(&app)), None);
        let shown = screen(&mut app, 100, 30);
        assert!(!shown.contains("identity changed"), "{shown}");
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("Accepted the new identity of Bob")
        );
    }

    /// The one request there is: for whom.
    fn asked_for(commands: &mut UnboundedReceiver<MatrixCmd>) -> (u64, String) {
        match identity_commands(commands).as_slice() {
            [
                IdentityCmd::Resolve {
                    request, user_id, ..
                },
            ] => (*request, user_id.clone()),
            other => panic!("{other:?}"),
        }
    }

    fn done(app: &mut App, request: u64) {
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Ok(()),
        }));
    }

    /// Nothing changed and no key was pressed for a while.
    fn some_time_later(app: &mut App) {
        app.identities.settle();
        if let Some(Modal::Identities(popup)) = &mut app.modal {
            popup.let_go();
        }
    }

    fn at(app: &mut App, rect: ratatui::layout::Rect) {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    /// The first press is answered at once, and the next person is where the first one was:
    /// a second one does not decide about them.
    #[test]
    fn a_second_press_does_not_decide_about_the_next_person() {
        for by_key in [true, false] {
            let (mut app, mut commands) = connected();
            app.on_tick();
            let people = vec![
                person(CAROL, "Carol", Warning::VerifiedChanged),
                person(BOB, "Bob", Warning::Changed),
            ];
            listed(&mut app, people);
            identity_commands(&mut commands);
            app.perform(Action::IdentityChanges);
            app.identities.settle();
            screen(&mut app, 80, 24);
            let first = app.hits.rect_of(decides(&app, 0)).expect("her button");
            let press = |app: &mut App| {
                if by_key {
                    key(app, KeyCode::Enter);
                } else {
                    at(app, first);
                }
            };
            press(&mut app);
            let (request, user) = asked_for(&mut commands);
            assert_eq!(user, CAROL);
            done(&mut app, request);
            // Not drawn anew yet, and then with Bob on her row.
            press(&mut app);
            assert!(identity_commands(&mut commands).is_empty());
            screen(&mut app, 80, 24);
            let place = app.hits.at(first.right() - 1, first.y);
            assert_eq!(place, Some(decides(&app, 0)), "Bob's button");
            if by_key {
                press(&mut app);
            } else {
                let there = ratatui::layout::Rect::new(first.right() - 1, first.y, 1, 1);
                at(&mut app, there);
            }
            assert!(identity_commands(&mut commands).is_empty(), "{by_key}");
            some_time_later(&mut app);
            key(&mut app, KeyCode::Enter);
            assert_eq!(asked_for(&mut commands).1, BOB);
        }
    }

    /// Somebody else comes into the list, above: who was selected stays so, and a button drawn
    /// before is still about the person it was drawn for.
    #[test]
    fn the_selection_and_the_buttons_stay_with_the_person() {
        const DAVE: &str = "@dave:example.org";
        let bob = || person(BOB, "Bob", Warning::Changed);
        let dave = || person(DAVE, "Dave", Warning::Changed);
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![bob(), dave()]);
        identity_commands(&mut commands);
        app.perform(Action::IdentityChanges);
        key(&mut app, KeyCode::Down);
        screen(&mut app, 80, 24);
        let bobs = decides(&app, 0);
        let bobs_button = app.hits.rect_of(bobs).expect("Bob's button");
        let carol = person(CAROL, "Carol", Warning::VerifiedChanged);
        comes(&mut app, vec![carol, bob(), dave()]);
        // The moment after that, nothing is decided.
        key(&mut app, KeyCode::Enter);
        assert!(identity_commands(&mut commands).is_empty(), "a key");
        some_time_later(&mut app);
        key(&mut app, KeyCode::Enter);
        assert_eq!(asked_for(&mut commands).1, DAVE);
        app.identities.rearm();
        at(&mut app, bobs_button);
        assert!(identity_commands(&mut commands).is_empty(), "a click");
        some_time_later(&mut app);
        at(&mut app, bobs_button);
        assert_eq!(asked_for(&mut commands).1, BOB);
        assert_eq!(decides(&app, 1), bobs, "the same as before");
        // It is another warning now: a button drawn for the one before does nothing.
        listed(
            &mut app,
            vec![person(BOB, "Bob", Warning::VerifiedChanged), dave()],
        );
        app.identities.pending.clear();
        at(&mut app, bobs_button);
        assert!(identity_commands(&mut commands).is_empty());
        screen(&mut app, 80, 24);
        let withdraw = decides(&app, 0);
        click(&mut app, withdraw);
        assert_eq!(asked_for(&mut commands).1, BOB);
    }

    /// Enter that is still down from what opened the list, or from the last decision: as a
    /// repeat, or as the presses many terminals send for it.
    #[test]
    fn a_key_held_down_decides_nothing() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        app.perform(Action::IdentityChanges);
        key(&mut app, KeyCode::Enter);
        app.identities.settle();
        for _ in 0..3 {
            key(&mut app, KeyCode::Enter);
        }
        assert!(identity_commands(&mut commands).is_empty(), "presses");
        some_time_later(&mut app);
        app.on_event(InputEvent::Key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        }));
        assert!(identity_commands(&mut commands).is_empty(), "a repeat");
        some_time_later(&mut app);
        key(&mut app, KeyCode::Enter);
        assert_eq!(asked_for(&mut commands).1, BOB);
    }

    /// The list waits a moment before it decides about the next person, and that is all it
    /// waits: it is the same window as before, so the first Enter after that counts, however
    /// soon after another key it comes, and what only shows something never waits.
    #[test]
    fn a_list_that_changed_takes_the_first_key_after_its_own_wait() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        let (carol, bob) = (
            || person(CAROL, "Carol", Warning::VerifiedChanged),
            || person(BOB, "Bob", Warning::Changed),
        );
        listed(&mut app, vec![carol(), bob()]);
        identity_commands(&mut commands);
        app.perform(Action::IdentityChanges);
        some_time_later(&mut app);
        screen(&mut app, 80, 24);
        key(&mut app, KeyCode::Enter);
        let (request, user) = asked_for(&mut commands);
        assert_eq!(user, CAROL);
        done(&mut app, request);
        app.toast = None;
        // Too early to decide about Bob, whom the list did not show there before.
        key(&mut app, KeyCode::Enter);
        assert!(identity_commands(&mut commands).is_empty());
        // No key was dropped for the change, and a step in the list is taken at once.
        assert!(app.toast.is_none(), "{:?}", app.toast);
        some_time_later(&mut app);
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert_eq!(asked_for(&mut commands).1, BOB);
    }

    /// Details decide nothing, and are of the person whose row or button it was: they open at
    /// once, also right after the list changed.
    #[test]
    fn details_of_a_changed_person_open_at_once() {
        for by_key in [true, false] {
            let (mut app, mut commands) = connected();
            app.on_tick();
            listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
            app.perform(Action::IdentityChanges);
            app.identities.settle();
            screen(&mut app, 80, 24);
            let number = app.identities.people[0].number;
            let details = HitId::Do(Action::Identity(Click::Details(number)));
            let bobs = app.hits.rect_of(details).expect("Bob's details");
            let carol = person(CAROL, "Carol", Warning::VerifiedChanged);
            comes(&mut app, vec![carol, person(BOB, "Bob", Warning::Changed)]);
            assert!(!app.identities.armed());
            identity_commands(&mut commands);
            if by_key {
                key(&mut app, KeyCode::Char('i'));
            } else {
                at(&mut app, bobs);
            }
            let Some(Modal::UserInfo(popup)) = &app.modal else {
                panic!("no details, by_key: {by_key}");
            };
            assert_eq!(popup.user_id, BOB, "by_key: {by_key}");
            assert!(identity_commands(&mut commands).is_empty());
        }
    }

    /// The banner names somebody else now, where its button was before.
    #[test]
    fn a_second_press_on_the_banner_does_not_decide_about_somebody_else() {
        let carol = || person(CAROL, "Carol", Warning::Changed);
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        screen(&mut app, 80, 24);
        let button = app.hits.rect_of(decides(&app, 0)).expect("the button");
        at(&mut app, button);
        let (request, user) = asked_for(&mut commands);
        assert_eq!(user, BOB);
        done(&mut app, request);
        comes(&mut app, vec![carol()]);
        at(&mut app, button);
        screen(&mut app, 80, 24);
        assert_eq!(app.hits.at(button.x, button.y), Some(decides(&app, 0)));
        at(&mut app, button);
        assert!(identity_commands(&mut commands).is_empty());
        // A key for it lists them for now.
        app.perform(Action::AcceptIdentity);
        assert!(identity_commands(&mut commands).is_empty());
        assert!(matches!(app.modal, Some(Modal::Identities(_))));
        app.modal = None;
        some_time_later(&mut app);
        at(&mut app, button);
        assert_eq!(asked_for(&mut commands).1, CAROL);
    }

    /// The palette's entry was named after Bob as it opened.
    #[test]
    fn the_palettes_entry_is_about_the_person_it_names() {
        let accept = |app: &mut App| {
            let Some(Modal::Palette(palette)) = &app.modal else {
                panic!("no palette");
            };
            let wanted = crate::palette::Target::Action(Action::AcceptIdentity);
            let at = (0..palette.filtered.len())
                .find(|&at| palette.entry_at(at).is_some_and(|e| e.target == wanted));
            app.run_palette_at(at.expect("the entry"));
        };
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        app.open_palette();
        listed(&mut app, vec![person(CAROL, "Carol", Warning::Changed)]);
        accept(&mut app);
        assert!(identity_commands(&mut commands).is_empty());
        assert!(matches!(app.modal, Some(Modal::Identities(_))));
        app.modal = None;
        app.identities.settle();
        app.open_palette();
        accept(&mut app);
        assert_eq!(asked_for(&mut commands).1, CAROL);
    }

    /// Which identity the warning was about goes with the decision. With another one, it is
    /// another warning, though it reads the same.
    #[test]
    fn a_decision_names_the_identity_the_user_was_told_about() {
        let key_of = |n: u8| Some(IdentityKey([n; 32]));
        let sent = |commands: &mut UnboundedReceiver<MatrixCmd>| match identity_commands(commands)
            .as_slice()
        {
            [IdentityCmd::Resolve { key, .. }] => *key,
            other => panic!("{other:?}"),
        };
        let bob = |n| person(BOB, "Bob", Warning::Changed).with_key(key_of(n));
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![bob(1)]);
        identity_commands(&mut commands);
        screen(&mut app, 80, 24);
        let first = decides(&app, 0);
        let button = app.hits.rect_of(first).expect("the button");
        comes(&mut app, vec![bob(2)]);
        at(&mut app, button);
        some_time_later(&mut app);
        at(&mut app, button);
        assert!(identity_commands(&mut commands).is_empty(), "drawn before");
        screen(&mut app, 80, 24);
        at(&mut app, button);
        assert_eq!(sent(&mut commands), key_of(2));
        // The details as they were asked for.
        app.identities.pending.clear();
        details_of(&mut app, BOB, "Bob", UserVerifyStatus::Changed);
        let Some(Modal::UserInfo(popup)) = &mut app.modal else {
            panic!("no details");
        };
        popup.profile.as_mut().unwrap().identity = key_of(3);
        app.activate_user_info_row(UserInfoRow::Action(UserAction::AcceptIdentity));
        assert_eq!(sent(&mut commands), key_of(3));
    }

    /// The decision is about the person: the worker's lists for every room say so. Here
    /// two rooms one after the other, the second watched after the acceptance, and the
    /// first, watched again: neither names Bob (the worker's own test shows the SDK
    /// does this; this one, that the app takes it so).
    #[test]
    fn an_acceptance_is_asked_once_for_the_person_and_no_room_warns_of_them_afterwards() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        let first_room = app.active;
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        let other = (0..app.rooms.len())
            .find(|&index| index != app.active && !app.rooms[index].is_pending())
            .unwrap();
        app.show_room(other);
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        app.perform(Action::AcceptIdentity);
        let request = match identity_commands(&mut commands).as_slice() {
            [IdentityCmd::Resolve { request, .. }] => *request,
            other => panic!("{other:?}"),
        };
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Ok(()),
        }));
        assert_eq!(app.identities.banner(&app.rooms[other].id), None);
        // Back in the first room: a new watch, and its list has nobody.
        app.show_room(first_room);
        app.on_tick();
        listed(&mut app, Vec::new());
        assert_eq!(app.identities.banner(&open_room(&app)), None);
        assert!(
            identity_commands(&mut commands)
                .iter()
                .all(|command| matches!(command, IdentityCmd::Watch(_)))
        );
    }

    #[test]
    fn a_failure_is_said_and_the_warning_stays() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        app.perform(Action::AcceptIdentity);
        let request = match identity_commands(&mut commands).as_slice() {
            [IdentityCmd::Resolve { request, .. }] => *request,
            other => panic!("{other:?}"),
        };
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Err("Could not save that: the encryption store failed.".into()),
        }));
        assert!(app.identities.banner(&open_room(&app)).is_some());
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("Could not save that: the encryption store failed.")
        );
        // And it can be tried again.
        app.perform(Action::AcceptIdentity);
        assert_eq!(identity_commands(&mut commands).len(), 1);
    }

    #[test]
    fn a_verified_person_gets_withdraw_and_accept_does_not_touch_their_verification() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(
            &mut app,
            vec![person(CAROL, "Carol", Warning::VerifiedChanged)],
        );
        identity_commands(&mut commands);
        let shown = screen(&mut app, 100, 30);
        assert!(
            shown.contains("Carol's verified identity changed"),
            "{shown}"
        );
        assert!(!shown.contains(" Accept "), "{shown}");
        // Accept is not what she needs: it lists her instead.
        app.perform(Action::AcceptIdentity);
        assert!(identity_commands(&mut commands).is_empty());
        assert!(matches!(app.modal, Some(Modal::Identities(_))));
        app.modal = None;
        app.identities.settle();
        screen(&mut app, 100, 30);
        let withdraw = decides(&app, 0);
        click(&mut app, withdraw);
        assert!(matches!(
            identity_commands(&mut commands).as_slice(),
            [IdentityCmd::Resolve {
                warning: Warning::VerifiedChanged,
                ..
            }]
        ));
    }

    #[test]
    fn several_people_are_counted_and_the_list_resolves_and_shows_each() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(
            &mut app,
            vec![
                person(CAROL, "Carol", Warning::VerifiedChanged),
                person(BOB, "Bob", Warning::Changed),
            ],
        );
        identity_commands(&mut commands);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("2 people's identities changed"), "{shown}");
        // The banner's "Details" lists them.
        click(&mut app, HitId::Do(Action::IdentityChanges));
        assert!(matches!(app.modal, Some(Modal::Identities(_))));
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("Carol"), "{shown}");
        assert!(shown.contains("Bob"), "{shown}");
        app.identities.settle();
        // Down to Bob, Enter: his new identity is accepted.
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert!(matches!(
            identity_commands(&mut commands).as_slice(),
            [IdentityCmd::Resolve { user_id, warning: Warning::Changed, .. }] if user_id == BOB
        ));
        // Carol's row button withdraws her verification.
        screen(&mut app, 100, 30);
        let withdraw = decides(&app, 0);
        click(&mut app, withdraw);
        assert!(matches!(
            identity_commands(&mut commands).as_slice(),
            [IdentityCmd::Resolve { user_id, warning: Warning::VerifiedChanged, .. }]
                if user_id == CAROL
        ));
        // Her name opens her details.
        let details = Click::Details(app.identities.people[0].number);
        click(&mut app, HitId::Do(Action::Identity(details)));
        match &app.modal {
            Some(Modal::UserInfo(popup)) => assert_eq!(popup.user_id, CAROL),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn accept_and_the_list_are_offered_in_the_palette_only_with_a_warning() {
        let (mut app, _commands) = connected();
        app.on_tick();
        let offered = |app: &App| -> Vec<(Action, String)> {
            crate::palette::Palette::open(app.palette_context())
                .entries
                .into_iter()
                .filter_map(|entry| match entry.target {
                    crate::palette::Target::Action(
                        action @ (Action::AcceptIdentity
                        | Action::WithdrawVerification
                        | Action::IdentityChanges),
                    ) => Some((action, entry.title.to_string())),
                    _ => None,
                })
                .collect()
        };
        assert!(offered(&app).is_empty());
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        let entries = offered(&app);
        assert!(
            entries.contains(&(Action::AcceptIdentity, "Accept Bob's new identity".into())),
            "{entries:?}"
        );
        assert!(
            entries
                .iter()
                .any(|(action, _)| *action == Action::IdentityChanges),
            "{entries:?}"
        );
        assert!(
            !entries
                .iter()
                .any(|(action, _)| *action == Action::WithdrawVerification),
            "{entries:?}"
        );
        listed(
            &mut app,
            vec![person(CAROL, "Carol", Warning::VerifiedChanged)],
        );
        let entries = offered(&app);
        assert!(
            entries.contains(&(
                Action::WithdrawVerification,
                "Withdraw the verification of Carol".into()
            )),
            "{entries:?}"
        );
        // Not while the user's own identity is replaced: it would be refused.
        let own = |replaced| {
            MatrixEvent::Security(crate::matrix::Security {
                identity: crate::matrix::Identity::Present,
                replaced,
                ..Default::default()
            })
        };
        app.on_matrix(own(true));
        let offers: Vec<Action> = offered(&app)
            .into_iter()
            .map(|(action, _)| action)
            .collect();
        assert_eq!(offers, [Action::IdentityChanges]);
        app.on_matrix(own(false));
        // Nothing of hers changed: only the list.
        listed(&mut app, vec![person(CAROL, "Carol", Warning::Lapsed)]);
        let offers: Vec<Action> = offered(&app)
            .into_iter()
            .map(|(action, _)| action)
            .collect();
        assert_eq!(offers, [Action::IdentityChanges]);
    }

    #[test]
    fn the_details_of_a_person_with_a_changed_identity_offer_to_accept_it() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        app.open_user_info(BOB.into(), None, Some("Bob".into()));
        let Some(Modal::UserInfo(popup)) = &mut app.modal else {
            panic!("no details");
        };
        popup.loading = false;
        popup.profile = Some(crate::matrix::UserProfile {
            user_id: BOB.into(),
            display_name: Some("Bob".into()),
            verify: UserVerifyStatus::Changed,
            ..Default::default()
        });
        let accept = UserInfoRow::Action(UserAction::AcceptIdentity);
        let ctx = app.user_info_ctx(BOB);
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            unreachable!();
        };
        let rows = popup.rows(&ctx);
        assert!(rows.contains(&accept), "{rows:?}");
        assert!(
            !rows.contains(&UserInfoRow::Action(UserAction::WithdrawVerification)),
            "{rows:?}"
        );
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("identity changed"), "{shown}");
        assert!(shown.contains("Accept new identity"), "{shown}");
        app.activate_user_info_row(accept);
        let request = match identity_commands(&mut commands).as_slice() {
            [
                IdentityCmd::Resolve {
                    request,
                    user_id,
                    warning: Warning::Changed,
                    ..
                },
            ] if user_id == BOB => *request,
            other => panic!("{other:?}"),
        };
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Ok(()),
        }));
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            panic!("the details closed");
        };
        assert_eq!(popup.verify_status(), UserVerifyStatus::Unverified);
        assert!(popup.busy.is_none());
        assert_eq!(
            popup.notice.as_deref(),
            Some("Accepted the new identity of Bob")
        );
        // The banner went with it.
        assert_eq!(app.identities.banner(&open_room(&app)), None);
    }

    /// The person's details as the worker answered them: `verify` says what changed.
    fn details_of(app: &mut App, user_id: &str, name: &str, verify: UserVerifyStatus) {
        app.open_user_info(user_id.into(), None, Some(name.into()));
        let Some(Modal::UserInfo(popup)) = &mut app.modal else {
            panic!("no details");
        };
        popup.loading = false;
        popup.profile = Some(crate::matrix::UserProfile {
            user_id: user_id.into(),
            display_name: Some(name.into()),
            verify,
            ..Default::default()
        });
    }

    #[test]
    fn the_details_of_a_person_whose_verified_identity_changed_offer_to_withdraw_it() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(
            &mut app,
            vec![person(CAROL, "Carol", Warning::VerifiedChanged)],
        );
        identity_commands(&mut commands);
        details_of(&mut app, CAROL, "Carol", UserVerifyStatus::Violation);
        let withdraw = UserInfoRow::Action(UserAction::WithdrawVerification);
        let ctx = app.user_info_ctx(CAROL);
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            unreachable!();
        };
        let rows = popup.rows(&ctx);
        assert!(rows.contains(&withdraw), "{rows:?}");
        assert!(
            !rows.contains(&UserInfoRow::Action(UserAction::AcceptIdentity)),
            "{rows:?}"
        );
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("verified identity changed"), "{shown}");
        assert!(shown.contains("Withdraw verification"), "{shown}");
        app.activate_user_info_row(withdraw);
        let request = match identity_commands(&mut commands).as_slice() {
            [
                IdentityCmd::Resolve {
                    request,
                    user_id,
                    warning: Warning::VerifiedChanged,
                    ..
                },
            ] if user_id == CAROL => *request,
            other => panic!("{other:?}"),
        };
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            panic!("the details closed");
        };
        assert_eq!(popup.busy, Some("Withdrawing…"));
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Ok(()),
        }));
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            panic!("the details closed");
        };
        assert_eq!(popup.verify_status(), UserVerifyStatus::Unverified);
        assert!(popup.busy.is_none());
        assert_eq!(
            popup.notice.as_deref(),
            Some("Withdrew the verification of Carol")
        );
        assert_eq!(app.identities.banner(&open_room(&app)), None);
    }

    /// This device is not verified: it cannot verify others, and says so. While its state is
    /// not known, it may be all right.
    #[test]
    fn to_verify_someone_waits_until_this_device_is_verified() {
        let status = |device| {
            MatrixEvent::Security(crate::matrix::Security {
                device,
                identity: crate::matrix::Identity::Present,
                signing_keys: device == crate::matrix::DeviceTrust::Verified,
                other_devices: true,
                ..Default::default()
            })
        };
        let (mut app, mut commands) = connected();
        app.on_tick();
        details_of(&mut app, CAROL, "Carol", UserVerifyStatus::Unverified);
        let reason = |app: &App| {
            let Some(Modal::UserInfo(popup)) = &app.modal else {
                panic!("no details");
            };
            popup.action_disabled_reason(UserAction::Verify, &app.user_info_ctx(CAROL))
        };
        assert_eq!(reason(&app), None);
        app.on_matrix(status(crate::matrix::DeviceTrust::Unknown));
        assert_eq!(reason(&app), None);
        app.on_matrix(status(crate::matrix::DeviceTrust::Unverified));
        let first = "Verify this device (Settings → Encryption) first.";
        assert_eq!(reason(&app), Some(first));
        while commands.try_recv().is_ok() {}
        app.activate_user_info_row(UserInfoRow::Action(UserAction::Verify));
        while let Ok(command) = commands.try_recv() {
            assert!(
                !matches!(command, crate::matrix::MatrixCmd::Verification(_)),
                "{command:?}"
            );
        }
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            panic!("no details");
        };
        assert_eq!(popup.error.as_deref(), Some(first));
        app.on_matrix(status(crate::matrix::DeviceTrust::Verified));
        assert_eq!(reason(&app), None);
    }

    /// The user's own identity was replaced: nobody else is said to have changed theirs, and
    /// what is offered is to verify them again. To withdraw a verification waits until this
    /// device is verified again.
    #[test]
    fn a_verification_that_lapsed_is_not_taken_for_a_changed_identity() {
        let replaced = |replaced| {
            MatrixEvent::Security(crate::matrix::Security {
                device: crate::matrix::DeviceTrust::Unverified,
                identity: crate::matrix::Identity::Present,
                other_devices: true,
                replaced,
                ..Default::default()
            })
        };
        let (mut app, mut commands) = connected();
        app.on_tick();
        app.on_matrix(replaced(true));
        listed(&mut app, vec![person(CAROL, "Carol", Warning::Lapsed)]);
        identity_commands(&mut commands);
        let shown = screen(&mut app, 100, 30);
        assert!(
            shown.contains("Carol: your verification no longer counts"),
            "{shown}"
        );
        assert!(!shown.contains("identity changed"), "{shown}");
        // Nothing to accept or withdraw at a press: the list, and from there her details.
        app.perform(Action::WithdrawVerification);
        assert!(matches!(app.modal, Some(Modal::Identities(_))));
        app.modal = None;
        screen(&mut app, 100, 30);
        click(&mut app, HitId::Do(Action::IdentityChanges));
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("(verify again)"), "{shown}");
        // What is likely, and nothing for sure about hers.
        assert!(shown.contains("likely because your own"), "{shown}");
        assert!(!shown.contains("Theirs"), "{shown}");
        assert!(
            !shown.contains("Withdraw") && !shown.contains("Accept"),
            "{shown}"
        );
        assert!(!shown.contains("new encryption identity"), "{shown}");
        app.identities.settle();
        key(&mut app, KeyCode::Enter);
        assert!(matches!(&app.modal, Some(Modal::UserInfo(popup)) if popup.user_id == CAROL));
        assert!(identity_commands(&mut commands).is_empty());
        app.modal = None;

        details_of(&mut app, CAROL, "Carol", UserVerifyStatus::Lapsed);
        let withdraw = UserInfoRow::Action(UserAction::WithdrawVerification);
        let place = |app: &App, action| {
            let Some(Modal::UserInfo(popup)) = &app.modal else {
                panic!("no details");
            };
            let rows = popup.rows(&app.user_info_ctx(CAROL));
            rows.iter()
                .position(|row| *row == UserInfoRow::Action(action))
        };
        assert!(
            place(&app, UserAction::Verify) < place(&app, UserAction::WithdrawVerification),
            "to verify her comes first"
        );
        let shown = screen(&mut app, 100, 30);
        assert!(
            shown.contains("your verification no longer counts"),
            "{shown}"
        );
        assert!(!shown.contains("identity changed"), "{shown}");
        app.activate_user_info_row(withdraw);
        assert!(identity_commands(&mut commands).is_empty());
        let reason = |app: &App| {
            let Some(Modal::UserInfo(popup)) = &app.modal else {
                panic!("no details");
            };
            popup
                .action_disabled_reason(UserAction::WithdrawVerification, &app.user_info_ctx(CAROL))
        };
        let first = "Verify this device (Settings → Encryption) first.";
        assert_eq!(reason(&app), Some(first));
        // This device is verified again.
        app.on_matrix(replaced(false));
        assert_eq!(reason(&app), None);
        app.activate_user_info_row(withdraw);
        assert_eq!(identity_commands(&mut commands).len(), 1);
    }

    /// What was withdrawn is what the details spoke of. If the person's identity changed while
    /// they were open, the worker refuses, and they say what it is now.
    #[test]
    fn a_lapsed_verification_is_withdrawn_as_that() {
        let (mut app, mut commands) = connected();
        details_of(&mut app, CAROL, "Carol", UserVerifyStatus::Lapsed);
        app.activate_user_info_row(UserInfoRow::Action(UserAction::WithdrawVerification));
        let request = match identity_commands(&mut commands).as_slice() {
            [
                IdentityCmd::Resolve {
                    request, warning, ..
                },
            ] => {
                assert_eq!(*warning, Warning::Lapsed);
                *request
            }
            other => panic!("{other:?}"),
        };
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Err("Their verified identity changed.".into()),
        }));
        let mut asked = None;
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::FetchUserProfile { request, .. } = command {
                asked = Some(request);
            }
        }
        app.on_matrix(MatrixEvent::UserProfile {
            request: asked.expect("the details are asked for again"),
            result: Ok(Box::new(crate::matrix::UserProfile {
                user_id: CAROL.into(),
                verify: UserVerifyStatus::Violation,
                ..Default::default()
            })),
        });
        let shown = screen(&mut app, 100, 30);
        assert!(
            shown.contains("verified identity changed — verify"),
            "{shown}"
        );
        assert!(
            shown.contains("Their verified identity changed."),
            "{shown}"
        );
        app.activate_user_info_row(UserInfoRow::Action(UserAction::WithdrawVerification));
        assert!(matches!(
            identity_commands(&mut commands).as_slice(),
            [IdentityCmd::Resolve {
                warning: Warning::VerifiedChanged,
                ..
            }]
        ));
    }

    /// Their details say all of how they stand on a narrow screen, too, on more than one row.
    #[test]
    fn the_details_of_someone_say_all_of_how_they_stand_on_a_narrow_screen() {
        for (status, words) in [
            (
                UserVerifyStatus::Violation,
                "verified identity changed — verify again",
            ),
            (
                UserVerifyStatus::Changed,
                "identity changed — accept it or verify",
            ),
            (
                UserVerifyStatus::Lapsed,
                "your verification no longer counts — verify again",
            ),
        ] {
            for width in [36, 41] {
                let (mut app, _commands) = connected();
                details_of(&mut app, CAROL, "Carol", status);
                let shown = screen(&mut app, width, 24);
                // What stands inside the window, row after row.
                let inside = shown
                    .lines()
                    .filter_map(|line| line.split(['│', '┃']).max_by_key(|part| part.len()))
                    .collect::<String>();
                let joined = inside.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(joined.contains(words), "{width}: {shown}");
            }
        }
    }

    /// There is one line for it, and it begins with what to do.
    #[test]
    fn the_reason_for_a_greyed_action_fits_its_line() {
        use crate::matrix::{DeviceTrust, Identity, Security};
        let bad = Security {
            identity: Identity::Present,
            device: DeviceTrust::Unverified,
            other_devices: true,
            ..Default::default()
        };
        let cases = [
            (bad, UserAction::Verify, "Verify this device"),
            (
                Security {
                    device: DeviceTrust::Verified,
                    ..bad
                },
                UserAction::Verify,
                "Get your signing keys",
            ),
            (
                Security {
                    identity: Identity::Missing,
                    ..bad
                },
                UserAction::Verify,
                "Set up encryption",
            ),
            (
                Security {
                    replaced: true,
                    ..bad
                },
                UserAction::WithdrawVerification,
                "Verify this device",
            ),
        ];
        for (security, action, what) in cases {
            let (mut app, _commands) = connected();
            app.on_matrix(MatrixEvent::Security(security));
            details_of(&mut app, CAROL, "Carol", UserVerifyStatus::Lapsed);
            let ctx = app.user_info_ctx(CAROL);
            let Some(Modal::UserInfo(popup)) = &mut app.modal else {
                panic!("no details");
            };
            let row = UserInfoRow::Action(action);
            let index = popup.rows(&ctx).iter().position(|there| *there == row);
            popup.select(index.expect("the row"), &ctx);
            let shown = screen(&mut app, 80, 24);
            let whole = format!("{what} (Settings → Encryption) first.");
            assert!(shown.contains(&whole), "{whole}: {shown}");
            // Whole words also where the window is narrow and there are more rows below.
            for (width, height) in [(41, 24), (36, 13)] {
                let shown = screen(&mut app, width, height);
                assert!(shown.contains(what), "{what}: {shown}");
                assert_eq!(shown.contains("↓ more"), width == 36, "{shown}");
            }
        }
    }

    /// Somebody's identity did change meanwhile: theirs is what the banner is about, but not
    /// to be withdrawn before the user's own is settled.
    #[test]
    fn a_verification_is_not_withdrawn_while_the_own_identity_is_replaced() {
        let (mut app, mut commands) = connected();
        app.on_tick();
        app.on_matrix(MatrixEvent::Security(crate::matrix::Security {
            device: crate::matrix::DeviceTrust::Unverified,
            identity: crate::matrix::Identity::Present,
            replaced: true,
            ..Default::default()
        }));
        listed(
            &mut app,
            vec![
                person(CAROL, "Carol", Warning::VerifiedChanged),
                person(BOB, "Bob", Warning::Lapsed),
            ],
        );
        identity_commands(&mut commands);
        let shown = screen(&mut app, 100, 30);
        assert!(
            shown.contains("Carol's verified identity changed"),
            "{shown}"
        );
        let withdraw = decides(&app, 0);
        click(&mut app, withdraw);
        assert!(identity_commands(&mut commands).is_empty());
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some(OWN_REPLACED)
        );
        // The list says what is what.
        app.perform(Action::IdentityChanges);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("Carol (was verified)"), "{shown}");
        assert!(shown.contains("Bob (verify again)"), "{shown}");
    }

    /// The worker refused (Bob had been verified meanwhile and changed again): the
    /// details say why, and nothing is taken as done.
    #[test]
    fn a_refused_acceptance_says_why_and_the_warning_stays() {
        const WHY: &str =
            "Their verified identity changed: withdraw the verification, or verify them again.";
        let (mut app, mut commands) = connected();
        app.on_tick();
        listed(&mut app, vec![person(BOB, "Bob", Warning::Changed)]);
        identity_commands(&mut commands);
        details_of(&mut app, BOB, "Bob", UserVerifyStatus::Changed);
        app.activate_user_info_row(UserInfoRow::Action(UserAction::AcceptIdentity));
        let request = match identity_commands(&mut commands).as_slice() {
            [IdentityCmd::Resolve { request, .. }] => *request,
            other => panic!("{other:?}"),
        };
        app.on_matrix(MatrixEvent::Identity(IdentityEvent::Resolved {
            request,
            result: Err(WHY.into()),
        }));
        let Some(Modal::UserInfo(popup)) = &app.modal else {
            panic!("the details closed");
        };
        assert_eq!(popup.error.as_deref(), Some(WHY));
        assert!(popup.notice.is_none());
        assert!(popup.busy.is_none());
        assert_eq!(popup.verify_status(), UserVerifyStatus::Changed);
        assert!(app.identities.banner(&open_room(&app)).is_some());
    }

    /// The demo's open room with one person, or several, whose identity changed.
    fn warned_demo(people: Vec<ChangedPerson>) -> App {
        let mut app = App::demo();
        let room = open_room(&app);
        let id = app.identities.watch(room);
        let total = people.len();
        app.identities.listed(id, people, total);
        app
    }

    #[test]
    fn one_changed_identity_80x24() {
        let mut app = warned_demo(vec![person(BOB, "Bob", Warning::Changed)]);
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("Bob's identity changed"), "{shown}");
        assert!(shown.contains(" Accept "), "{shown}");
        insta::assert_snapshot!(shown);
    }

    /// A phone: the browser's narrow page with its key bar.
    fn phone(app: &mut App) {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }

    #[test]
    fn one_changed_identity_phone() {
        let mut app = warned_demo(vec![person(
            CAROL,
            "Carol Ann Longname-Smith",
            Warning::VerifiedChanged,
        )]);
        phone(&mut app);
        let shown = screen(&mut app, 41, 24);
        assert!(shown.contains("⚠ Verified identity changed"), "{shown}");
        assert!(shown.contains(" Withdraw "), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn the_list_of_changed_identities_80x24() {
        let mut app = warned_demo(vec![
            person(CAROL, "Carol", Warning::VerifiedChanged),
            person(BOB, "Bob", Warning::Changed),
        ]);
        app.identities.total = 5;
        app.perform(Action::IdentityChanges);
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("… and 3 more"), "{shown}");
        assert!(shown.contains("Esc close"), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn the_list_of_changed_identities_phone() {
        let mut app = warned_demo(vec![
            person(CAROL, "Carol", Warning::VerifiedChanged),
            person(BOB, "Bob", Warning::Changed),
        ]);
        phone(&mut app);
        app.perform(Action::IdentityChanges);
        let shown = screen(&mut app, 41, 24);
        assert!(shown.contains("Bob"), "{shown}");
        assert!(shown.contains("Esc close"), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn the_banner_keeps_its_button_and_its_hits_at_any_width() {
        for warning in [Warning::Changed, Warning::VerifiedChanged] {
            for width in [30u16, 41, 60, 80, 120] {
                let mut app = warned_demo(vec![person(BOB, &"B".repeat(80), warning)]);
                let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
                terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
                let button = app
                    .hits
                    .rect_of(decides(&app, 0))
                    .unwrap_or_else(|| panic!("no button at {width} for {warning:?}"));
                let buffer = terminal.backend().buffer();
                let label: String = (button.x..button.right())
                    .map(|x| buffer.cell((x, button.y)).unwrap().symbol().to_owned())
                    .collect();
                assert!(
                    label.trim_start().starts_with("Accept")
                        || label.trim_start().starts_with("Withdraw"),
                    "{width}: {label:?}"
                );
                let there = app.hits.at(button.x, button.y);
                assert_eq!(there, Some(decides(&app, 0)), "{width}: {button:?}");
                // Two rows for the words of a verified one, and one for the button.
                if let Some(text) = app.hits.rect_of(HitId::Do(Action::IdentityChanges)) {
                    let beside = text.right() <= button.x;
                    assert!(beside || text.y < button.y, "{width}: {text:?} {button:?}");
                }
            }
        }
    }
}
