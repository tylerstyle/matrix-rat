//! Every list whose highlighted row the keys act on, in a window that changes its height: a
//! phone's keyboard comes up or it is turned, a terminal is made smaller. Enter or Del must not
//! mean a row that nobody sees; and where the user has scrolled away from it to look at others,
//! the list must not jump back.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::Action;
use crate::app::App;
use crate::app::global_search::GlobalSearch;
use crate::gallery::{GalleryPopup, Item, Kind, Walk};
use crate::identity::{ChangedPerson, Warning};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::keywords::KeywordsPopup;
use crate::matrix::{
    DirectoryPage, EmoteCatalog, EmotePack, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle,
    PublicRoom, RoomCategory, RoomDetails, RoomMember, RoomSummary, SearchHit, Session,
    SessionList, SessionTrust, StickerItem, SyncStatus, SyncTrouble, UserMatch, UserProfile,
    UserSharedRoom,
};
use crate::modal::{
    IgnoredUsersPopup, Modal, Setting, SettingsMenu, StickerPicker, ThreadsLoad, ThreadsPopup,
};
use crate::model::{PinnedMessage, ThreadInfo};
use crate::palette::{Category, ForwardTarget, Palette, Pick, PickItem};
use crate::people::UserInfoPopup;
use crate::platform::Platform;
use crate::saved::{SavedDetails, SavedItem, SavedText};
use crate::theme::{Role, Theme};
use crate::ui::hit::HitId;

const ROOM: &str = "!rats:example.org";
/// How many entries each list has: more than any window here shows.
const ENTRIES: usize = 30;
/// A phone's width, and a terminal's.
const WIDTHS: [u16; 2] = [41, 80];
const HIGH: u16 = 30;
/// What a phone's keyboard leaves.
const LOW: u16 = 9;
/// No room for a list, or for one row of it.
const LOWEST: u16 = 5;

/// What the entry `n` of a list is called on the screen, and nothing else is.
pub(crate) fn rat(n: usize) -> String {
    format!("rat{n:02}")
}

fn rats<T>(entry: impl Fn(usize, String) -> T) -> Vec<T> {
    (0..ENTRIES).map(|n| entry(n, rat(n))).collect()
}

pub(crate) struct List {
    pub(crate) name: &'static str,
    /// Opens it, filled with [`rats`].
    open: fn(&mut Seat),
    /// How often to go down from where it opens, to a row that a high window shows without
    /// scrolling and a low one does not (or, where other rows come first, to one of the rats).
    down: usize,
}

pub(crate) const LISTS: [List; 15] = [
    List {
        name: "gallery",
        open: |seat| {
            let items = rats(|_, name| Item {
                id: format!("${name}"),
                kind: Kind::File,
                name,
                size: None,
                sender: String::new(),
                sent_at: None,
                time: String::new(),
                date: None,
                day: String::new(),
                image: None,
                file: None,
            });
            let popup = GalleryPopup::new(ROOM.into(), "Rats".into(), items, Walk::Start);
            seat.app.modal = Some(Modal::Gallery(Box::new(popup)));
        },
        down: 7,
    },
    List {
        name: "threads",
        open: |seat| {
            let threads = rats(|_, name| ThreadInfo {
                root: format!("${name}"),
                sender: name,
                text: "squeak".into(),
                replies: 1,
                latest_sender: None,
                latest_when: None,
                unread: false,
                mine: false,
            });
            let popup =
                ThreadsPopup::new(ROOM.into(), "Rats".into(), 1, threads, ThreadsLoad::Done);
            seat.app.modal = Some(Modal::Threads(popup));
        },
        down: 7,
    },
    List {
        name: "stickers",
        open: |seat| {
            let stickers = rats(|_, name| StickerItem {
                shortcode: name.clone(),
                url: format!("mxc://example.org/{name}"),
                name,
                pack_name: "Pack".into(),
                dimensions: None,
                size: None,
                mime: None,
            });
            let catalog = EmoteCatalog {
                packs: vec![EmotePack {
                    id: ROOM.into(),
                    name: "Pack".into(),
                    emojis: Vec::new(),
                    stickers,
                    ..EmotePack::default()
                }],
            };
            let picker = StickerPicker::new(ROOM.into(), "", &catalog, false);
            seat.app.modal = Some(Modal::Stickers(picker));
        },
        down: 7,
    },
    List {
        name: "keywords",
        open: |seat| {
            let popup = KeywordsPopup::new(Some((rats(|_, name| name), ENTRIES)));
            seat.app.modal = Some(Modal::Keywords(popup));
        },
        down: 7,
    },
    List {
        name: "identity changes",
        open: |seat| {
            let people = rats(|_, name| {
                let id = format!("@{name}:example.org");
                ChangedPerson::new(id, Some(&name), false, Warning::Changed)
            });
            let watch = seat.app.identities.watch(ROOM.into());
            assert!(seat.app.identities.listed(watch, people, ENTRIES));
            seat.app.perform(Action::IdentityChanges);
        },
        down: 7,
    },
    List {
        name: "palette",
        open: |seat| {
            let items = rats(|_, name| PickItem {
                id: format!("!{name}:example.org"),
                name,
                hint: None,
                category: Category::Room,
            });
            let target = ForwardTarget {
                from_room_id: ROOM.into(),
                event_id: "$e".into(),
                preview: "squeak".into(),
            };
            let palette = Palette::open_pick(&items, Pick::Forward(target));
            seat.app.modal = Some(Modal::Palette(palette));
        },
        down: 7,
    },
    List {
        name: "search everywhere",
        open: |seat| {
            let mut search = GlobalSearch::new(1);
            search.query.set("squeak");
            search.active_query = "squeak".into();
            search.hits = rats(|_, name| SearchHit {
                room_id: ROOM.into(),
                event_id: format!("${name}"),
                thread_root: None,
                room_name: name,
                sender: "bob".into(),
                date: "Today".into(),
                snippet: "squeak".into(),
            });
            seat.app.modal = Some(Modal::GlobalSearch(search));
        },
        down: 5,
    },
    List {
        name: "ignored users",
        open: |seat| {
            let people = rats(|_, name| format!("@{name}:example.org"));
            let popup = IgnoredUsersPopup::new(&people);
            seat.app.modal = Some(Modal::IgnoredUsers(popup));
        },
        down: 7,
    },
    List {
        name: "pinned messages",
        open: |seat| {
            seat.app.perform(Action::OpenPinned);
            let items = rats(|_, name| PinnedMessage {
                event_id: format!("${name}"),
                sender: name,
                sender_id: Some("@bob:example.org".into()),
                day: "Today".into(),
                date: None,
                time: "12:00".into(),
                snippet: "squeak".into(),
                redacted: false,
                undecryptable: false,
                ignored: false,
            });
            seat.app.on_matrix(MatrixEvent::PinnedList {
                room_id: ROOM.into(),
                items,
                error: None,
            });
        },
        down: 7,
    },
    List {
        name: "saved messages",
        open: |seat| {
            // The one saved last comes first.
            for name in rats(|_, name| name).into_iter().rev() {
                let item = SavedItem {
                    room_id: ROOM.into(),
                    event_id: format!("${name}"),
                    thread: None,
                    saved_at: 5,
                    remind_at: None,
                    done: false,
                };
                seat.app.bookmarks.store.add(item).unwrap();
            }
            seat.app.perform(Action::OpenSaved);
            let Some(Modal::Saved(popup)) = &mut seat.app.modal else {
                panic!("the saved messages did not open");
            };
            for name in rats(|_, name| name) {
                popup.put_details(SavedDetails {
                    room_id: ROOM.into(),
                    event_id: format!("${name}"),
                    sender: name,
                    sender_id: None,
                    snippet: "squeak".into(),
                    text: SavedText::Text,
                });
            }
        },
        down: 7,
    },
    List {
        name: "room directory",
        open: |seat| {
            seat.app.perform(Action::NewRoom);
            seat.press(KeyCode::Char('1'));
            seat.press(KeyCode::Enter);
            let Some(Modal::New(popup)) = &seat.app.modal else {
                panic!("the room directory did not open");
            };
            let generation = popup.dir_search_gen.expect("a directory search");
            let rooms = rats(|_, name| PublicRoom {
                room_id: format!("!{name}:example.org"),
                name: Some(name),
                alias: None,
                topic: Some("squeak".into()),
                avatar: None,
                joined_members: 3,
                world_readable: false,
                knock: false,
                joined: false,
            });
            seat.app
                .on_matrix(MatrixEvent::DirectoryResults(DirectoryPage {
                    generation,
                    append: false,
                    rooms,
                    has_more: false,
                }));
        },
        down: 5,
    },
    List {
        name: "sessions",
        open: |seat| {
            let sessions = rats(|n, name| Session {
                device_id: format!("DEVICE{n}"),
                name: Some(name),
                last_seen: None,
                last_ip: None,
                current: n == 0,
                trust: SessionTrust::Unverified,
            });
            seat.app.devices.list = Some(Ok(SessionList {
                sessions,
                vouched: true,
            }));
            seat.app.modal = Some(Modal::Sessions(Box::default()));
        },
        down: 3,
    },
    List {
        name: "people found",
        open: |seat| {
            seat.app.perform(Action::NewRoom);
            seat.press(KeyCode::Char('2'));
            seat.press(KeyCode::Char('r'));
            let Some(Modal::New(popup)) = &seat.app.modal else {
                panic!("the new chat did not open");
            };
            let generation = popup.user_search_gen.expect("a search for people");
            let mut results = rats(|_, name| UserMatch {
                user_id: format!("@{name}:example.org"),
                display_name: None,
                avatar: None,
            });
            // As many as the server is asked for.
            results.truncate(10);
            seat.app.on_matrix(MatrixEvent::UserSearchResults {
                generation,
                results,
                more: true,
            });
        },
        // The last of the first five, who are all that is shown.
        down: 5,
    },
    List {
        name: "user info",
        open: |seat| {
            let id = "@bob:example.org".to_owned();
            let mut popup = UserInfoPopup::new(id.clone(), None, None, None, false, 0, 0, 1, false);
            popup.profile = Some(UserProfile {
                user_id: id,
                shared_rooms: rats(|_, name| UserSharedRoom {
                    room_id: format!("!{name}:example.org"),
                    name,
                    direct: false,
                    invited: false,
                }),
                ..UserProfile::default()
            });
            seat.app.modal = Some(Modal::UserInfo(Box::new(popup)));
        },
        down: 8,
    },
    List {
        name: "room info",
        open: |seat| {
            seat.press(KeyCode::F(4));
            let details = RoomDetails {
                name: "Rats".into(),
                members: rats(|_, name| RoomMember {
                    user_id: format!("@{name}:example.org"),
                    name,
                    ..RoomMember::default()
                }),
                ..RoomDetails::default()
            };
            seat.app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            }));
        },
        down: 10,
    },
];

pub(crate) struct Seat {
    pub(crate) app: App,
    terminal: Terminal<TestBackend>,
    pub(crate) commands: UnboundedReceiver<MatrixCmd>,
}

impl Seat {
    /// An app with an account and a room, and `list` open in a high window of this width, with
    /// a row highlighted that is not the first one.
    pub(crate) fn take(list: &List, width: u16) -> Self {
        let (handle, commands) = MatrixHandle::for_test();
        let config = crate::config::Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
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
        let mut seat = Self::before(app, commands, width);
        (list.open)(&mut seat);
        seat.look();
        for _ in 0..list.down {
            seat.press(KeyCode::Down);
        }
        seat.look();
        seat
    }

    /// This app in a high window of this width.
    pub(crate) fn before(app: App, commands: UnboundedReceiver<MatrixCmd>, width: u16) -> Self {
        let mut seat = Self {
            app,
            terminal: Terminal::new(TestBackend::new(width, HIGH)).unwrap(),
            commands,
        };
        seat.look();
        seat
    }

    /// All that is on the screen, with its colours.
    pub(crate) fn screen(&mut self) -> Buffer {
        self.look();
        self.terminal.backend().buffer().clone()
    }

    pub(crate) fn look(&mut self) {
        let app = &mut self.app;
        self.terminal.draw(|frame| super::draw(frame, app)).unwrap();
    }

    fn press(&mut self, code: KeyCode) {
        self.app
            .on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// The window has this height now.
    pub(crate) fn resize(&mut self, height: u16) {
        let width = self.terminal.backend().buffer().area.width;
        self.turn_to((width, height));
    }

    fn turn_to(&mut self, (width, height): (u16, u16)) {
        self.terminal.backend_mut().resize(width, height);
        self.app.on_event(InputEvent::Resize(width, height));
        self.look();
    }

    /// Turns the wheel down over the list, a notch at a time.
    fn wheel(&mut self, notches: usize) {
        for _ in 0..notches {
            self.turn(MouseEventKind::ScrollDown);
        }
    }

    /// Turns the wheel up by a notch.
    pub(crate) fn wheel_up(&mut self) {
        self.turn(MouseEventKind::ScrollUp);
    }

    fn turn(&mut self, kind: MouseEventKind) {
        let area = self.terminal.backend().buffer().area;
        self.app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column: area.width / 2,
            row: area.height / 2,
            modifiers: KeyModifiers::NONE,
        }));
        self.look();
    }

    fn click(&mut self, (column, row): (u16, u16)) {
        self.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        self.look();
    }

    fn line(&self, row: u16) -> String {
        let buffer = self.terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, row)].symbol())
            .collect()
    }

    /// Which of the entries is seen highlighted, by its mark or its colour.
    pub(crate) fn highlighted(&self) -> Option<usize> {
        let popup = self.app.hits.last_rect_of(HitId::Overlay)?;
        let buffer = self.terminal.backend().buffer();
        let pill = self.app.theme.style(Role::Pill).bg;
        (popup.top()..popup.bottom()).find_map(|y| {
            let cells: Vec<_> = (popup.left()..popup.right())
                .map(|x| &buffer[(x, y)])
                .collect();
            let text: String = cells.iter().map(|cell| cell.symbol()).collect();
            let entry = (0..ENTRIES).find(|n| text.contains(&rat(*n)))?;
            // The first cell inside the border and its padding.
            let coloured = cells.get(2).is_some_and(|cell| Some(cell.bg) == pill);
            (text.contains('›') || coloured).then_some(entry)
        })
    }
}

/// The settings, opened at this one in a window of this size.
fn settings_at(selected: Setting, platform: Platform, size: (u16, u16)) -> Seat {
    let (handle, commands) = MatrixHandle::for_test();
    let config = crate::config::Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.set_platform(platform);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: crate::matrix::Queued::Nothing,
        drafts: Vec::new(),
    });
    let mut seat = Seat::before(app, commands, size.0);
    seat.turn_to(size);
    let menu = SettingsMenu::select_on(selected, true, platform);
    seat.app.modal = Some(Modal::Settings(menu));
    seat.look();
    seat
}

/// Whether the selected setting is seen, by its mark and its label.
fn setting_in_sight(seat: &Seat) -> bool {
    let Some(Modal::Settings(menu)) = &seat.app.modal else {
        panic!("no settings");
    };
    let row = format!("› {}", menu.current().label());
    seat.terminal.backend().to_string().contains(&row)
}

/// What went wrong, for all lists at once.
pub(crate) fn none(wrong: &[String]) {
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn the_highlighted_row_stays_in_sight_in_a_window_of_another_height() {
    let mut wrong = Vec::new();
    for width in WIDTHS {
        for list in &LISTS {
            // Also where the user has turned the wheel a little and still sees it.
            for notches in [0, 1] {
                let mut seat = Seat::take(list, width);
                seat.wheel(notches);
                let case = format!("{}, {width} columns, {notches} notches", list.name);
                let on = seat.highlighted();
                assert!(on.is_some_and(|on| on > 0), "{case}: {on:?}");
                for heights in [&[LOW][..], &[HIGH], &[LOWEST, HIGH], &[LOWEST, LOW]] {
                    for height in heights {
                        seat.resize(*height);
                    }
                    let now = seat.highlighted();
                    if now != on {
                        wrong.push(format!("{case}, heights {heights:?}: {on:?}, then {now:?}"));
                    }
                }
            }
        }
    }
    none(&wrong);
}

#[test]
fn a_highlighted_row_the_user_has_scrolled_away_from_stays_away() {
    let mut wrong = Vec::new();
    for width in WIDTHS {
        for list in &LISTS {
            let mut seat = Seat::take(list, width);
            seat.wheel(ENTRIES);
            let case = format!("{}, {width} columns", list.name);
            if let Some(on) = seat.highlighted() {
                wrong.push(format!("{case}: {on} is still in sight"));
                continue;
            }
            for height in [LOW, HIGH, LOWEST, HIGH] {
                seat.resize(height);
                if let Some(now) = seat.highlighted() {
                    wrong.push(format!("{case}, height {height}: {now} is back"));
                }
            }
            // The keys go on from it, in sight again.
            seat.press(KeyCode::Up);
            seat.look();
            assert!(seat.highlighted().is_some(), "{case}");
        }
    }
    none(&wrong);
}

/// What stands on a filled row, in every theme: a name in the colour of the filling is not there
/// for the eye.
#[test]
fn all_that_stands_on_the_highlighted_row_can_be_read() {
    let mut wrong = Vec::new();
    for name in Theme::builtin_names() {
        for list in &LISTS {
            let mut seat = Seat::take(list, 80);
            seat.app.theme = Theme::builtin(&name).unwrap();
            let screen = seat.screen();
            let pill = seat.app.theme.style(Role::Pill);
            let popup = seat.app.hits.last_rect_of(HitId::Overlay).unwrap();
            let hidden: String = popup
                .positions()
                .map(|at| &screen[at])
                .filter(|cell| Some(cell.bg) == pill.bg && Some(cell.fg) != pill.fg)
                .map(|cell| cell.symbol())
                .collect();
            if !hidden.trim().is_empty() {
                wrong.push(format!("{name}, {}: {}", list.name, hidden.trim()));
            }
        }
    }
    none(&wrong);
}

/// The settings take one line or more each, by the width of the window: in a narrower one the
/// selected row is further down.
#[test]
fn the_selected_setting_stays_in_sight_in_a_window_of_another_size() {
    let mut wrong = Vec::new();
    for platform in [Platform::Terminal, Platform::Browser] {
        for selected in Setting::ALL {
            if !selected.available_on(platform) {
                continue;
            }
            for sizes in [
                [(88, 12), (41, 8), (88, 12)],
                [(80, 24), (41, 9), (100, 14)],
                [(80, 60), (36, 12), (80, 9)],
                [(41, 30), (41, 5), (41, 8)],
                [(41, 12), (36, 23), (60, 8)],
            ] {
                let mut seat = settings_at(selected, platform, sizes[0]);
                let label = selected.label();
                assert!(setting_in_sight(&seat), "{label}, {:?}", sizes[0]);
                for size in &sizes[1..] {
                    seat.turn_to(*size);
                    // (Of five rows the settings take none.)
                    if size.1 > 5 && !setting_in_sight(&seat) {
                        wrong.push(format!("{label}, {sizes:?}: out of sight at {size:?}"));
                    }
                }
            }
        }
    }
    none(&wrong);
}

#[test]
fn a_setting_the_user_has_scrolled_away_from_stays_away() {
    let mut seat = settings_at(Setting::Theme, Platform::Browser, (41, 23));
    seat.wheel(ENTRIES);
    assert!(!setting_in_sight(&seat));
    for size in [(41, 9), (60, 12), (36, 23), (41, 23)] {
        seat.turn_to(size);
        assert!(!setting_in_sight(&seat), "{size:?}");
    }
    // The next key goes on from it, in sight again.
    seat.press(KeyCode::Down);
    seat.look();
    assert!(setting_in_sight(&seat));
}

/// The connection's row says what went wrong, on lines of its own above "Log out".
#[test]
fn the_selected_setting_stays_in_sight_when_a_row_above_it_takes_more_lines() {
    let trouble = || {
        MatrixEvent::SyncTrouble(SyncTrouble {
            why: "the server did not answer for a while".into(),
            at: "12:34".into(),
            in_a_row: 3,
            reload: false,
            answered: false,
        })
    };
    for size in [(41, 23), (41, 9), (80, 14)] {
        let mut seat = settings_at(Setting::Logout, Platform::Browser, size);
        assert!(setting_in_sight(&seat), "{size:?}");
        seat.app.on_matrix(trouble());
        seat.look();
        assert!(setting_in_sight(&seat), "{size:?}");
        // Scrolled away from, it stays away.
        for _ in 0..ENTRIES {
            seat.wheel_up();
        }
        assert!(!setting_in_sight(&seat), "{size:?}");
        seat.app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        seat.look();
        assert!(!setting_in_sight(&seat), "{size:?}");
    }
}

/// The first line of the settings on the screen.
fn scrolled_to(seat: &Seat) -> usize {
    let Some(Modal::Settings(menu)) = &seat.app.modal else {
        panic!("no settings");
    };
    menu.scroll
}

/// The first or the last line of the settings that is a setting's, and which.
fn setting_line(seat: &Seat, last: bool) -> Option<((u16, u16), usize)> {
    let window = seat.app.hits.last_rect_of(HitId::Overlay)?;
    let column = window.x + 3;
    let mut rows: Vec<u16> = (window.y..window.bottom()).collect();
    if last {
        rows.reverse();
    }
    rows.into_iter()
        .find_map(|row| match seat.app.hits.at(column, row) {
            Some(HitId::Setting(index, _)) => Some(((column, row), index)),
            _ => None,
        })
}

/// A tap on the lowest setting on the screen, which then says more at the bottom of the window
/// than the one before: the list goes up, and what the tap has changed is seen.
#[test]
fn a_setting_clicked_at_the_lower_edge_stays_in_sight() {
    let mut wrong = Vec::new();
    let mut clicked = 0;
    for size in [(41, 12), (41, 16), (41, 23), (36, 23), (60, 20), (80, 24)] {
        for selected in Setting::ALL {
            if !selected.available_on(Platform::Browser) {
                continue;
            }
            for notches in 0..6 {
                let mut seat = settings_at(selected, Platform::Browser, size);
                seat.wheel(notches);
                let Some((at, index)) = setting_line(&seat, true) else {
                    continue;
                };
                let label = Setting::ALL[index].label();
                if !seat.line(at.1).contains(label) {
                    continue;
                }
                seat.click(at);
                if !matches!(&seat.app.modal, Some(Modal::Settings(_))) {
                    continue;
                }
                clicked += 1;
                if !setting_in_sight(&seat) {
                    wrong.push(format!("{label} at {size:?}"));
                }
            }
        }
    }
    none(&wrong);
    assert!(clicked >= 300, "{clicked}");
}

/// Clicked on a line of a row whose label is above the upper edge, the list stays where it is:
/// the next click on the same place means the same row.
#[test]
fn a_click_on_a_setting_cut_off_at_the_top_moves_no_row() {
    let mut clicked = 0;
    for selected in Setting::ALL {
        if !selected.available_on(Platform::Browser) {
            continue;
        }
        for notches in 0..12 {
            let mut seat = settings_at(selected, Platform::Browser, (41, 16));
            for _ in 0..notches {
                seat.wheel_up();
            }
            let Some((at, index)) = setting_line(&seat, false) else {
                continue;
            };
            let label = Setting::ALL[index].label();
            if seat.line(at.1).contains(label) || !setting_in_sight(&seat) {
                continue;
            }
            let first = scrolled_to(&seat);
            seat.click(at);
            if !matches!(&seat.app.modal, Some(Modal::Settings(_))) {
                continue;
            }
            clicked += 1;
            assert_eq!(scrolled_to(&seat), first, "{label}");
            let now = seat.app.hits.at(at.0, at.1);
            assert!(
                matches!(now, Some(HitId::Setting(same, _)) if same == index),
                "{label}: {now:?}"
            );
        }
    }
    assert!(clicked > 0);
}
