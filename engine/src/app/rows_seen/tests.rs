//! Every row of every window: a click where another entry is by now, or stood a moment ago, does
//! nothing but say so.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::inventory::{extra_sweep_fixtures, fixtures};
use super::*;
use crate::action::{Action, Pane};
use crate::devices::{Click as DevicesClick, DevicesState};
use crate::files::Source;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind, ShellCommand,
};
use crate::manage::{Click as ManageClick, SettingSubview};
use crate::matrix::{
    EmoteCatalog, EmotePack, MatrixEvent, MatrixHandle, Session, SessionTrust, StickerItem,
};
use crate::modal::{Modal, PollVotePopup};
use crate::model::{PollAnswer, PollInfo, Reaction, SendState};
use crate::time::given::GivenClock;
use crate::ui::rows_in_view::{LISTS, Seat, none};
use crate::upload::Chosen;

/// Rows with a number whose entry nothing but the user can change, or that something else holds:
/// what they are registered as, and why.
const HELD_OTHERWISE: &[(&str, &str)] = &[
    ("Setting(#, #)", "always the same settings"),
    ("KeybindRow(#)", "always the same actions"),
    ("EmojiCategory(#)", "always the same categories"),
    ("ReminderChoice(#)", "always the same times"),
    ("Collect(#)", "always the same times"),
    ("OwnProfileSlot(#)", "the slots of a form"),
    ("Field(#)", "the slots of a form"),
    ("PollFormSlot(#)", "the slots of a form"),
    ("PollFormRemove(#)", "the user writes the answers"),
    ("PollFormMaxStep(#)", "one more, or one less"),
    ("Input(Login(#))", "the slots of a form"),
    ("Input(NewField(#))", "the slots of a form"),
    ("InputLabel(NewField(#))", "the slots of a form"),
    ("Input(PollAnswer(#))", "the user writes the answers"),
    ("InputLabel(PollAnswer(#))", "the user writes the answers"),
    ("Input(Devices(#))", "the slots of a form"),
    ("InputLabel(Devices(#))", "the slots of a form"),
    ("Do(Manage(Flip(#)))", "the slots of a form"),
    ("Do(Manage(SettingSlot(#)))", "the slots of a form"),
    ("Do(Manage(PermSet(#, #)))", "always the same actions"),
    ("IgnoredRow(#)", "held by `RowGuard`"),
    ("PinnedRow(#)", "held by `RowGuard`"),
    ("SavedRow(#)", "held by `RowGuard`"),
    ("SavedRemind(#)", "held by `RowGuard`"),
    ("SavedRemove(#)", "held by `RowGuard`"),
    ("Do(Manage(Row(#)))", "held by `RowGuard`"),
    ("Do(Manage(Select(#)))", "held by `RowGuard`"),
    ("Do(Manage(AddressRow(#)))", "held by `RowGuard`"),
    ("Do(Identity(Resolve(#)))", "the number is the person's"),
    ("Do(Identity(Details(#)))", "the number is the person's"),
    ("Message(#)", "followed in `app/drawn.rs`"),
    ("Room(#)", "followed in `app/drawn.rs`"),
];

/// What `hit` is registered as, without its numbers: `ThreadRow(#)`.
fn kind_of(hit: HitId) -> String {
    let text = format!("{hit:?}");
    let mut kind = String::new();
    let mut after_a_letter = false;
    for part in text.chars() {
        // (`F4` is no number of a row.)
        if part.is_ascii_digit() && !after_a_letter {
            if !kind.ends_with('#') {
                kind.push('#');
            }
            continue;
        }
        after_a_letter = part.is_alphanumeric();
        if part != '-' {
            kind.push(part);
        }
    }
    kind
}

/// A screen with rows, opened anew each time.
struct Screen {
    name: String,
    open: Box<dyn Fn() -> Seat>,
}

fn demo(open: impl Fn(&mut App)) -> Seat {
    let (_, commands) = MatrixHandle::for_test();
    let mut seat = Seat::before(App::demo(), commands, 80);
    open(&mut seat.app);
    seat.look();
    seat
}

fn answers() -> PollInfo {
    PollInfo {
        question: "Lunch?".into(),
        max_selections: 1,
        answers: (0..5)
            .map(|n| PollAnswer {
                id: n.to_string(),
                text: format!("Answer {n}"),
                votes: 0,
                own: false,
            })
            .collect(),
        ..PollInfo::default()
    }
}

fn press(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

/// A screen, and how the app gets there.
type Opened = (&'static str, fn(&mut App));

/// What the inventory of windows does not have, or not with several rows.
const MORE: &[Opened] = &[
    ("poll vote with some answers", |app| {
        let popup =
            PollVotePopup::from_poll("!room:example.org".into(), "$poll".into(), &answers());
        app.modal = Some(Modal::PollVote(popup));
    }),
    ("quick reactions", |app| {
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(app.messages().len() - 1);
        app.perform(Action::React);
    }),
    ("a message with a poll and reactions", |app| {
        let active = app.active;
        let message = app.rooms[active].messages.last_mut().unwrap();
        message.state = SendState::Sent;
        message.poll = Some(answers());
        message.reactions = ["🐀", "🧀", "👍"]
            .map(|key| Reaction {
                key: key.into(),
                count: 1,
                own: false,
                failed: false,
            })
            .into();
    }),
    ("stickers of a pack that can be added", |app| {
        assert!(app.open_stickers(""));
        let mut catalog = packs(&["rat00", "rat01"]);
        catalog.packs[0].room_id = Some("!rats:example.org".into());
        catalog.packs[0].state_key = Some("rats".into());
        let room_id = app.room_id();
        app.on_matrix(MatrixEvent::EmotePacks { room_id, catalog });
    }),
    ("completions", |app| {
        app.set_focus(Pane::Composer);
        for letter in ":cat".chars() {
            press(app, KeyCode::Char(letter));
        }
    }),
    ("waiting files", |app| {
        let scope = app.attach_scope().unwrap();
        let files = ["one.txt", "two.txt", "three.txt"].map(|name| Chosen {
            source: Source::Path(name.into()),
            name: name.into(),
            size: 7,
        });
        app.attach.pending.insert(scope, files.into());
    }),
];

fn screens() -> Vec<Screen> {
    let lists = LISTS.iter().map(|list| Screen {
        name: list.name.to_owned(),
        open: Box::new(|| Seat::take(list, 80)),
    });
    let windows = fixtures().into_iter().chain(extra_sweep_fixtures());
    let windows = windows.map(|window| Screen {
        name: window.name.to_owned(),
        open: Box::new(move || demo(window.setup)),
    });
    let more = MORE.iter().map(|&(name, open)| Screen {
        name: name.to_owned(),
        open: Box::new(move || demo(open)),
    });
    lists.chain(windows).chain(more).collect()
}

/// The entry a click on `hit` is for by now.
fn entry(app: &mut App, hit: HitId) -> Option<u64> {
    app.with_rows(|_, names| names.of(hit))
}

/// A place on the screen: column and row.
type Cell = (u16, u16);

/// Where a click goes to `id`, which was drawn at `at`: some of it can lie under something else.
fn on_top(app: &App, (at, id): (Rect, HitId)) -> Option<Cell> {
    let mut cells = at.positions().map(|cell| (cell.x, cell.y));
    cells.find(|&(column, row)| app.hits.at(column, row) == Some(id))
}

/// A button that is not about an entry: there is no other one behind it.
fn is_alone(hit: HitId) -> bool {
    let HitId::Do(Action::Devices(click)) = hit else {
        return false;
    };
    !matches!(
        click,
        DevicesClick::Row(_) | DevicesClick::Rename | DevicesClick::Verify | DevicesClick::SignOut
    )
}

/// The kinds of rows of which a click can meet several, with all of them, and where. The buttons
/// for the highlighted entry, too. (Not what is under a window.)
fn rows(app: &mut App) -> BTreeMap<String, Vec<(Cell, HitId)>> {
    let mut kinds: BTreeMap<String, Vec<(Cell, HitId)>> = BTreeMap::new();
    for (at, id) in app.hits.entries().to_vec() {
        let kind = kind_of(id);
        let is_one_of_several = kind.contains('#') || (entry(app, id).is_some() && !is_alone(id));
        if is_one_of_several && let Some(cell) = on_top(app, (at, id)) {
            kinds.entry(kind).or_default().push((cell, id));
        }
    }
    kinds.retain(|kind, rows| !kind.contains('#') || rows.iter().any(|(_, id)| *id != rows[0].1));
    kinds
}

/// The account's sessions, as the server listed them.
fn sessions(devices: &mut DevicesState) -> &mut Vec<Session> {
    let Some(Ok(list)) = &mut devices.list else {
        panic!("no sessions");
    };
    &mut list.sessions
}

/// Changes the list that `hit` is a row of, as news can do it, so that other entries stand in its
/// rows. `false`: this does not know how.
fn change(app: &mut App, hit: HitId) -> bool {
    match (hit, &mut app.modal) {
        (HitId::Palette(_), Some(Modal::Palette(palette))) => palette.filtered.reverse(),
        (HitId::GlobalSearch(_), Some(Modal::GlobalSearch(search))) => search.hits.reverse(),
        (HitId::ThreadRow(_), Some(Modal::Threads(popup))) => popup.shown.reverse(),
        (HitId::GalleryRow(_), Some(Modal::Gallery(popup))) => {
            let first = popup.found.get(0).unwrap().id.clone();
            popup.found.merge(Vec::new(), &[first]);
        }
        (HitId::StickerRow(_), Some(Modal::Stickers(picker))) => picker.filtered.reverse(),
        (HitId::Emoji(_), Some(Modal::Emoji(picker))) => picker.results.reverse(),
        (HitId::KeywordRow(_) | HitId::KeywordRemove(_), Some(Modal::Keywords(popup))) => {
            let mut keywords = popup.keywords().to_vec();
            keywords.reverse();
            popup.set_list(keywords, 0);
        }
        (HitId::UserSearchRow(_) | HitId::UserSearchInfo(_), Some(Modal::New(popup))) => {
            popup.user_results.reverse();
        }
        // It turns out to be ourselves: there is less to do with them.
        (HitId::UserInfoRow(_), Some(Modal::UserInfo(popup))) => {
            app.user_id = Some(popup.user_id.clone());
        }
        (HitId::UserInfoRoleOption(_), Some(Modal::UserInfo(popup))) => {
            popup.on_top.roles_mut().unwrap().options.reverse();
        }
        (HitId::Do(Action::Manage(ManageClick::RoleOption(_))), Some(Modal::RoomInfo(info))) => {
            info.on_top.roles_mut().unwrap().options.reverse();
        }
        (HitId::Do(Action::Manage(ManageClick::SettingChoice(_))), Some(Modal::RoomInfo(info))) => {
            match info.on_top.page_mut() {
                Some(SettingSubview::JoinSpaces { rows, .. }) => rows.reverse(),
                _ => return false,
            }
        }
        (HitId::Do(Action::Manage(ManageClick::BrowseRow(_))), Some(Modal::New(popup))) => {
            popup.dir_results.reverse();
        }
        (HitId::Do(Action::Manage(ManageClick::PreviewBtn(_))), Some(Modal::New(popup))) => {
            popup.preview_loading = !popup.preview_loading;
        }
        (HitId::Do(Action::Devices(DevicesClick::Row(_))), _) => {
            sessions(&mut app.devices).reverse();
        }
        // The highlighted one was signed out elsewhere, or all of them are gone.
        (
            HitId::Do(Action::Devices(
                DevicesClick::Rename | DevicesClick::Verify | DevicesClick::SignOut,
            )),
            Some(Modal::Sessions(popup)),
        ) => {
            let highlighted = popup.selected_index(app.devices.sessions());
            sessions(&mut app.devices).remove(highlighted);
        }
        // Another client has added the pack.
        (HitId::StickerPackGlobal, Some(Modal::Stickers(picker))) => {
            let (room_id, key, enabled) = picker.selected_global_target().unwrap();
            let (room_id, key) = (room_id.to_owned(), key.to_owned());
            picker.set_global_enabled(&room_id, &key, !enabled);
        }
        (HitId::PollVoteAnswer(_), Some(Modal::PollVote(popup))) => popup.answers.reverse(),
        (HitId::Menu(_), Some(Modal::Menu(menu))) => menu.items.reverse(),
        (HitId::QuickReact(_), Some(Modal::QuickReact(popup))) => popup.slots.reverse(),
        (HitId::Complete(_), None) => app.complete.active.as_mut().unwrap().items.reverse(),
        (HitId::Attachment(_), None) => {
            let scope = app.attach_scope().unwrap();
            app.attach.pending.get_mut(&scope).unwrap().reverse();
        }
        (HitId::Reaction(at, _), _) => {
            let active = app.active;
            app.rooms[active].messages[at].reactions.reverse();
        }
        (HitId::PollAnswer(at, _), _) => {
            let active = app.active;
            let poll = app.rooms[active].messages[at].poll.as_mut().unwrap();
            poll.answers.reverse();
        }
        _ => return false,
    }
    true
}

fn click(app: &mut App, (column, row): Cell) {
    app.toast = None;
    app.clicks_apart();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

/// Whether the last click was not taken, and the user told why.
fn refused(app: &App) -> bool {
    app.toast
        .as_ref()
        .is_some_and(|(said, _)| said == JUST_CHANGED)
}

/// What a click can change, as far as it is not in a list.
fn state(app: &App) -> String {
    format!(
        "{:?} {:?} {:?} {}",
        app.modal,
        app.timeline.selected,
        app.focus,
        app.composer.text()
    )
}

/// A row that is new somewhere has to be in one of the two: a click on it is held to what was
/// seen, or there is a reason why it need not be.
#[test]
fn every_row_of_every_window_is_known_by_its_entry() {
    let (mut wrong, mut otherwise) = (BTreeSet::new(), BTreeSet::new());
    for screen in screens() {
        let mut seat = (screen.open)();
        for (kind, rows) in rows(&mut seat.app) {
            let named = |(_, id): &(Cell, HitId)| entry(&mut seat.app, *id).is_some();
            if rows.iter().all(named) {
                continue;
            }
            // (Of the choices in a room's settings, only the spaces are the account's.)
            if HELD_OTHERWISE.iter().any(|(held, _)| *held == kind)
                || (kind == "Do(Manage(SettingChoice(#)))" && screen.name != SPACES)
            {
                otherwise.insert(kind);
                continue;
            }
            wrong.insert(format!(
                "`{kind}` in the window `{}`: give its entry a name in \
                 engine/src/app/rows_seen/names.rs, or say in HELD_OTHERWISE why a click there \
                 cannot meet another entry than the one that is seen",
                screen.name
            ));
        }
    }
    let not_met = HELD_OTHERWISE
        .iter()
        .filter(|(held, _)| !otherwise.contains(*held));
    wrong.extend(not_met.map(|(held, _)| format!("no window has `{held}`: take it out")));
    none(&Vec::from_iter(wrong));
}

const SPACES: &str = "extra: room info join spaces populated";

/// The buttons for the highlighted entry. They have no number, so nothing asks for them.
const FOR_THE_HIGHLIGHTED: [&str; 4] = [
    "Do(Devices(Rename))",
    "Do(Devices(SignOut))",
    "Do(Devices(Verify))",
    "StickerPackGlobal",
];

/// A row and a button about the same entry are two things to click: the one can come to where the
/// other was.
#[test]
fn no_two_kinds_of_things_to_click_have_the_same_name() {
    let mut wrong = BTreeSet::new();
    for screen in screens() {
        let mut seat = (screen.open)();
        let mut kinds: HashMap<u64, String> = HashMap::new();
        for (_, id) in seat.app.hits.entries().to_vec() {
            let Some(name) = entry(&mut seat.app, id) else {
                continue;
            };
            let kind = kind_of(id);
            let first = kinds.entry(name).or_insert_with(|| kind.clone());
            if *first != kind {
                wrong.insert(format!(
                    "`{first}` and `{kind}` in the window `{}`",
                    screen.name
                ));
            }
        }
    }
    none(&Vec::from_iter(wrong));
}

#[test]
fn a_click_does_nothing_where_another_entry_is_by_now() {
    let _clock = GivenClock::start();
    let (mut wrong, mut clicked) = (Vec::new(), BTreeSet::new());
    for screen in screens() {
        for (kind, rows) in rows(&mut (screen.open)().app) {
            let mut seat = (screen.open)();
            let app = &mut seat.app;
            let seen: Vec<_> = rows.iter().map(|(_, id)| entry(app, *id)).collect();
            if seen.iter().all(Option::is_none) {
                continue;
            }
            let case = format!("`{kind}` in the window `{}`", screen.name);
            if !change(app, rows[0].1) {
                wrong.push(format!("{case}: `change` has to know how its list changes"));
                continue;
            }
            let now: Vec<_> = rows.iter().map(|(_, id)| entry(app, *id)).collect();
            if now == seen {
                wrong.push(format!("{case}: `change` did not change what is seen"));
            }
            for (at, &(cell, _)) in rows.iter().enumerate() {
                if now[at] == seen[at] {
                    continue;
                }
                let before = state(app);
                click(app, cell);
                if !refused(app) || state(app) != before {
                    wrong.push(format!("{case}: the click at {cell:?} was taken"));
                }
                clicked.insert(kind.clone());
            }
        }
    }
    none(&wrong);
    // What this goes through is not nothing.
    assert!(clicked.len() >= 22, "{clicked:?}");
    for button in FOR_THE_HIGHLIGHTED {
        assert!(clicked.contains(button), "{button} was in no window");
    }
}

/// The hand may be on its way by what was there a moment before.
#[test]
fn for_a_moment_after_the_change_was_drawn_a_click_does_nothing_there_either() {
    let clock = GivenClock::start();
    let (mut wrong, mut clicked) = (Vec::new(), BTreeSet::new());
    for screen in screens() {
        for (kind, rows) in rows(&mut (screen.open)().app) {
            let mut seat = (screen.open)();
            let seen: Vec<_> = rows
                .iter()
                .map(|(_, id)| entry(&mut seat.app, *id))
                .collect();
            if seen.iter().all(Option::is_none) || !change(&mut seat.app, rows[0].1) {
                continue;
            }
            let part_of_a_message = names::in_message(rows[0].1);
            seat.look();
            let case = format!("`{kind}` in the window `{}`", screen.name);
            // Only where a row of this list is drawn again, and another one.
            let app = &mut seat.app;
            let other = |(&(cell, _), was): (&(Cell, HitId), &Option<u64>)| {
                let there = app.hits.at(cell.0, cell.1)?;
                let now = entry(app, there);
                (kind_of(there) == kind && now.is_some() && now != *was).then_some(cell)
            };
            let Some(cell) = rows.iter().zip(&seen).find_map(other) else {
                continue;
            };
            clicked.insert(kind.clone());
            let before = state(app);
            click(app, cell);
            if part_of_a_message {
                if refused(app) {
                    wrong.push(format!("{case}: the click was not taken"));
                }
                continue;
            }
            if !refused(app) || state(app) != before {
                wrong.push(format!("{case}: the click was taken at once"));
            }
            seat.look();
            clock.pass(GUARD);
            click(&mut seat.app, cell);
            if refused(&seat.app) {
                wrong.push(format!("{case}: the click was not taken later either"));
            }
        }
    }
    none(&wrong);
    assert!(clicked.len() >= 16, "{clicked:?}");
}

/// One pack of these stickers.
fn packs(stickers: &[&str]) -> EmoteCatalog {
    let sticker = |name: &&str| StickerItem {
        shortcode: (*name).into(),
        name: (*name).into(),
        url: format!("mxc://example.org/{name}"),
        pack_name: "Rats".into(),
        dimensions: None,
        size: None,
        mime: None,
    };
    EmoteCatalog {
        packs: vec![EmotePack {
            id: "!rats:example.org".into(),
            name: "Rats".into(),
            stickers: stickers.iter().map(sticker).collect(),
            ..EmotePack::default()
        }],
    }
}

/// The list of this name in [`LISTS`], open.
fn list(name: &str) -> Seat {
    let list = LISTS.iter().find(|list| list.name == name).unwrap();
    Seat::take(list, 80)
}

/// Where the row `id` stands.
fn row(app: &App, id: HitId) -> Cell {
    on_top(app, (app.hits.last_rect_of(id).unwrap(), id)).unwrap()
}

/// A pack that arrives puts others in front: what is sent is what was seen, or nothing.
#[test]
fn a_click_sends_no_other_sticker_as_the_packs_arrive() {
    let clock = GivenClock::start();
    for drawn in [false, true] {
        let mut seat = list("stickers");
        seat.app.modal = None;
        assert!(seat.app.open_stickers(""));
        let come = |app: &mut App, stickers: &[&str]| {
            let room_id = app.room_id();
            let catalog = packs(stickers);
            app.on_matrix(MatrixEvent::EmotePacks { room_id, catalog });
        };
        come(&mut seat.app, &["rat00", "rat01"]);
        seat.look();
        let cell = row(&seat.app, HitId::StickerRow(0));
        come(&mut seat.app, &["cheese", "rat00", "rat01"]);
        if drawn {
            seat.look();
        }
        click(&mut seat.app, cell);
        assert!(refused(&seat.app), "drawn: {drawn}");
        assert!(matches!(seat.app.modal, Some(Modal::Stickers(_))));
        seat.look();
        clock.pass(GUARD);
        click(&mut seat.app, cell);
        assert!(!refused(&seat.app) && seat.app.modal.is_none());
    }
}

/// More at the end of a list changes no row that is seen.
#[test]
fn a_click_is_taken_as_a_list_grows_at_its_end() {
    let _clock = GivenClock::start();
    let mut seat = list("threads");
    let cell = row(&seat.app, HitId::ThreadRow(1));
    let Some(Modal::Threads(popup)) = &mut seat.app.modal else {
        panic!("no threads");
    };
    let mut last = popup.shown.last().unwrap().clone();
    last.root = "$cheese".into();
    popup.shown.push(last);
    click(&mut seat.app, cell);
    assert!(!refused(&seat.app) && seat.app.modal.is_none());
}

#[test]
fn a_click_is_taken_right_after_the_user_has_changed_the_list() {
    let _clock = GivenClock::start();
    let mut seat = list("palette");
    let cell = row(&seat.app, HitId::Palette(0));
    for letter in "rat1".chars() {
        press(&mut seat.app, KeyCode::Char(letter));
    }
    seat.look();
    click(&mut seat.app, cell);
    assert!(!refused(&seat.app) && seat.app.modal.is_none());
}

/// The news and the key come between the same two frames.
#[test]
fn what_others_change_is_told_apart_from_what_the_user_does_at_the_same_time() {
    let _clock = GivenClock::start();
    for others in [false, true] {
        let mut seat = list("keywords");
        let cell = row(&seat.app, HitId::KeywordRow(0));
        if others {
            assert!(change(&mut seat.app, HitId::KeywordRow(0)));
        }
        press(&mut seat.app, KeyCode::Down);
        seat.look();
        click(&mut seat.app, cell);
        assert_eq!(refused(&seat.app), others);
    }
}

/// Three rows from the line `top` on, of the entries from `first` on.
fn three(top: u16, first: u64) -> Vec<Row> {
    let row = |at: u16| Row {
        at: Rect::new(0, top + at, 20, 1),
        id: HitId::ThreadRow(at.into()),
        seen: Some(first + u64::from(at)),
        known: Some(first + u64::from(at)),
    };
    (0..3).map(row).collect()
}

/// Whether a click on the row in this line is taken, in a window.
fn meant(seen: &RowsSeen, line: u16) -> bool {
    let row = seen.rows.iter().find(|row| row.at.y == line).unwrap();
    seen.is_meant(Position::new(3, line), (row.at, row.id), row.seen, true)
}

/// A line that comes above a list moves its rows, and all of them are the same ones.
#[test]
fn a_click_waits_where_the_rows_were_pushed_down_a_line() {
    let clock = GivenClock::start();
    for by_the_user in [false, true] {
        let mut seen = RowsSeen::default();
        seen.drawn(three(4, 0));
        seen.acted = by_the_user;
        seen.drawn(three(5, 0));
        assert_eq!(meant(&seen, 5), by_the_user);
        assert_eq!(meant(&seen, 6), by_the_user);
        // Nothing stood here.
        assert!(meant(&seen, 7));
        clock.pass(GUARD);
        assert!(meant(&seen, 5));
    }
}

/// The same in a window, while something comes that nobody did, or that does nothing: the mouse on
/// its way to the row, the last key and button let go, the window that gets the focus with the
/// click, and what a page does by itself.
#[test]
fn what_is_no_act_makes_nothing_the_users_own_doing() {
    let clock = GivenClock::start();
    let mouse = |kind| {
        InputEvent::Mouse(MouseEvent {
            kind,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    };
    for event in [
        mouse(MouseEventKind::Moved),
        mouse(MouseEventKind::Up(MouseButton::Left)),
        InputEvent::Key(KeyEvent {
            kind: KeyEventKind::Release,
            ..KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
        }),
        InputEvent::Resize(80, 24),
        InputEvent::FocusLost,
        InputEvent::FocusGained,
        InputEvent::Shell(ShellCommand::FocusText),
        // (There is no field in this window that it could change.)
        InputEvent::Edit {
            text: String::new(),
            cursor: 0,
        },
    ] {
        let case = format!("{event:?}");
        let mut seat = list("sessions");
        // All is well, which takes one line above the list, and then it is not, which takes three.
        for vouched in [true, false] {
            seat.look();
            clock.pass(GUARD);
            let Some(Ok(list)) = &mut seat.app.devices.list else {
                panic!("no sessions");
            };
            list.vouched = vouched;
            for session in &mut list.sessions {
                session.trust = SessionTrust::Verified;
            }
        }
        let third = HitId::Do(Action::Devices(DevicesClick::Row(2)));
        let cell = row(&seat.app, third);
        seat.app.on_event(event);
        seat.look();
        assert_ne!(seat.app.hits.at(cell.0, cell.1), Some(third), "{case}");
        click(&mut seat.app, cell);
        assert!(refused(&seat.app), "{case}");
        clock.pass(GUARD);
        click(&mut seat.app, cell);
        assert!(!refused(&seat.app), "{case}");
    }
}

/// Others are signed out elsewhere, and the window gets smaller: the buttons for the highlighted
/// session come to where its row was. Whoever wants to look at it does not sign it out.
#[test]
fn a_button_that_comes_to_where_its_row_was_takes_no_click_at_first() {
    let clock = GivenClock::start();
    let mut met = BTreeSet::new();
    for gone in 1..7 {
        let mut seat = list("sessions");
        sessions(&mut seat.app.devices).truncate(8);
        let Some(Modal::Sessions(popup)) = &mut seat.app.modal else {
            panic!("no sessions");
        };
        popup.select(sessions(&mut seat.app.devices), 7);
        seat.look();
        clock.pass(GUARD);
        let highlighted = HitId::Do(Action::Devices(DevicesClick::Row(7)));
        let was = seat.app.hits.last_rect_of(highlighted).unwrap();
        sessions(&mut seat.app.devices).drain(1..=gone);
        seat.look();
        for button in [
            DevicesClick::Rename,
            DevicesClick::Verify,
            DevicesClick::SignOut,
        ] {
            let button = HitId::Do(Action::Devices(button));
            let Some(at) = seat.app.hits.last_rect_of(button) else {
                continue;
            };
            if !was.intersects(at) {
                continue;
            }
            met.insert(kind_of(button));
            let cell = on_top(&seat.app, (at, button)).unwrap();
            let before = state(&seat.app);
            click(&mut seat.app, cell);
            assert!(refused(&seat.app), "{button:?} with {gone} gone");
            assert_eq!(state(&seat.app), before);
        }
        clock.pass(GUARD);
        if let Some(at) = seat
            .app
            .hits
            .last_rect_of(HitId::Do(Action::Devices(DevicesClick::SignOut)))
        {
            click(&mut seat.app, (at.x, at.y));
            assert!(!refused(&seat.app));
        }
    }
    assert!(met.contains("Do(Devices(SignOut))"), "{met:?}");
}

/// A list that is empty for a moment (it is being loaded) comes back with others.
#[test]
fn a_row_that_was_gone_for_a_moment_is_still_the_one_that_is_meant() {
    let clock = GivenClock::start();
    let mut seen = RowsSeen::default();
    seen.drawn(three(4, 0));
    seen.drawn(Vec::new());
    clock.pass(GUARD / 4);
    seen.drawn(three(4, 10));
    assert!((4..7).all(|line| !meant(&seen, line)));
    clock.pass(GUARD);
    assert!((4..7).all(|line| meant(&seen, line)));

    // The same entries again are what was seen.
    seen.drawn(Vec::new());
    seen.drawn(three(4, 10));
    assert!((4..7).all(|line| meant(&seen, line)));
}

/// A list gets shorter, and what stands below it comes up: a button that has no entry.
#[test]
fn a_button_is_not_clicked_where_a_row_of_the_window_stood() {
    let clock = GivenClock::start();
    let below = |line: u16| Row {
        at: Rect::new(0, line, 20, 1),
        id: HitId::GalleryMore,
        seen: None,
        known: None,
    };
    let list = |rows: usize, line: u16| {
        let mut all: Vec<Row> = three(4, 0).into_iter().take(rows).collect();
        all.push(below(line));
        all
    };
    let mut seen = RowsSeen::default();
    seen.drawn(list(3, 7));
    assert!(meant(&seen, 7));
    seen.drawn(list(2, 6));
    assert!(!meant(&seen, 6));
    // Where no window is open, nothing is held up: a room can be opened where one was.
    let (at, id) = (Rect::new(0, 6, 20, 1), HitId::GalleryMore);
    assert!(seen.is_meant(Position::new(3, 6), (at, id), None, false));
    clock.pass(GUARD);
    assert!(meant(&seen, 6));
}

/// News has changed a list, and at once the user opens another one in its place: they do not go
/// by the first one any more.
#[test]
fn what_the_user_has_just_opened_can_be_clicked_at_once() {
    let _clock = GivenClock::start();
    let mut seen = RowsSeen::default();
    seen.drawn(three(4, 0));
    seen.drawn(three(4, 10));
    assert!(!meant(&seen, 5));
    // (They do something elsewhere: here the list is still the one that has just changed.)
    seen.acted = true;
    seen.drawn(three(4, 10));
    assert!(!meant(&seen, 5));
    seen.acted = true;
    seen.drawn(three(4, 20));
    assert!((4..7).all(|line| meant(&seen, line)));
}

/// However fast a list changes, and however long.
#[test]
fn what_stood_somewhere_is_bounded() {
    let _clock = GivenClock::start();
    let mut seen = RowsSeen::default();
    for frame in 0..200 {
        let row = |at: u16| Row {
            at: Rect::new(0, at, 20, 1),
            id: HitId::ThreadRow(at.into()),
            seen: Some(frame * 100 + u64::from(at)),
            known: None,
        };
        seen.drawn((0..30).map(row).collect());
        assert!(seen.before.len() <= MOST);
    }
}
