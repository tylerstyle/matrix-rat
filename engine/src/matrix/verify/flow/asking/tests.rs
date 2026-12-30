use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::member::MembershipState;
use tokio::sync::mpsc::unbounded_channel;

use super::{JOIN_AT_MOST_EVERY, know_member, membership, unless_cancelled};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::outbox::ByHand;
use crate::matrix::verify::tests::next_update;
use crate::matrix::verify::{Answer, Verifier, VerifyCmd, VerifyStage, VerifyUpdate};

/// A list of members fetched while the server was still making the chat counts as the
/// whole one, and whoever is missing in it gets no key.
#[tokio::test(flavor = "multi_thread")]
async fn someone_missing_in_an_early_list_gets_the_key_all_the_same() {
    use crate::matrix::invite::tests as inviting;
    use crate::matrix::spaces::fake::{ME, Reply};

    let complete = Arc::new(AtomicBool::new(false));
    let bob = inviting::keys_of(inviting::BOB, "BOBDEVICE").await;
    let (server, _client, room) = inviting::alice_in(vec![inviting::encryption()], Some(bob), {
        let complete = complete.clone();
        move |request| {
            (inviting::is_members(request) && complete.load(Ordering::SeqCst)).then(|| {
                let people = [(ME, "join"), (inviting::BOB, "join")];
                Reply::Json(inviting::member_list(&people).to_string())
            })
        }
    })
    .await;
    room.sync_members().await.unwrap();
    complete.store(true, Ordering::SeqCst);
    // What the SDK does by itself: Bob cannot read this.
    inviting::say(&room, "for nobody").await;
    assert_eq!(inviting::count(&server, inviting::is_to_device), 0);

    let bob = <&UserId>::try_from(inviting::BOB).unwrap();
    know_member(&room, bob, &Door::default()).await;
    inviting::say(&room, "for Bob").await;
    assert_eq!(inviting::count(&server, inviting::is_to_device), 1);
}

/// Alice, who has a chat with Bob: `memberships` says how he stands to it, one after
/// the other as the server is asked, the last from then on. (`none`: it knows of
/// nothing. `never`: no answer.)
struct AskingBob {
    server: crate::matrix::spaces::fake::Server,
    client: Client,
    verifier: Verifier,
    events: crate::matrix::MatrixEventRx,
}

impl AskingBob {
    async fn start(memberships: &'static [&'static str]) -> Self {
        Self::start_at(memberships, Door::default()).await
    }

    /// What Alice sends asks at this `door`.
    async fn start_at(memberships: &'static [&'static str], door: Door) -> Self {
        use std::sync::atomic::AtomicUsize;

        use serde_json::json;

        use crate::matrix::invite::tests as inviting;
        use crate::matrix::spaces::fake::{self, Reply};

        let asked = AtomicUsize::new(0);
        let syncs = AtomicUsize::new(0);
        let bob = inviting::keys_of(inviting::BOB, "BOBDEVICE").await;
        let (server, client, _room) = inviting::alice_in(Vec::new(), Some(bob), move |request| {
            let now = |n: usize| memberships[n.min(memberships.len() - 1)];
            let answer = if request.path.ends_with("/sync") {
                // Every answer has news of the chat, and says that it is Bob's.
                let n = syncs.fetch_add(1, Ordering::SeqCst);
                let room = fake::joined(false, vec![inviting::encryption()]);
                json!({
                    "next_batch": format!("s{n}"),
                    "rooms": { "join": { inviting::ROOM: room } },
                    "account_data": { "events": [{
                        "type": "m.direct",
                        "content": { inviting::BOB: [inviting::ROOM] },
                    }] },
                })
            } else if request
                .path
                .ends_with(&format!("/state/m.room.member/{}", inviting::BOB))
            {
                match now(asked.fetch_add(1, Ordering::SeqCst)) {
                    "never" => return Some(Reply::Never),
                    "none" => {
                        let error = json!({ "errcode": "M_NOT_FOUND", "error": "" });
                        return Some(Reply::Status(404, error.to_string()));
                    }
                    known => json!({ "membership": known }),
                }
            } else if inviting::is_members(request) {
                let last = asked.load(Ordering::SeqCst).saturating_sub(1);
                inviting::member_list(&[(fake::ME, "join"), (inviting::BOB, now(last))])
            } else {
                return None;
            };
            Some(Reply::Json(answer.to_string()))
        })
        .await;
        let (tx, events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&client, &CryptoHandle::default(), tx, door);
        verifier
            .handle(VerifyCmd::RequestUser {
                user_id: inviting::BOB.to_owned(),
            })
            .await;
        Self {
            server,
            client,
            verifier,
            events,
        }
    }

    async fn next(&mut self) -> VerifyUpdate {
        next_update(&mut self.events, "Alice").await
    }

    /// The messages sent so far.
    fn sent(&self) -> usize {
        crate::matrix::invite::tests::count(&self.server, |request| {
            request.method == "PUT" && request.path.contains("/send/")
        })
    }

    async fn news(&self) {
        self.client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
    }
}

/// Where the server's answer tells nothing, they are asked for again, and not invited.
#[tokio::test]
async fn someone_who_never_was_in_the_chat_is_told_from_one_the_server_says_nothing_of() {
    use crate::matrix::invite::tests as inviting;
    use crate::matrix::spaces::fake::Reply;
    use serde_json::{Value, json};

    let refused = |status: u16, code: &str| {
        Reply::Status(status, json!({ "errcode": code, "error": "" }).to_string())
    };
    let says = |content: Value| Reply::Json(content.to_string());
    for (answer, expected) in [
        (says(json!({ "membership": "join" })), Ok(Some("join"))),
        (says(json!({ "membership": "leave" })), Ok(Some("leave"))),
        (refused(404, "M_NOT_FOUND"), Ok(None)),
        (refused(404, "M_UNRECOGNIZED"), Err(())),
        (refused(403, "M_FORBIDDEN"), Err(())),
        (
            says(json!({ "membership": "join", "displayname": 7 })),
            Err(()),
        ),
        (says(json!({})), Err(())),
    ] {
        let (_server, _client, room) = inviting::alice_in(Vec::new(), None, move |request| {
            let path = format!("/state/m.room.member/{}", inviting::BOB);
            request.path.ends_with(&path).then(|| answer.clone())
        })
        .await;
        let bob = <&UserId>::try_from(inviting::BOB).unwrap();
        let said = membership(&room, bob).await.map_err(|_| ());
        let expected = expected.map(|known| known.map(MembershipState::from));
        assert_eq!(said, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_asked_while_nothing_may_go_out() {
    for (paused, why) in [
        (true, "this tab is paused"),
        (false, "another tab is in use"),
    ] {
        let fence = tokio::sync::watch::Sender::new(!paused);
        let session = ByHand::new(&fence, std::time::Duration::ZERO);
        if paused {
            session.pause();
        }
        let mut asking = AskingBob::start_at(&["join"], Door::of(&session)).await;
        let ended = loop {
            let stage = asking.next().await.stage;
            if stage.is_final() {
                break stage;
            }
        };
        let reason = format!("Could not send the verification request: {why}");
        assert_eq!(ended, VerifyStage::Cancelled { reason });
        assert_eq!(asking.sent(), 0);
    }
}

/// A request from before someone is in the chat would be history to them.
#[tokio::test(flavor = "multi_thread")]
async fn someone_is_asked_only_once_they_are_in_the_chat() {
    let mut asking = AskingBob::start(&["invite", "invite", "join"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    assert_eq!(asking.next().await.stage, VerifyStage::Invited);
    assert_eq!(asking.sent(), 0);
    asking.news().await;
    // (The next question is a second away: this one is for the answer after that.)
    tokio::time::sleep(JOIN_AT_MOST_EVERY + Duration::from_millis(500)).await;
    assert_eq!(asking.sent(), 0, "asked before Bob was there");
    asking.news().await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    tokio::time::timeout(Duration::from_secs(10), async {
        while asking.sent() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Bob was never asked");
    // He can read it, and nobody invited him again.
    let requests = asking.server.requests();
    let at = |what: &str| requests.iter().position(|r| r.path.contains(what));
    assert!(at("/sendToDevice/").unwrap() < at("/send/").unwrap());
    assert_eq!(at("/invite"), None);
    asking.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_who_declines_the_invitation_is_not_asked() {
    let mut asking = AskingBob::start(&["invite", "leave"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    assert_eq!(asking.next().await.stage, VerifyStage::Invited);
    asking.news().await;
    let ended = asking.next().await.stage;
    assert!(
        matches!(&ended, VerifyStage::Cancelled { reason } if reason.contains("did not accept")),
        "{ended:?}"
    );
    assert_eq!(asking.sent(), 0);
    asking.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_someone_to_join_can_be_cancelled() {
    let mut asking = AskingBob::start(&["invite"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    let invited = asking.next().await;
    assert_eq!(invited.stage, VerifyStage::Invited);
    assert!(asking.verifier.busy());
    asking
        .verifier
        .handle(VerifyCmd::Answer {
            flow: invited.flow,
            answer: Answer::Cancel,
        })
        .await;
    let ended = asking.next().await.stage;
    assert!(matches!(ended, VerifyStage::Cancelled { .. }), "{ended:?}");
    assert!(!asking.verifier.busy());
    assert_eq!(asking.sent(), 0);
    asking.verifier.abandon().await;
}

/// Someone who had left the chat is invited again: once, also while the server does not
/// show the invitation yet (it refuses a second one).
#[tokio::test(flavor = "multi_thread")]
async fn someone_who_left_the_chat_is_invited_once() {
    let mut asking = AskingBob::start(&["leave", "none", "invite", "join"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    assert_eq!(asking.next().await.stage, VerifyStage::Invited);
    tokio::time::timeout(Duration::from_secs(20), async {
        while asking.sent() == 0 {
            asking.news().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Bob was never asked");
    let invites = crate::matrix::invite::tests::count(&asking.server, |request| {
        request.path.ends_with("/invite")
    });
    assert_eq!(invites, 1);
    asking.verifier.abandon().await;
}

/// Cancel counts at once also while the server is being asked something, and nothing
/// goes out after it.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_asked_after_a_cancel() {
    use crate::matrix::invite::tests::count;

    let mut asking = AskingBob::start(&["never"]).await;
    let waiting = asking.next().await;
    assert_eq!(waiting.stage, VerifyStage::Waiting);
    let look = |request: &crate::matrix::spaces::fake::Request| {
        request.path.contains("/state/m.room.member/")
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while count(&asking.server, look) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server was not asked about Bob");
    asking
        .verifier
        .handle(VerifyCmd::Answer {
            flow: waiting.flow,
            answer: Answer::Cancel,
        })
        .await;
    let ended = asking.next().await.stage;
    assert!(matches!(ended, VerifyStage::Cancelled { .. }), "{ended:?}");
    assert_eq!(asking.sent(), 0);
    assert_eq!(count(&asking.server, |r| r.path.ends_with("/invite")), 0);
    asking.verifier.abandon().await;

    // What was cancelled already does not begin.
    let (answers, mut answer_rx) = unbounded_channel();
    answers.send(Answer::Cancel).unwrap();
    let mut began = false;
    let work = async { began = true };
    assert!(unless_cancelled(&mut answer_rx, work).await.is_err());
    assert!(!began);
}
