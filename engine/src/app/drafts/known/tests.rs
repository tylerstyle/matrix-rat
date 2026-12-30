use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::attach::Scope;
use crate::app::drafts::Hand;
use crate::app::drafts::file::PendingDraft;
use crate::app::drafts::offline::OfflineDraft;
use crate::app::drafts::tests::{key, listed, logged_in_to_a_and_b, type_text};
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, RoomSummary};
use crate::model::{ItemRef, Message};
use crate::replaced::Lineage;

const HERE: &str = "!a:x";
const OTHER: &str = "!b:x";
/// A room that was replaced by [`NEW`].
const OLD: &str = "!old:x";
const NEW: &str = "!new:x";
const THREAD: &str = "$e0";

fn opens(app: &mut App, id: &str) {
    let at = app.rooms.iter().position(|room| room.id == id);
    app.perform(Action::OpenRoom(at.expect("it is listed")));
}

fn opens_thread(app: &mut App) {
    app.rooms[app.active].messages = vec![Message {
        item: Some(ItemRef::Event(THREAD.to_owned())),
        ..Message::default()
    }];
    app.open_thread(0);
    assert!(app.thread_open());
}

/// The rooms, with the one that was replaced; `joined` says whether the new one is there.
fn rooms(joined: bool) -> MatrixEvent {
    let mut all = vec![listed(HERE), listed(OTHER)];
    all.push(RoomSummary {
        lineage: Lineage {
            tombstoned: true,
            successor: Some(NEW.to_owned()),
            ..Lineage::default()
        },
        ..listed(OLD)
    });
    if joined {
        all.push(RoomSummary {
            lineage: Lineage {
                predecessor: Some(OLD.to_owned()),
                ..Lineage::default()
            },
            ..listed(NEW)
        });
    }
    MatrixEvent::Rooms(all)
}

fn kept(text: &str) -> OfflineDraft {
    OfflineDraft {
        text: text.to_owned(),
        below_stored: true,
    }
}

/// Wherever the app has something that is written and not sent, the questions before a logout and
/// before leaving a room count it, each once. The store may not have it yet, and has said nothing of
/// any of them here.
#[test]
fn a_draft_is_counted_wherever_it_lies() {
    type Writes = fn(&mut App);
    let places: [(&str, Scope, Writes); 11] = [
        ("in the message box", (HERE.into(), None), |app| {
            type_text(app, "abc");
        }),
        ("in another room", (HERE.into(), None), |app| {
            type_text(app, "abc");
            opens(app, OTHER);
        }),
        ("in a thread", (HERE.into(), Some(THREAD.into())), |app| {
            opens_thread(app);
            type_text(app, "abc");
            opens(app, OTHER);
        }),
        (
            "beside the thread that is open",
            (HERE.into(), None),
            |app| {
                type_text(app, "abc");
                opens_thread(app);
            },
        ),
        ("behind a command", (HERE.into(), None), |app| {
            let here = (HERE.to_owned(), None);
            app.composer.set_text("/me");
            app.put_aside_above(&here, "abc", Vec::new());
            opens(app, OTHER);
        }),
        ("in a room that was replaced", (OLD.into(), None), |app| {
            app.on_matrix(rooms(false));
            opens(app, OLD);
            type_text(app, "abc");
            app.on_matrix(rooms(true));
            opens(app, OTHER);
            app.on_tick();
            assert!(app.is_left_out(OLD));
        }),
        (
            "in a thread of a room that was replaced",
            (OLD.into(), Some(THREAD.into())),
            |app| {
                app.on_matrix(rooms(false));
                opens(app, OLD);
                opens_thread(app);
                type_text(app, "abc");
                app.on_matrix(rooms(true));
                opens(app, OTHER);
                app.on_tick();
                assert!(app.is_left_out(OLD));
            },
        ),
        ("for a room not listed yet", (OLD.into(), None), |app| {
            let kept = &mut app.offline_drafts.by_owner;
            let kept = kept.entry("@alice:x".to_owned()).or_default();
            let scope = (OLD.to_owned(), None);
            kept.pending_restore.insert(scope, "abc".to_owned());
        }),
        ("for the next connection", (OLD.into(), None), |app| {
            let scope = (OLD.to_owned(), None);
            app.offline_drafts
                .record(Some("@alice:x"), scope, kept("abc"));
        }),
        (
            "written long before the connection broke",
            (OLD.into(), None),
            |app| {
                let all = &mut app.offline_drafts.by_owner;
                let all = all.entry("@alice:x".to_owned()).or_default();
                all.resend_only.insert((OLD.to_owned(), None), kept("abc"));
            },
        ),
        ("in the drafts file", (OLD.into(), None), |app| {
            let draft = PendingDraft {
                room_id: OLD.to_owned(),
                thread: None,
                text: "abc".to_owned(),
                below_stored: true,
            };
            app.offline_drafts.unmerged_file = Some(("@alice:x".to_owned(), vec![draft]));
        }),
    ];
    let mut wrong = Vec::new();
    for (place, scope, writes) in places {
        let (mut app, _commands) = logged_in_to_a_and_b();
        opens(&mut app, HERE);
        app.perform(Action::Focus(Pane::Composer));
        assert_eq!(app.drafts_here(None), [], "{place}");
        writes(&mut app);
        let here = app.drafts_here(None);
        if here != [(scope, true)] {
            wrong.push((place, here));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What is kept for the account whose session ended counts at the login screen, too.
#[test]
fn a_draft_that_is_kept_counts_at_the_login_screen() {
    let (mut app, _commands) = logged_in_to_a_and_b();
    let draft = PendingDraft {
        room_id: OLD.to_owned(),
        thread: None,
        text: "abc".to_owned(),
        below_stored: true,
    };
    app.offline_drafts.unmerged_file = Some(("@alice:x".to_owned(), vec![draft]));
    app.offline_drafts
        .record(Some("@alice:x"), (HERE.to_owned(), None), kept("def"));
    let mut all = app.drafts_here(Some("@alice:x"));
    all.sort();
    let is_one = |room: &str| ((room.to_owned(), None), true);
    assert_eq!(all, [is_one(HERE), is_one(OLD)]);
    assert_eq!(app.drafts_here(Some("@bob:x")), []);
}

/// A text is on its way as its room goes from the list. It is a message, and the store is about to
/// forget what it has of that room: nobody is to read of a draft there.
#[test]
fn a_text_on_its_way_from_a_room_that_is_gone_is_no_draft() {
    let (mut app, _commands) = logged_in_to_a_and_b();
    opens(&mut app, HERE);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "abc");
    app.on_event(key(KeyCode::Enter));
    let send = Hand::Text(app.drafts.last_send());
    assert!(app.drafts.is_out(send));
    app.on_matrix(MatrixEvent::Rooms(vec![listed(OTHER)]));
    assert!(app.drafts.is_out(send));
    assert_eq!(app.drafts_here(None), [((HERE.to_owned(), None), false)]);
}

/// The app had kept a draft of a room for the next connection, and that room was left out of the
/// first list that came, as it was replaced. Whoever goes there finds the draft, once.
#[test]
fn the_draft_that_was_kept_for_a_replaced_room_is_there_when_the_user_goes_to_it() {
    let (mut app, _commands) = logged_in_to_a_and_b();
    let kept = app.offline_drafts.by_owner.entry("@alice:x".to_owned());
    let kept = kept.or_default();
    kept.pending_restore
        .insert((OLD.to_owned(), None), "abc".to_owned());
    app.on_matrix(rooms(true));
    assert!(app.is_left_out(OLD));
    opens(&mut app, NEW);
    app.perform(Action::GoToOldRoom);
    assert_eq!(app.room().map(|room| room.id.as_str()), Some(OLD));
    assert_eq!(app.composer.text(), "abc");
    assert_eq!(app.drafts_here(None), [((OLD.to_owned(), None), true)]);
}
