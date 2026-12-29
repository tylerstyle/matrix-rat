use crate::app::App;
use crate::app::rooms::tests::{
    CAROL, ROOM, accepted, accepted_as, answer, click, click_on, connected, ctrl, details, find,
    info, invited, invited_as, key, new_popup, screen, sent, type_text, with_info,
};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{ACCEPTED_READ_PAST, InfoRow, NewPopup, PAST_NOT_YET, Pending, Stage};
use crate::matrix::{
    Doubt, IdentityKey, InviteFailed, ManageCmd, ManageEvent, MatrixCmd, PAST_LOOK, PastMessages,
    PastShared, RoomDetails,
};
use crate::modal::{Modal, ToastPopup};
use crate::time::Instant;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

/// The worker's answer to what someone invited could read of the room's past, which the
/// invitation's popup asked last.
fn answer_past(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, past: PastMessages) {
    let request = sent(commands)
        .iter()
        .rev()
        .find_map(|command| match command {
            ManageCmd::PastMessages { request, room_id } if room_id == ROOM => Some(*request),
            _ => None,
        })
        .expect("the popup did not ask");
    answer(app, ManageEvent::PastMessages { request, past });
}

/// The popup to invite someone to the room, where they could read `past`.
fn inviting(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, past: PastMessages) {
    app.open_new(Stage::Invite);
    answer_past(app, commands, past);
}

fn not_shared() -> InviteFailed {
    InviteFailed {
        text: "Not invited. Past messages could not be shared: no luck.".into(),
        look: false,
        sharing: true,
        doubt: None,
        to_be_read: false,
    }
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |toast| toast.0.as_str())
}

const ERIN: &str = "@erin:example.org";

#[test]
fn inviting_from_room_info() {
    let (mut app, mut terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    click_on(&mut app, &mut terminal, "Invite someone");
    let popup = new_popup(&app);
    assert_eq!(popup.stage, Stage::Invite);
    assert_eq!(popup.room.as_ref().unwrap().0, ROOM);
    // The info view no longer needs updates.
    let asked = sent(&mut commands);
    let [
        ManageCmd::StopInfo,
        ManageCmd::PastMessages { request, room_id },
    ] = asked.as_slice()
    else {
        panic!("{asked:?}");
    };
    assert_eq!(room_id, ROOM);
    answer(
        &mut app,
        ManageEvent::PastMessages {
            request: *request,
            past: PastMessages::Open,
        },
    );
    find(&screen(&mut app, &mut terminal), "Rats");
    type_text(&mut app, "nobody");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { room_id, user_id, share: false, .. }]
            if room_id == ROOM && user_id == ERIN
    ));
    invited(
        &mut app,
        ERIN,
        Err(InviteFailed {
            text: "Could not invite: not allowed".into(),
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }),
    );
    assert_eq!(
        new_popup(&app).error.as_deref(),
        Some("Could not invite: not allowed")
    );
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "Invitation sent");
}

#[test]
fn past_messages_are_shared_unless_the_switch_is_turned_off() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    let text = screen(&mut app, &mut terminal);
    find(&text, "[x] Share past messages");
    find(&text, "They can read what was written before they came.");
    type_text(&mut app, ERIN);
    // From the field, with the switch in view as it is.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { user_id, share: true, .. }] if user_id == ERIN
    ));
    // It can take long, and says so; keys do nothing to it meanwhile.
    find(
        &screen(&mut app, &mut terminal),
        "Sharing past messages, then inviting.",
    );
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    invited(&mut app, ERIN, Ok(PastShared::Given));
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "Invited · past messages shared");

    // Turned off by keys.
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    let text = screen(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "They can read only what is written from now on.");
    // The space went to the switch.
    assert_eq!(new_popup(&app).user.as_str(), ERIN);
    app.on_event(key(KeyCode::Right));
    assert!(new_popup(&app).share_past);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { share: false, .. }]
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invitation sent");
}

#[test]
fn the_switch_for_past_messages_takes_the_mouse() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    click_on(&mut app, &mut terminal, "Share past messages");
    assert!(!new_popup(&app).share_past);
    // What it means is part of it.
    click_on(&mut app, &mut terminal, "They can read only");
    assert!(new_popup(&app).share_past);
    click_on(&mut app, &mut terminal, "[x]");
    // The button sends what the switch says, wherever the cursor is.
    // (The title has the word too, further up.)
    let text = screen(&mut app, &mut terminal);
    let below = text.lines().skip_while(|line| !line.contains("[ ] Share"));
    let above = text.lines().count() - below.clone().count();
    let (column, row) = find(&below.collect::<Vec<_>>().join("\n"), " Invite ");
    app.on_event(click(column, row + above as u16));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { share: false, .. }]
    ));
    // Sent: not to be changed any more.
    click_on(&mut app, &mut terminal, "Share past messages");
    assert!(!new_popup(&app).share_past);
}

#[test]
fn where_nothing_can_be_shared_there_is_no_switch_and_a_line_says_what_they_can_read() {
    for (past, line) in [
        (
            PastMessages::Open,
            "They can read what was written before they came: this",
        ),
        (
            PastMessages::FromInvite,
            "This room shows them only what is written after the",
        ),
        (
            PastMessages::FromJoin,
            "This room shows them only what is written after they join.",
        ),
        (
            PastMessages::NoCrossSigning,
            "They can read only what is written from now on: sharing past",
        ),
        (
            PastMessages::Unverified,
            "They can read only what is written from now on: to share past",
        ),
        (
            PastMessages::Unknown,
            "What they can read of the past could not be found out. No",
        ),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        app.open_new(Stage::Invite);
        find(
            &screen(&mut app, &mut terminal),
            "Checking what they can read of the past…",
        );
        answer_past(&mut app, &mut commands, past);
        let text = screen(&mut app, &mut terminal);
        find(&text, line);
        assert!(!text.contains("Share past messages"), "{past:?}:\n{text}");
        type_text(&mut app, ERIN);
        // Nothing to go to, nothing to turn.
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert!(
            matches!(
                sent(&mut commands).as_slice(),
                [ManageCmd::Invite { user_id, share: false, .. }] if user_id == ERIN
            ),
            "{past:?}"
        );
    }
}

/// The number of the one question about the room's past among what was sent.
fn asked_past(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    let asked = sent(commands);
    match asked.as_slice() {
        [ManageCmd::PastMessages { request, room_id }] if room_id == ROOM => *request,
        _ => panic!("{asked:?}"),
    }
}

#[test]
fn nobody_is_invited_before_the_popup_has_said_what_they_can_read() {
    let (mut app, _terminal, mut commands) = connected();
    app.open_new(Stage::Invite);
    let older = asked_past(&mut commands);
    app.on_event(key(KeyCode::Esc));
    app.open_new(Stage::Invite);
    let request = asked_past(&mut commands);
    type_text(&mut app, ERIN);
    // However often: nobody is invited, and one question is enough.
    for _ in 0..3 {
        app.on_event(key(KeyCode::Enter));
        assert_eq!(new_popup(&app).error.as_deref(), Some(PAST_NOT_YET));
        assert!(sent(&mut commands).is_empty());
    }
    // The answer to a popup closed before is not this one's.
    let past = PastMessages::Open;
    answer(
        &mut app,
        ManageEvent::PastMessages {
            request: older,
            past,
        },
    );
    assert_eq!(new_popup(&app).past, None);
    let past = PastMessages::Shareable;
    answer(&mut app, ManageEvent::PastMessages { request, past });
    assert_eq!(new_popup(&app).past, Some(past));
    assert_eq!(new_popup(&app).error, None);
    // The invitation does not wait for what there is to say about the person: the worker
    // looks for itself.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [
            ManageCmd::CheckPerson { user_id, .. },
            ManageCmd::Invite { share: true, despite: None, .. }
        ] if user_id == ERIN
    ));
}

/// The popup's room stays the same, so it does not matter which of its questions is
/// answered; what it then says stays.
#[test]
fn a_question_about_the_past_that_was_lost_is_asked_again_and_either_answer_counts() {
    for late in [false, true] {
        let (mut app, _terminal, mut commands) = connected();
        app.open_new(Stage::Invite);
        let first = asked_past(&mut commands);
        type_text(&mut app, ERIN);
        match &mut app.modal {
            Some(Modal::New(popup)) => {
                popup.past_asked = Some(Instant::now().checked_sub(PAST_LOOK).unwrap());
            }
            other => panic!("the new popup is not open: {other:?}"),
        }
        app.on_event(key(KeyCode::Enter));
        let second = asked_past(&mut commands);
        assert!(second > first);
        // That one is on its way now.
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        let (one, other) = if late {
            (first, second)
        } else {
            (second, first)
        };
        for (request, past) in [
            (one, PastMessages::Shareable),
            (other, PastMessages::Unknown),
        ] {
            answer(&mut app, ManageEvent::PastMessages { request, past });
            assert_eq!(new_popup(&app).past, Some(PastMessages::Shareable));
        }
    }
}

#[test]
fn when_sharing_fails_the_popup_stays_to_invite_without_past_messages() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    sent(&mut commands);
    invited(&mut app, ERIN, Err(not_shared()));
    let popup = new_popup(&app);
    assert_eq!(popup.user.as_str(), ERIN);
    assert!(popup.busy.is_none());
    // Under the cursor is what helps.
    assert_eq!(popup.focus, NewPopup::SHARE);
    find(
        &screen(&mut app, &mut terminal),
        "Not invited. Past messages could not be shared: no luck.",
    );
    app.on_event(key(KeyCode::Char(' ')));
    assert_eq!(new_popup(&app).error, None);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { user_id, share: false, .. }] if user_id == ERIN
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "Invitation sent");
}

#[test]
fn an_invitation_closed_meanwhile_goes_on_and_its_answer_is_not_taken_for_the_next_one_s() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    let erins = new_popup(&app).request.unwrap();
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, "@fay:example.org");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    // Erin's: told, and Fay's is still awaited.
    invited_as(&mut app, erins, ERIN, Err(not_shared()));
    assert_eq!(
        toast(&app),
        format!("{ERIN}: Not invited. Past messages could not be shared: no luck.")
    );
    assert!(new_popup(&app).busy.is_some());
    assert_eq!(new_popup(&app).error, None);
    invited(
        &mut app,
        "@fay:example.org",
        Ok(PastShared::NoVerifiedDevice),
    );
    assert!(app.modal.is_none());
    assert_eq!(
        toast(&app),
        "Invited · no past messages: they have no verified device"
    );
}

fn another_identity() -> Doubt {
    Doubt::Changed(IdentityKey::for_test("another key"))
}

/// The worker's refusal to share before the user has heard of `doubt`.
fn doubtful(doubt: Doubt) -> InviteFailed {
    InviteFailed {
        text: format!("{} Not invited yet.", doubt.reason()),
        look: false,
        sharing: true,
        doubt: Some(doubt),
        to_be_read: true,
    }
}

/// The typing in the field pauses.
fn pause(app: &mut App) {
    let long_ago = Instant::now().checked_sub(Duration::from_secs(1));
    assert!(app.user_search_debounce.is_some());
    app.user_search_debounce = long_ago;
    app.tick_user_search();
}

/// What is on screen, once the user had a moment to read it.
fn read(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    let text = screen(app, terminal);
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.settle();
    }
    text
}

/// The user had a moment to see what is told in a window of its own.
fn seen(app: &mut App) {
    match &mut app.modal {
        Some(Modal::Toast(told)) => told.settle(),
        other => panic!("nothing is told: {other:?}"),
    }
}

/// The user pressed a key just now.
fn still_typing(app: &mut App) {
    app.verify.last_key = Some(Instant::now());
}

/// The user has not touched a key for a while.
fn hands_off(app: &mut App) {
    app.verify.last_key = Instant::now().checked_sub(crate::verify::TYPING_PAUSE);
}

/// The number of the last question about `person`, if there was one.
fn asked_about(commands: &mut UnboundedReceiver<MatrixCmd>, person: &str) -> Option<u64> {
    sent(commands)
        .iter()
        .rev()
        .find_map(|command| match command {
            ManageCmd::CheckPerson {
                request,
                room_id,
                user_id,
            } if room_id == ROOM && user_id == person => Some(*request),
            _ => None,
        })
}

fn checked(app: &mut App, request: u64, doubt: Option<Doubt>) {
    answer(app, ManageEvent::PersonChecked { request, doubt });
}

/// The invitation's popup with Erin in it, and `doubt` about her.
fn doubting_erin(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, doubt: Option<Doubt>) {
    inviting(app, commands, PastMessages::Shareable);
    type_text(app, ERIN);
    pause(app);
    let request = asked_about(commands, ERIN).expect("nobody asked about Erin");
    checked(app, request, doubt);
}

#[test]
fn a_changed_identity_turns_sharing_off_until_the_user_turns_it_on() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Identity changed: ask them. Most people reset it");
    find(&text, "They can read only what is written from now on.");
    // As it stands, she is invited without them.
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { user_id, share: false, despite: None, .. }] if user_id == ERIN
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invited · no past messages");

    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    let text = read(&mut app, &mut terminal);
    find(&text, "[x] Share past messages");
    // The reason stays in view while it is decided.
    find(&text, "Identity changed: ask them. Most people reset it");
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    let [
        ManageCmd::Invite {
            share: true,
            despite,
            ..
        },
    ] = asked.as_slice()
    else {
        panic!("{asked:?}");
    };
    assert_eq!(despite.as_ref(), Some(&another_identity()));
}

#[test]
fn a_person_who_could_not_be_checked_turns_sharing_off_without_a_word_of_a_change() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(Doubt::Unchecked));
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Identity not checked.");
    assert!(!text.contains("changed"), "{text}");
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite {
            share: true,
            despite: Some(Doubt::Unchecked),
            ..
        }]
    ));
}

/// Somebody never met, or met and the same: the worker has nothing to say.
#[test]
fn a_person_there_is_nothing_to_say_about_is_invited_as_ever() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, None);
    assert_eq!(new_popup(&app).error, None);
    find(&screen(&mut app, &mut terminal), "[x] Share past messages");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite {
            share: true,
            despite: None,
            ..
        }]
    ));
}

/// The SDK sends them nothing in any case, so there is nothing to turn on.
#[test]
fn someone_no_longer_verified_gets_no_switch_and_the_popup_says_what_helps() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(Doubt::NoLongerVerified));
    let text = read(&mut app, &mut terminal);
    assert!(!text.contains("Share past messages"), "{text}");
    find(
        &text,
        "No longer verified. Their identity or yours changed:",
    );
    find(&text, "in their User info");
    find(&text, "They can read only what is written from now on.");
    // No way to it by keys either.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite {
            share: false,
            despite: None,
            ..
        }]
    ));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invited · no past messages");
}

#[test]
fn what_is_said_of_one_person_does_not_hold_for_the_next() {
    let (mut app, _terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    assert!(!new_popup(&app).share_past);
    app.on_event(ctrl('u'));
    assert!(new_popup(&app).share_past);
    assert_eq!(new_popup(&app).error, None);
    type_text(&mut app, "@fay:example.org");
    pause(&mut app);
    let fay = asked_about(&mut commands, "@fay:example.org").unwrap();
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    // Fay's answer comes when she is no longer in the field.
    checked(&mut app, fay, Some(another_identity()));
    assert!(new_popup(&app).share_past);
    assert_eq!(new_popup(&app).error, None);
    pause(&mut app);
    let erin = asked_about(&mut commands, ERIN).unwrap();
    checked(&mut app, fay, Some(another_identity()));
    assert!(new_popup(&app).share_past);
    // Turned off by the user, it is off for whoever comes next, whatever is said between.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Char(' ')));
    checked(&mut app, erin, Some(another_identity()));
    app.on_event(key(KeyCode::Tab));
    app.on_event(ctrl('u'));
    assert!(!new_popup(&app).share_past);
}

#[test]
fn nobody_is_asked_about_before_the_field_names_them_or_where_nothing_is_shared() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, "erin");
    pause(&mut app);
    let asks = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        sent(commands)
            .iter()
            .any(|command| matches!(command, ManageCmd::CheckPerson { .. }))
    };
    assert!(!asks(&mut commands));
    // Only once for the same person.
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    pause(&mut app);
    assert!(asks(&mut commands));
    type_text(&mut app, " ");
    pause(&mut app);
    assert!(!asks(&mut commands));
    app.on_event(key(KeyCode::Esc));
    for past in [PastMessages::Open, PastMessages::FromJoin] {
        inviting(&mut app, &mut commands, past);
        type_text(&mut app, ERIN);
        pause(&mut app);
        assert!(!asks(&mut commands), "{past:?}");
        app.modal = None;
    }
}

/// Enter was faster than the answer, or things changed since: the worker found it.
#[test]
fn an_invitation_the_worker_stopped_for_a_doubt_waits_for_the_user_to_decide() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    invited(&mut app, ERIN, Err(doubtful(another_identity())));
    let popup = new_popup(&app);
    assert!(popup.busy.is_none());
    assert!(!popup.share_past);
    assert_eq!(popup.focus, NewPopup::SHARE);
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Not invited yet.");
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    let [
        ManageCmd::Invite {
            share: true,
            despite,
            ..
        },
    ] = asked.as_slice()
    else {
        panic!("{asked:?}");
    };
    assert_eq!(despite.as_ref(), Some(&another_identity()));
    // Changed once more meanwhile: off again, and what is agreed to is the new one.
    let newer = Doubt::Changed(IdentityKey::for_test("a third key"));
    invited(&mut app, ERIN, Err(doubtful(newer.clone())));
    assert!(!new_popup(&app).share_past);
    assert_eq!(new_popup(&app).doubt(), Some(&newer));
}

/// A note is gone after a moment, and this cannot be taken back.
#[test]
fn an_identity_that_changed_while_the_past_was_shared_is_told_until_it_was_read() {
    let said = "Invitation sent · past messages shared, but their identity changed";
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Ok(PastShared::Changed));
    let hers = format!("{ERIN} · Rats: {said}");
    let told = |app: &App| match &app.modal {
        Some(Modal::Toast(told)) => told.text.clone(),
        other => panic!("nothing is told: {other:?}"),
    };
    assert!(told(&app).starts_with(&hers), "{}", told(&app));
    find(&screen(&mut app, &mut terminal), "Invitation sent");
    // The key was meant for the window before it.
    for meant in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char(' ')] {
        app.on_event(key(meant));
        assert!(told(&app).starts_with(&hers), "{meant:?}");
    }
    // Or the click beside it.
    app.on_event(click(0, 0));
    assert!(told(&app).starts_with(&hers));
    seen(&mut app);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // Closed meanwhile, and somebody is typing: a note, and the window when they pause.
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Esc));
    invited(&mut app, ERIN, Ok(PastShared::Changed));
    let said = format!("{ERIN} · Rats: {said}");
    assert!(app.modal.is_none());
    assert!(toast(&app).starts_with(&said), "{}", toast(&app));
    // Another one's before that: neither is lost, and each has a window of its own.
    still_typing(&mut app);
    invited(&mut app, CAROL, Err(doubtful(Doubt::Unchecked)));
    let hers = format!("{CAROL} · Rats: Identity not checked.");
    assert!(toast(&app).starts_with(&hers), "{}", toast(&app));
    still_typing(&mut app);
    app.on_tick();
    assert!(app.modal.is_none());
    for one in [&said, &hers] {
        hands_off(&mut app);
        app.on_tick();
        assert!(told(&app).starts_with(one), "{}", told(&app));
        app.on_event(key(KeyCode::Esc));
        assert!(told(&app).starts_with(one), "{}", told(&app));
        seen(&mut app);
        app.on_event(key(KeyCode::Esc));
    }
    // Once.
    hands_off(&mut app);
    app.on_tick();
    assert!(app.modal.is_none());

    // A request to join, in the room's info: the same.
    let (mut app, _terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Ok(PastShared::Changed));
    assert_eq!(
        told(&app),
        format!(
            "{CAROL} · Rats: Join request accepted · past messages shared, but their identity changed meanwhile: ask them whether they reset it"
        )
    );
}

/// A note is over before that window is.
#[test]
fn what_has_to_be_read_waits_for_the_window_that_is_open_to_be_closed() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::F(4)));
    hands_off(&mut app);
    // Told twice, it is said once.
    for _ in 0..2 {
        invited(&mut app, ERIN, Ok(PastShared::Changed));
    }
    app.on_tick();
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    assert!(toast(&app).starts_with(&format!("{ERIN} · Rats: Invitation sent")));
    app.on_event(key(KeyCode::Esc));
    hands_off(&mut app);
    app.on_tick();
    let Some(Modal::Toast(told)) = &app.modal else {
        panic!("nothing is told: {:?}", app.modal)
    };
    assert_eq!(told.text.matches(ERIN).count(), 1, "{}", told.text);
}

/// Whoever pauses in the middle of a message goes on with it: the window comes once it is
/// sent, or when the user asks for it, and then the message stays.
#[test]
fn what_has_to_be_read_waits_until_the_message_is_sent_or_the_user_opens_it() {
    #[derive(Debug, PartialEq)]
    enum Way {
        Sent,
        Click,
        Keys,
    }
    for way in [Way::Sent, Way::Click, Way::Keys] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        inviting(&mut app, &mut commands, PastMessages::Shareable);
        type_text(&mut app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.focus = crate::app::Pane::Composer;
        type_text(&mut app, "shall we meet at ");
        hands_off(&mut app);
        invited(&mut app, ERIN, Ok(PastShared::Changed));
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(toast(&app).starts_with(ERIN), "{}", toast(&app));
        // The note is over, and the window still waits: it is announced.
        app.toast = None;
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        let text = screen(&mut app, &mut terminal);
        find(&text, "◆ read notice");
        type_text(&mut app, "eight?");
        assert_eq!(app.composer.text(), "shall we meet at eight?");
        match way {
            Way::Sent => {
                app.on_event(key(KeyCode::Enter));
                assert!(app.composer.is_empty());
                app.on_tick();
                assert!(app.modal.is_none(), "still typing");
                hands_off(&mut app);
                app.on_tick();
            }
            Way::Click => {
                let (col, row) = find(&text, "read notice");
                app.on_event(click(col + 1, row));
            }
            Way::Keys => {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char('p'),
                    KeyModifiers::CONTROL,
                )));
                type_text(&mut app, "waiting notice");
                app.on_event(key(KeyCode::Enter));
            }
        }
        let Some(Modal::Toast(told)) = &app.modal else {
            panic!("{way:?}: nothing is told: {:?}", app.modal)
        };
        assert!(told.text.starts_with(ERIN));
        seen(&mut app);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        // Once, and the message is still there.
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("read notice"), "{text}");
        if way != Way::Sent {
            assert_eq!(app.composer.text(), "shall we meet at eight?");
        }
    }
}

/// The worker could not find out: that is what is said, wherever it is said.
#[test]
fn an_invitation_that_may_have_gone_out_is_not_told_as_none() {
    let maybe = InviteFailed {
        text: "Identity changed: ask them. It is not known whether.".into(),
        ..doubtful(another_identity())
    };
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Err(maybe.clone()));
    let text = screen(&mut app, &mut terminal);
    find(&text, "It is not known whether.");
    assert!(!text.contains("nvited yet"), "{text}");
    // And with the window closed.
    app.modal = None;
    hands_off(&mut app);
    invited(&mut app, ERIN, Err(maybe));
    let Some(Modal::Toast(told)) = &app.modal else {
        panic!("nothing is told: {:?}", app.modal)
    };
    assert_eq!(
        told.text,
        format!("{ERIN} · Rats: Identity changed: ask them. It is not known whether.")
    );
}

/// The worker says that the member list knows, and the app by which key it is opened.
#[test]
fn an_invitation_that_may_have_gone_out_names_the_key_of_the_rooms_info() {
    for (keys, way) in [
        ("", "Open Room info (F4) and check the member list."),
        (
            "[keys]\nroom_info = \"f5\"",
            "Open Room info (F5) and check the member list.",
        ),
        (
            "[keys]\nroom_info = \"none\"",
            "Open Room info and check the member list.",
        ),
    ] {
        let (mut app, _terminal, _commands) = connected();
        let config = crate::config::Config::parse(keys).unwrap();
        app.keymap = crate::keymap::Keymap::from_config(&config).0;
        hands_off(&mut app);
        let maybe = InviteFailed {
            look: true,
            to_be_read: true,
            ..InviteFailed::for_test("It is not known whether.")
        };
        invited(&mut app, ERIN, Err(maybe));
        let Some(Modal::Toast(told)) = &app.modal else {
            panic!("nothing is told: {:?}", app.modal)
        };
        assert_eq!(
            told.text,
            format!("{ERIN} · Rats: It is not known whether. {way}")
        );
    }
}

#[test]
fn accepting_someone_whose_identity_changed_goes_on_as_an_invitation_with_sharing_off() {
    let (mut app, mut terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(doubtful(another_identity())));
    let popup = new_popup(&app);
    assert_eq!(popup.user.as_str(), CAROL);
    assert_eq!(popup.focus, NewPopup::SHARE);
    let text = read(&mut app, &mut terminal);
    find(&text, "[ ] Share past messages");
    find(&text, "Identity changed: ask them. Most people reset it");
    // It is still her request that is accepted.
    find(&text, "Accept a join request");
    find(&text, "Let this person into Rats?");
    find(&text, "Enter accept");
    find(&text, " Accept  ");
    assert!(!text.contains(" Invite "), "{text}");
    // Enter alone accepts her without the past.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::AcceptKnock { user_id, share: false, despite: None, .. } if user_id == CAROL
    )));
    let failed = InviteFailed::for_test("Could not accept that join request: no luck");
    invited(&mut app, CAROL, Err(failed));
    // Sharing after all, and by the button.
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    click_on(&mut app, &mut terminal, " Accept  ");
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::AcceptKnock { user_id, share: true, despite: Some(_), .. }
            if user_id == CAROL
    )));
    // No longer verified: no switch here either.
    let (mut app, mut terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(doubtful(Doubt::NoLongerVerified)));
    let text = read(&mut app, &mut terminal);
    assert!(!text.contains("Share past messages"), "{text}");
    find(
        &text,
        "No longer verified. Their identity or yours changed:",
    );
    app.on_event(key(KeyCode::Enter));
    let request = new_popup(&app).request.unwrap();
    accepted_as(&mut app, request, Ok(PastShared::No));
    assert!(app.modal.is_none());
    assert_eq!(
        toast(&app),
        format!("Accepted · no past messages · {CAROL}")
    );
    // Somebody else in the field did not ask for anything: that is an invitation.
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(doubtful(another_identity())));
    app.on_event(key(KeyCode::Tab));
    app.on_event(ctrl('u'));
    type_text(&mut app, ERIN);
    find(&read(&mut app, &mut terminal), "Invite to this room");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::Invite { user_id, .. } if user_id == ERIN
    )));
}

/// The window opens by itself, and can do so between two words: a space or a letter is
/// for what is being written, and closes nothing.
#[test]
fn a_window_that_opened_by_itself_is_not_closed_by_going_on_to_write() {
    let is_open = |app: &App| matches!(app.modal, Some(Modal::Toast(_)));
    let (mut app, mut terminal, mut commands) = connected();
    let tell = |app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>| {
        inviting(app, commands, PastMessages::Shareable);
        type_text(app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        hands_off(app);
        invited(app, ERIN, Err(doubtful(another_identity())));
        assert!(is_open(app));
    };
    tell(&mut app, &mut commands);
    type_text(&mut app, "the q");
    assert!(is_open(&app));
    seen(&mut app);
    type_text(&mut app, "the q");
    assert!(is_open(&app));
    assert!(app.composer.is_empty());
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    tell(&mut app, &mut commands);
    seen(&mut app);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    tell(&mut app, &mut commands);
    seen(&mut app);
    find(&screen(&mut app, &mut terminal), "Enter · Esc close");
    app.on_event(click(0, 0));
    assert!(app.modal.is_none());
    // One that the user opened closes with these too.
    for close in [' ', 'q'] {
        app.modal = Some(Modal::Toast(ToastPopup::new("a note")));
        app.on_event(key(KeyCode::Char(close)));
        assert!(app.modal.is_none(), "{close:?}");
    }
}

/// Something may have gone out: too much for a note, wherever the user is by now.
#[test]
fn a_failure_with_something_out_is_told_until_it_was_read() {
    let maybe = || InviteFailed {
        to_be_read: true,
        ..InviteFailed::for_test("It is not known whether the invitation went out.")
    };
    let (mut app, _terminal, mut commands) = connected();
    for failed in [maybe(), InviteFailed::for_test("Could not invite: no luck")] {
        inviting(&mut app, &mut commands, PastMessages::Shareable);
        type_text(&mut app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        hands_off(&mut app);
        app.toast = None;
        invited(&mut app, ERIN, Err(failed.clone()));
        if failed.to_be_read {
            let Some(Modal::Toast(told)) = &app.modal else {
                panic!("nothing is told: {:?}", app.modal)
            };
            assert_eq!(told.text, format!("{ERIN} · Rats: {}", failed.text));
            app.modal = None;
        } else {
            // A note says whom it is about too.
            assert!(app.modal.is_none());
            assert_eq!(toast(&app), format!("{ERIN}: {}", failed.text));
        }
    }
    // Any other failure to let someone in is said where they were let in.
    accepting_carol(&mut app, &mut commands);
    let failed = InviteFailed::for_test("Could not accept that join request: no luck");
    accepted(&mut app, Err(failed.clone()));
    assert_eq!(info(&app).error, Some(failed.text));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Info { .. }]
    ));
}

/// The room's info has a few lines for what went wrong, and none in a low window: what may
/// have gone out is told in its place, where all of it can be read.
#[test]
fn what_may_have_gone_out_to_someone_let_in_can_be_read_to_its_end_on_a_phone() {
    const WIDTH: u16 = 41;
    let out = "Their devices may already have the keys to past messages";
    let changed = "and their identity changed while these were sent: ask them whether they \
                   reset it.";
    for said in [
        format!(
            "It is not known whether {CAROL} was let in (the server could not be reached): \
             open Room info (F4) and check the member list. {out}, {changed}"
        ),
        format!("Could not accept that join request: not allowed. {out}."),
        format!("Could not accept that join request: not allowed. {out}, {changed}"),
    ] {
        let (mut app, _terminal, mut commands) = connected();
        accepting_carol(&mut app, &mut commands);
        let failed = InviteFailed {
            to_be_read: true,
            ..InviteFailed::for_test(&said)
        };
        accepted(&mut app, Err(failed));
        // Whom and what it is about comes first, as it is not beside it any more.
        let told = format!("{CAROL} · Rats: {said}");
        for height in [23, 9] {
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
            // Without the frame, and what is left free beside it and in it.
            let lines = crate::text::wrap(&told, usize::from(WIDTH) - 6);
            let mut shown = String::new();
            for _ in &lines {
                shown.push_str(&screen(&mut app, &mut terminal));
                app.on_event(key(KeyCode::Down));
            }
            for line in &lines {
                find(&shown, line.trim_end());
            }
            app.on_event(key(KeyCode::Home));
        }
        assert!(matches!(
            sent(&mut commands).as_slice(),
            [ManageCmd::StopInfo]
        ));
        seen(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        // Nothing of the wait is left when the room's info is opened again.
        app.on_event(key(KeyCode::F(4)));
        assert!(matches!(
            sent(&mut commands).as_slice(),
            [ManageCmd::Info { .. }]
        ));
        assert_eq!(info(&app).pending, None);
        assert_eq!(info(&app).busy, None);
        assert_eq!(info(&app).error, None);
        assert!(info(&app).details.is_none());
    }
}

/// One line, and no question: it holds for whoever is let in.
#[test]
fn above_the_join_requests_a_line_says_that_the_past_can_be_read() {
    for (reads, acceptable) in [(true, true), (false, true), (true, false)] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::F(4)));
        sent(&mut commands);
        answer(
            &mut app,
            ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(RoomDetails {
                    knock_requests: vec![crate::matrix::RoomKnockRequest {
                        user_id: CAROL.into(),
                        name: "Carol".into(),
                        reason: None,
                        acceptable,
                        declinable: true,
                        bannable: true,
                    }],
                    newcomers_read_past: reads,
                    ..details()
                })),
            },
        );
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.select(InfoRow::KnockRequest(0));
        }
        let text = read(&mut app, &mut terminal);
        let heading = find(&text, "Join requests (1)");
        assert_eq!(
            text.contains(ACCEPTED_READ_PAST),
            reads && acceptable,
            "{text}"
        );
        if reads && acceptable {
            assert_eq!(find(&text, ACCEPTED_READ_PAST).1, heading.1 + 1);
        }
    }
}

/// The answer can come at any moment, also as the user reaches for the switch or Enter.
#[test]
fn what_was_meant_for_the_switch_as_it_was_does_nothing_to_it_as_it_is() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    // Seen, but only just.
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert!(new_popup(&app).busy.is_none());
    click_on(&mut app, &mut terminal, "Share past messages");
    assert!(!new_popup(&app).share_past);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
    find(
        &read(&mut app, &mut terminal),
        "Identity changed: ask them.",
    );
    app.on_event(key(KeyCode::Char(' ')));
    assert!(new_popup(&app).share_past);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Invite { share: true, .. }]
    ));
}

/// Turned on, it says "despite": so the reason has to have been there to be read.
#[test]
fn sharing_is_not_turned_on_where_the_reason_against_it_is_not_on_screen() {
    let (mut app, mut terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, Some(another_identity()));
    let settle = |app: &mut App| match &mut app.modal {
        Some(Modal::New(popup)) => popup.settle(),
        other => panic!("the new popup is not open: {other:?}"),
    };
    settle(&mut app);
    app.on_event(key(KeyCode::Tab));
    // Not drawn yet.
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
    // Something else is said in its place: then the reason comes back first.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.error = Some("Could not invite: not allowed".into());
    }
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
    find(
        &screen(&mut app, &mut terminal),
        "Identity changed: ask them.",
    );
    app.on_event(key(KeyCode::Char(' ')));
    assert!(new_popup(&app).share_past);
    // Off again is always possible.
    if let Some(Modal::New(popup)) = &mut app.modal {
        popup.error = None;
    }
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(!new_popup(&app).share_past);
}

/// The popup says that it goes on when closed, and tells if it has to ask.
#[test]
fn an_invitation_that_stops_after_its_popup_was_closed_is_told_until_it_was_read() {
    let said = format!("{ERIN} · Rats: Identity changed: ask them.");
    let (mut app, mut terminal, mut commands) = connected();
    let closed = |app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>| {
        inviting(app, commands, PastMessages::Shareable);
        type_text(app, ERIN);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    };
    closed(&mut app, &mut commands);
    hands_off(&mut app);
    invited(&mut app, ERIN, Err(doubtful(another_identity())));
    assert!(matches!(&app.modal, Some(Modal::Toast(told)) if told.text.starts_with(&said)));
    find(&screen(&mut app, &mut terminal), "Not invited yet.");
    seen(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    // Another window is open: that one stays, and a note says who it is about.
    closed(&mut app, &mut commands);
    app.on_event(key(KeyCode::F(4)));
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    hands_off(&mut app);
    invited(&mut app, ERIN, Err(doubtful(another_identity())));
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    assert!(toast(&app).starts_with(&said), "{}", toast(&app));
}

/// The same person can be invited again while the first answer is still to come.
#[test]
fn an_answer_counts_for_the_invitation_it_belongs_to_also_with_the_same_person() {
    let (mut app, mut terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    let first = new_popup(&app).request.unwrap();
    app.on_event(key(KeyCode::Esc));
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    let second = new_popup(&app).request.unwrap();
    assert_ne!(first, second);
    invited_as(&mut app, first, ERIN, Err(doubtful(another_identity())));
    assert!(new_popup(&app).busy.is_some());
    assert_eq!(new_popup(&app).doubt(), None);
    invited_as(&mut app, second, ERIN, Err(doubtful(another_identity())));
    assert!(new_popup(&app).busy.is_none());
    read(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    let asked = sent(&mut commands);
    assert!(matches!(
        asked.last(),
        Some(ManageCmd::Invite { request, share: true, .. })
            if Some(*request) == new_popup(&app).request
    ));
    // Late, and answered already: it says nothing of the one on its way.
    invited_as(&mut app, second, ERIN, Err(doubtful(another_identity())));
    assert!(new_popup(&app).busy.is_some());
    assert!(new_popup(&app).share_past);
}

/// Between the popup and the invitation the room can stop showing its past.
#[test]
fn past_messages_asked_for_and_not_shared_are_not_passed_over() {
    let (mut app, _terminal, mut commands) = connected();
    inviting(&mut app, &mut commands, PastMessages::Shareable);
    type_text(&mut app, ERIN);
    app.on_event(key(KeyCode::Enter));
    invited(&mut app, ERIN, Ok(PastShared::No));
    assert_eq!(toast(&app), "Invited · past messages not shared");
}

/// The room info with Carol's request to join, accepted.
fn accepting_carol(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) {
    app.on_event(key(KeyCode::F(4)));
    sent(commands);
    answer(
        app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Ok(Box::new(RoomDetails {
                knock_requests: vec![crate::matrix::RoomKnockRequest {
                    user_id: CAROL.into(),
                    name: "Carol".into(),
                    reason: None,
                    acceptable: true,
                    declinable: true,
                    bannable: true,
                }],
                ..details()
            })),
        },
    );
    match &mut app.modal {
        Some(Modal::RoomInfo(info)) => info.select(InfoRow::KnockRequest(0)),
        other => panic!("room info is not open: {other:?}"),
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(commands).as_slice(),
        [ManageCmd::AcceptKnock { user_id, share: true, despite: None, .. }]
            if user_id == CAROL
    ));
}

#[test]
fn accepting_a_join_request_says_that_past_messages_were_shared() {
    for (shared, said) in [
        (PastShared::Given, "Accepted · past messages shared"),
        (PastShared::No, "Join request accepted"),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        accepting_carol(&mut app, &mut commands);
        accepted(&mut app, Ok(shared));
        assert!(info(&app).pending.is_none());
        // The next one can be accepted before the answer about this one is in.
        assert_eq!(toast(&app), format!("{said} · {CAROL}"));
        find(&screen(&mut app, &mut terminal), said);
    }
}

/// The next one can be accepted before the answer about the first is in.
#[test]
fn the_answer_about_one_join_request_is_not_taken_for_that_about_the_next() {
    let (mut app, _terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    let Some(Pending::Accept(first)) = info(&app).pending else {
        panic!("{:?}", info(&app).pending)
    };
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    accepting_carol(&mut app, &mut commands);
    let waiting = info(&app).pending;
    assert_ne!(waiting, Some(Pending::Accept(first)));
    for late in [
        Ok(PastShared::Given),
        Ok(PastShared::Changed),
        Err(not_shared()),
        Err(doubtful(another_identity())),
    ] {
        accepted_as(&mut app, first, late.clone());
        assert_eq!(info(&app).pending, waiting, "{late:?}");
        assert!(info(&app).busy.is_some(), "{late:?}");
        assert_eq!(info(&app).error, None, "{late:?}");
        assert_eq!(info(&app).notice, None, "{late:?}");
    }
    accepted(&mut app, Ok(PastShared::Given));
    assert_eq!(info(&app).pending, None);
}

/// Filled in again while it is open, the invitation asks about whom it names now.
#[test]
fn someone_put_into_an_open_invitation_is_asked_about_too() {
    let (mut app, _terminal, mut commands) = connected();
    doubting_erin(&mut app, &mut commands, None);
    app.open_new_with(Stage::Invite, |popup| popup.user.set(CAROL));
    assert!(asked_about(&mut commands, CAROL).is_some());
}

/// Room info has no switch to turn off: the invitation has one, and inviting someone who
/// asked to join accepts them.
#[test]
fn a_join_request_whose_past_cannot_be_shared_goes_on_as_an_invitation() {
    let (mut app, mut terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(&mut app, Err(not_shared()));
    let popup = new_popup(&app);
    assert_eq!(popup.stage, Stage::Invite);
    assert_eq!(popup.user.as_str(), CAROL);
    assert_eq!(popup.focus, NewPopup::SHARE);
    let text = screen(&mut app, &mut terminal);
    find(&text, "[x] Share past messages");
    find(&text, "Not invited. Past messages could not be shared");
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).iter().any(|command| matches!(
        command,
        ManageCmd::AcceptKnock { user_id, share: false, .. } if user_id == CAROL
    )));
    // Refused for any other reason, it is said where it was asked.
    let (mut app, _terminal, mut commands) = connected();
    accepting_carol(&mut app, &mut commands);
    accepted(
        &mut app,
        Err(InviteFailed {
            text: "Could not accept that join request: not allowed".into(),
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }),
    );
    assert_eq!(
        info(&app).error.as_deref(),
        Some("Could not accept that join request: not allowed")
    );
}
