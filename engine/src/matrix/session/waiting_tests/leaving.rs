//! The question before a room is left says what is lost with it: what waits to be sent there and
//! the drafts, in the room and in the older versions of it that are left, too.

use super::drafts::has_begun_three;
use super::*;
use crate::files::{Picked, Source};

/// The version of [`ROOM`] before it was replaced.
const OLD: &str = "!older:localhost";
const KEYS: &str = "Enter again to leave, Esc to stay";
const ONE: &str = "1 message not sent yet is lost";

/// Both rooms, and the older one that `ROOM` replaced. Both say so.
fn with_an_older_version() -> Value {
    let (mut newer, mut older) = (room("Waits"), room("Zero"));
    let before = json!({ "room_id": OLD, "event_id": "$last:localhost" });
    newer["required_state"][0]["content"]["predecessor"] = before;
    let goes_on = json!({ "body": "", "replacement_room": ROOM });
    let state = older["required_state"].as_array_mut().unwrap();
    state.push(fake::state("m.room.tombstone", "", goes_on));
    json!({ ROOM: newer, OTHER: room("Other"), OLD: older })
}

/// The list has the newer of the two, and the app knows that the older one goes along.
fn knows_the_older(app: &App) -> bool {
    let listed = |id: &str| app.rooms.iter().any(|room| room.id == id);
    listed(ROOM) && listed(OTHER) && !listed(OLD) && app.older_versions(ROOM) == [OLD]
}

/// The window about the room is open and has its details.
fn has_details(app: &App) -> bool {
    matches!(&app.modal, Some(Modal::RoomInfo(info)) if info.details.is_some())
}

impl Person {
    /// The open room is `room`, and the user asks to leave it.
    fn asks_to_leave(&mut self, room: &str) {
        self.opens(room);
        // (With a space nothing is offered to complete it, which would take the Enter.)
        self.writes("/leave ");
        assert!(matches!(self.app.modal, Some(Modal::RoomInfo(_))));
    }

    /// The user goes to the row for it in the window about the room, once that has its details, and
    /// presses it. What is in the message box stays there.
    async fn presses_leave(&mut self, room: &str) {
        self.opens(room);
        self.app.perform(Action::LeaveRoom);
        self.until("the details", has_details).await;
        self.presses_enter();
    }

    /// After a look at the screen.
    fn presses_enter(&mut self) {
        self.screen();
        self.app.after_a_pause();
        self.app.on_event(key(KeyCode::Enter));
    }

    /// The question, once the worker has told what it knows and the app says `lost`.
    async fn reads(&mut self, lost: Option<&str>) -> String {
        let says = |app: &App| app.queued.is_answered() && app.leaving_loses().as_deref() == lost;
        self.until(lost.unwrap_or("nothing to lose"), says).await;
        // In a window that is wide enough it is one or two lines.
        let screen = self.screen();
        let lines = screen.lines().map(|line| {
            let parts = line.split('│').map(str::trim);
            parts.max_by_key(|part| part.chars().count()).unwrap_or("")
        });
        let words: Vec<&str> = lines.skip_while(|line| !line.contains(KEYS)).collect();
        words.join(" ")
    }

    fn stays(&mut self) {
        self.app.on_event(key(KeyCode::Esc));
        self.app.on_event(key(KeyCode::Esc));
        assert!(self.app.modal.is_none());
    }
}

/// A message waits for the connection. Whoever leaves its room is told that it is lost, also after
/// the app was started again; whoever leaves another room is not; and once it is sent, nothing is
/// said of it any more, while the question stands.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_leaves_a_room_reads_what_waits_there_until_it_is_sent() {
    let stage = Stage::new("leaving").await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    alice.writes(WRITTEN);
    alice.until_it_waits().await;
    for start in 0..2 {
        alice.asks_to_leave(OTHER);
        let words = alice.reads(None).await;
        assert!(
            words.contains(&format!("{KEYS} · this device forgets the room")),
            "{start}: {words}"
        );
        assert!(!words.contains("lost"), "{start}: {words}");
        alice.stays();
        alice.asks_to_leave(ROOM);
        let words = alice.reads(Some(ONE)).await;
        assert!(
            words.contains(&format!("{KEYS} · {ONE} · this device forgets the room")),
            "{start}: {words}"
        );
        if start == 0 {
            alice.stays();
            alice.quits().await;
            alice = Person::starts(&stage.root);
            alice.until("the rooms", has_rooms).await;
        }
    }

    stage.connected(true);
    alice.worker.send(MatrixCmd::NudgeSync);
    alice.until("it to go out", |_| stage.has(WRITTEN)).await;
    let words = alice.reads(None).await;
    assert!(
        words.contains(&format!("{KEYS} · this device forgets the room")),
        "{words}"
    );
    assert!(!words.contains("lost"), "{words}");
    alice.quits().await;
}

/// Two files are sent without a connection, and the user asks to leave right after. Whatever the
/// worker is at, reading them, writing them into the send queue or telling of that, the question
/// says that something is lost; in the end, what. Once they are sent, nothing is.
#[tokio::test(flavor = "multi_thread")]
async fn files_on_their_way_are_named_at_every_moment_until_they_are_sent() {
    let stage = Stage::new("leaving-files").await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.opens(ROOM);
    stage.connected(false);
    let file = |name: &str| {
        Picked::Read(Source::Bytes {
            name: name.to_owned(),
            mime: "text/plain".to_owned(),
            data: b"to the left"[..].into(),
            video: None,
            small: None,
        })
    };
    alice.app.on_files(vec![file("way.txt"), file("back.txt")]);
    assert_eq!(alice.app.attachments().len(), 2);
    alice.writes("look");
    assert!(alice.app.attachments().is_empty());

    let lost = |app: &App| {
        let lost = app.leaving_loses();
        lost.expect("something is lost with the room")
    };
    alice.app.perform(Action::LeaveRoom);
    let opened = |app: &App| !lost(app).is_empty() && has_details(app);
    alice.until("the details", opened).await;
    alice.presses_enter();
    let both = |app: &App| lost(app) == "2 messages not sent yet are lost";
    alice.until("both to be in the queue", both).await;

    stage.connected(true);
    alice.worker.send(MatrixCmd::NudgeSync);
    let sent = |_: &App| stage.has("way.txt") && stage.has("back.txt");
    alice.until("both to go out", sent).await;
    alice.reads(None).await;
    alice.quits().await;
}

/// It waits in the older version, which the list of rooms does not show, and goes along.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_in_an_older_version_that_is_left_too_is_named() {
    let stage = Stage::with_rooms("leaving-older", with_an_older_version()).await;
    let mut alice = Person::starts(&stage.root);
    alice.logs_in(&stage.server).await;
    alice.until("the older room to go", knows_the_older).await;
    alice.opens(ROOM);
    alice.app.perform(Action::GoToOldRoom);
    assert_eq!(alice.app.open_room_id(), Some(OLD));
    stage.connected(false);
    alice.writes(WRITTEN);
    alice.until_it_waits().await;
    alice.opens(ROOM);
    alice.until("the older room to go", knows_the_older).await;

    alice.presses_leave(ROOM).await;
    let words = alice.reads(Some(ONE)).await;
    let all = format!("{KEYS} · {ONE} · its older versions are left, too ·");
    assert!(words.contains(&all), "{words}");
    alice.stays();
    alice.presses_leave(OTHER).await;
    assert!(!alice.reads(None).await.contains("lost"));
    alice.quits().await;
}

/// The drafts of the room and of its threads go with it, those of other rooms do not: also where
/// nobody has opened them since the start.
#[tokio::test(flavor = "multi_thread")]
async fn the_drafts_of_the_room_and_its_threads_are_named() {
    let (stage, mut alice) = has_begun_three("leaving-drafts").await;
    for (room, lost) in [(OTHER, "1 draft is lost"), (ROOM, "2 drafts are lost")] {
        alice.presses_leave(room).await;
        let words = alice.reads(Some(lost)).await;
        assert!(words.contains(&format!("{KEYS} · {lost} ·")), "{words}");
        alice.stays();
    }
    alice.quits().await;
    drop(stage);
}
