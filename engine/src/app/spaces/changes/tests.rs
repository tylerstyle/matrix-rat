//! The answers to a change: "suggested" is shown once the server has it, an older answer does not
//! undo a newer one, and one that comes when the window is gone is only a toast.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::spaces::tests::{
    RATS, SPACE, answer, connected, described, info, key, last_request, screen, select, sent,
    type_text, with_space_info,
};
use crate::input::KeyCode;
use crate::manage::InfoRow;
use crate::matrix::ManageEvent;

#[test]
fn suggested_is_shown_once_the_server_has_it() {
    let (mut app, mut terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Child(0));
    let shown = |app: &mut App, terminal: &mut Terminal<TestBackend>, on: bool| {
        assert_eq!(info(app).children()[0].suggested, on);
        let screen = screen(app, terminal);
        let row = screen.lines().find(|line| line.contains("› Rats"));
        assert_eq!(row.unwrap().contains("suggested"), on, "{screen}");
    };
    let edited = |app: &App, on, result: Result<(), &str>| ManageEvent::SpaceEdited {
        request: last_request(app),
        space_id: SPACE.into(),
        child_id: RATS.into(),
        edit: SpaceEdit::Suggest(on),
        result: result.map_err(str::to_owned),
    };
    // Offline nothing is sent, so nothing changes.
    app.session_restarting = true;
    app.on_event(key(KeyCode::Char(' ')));
    assert!(sent(&mut commands).is_empty());
    let toast = app.toast.take().unwrap().0;
    assert!(toast.starts_with("Not connected"), "{toast}");
    shown(&mut app, &mut terminal, false);
    app.session_restarting = false;

    for on in [true, false] {
        // Asked for, and not taken: it stays as it was.
        app.on_event(key(KeyCode::Char(' ')));
        let asked = described(&mut commands);
        assert!(asked[0].ends_with(&format!("Suggest({on}))")), "{asked:?}");
        assert_eq!(info(&app).busy, Some("Saving…"));
        shown(&mut app, &mut terminal, !on);
        let no = edited(&app, on, Err("Could not suggest the room"));
        answer(&mut app, no);
        let error = info(&app).error.as_deref();
        assert_eq!(error, Some("Could not suggest the room"));
        shown(&mut app, &mut terminal, !on);
        sent(&mut commands);
        // Taken.
        app.on_event(key(KeyCode::Char(' ')));
        shown(&mut app, &mut terminal, !on);
        let yes = edited(&app, on, Ok(()));
        answer(&mut app, yes);
        assert!(info(&app).error.is_none());
        shown(&mut app, &mut terminal, on);
        sent(&mut commands);
    }
}

/// Suggested, the window closed and opened again, and no longer suggested there: the
/// answer to the first comes last.
#[test]
fn an_older_answer_does_not_turn_suggested_back() {
    for taken in [true, false] {
        let (mut app, _terminal, mut commands) = connected();
        let edited = |request, on, result: Result<(), &str>| ManageEvent::SpaceEdited {
            request,
            space_id: SPACE.into(),
            child_id: RATS.into(),
            edit: SpaceEdit::Suggest(on),
            result: result.map_err(str::to_owned),
        };
        with_space_info(&mut app, &mut commands, true);
        select(&mut app, InfoRow::Child(0));
        app.on_event(key(KeyCode::Char(' ')));
        let first = last_request(&app);
        sent(&mut commands);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        with_space_info(&mut app, &mut commands, true);
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            let space = info.details.as_mut().unwrap().space.as_mut();
            space.unwrap().children[0].suggested = true;
        }
        select(&mut app, InfoRow::Child(0));
        app.on_event(key(KeyCode::Char(' ')));
        let asked = described(&mut commands);
        assert!(asked[0].ends_with("Suggest(false))"), "{asked:?}");
        let second = last_request(&app);
        assert_ne!(first, second);
        if taken {
            answer(&mut app, edited(second, false, Ok(())));
            assert!(!info(&app).children()[0].suggested);
        } else {
            answer(&mut app, edited(second, false, Err("Could not do it")));
        }
        answer(&mut app, edited(first, true, Ok(())));
        assert_eq!(info(&app).children()[0].suggested, !taken);
    }
}

#[test]
fn late_answers_touch_only_who_asked() {
    let (mut app, _terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Child(0));
    app.on_event(key(KeyCode::Char(' ')));
    let request = last_request(&app);
    assert_eq!(
        described(&mut commands),
        [format!(
            "EditSpace(request {request}, {SPACE}, {RATS}, Suggest(true))"
        )]
    );
    // A space typed into the member filter is part of the filter, even while
    // nobody matches and the selection stays on a room of the space.
    type_text(&mut app, "q z");
    assert_eq!(info(&app).filter.as_str(), "q z");
    assert_eq!(info(&app).current(), Some(InfoRow::Child(0)));
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));
    assert!(info(&app).filter.is_empty());
    // An answer to some other request is not this view's.
    let other = |request| ManageEvent::SpaceEdited {
        request,
        space_id: SPACE.into(),
        child_id: RATS.into(),
        edit: SpaceEdit::Suggest(true),
        result: Ok(()),
    };
    answer(&mut app, other(request + 7));
    assert_eq!(info(&app).busy, Some("Saving…"));
    answer(&mut app, other(request));
    assert!(info(&app).busy.is_none());
    assert_eq!(
        info(&app).notice.as_deref(),
        Some("Rats is suggested in Work")
    );
    // Once the view is gone, a late answer only shows as a toast.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    answer(
        &mut app,
        ManageEvent::SpaceEdited {
            request,
            space_id: SPACE.into(),
            child_id: RATS.into(),
            edit: SpaceEdit::Remove,
            result: Err("Could not remove the room from the space: not allowed".into()),
        },
    );
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Could not remove the room from the space: not allowed")
    );
}
