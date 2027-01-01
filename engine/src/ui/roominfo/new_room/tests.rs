use super::footer;
use crate::app::App;
use crate::app::inventory::words_in_the_window;
use crate::manage::{Click, NewPopup, Stage};
use crate::matrix::PreviewMembership;
use crate::modal::Modal;
use crate::ui::hit::{HitId, InputTarget};
use crate::ui::roominfo::hit;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

/// The preview of a room counted its rows, and placed its buttons, for a popup two
/// columns wider than the one it is drawn in where the window is no wider than that.
#[test]
fn a_room_preview_shows_all_it_says_in_a_narrow_window() {
    use crate::matrix::{PreviewJoinRule, RoomPreview};
    let mut wrong = Vec::new();
    for screen in 30..=80u16 {
        // The popup is at most 66 columns wide, with four of them for its border.
        let inner = usize::from(66.min(screen - 2) - 4);
        // On two lines, the second with only this word: one line with two columns more.
        let text = |last: &str| format!("{} {last}", "y".repeat(inner + 1 - last.len()));
        let found = || RoomPreview {
            room_id: "!club:example.org".into(),
            canonical_alias: None,
            name: Some("Tea Club".into()),
            topic: None,
            avatar: None,
            joined_members: 4,
            join_rule: PreviewJoinRule::Public,
            encrypted: Some(true),
            world_readable: false,
            membership: PreviewMembership::None,
            via: Vec::new(),
            space: false,
        };
        let topic = RoomPreview {
            topic: Some(text("tea")),
            ..found()
        };
        for (name, preview, error, wanted) in [
            ("the topic", Some(topic), None, vec!["tea", "History"]),
            (
                "the message",
                Some(found()),
                Some(text("full")),
                vec!["full", "History"],
            ),
            (
                "the message without a preview",
                None,
                Some(text("full")),
                vec!["full"],
            ),
        ] {
            let mut app = App::demo();
            let mut popup = NewPopup::new(Stage::Preview);
            popup.preview = preview;
            popup.error = error;
            let labels: Vec<_> = popup
                .preview_buttons()
                .into_iter()
                .map(|button| button.label())
                .collect();
            app.modal = Some(Modal::New(Box::new(popup)));
            let mut terminal = Terminal::new(TestBackend::new(screen, 40)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let overlay = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let shown = |area: Rect| -> Vec<String> {
                (area.y..area.bottom())
                    .map(|y| {
                        (area.x..area.right())
                            .map(|x| buffer[(x, y)].symbol())
                            .collect()
                    })
                    .collect()
            };
            let lines = shown(overlay);
            for word in wanted {
                if !lines.iter().any(|line| line.contains(word)) {
                    wrong.push(format!("{name}, {screen} columns: no {word:?}"));
                }
            }
            for (index, label) in labels.into_iter().enumerate() {
                let drawn = app
                    .hits
                    .rect_of(hit(Click::PreviewBtn(index)))
                    .map(|rect| shown(rect).concat());
                if drawn.as_deref() != Some(label) {
                    wrong.push(format!("{name}, {screen} columns: {label:?} is {drawn:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn invite_footer_mentions_tab_with_results_and_specific_enter_verb() {
    let mut form = NewPopup::new(Stage::Invite);
    form.single = true;
    form.past = Some(crate::matrix::PastMessages::Shareable);
    form.user_results.push(crate::matrix::UserMatch {
        user_id: "@bob:example.org".to_owned(),
        display_name: Some("Bob".to_owned()),
        avatar: None,
    });
    assert_eq!(footer(&form), "↑↓ pick · Tab sharing · Enter · Esc close");

    form.past = Some(crate::matrix::PastMessages::NoCrossSigning);
    assert_eq!(footer(&form), "↑↓ pick · Enter · Esc close");

    form.user_results.clear();
    assert_eq!(footer(&form), "Enter invite · Esc close");

    form.user.set("@bob:example.org");
    form.join_request = Some("@bob:example.org".to_owned());
    assert_eq!(footer(&form), "Enter accept · Esc close");
}

/// It was cut in every window, on a phone before it said what can be done.
#[test]
fn a_room_without_a_preview_can_be_joined_all_the_same_and_a_phone_says_so() {
    let whole = "Preview unavailable; you can still try to join or ask to join.";
    let short = "No preview; try joining anyway";
    for (columns, words) in [(100, whole), (80, whole), (41, short), (36, short)] {
        let mut app = App::demo();
        app.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Preview))));
        let mut terminal = Terminal::new(TestBackend::new(columns, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let shown = format!("{}", terminal.backend());
        assert!(shown.contains(words), "{columns} columns: {shown}");
    }
}

/// Without a network nobody can join a room, with a preview or without. The line above the reason
/// said that one should try.
#[test]
fn nobody_is_told_to_try_to_join_a_room_while_the_server_cannot_be_reached() {
    use crate::matrix::{MatrixHandle, NoPreview, SyncStatus, SyncTrouble};

    let advice = ["try joining anyway", "you can still try"];
    for (width, height, phone) in [(41, 23, true), (80, 24, false)] {
        for (sync, answered, unreached, advised) in [
            // (The app may hear of it later than the one who asked for the preview.)
            (SyncStatus::Synced, false, true, false),
            (SyncStatus::Offline, false, false, false),
            (SyncStatus::Stopped, false, false, false),
            (SyncStatus::Synced, false, false, true),
            // The server is there, and its sync alone may have a problem.
            (SyncStatus::Offline, true, false, true),
        ] {
            let at = format!("{width}x{height}, {sync:?}, {answered}, unreached: {unreached}");
            let (handle, _commands) = MatrixHandle::for_test();
            let config = crate::config::Config::default();
            let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
            if phone {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            app.sync = Some(sync);
            app.sync_trouble = Some(SyncTrouble {
                why: "HTTP 500".into(),
                at: "07:20".into(),
                in_a_row: 3,
                reload: false,
                answered,
            });
            let mut form = NewPopup::new(Stage::Preview);
            form.preview_target = "#tea:example.org".into();
            form.preview_came(Err(NoPreview {
                why: "Could not load room preview: it is why".into(),
                unreached,
            }));
            app.modal = Some(Modal::New(Box::new(form)));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let words = words_in_the_window(&app, &terminal);
            let is_advised = advice.iter().any(|it| words.contains(it));
            assert_eq!(is_advised, advised, "{at}: {words}");
            assert_eq!(
                words.contains("Preview unavailable."),
                !advised,
                "{at}: {words}"
            );
            assert!(
                words.contains("Could not load room preview: it is why"),
                "{at}: {words}"
            );
        }
    }
}

/// The screens on which these windows are low: of a terminal, and of a phone with the key bar.
fn low_screens() -> Vec<(u16, u16, bool)> {
    let terminal = (6..=12).flat_map(|height| [(41, height, false), (100, height, false)]);
    terminal
        .chain((8..=21).map(|height| (41, height, true)))
        .collect()
}

/// The screen of this size with `form` open on it, and the app.
fn shown(screen: (u16, u16, bool), form: &NewPopup) -> (String, App) {
    let (terminal, app) = drawn(screen, form);
    (terminal.backend().to_string(), app)
}

fn drawn(
    (width, height, phone): (u16, u16, bool),
    form: &NewPopup,
) -> (Terminal<TestBackend>, App) {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    app.modal = Some(Modal::New(Box::new(form.clone())));
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    (terminal, app)
}

/// Nothing was said of it on a low screen: Enter seemed to do nothing. What has the focus is
/// beside it.
#[test]
fn a_room_that_could_not_be_made_says_why_on_the_lowest_screen() {
    for stage in [Stage::Create, Stage::CreateSpace] {
        for (screen, focus) in low_screens()
            .into_iter()
            .flat_map(|screen| (0..=NewPopup::BUTTON).map(move |focus| (screen, focus)))
        {
            let mut form = NewPopup::new(stage);
            form.public = true;
            form.focus = focus;
            form.error = Some("That address is taken.".into());
            let (text, app) = shown(screen, &form);
            assert!(
                text.contains("That address is taken."),
                "{screen:?}: {text}"
            );
            let control = match focus {
                NewPopup::ACCESS => hit(Click::Flip(NewPopup::ACCESS)),
                NewPopup::BUTTON => hit(Click::Submit),
                field => HitId::Input(InputTarget::NewField(field)),
            };
            assert!(app.hits.rect_of(control).is_some(), "{screen:?}: {text}");
        }
    }
}

/// The rows for what comes of it are there before it comes.
#[test]
fn nothing_moves_in_the_window_for_a_new_room_when_something_is_said() {
    for height in 9..=30 {
        for public in [false, true] {
            let mut form = NewPopup::new(Stage::Create);
            form.public = public;
            let places = |form: &NewPopup| {
                let (_, app) = shown((80, height, false), form);
                app.hits.entries().to_vec()
            };
            let before = places(&form);
            form.error = Some("That address is taken.".into());
            assert_eq!(places(&form), before, "{height} rows, public: {public}");
        }
    }
}

#[test]
fn a_room_that_could_not_be_joined_says_why_on_the_lowest_screen() {
    let found = crate::matrix::RoomPreview {
        room_id: "!club:example.org".into(),
        canonical_alias: Some("#tea:example.org".into()),
        name: Some("Tea Club".into()),
        topic: Some("Everything about tea. ".repeat(9)),
        avatar: None,
        joined_members: 4,
        join_rule: crate::matrix::PreviewJoinRule::Knock,
        encrypted: Some(true),
        world_readable: false,
        membership: PreviewMembership::None,
        via: Vec::new(),
        space: false,
    };
    for preview in [None, Some(found)] {
        for screen in low_screens() {
            let mut form = NewPopup::new(Stage::Preview);
            form.preview = preview.clone();
            form.preview_target = "#tea:example.org".into();
            form.error = Some("You are banned there.".into());
            let last = usize::from(form.preview_has_reason()) + form.preview_buttons().len();
            for focus in 0..last {
                form.focus = focus;
                let (text, app) = shown(screen, &form);
                let found = preview.is_some();
                let at = format!("{screen:?}, found: {found}, {focus}: {text}");
                assert!(text.contains("You are banned there."), "{at}");
                let control = match focus.checked_sub(usize::from(form.preview_has_reason())) {
                    Some(button) => hit(Click::PreviewBtn(button)),
                    None => HitId::Input(InputTarget::NewField(0)),
                };
                assert!(app.hits.rect_of(control).is_some(), "{at}");
            }
        }
    }
}

/// What a preview fails with where there is no network, on a phone and on a computer.
#[test]
fn the_whole_reason_stands_there_when_the_server_of_a_preview_could_not_be_reached() {
    let mut form = NewPopup::new(Stage::Preview);
    form.preview_target = "#tea:example.org".into();
    let whole = "Could not load room preview: the server could not be reached";
    form.error = Some(whole.into());
    for screen in [(41, 23, true), (41, 40, false), (80, 24, false)] {
        let (terminal, app) = drawn(screen, &form);
        let words = words_in_the_window(&app, &terminal);
        assert!(words.contains(whole), "{screen:?}: {words}");
    }
}

/// What a room is like is one line each: none of them gives way to the second line of what the room
/// says of itself.
#[test]
fn the_facts_of_a_room_come_before_the_rest_of_its_topic() {
    let mut form = NewPopup::new(Stage::Preview);
    form.preview = Some(crate::matrix::RoomPreview {
        room_id: "!club:example.org".into(),
        canonical_alias: None,
        name: Some("Tea Club".into()),
        topic: Some("Everything about tea. ".repeat(9)),
        avatar: None,
        joined_members: 4,
        join_rule: crate::matrix::PreviewJoinRule::Public,
        encrypted: Some(true),
        world_readable: false,
        membership: PreviewMembership::None,
        via: Vec::new(),
        space: false,
    });
    // The name, a line of the topic, five facts, the buttons; without a blank row.
    let (text, _) = shown((100, 11, false), &form);
    for words in [
        "Tea Club",
        "Everything",
        "Address",
        "Members",
        "Join rule",
        "Encryption",
        "History",
    ] {
        assert!(text.contains(words), "no {words}: {text}");
    }
}
