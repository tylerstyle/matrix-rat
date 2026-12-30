use std::collections::BTreeMap;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use crate::app::App;
use crate::lineedit::LineEdit;
use crate::manage::{Click, InfoPopup, OnTop, SettingSubview};
use crate::modal::Modal;
use crate::platform::Platform;
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::roominfo::hit;
use crate::ui::roominfo::tests::full_settings_details;

/// The app with a page of the room's settings, on a phone with its key bar or in a terminal.
/// `busy` is what is being done.
fn app_with(page: SettingSubview, phone: bool, busy: Option<&'static str>) -> App {
    let mut app = App::demo();
    if phone {
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
    }
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(full_settings_details());
    info.busy = busy;
    info.on_top = OnTop::Page(page);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    app
}

/// What the window says on a screen of this size, as one line, and the place inside its frame.
/// `None` where the screen has no room for a window.
fn said(app: &mut App, (width, height): (u16, u16)) -> Option<(String, Rect)> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    // The page lies on the window of the room's info. (The key bar of a phone has ground of its
    // own, but never the five rows of the lowest window.)
    let window = |pair: &[(Rect, HitId)]| match pair {
        [(_, HitId::Backdrop), (window, HitId::Overlay)] => (window.height >= 5).then_some(*window),
        _ => None,
    };
    let window = app.hits.entries().windows(2).rev().find_map(window)?;
    let inside = Rect::new(
        window.x + 2,
        window.y + 1,
        window.width - 4,
        window.height - 2,
    );
    let buffer = terminal.backend().buffer();
    let text: String = inside
        .rows()
        .map(|row| {
            let row: String = row.positions().map(|at| buffer[at].symbol()).collect();
            row + " "
        })
        .collect();
    Some((
        text.split_whitespace().collect::<Vec<_>>().join(" "),
        inside,
    ))
}

/// The one thing to know before it is done. Only a window of three lines lacks it while it has
/// something else to tell: the others are the field and the buttons.
#[test]
fn that_encryption_cannot_be_undone_is_said_whole_in_every_window() {
    let long = ["The homeserver could not turn it on just now"; 4].join(": ");
    let mut wrong: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (error, busy) in [
        (None, None),
        (Some("The homeserver said no."), None),
        (Some(long.as_str()), None),
        (None, Some("Saving…")),
    ] {
        for (phone, widths) in [(false, 22..=100), (true, 22..=45)] {
            let page = SettingSubview::EncryptConfirm {
                confirm: LineEdit::default(),
                focus: 0,
                error: error.map(str::to_owned),
            };
            let mut app = app_with(page, phone, busy);
            let mut drawn = 0;
            for size in widths.flat_map(|width| (7..=24).map(move |height| (width, height))) {
                let Some((words, inside)) = said(&mut app, size) else {
                    assert!(phone, "no window on {size:?}");
                    continue;
                };
                drawn += 1;
                let news = error.or(busy);
                let no_room = news.is_some() && inside.height == 3;
                let warned = ["cannot be undone.", "Can't be undone."];
                let warned = warned.iter().any(|warning| words.contains(warning));
                let mut must = |what: &'static str, is: bool| {
                    if !is {
                        let shown = format!("{size:?}, phone {phone}, {news:?}: {words}");
                        wrong.entry(what).or_default().push(shown);
                    }
                };
                must("the warning", no_room || warned);
                must(
                    "the error",
                    error.is_none() || words.contains("The homeserver"),
                );
                must(
                    "what is being done",
                    busy.is_none_or(|busy| words.contains(busy)),
                );
                // Both buttons whole, beside each other.
                must(
                    "a button",
                    words.contains(" [Turn ") && words.contains("on] ["),
                );
                must(
                    "the way out",
                    words.contains("[Cancel]") || words.contains("[Back]"),
                );
                let field = HitId::Input(InputTarget::RoomSettingEncrypt);
                let clicks = [
                    field,
                    hit(Click::SettingSlot(1)),
                    hit(Click::SettingSlot(2)),
                ];
                for click in clicks {
                    let at = app.hits.rect_of(click);
                    let inside = at.is_some_and(|at| !at.is_empty() && inside.union(at) == inside);
                    must("a click", inside == busy.is_none());
                }
            }
            assert!(drawn > 300, "{drawn} windows");
        }
    }
    for (what, screens) in &wrong {
        // From all over the sizes: the narrowest ones alone would hide the others.
        let some = screens.iter().step_by(screens.len().div_ceil(20));
        let some = some.map(String::as_str).collect::<Vec<_>>().join("\n");
        println!(
            "{what} is wrong on {} screens, among them\n{some}\n",
            screens.len()
        );
    }
    assert!(wrong.is_empty(), "{:?}", wrong.keys());
}

/// Of a long text there is a line in every window, also in one of three lines: the others are the
/// buttons and the hint.
#[test]
fn something_of_what_is_asked_can_be_read_in_every_window() {
    let upgrade = |error: Option<&str>| SettingSubview::UpgradeConfirm {
        focus: 1,
        error: error.map(str::to_owned),
        scroll: 0,
    };
    let list = || SettingSubview::ListConfirm {
        focus: 1,
        scroll: 0,
    };
    let mut wrong = Vec::new();
    for (page, busy, go) in [
        (upgrade(None), None, "[Upgrade"),
        (upgrade(None), Some("Upgrading…"), "[Upgrade"),
        (upgrade(Some("The homeserver said no.")), None, "[Upgrade"),
        (list(), None, "[List"),
        (list(), Some("Saving…"), "[List"),
    ] {
        for phone in [false, true] {
            let mut app = app_with(page.clone(), phone, busy);
            for size in (22..=60).flat_map(|width| (7..=24).map(move |height| (width, height))) {
                let Some((words, _)) = said(&mut app, size) else {
                    assert!(phone, "no window on {size:?}");
                    continue;
                };
                let buttons = [format!("{go}] ["), format!("{go} room] [")];
                let whole = buttons.iter().any(|buttons| words.contains(buttons));
                let way_out = words.contains("[Cancel]") || words.contains("[Back]");
                if !(words.starts_with("This makes") && whole && way_out) {
                    wrong.push(format!("{size:?}, phone {phone}, {busy:?}: {words}"));
                }
            }
        }
    }
    let some = wrong.iter().step_by(wrong.len().div_ceil(20).max(1));
    let some = some.collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{} screens: {some:#?}", wrong.len());
}
