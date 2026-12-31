//! User info of somebody who could not be looked up: it says why, and says it again once what was
//! said of a press is no news any more.

use super::*;

const WHY: &str = "Could not load the profile";

fn answer(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, profile: Option<&str>) {
    let asked = drain_cmds(commands).into_iter().rev();
    let request = asked
        .filter_map(|command| match command {
            MatrixCmd::FetchUserProfile { request, .. } => Some(request),
            _ => None,
        })
        .next()
        .expect("nobody was looked up");
    let result = profile.map(|name| UserProfile {
        user_id: BOB.into(),
        display_name: Some(name.into()),
        ..UserProfile::default()
    });
    app.on_matrix(MatrixEvent::UserProfile {
        request,
        result: result.map(Box::new).ok_or_else(|| WHY.to_owned()),
    });
}

/// User info of Bob, who could not be looked up.
fn unknown() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = connected();
    app.open_user_info(BOB.into(), Some(ROOM.into()), Some("Bob".into()));
    answer(&mut app, &mut commands, None);
    (app, terminal, commands)
}

fn press(app: &mut App, action: UserAction) {
    let row = UserInfoRow::Action(action);
    let ctx = app.user_info_ctx(BOB);
    let Some(Modal::UserInfo(popup)) = &mut app.modal else {
        panic!("user info is not open");
    };
    let at = popup.rows(&ctx).iter().position(|it| *it == row);
    popup.select(at.expect("it has that row"), &ctx);
    app.activate_user_info_row(row);
}

#[test]
fn what_went_wrong_goes_with_the_next_press_and_why_there_is_no_profile_does_not() {
    let (mut app, mut terminal, mut commands) = unknown();
    find(&screen(&mut app, &mut terminal), WHY);

    // The connection goes, and is back: they cannot be looked up this time either.
    app.on_matrix(MatrixEvent::SessionRestarting);
    press(&mut app, UserAction::DirectChat);
    let text = screen(&mut app, &mut terminal);
    find(&text, NOT_CONNECTED);
    assert!(!text.contains(WHY), "{text}");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    answer(&mut app, &mut commands, None);

    // Something else goes wrong, and the next press goes well.
    let Some(Modal::UserInfo(popup)) = &mut app.modal else {
        unreachable!()
    };
    popup.error = Some("That is not allowed".into());
    press(&mut app, UserAction::IgnoreToggle);
    assert!(app.window_asks().is_some());
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.window_asks(), None);
    let text = screen(&mut app, &mut terminal);
    find(&text, WHY);
    assert!(!text.contains("not allowed"), "{text}");
}

#[test]
fn what_was_done_is_told_though_they_could_not_be_looked_up() {
    let (mut app, mut terminal, _commands) = unknown();
    app.on_event(key(KeyCode::Char('c')));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Copied Matrix ID");
    assert!(!text.contains(WHY), "{text}");

    press(&mut app, UserAction::Verify);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Verification requested…");
    assert!(!text.contains(WHY), "{text}");
}

/// What is known of them stays when they are looked up again and that fails. Then the window is not
/// without a profile, and a press leaves nothing of it.
#[test]
fn a_press_leaves_nothing_of_a_second_look_that_failed() {
    let (mut app, mut terminal, mut commands) = connected();
    app.open_user_info(BOB.into(), Some(ROOM.into()), None);
    answer(&mut app, &mut commands, Some("Robert"));
    app.ask_user_info_again(BOB.into(), Some(ROOM.into()));
    answer(&mut app, &mut commands, None);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Robert");
    find(&text, WHY);

    press(&mut app, UserAction::IgnoreToggle);
    app.on_event(key(KeyCode::Esc));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Robert");
    assert!(!text.contains(WHY), "{text}");
}
