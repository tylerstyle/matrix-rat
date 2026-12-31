//! The windows in which a chat is started or somebody is invited, with the switch for past
//! messages, on a terminal, on a phone, and in windows with next to no height: what has to be known
//! before past messages are shared can be read there, or they cannot be shared.

use super::*;

/// The line that says that the server has more people is in the window on a normal
/// screen and on a phone, below all the people that are shown, and takes nothing from a
/// low one: the button, the switch and the keys stay, and so do two of the people.
#[test]
fn the_line_about_more_people_pushes_nothing_out_of_the_window() {
    use crate::manage::{NewPopup, Stage};
    use crate::matrix::{PastMessages, UserMatch};
    use crate::modal::Modal;

    const HINT: &str = "More people match: type more";
    let shown = |stage, past, found: usize, more, width, height| {
        let mut popup = NewPopup::new(stage);
        if stage == Stage::Invite {
            popup.room = Some(("!rats:example.org".into(), "Rats".into()));
        }
        popup.user = crate::lineedit::LineEdit::from("bob");
        popup.past = past;
        popup.user_results = (0..found)
            .map(|n| UserMatch {
                user_id: format!("@bob{n}:example.org"),
                display_name: None,
                avatar: None,
            })
            .collect();
        popup.user_more = more;
        let mut app = App::demo();
        if width < 80 {
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
        }
        app.modal = Some(Modal::New(Box::new(popup)));
        let view = render(&mut app, width, height);
        (app, view)
    };
    let people = |view: &str| view.matches("@bob").count();
    for (stage, past) in [
        (Stage::Direct, None),
        (Stage::Invite, None),
        (Stage::Invite, Some(PastMessages::Shareable)),
        (Stage::Invite, Some(PastMessages::FromInvite)),
    ] {
        for (width, height) in [(80, 24), (41, 30), (36, 30)] {
            let (_, view) = shown(stage, past, 10, true, width, height);
            let at = format!("{stage:?}, {past:?}, {width}x{height}:\n{view}");
            assert!(view.contains(HINT), "{at}");
            assert_eq!(people(&view), 5, "{at}");
            let last = view.find("@bob4").unwrap();
            assert!(view.find(HINT).unwrap() > last, "{at}");
        }
        for width in [36, 41, 80, 100] {
            for height in 3..=30 {
                for found in [0, 1, 2, 10] {
                    let (_, before) = shown(stage, past, found, false, width, height);
                    let (mut app, view) = shown(stage, past, found, true, width, height);
                    let at =
                        format!("{stage:?}, {past:?}, {found} found, {width}x{height}:\n{view}");
                    for word in [
                        " Start chat ",
                        " Invite ",
                        "Share past messages",
                        "User ID",
                        "Esc close",
                    ] {
                        assert_eq!(view.contains(word), before.contains(word), "{word}: {at}");
                    }
                    // Said whole or not at all.
                    assert_eq!(view.contains(HINT), view.contains("More people"), "{at}");
                    let page = people(&view);
                    assert!(page >= people(&before).min(2), "{at}");

                    // Marks beside the people say where there are more of them, and change
                    // nothing else.
                    let marks = |view: &str| (view.contains('▲'), view.contains('▼'));
                    assert_eq!(marks(&view), (false, 0 < page && page < found), "{at}");
                    if page == 0 || page == found {
                        continue;
                    }
                    for (lines, up, down) in
                        [(1, true, page + 1 < found), (found as i16, true, false)]
                    {
                        app.on_event(crate::input::InputEvent::Scroll {
                            column: 0,
                            row: 0,
                            lines,
                        });
                        let gone = render(&mut app, width, height);
                        let at = format!("{at}\n{lines} on:\n{gone}");
                        assert_eq!(marks(&gone), (up, down), "{at}");
                        assert_eq!(people(&gone), page, "{at}");
                        assert_eq!(gone.contains(HINT), view.contains(HINT), "{at}");
                        let last = format!("@bob{}", found - 1);
                        assert_eq!(gone.contains(&last), !down, "{at}");
                        assert!(!gone.contains("@bob0"), "{at}");
                    }
                }
            }
        }
    }
}

/// While a chat is made, its window has the field for the first message, with the caret,
/// and says what Enter does there, on every screen a window has room on; what else there
/// is to say gives way.
#[test]
fn the_first_message_can_be_written_on_every_screen_while_the_chat_is_made() {
    use crate::manage::{NewPopup, Stage};
    use crate::modal::Modal;
    use crate::ui::hit::{HitId, InputTarget};

    let starting = |text: &str| {
        let mut popup = NewPopup::new(Stage::Direct);
        popup.user.set("@bob:example.org");
        popup.message.set(text);
        popup.busy = Some("Starting the chat…");
        let mut app = App::demo();
        app.modal = Some(Modal::New(Box::new(popup)));
        app
    };
    for (w, h) in [
        (80, 24),
        (100, 30),
        (41, 23),
        (41, 12),
        (41, 8),
        (36, 11),
        (100, 8),
    ] {
        for bar in [false, true] {
            let mut app = starting("Hello Bob,\nare you there?");
            if bar {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            let view = render(&mut app, w, h);
            assert!(view.contains("Message"), "{w}x{h} {bar}:\n{view}");
            assert!(view.contains("there?"), "{w}x{h} {bar}:\n{view}");
            assert!(view.contains("Enter new line"), "{w}x{h} {bar}:\n{view}");
            let target = InputTarget::NewField(NewPopup::MESSAGE);
            assert!(app.hits.rect_of(HitId::Input(target)).is_some());
            if h >= 12 {
                assert!(
                    view.contains("Starting the chat…"),
                    "{w}x{h} {bar}:\n{view}"
                );
            }
            if h >= 23 {
                let words: String = view.split_whitespace().collect();
                for said in ["@bob:example.org", "Nothing", "sent"] {
                    assert!(words.contains(said), "{w}x{h} {bar} {said}:\n{view}");
                }
                assert!(view.contains("Bob,↵are"), "{w}x{h} {bar}:\n{view}");
            }
        }
    }
    insta::assert_snapshot!("new_chat_starting", render(&mut starting("Hello"), 80, 24));
    let mut phone = starting("Hello Bob,\nare you there? I am at the station already.");
    phone.set_platform(crate::platform::Platform::Browser);
    phone.set_key_bar(true);
    insta::assert_snapshot!("new_chat_starting_phone", render(&mut phone, 41, 23));
    // It was not made: the address, the error, and what was written.
    if let Some(Modal::New(popup)) = &mut phone.modal {
        popup.busy = None;
        popup.error = Some("Could not start the chat: the server took too long".into());
    }
    insta::assert_snapshot!("new_chat_not_started_phone", render(&mut phone, 41, 23));
    // Esc was pressed: the last line asks whether that goes.
    phone.set_window_asks(Some(About::Message));
    insta::assert_snapshot!("new_chat_asks_again_phone", render(&mut phone, 41, 23));
    let mut asks = starting("Hello");
    asks.set_window_asks(Some(About::Message));
    insta::assert_snapshot!("new_chat_asks_again", render(&mut asks, 80, 24));
}

/// What there is to say about a person before past messages are shared with them, and
/// the line above the join requests: whole at 80x24 and on a phone's width.
#[test]
fn what_to_know_before_the_past_is_shared_fits_every_screen() {
    use crate::manage::{ACCEPTED_READ_PAST, InfoPopup, InfoRow, NewPopup, Stage};
    use crate::matrix::{Doubt, IdentityKey, PastMessages, RoomDetails, RoomKnockRequest};
    use crate::modal::Modal;

    // Words, however the lines are broken; and those of the popup alone, which starts
    // at its title, without what is drawn beside it.
    let words = |text: &str| -> String { text.split_whitespace().collect() };
    let inside = |view: &str, title: &str| -> String {
        let title: Vec<char> = format!("╭ {title}").chars().collect();
        let rows: Vec<Vec<char>> = view.lines().map(|row| row.chars().collect()).collect();
        let (top, left) = rows
            .iter()
            .enumerate()
            .find_map(|(y, row)| {
                let x = row.windows(title.len()).position(|part| part == title)?;
                Some((y, x))
            })
            .unwrap_or_else(|| panic!("no popup:\n{view}"));
        let width = rows[top][left..].iter().position(|c| *c == '╮').unwrap();
        let rows = rows[top + 1..]
            .iter()
            .take_while(|row| row.get(left) == Some(&'│'));
        let text = |row: &Vec<char>| row.iter().skip(left + 1).take(width - 1).collect();
        words(&rows.map(text).collect::<Vec<String>>().join(" "))
    };
    let phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app
    };
    let doubts = [
        Doubt::Changed(IdentityKey::for_test("another key")),
        Doubt::NoLongerVerified,
        Doubt::Unchecked,
    ];
    for (width, height) in [(80, 24), (41, 23), (41, 30), (36, 30)] {
        for doubt in &doubts {
            let mut popup = NewPopup::new(Stage::Invite);
            popup.room = Some(("!rats:example.org".into(), "Rats".into()));
            popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
            popup.past = Some(PastMessages::Shareable);
            // The longer of the two ways it is said.
            popup.error = Some(format!("{} Not invited yet.", doubt.reason()));
            popup.set_doubt("@erin:example.org".into(), doubt.clone());
            let mut app = if width == 80 { App::demo() } else { phone() };
            app.modal = Some(Modal::New(Box::new(popup)));
            let view = render(&mut app, width, height);
            let at = format!("{doubt:?} at {width}x{height}");
            let said = words(&format!("{} Not invited yet.", doubt.reason()));
            assert!(inside(&view, "Invite to").contains(&said), "{at}:\n{view}");
            for part in [" Invite ", "Esc close"] {
                assert!(view.contains(part), "{part:?}, {at}:\n{view}");
            }
            assert_eq!(
                view.contains("[ ] Share past messages"),
                *doubt != Doubt::NoLongerVerified,
                "{at}:\n{view}"
            );
        }
        // What is said when it failed, the longest of it, and with a request to join that
        // was accepted.
        let out = "Their devices may already have the keys to past messages";
        for (accepts, said) in [
            (
                false,
                format!(
                    "It is not known whether the invitation went out (the server could not be \
                     reached): open Room info (F4) and check the member list. {out}."
                ),
            ),
            (
                true,
                format!(
                    "@erin:example.org was not let in: the server did not answer. {out}, which \
                     cannot be taken back. Try again, with sharing or without."
                ),
            ),
            (
                true,
                format!(
                    "{} @erin:example.org is not let in yet.",
                    Doubt::NoLongerVerified.reason()
                ),
            ),
        ] {
            let mut popup = NewPopup::new(Stage::Invite);
            popup.room = Some(("!rats:example.org".into(), "Rats".into()));
            popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
            popup.join_request = accepts.then(|| "@erin:example.org".to_owned());
            popup.past = Some(PastMessages::Shareable);
            popup.error = Some(said.clone());
            let mut app = if width == 80 { App::demo() } else { phone() };
            app.modal = Some(Modal::New(Box::new(popup)));
            let view = render(&mut app, width, height);
            let at = format!("{said} at {width}x{height}");
            let (title, button) = if accepts {
                ("Accept a", " Accept ")
            } else {
                ("Invite to", " Invite ")
            };
            assert!(
                inside(&view, title).contains(&words(&said)),
                "{at}:\n{view}"
            );
            // The field, of which 36 columns show the end.
            assert!(
                inside(&view, title).contains("rin:example.org"),
                "{at}:\n{view}"
            );
            assert!(
                view.contains(button) && view.contains("Esc close"),
                "{at}:\n{view}"
            );
        }
        let mut info = InfoPopup::new("!rats:example.org", "Rats", crate::model::RoomKind::Room);
        info.set_details(RoomDetails {
            joined: 1,
            knock_requests: vec![RoomKnockRequest {
                user_id: "@erin:example.org".into(),
                name: "Erin".into(),
                reason: None,
                acceptable: true,
                declinable: true,
                bannable: true,
            }],
            newcomers_read_past: true,
            ..RoomDetails::default()
        });
        info.select(InfoRow::KnockRequest(0));
        let mut app = if width == 80 { App::demo() } else { phone() };
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        let view = render(&mut app, width, height);
        assert!(
            inside(&view, "Room info").contains(&words(ACCEPTED_READ_PAST)),
            "{width}x{height}:\n{view}"
        );
    }
}

/// In a window with next to no height the field gives way: the reason why the switch
/// went off is on screen, or the switch cannot be turned on.
#[test]
fn why_sharing_was_turned_off_is_on_screen_in_the_lowest_window() {
    use crate::manage::{NewPopup, Stage};
    use crate::matrix::{Doubt, IdentityKey, PastMessages};
    use crate::modal::Modal;

    let app_with = |doubt: &Doubt| {
        let mut popup = NewPopup::new(Stage::Invite);
        popup.room = Some(("!rats:example.org".into(), "Rats".into()));
        popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
        popup.past = Some(PastMessages::Shareable);
        popup.error = Some(format!("{} Not invited yet.", doubt.reason()));
        popup.set_doubt("@erin:example.org".into(), doubt.clone());
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app.modal = Some(Modal::New(Box::new(popup)));
        app
    };
    // (The first line has every column of the window at 33.)
    for (width, height) in [(36, 14), (36, 11), (33, 8), (41, 12), (41, 8), (100, 8)] {
        for doubt in [
            Doubt::Changed(IdentityKey::for_test("another key")),
            Doubt::NoLongerVerified,
            Doubt::Unchecked,
        ] {
            let mut app = app_with(&doubt);
            let view = render(&mut app, width, height);
            assert!(
                view.contains(doubt.headline()),
                "{doubt:?}, {width}x{height}:\n{view}"
            );
            assert_eq!(
                view.contains("[ ] Share past messages"),
                doubt != Doubt::NoLongerVerified,
                "{doubt:?}, {width}x{height}:\n{view}"
            );
            assert!(view.contains(" Invite "), "{width}x{height}:\n{view}");
        }
    }
    // However low: what cannot be read cannot be agreed to, and what can be read can.
    for width in [36, 41, 100] {
        for height in 3..=30 {
            for found in [0, 5] {
                let doubt = Doubt::Unchecked;
                let mut app = app_with(&doubt);
                if let Some(Modal::New(popup)) = &mut app.modal {
                    popup.user_results = (0..found)
                        .map(|n| crate::matrix::UserMatch {
                            user_id: format!("@erin{n}:example.org"),
                            display_name: None,
                            avatar: None,
                        })
                        .collect();
                }
                let view = render(&mut app, width, height);
                let Some(Modal::New(popup)) = &mut app.modal else {
                    panic!("the popup is gone")
                };
                popup.settle();
                assert!(popup.flip(NewPopup::SHARE));
                assert_eq!(
                    popup.share_past,
                    view.contains(doubt.headline()),
                    "{width}x{height}, {found} found:\n{view}"
                );
            }
        }
    }
}

/// Whom it is about, and that something goes on, is on screen in the lowest window that
/// a popup is drawn in; and no key goes to a field that is not.
#[test]
fn the_lowest_window_names_the_person_and_says_what_is_waited_for() {
    use crate::manage::{NewPopup, Stage};
    use crate::matrix::{Doubt, IdentityKey, PastMessages};
    use crate::modal::Modal;

    const ERIN: &str = "@erin:example.org";
    // The field on a phone has one column less than that, and shows the end.
    let named = "rin:example.org";
    let invitation = |doubt: Option<Doubt>, past| {
        let mut popup = NewPopup::new(Stage::Invite);
        popup.room = Some(("!rats:example.org".into(), "Rats".into()));
        popup.user = crate::lineedit::LineEdit::from(ERIN);
        popup.past = Some(past);
        if let Some(doubt) = doubt {
            popup.error = Some(doubt.reason().to_owned());
            popup.set_doubt(ERIN.into(), doubt);
        }
        popup
    };
    let shown = |popup: NewPopup, width, height| {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app.modal = Some(Modal::New(Box::new(popup)));
        let view = render(&mut app, width, height);
        let Some(Modal::New(popup)) = app.modal else {
            panic!("the popup is gone")
        };
        (view, popup)
    };
    for width in [36, 41, 100] {
        for height in 3..=30 {
            for past in [PastMessages::Shareable, PastMessages::FromInvite] {
                let mut popup = invitation(None, past);
                popup.busy = Some("Sharing past messages, then inviting.");
                let (view, _) = shown(popup, width, height);
                if !view.contains("Invite to this room") {
                    continue;
                }
                let at = format!("{past:?}, {width}x{height}:\n{view}");
                assert!(view.contains("Sharing past messages,"), "{at}");
                assert!(view.contains(named), "{at}");
            }
            for doubt in [
                Doubt::Changed(IdentityKey::for_test("another key")),
                Doubt::NoLongerVerified,
                Doubt::Unchecked,
            ] {
                let popup = invitation(Some(doubt.clone()), PastMessages::Shareable);
                let (view, popup) = shown(popup, width, height);
                if !view.contains("Esc close") {
                    continue;
                }
                let at = format!("{doubt:?}, {width}x{height}:\n{view}");
                assert!(view.contains(named), "{at}");
                assert_eq!(popup.focus == 0, view.contains("User ID"), "{at}");
                // Another thing to say does not need the field's row.
                let mut popup = popup;
                popup.error = Some("Could not invite: not allowed".into());
                let (view, _) = shown(*popup, width, height);
                assert!(view.contains("User ID"), "{at}\n{view}");
            }
        }
    }
}

/// The invitation's popup with its switch for past messages: at 80x24, on a phone's
/// width, and with next to no height left by the keyboard.
#[test]
fn the_switch_for_past_messages_fits_every_screen() {
    use crate::manage::{NewPopup, Stage};
    use crate::matrix::PastMessages;
    use crate::modal::Modal;
    use crate::ui::hit::HitId;

    let popup = |past, error: Option<&str>| {
        let mut popup = NewPopup::new(Stage::Invite);
        popup.room = Some(("!rats:example.org".into(), "Rats".into()));
        popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
        popup.past = Some(past);
        popup.error = error.map(Into::into);
        Some(Modal::New(Box::new(popup)))
    };
    let flip = HitId::Do(crate::action::Action::Manage(crate::manage::Click::Flip(
        NewPopup::SHARE,
    )));
    let failed = "Not invited. Past messages could not be shared: the server could not be \
                  reached. Try again, or turn sharing off.";

    let mut app = App::demo();
    app.modal = popup(PastMessages::Shareable, None);
    insta::assert_snapshot!("invite_past_messages_80x24", render(&mut app, 80, 24));
    app.modal = popup(PastMessages::Shareable, Some(failed));
    let view = render(&mut app, 80, 24);
    for part in [
        "[x] Share past messages",
        "They can read what was written before they came.",
        " Invite ",
        "or turn sharing off.",
        "Tab to sharing · Enter invite · Esc close",
    ] {
        assert!(view.contains(part), "{part:?} at 80x24:\n{view}");
    }

    let phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app
    };
    let mut app = phone();
    app.modal = popup(PastMessages::Shareable, None);
    insta::assert_snapshot!("invite_past_messages_phone", render(&mut app, 41, 30));
    for width in [41, 36] {
        for (height, error) in [
            (30, None),
            (30, Some(failed)),
            (12, None),
            (12, Some(failed)),
        ] {
            let mut app = phone();
            app.modal = popup(PastMessages::Shareable, error);
            let view = render(&mut app, width, height);
            let at = format!("{width}x{height}, error: {}", error.is_some());
            for part in [
                "User ID",
                "[x] Share past messages",
                " Invite ",
                "Enter invite · Esc close",
            ] {
                assert!(view.contains(part), "{part:?} at {at}:\n{view}");
            }
            assert!(
                error.is_none() || view.contains("Not invited."),
                "{at}:\n{view}"
            );
            assert!(app.hits.rect_of(flip).is_some(), "{at}:\n{view}");
        }
        // Whatever height is left: the explanation is never cut in the middle.
        for height in 10..=30 {
            let mut app = phone();
            app.modal = popup(PastMessages::Shareable, None);
            if let Some(Modal::New(popup)) = &mut app.modal {
                popup.room = Some((
                    "!rats:example.org".into(),
                    "The rats of the harbour and their friends".into(),
                ));
            }
            let view = render(&mut app, width, height);
            let explained = view.contains("Who to invite") || view.contains("Search by name");
            assert_eq!(
                explained,
                view.contains("@name:server."),
                "{width}x{height}:\n{view}"
            );
        }
        // The longest line, where there is no switch.
        let mut app = phone();
        app.modal = popup(PastMessages::NoCrossSigning, None);
        let view = render(&mut app, width, 30);
        assert!(view.contains("does not have yet."), "{width}:\n{view}");
        assert!(app.hits.rect_of(flip).is_none());
    }
}
