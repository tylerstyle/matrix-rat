//! What a key brings into sight in a low window, a finger does, too.
//!
//! A phone on its side has room for a few rows of a window above its keyboard. What has no row there
//! comes into sight as Tab goes to it, which a phone has only in the key bar. So a swipe has to do
//! the same ([`crate::scroll::controls`]).

use super::{Fixture, extra_sweep_fixtures, fixtures, popup_hits_slice, popup_state, render};
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::Click;
use crate::platform::Platform;
use crate::ui::hit::HitId;

mod focus;

/// Phones on their side with the keyboard open, and small ones held upright.
const LOW: [(u16, u16); 7] = [
    (100, 8),
    (100, 9),
    (100, 10),
    (100, 12),
    (41, 8),
    (41, 12),
    (36, 14),
];

/// Whether a finger gets at it by something else than a swipe: a tap on a member has the buttons of
/// that one. (And a toast is no part of a window.)
fn has_its_way(id: HitId) -> bool {
    matches!(
        id,
        HitId::ToastDetails
            | HitId::Do(Action::Manage(
                Click::MemberChat
                    | Click::MemberRole
                    | Click::MemberIgnore
                    | Click::MemberBan
                    | Click::MemberRemove
                    | Click::MemberUnban
            ))
    )
}

/// What can be tapped in the window on top.
fn controls(app: &App, (width, height): (u16, u16)) -> Vec<HitId> {
    let hits = popup_hits_slice(app.hits.entries(), width, height);
    let window = hits.iter().rposition(|(_, id)| *id == HitId::Overlay);
    let hits = window.map_or(&[][..], |window| &hits[window + 1..]);
    let hits = hits.iter().map(|(_, id)| *id);
    hits.filter(|id| !has_its_way(*id)).collect()
}

/// `window` is open on a screen of this size.
fn open(window: &Fixture, platform: Platform, size: (u16, u16)) -> App {
    let mut app = App::demo();
    app.set_platform(platform);
    app.set_key_bar(platform == Platform::Browser);
    let _ = render(&mut app, size.0, size.1);
    (window.setup)(&mut app);
    let _ = render(&mut app, size.0, size.1);
    app
}

/// What can be tapped in it, one time or another, while Tab is pressed.
fn by_tab(window: &Fixture, platform: Platform, size: (u16, u16)) -> Vec<HitId> {
    let mut app = open(window, platform, size);
    let state = popup_state(&app);
    let mut seen = Vec::new();
    for _ in 0..40 {
        seen.extend(controls(&app, size));
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        app.on_event(InputEvent::Key(tab));
        let _ = render(&mut app, size.0, size.1);
        if popup_state(&app) != state {
            break;
        }
    }
    seen
}

/// And while a finger swipes up and down.
fn by_swipes(window: &Fixture, platform: Platform, size: (u16, u16)) -> Vec<HitId> {
    let mut app = open(window, platform, size);
    let mut seen = controls(&app, size);
    for lines in [1, -1] {
        for _ in 0..80 {
            let (column, row) = (size.0 / 2, size.1 / 3);
            app.on_event(InputEvent::Scroll { column, row, lines });
            let _ = render(&mut app, size.0, size.1);
            seen.extend(controls(&app, size));
        }
    }
    seen
}

#[test]
fn a_swipe_brings_into_sight_what_tab_does() {
    let mut missing = Vec::new();
    for platform in [Platform::Browser, Platform::Terminal] {
        for window in fixtures().iter().chain(&extra_sweep_fixtures()) {
            for size in LOW {
                let by_finger = by_swipes(window, platform, size);
                let mut only_by_tab = Vec::new();
                for id in by_tab(window, platform, size) {
                    if !by_finger.contains(&id) && !only_by_tab.contains(&id) {
                        only_by_tab.push(id);
                    }
                }
                if !only_by_tab.is_empty() {
                    let name = window.name;
                    missing.push(format!("{platform:?} {size:?} {name}: {only_by_tab:?}"));
                }
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}
