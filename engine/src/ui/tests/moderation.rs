//! Pinned messages, the windows that ask for a reason before a message is deleted or somebody is
//! banned, and what is said after one was forwarded.

use super::*;

/// A pinned list loaded before midnight, or kept in the worker's cache from the day
/// before, names each message's day as it is when the list is drawn.
#[test]
fn the_pinned_list_names_the_day_as_it_is_when_drawn() {
    use crate::action::Action;
    use crate::modal::Modal;
    use crate::model::PinnedMessage;

    let today = jiff::civil::date(2026, 12, 16);
    let mut app = App::demo();
    app.date_clock = crate::dates::Clock::Fixed(today);
    app.on_tick();
    app.perform(Action::OpenPinned);
    let Some(Modal::Pinned(popup)) = &mut app.modal else {
        panic!("no pinned list");
    };
    popup.set_items(
        vec![PinnedMessage {
            event_id: "$1".into(),
            sender: "carol".into(),
            sender_id: Some("@carol:example.org".into()),
            day: String::new(),
            date: Some(today),
            time: "23:50".into(),
            snippet: "good night".into(),
            redacted: false,
            undecryptable: false,
            ignored: false,
        }],
        None,
    );
    let shown = render(&mut app, 100, 30);
    assert!(shown.contains("Today 23:50"), "{shown}");
    app.date_clock = crate::dates::Clock::Fixed(today.tomorrow().unwrap());
    app.on_tick();
    let shown = render(&mut app, 100, 30);
    assert!(shown.contains("Yesterday 23:50"), "{shown}");
    app.date_clock = crate::dates::Clock::Fixed(jiff::civil::date(2026, 12, 20));
    app.on_tick();
    let shown = render(&mut app, 100, 30);
    assert!(shown.contains("Wed 16 Dec 2026 23:50"), "{shown}");
}

#[test]
fn moderation_modals_and_pinned_toast_snapshots() {
    use crate::action::Action;
    use crate::matrix::{MemberRole, RoomDetails, RoomMember};
    use crate::modal::Modal;
    use crate::model::PinnedMessage;

    // Pinned messages popup (normal + redacted pin).
    let mut pinned_app = App::demo();
    pinned_app.perform(Action::OpenPinned);
    if let Some(Modal::Pinned(ref mut popup)) = pinned_app.modal {
        popup.can_pin = true;
        popup.set_items(
            vec![
                PinnedMessage {
                    event_id: "$1".into(),
                    sender: "carol".into(),
                    sender_id: Some("@carol:example.org".into()),
                    day: "Today".into(),
                    date: None,
                    time: "09:12".into(),
                    snippet: "Is the sliding sync proxy still needed?".into(),
                    redacted: false,
                    undecryptable: false,
                    ignored: false,
                },
                PinnedMessage {
                    event_id: "$2".into(),
                    sender: "bob".into(),
                    sender_id: Some("@bob:example.org".into()),
                    day: "Yesterday".into(),
                    date: None,
                    time: "18:04".into(),
                    snippet: String::new(),
                    redacted: true,
                    undecryptable: false,
                    ignored: false,
                },
            ],
            None,
        );
    }
    insta::assert_snapshot!("pinned_popup", render(&mut pinned_app, 100, 30));

    // ReasonConfirmPopup (redact).
    let mut redact_app = App::demo();
    let mut redact_modal = crate::modal::ReasonConfirmPopup::redact(
        redact_app.rooms[redact_app.active].id.clone(),
        crate::model::ItemRef::Event("$1".into()),
        "carol".into(),
        "Morning! Is the sliding sync proxy still needed?".into(),
        false,
    );
    redact_modal.reason.set("duplicate question");
    redact_app.modal = Some(Modal::ReasonConfirm(redact_modal));
    insta::assert_snapshot!("reason_confirm_redact", render(&mut redact_app, 100, 30));

    // RoomInfo showing Banned section, custom power level, and inline BanPrompt.
    let mut info_app = App::demo();
    info_app.perform(Action::RoomInfo);
    if let Some(Modal::RoomInfo(ref mut info)) = info_app.modal {
        info.details = Some(RoomDetails {
            name: "rust".into(),
            topic: "Matrix TUI dev".into(),
            joined: 3,
            own_power_level: 100,
            admin_count: 1,
            members: vec![
                RoomMember {
                    user_id: "@alice:example.org".into(),
                    name: "alice".into(),
                    role: MemberRole::Admin,
                    power_level: 100,
                    own: true,
                    role_editable: true,
                    ..RoomMember::default()
                },
                RoomMember {
                    user_id: "@carol:example.org".into(),
                    name: "carol".into(),
                    role: MemberRole::Moderator,
                    power_level: 75,
                    bannable: true,
                    role_editable: true,
                    ..RoomMember::default()
                },
                RoomMember {
                    user_id: "@eve:example.org".into(),
                    name: "eve".into(),
                    role: MemberRole::User,
                    power_level: 0,
                    banned: true,
                    unbannable: true,
                    ..RoomMember::default()
                },
            ],
            ..RoomDetails::default()
        });
        info.select(crate::manage::InfoRow::Member(1));
        info.on_top = crate::manage::OnTop::Reason(crate::manage::BanPrompt::new(
            "@carol:example.org".into(),
            "carol".into(),
        ));
    }
    insta::assert_snapshot!("room_info_moderation", render(&mut info_app, 100, 30));

    // Timeline "(pinned)" badge + Forwarded toast with "Open ->" button.
    let mut toast_app = App::demo();
    if let Some(first) = toast_app.rooms[toast_app.active].messages.get_mut(1) {
        first.pinned = true;
    }
    let target_id = toast_app.rooms[1].id.clone();
    toast_app.on_matrix(crate::matrix::MatrixEvent::ForwardResult {
        to_room_id: target_id,
        to_room_name: "design".into(),
        result: Ok(()),
    });
    insta::assert_snapshot!(
        "pinned_badge_and_forward_toast",
        render(&mut toast_app, 100, 30)
    );
}
