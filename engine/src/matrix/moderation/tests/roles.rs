//! Roles, removals and permissions against a homeserver, set by one or by two administrators at
//! once: what the room info says right after a step, and that nobody gets rights back that were
//! taken.

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::time::Duration;

use futures::FutureExt;
use matrix_sdk::ruma::RoomId;
use matrix_sdk::{Client, Room};

use super::{
    cleanup_rooms, create_room, hs, invite_and_join_bob, login_bob, login_worker, wait_done,
    wait_info, wait_power, wait_timeline_msg,
};
use crate::format;
use crate::matrix::{
    Change, ManageCmd, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole, Membership,
    PermissionsEdit, RoomPermissions,
};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_unprivileged_member_cannot_ban_or_pin() {
    let hs = hs();
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let (root_a, h_a, mut ev_a, alice_id) =
        login_worker("unpriv-a", &hs, &alice_user, &alice_pass).await;
    let (root_b, h_b, mut ev_b, bob_id) = login_worker("unpriv-b", &hs, "bob", "bobpass").await;

    let room_id = create_room(&h_a, &mut ev_a, "matrix-rat mod unpriv test", false).await;
    let cleanup_ids = vec![room_id.clone()];

    let outcome = AssertUnwindSafe(async {
        h_a.send(MatrixCmd::Manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        }));
        wait_done(&mut ev_a, Change::Invite).await.unwrap();

        // Bob waits for the invite and joins via his worker.
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev_b.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("bob invite timed out");

        h_b.send(MatrixCmd::Manage(ManageCmd::Join {
            request: 0,
            target: room_id.clone(),
            via: Vec::new(),
        }));
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev_b.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("bob join timed out");

        h_b.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        let power = wait_power(&mut ev_b, &room_id, |_| true).await;
        assert!(!power.can_ban && !power.can_pin && !power.can_redact_other);

        // Bob sends a message and gets its event_id.
        h_b.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: format::parse("bob plain msg"),
            reply_to: None,
        });
        let sent = wait_timeline_msg(&mut ev_b, &room_id, |msgs| {
            msgs.iter()
                .find(|m| m.body.contains("bob plain msg") && m.event_id().is_some())
                .cloned()
        })
        .await;
        let event_id = sent.event_id().unwrap().to_owned();

        // Trying to pin fails with ActionFailed.
        h_b.send(MatrixCmd::Pin {
            room_id: room_id.clone(),
            event_id,
            pinned: true,
        });
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev_b.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(msg) => {
                        assert!(!msg.is_empty());
                        break;
                    }
                    MatrixEvent::PinnedEvents { .. } => {
                        panic!("unprivileged user should not be able to pin")
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for Pin rejection");

        // Trying to ban Alice fails cleanly.
        h_b.send(MatrixCmd::Manage(ManageCmd::Ban {
            request: 1,
            room_id: room_id.clone(),
            user_id: alice_id,
            reason: None,
        }));
        let ban_res = wait_done(&mut ev_b, Change::Ban).await;
        assert!(ban_res.is_err(), "expected ban rejection: {ban_res:?}");
    })
    .catch_unwind()
    .await;

    cleanup_rooms(
        vec![
            (&h_a, &mut ev_a, &cleanup_ids),
            (&h_b, &mut ev_b, &cleanup_ids),
        ],
        None,
        &[],
        vec![root_a, root_b],
    )
    .await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_admin_set_role_ban_and_unban() {
    let hs = hs();
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let (root_a, h_a, mut ev_a, _) = login_worker("roleban-a", &hs, &alice_user, &alice_pass).await;
    let (bob, bob_id) = login_bob(&hs).await;
    let room_id = create_room(&h_a, &mut ev_a, "matrix-rat mod roleban test", false).await;
    let cleanup_ids = vec![room_id.clone()];

    let outcome = AssertUnwindSafe(async {
        wait_info(&h_a, &mut ev_a, &room_id, "creator-admin", |d| {
            d.members
                .iter()
                .any(|m| m.own && m.role >= MemberRole::Admin)
        })
        .await;
        invite_and_join_bob(&h_a, &mut ev_a, &bob, &room_id, &bob_id).await;
        let details = wait_info(&h_a, &mut ev_a, &room_id, "bob-joined", |d| {
            d.members
                .iter()
                .any(|m| m.own && m.role >= MemberRole::Admin)
                && d.members
                    .iter()
                    .any(|m| m.user_id == bob_id && !m.invited && !m.banned)
        })
        .await;
        let diag: Vec<_> = details
            .members
            .iter()
            .map(|m| {
                (
                    m.own,
                    m.role,
                    m.power_level,
                    m.bannable,
                    m.removable,
                    m.role_editable,
                )
            })
            .collect();
        assert!(
            details
                .members
                .iter()
                .any(|m| m.user_id == bob_id && m.bannable),
            "own_pl={}, creator={}, members={diag:?}",
            details.own_power_level,
            details.own_is_creator
        );

        // Promote Bob to Moderator (50), then reset to Default (0).
        h_a.send(MatrixCmd::Manage(ManageCmd::SetRole {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            level: 50,
        }));
        wait_done(&mut ev_a, Change::SetRole).await.unwrap();
        let details = wait_info(&h_a, &mut ev_a, &room_id, "bob-mod", |d| {
            d.members
                .iter()
                .any(|m| m.user_id == bob_id && m.power_level == 50)
        })
        .await;
        let bob_row = details
            .members
            .iter()
            .find(|m| m.user_id == bob_id)
            .unwrap();
        assert_eq!(bob_row.role, MemberRole::Moderator);

        // Ban Bob with a reason.
        h_a.send(MatrixCmd::Manage(ManageCmd::Ban {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            reason: Some("server integration test".into()),
        }));
        wait_done(&mut ev_a, Change::Ban).await.unwrap();
        let details = wait_info(&h_a, &mut ev_a, &room_id, "bob-banned", |d| {
            d.members.iter().any(|m| m.user_id == bob_id && m.banned)
        })
        .await;
        let banned_bob = details
            .members
            .iter()
            .find(|m| m.user_id == bob_id)
            .unwrap();
        assert!(banned_bob.banned && banned_bob.unbannable);

        // Unban Bob -> no longer listed among banned or joined members.
        h_a.send(MatrixCmd::Manage(ManageCmd::Unban {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            reason: None,
        }));
        wait_done(&mut ev_a, Change::Unban).await.unwrap();
        wait_info(&h_a, &mut ev_a, &room_id, "bob-unbanned", |d| {
            !d.members.iter().any(|m| m.user_id == bob_id)
        })
        .await;
    })
    .catch_unwind()
    .await;

    cleanup_rooms(
        vec![(&h_a, &mut ev_a, &cleanup_ids)],
        Some(&bob),
        &cleanup_ids,
        vec![root_a],
    )
    .await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}

/// User info asks for the person again as soon as a step on them is done: what it is told
/// is what the step made of them, though the sync may not have brought it yet.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_details_right_after_a_step_show_what_it_did() {
    let hs = hs();
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let (root, handle, mut events, _) =
        login_worker("after-step", &hs, &alice_user, &alice_pass).await;
    let (bob, bob_id) = login_bob(&hs).await;
    let room_id = create_room(&handle, &mut events, "matrix-rat after a step", false).await;
    let cleanup_ids = vec![room_id.clone()];

    let outcome = AssertUnwindSafe(async {
        invite_and_join_bob(&handle, &mut events, &bob, &room_id, &bob_id).await;
        let role = |level| ManageCmd::SetRole {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            level,
        };
        let (room, user) = (|| room_id.clone(), || bob_id.clone());
        let ban = ManageCmd::Ban {
            request: 1,
            room_id: room(),
            user_id: user(),
            reason: None,
        };
        let unban = ManageCmd::Unban {
            request: 1,
            room_id: room(),
            user_id: user(),
            reason: None,
        };
        let kick = ManageCmd::Kick {
            request: 1,
            room_id: room(),
            user_id: user(),
            reason: None,
        };
        // What they are after each: their level and whether they are banned, or nothing.
        let steps = [
            (Change::SetRole, role(50), Some((50, false))),
            (Change::SetRole, role(75), Some((75, false))),
            (Change::SetRole, role(0), Some((0, false))),
            (Change::Ban, ban, Some((0, true))),
            (Change::Unban, unban, None),
            (Change::Kick, kick, None),
        ];
        let mut wrong = Vec::new();
        for (request, (change, command, expected)) in (70..).zip(steps) {
            if change == Change::Kick {
                invite_and_join_bob(&handle, &mut events, &bob, &room_id, &bob_id).await;
            }
            handle.send(MatrixCmd::Manage(command));
            wait_done(&mut events, change).await.unwrap();
            handle.send(MatrixCmd::FetchUserProfile {
                request,
                user_id: bob_id.clone(),
                room_id: Some(room_id.clone()),
            });
            let profile = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    if let MatrixEvent::UserProfile { request: r, result } =
                        events.recv().await.expect("worker stopped")
                        && r == request
                    {
                        return result.unwrap();
                    }
                }
            })
            .await
            .expect("timed out waiting for the details");
            let member = profile.room_member.member();
            let shown = member.map(|m| (m.power_level, m.banned));
            let known = profile.room_member != Membership::Unknown;
            if shown != expected || !known {
                wrong.push(format!("{change:?}: {shown:?} instead of {expected:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    })
    .catch_unwind()
    .await;

    cleanup_rooms(
        vec![(&handle, &mut events, &cleanup_ids)],
        Some(&bob),
        &cleanup_ids,
        vec![root],
    )
    .await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}

/// A room of Alice's, who is signed in here, with Bob in it, who is not.
struct Pair {
    pub(super) root: PathBuf,
    pub(super) handle: MatrixHandle,
    pub(super) events: crate::matrix::MatrixEventRx,
    pub(super) room_id: String,
    pub(super) bob: Client,
    pub(super) bob_id: String,
    /// Somebody who is not in the room: a level may be kept for anybody.
    pub(super) carol_id: String,
}

impl Pair {
    pub(super) async fn start(tag: &str, homeserver: &str) -> Self {
        let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root, handle, mut events, _) = login_worker(tag, homeserver, &user, &password).await;
        let (bob, bob_id) = login_bob(&hs()).await;
        let room_id = create_room(&handle, &mut events, "matrix-rat levels", false).await;
        invite_and_join_bob(&handle, &mut events, &bob, &room_id, &bob_id).await;
        let server = bob.user_id().unwrap().server_name();
        let carol_id = format!("@carol:{server}");
        Self {
            root,
            handle,
            events,
            room_id,
            bob,
            bob_id,
            carol_id,
        }
    }

    pub(super) fn set_role(&self, user_id: &str, level: i64) {
        self.handle.send(MatrixCmd::Manage(ManageCmd::SetRole {
            request: 1,
            room_id: self.room_id.clone(),
            user_id: user_id.to_owned(),
            level,
        }));
    }

    async fn role_is_set(&mut self) {
        wait_done(&mut self.events, Change::SetRole).await.unwrap();
    }

    /// Makes Bob an admin, and waits until the store here has it: with the permissions that
    /// it has then.
    async fn bob_is_admin(&mut self) -> RoomPermissions {
        let bob = self.bob_id.clone();
        self.set_role(&bob, 100);
        self.role_is_set().await;
        let (handle, room_id) = (&self.handle, &self.room_id);
        let details = wait_info(handle, &mut self.events, room_id, "bob-admin", |details| {
            let mut members = details.members.iter();
            members.any(|m| m.user_id == bob && m.power_level == 100)
        });
        details.await.permissions
    }

    /// Changes the levels as Bob's client.
    async fn as_bob(&self, change: impl FnOnce(&mut serde_json::Value)) {
        let mut levels = self.levels().await;
        change(&mut levels);
        self.bobs()
            .send_state_event_raw("m.room.power_levels", "", levels)
            .await
            .unwrap();
    }

    /// The room as Bob's client has it.
    pub(super) fn bobs(&self) -> Room {
        let room_id = <&RoomId>::try_from(self.room_id.as_str()).unwrap();
        self.bob.get_room(room_id).unwrap()
    }

    /// The room's levels as the server has them.
    pub(super) async fn levels(&self) -> serde_json::Value {
        let kind = matrix_sdk::ruma::events::StateEventType::RoomPowerLevels;
        let limit = Duration::from_secs(20);
        let content = crate::matrix::on_server::state(&self.bobs(), kind, "", limit).await;
        serde_json::from_str(content.unwrap().json().get()).unwrap()
    }

    pub(super) async fn end(mut self, outcome: std::thread::Result<()>) {
        let rooms = vec![self.room_id.clone()];
        cleanup_rooms(
            vec![(&self.handle, &mut self.events, &rooms)],
            Some(&self.bob),
            &rooms,
            vec![self.root],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }
}

/// The second is made as soon as the first is answered, when the sync may not have told
/// of the first yet.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_two_roles_set_right_after_each_other_both_hold() {
    let mut pair = Pair::start("levels-after", &hs()).await;
    let outcome = AssertUnwindSafe(async {
        let (bob, carol) = (pair.bob_id.clone(), pair.carol_id.clone());
        pair.set_role(&bob, 50);
        pair.role_is_set().await;
        pair.set_role(&carol, 75);
        pair.role_is_set().await;
        let users = &pair.levels().await["users"];
        let held = (users[&bob].as_i64(), users[&carol].as_i64());
        assert_eq!(held, (Some(50), Some(75)), "Bob's and Carol's");
    })
    .catch_unwind()
    .await;
    pair.end(outcome).await;
}

/// Neither waits for the other's answer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_two_roles_set_at_once_both_hold() {
    let mut pair = Pair::start("levels-at-once", &hs()).await;
    let outcome = AssertUnwindSafe(async {
        let (bob, carol) = (pair.bob_id.clone(), pair.carol_id.clone());
        pair.set_role(&bob, 50);
        pair.set_role(&carol, 75);
        pair.role_is_set().await;
        pair.role_is_set().await;
        let users = &pair.levels().await["users"];
        let held = (users[&bob].as_i64(), users[&carol].as_i64());
        assert_eq!(held, (Some(50), Some(75)), "Bob's and Carol's");
    })
    .catch_unwind()
    .await;
    pair.end(outcome).await;
}

/// Bob, an admin, gives up his rights while nothing of it reaches Alice: her sync gets no
/// answer. A role she then gives to Carol leaves him without them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_a_role_set_while_the_sync_hangs_gives_nobody_their_rights_back() {
    let proxy = crate::matrix::chaos::Proxy::start(&hs()).await;
    proxy.short_polls(Duration::from_secs(1));
    let mut pair = Pair::start("levels-behind", &proxy.url).await;
    let outcome = AssertUnwindSafe(async {
        let (bob, carol) = (pair.bob_id.clone(), pair.carol_id.clone());
        pair.bob_is_admin().await;
        proxy.hold_sync().await;
        pair.as_bob(|levels| {
            levels["users"].as_object_mut().unwrap().remove(&bob);
        })
        .await;
        pair.set_role(&carol, 50);
        pair.role_is_set().await;

        let users = &pair.levels().await["users"];
        assert_eq!(users[&carol].as_i64(), Some(50), "Carol's");
        assert!(users[&bob].is_null(), "Bob has rights: {}", users[&bob]);
    })
    .catch_unwind()
    .await;
    proxy.clear();
    pair.end(outcome).await;
}

/// Alice has the window of the permissions open. Bob, an admin, changes one of them and
/// Carol's role meanwhile, and nothing of it reaches her. What she then saves is only what
/// she changed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_permissions_saved_after_another_admin_changed_some_keep_theirs() {
    let proxy = crate::matrix::chaos::Proxy::start(&hs()).await;
    proxy.short_polls(Duration::from_secs(1));
    let mut pair = Pair::start("levels-window", &proxy.url).await;
    let outcome = AssertUnwindSafe(async {
        let carol = pair.carol_id.clone();
        let shown = pair.bob_is_admin().await;
        assert_ne!((shown.ban, shown.kick), (75, 75));
        proxy.hold_sync().await;
        pair.as_bob(|levels| {
            levels["ban"] = 75.into();
            levels["users"][&carol] = 50.into();
        })
        .await;

        let mut edit = PermissionsEdit::of(shown);
        edit.next.kick = 75;
        pair.handle
            .send(MatrixCmd::Manage(ManageCmd::SetPermissions {
                room_id: pair.room_id.clone(),
                edit,
            }));
        let done = wait_done(&mut pair.events, Change::Permissions).await;
        assert_eq!(done, Ok(()));
        let levels = pair.levels().await;
        let held = [&levels["kick"], &levels["ban"], &levels["users"][&carol]];
        let held = held.map(serde_json::Value::as_i64);
        assert_eq!(held, [Some(75), Some(75), Some(50)], "kick, ban, Carol's");
    })
    .catch_unwind()
    .await;
    proxy.clear();
    pair.end(outcome).await;
}
