use std::time::Duration;

use crate::action::{Action, Pane};
use crate::app::attach::Scope;
use crate::app::drafts::IDLE;
use crate::app::drafts::tests::{
    all_taken, connected, forgotten, key, listed, queued, refused, saves, stored, taken, type_text,
};
use crate::app::{App, ComposeMode};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::model::{ItemRef, Message};
use crate::time::Instant;
use crate::time::given::GivenClock;

#[test]
fn a_room_that_leaves_the_list_takes_its_drafts_along() {
    let (mut app, mut commands) = connected();
    // A draft in a thread of the first room, one in the room, and a second thread
    // whose draft is only known from the store.
    app.open_thread(0);
    type_text(&mut app, "thread words");
    app.close_thread();
    type_text(&mut app, "room words");
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".to_owned(),
        thread: Some("$e2".to_owned()),
        text: "other thread".to_owned(),
    });
    app.perform(Action::OpenRoom(1));
    assert_eq!(app.rooms[0].draft, "room words");
    assert_eq!(forgotten(&mut commands), Vec::<String>::new());

    // The room is left (here or elsewhere): the list comes without it.
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!b")]));
    assert_eq!(forgotten(&mut commands), ["!a[$e0,$e2]"]);
    assert!(app.drafts.stored.keys().all(|(room, _)| room != "!a"));

    // Rejoined later, it starts empty, and what the store says then counts.
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a"), listed("!b")]));
    assert_eq!(app.rooms[0].draft, "");
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "");
    app.on_matrix(stored("!a", "fresh"));
    assert_eq!(app.composer.text(), "fresh");
    // Nothing is asked to be forgotten for rooms that stay.
    assert_eq!(forgotten(&mut commands), Vec::<String>::new());
}

#[test]
fn the_open_room_leaving_the_list_takes_its_drafts_along_too() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!b")]));
    assert_eq!(forgotten(&mut commands), ["!a[]"]);
    assert!(app.drafts.stored.is_empty());
    assert_eq!(app.room().map(|room| room.id.as_str()), Some("!b"));
    assert_eq!(app.composer.text(), "");
    // The room that is open now is not written to on account of the other.
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn leaving_a_room_saves_its_draft_if_it_changed() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=abc"]);

    // Unchanged: nothing to save, in either room.
    app.perform(Action::OpenRoom(0));
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // Emptied: the stored draft is removed.
    app.perform(Action::OpenRoom(0));
    for _ in 0..3 {
        app.on_event(key(KeyCode::Backspace));
    }
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a="]);
}

#[test]
fn a_pause_in_typing_saves_the_draft_once() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    // Still typing, as far as the timer knows.
    app.save_idle_draft(Duration::from_secs(3600));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    app.save_idle_draft(Duration::ZERO);
    app.on_tick();
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    taken(&mut app, "!a");
    type_text(&mut app, "d");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abcd"]);
}

/// A pause of a second and a half in typing is enough for the tick to store
/// the draft, so that a crash, a kill or a closed tab loses little. Before, it took
/// three seconds.
#[test]
fn a_second_without_typing_stores_the_draft() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.on_tick();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    clock.pass(Duration::from_millis(1500));
    app.on_tick();
    assert_eq!(saves(&mut commands), ["!a=abc"]);
}

/// A draft the store refused is written again after a pause, though the UI
/// thought it stored, also when its conversation is not the open one; the user is
/// told, not more than once a minute. Before, the failure was only logged, and the
/// draft was not written again until it changed.
#[test]
fn a_draft_the_store_refused_is_written_again_after_a_pause() {
    let refused = |app: &mut App, room_id: &str| {
        let save = app.hand_over_for_test(room_id, None);
        app.on_matrix(MatrixEvent::DraftNotSaved {
            room_id: room_id.to_owned(),
            thread: None,
            save,
        });
    };
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    refused(&mut app, "!a");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _)| text.starts_with("Could not store a draft"))
    );
    // Not before the pause, then once.
    app.save_idle_draft(Duration::from_secs(3600));
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());

    // Its room was left meanwhile: written from where its text waits, and the user
    // is not told again so soon.
    app.perform(Action::OpenRoom(1));
    let _ = saves(&mut commands);
    app.toast = None;
    refused(&mut app, "!a");
    assert!(app.toast.is_none());
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);

    // A room that is gone is let go.
    refused(&mut app, "!gone");
    app.save_idle_draft(Duration::ZERO);
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

/// A room that was replaced leaves the list as soon as another one is opened, and the store may
/// refuse its draft after that. Nobody else has the text then: it is written again after a pause,
/// a question before a logout or before leaving counts it, and it is there when the user goes back.
#[test]
fn a_draft_that_is_refused_once_its_room_was_replaced_is_not_lost() {
    use crate::replaced::Lineage;
    let list = || {
        let (mut old, mut new) = (listed("!a"), listed("!new"));
        old.lineage = Lineage {
            tombstoned: true,
            successor: Some("!new".to_owned()),
            ..Lineage::default()
        };
        new.lineage = Lineage {
            predecessor: Some("!a".to_owned()),
            ..Lineage::default()
        };
        MatrixEvent::Rooms(vec![old, new, listed("!b")])
    };
    let opens = |app: &mut App, id: &str| {
        let at = app.rooms.iter().position(|room| room.id == id);
        app.perform(Action::OpenRoom(at.expect("it is listed")));
    };
    for thread in [None, Some("$e0")] {
        let (mut app, mut commands) = connected();
        if thread.is_some() {
            app.open_thread(0);
        }
        type_text(&mut app, "abc");
        app.on_matrix(list());
        opens(&mut app, "!b");
        app.on_tick();
        assert!(app.is_left_out("!a"));
        let saved = match thread {
            None => "!a=abc",
            Some(_) => "!a in $e0=abc",
        };
        assert_eq!(saves(&mut commands), [saved]);
        let save = app.hand_over_for_test("!a", thread);
        app.on_matrix(MatrixEvent::DraftNotSaved {
            room_id: "!a".to_owned(),
            thread: thread.map(str::to_owned),
            save,
        });
        let scope: Scope = ("!a".to_owned(), thread.map(str::to_owned));
        assert!(app.drafts_here(None).contains(&(scope, true)), "{saved}");
        app.save_idle_draft(Duration::ZERO);
        assert_eq!(saves(&mut commands), [saved]);

        opens(&mut app, "!new");
        app.perform(Action::GoToOldRoom);
        if thread.is_some() {
            app.rooms[app.active].messages = vec![Message {
                item: Some(ItemRef::Event("$e0".to_owned())),
                ..Message::default()
            }];
            app.open_thread(0);
        }
        assert_eq!(app.composer.text(), "abc", "{saved}");
        opens(&mut app, "!b");
        assert_eq!(saves(&mut commands), Vec::<String>::new(), "{saved}");
    }
}

/// The browser's page loads again by itself only where its new start finds all that is
/// written: what was typed since the last save, a draft the store refused (also one of a
/// room left meanwhile) or has not answered yet, what an edit changed and the path of an
/// `/upload` hold it back.
#[test]
fn what_is_written_counts_as_stored_only_once_the_store_has_all_of_it() {
    let (mut app, mut commands) = connected();
    assert!(app.drafts_stored(), "nothing written");
    type_text(&mut app, "abc");
    assert!(!app.drafts_stored(), "typed, not saved yet");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "on its way to the store");
    all_taken(&mut app, &mut commands);
    assert!(app.drafts_stored());
    refused(&mut app, "!a");
    assert!(!app.drafts_stored(), "refused");
    app.save_idle_draft(Duration::ZERO);
    all_taken(&mut app, &mut commands);
    assert!(app.drafts_stored(), "written again");

    app.perform(Action::OpenRoom(1));
    assert!(app.drafts_stored());
    refused(&mut app, "!a");
    assert!(!app.drafts_stored(), "refused for the room left");
    app.save_idle_draft(Duration::ZERO);
    assert!(
        !app.drafts_stored(),
        "on its way, of a room that is not open"
    );
    all_taken(&mut app, &mut commands);
    assert!(app.drafts_stored());

    let (mut app, _commands) = connected();
    app.perform(Action::EditLast);
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    type_text(&mut app, " and more");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "an edit is no draft");

    let (mut app, _commands) = connected();
    type_text(&mut app, "/upload photo");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "neither is an upload's path");
}

/// Nor does the page load again by itself while a draft is only kept for the next worker,
/// also one of a room that was left, or one that was deleted since the connection stopped.
#[test]
fn a_draft_kept_until_there_is_a_connection_does_not_count_as_stored() {
    let (mut app, mut commands) = connected();
    app.user_id = Some("@me:x".to_owned());
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert!(app.drafts_stored(), "nothing written");
    type_text(&mut app, "abc");
    app.perform(Action::OpenRoom(1));
    assert_eq!(app.composer.text(), "");
    assert!(!app.drafts_stored(), "written in the room left");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:x".to_owned(),
    });
    assert!(!app.drafts_stored(), "it is on its way to the store");
    all_taken(&mut app, &mut commands);
    assert!(app.drafts_stored(), "the store has it now");

    // Stored long before the connection stopped, and deleted after that.
    let (mut app, _commands) = connected();
    app.user_id = Some("@me:x".to_owned());
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.age_sent_draft_for_test("!a", Duration::from_secs(60));
    app.on_matrix(MatrixEvent::SessionRestarting);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.composer.text(), "");
    assert!(!app.drafts_stored(), "the store has it still");
    app.save_idle_draft(Duration::ZERO);
    assert!(!app.drafts_stored(), "nobody has told the store");
}

/// What the composer has and the store never gets does not count as stored because a
/// saved draft happens to have the same words: an edit, an `/upload`, a command above a
/// draft that is kept aside.
#[test]
fn words_a_saved_draft_has_too_do_not_make_an_edit_or_a_command_stored() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "hello world, see /upload photo and /me waves");
    app.save_idle_draft(Duration::ZERO);
    all_taken(&mut app, &mut commands);
    assert!(app.drafts_stored());
    // The draft waits while the edit is open, and stays the stored one.
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    for text in ["hello", ""] {
        app.composer.set_text(text);
        app.save_idle_draft(Duration::ZERO);
        assert!(!app.drafts_stored(), "an edit: {text:?}");
    }

    // Begun before the rooms were there, a command has the saved draft wait beside it.
    for command in ["/upload photo", "/me waves"] {
        let mut app = App::demo();
        let (handle, _commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms.clear();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Focus(Pane::Composer));
        type_text(&mut app, command);
        app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
        let draft = format!("a draft with {command} in it");
        app.on_matrix(stored("!a", &draft));
        app.save_idle_draft(Duration::ZERO);
        assert_eq!(app.composer.text(), command);
        let scope = app.draft_scope().unwrap();
        assert_eq!(app.drafts.stored.get(&scope), Some(&draft));
        assert!(!app.drafts_stored(), "{command}");
    }

    // A command with no draft beside it is stored as it is.
    let (mut app, mut commands) = connected();
    type_text(&mut app, "/me waves");
    app.save_idle_draft(Duration::ZERO);
    all_taken(&mut app, &mut commands);
    assert!(app.drafts_stored());
}

/// A store that keeps refusing a draft is asked again after 5 idle pauses, then 15,
/// then every 60; a change to the draft starts again from 5. Before, it was asked
/// after every pause (each second), for good.
#[test]
fn a_draft_the_store_keeps_refusing_is_tried_less_and_less_often() {
    let scope: Scope = ("!a".to_owned(), None);
    let ago = |secs: u64| {
        Instant::now()
            .checked_sub(Duration::from_secs(secs))
            .unwrap()
    };
    let (mut app, mut commands) = connected();
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abc"]);
    for (refusal, early, due) in [(1, 4, 6), (2, 14, 16), (3, 59, 61), (4, 59, 61)] {
        refused(&mut app, "!a");
        app.drafts.unsaved.insert(scope.clone(), ago(early));
        app.save_idle_draft(IDLE);
        assert_eq!(saves(&mut commands), Vec::<String>::new(), "{refusal}");
        app.drafts.unsaved.insert(scope.clone(), ago(due));
        app.save_idle_draft(IDLE);
        assert_eq!(saves(&mut commands), ["!a=abc"], "{refusal}");
    }
    refused(&mut app, "!a");
    type_text(&mut app, "d");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=abcd"]);
    refused(&mut app, "!a");
    app.drafts.unsaved.insert(scope, ago(6));
    app.save_idle_draft(IDLE);
    assert_eq!(saves(&mut commands), ["!a=abcd"]);
}

/// A conversation whose room is gone is written to no more: not after a refusal,
/// nor emptied once a send from there is queued. Before, that put its draft back
/// into the store, and into what the UI thinks is stored.
#[test]
fn a_room_that_is_gone_gets_no_draft_written_any_more() {
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "abc");
    app.save_idle_draft(Duration::ZERO);
    app.on_event(key(KeyCode::Enter));
    app.perform(Action::OpenRoom(1));
    refused(&mut app, "!a");
    let _ = saves(&mut commands);
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!b")]));
    assert_eq!(forgotten(&mut commands), ["!a[]"]);
    app.save_idle_draft(Duration::ZERO);
    queued(&mut app);
    assert_eq!(saves(&mut commands), Vec::<String>::new());
    assert!(app.drafts.stored.is_empty());
    assert!(app.drafts.unsaved.is_empty());
    assert!(app.drafts.refusals.is_empty());
}

/// A page that stops names an open edit among what its Reload loses. The browser does not
/// ask about it, and with nothing written there is nothing to lose.
#[test]
fn an_open_edit_is_lost_by_a_reload() {
    let (mut app, _commands) = connected();
    type_text(&mut app, "draft");
    assert!(!app.reload_loses().edit);
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    type_text(&mut app, " changed");
    let edit = crate::app::ReloadLoses {
        edit: true,
        ..Default::default()
    };
    assert_eq!(app.reload_loses(), edit);
    assert!(!app.reload_held());
    // What the stopped page's button copies is the edit's text.
    assert_eq!(app.composer_text(), "line 1 changed");
    app.composer.set_text(" ");
    assert_eq!(app.reload_loses(), Default::default());
    app.composer.set_text("line 1 changed");
    app.on_event(key(KeyCode::Enter));
    assert!(!app.reload_loses().edit);
}

#[test]
fn of_a_reply_the_text_is_stored() {
    let (mut app, mut commands) = connected();
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    type_text(&mut app, "yes");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=yes"]);
}

#[test]
fn a_thread_has_a_stored_draft_of_its_own() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "room words");
    app.open_thread(0);
    // The room's draft was saved on the way in.
    assert_eq!(saves(&mut commands), ["!a=room words"]);
    assert_eq!(app.composer.text(), "");

    // The thread's stored draft arrives.
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a".to_owned(),
        thread: Some("$e0".to_owned()),
        text: "thread words".to_owned(),
    });
    assert_eq!(app.composer.text(), "thread words");
    type_text(&mut app, "!");
    app.close_thread();
    assert_eq!(saves(&mut commands), ["!a in $e0=thread words!"]);
    assert_eq!(app.composer.text(), "room words");

    // Back in the thread the draft is the one kept in memory; quitting there
    // saves nothing new.
    app.open_thread(0);
    assert_eq!(app.composer.text(), "thread words!");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn flush_draft_saves_dirty_draft_immediately_and_skips_unchanged_or_logged_out() {
    let (mut app, mut commands) = connected();
    // Clean empty composer: flush does nothing.
    app.flush_draft();
    assert!(saves(&mut commands).is_empty());

    // Dirty typed draft: flush emits SaveDraft at once without waiting for IDLE.
    type_text(&mut app, "halfway");
    app.flush_draft();
    assert_eq!(saves(&mut commands), ["!a=halfway"]);

    // Second flush without edits is deduplicated.
    app.flush_draft();
    assert!(saves(&mut commands).is_empty());

    // After logout, flush stays silent.
    type_text(&mut app, " more");
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.flush_draft();
    assert!(saves(&mut commands).is_empty());
}
