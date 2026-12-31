//! Catching up, on what is unread and on the last messages: what is asked of the worker, what the
//! program is given, what the popup says at each end, and how all of it is stopped.

use super::*;
use crate::action::{Action, Pane};
use crate::app::collect::tests::{
    app, asked, catch_up_stage, catching_up, flat, key, screen, to_beta, unread, unread_of,
    with_command,
};
use crate::app::collect::thousands;
use crate::catchup::Outcome;
use crate::input::KeyCode;
use crate::matrix::{CollectEvent, LAST_EVENTS};
use crate::model::RoomKind;

#[test]
fn catching_up_is_not_offered_without_a_summary_command() {
    let (mut app, mut commands) = app();
    to_beta(&mut app);
    app.perform(Action::CatchUp);
    assert!(app.modal.is_none());
    assert!(asked(&mut commands).is_empty());
    assert!(app.toast.clone().unwrap().0.contains("summary_command"));

    app.collect
        .set_summary_setting("no-such-summary-program-anywhere", app.probes.as_ref());
    app.perform(Action::CatchUp);
    assert!(app.modal.is_none());
    assert!(app.toast.clone().unwrap().0.contains("was not found"));
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn nothing_is_collected_where_nothing_is_unread() {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    app.perform(Action::CatchUp);
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.clone().unwrap().0,
        "Nothing is unread in Alpha Plans"
    );
    assert!(asked(&mut commands).is_empty());
}

/// Types `text` into the composer and presses Enter.
fn run(app: &mut App, text: &str) {
    app.perform(Action::Focus(Pane::Composer));
    app.composer.set_text(text);
    app.perform(Action::Send);
}

/// The answer of the worker to `/catchup N`: `messages` of the last ones.
fn last_of(app: &mut App, request: u64, messages: usize, cut: bool, stopped: Option<Cut>) {
    app.on_matrix(crate::matrix::MatrixEvent::Collect(CollectEvent::Unread {
        request,
        result: Ok(UnreadText {
            text: "[2026-11-20 14:03] Ann: the secret plan\n".repeat(messages),
            messages,
            cut,
            known: false,
            stopped,
        }),
    }));
}

/// `/catchup 5` in the open room, where nothing is unread, through to its summary.
#[test]
fn catchup_with_a_number_summarises_the_last_messages_read_or_not() {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    // Nothing is unread in the open room: `/catchup` alone says so, as before.
    run(&mut app, "/catchup");
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.clone().unwrap().0,
        "Nothing is unread in Alpha Plans"
    );
    assert!(asked(&mut commands).is_empty());

    run(&mut app, "/catchup 5");
    assert!(app.composer.is_empty());
    assert_eq!(
        asked(&mut commands),
        ["Collect(Last(request 1, !a:example.org, 5 messages))"]
    );
    assert!(matches!(
        &app.modal,
        Some(Modal::Collect(Popup::CatchUp(CatchUpPopup {
            last: Some(5),
            stage: CatchUpStage::Collecting { request: 1, .. },
            ..
        })))
    ));
    let shown = flat(&screen(&mut app));
    assert!(
        shown.contains("Loading the last 5 messages… 0 messages looked at."),
        "{shown}"
    );
    assert!(shown.contains("Their text is then given"), "{shown}");

    // The answer goes to the command at once: no question, as they were asked for.
    last_of(&mut app, 1, 5, false, None);
    let request = app.take_summary_start().expect("started at once");
    assert_eq!(request.input.lines().count(), 5);
    assert!(matches!(
        catch_up_stage(&app),
        CatchUpStage::Summarising {
            messages: 5,
            of: Of::Last { asked: 5, .. },
            ..
        }
    ));
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary("Ann has a plan.".to_owned()),
    });
    let shown = flat(&screen(&mut app));
    assert!(
        shown.contains("Summary of the last 5 messages, by sh."),
        "{shown}"
    );
    assert!(shown.contains("Ann has a plan."), "{shown}");
    assert!(shown.contains("Only you see this"), "{shown}");
    // Nothing was sent to the room, and nothing marked as read.
    assert!(asked(&mut commands).is_empty());
}

/// The summary of the last messages says when it holds fewer than were asked for,
/// and why.
#[test]
fn fewer_last_messages_than_asked_for_are_summarised_and_it_says_why() {
    let done = |messages: usize, cut: bool, stopped: Option<Cut>| {
        let (mut app, mut commands) = app();
        with_command(&mut app);
        run(&mut app, "/catchup 50");
        assert_eq!(asked(&mut commands).len(), 1);
        last_of(&mut app, 1, messages, cut, stopped);
        let request = app.take_summary_start().expect("started");
        assert_eq!(request.input.lines().count(), messages);
        app.on_summary(catchup::Done {
            id: request.id,
            outcome: Outcome::Summary("Ann has a plan.".to_owned()),
        });
        flat(&screen(&mut app))
    };
    let shown = done(12, false, None);
    assert!(
        shown.contains("Summary of the last 12 messages (the room has no more), by sh."),
        "{shown}"
    );
    let shown = done(12, false, Some(Cut::LoadFailed));
    assert!(
        shown.contains("Summary of the last 12 messages (older ones could not be loaded)"),
        "{shown}"
    );
    // Loading stopped at its bound: nothing failed, and whether the room has more
    // is not known.
    let shown = done(12, false, Some(Cut::Limit));
    assert!(
        shown.contains(&format!(
            "Summary of the last 12 messages (catching up looks no further back than \
             the room's newest {} events), by sh.",
            thousands(LAST_EVENTS)
        )),
        "{shown}"
    );
    assert!(!shown.contains("could not be loaded"), "{shown}");
    assert!(!shown.contains("has more"), "{shown}");
    // More text than a summary takes: the newest of them, and it says so.
    let shown = done(40, true, None);
    assert!(
        shown.contains(
            "Summary of the newest 40 messages (the text of more is too long for one \
             summary), by sh."
        ),
        "{shown}"
    );
    assert!(!shown.contains("the room has no more"), "{shown}");
}

/// None of the last messages at all: nothing is started, and it says whether the
/// room has none, or loading failed or stopped at its bound before the room's
/// first message.
#[test]
fn no_last_messages_say_whether_the_room_has_none_or_loading_ended_first() {
    let nothing = |stopped: Option<Cut>| {
        let (mut app, mut commands) = app();
        with_command(&mut app);
        run(&mut app, "/catchup 50");
        assert_eq!(asked(&mut commands).len(), 1);
        last_of(&mut app, 1, 0, false, stopped);
        assert!(app.take_summary_start().is_none());
        let stage = catch_up_stage(&app).clone();
        let shown = flat(&screen(&mut app));
        // Enter closes the popup.
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        (stage, shown)
    };
    let (stage, shown) = nothing(None);
    assert!(stage == CatchUpStage::Nothing);
    assert!(
        shown.contains("No messages were found in this room."),
        "{shown}"
    );

    let (stage, shown) = nothing(Some(Cut::LoadFailed));
    assert!(stage == CatchUpStage::Failed("Could not load the messages.".to_owned()));
    assert!(shown.contains("Could not load the messages."), "{shown}");
    assert!(!shown.contains("No messages were found"), "{shown}");

    let (stage, shown) = nothing(Some(Cut::Limit));
    assert!(stage == CatchUpStage::NothingInNewest);
    assert!(
        shown.contains(&format!(
            "No messages were found in the newest {} events of this room; catching up \
             looks no further back.",
            thousands(LAST_EVENTS)
        )),
        "{shown}"
    );
    assert!(!shown.contains("in this room."), "{shown}");

    // What is unread is as before: nothing unread is nothing unread.
    for stopped in [Some(Cut::LoadFailed), Some(Cut::Limit)] {
        let (mut app, _commands) = catching_up();
        app.on_matrix(crate::matrix::MatrixEvent::Collect(CollectEvent::Unread {
            request: 1,
            result: Ok(UnreadText {
                text: String::new(),
                messages: 0,
                cut: false,
                known: true,
                stopped,
            }),
        }));
        assert!(*catch_up_stage(&app) == CatchUpStage::Nothing);
        assert!(flat(&screen(&mut app)).contains("Nothing is unread"));
    }
}

/// Anything after `/catchup` but a whole number from 1 to 300 is refused with one
/// line that says what it takes; the draft stays to be fixed, nothing is asked.
#[test]
fn catchup_refuses_anything_but_a_number_of_last_messages_from_1_to_300() {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    let usage =
        "/catchup takes nothing (what is unread) or a number of last messages from 1 to 300";
    for text in [
        "/catchup 0",
        "/catchup 301",
        "/catchup 99999999999999999999999",
        "/catchup word",
        "/catchup -3",
        "/catchup +5",
        "/catchup 1.5",
        "/catchup 5 more",
        "/catchup ５",
    ] {
        app.toast = None;
        run(&mut app, text);
        assert_eq!(app.toast.clone().unwrap().0, usage, "{text}");
        assert_eq!(app.composer.text(), text);
        assert!(app.modal.is_none(), "{text}");
    }
    assert!(asked(&mut commands).is_empty());
    // The ends of the range are taken, spaces around the number too.
    for (text, count) in [("/catchup 1", 1), ("/catchup  300 ", 300)] {
        app.modal = None;
        run(&mut app, text);
        let sent = asked(&mut commands);
        assert_eq!(sent.len(), 1, "{text}");
        assert!(
            sent[0].ends_with(&format!(", {count} messages))")),
            "{sent:?}"
        );
        // One message is "it".
        let shown = flat(&screen(&mut app));
        let (what, its) = match count {
            1 => ("the last message", "Its text"),
            _ => ("the last 300 messages", "Their text"),
        };
        assert!(shown.contains(&format!("Loading {what}…")), "{shown}");
        assert!(shown.contains(its), "{shown}");
    }
}

#[test]
fn catchup_with_a_number_needs_a_summary_command_and_a_room_too() {
    let (mut app, mut commands) = app();
    run(&mut app, "/catchup 5");
    assert!(app.modal.is_none());
    assert!(app.toast.clone().unwrap().0.contains("summary_command"));
    assert!(asked(&mut commands).is_empty());

    with_command(&mut app);
    app.rooms[0].kind = RoomKind::Invite;
    app.toast = None;
    run(&mut app, "/catchup 5");
    assert!(app.modal.is_none());
    assert!(app.toast.is_some());
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn the_unread_text_goes_to_the_command_and_the_summary_is_shown_to_the_user_only() {
    let (mut app, mut commands) = catching_up();
    assert!(matches!(
        catch_up_stage(&app),
        CatchUpStage::Collecting { .. }
    ));
    // Nothing is started before the text is there.
    assert!(app.take_summary_start().is_none());
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("Catch up on Beta"), "{shown}");
    assert!(shown.contains("sh"), "{shown}");

    unread(&mut app, 1, 2, true);
    let request = app
        .take_summary_start()
        .expect("the command is to be started");
    assert_eq!(request.input.lines().count(), 2);
    assert!(app.take_summary_start().is_none(), "once");
    assert!(flat(&screen(&mut app)).contains("2 messages"));

    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary("Ann has a plan.\nBob agrees.".to_owned()),
    });
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("Ann has a plan."), "{shown}");
    assert!(shown.contains("Bob agrees."), "{shown}");
    assert!(
        shown.contains("newest 2 unread messages (there are more)"),
        "{shown}"
    );
    assert!(shown.contains("Only you see this"), "{shown}");
    // Nothing was sent to the room, or anywhere.
    assert!(asked(&mut commands).is_empty());

    app.on_event(key(KeyCode::Char('c')));
    assert_eq!(
        app.pending_copy.as_deref().map(String::as_str),
        Some("Ann has a plan.\nBob agrees.")
    );
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn where_reading_stopped_is_not_found_nothing_is_started_until_the_user_says_so() {
    let (mut app, mut commands) = catching_up();
    unread_of(&mut app, 1, 3, false, false);
    assert!(matches!(
        catch_up_stage(&app),
        CatchUpStage::Asking { messages: 3, .. }
    ));
    // The text has gone nowhere.
    assert!(app.take_summary_start().is_none());
    let shown = flat(&screen(&mut app));
    assert!(shown.contains("was not found"), "{shown}");
    assert!(
        shown.contains("Summarise the newest 3 messages instead?"),
        "{shown}"
    );
    assert!(shown.contains("Enter summarise"), "{shown}");

    // Esc: it never does.
    let (mut left, _other) = catching_up();
    unread_of(&mut left, 1, 3, false, false);
    left.on_event(key(KeyCode::Esc));
    assert!(left.modal.is_none());
    assert!(left.take_summary_start().is_none());

    // Enter: the newest go to the command, and the result says what they were.
    app.on_event(key(KeyCode::Enter));
    let request = app.take_summary_start().expect("started now");
    assert_eq!(request.input.lines().count(), 3);
    // A second Enter starts nothing more.
    app.on_event(key(KeyCode::Enter));
    assert!(app.take_summary_start().is_none());
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary("Ann has a plan.".to_owned()),
    });
    let shown = flat(&screen(&mut app));
    assert!(
        shown.contains("Summary of the newest 3 messages, read or not"),
        "{shown}"
    );
    assert!(!shown.contains("unread messages"), "{shown}");
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn the_worker_is_told_how_many_of_the_newest_to_take_if_need_be() {
    // The room counts 3 as unread.
    let (mut app, mut commands) = app();
    with_command(&mut app);
    to_beta(&mut app);
    app.perform(Action::CatchUp);
    let sent = commands.try_recv().unwrap();
    assert!(
        matches!(
            sent,
            MatrixCmd::Collect(CollectCmd::Unread { newest: 3, .. })
        ),
        "{}",
        sent.describe()
    );
    // Unread without a count (marked so by hand): a handful.
    app.modal = None;
    let other = app.cursor_room().unwrap();
    app.rooms[other].unread = 0;
    app.rooms[other].marked_unread = true;
    app.perform(Action::CatchUp);
    let sent = commands.try_recv().unwrap();
    assert!(
        matches!(
            sent,
            MatrixCmd::Collect(CollectCmd::Unread { newest: 50, .. })
        ),
        "{}",
        sent.describe()
    );
    // More than a summary takes: no more than that.
    app.modal = None;
    app.rooms[other].unread = 5000;
    app.perform(Action::CatchUp);
    let sent = commands.try_recv().unwrap();
    assert!(
        matches!(
            sent,
            MatrixCmd::Collect(CollectCmd::Unread { newest: 300, .. })
        ),
        "{}",
        sent.describe()
    );
}

#[test]
fn a_summary_of_all_that_is_unread_says_so() {
    let (mut app, _commands) = catching_up();
    unread(&mut app, 1, 2, false);
    let request = app.take_summary_start().unwrap();
    // The collection was request 1; the command is counted when it starts.
    assert_eq!(request.id, 2);
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary("Ann has a plan.".to_owned()),
    });
    let shown = flat(&screen(&mut app));
    assert!(
        shown.contains("Summary of 2 unread messages, by sh."),
        "{shown}"
    );
}

#[test]
fn closing_the_popup_stops_the_command_and_its_answer_is_dropped() {
    let (mut app, mut commands) = catching_up();
    unread(&mut app, 1, 1, false);
    let mut request = app.take_summary_start().unwrap();
    assert!(request.stop.try_recv().is_err(), "still wanted");
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    // Its end of the channel is closed: the task kills the command.
    assert_eq!(
        request.stop.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    );
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary("late".to_owned()),
    });
    assert!(app.modal.is_none());
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn a_command_whose_popup_made_way_is_stopped_too() {
    let (mut app, _commands) = catching_up();
    unread(&mut app, 1, 1, false);
    let mut request = app.take_summary_start().unwrap();
    // Another popup takes the place.
    app.modal = None;
    app.perform(Action::OpenSettings);
    assert!(app.take_summary_start().is_none());
    assert_eq!(
        request.stop.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    );
}

#[test]
fn giving_up_while_the_messages_load_cancels_the_collection() {
    let (mut app, mut commands) = catching_up();
    app.on_event(key(KeyCode::Esc));
    assert_eq!(asked(&mut commands), ["Collect(Cancel)"]);
    unread(&mut app, 1, 1, false);
    assert!(app.take_summary_start().is_none());
}

#[test]
fn nothing_unread_a_failed_load_and_a_failed_command_say_so() {
    let (mut app, _commands) = catching_up();
    unread(&mut app, 1, 0, false);
    assert!(*catch_up_stage(&app) == CatchUpStage::Nothing);
    assert!(app.take_summary_start().is_none());
    assert!(flat(&screen(&mut app)).contains("Nothing is unread"));

    let (mut app, _commands) = catching_up();
    app.on_matrix(crate::matrix::MatrixEvent::Collect(CollectEvent::Unread {
        request: 1,
        result: Err("the account is not in this room".into()),
    }));
    assert!(flat(&screen(&mut app)).contains("not in this room"));
    assert!(app.take_summary_start().is_none());

    let (mut app, _commands) = catching_up();
    unread(&mut app, 1, 1, false);
    let request = app.take_summary_start().unwrap();
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Failed(catchup::Failure::TimedOut),
    });
    assert!(flat(&screen(&mut app)).contains("took too long"));
}

#[test]
fn a_long_summary_scrolls() {
    let (mut app, _commands) = catching_up();
    unread(&mut app, 1, 1, false);
    let request = app.take_summary_start().unwrap();
    let summary: Vec<String> = (1..=60).map(|n| format!("point {n}")).collect();
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary(summary.join("\n")),
    });
    let shown = screen(&mut app);
    assert!(
        shown.contains("point 1") && !shown.contains("point 60"),
        "{shown}"
    );
    app.on_event(key(KeyCode::End));
    let shown = screen(&mut app);
    assert!(
        shown.contains("point 60") && !shown.contains("point 1 "),
        "{shown}"
    );
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::PageDown));
    assert!(!screen(&mut app).contains("point 1 "));
}

#[test]
fn the_open_room_is_caught_up_on_from_its_new_line() {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    // As after opening an unread room: the line stands above this message.
    app.set_unread_line_for_test("$first-unread:example.org");
    app.perform(Action::CatchUp);
    assert_eq!(
        asked(&mut commands),
        ["Collect(Unread(request 1, !a:example.org, from: true))"]
    );
}

#[test]
fn the_setting_is_kept_and_says_what_it_found() {
    let (mut app, _commands) = app();
    assert_eq!(app.summary_setting_text(), "not set");
    app.set_summary_command("  /bin/sh -c cat ");
    assert_eq!(app.collect.summary_setting(), "/bin/sh -c cat");
    assert_eq!(app.summary_setting_text(), "/bin/sh -c cat");
    assert!(app.toast.clone().unwrap().0.contains("to sh"));
    assert!(app.toast.clone().unwrap().0.contains("(/catchup N)"));
    app.set_summary_command("no-such-summary-program-anywhere");
    assert!(app.summary_setting_text().ends_with("(not found)"));
    app.set_summary_command("");
    assert_eq!(app.summary_setting_text(), "not set");
    assert!(app.toast.clone().unwrap().0.contains("off"));
}
