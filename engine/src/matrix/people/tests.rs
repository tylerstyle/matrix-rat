use super::*;
use crate::matrix::left::testing::{BOB, BOB_PICTURE, Server};
use crate::matrix::spaces::fake::{self, Reply};
use matrix_sdk::ruma::events::room::member::RoomMemberEventContent;
use matrix_sdk::ruma::room_id;
use serde_json::json;

#[tokio::test]
async fn a_room_left_here_is_not_a_room_shared_with_anyone() {
    let room = room_id!("!gone:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let door = Door::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let names = OwnRoomNames::default();
    let left = LeftRooms::default();
    let shared = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert_eq!(shared.rooms.len(), 1);
    let (name, avatar) = find_member_profile(&client, &left, &checks, bob, None).await;
    assert_eq!(name.as_deref(), Some("bob"));
    assert_eq!(avatar.as_deref(), Some(BOB_PICTURE));
    assert_eq!(
        find_member_avatar(&client, &left, &checks, bob, None)
            .await
            .as_deref(),
        Some(BOB_PICTURE)
    );
    let in_room = find_member_avatar(&client, &left, &checks, bob, Some(room.as_str())).await;
    assert_eq!(in_room.as_deref(), Some(BOB_PICTURE));
    let own = load_own_profile(&client, &left, &names).await;
    assert!(own.room_names.contains_key(room.as_str()));
    let now = OnServer::default();
    let context = context_room_info(&client, &left, room.as_str(), bob, now, &names, &door).await;
    assert!(context.shared_room.is_some());

    left.mark(room);
    let shared = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert!(shared.rooms.is_empty());
    assert!(!shared.incomplete, "nothing left to ask about either");
    assert_eq!(
        find_member_profile(&client, &left, &checks, bob, None).await,
        (None, None)
    );
    assert_eq!(
        find_member_avatar(&client, &left, &checks, bob, None).await,
        None
    );
    let in_room = find_member_avatar(&client, &left, &checks, bob, Some(room.as_str())).await;
    assert_eq!(in_room, None);
    let own = load_own_profile(&client, &left, &names).await;
    assert!(own.room_names.is_empty());
    let now = OnServer::default();
    let context = context_room_info(&client, &left, room.as_str(), bob, now, &names, &door).await;
    assert!(context.shared_room.is_none() && context.member == Membership::Gone);
}

const ROOM: &str = "!room:localhost";

fn error(status: u16, code: &str, text: &str) -> Reply {
    let body = json!({ "errcode": code, "error": text });
    Reply::Status(status, body.to_string())
}

/// Whether `request` asks for somebody's membership in [`ROOM`].
fn asks_for_a_member(request: &fake::Request) -> bool {
    request.method == "GET"
        && request
            .path
            .contains(&format!("/rooms/{ROOM}/state/m.room.member/"))
}

/// A server with [`ROOM`], which says `answer` to every question for a member of it.
async fn saying_of_members(answer: Reply) -> fake::Server {
    fake::Server::answering(
        json!({ "join": { ROOM: fake::joined(false, Vec::new()) } }),
        Box::new(move |request| asks_for_a_member(request).then(|| answer.clone())),
    )
    .await
}

#[tokio::test]
async fn a_person_who_never_was_in_a_room_is_told_from_one_the_server_says_nothing_of() {
    let bob = <&UserId>::try_from(BOB).unwrap();
    for (answer, expected) in [
        (
            Reply::Json(r#"{"membership":"join","displayname":"Bobby"}"#.into()),
            "Bobby",
        ),
        (Reply::Json(r#"{"membership":"leave"}"#.into()), "bob"),
        (error(404, "M_NOT_FOUND", "Event not found."), "not there"),
        (error(404, "M_UNRECOGNIZED", "What?"), "not known"),
        (error(403, "M_FORBIDDEN", "Not yours."), "not known"),
        (Reply::Status(404, "gone fishing".into()), "not known"),
        (Reply::Json("{}".into()), "not known"),
        (
            Reply::Json(r#"{"membership":"join","displayname":7}"#.into()),
            "not known",
        ),
    ] {
        let server = saying_of_members(answer).await;
        let client = fake::client(&server).await;
        let room = resolve_room(&client, ROOM).unwrap();
        let said = match fetch_single_member_state(&room, bob).await {
            SingleMemberFetch::Found(member) => member.display_name,
            SingleMemberFetch::NotFound => "not there".to_owned(),
            SingleMemberFetch::Failed => "not known".to_owned(),
        };
        assert_eq!(said, expected);
        let asked = server.requests();
        let asked = asked.iter().filter(|r| asks_for_a_member(r)).count();
        assert_eq!(asked, 1);
    }
}

/// Our name in the room, changed; or what a user is told whose change this was.
async fn named(client: &Client, name: Option<&str>) -> Result<Option<String>, String> {
    let changed = set_room_display_name(client, ROOM, name.map(str::to_owned)).await;
    changed.map_err(|err| err.or_done("your name was changed"))
}

#[tokio::test]
async fn a_name_in_a_room_changes_nothing_else_of_our_membership() {
    let server = saying_of_members(Reply::Json(
        json!({
            "membership": "join",
            "displayname": "Alice",
            "avatar_url": "mxc://localhost/picture",
            "reason": "for the cheese",
            "join_authorised_via_users_server": BOB,
        })
        .to_string(),
    ))
    .await;
    let client = fake::client(&server).await;
    let applied = named(&client, Some("Al")).await;
    assert_eq!(applied, Ok(Some("Al".to_owned())));
    assert_eq!(
        server.sent_state(ROOM),
        [(
            "m.room.member".to_owned(),
            fake::ME.to_owned(),
            json!({
                "membership": "join",
                "displayname": "Al",
                "avatar_url": "mxc://localhost/picture",
            })
        )]
    );
}

#[tokio::test]
async fn a_name_in_a_room_is_not_sent_without_our_membership_from_the_server() {
    const COULD_NOT: &str = "Could not update your name in this room: ";
    for (answer, why) in [
        (
            error(404, "M_NOT_FOUND", "Event not found."),
            "not found (Event not found.)",
        ),
        (
            error(403, "M_FORBIDDEN", "Not yours."),
            "not allowed (Not yours.)",
        ),
        (
            Reply::Json(r#"{"membership":"leave"}"#.into()),
            "you are not in it.",
        ),
        // The parser's own words follow.
        (Reply::Json(r#"{"membership":7}"#.into()), "invalid type"),
    ] {
        let server = saying_of_members(answer).await;
        let client = fake::client(&server).await;
        let said = named(&client, Some("Al")).await.unwrap_err();
        let said = said.strip_prefix(COULD_NOT).unwrap();
        assert!(said.starts_with(why), "{said}");
        assert!(server.sent_state(ROOM).is_empty());
    }
}

#[tokio::test]
async fn a_name_in_a_room_is_given_up_when_the_server_does_not_answer() {
    use crate::matrix::requests::{STEP, TOO_SLOW};

    let server = saying_of_members(Reply::Never).await;
    let client = fake::waiting_client(&server).await;
    // Nothing answers from here on: the clock goes straight to the next limit.
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    let result = tokio::time::timeout(STEP * 10, named(&client, Some("Al")))
        .await
        .expect("waited for ever");
    assert_eq!(
        result,
        Err(format!(
            "Could not update your name in this room: {TOO_SLOW}"
        ))
    );
    assert!(began.elapsed() < STEP + Duration::from_secs(1));
    assert!(server.sent_state(ROOM).is_empty());
}

#[tokio::test]
async fn the_name_to_go_back_to_is_not_waited_for_for_ever() {
    use crate::matrix::requests::{STEP, TOO_SLOW};

    // Clearing a name in a room asks for the account's own first.
    let server = fake::Server::answering(
        json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            if request.path.contains("/profile/") {
                return Some(Reply::Never);
            }
            let member = || Reply::Json(r#"{"membership":"join","displayname":"Al"}"#.into());
            asks_for_a_member(request).then(member)
        }),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    let result = tokio::time::timeout(STEP * 10, named(&client, None))
        .await
        .expect("waited for ever");
    assert_eq!(
        result,
        Err(format!(
            "Could not update your name in this room: {TOO_SLOW}"
        ))
    );
    assert!(began.elapsed() < STEP + Duration::from_secs(1));
    assert!(server.sent_state(ROOM).is_empty());
}

/// Clearing a name in a room puts the account's own there. Where nobody says which that is,
/// the name stays; an account without one leaves none.
#[tokio::test]
async fn a_name_in_a_room_is_cleared_only_when_the_accounts_own_is_known() {
    let own = |name: Option<&str>| {
        let mut content = json!({ "membership": "join" });
        if let Some(name) = name {
            content["displayname"] = json!(name);
        }
        content
    };
    let could_not = "Could not update your name in this room: not allowed (Not yours.)";
    for (answer, result, sent) in [
        (
            Reply::Json(r#"{"displayname":"Alice"}"#.into()),
            Ok(Some("Alice".to_owned())),
            Some(own(Some("Alice"))),
        ),
        (
            error(404, "M_NOT_FOUND", "No name."),
            Ok(None),
            Some(own(None)),
        ),
        (
            error(403, "M_FORBIDDEN", "Not yours."),
            Err(could_not.to_owned()),
            None,
        ),
    ] {
        let member = Reply::Json(r#"{"membership":"join","displayname":"Al"}"#.into());
        let server = fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                if request.path.contains("/profile/") {
                    Some(answer.clone())
                } else {
                    asks_for_a_member(request).then(|| member.clone())
                }
            }),
        )
        .await;
        let client = fake::client(&server).await;
        assert_eq!(named(&client, None).await, result);
        let went: Vec<_> = server.sent_state(ROOM);
        let went: Vec<_> = went.into_iter().map(|(_, _, content)| content).collect();
        assert_eq!(went, Vec::from_iter(sent), "{result:?}");
    }
}

/// The own profile's name and picture are changed by requests that nothing else bounds in
/// the browser.
#[tokio::test]
async fn a_change_of_the_own_profile_without_an_answer_is_told_as_not_known() {
    use std::pin::Pin;

    use crate::matrix::requests::{STEP, TOO_SLOW};

    type Changing<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;

    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let picture = || Source::Bytes {
        name: "me.png".to_owned(),
        mime: "image/png".to_owned(),
        data: png.as_slice().into(),
        video: None,
        small: None,
    };
    // Which request gets no answer, how long it may take, and what is told then.
    for (command, silent, most, done) in [
        ("name", "/profile/", STEP, "your display name was changed"),
        (
            "no name",
            "/profile/",
            STEP,
            "your display name was changed",
        ),
        (
            "picture",
            "/media/v3/upload",
            UPLOAD_TIMEOUT,
            "your avatar was changed",
        ),
        (
            "picture",
            "/profile/",
            UPLOAD_TIMEOUT,
            "your avatar was changed",
        ),
        ("no picture", "/profile/", STEP, "your avatar was removed"),
    ] {
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.contains(silent) {
                    Some(Reply::Never)
                } else if fake::asks_for_the_limit(request) {
                    Some(Reply::Json(fake::UPLOADS.into()))
                } else {
                    let uri = r#"{"content_uri":"mxc://localhost/me"}"#;
                    let uploads = request.path.contains("/media/v3/upload");
                    uploads.then(|| Reply::Json(uri.into()))
                }
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let mut changing: Changing = match command {
            "name" => Box::pin(set_display_name(&client, Some("Al".into()))),
            "no name" => Box::pin(set_display_name(&client, None)),
            "picture" => Box::pin(set_avatar(&client, picture(), Metadata::Keep)),
            _ => Box::pin(remove_avatar(&client)),
        };
        let began = tokio::time::Instant::now();
        let asked = async {
            while !server.requests().iter().any(|r| r.path.contains(silent)) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            said = &mut changing => panic!("{command}: {said:?} before it asked"),
            asked = tokio::time::timeout(Duration::from_secs(20), asked) => {
                asked.expect("it asks");
            }
        }
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let said = tokio::time::timeout(most * 10, changing)
            .await
            .unwrap_or_else(|_| panic!("{command}: waited for ever"));
        let told = format!("It is not known whether {done}: {TOO_SLOW}");
        assert_eq!(said, Err(told), "{command}, {silent}");
        let took = began.elapsed();
        assert!(took < most + Duration::from_secs(21), "{command}: {took:?}");
        tokio::time::resume();
    }
}

/// The picture is uploaded, and then made the account's: which of the two was refused is
/// not said.
#[tokio::test]
async fn a_picture_that_was_uploaded_and_refused_as_the_avatar_is_not_called_an_upload() {
    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            let refused = r#"{"errcode":"M_FORBIDDEN","error":"no"}"#;
            if fake::asks_for_the_limit(request) {
                Some(fake::Reply::Json(fake::UPLOADS.into()))
            } else if request.path.contains("/media/v3/upload") {
                let uri = r#"{"content_uri":"mxc://localhost/me"}"#;
                Some(fake::Reply::Json(uri.into()))
            } else {
                let changes = request.path.contains("/profile/");
                changes.then(|| fake::Reply::Status(403, refused.into()))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let picture = Source::Bytes {
        name: "me.png".to_owned(),
        mime: "image/png".to_owned(),
        data: png.into_inner().as_slice().into(),
        video: None,
        small: None,
    };
    let refused = set_avatar(&client, picture, Metadata::Keep).await;
    let why = refused.unwrap_err();
    assert!(why.starts_with("Could not update your avatar: "), "{why}");
}

#[test]
fn debug_impls_redact_private_profile_fields() {
    let secret_uid = "@secret_person:example.org";
    let secret_name = "Alice Secret Name";
    let secret_avatar = "mxc://example.org/secret-avatar-id";
    let secret_room = "Secret War Room";

    let own = OwnProfile {
        display_name: Some(secret_name.to_owned()),
        avatar: Some(secret_avatar.to_owned()),
        room_names: BTreeMap::from([("!r1:example.org".to_owned(), Some(secret_name.to_owned()))]),
    };
    let own_dbg = format!("{own:?}");
    assert!(!own_dbg.contains(secret_name));
    assert!(!own_dbg.contains(secret_avatar));
    assert!(!own_dbg.contains("!r1:example.org"));

    let shared = UserSharedRoom {
        room_id: "!r1:example.org".to_owned(),
        name: secret_room.to_owned(),
        direct: true,
        invited: false,
    };
    let shared_dbg = format!("{shared:?}");
    assert!(!shared_dbg.contains("!r1:example.org"));
    assert!(!shared_dbg.contains(secret_room));

    let user = UserProfile {
        user_id: secret_uid.to_owned(),
        display_name: Some(secret_name.to_owned()),
        avatar: Some(secret_avatar.to_owned()),
        verify: UserVerifyStatus::Verified,
        identity: Some(IdentityKey([213; 32])),
        shared_rooms: vec![shared],
        shared_rooms_incomplete: false,
        room_member: Membership::Member(RoomMember {
            user_id: secret_uid.to_owned(),
            name: secret_name.to_owned(),
            ..RoomMember::default()
        }),
        room_name: Some(secret_room.to_owned()),
        permissions_pending: true,
        own_is_creator: false,
        own_power_level: 0,
        admin_count: 0,
        own: false,
        note: Some("secret note".to_owned()),
    };
    let user_dbg = format!("{user:?}");
    assert!(!user_dbg.contains("213"));
    assert!(!user_dbg.contains(secret_uid));
    assert!(!user_dbg.contains(secret_name));
    assert!(!user_dbg.contains(secret_avatar));
    assert!(!user_dbg.contains(secret_room));
    assert!(!user_dbg.contains("secret note"));

    let check = MembershipCheck::Member {
        display_name: Some(secret_name.to_owned()),
        avatar: Some(secret_avatar.to_owned()),
    };
    let check_dbg = format!("{check:?}");
    assert!(!check_dbg.contains(secret_name));
    assert!(!check_dbg.contains(secret_avatar));
}

#[test]
fn own_profile_effective_name_prefers_synced_room_entry_then_global_then_localpart() {
    let mut profile = OwnProfile {
        display_name: Some("Global Alice".to_owned()),
        avatar: None,
        room_names: BTreeMap::new(),
    };
    assert_eq!(
        profile.display_or_localpart(Some("!unseen:hs"), Some("@alice:hs")),
        Some("Global Alice".to_owned())
    );

    profile
        .room_names
        .insert("!work:hs".to_owned(), Some("Work Alice".to_owned()));
    assert_eq!(
        profile.display_or_localpart(Some("!work:hs"), Some("@alice:hs")),
        Some("Work Alice".to_owned())
    );

    profile.room_names.insert("!bare:hs".to_owned(), None);
    assert_eq!(
        profile.display_or_localpart(Some("!bare:hs"), Some("@alice:hs")),
        Some("alice".to_owned())
    );
}

#[test]
fn clean_name_strips_controls_and_rejects_whitespace_only() {
    assert_eq!(clean_name(Some("  \n\t ")), None);
    assert_eq!(clean_name(Some("Alice\n\x07")), Some("Alice".to_owned()));
}

#[test]
fn fallback_localpart_extracts_local_part_safely() {
    assert_eq!(fallback_localpart("@alice:example.org"), "alice");
    assert_eq!(fallback_localpart("plain"), "plain");
}

/// Takes a member event of `@alice:hs`, the signed-in user, in `!r:hs`.
fn take(names: &OwnRoomNames, event: &serde_json::Value) -> bool {
    let raw = Raw::<SyncRoomMemberEvent>::from_json_string(event.to_string()).expect("raw event");
    names.apply(
        "!r:hs",
        own_member("@alice:hs", &raw).expect("an event of ours"),
    )
}

#[test]
fn own_room_names_tracks_and_clears_synced_member_events() {
    let names = OwnRoomNames::default();
    assert_eq!(names.get("!r:hs"), None);

    let join_named = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev1",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 1000,
        "content": {
            "membership": "join",
            "displayname": "Room\n\x07 Alice  "
        }
    });
    assert!(take(&names, &join_named));
    assert_eq!(names.get("!r:hs"), Some(Some("Room  Alice".to_owned())));
    // The same again (a sync sends it along with the room again): no news.
    assert!(!take(&names, &join_named));
    // A new picture is, with the same name.
    let pictured = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev1b",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 1500,
        "content": {
            "membership": "join",
            "displayname": "Room\n\x07 Alice  ",
            "avatar_url": "mxc://hs/picture"
        }
    });
    assert!(take(&names, &pictured));
    assert!(!take(&names, &pictured));

    let join_bare = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev2",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 2000,
        "content": {
            "membership": "join",
            "displayname": "   "
        }
    });
    assert!(take(&names, &join_bare));
    assert_eq!(names.get("!r:hs"), Some(None));

    let leave = serde_json::json!({
        "type": "m.room.member",
        "event_id": "$ev3",
        "sender": "@alice:hs",
        "state_key": "@alice:hs",
        "origin_server_ts": 3000,
        "content": {
            "membership": "leave"
        }
    });
    assert!(take(&names, &leave));
    assert_eq!(names.get("!r:hs"), None);
    assert!(!take(&names, &leave));
}

const ALICE: &str = "@alice:hs";

/// A member event of `user`, joined under `name` (none: no name).
fn member(user: &str, event_id: &str, name: Option<&str>) -> serde_json::Value {
    let mut content = serde_json::json!({ "membership": "join" });
    if let Some(name) = name {
        content["displayname"] = name.into();
    }
    serde_json::json!({
        "type": "m.room.member",
        "event_id": event_id,
        "sender": user,
        "state_key": user,
        "origin_server_ts": 1000,
        "content": content,
    })
}

fn in_state(event: &serde_json::Value) -> Raw<matrix_sdk::ruma::events::AnySyncStateEvent> {
    Raw::from_json_string(event.to_string()).expect("raw state event")
}

fn in_timeline(event: &serde_json::Value) -> TimelineEvent {
    TimelineEvent::from_plaintext(Raw::from_json_string(event.to_string()).expect("raw event"))
}

/// Our name in `!r:hs` after a response with this state and timeline, starting from
/// "Before".
fn name_after(state: SyncState, timeline: &[serde_json::Value]) -> Option<Option<String>> {
    let names = OwnRoomNames::default();
    names.set("!r:hs", Some("Before".to_owned()));
    let timeline: Vec<_> = timeline.iter().map(in_timeline).collect();
    if let Some(member) = own_member_in_response(ALICE, &state, &timeline) {
        names.apply("!r:hs", member);
    }
    names.get("!r:hs")
}

/// Sliding sync's state is the room's state at the end of the timeline: an older member
/// event of ours in the timeline does not undo the name in it (with the events in the
/// order the SDK hands them to its handlers, it did, and stayed). Sync v2's state is the
/// state before the timeline: there the timeline has the last word.
#[test]
fn the_state_at_the_end_of_the_timeline_wins_and_the_state_before_it_does_not() {
    let new = Some(Some("New".to_owned()));
    let old = member(ALICE, "$old", Some("Old"));
    // Redacted: it says nothing of a name any more.
    let mut redacted = member(ALICE, "$gone", None);
    redacted["unsigned"] = serde_json::json!({
        "redacted_because": {
            "type": "m.room.redaction",
            "event_id": "$redaction",
            "sender": "@admin:hs",
            "origin_server_ts": 2000,
            "redacts": "$gone",
            "content": { "redacts": "$gone" },
        }
    });
    let state_new = || in_state(&member(ALICE, "$new", Some("New")));

    // Sliding sync: an older event, or a redacted one, after the newer state.
    assert_eq!(
        name_after(
            SyncState::After(vec![state_new()]),
            std::slice::from_ref(&old)
        ),
        new
    );
    assert_eq!(
        name_after(SyncState::After(vec![state_new()]), &[redacted]),
        new
    );
    // A server that leaves our member event out of the state: the timeline, in order.
    assert_eq!(
        name_after(
            SyncState::After(vec![]),
            &[old.clone(), member(ALICE, "$new", Some("New"))]
        ),
        new
    );
    // Sync v2: the timeline comes after its state.
    assert_eq!(
        name_after(
            SyncState::Before(vec![in_state(&old)]),
            &[member(ALICE, "$new", Some("New"))]
        ),
        new
    );
    assert_eq!(name_after(SyncState::Before(vec![state_new()]), &[]), new);
    // Other people's events say nothing of us.
    let bob = member("@bob:hs", "$bob", Some("Bob"));
    assert_eq!(
        name_after(
            SyncState::After(vec![in_state(&bob)]),
            std::slice::from_ref(&bob)
        ),
        Some(Some("Before".to_owned()))
    );
}

/// One look per room and response, after our name is noted; none for a room without
/// member events; a room left is forgotten.
#[test]
fn a_response_asks_one_look_per_room_whose_members_changed_with_our_name_noted() {
    let names = OwnRoomNames::default();
    names.set("!left:hs", Some("Gone soon".to_owned()));
    let message = serde_json::json!({
        "type": "m.room.message",
        "event_id": "$said",
        "sender": "@bob:hs",
        "origin_server_ts": 1000,
        "content": { "msgtype": "m.text", "body": "hi" },
    });
    let mut leave = member(ALICE, "$leave", None);
    leave["content"] = serde_json::json!({ "membership": "leave" });
    let mut rooms = RoomUpdates::default();
    let joined = |state, timeline: &[serde_json::Value]| matrix_sdk::sync::JoinedRoomUpdate {
        state,
        timeline: matrix_sdk::sync::Timeline {
            events: timeline.iter().map(in_timeline).collect(),
            ..Default::default()
        },
        ..Default::default()
    };
    rooms.joined.insert(
        "!named:hs".try_into().unwrap(),
        joined(
            SyncState::After(vec![in_state(&member(ALICE, "$new", Some("New")))]),
            &[
                member(ALICE, "$old", Some("Old")),
                member("@bob:hs", "$bob", Some("Bob")),
                member(ALICE, "$older", Some("Older")),
            ],
        ),
    );
    rooms.joined.insert(
        "!quiet:hs".try_into().unwrap(),
        joined(SyncState::After(vec![]), &[message]),
    );
    rooms.left.insert(
        "!left:hs".try_into().unwrap(),
        matrix_sdk::sync::LeftRoomUpdate {
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&leave)],
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let alice = <&UserId>::try_from(ALICE).unwrap();
    let checks = SharedRoomChecks::default();

    let mut looks = Vec::new();
    let changed = note_members(&rooms, Some(alice), &names, &checks, |room| {
        looks.push((room.to_owned(), names.get(room)));
    });
    assert!(changed);
    assert_eq!(
        looks,
        [
            ("!named:hs".to_owned(), Some(Some("New".to_owned()))),
            ("!left:hs".to_owned(), None),
        ]
    );

    // The same response again: still a look for each, but no news of us.
    let mut looks = 0;
    assert!(!note_members(&rooms, Some(alice), &names, &checks, |_| {
        looks += 1
    }));
    assert_eq!(looks, 2);
}

#[test]
fn classify_fallback_picks_sync_or_state_or_none() {
    assert_eq!(
        classify_fallback(false, 0, 0, 0),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(
        classify_fallback(false, 0, 0, 5),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(
        classify_fallback(false, 0, 10, 0),
        Some(FallbackMode::SyncMembers)
    );
    assert_eq!(
        classify_fallback(false, 0, SHARED_ROOM_MAX_MEMBERS, 0),
        Some(FallbackMode::SyncMembers)
    );
    assert_eq!(
        classify_fallback(false, 0, SHARED_ROOM_MAX_MEMBERS + 1, 0),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(
        classify_fallback(false, 0, u64::MAX, 1),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(classify_fallback(true, 2, 2, 0), None);
    assert_eq!(
        classify_fallback(true, 1, 2, 0),
        Some(FallbackMode::SingleStateEvent)
    );
}

#[test]
fn select_fallback_candidates_orders_dms_and_small_rooms_skips_cooldown_and_caps() {
    let now = Instant::now();
    let cooldown = MemberSyncCooldown::default();
    cooldown.record_failure("!cool:hs".to_owned(), now - Duration::from_secs(60));
    cooldown.record_failure(
        "!expired:hs".to_owned(),
        now - SHARED_ROOM_COOLDOWN - Duration::from_secs(1),
    );

    let mut raw = vec![
        FallbackCandidate {
            room_id: "!cool:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!expired:hs".to_owned(),
            direct: false,
            members_count: 3,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!large-group:hs".to_owned(),
            direct: false,
            members_count: 400,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!dm-b:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!dm-a:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
    ];
    for i in 0..20 {
        raw.push(FallbackCandidate {
            room_id: format!("!group-{i:02}:hs"),
            direct: false,
            members_count: 10 + i as u64,
            mode: FallbackMode::SyncMembers,
        });
    }

    let (picked, left_unqueried) =
        select_fallback_candidates(raw, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    assert!(left_unqueried);
    assert_eq!(picked.len(), SHARED_ROOM_MAX_SYNCS);
    assert!(!picked.iter().any(|c| c.room_id == "!cool:hs"));
    assert!(!picked.iter().any(|c| c.room_id == "!large-group:hs"));
    assert_eq!(picked[0].room_id, "!dm-a:hs");
    assert_eq!(picked[1].room_id, "!dm-b:hs");
    assert_eq!(picked[2].room_id, "!expired:hs");

    // Fewer than cap and none in cooldown -> nothing left unqueried.
    let small: Vec<FallbackCandidate> = (0..3)
        .map(|i| FallbackCandidate {
            room_id: format!("!ok-{i}:hs"),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        })
        .collect();
    let (picked_small, incomplete_small) =
        select_fallback_candidates(small, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    assert_eq!(picked_small.len(), 3);
    assert!(!incomplete_small);

    // Fewer than cap, but one is in cooldown -> left_unqueried is true.
    let cooled = vec![
        FallbackCandidate {
            room_id: "!cool:hs".to_owned(),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!ok:hs".to_owned(),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        },
    ];
    let (picked_cooled, incomplete_cooled) =
        select_fallback_candidates(cooled, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    assert_eq!(picked_cooled.len(), 1);
    assert!(incomplete_cooled);

    // Unknown-count (0) rooms sort after known counts within their DM / non-DM tier.
    let unknown_order = vec![
        FallbackCandidate {
            room_id: "!unknown-group:hs".to_owned(),
            direct: false,
            members_count: 0,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!large-group:hs".to_owned(),
            direct: false,
            members_count: 400,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!small-group:hs".to_owned(),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!unknown-dm:hs".to_owned(),
            direct: true,
            members_count: 0,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!known-dm:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
    ];
    let (ordered, _) =
        select_fallback_candidates(unknown_order, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    let ordered_ids: Vec<&str> = ordered.iter().map(|c| c.room_id.as_str()).collect();
    assert_eq!(
        ordered_ids,
        [
            "!known-dm:hs",
            "!unknown-dm:hs",
            "!small-group:hs",
            "!large-group:hs",
            "!unknown-group:hs",
        ]
    );
}

#[test]
fn member_sync_cooldown_prunes_and_caps_entries() {
    let base = Instant::now();
    let cooldown = MemberSyncCooldown::default();
    cooldown.record_failure("!old:hs".to_owned(), base);
    assert!(cooldown.is_cooling_down("!old:hs", base + Duration::from_secs(10)));
    assert!(!cooldown.is_cooling_down("!old:hs", base + SHARED_ROOM_COOLDOWN));

    let later = base + SHARED_ROOM_COOLDOWN + Duration::from_secs(1);
    for i in 0..(SHARED_ROOM_COOLDOWN_CAP + 10) {
        cooldown.record_failure(format!("!r{i}:hs"), later + Duration::from_millis(i as u64));
    }
    let guard = cooldown.failed.lock().unwrap();
    assert!(!guard.contains_key("!old:hs"));
    assert_eq!(guard.len(), SHARED_ROOM_COOLDOWN_CAP);
}

#[test]
fn shared_room_checks_remembers_expires_caps_and_invalidates() {
    let base = Instant::now();
    let checks = SharedRoomChecks::default();
    let bob_member = MembershipCheck::Member {
        display_name: Some("Bob".to_owned()),
        avatar: None,
    };
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        bob_member.clone(),
        base,
        base,
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        base,
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        base,
    );

    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", base + Duration::from_secs(60)),
        Some(bob_member.clone())
    );
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", base + Duration::from_secs(60)),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", base + Duration::from_secs(60)),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(checks.get("!r2:hs", "@carol:hs", base), None);

    // Expires once SHARED_ROOM_CHECK_TTL has elapsed.
    assert_eq!(
        checks.get(
            "!r1:hs",
            "@bob:hs",
            base + SHARED_ROOM_CHECK_TTL - Duration::from_secs(1)
        ),
        Some(bob_member)
    );
    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", base + SHARED_ROOM_CHECK_TTL),
        None
    );

    // Targeted invalidation removes only the given (room, user).
    checks.remove_at("!r1:hs", "@bob:hs", base);
    assert_eq!(checks.get("!r1:hs", "@bob:hs", base), None);
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", base),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", base),
        Some(MembershipCheck::NotMember)
    );

    checks.remove_room_at("!r1:hs", base);
    assert_eq!(checks.get("!r1:hs", "@carol:hs", base), None);
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", base),
        Some(MembershipCheck::NotMember)
    );

    checks.clear_at(base);
    assert_eq!(checks.get("!r2:hs", "@bob:hs", base), None);

    // Cap enforcement: expired entries are pruned first, then oldest entry is evicted.
    let cap_checks = SharedRoomChecks::default();
    cap_checks.record(
        "!expired:hs".to_owned(),
        "@old:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        base,
    );
    let later = base + SHARED_ROOM_CHECK_TTL + Duration::from_secs(1);
    for i in 0..(SHARED_ROOM_CHECK_CAP + 5) {
        let t = later + Duration::from_millis(i as u64);
        cap_checks.record(
            format!("!r{i}:hs"),
            "@u:hs".to_owned(),
            MembershipCheck::NotMember,
            t,
            t,
        );
    }
    let newest = later + Duration::from_millis((SHARED_ROOM_CHECK_CAP + 4) as u64);
    assert_eq!(cap_checks.get("!expired:hs", "@old:hs", newest), None);
    assert_eq!(cap_checks.get("!r0:hs", "@u:hs", newest), None);
    assert_eq!(cap_checks.get("!r4:hs", "@u:hs", newest), None);
    assert_eq!(
        cap_checks.get("!r5:hs", "@u:hs", newest),
        Some(MembershipCheck::NotMember)
    );
    let state = cap_checks.0.lock().unwrap();
    assert!(!state.entries.contains_key("!expired:hs"));
    let total: usize = state.entries.values().map(HashMap::len).sum();
    assert_eq!(total, SHARED_ROOM_CHECK_CAP);
}

#[test]
fn shared_room_checks_refuses_answers_asked_before_invalidation_and_bounds_marks() {
    let base = Instant::now();
    let t1 = base + Duration::from_secs(1);
    let t2 = base + Duration::from_secs(2);
    let t3 = base + Duration::from_secs(3);

    // 1. Targeted remove_at: refuses (room, user) asked at or before invalidation;
    //    other user in same room, other room, and asks strictly after invalidation stand.
    let checks = SharedRoomChecks::default();
    checks.remove_at("!r1:hs", "@bob:hs", t2);
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t2,
        t3,
    );
    assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", t3),
        Some(MembershipCheck::NotMember)
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::Member {
            display_name: Some("Bob".to_owned()),
            avatar: None,
        },
        t3,
        t3,
    );
    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", t3),
        Some(MembershipCheck::Member {
            display_name: Some("Bob".to_owned()),
            avatar: None,
        })
    );

    // 2. remove_room_at: refuses every user in that room asked at or before invalidation;
    //    other rooms and queries strictly after invalidation stand.
    let checks = SharedRoomChecks::default();
    checks.remove_room_at("!r1:hs", t2);
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        t2,
        t3,
    );
    assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
    assert_eq!(checks.get("!r1:hs", "@carol:hs", t3), None);
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t3,
        t3,
    );
    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );

    // 3. clear_at counts for every room and user; queries strictly after clear_at stand.
    let checks = SharedRoomChecks::default();
    checks.clear_at(t2);
    checks.record(
        "!any1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    checks.record(
        "!any2:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        t2,
        t3,
    );
    assert_eq!(checks.get("!any1:hs", "@bob:hs", t3), None);
    assert_eq!(checks.get("!any2:hs", "@carol:hs", t3), None);
    checks.record(
        "!any1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t3,
        t3,
    );
    assert_eq!(
        checks.get("!any1:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );

    // 4. Answers already older than SHARED_ROOM_INVALIDATION_TTL are refused even without
    //    a live invalidation mark (guards against pruned marks).
    let checks = SharedRoomChecks::default();
    let too_late = base + SHARED_ROOM_INVALIDATION_TTL;
    checks.record(
        "!slow:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        too_late,
    );
    assert_eq!(checks.get("!slow:hs", "@bob:hs", too_late), None);

    // 5. Invalidation marks prune after SHARED_ROOM_INVALIDATION_TTL and stay bounded by
    //    SHARED_ROOM_INVALIDATION_CAP; evicted oldest marks raise cleared_at fail-closed.
    let checks = SharedRoomChecks::default();
    checks.remove_at("!expired:hs", "@old:hs", base);
    let later = base + SHARED_ROOM_INVALIDATION_TTL + Duration::from_secs(1);
    for i in 0..(SHARED_ROOM_INVALIDATION_CAP + 5) {
        let t = later + Duration::from_millis(i as u64);
        if i % 2 == 0 {
            checks.remove_room_at(&format!("!r{i}:hs"), t);
        } else {
            checks.remove_at(&format!("!r{i}:hs"), "@u:hs", t);
        }
    }
    let newest = later + Duration::from_millis((SHARED_ROOM_INVALIDATION_CAP + 4) as u64);
    {
        let state = checks.0.lock().unwrap();
        assert!(!state.user_invalidated.contains_key("!expired:hs"));
        assert_eq!(state.invalidation_count(), SHARED_ROOM_INVALIDATION_CAP);
        assert_eq!(state.cleared_at, Some(later + Duration::from_millis(4)));
    }
    // Evicted mark at later+4ms still blocks older asks fail-closed...
    checks.record(
        "!r4:hs".to_owned(),
        "@u:hs".to_owned(),
        MembershipCheck::NotMember,
        later + Duration::from_millis(4),
        newest,
    );
    assert_eq!(checks.get("!r4:hs", "@u:hs", newest), None);
    // ...while an un-invalidated room asked after later+4ms still stands.
    let after_evicted = later + Duration::from_millis(5);
    checks.record(
        "!fresh:hs".to_owned(),
        "@u:hs".to_owned(),
        MembershipCheck::NotMember,
        after_evicted,
        newest,
    );
    assert_eq!(
        checks.get("!fresh:hs", "@u:hs", newest),
        Some(MembershipCheck::NotMember)
    );
}

#[test]
fn note_members_invalidates_shared_room_checks_on_member_event_limited_sync_and_leave() {
    let now = Instant::now();
    let names = OwnRoomNames::default();
    let checks = SharedRoomChecks::default();
    let member_status = || MembershipCheck::Member {
        display_name: None,
        avatar: None,
    };
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        member_status(),
        now,
        now,
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        now,
        now,
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        member_status(),
        now,
        now,
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        now,
        now,
    );
    checks.record(
        "!left:hs".to_owned(),
        "@bob:hs".to_owned(),
        member_status(),
        now,
        now,
    );
    checks.record(
        "!left:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        now,
        now,
    );

    let message = serde_json::json!({
        "type": "m.room.message",
        "event_id": "$msg",
        "sender": "@carol:hs",
        "origin_server_ts": 1000,
        "content": { "msgtype": "m.text", "body": "hello" },
    });
    let mut rooms = RoomUpdates::default();
    rooms.joined.insert(
        "!r1:hs".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![
                    in_timeline(&member("@bob:hs", "$m1", Some("Bob"))),
                    in_timeline(&message),
                ],
                limited: false,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    rooms.joined.insert(
        "!r2:hs".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&message)],
                limited: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    rooms
        .left
        .insert("!left:hs".try_into().unwrap(), Default::default());

    let alice = <&UserId>::try_from(ALICE).unwrap();
    note_members(&rooms, Some(alice), &names, &checks, |_| {});

    assert_eq!(checks.get("!r1:hs", "@bob:hs", now), None);
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", now),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(checks.get("!r2:hs", "@bob:hs", now), None);
    assert_eq!(checks.get("!r2:hs", "@carol:hs", now), None);
    assert_eq!(checks.get("!left:hs", "@bob:hs", now), None);
    assert_eq!(checks.get("!left:hs", "@carol:hs", now), None);

    // Unrelated message alone preserves cached entries.
    let mut quiet = RoomUpdates::default();
    quiet.joined.insert(
        "!r1:hs".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&message)],
                limited: false,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    note_members(&quiet, Some(alice), &names, &checks, |_| {});
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", now),
        Some(MembershipCheck::NotMember)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn collect_shared_rooms_advances_across_popups_and_uses_single_state_for_unknown_counts() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::matrix::spaces::fake;

    let bob_joined_r00 = Arc::new(AtomicBool::new(false));
    let mut joined_rooms = serde_json::Map::new();
    for i in 0..15 {
        joined_rooms.insert(format!("!r{i:02}:localhost"), fake::joined(false, vec![]));
    }
    let flag = bob_joined_r00.clone();
    let server = fake::Server::answering(
        serde_json::json!({ "join": joined_rooms }),
        Box::new(move |req| {
            if req.method != "GET" || !req.path.contains("/state/m.room.member/") {
                return None;
            }
            if req.path
                == "/_matrix/client/v3/rooms/!r14:localhost/state/m.room.member/@bob:localhost"
            {
                Some(fake::Reply::Json(
                    r#"{"membership":"join","displayname":"Bob From State"}"#.to_owned(),
                ))
            } else if req.path
                == "/_matrix/client/v3/rooms/!r00:localhost/state/m.room.member/@bob:localhost"
                && flag.load(Ordering::SeqCst)
            {
                Some(fake::Reply::Json(
                    r#"{"membership":"join","displayname":"Bob Joined R00"}"#.to_owned(),
                ))
            } else {
                Some(fake::Reply::Status(
                    404,
                    r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                ))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let names = OwnRoomNames::default();
    let bob = <&UserId>::try_from("@bob:localhost").unwrap();
    let alice = <&UserId>::try_from(fake::ME).unwrap();

    let state_requests = || {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && r.path.contains("/state/m.room.member/"))
            .count()
    };
    let members_requests = || {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && r.path.ends_with("/members"))
            .count()
    };

    // Popup 1: first 12 rooms queried via single-state event, zero /members requests.
    let p1 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert!(p1.rooms.is_empty());
    assert!(p1.incomplete);
    assert_eq!(state_requests(), SHARED_ROOM_MAX_SYNCS);
    assert_eq!(members_requests(), 0);

    // Popup 2: advances past cached rooms to query the remaining 3, finding !r14:localhost.
    let p2 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert_eq!(
        p2.rooms
            .iter()
            .map(|r| r.room_id.as_str())
            .collect::<Vec<_>>(),
        ["!r14:localhost"]
    );
    assert!(!p2.incomplete);
    assert_eq!(p2.member_name.as_deref(), Some("Bob From State"));
    assert_eq!(state_requests(), 15);
    assert_eq!(members_requests(), 0);

    // Popup 3: all 15 rooms hit SharedRoomChecks with zero additional HTTP requests.
    let p3 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert_eq!(
        p3.rooms
            .iter()
            .map(|r| r.room_id.as_str())
            .collect::<Vec<_>>(),
        ["!r14:localhost"]
    );
    assert!(!p3.incomplete);
    assert_eq!(state_requests(), 15);
    assert_eq!(members_requests(), 0);

    // Bob joins !r00:localhost -> sync member event invalidates only (!r00:localhost, @bob:localhost).
    bob_joined_r00.store(true, Ordering::SeqCst);
    let mut updates = RoomUpdates::default();
    updates.joined.insert(
        "!r00:localhost".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&member(
                    bob.as_str(),
                    "$join-r00",
                    Some("Bob Joined R00"),
                ))],
                ..Default::default()
            },
            ..Default::default()
        },
    );
    note_members(&updates, Some(alice), &names, &checks, |_| {});

    // Popup 4: re-queries only !r00:localhost (1 request) and returns both shared rooms.
    let p4 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    let mut ids: Vec<&str> = p4.rooms.iter().map(|r| r.room_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["!r00:localhost", "!r14:localhost"]);
    assert!(!p4.incomplete);
    assert_eq!(state_requests(), 16);
    assert_eq!(members_requests(), 0);
}

/// The store can have somebody in a room that they have left. The server is asked, of as many
/// rooms at a time as for those that the store does not have them in, which go first; the
/// next look asks for the next ones. Where it does not say, the store's word stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_room_that_they_have_left_is_not_named() {
    const BOB: &str = "@bob:localhost";
    let bob = |membership: &str| serde_json::json!({ "membership": membership });
    let stored = || fake::state("m.room.member", BOB, bob("join"));
    let mut rooms = serde_json::Map::new();
    for i in 0..10 {
        rooms.insert(format!("!new{i}:localhost"), fake::joined(false, vec![]));
    }
    for name in ["left0", "left1", "silent", "still", "left2", "opened"] {
        let room = fake::joined(false, vec![stored()]);
        rooms.insert(format!("!{name}:localhost"), room);
    }
    let server = fake::Server::answering(
        serde_json::json!({ "join": rooms }),
        Box::new(move |request| {
            let (room, asked) = request.path.split_once("/state/m.room.member/")?;
            assert_eq!(asked, BOB);
            Some(match room.rsplit('/').next()? {
                "!still:localhost" => Reply::Json(bob("join").to_string()),
                "!left1:localhost" | "!left2:localhost" => Reply::Json(bob("leave").to_string()),
                "!silent:localhost" => {
                    let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                    Reply::Status(400, body.to_owned())
                }
                _ => {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    Reply::Status(404, body.to_owned())
                }
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let target = <&UserId>::try_from(BOB).unwrap();
    // The room that the details were opened from is looked up by itself.
    let opened = Some("!opened:localhost");
    for (look, asked, named) in [
        (1, 12, &["left2", "opened", "silent", "still"][..]),
        (2, 15, &["opened", "silent", "still"]),
        // (Whatever is wrong there, other people's looks do not suffer from it.)
        (3, 16, &["opened", "silent", "still"]),
    ] {
        let found = collect_shared_rooms(&client, &left, target, opened, &cooldown, &checks).await;
        let mut rooms: Vec<&str> = (found.rooms.iter())
            .map(|room| {
                room.room_id
                    .trim_matches('!')
                    .trim_end_matches(":localhost")
            })
            .collect();
        rooms.sort_unstable();
        assert_eq!(rooms, named, "look {look}");
        assert!(!found.incomplete, "look {look}");
        let requests = server.requests();
        let of_state = requests.iter().filter(|it| it.path.contains("/state/"));
        assert_eq!(of_state.count(), asked, "look {look}");
        for room in found.rooms {
            assert!(!cooldown.is_cooling_down(&room.room_id, Instant::now()));
        }
    }
}

/// Nobody asks the server in which rooms we are ourselves.
#[tokio::test(flavor = "multi_thread")]
async fn the_rooms_shared_with_oneself_are_known() {
    let ours = fake::state(
        "m.room.member",
        fake::ME,
        serde_json::json!({ "membership": "join" }),
    );
    let rooms = serde_json::json!({
        "!known:localhost": fake::joined(false, vec![ours]),
        "!not_loaded:localhost": fake::joined(false, vec![]),
        "!a_space:localhost": fake::joined(true, vec![]),
    });
    let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let me = <&UserId>::try_from(fake::ME).unwrap();
    let found = collect_shared_rooms(&client, &left, me, None, &cooldown, &checks).await;
    let mut rooms: Vec<&str> = found.rooms.iter().map(|it| it.room_id.as_str()).collect();
    rooms.sort_unstable();
    assert_eq!(rooms, ["!known:localhost", "!not_loaded:localhost"]);
    assert!(!found.incomplete);
    let requests = server.requests();
    assert!(!requests.iter().any(|it| it.path.contains("member")));
}

/// What somebody is called in a room that they have left is not what they are called.
#[tokio::test(flavor = "multi_thread")]
async fn the_name_from_a_room_that_they_have_left_is_not_used() {
    const BOB: &str = "@bob:localhost";
    let member = |membership: &str, name: &str| {
        serde_json::json!({
            "membership": membership, "displayname": name, "avatar_url": "mxc://localhost/bob",
        })
    };
    let was_there = fake::state("m.room.member", BOB, member("join", "Old Bob"));
    let is_there = fake::state("m.room.member", BOB, member("join", "Bob"));
    let rooms = serde_json::json!({
        "!a_left:localhost": fake::joined(false, vec![was_there]),
        "!still:localhost": fake::joined(false, vec![is_there]),
    });
    for (still, name) in [("join", Some("New Bob")), ("leave", None)] {
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, _) = request.path.split_once("/state/m.room.member/")?;
                let now = match room.rsplit('/').next()? {
                    "!still:localhost" => still,
                    _ => "leave",
                };
                Some(Reply::Json(member(now, "New Bob").to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let target = <&UserId>::try_from(BOB).unwrap();
        let found = collect_shared_rooms(&client, &left, target, None, &cooldown, &checks).await;
        assert_eq!(found.member_name.as_deref(), name, "{still}");
        // Nor is it where nothing else has a name: not as the server is asked, and not
        // while its answer is remembered.
        let names = OwnRoomNames::default();
        for checks in [SharedRoomChecks::default(), checks] {
            let look = fetch_user_profile(&client, &left, BOB, None, &names, &cooldown, &checks);
            let profile = look.await.unwrap();
            assert_eq!(profile.display_name.as_deref(), name, "{still}");
            assert_eq!(profile.avatar.is_some(), name.is_some(), "{still}");
        }
    }
}

/// The same once the store knows that they have left. But in the room that they are looked up
/// in, their messages have the name and the picture that they had there.
#[tokio::test(flavor = "multi_thread")]
async fn somebody_who_left_has_the_name_from_there_only_where_they_are_looked_up_there() {
    const BOB: &str = "@bob:localhost";
    const PICTURE: &str = "mxc://localhost/bob";
    for membership in ["leave", "ban"] {
        let gone = serde_json::json!({
            "membership": membership, "displayname": "Old Bob", "avatar_url": PICTURE,
        });
        let left_it = fake::state("m.room.member", BOB, gone);
        let rooms = serde_json::json!({
            "!a_left:localhost": fake::joined(false, vec![left_it]),
        });
        let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let names = OwnRoomNames::default();
        let cooldown = MemberSyncCooldown::default();
        for (room, known) in [(None, false), (Some("!a_left:localhost"), true)] {
            let checks = SharedRoomChecks::default();
            let look = fetch_user_profile(&client, &left, BOB, room, &names, &cooldown, &checks);
            let profile = look.await.unwrap();
            let name = known.then_some("Old Bob");
            assert_eq!(profile.display_name.as_deref(), name, "{membership}");
            let picture = known.then_some(PICTURE);
            assert_eq!(profile.avatar.as_deref(), picture, "{membership}");
        }
    }
}

/// Whoever the store has in a room is shown there soon, however long the server takes to say
/// so, too. Being slow is no fault: the next look asks it again. Rooms that nobody knows
/// about are waited for longer, and come first.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_server_does_not_hold_up_what_the_store_knows_of_shared_rooms() {
    const BOB: &str = "@bob:localhost";
    let member = |membership: &str| serde_json::json!({ "membership": membership });
    let stored = || fake::state("m.room.member", BOB, member("join"));
    let all: Vec<String> = (0..6).map(|n| format!("!stored{n}:localhost")).collect();
    for unknown in [0, 4] {
        let mut rooms = serde_json::Map::new();
        for room in &all {
            rooms.insert(room.clone(), fake::joined(false, vec![stored()]));
        }
        for n in 0..unknown {
            rooms.insert(format!("!new{n}:localhost"), fake::joined(false, vec![]));
        }
        let of_stored = Arc::new(tokio::sync::Semaphore::new(0));
        let held = of_stored.clone();
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, _) = request.path.split_once("/state/m.room.member/")?;
                Some(match room.rsplit('/').next()? {
                    // They have left this one, and are in the others.
                    "!stored0:localhost" => Reply::Held(held.clone(), member("leave").to_string()),
                    room if room.starts_with("!stored") => {
                        Reply::Held(held.clone(), member("join").to_string())
                    }
                    _ => Reply::Json(member("join").to_string()),
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let target = <&UserId>::try_from(BOB).unwrap();
        let asked = |room: &str| {
            let requests = server.requests();
            let of_room = |path: &str| path.contains("/state/") && path.contains(room);
            requests.iter().filter(|it| of_room(&it.path)).count()
        };
        let look = || async {
            let began = Instant::now();
            let found =
                collect_shared_rooms(&client, &left, target, None, &cooldown, &checks).await;
            let mut rooms: Vec<String> = found.rooms.into_iter().map(|room| room.room_id).collect();
            rooms.sort_unstable();
            assert!(!found.incomplete, "{unknown}");
            rooms.retain(|room| room.starts_with("!stored"));
            (rooms, began.elapsed())
        };

        let (rooms, took) = look().await;
        assert_eq!(rooms, all, "{unknown}");
        assert!(took < SHARED_ROOM_SYNC_TIMEOUT / 2, "{unknown}: {took:?}");
        assert_eq!(asked("!new"), unknown);
        // As many as are asked at a time; the others were not asked too late, for nobody.
        assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY, "{unknown}");

        // The server is quick again: the same rooms are asked about once more.
        of_stored.add_permits(100);
        let (rooms, _) = look().await;
        assert_eq!(rooms, all[1..], "{unknown}");
        assert_eq!(asked("!new"), unknown);
        assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY + all.len());
        // And now it is known.
        let (rooms, _) = look().await;
        assert_eq!(rooms, all[1..], "{unknown}");
        assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY + all.len());
    }
}

/// Rooms that nobody knows about may take all of the time that the others have. Those are not
/// asked about too late, and it is no failure of theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_room_that_was_not_asked_about_in_time_is_asked_about_at_the_next_look() {
    const BOB: &str = "@bob:localhost";
    let member = |membership: &str| serde_json::json!({ "membership": membership });
    let mut rooms = serde_json::Map::new();
    for n in 0..SHARED_ROOM_CONCURRENCY {
        rooms.insert(format!("!new{n}:localhost"), fake::joined(false, vec![]));
    }
    let stored = fake::state("m.room.member", BOB, member("join"));
    let room = fake::joined(false, vec![stored]);
    rooms.insert("!stored:localhost".to_owned(), room);
    let of_new = Arc::new(tokio::sync::Semaphore::new(0));
    let held = of_new.clone();
    let server = fake::Server::answering(
        serde_json::json!({ "join": rooms }),
        Box::new(move |request| {
            let (room, _) = request.path.split_once("/state/m.room.member/")?;
            Some(match room.rsplit('/').next()? {
                "!stored:localhost" => Reply::Json(member("leave").to_string()),
                _ => Reply::Held(held.clone(), member("join").to_string()),
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let target = <&UserId>::try_from(BOB).unwrap();
    let answers = async {
        tokio::time::sleep(SHARED_ROOM_STORED_TIMEOUT + Duration::from_millis(300)).await;
        of_new.add_permits(100);
    };
    let look = || collect_shared_rooms(&client, &left, target, None, &cooldown, &checks);
    let (first, ()) = tokio::join!(look(), answers);
    let second = look().await;
    for (found, named) in [(first, true), (second, false)] {
        assert!(!found.incomplete, "{named}");
        let rooms: Vec<&str> = found.rooms.iter().map(|it| it.room_id.as_str()).collect();
        assert_eq!(rooms.contains(&"!stored:localhost"), named, "{rooms:?}");
        let unknown = rooms.iter().filter(|it| it.starts_with("!new")).count();
        assert_eq!(unknown, SHARED_ROOM_CONCURRENCY);
    }
    let requests = server.requests();
    let of_stored = requests.iter().filter(|it| it.path.contains("!stored"));
    assert_eq!(of_stored.count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_user_profile_uses_shared_room_member_name_when_remote_profile_is_empty() {
    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!shared:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(|req| {
            if req.method == "GET" && req.path == "/_matrix/client/v3/profile/@bob:localhost" {
                Some(fake::Reply::Json("{}".to_owned()))
            } else if req.method == "GET"
                && req.path
                    == "/_matrix/client/v3/rooms/!shared:localhost/state/m.room.member/@bob:localhost"
            {
                Some(fake::Reply::Json(
                    r#"{"membership":"join","displayname":"Bob Shared"}"#.to_owned(),
                ))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let names = OwnRoomNames::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();

    let profile = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        None,
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert_eq!(profile.display_name.as_deref(), Some("Bob Shared"));
    assert!(
        profile
            .shared_rooms
            .iter()
            .any(|r| r.room_id == "!shared:localhost")
    );
    let state_requests = || {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && r.path.contains("/state/m.room.member/"))
            .count()
    };
    assert_eq!(state_requests(), 1);

    // Popup 2 hits SharedRoomChecks and still preserves the remembered display name.
    let profile2 = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        None,
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert_eq!(profile2.display_name.as_deref(), Some("Bob Shared"));
    assert!(
        profile2
            .shared_rooms
            .iter()
            .any(|r| r.room_id == "!shared:localhost")
    );
    assert_eq!(state_requests(), 1);
}

#[tokio::test]
async fn fetch_user_profile_excludes_joined_spaces_from_shared_rooms() {
    use crate::matrix::spaces::fake;

    let bob_member = serde_json::json!({
        "type": "m.room.member",
        "state_key": "@bob:localhost",
        "sender": "@bob:localhost",
        "event_id": "$bob_in_space",
        "origin_server_ts": 1,
        "content": { "membership": "join", "displayname": "Bob In Space" }
    });
    let server = fake::Server::answering(
        serde_json::json!({ "join": {
            "!space:localhost": fake::joined(true, vec![bob_member]),
            "!room:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(|req| {
            if req.method == "GET" && req.path == "/_matrix/client/v3/profile/@bob:localhost" {
                Some(fake::Reply::Json("{}".to_owned()))
            } else if req.method == "GET"
                && req.path
                    == "/_matrix/client/v3/rooms/!room:localhost/state/m.room.member/@bob:localhost"
            {
                Some(fake::Reply::Json(r#"{"membership":"join"}"#.to_owned()))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let names = OwnRoomNames::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();

    // M8 Pass 1: cached member in joined space contributes fallback display name,
    // while the space itself MUST NOT appear in shared_rooms.
    let profile = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        None,
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert_eq!(profile.display_name.as_deref(), Some("Bob In Space"));
    assert!(
        profile
            .shared_rooms
            .iter()
            .all(|r| r.room_id != "!space:localhost"),
        "joined space leaked into shared_rooms: {:?}",
        profile.shared_rooms
    );
    assert!(
        profile
            .shared_rooms
            .iter()
            .any(|r| r.room_id == "!room:localhost")
    );

    // M8 context_room_info: opening a member from Space Info (`room_id = Some("!space:localhost")`)
    // MUST also exclude the space from shared_rooms.
    let from_space = fetch_user_profile(
        &client,
        &left,
        "@bob:localhost",
        Some("!space:localhost"),
        &names,
        &cooldown,
        &checks,
    )
    .await
    .unwrap();
    assert!(
        from_space
            .shared_rooms
            .iter()
            .all(|r| r.room_id != "!space:localhost"),
        "context space leaked into shared_rooms: {:?}",
        from_space.shared_rooms
    );
}

/// What the details say of `user` in `room`.
pub(in crate::matrix) async fn profile_in(client: &Client, user: &str, room: &str) -> UserProfile {
    fetch_user_profile(
        client,
        &LeftRooms::default(),
        user,
        Some(room),
        &OwnRoomNames::default(),
        &MemberSyncCooldown::default(),
        &SharedRoomChecks::default(),
    )
    .await
    .unwrap()
}

/// The details of a person tell three things apart: what they are in the room, that they
/// are not in it, and that nobody could say.
#[tokio::test]
async fn the_details_tell_who_is_not_in_the_room_from_what_is_not_known() {
    use crate::matrix::spaces::fake;

    const PATH: &str = "/state/m.room.member/@bob:localhost";
    let bob = |membership: &str| {
        let content = serde_json::json!({ "membership": membership });
        fake::state("m.room.member", "@bob:localhost", content)
    };
    let server = fake::Server::answering(
        serde_json::json!({
            "join": {
                "!joined:localhost": fake::joined(false, vec![bob("join")]),
                "!banned:localhost": fake::joined(false, vec![bob("ban")]),
                "!removed:localhost": fake::joined(false, vec![bob("leave")]),
                "!never:localhost": fake::joined(false, vec![]),
                "!silent:localhost": fake::joined(false, vec![]),
            },
            "invite": { "!invited:localhost": fake::invited(false) },
            "leave": { "!left:localhost": fake::left(false) },
        }),
        Box::new(|request| match request.path.as_str() {
            "/_matrix/client/v3/profile/@bob:localhost" => {
                Some(fake::Reply::Json(r#"{"displayname":"Bob"}"#.to_owned()))
            }
            path if path.ends_with(PATH) && path.contains("!never:") => {
                let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                Some(fake::Reply::Status(404, body.to_owned()))
            }
            path if path.ends_with(PATH) && path.contains("!silent:") => {
                let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                Some(fake::Reply::Status(400, body.to_owned()))
            }
            _ => None,
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let told = async |room: &str| {
        let profile = profile_in(&client, "@bob:localhost", room).await;
        profile.room_member
    };
    for (room, banned) in [("!joined:localhost", false), ("!banned:localhost", true)] {
        let membership = told(room).await;
        let member = membership.member().expect("a member");
        assert_eq!(member.banned, banned, "{room}");
    }
    for room in [
        "!removed:localhost",
        "!never:localhost",
        "!invited:localhost",
        "!left:localhost",
    ] {
        assert!(told(room).await == Membership::Gone, "{room}");
    }
    for room in ["!silent:localhost", "!elsewhere:localhost"] {
        assert!(told(room).await == Membership::Unknown, "{room}");
    }
}

/// The store may have somebody as they were: the server says what they are now. Where it
/// does not answer, the store's word stands.
#[tokio::test]
async fn the_details_say_what_somebody_is_in_the_room_now() {
    use crate::matrix::spaces::fake;

    const BOB: &str = "@bob:localhost";
    // The store has bob as a member with level 0 in all of them.
    const ROOMS: [&str; 5] = [
        "!promoted:localhost",
        "!admin:localhost",
        "!banned:localhost",
        "!removed:localhost",
        "!silent:localhost",
    ];
    let levels = |bob: i64| serde_json::json!({ "users": { fake::ME: 100, BOB: bob } });
    let bob = |membership: &str| serde_json::json!({ "membership": membership });
    let stored = || {
        let bob = fake::state("m.room.member", BOB, bob("join"));
        let levels = fake::state("m.room.power_levels", "", levels(0));
        fake::joined(false, vec![bob, levels])
    };
    let rooms = ROOMS.map(|room| (room.to_owned(), stored()));
    let rooms: serde_json::Map<_, _> = rooms.into_iter().collect();
    let server = fake::Server::answering(
        serde_json::json!({ "join": rooms }),
        Box::new(move |request| {
            let (room, asked) = request.path.split_once("/state/")?;
            let (membership, level) = match room.rsplit('/').next()? {
                "!promoted:localhost" => ("join", 50),
                "!admin:localhost" => ("join", 100),
                "!banned:localhost" => ("ban", 0),
                "!removed:localhost" => ("leave", 0),
                _ => {
                    let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                    return Some(fake::Reply::Status(400, body.to_owned()));
                }
            };
            let content = match asked.starts_with("m.room.power_levels") {
                true => levels(level),
                false => bob(membership),
            };
            Some(fake::Reply::Json(content.to_string()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    // Their level and whether they are banned, how many admins there are, and whether the
    // room is one of those shared with them.
    for (room, member, admins, shared) in [
        ("!promoted:localhost", Some((50, false)), 1, true),
        ("!admin:localhost", Some((100, false)), 2, true),
        ("!banned:localhost", Some((0, true)), 1, false),
        ("!removed:localhost", None, 0, false),
        ("!silent:localhost", Some((0, false)), 1, true),
    ] {
        let profile = profile_in(&client, BOB, room).await;
        let told = profile.room_member.member();
        assert_eq!(told.map(|m| (m.power_level, m.banned)), member, "{room}");
        assert_eq!(profile.admin_count, admins, "{room}");
        let mut rooms = profile.shared_rooms.iter();
        assert_eq!(rooms.any(|one| one.room_id == room), shared, "{room}");
    }
}

/// Your picture and a room's are made ready by the same code: with the setting on they
/// go without their metadata, from memory as from the disk, and one that cannot be
/// cleaned does not go; with it off they go as they are.
#[tokio::test(flavor = "multi_thread")]
async fn an_avatar_goes_without_its_metadata_or_not_at_all() {
    use image::ImageFormat;

    use crate::matrix::spaces::fake;
    use crate::picture_metadata::tests::{full, tells};

    let server = fake::Server::start(serde_json::json!({ "join": {} })).await;
    let client = fake::client(&server).await;
    let scratch = crate::upload::tests::Scratch::new("avatar-metadata");
    let in_memory = |name: &str, bytes: &[u8]| Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: bytes.into(),
        video: None,
        small: None,
    };
    for format in [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::WebP,
        ImageFormat::Gif,
        ImageFormat::Bmp,
    ] {
        let face = full(format, 6);
        let path = scratch.file("face", &face);
        for source in [in_memory("face", &face), Source::Path(path)] {
            let ready = |metadata| prepare_avatar_upload(&client, source.clone(), metadata);
            let (mime, bytes) = ready(Metadata::Keep).await.unwrap();
            assert_eq!(mime.essence_str(), format.to_mime_type());
            assert!(bytes == face, "{format:?}");
            let (mime, bytes) = ready(Metadata::Remove).await.unwrap();
            assert_eq!(mime.essence_str(), format.to_mime_type());
            assert!(!tells(&bytes), "{format:?}");
            let clean = picture_metadata::clean("face", None, face.clone()).unwrap();
            assert!(bytes == clean, "{format:?}");
        }
    }
    // Read as a picture by its header, and damaged behind it.
    let mut damaged = full(ImageFormat::Png, 6);
    damaged.truncate(damaged.len() / 2);
    let path = scratch.file("damaged.png", &damaged);
    for source in [in_memory("damaged.png", &damaged), Source::Path(path)] {
        let ready = |metadata| prepare_avatar_upload(&client, source.clone(), metadata);
        assert!(ready(Metadata::Keep).await.unwrap().1 == damaged);
        assert_eq!(
            ready(Metadata::Remove).await.unwrap_err(),
            "Not sent, its metadata could not be removed: damaged.png. Turn off Remove \
             picture metadata to send it as it is"
        );
    }
    // A picture of a kind that is no avatar either way.
    for (name, _, bytes) in crate::upload::tests::uncleanable() {
        let path = scratch.file(name, &bytes);
        for source in [in_memory(name, &bytes), Source::Path(path)] {
            let refused = prepare_avatar_upload(&client, source, Metadata::Remove).await;
            assert!(refused.is_err(), "{name}");
        }
    }
}

/// Your avatar from bytes in memory (the browser's, web phase 2 step 8): bytes
/// that are no picture are refused by the worker too; a picture is set, the server
/// holds what was given, and it is removed again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn own_avatar_from_bytes_is_set_and_removed() {
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::ruma::events::room::MediaSource;

    use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
    use crate::paths::Paths;

    async fn next(
        events: &mut crate::matrix::MatrixEventRx,
        step: &str,
        mut pick: impl FnMut(MatrixEvent) -> Option<MatrixEvent>,
    ) -> MatrixEvent {
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => {
                        panic!("worker error: {err}")
                    }
                    other => {
                        if let Some(found) = pick(other) {
                            return found;
                        }
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {step}"))
    }
    let avatar_result = |e: MatrixEvent| {
        matches!(
            e,
            MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::Avatar,
                ..
            }
        )
        .then_some(e)
    };
    let bytes = |name: &str, data: &[u8]| Source::Bytes {
        name: name.to_owned(),
        mime: "image/png".to_owned(),
        data: data.into(),
        video: None,
        small: None,
    };

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-avatar-bytes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: username.clone(),
        password: password.clone().into(),
    });
    let before = match next(&mut events, "initial own profile", |e| {
        matches!(e, MatrixEvent::OwnProfile(_)).then_some(e)
    })
    .await
    {
        MatrixEvent::OwnProfile(profile) => profile.avatar,
        _ => unreachable!(),
    };

    // Called a picture, typed as one by the browser, and none: refused.
    handle.send(MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: bytes("me.png", b"no picture at all"),
    });
    let MatrixEvent::OwnProfileResult { result, .. } =
        next(&mut events, "refused avatar", avatar_result).await
    else {
        unreachable!()
    };
    assert_eq!(result.unwrap_err(), "me.png is not a supported image");

    let mut png = Vec::new();
    crate::images::demo_picture(40, 24)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    handle.send(MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: bytes("Pictures/me.png", &png),
    });
    let MatrixEvent::OwnProfileResult { result, .. } =
        next(&mut events, "set avatar", avatar_result).await
    else {
        unreachable!()
    };
    result.expect("set avatar from bytes");
    let MatrixEvent::OwnProfile(profile) = next(&mut events, "avatar synced", |e| {
        matches!(&e, MatrixEvent::OwnProfile(p) if p.avatar.is_some() && p.avatar != before)
            .then_some(e)
    })
    .await
    else {
        unreachable!()
    };
    // What the server holds is what was given.
    let mxc = profile.avatar.unwrap();
    let checker = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    checker
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat avatar test")
        .send()
        .await
        .unwrap();
    let request = MediaRequestParameters {
        source: MediaSource::Plain(OwnedMxcUri::from(mxc)),
        format: MediaFormat::File,
    };
    let held = checker.media().get_media_content(&request, false).await;
    let _ = checker.logout().await;

    handle.send(MatrixCmd::RemoveOwnAvatar);
    let removed = next(&mut events, "remove avatar", |e| {
        matches!(
            e,
            MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::RemoveAvatar,
                ..
            }
        )
        .then_some(e)
    })
    .await;
    handle.send(MatrixCmd::Logout);
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = events.recv().await {
            if matches!(event, MatrixEvent::NeedLogin { .. }) {
                break;
            }
        }
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(held.expect("the avatar could not be fetched"), png);
    let MatrixEvent::OwnProfileResult { result, .. } = removed else {
        unreachable!()
    };
    result.expect("remove avatar");
}

#[tokio::test]
#[ignore = "needs a local homeserver"]
async fn own_profile_room_name_avatar_and_user_info_sync() {
    use std::io::Cursor;
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::ruma::OwnedRoomId;

    use crate::format::Outgoing;
    use crate::matrix::{
        Answer, Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, VerifyCmd, spawn,
    };
    use crate::paths::Paths;

    async fn recv_until<T>(
        events: &mut crate::matrix::MatrixEventRx,
        step: &str,
        mut pick: impl FnMut(MatrixEvent) -> Option<T>,
    ) -> T {
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => {
                        panic!("worker error: {err}")
                    }
                    other => {
                        if let Some(found) = pick(other) {
                            return found;
                        }
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for server event: {step}"))
    }

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-people-srv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: username.clone(),
        password: password.clone().into(),
    });
    let own_id = recv_until(&mut events, "login", |e| match e {
        MatrixEvent::LoggedIn { user_id } => Some(user_id),
        _ => None,
    })
    .await;

    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat people test")
        .send()
        .await
        .unwrap();
    let bob_id = bob.user_id().unwrap().to_string();

    // Wait for initial profile sync so our subsequent updates have a clean baseline.
    let _ = recv_until(&mut events, "initial own profile", |e| match e {
        MatrixEvent::OwnProfile(p) => Some(p),
        _ => None,
    })
    .await;

    // What a failed run must still take down: its room, which would keep bob and us in it
    // (later runs' shared-room look-ups would meet it, and past the bounded fallback
    // they are incomplete).
    let mut created: Option<String> = None;
    let cleanup_login = (homeserver.clone(), username.clone(), password.clone());
    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        let global_name = format!("Alice People {tag}");

        // 1. Set global display name and verify sync + plain-client lookup.
        handle.send(MatrixCmd::SetOwnDisplayName {
            name: Some(global_name.clone()),
        });
        recv_until(&mut events, "set display name result", |e| match e {
            MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::DisplayName,
                result,
            } => {
                result.expect("set display name");
                Some(())
            }
            _ => None,
        })
        .await;
        recv_until(&mut events, "global display name synced", |e| match e {
            MatrixEvent::OwnProfile(p) if p.display_name.as_deref() == Some(&global_name) => {
                Some(())
            }
            _ => None,
        })
        .await;

        // 2. Upload avatar picture, observe it from another account, then remove it.
        let mut png_bytes = Vec::new();
        crate::images::demo_picture(32, 20)
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        let avatar_path = root.join("avatar.png");
        std::fs::write(&avatar_path, &png_bytes).unwrap();
        handle.send(MatrixCmd::SetOwnAvatar {
            metadata: Metadata::Keep,
            source: Source::Path(avatar_path),
        });
        recv_until(&mut events, "set avatar result", |e| match e {
            MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::Avatar,
                result,
            } => {
                result.expect("set avatar");
                Some(())
            }
            _ => None,
        })
        .await;
        let uploaded_avatar = recv_until(&mut events, "avatar mxc synced", |e| match e {
            MatrixEvent::OwnProfile(p) => p.avatar,
            _ => None,
        })
        .await;
        let own_uid = UserId::parse(&own_id).unwrap();
        let bob_seen = bob.account().fetch_user_profile_of(&own_uid).await.unwrap();
        let (seen_name, seen_avatar) = extract_profile(&bob_seen);
        assert_eq!(seen_name.as_deref(), Some(global_name.as_str()));
        assert_eq!(seen_avatar.as_deref(), Some(uploaded_avatar.as_str()));

        handle.send(MatrixCmd::RemoveOwnAvatar);
        recv_until(&mut events, "remove avatar result", |e| match e {
            MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::RemoveAvatar,
                result,
            } => {
                result.expect("remove avatar");
                Some(())
            }
            _ => None,
        })
        .await;
        recv_until(&mut events, "avatar removal synced", |e| match e {
            MatrixEvent::OwnProfile(p) if p.avatar.is_none() => Some(()),
            _ => None,
        })
        .await;

        // 3. Create a shared room, join Bob, test per-room display name + timeline live updates.
        handle.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat people {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        }));
        let room_id = recv_until(&mut events, "create room", |e| match e {
            MatrixEvent::Manage(ManageEvent::Opened { request: 1, result }) => {
                Some(result.unwrap())
            }
            _ => None,
        })
        .await;
        created = Some(room_id.clone());
        handle.send(MatrixCmd::Manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        }));
        recv_until(&mut events, "invite bob", |e| match e {
            MatrixEvent::Manage(ManageEvent::Invited {
                change: Change::Invite,
                result,
                ..
            }) => {
                result.expect("invite bob");
                Some(())
            }
            _ => None,
        })
        .await;
        let parsed_room = matrix_sdk::ruma::RoomId::parse(&room_id).unwrap();
        bob.join_room_by_id(&parsed_room).await.unwrap();

        // Wait until room details include Bob as joined.
        loop {
            handle.send(MatrixCmd::Manage(ManageCmd::Info {
                room_id: room_id.clone(),
            }));
            let details = recv_until(&mut events, "room info poll bob", |e| match e {
                MatrixEvent::Manage(ManageEvent::Info {
                    room_id: r,
                    result: Ok(d),
                }) if r == room_id => Some(*d),
                _ => None,
            })
            .await;
            if details
                .members
                .iter()
                .any(|m| m.user_id == bob_id && !m.invited)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        // Set per-room name, send message, open room timeline -> message shows per-room name.
        let room_nick = format!("Alice Room {tag}");
        handle.send(MatrixCmd::Manage(ManageCmd::SetOwnName {
            room_id: room_id.clone(),
            name: Some(room_nick.clone()),
        }));
        recv_until(&mut events, "set room own name", |e| match e {
            MatrixEvent::Manage(ManageEvent::Done {
                change: Change::OwnName,
                result,
                ..
            }) => {
                result.expect("set room own name");
                Some(())
            }
            _ => None,
        })
        .await;
        recv_until(&mut events, "room own name in OwnProfile", |e| match e {
            MatrixEvent::OwnProfile(p)
                if p.effective_display_name(Some(&room_id)) == Some(room_nick.as_str()) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;

        handle.send(MatrixCmd::Manage(ManageCmd::Info {
            room_id: room_id.clone(),
        }));
        // Room info is a live view: an update worked out just before the name was set can
        // still arrive after it; the next one has the name.
        let info = recv_until(&mut events, "room info after SetOwnName", |e| match e {
            MatrixEvent::Manage(ManageEvent::Info {
                room_id: r,
                result: Ok(d),
            }) if r == room_id
                && !d.members_loading
                && d.own_display_name.as_deref() == Some(room_nick.as_str()) =>
            {
                Some(*d)
            }
            _ => None,
        })
        .await;
        assert!(info.members.iter().any(|m| m.own && m.name == room_nick));

        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: Outgoing::Text {
                plain: "hi under room nick".into(),
                html: None,
                mentions: None,
            },
            reply_to: None,
        });
        recv_until(
            &mut events,
            "timeline message under room nick",
            |e| match e {
                MatrixEvent::Timeline {
                    room_id: r,
                    messages,
                    ..
                } if r == room_id
                    && messages.iter().any(|m| {
                        m.own && m.body.contains("hi under room nick") && m.sender == room_nick
                    }) =>
                {
                    Some(())
                }
                _ => None,
            },
        )
        .await;

        // Clear per-room name -> timeline live-refreshes back to global display name.
        handle.send(MatrixCmd::Manage(ManageCmd::SetOwnName {
            room_id: room_id.clone(),
            name: None,
        }));
        recv_until(&mut events, "clear room own name", |e| match e {
            MatrixEvent::Manage(ManageEvent::Done {
                change: Change::OwnName,
                result,
                ..
            }) => {
                result.expect("clear room own name");
                Some(())
            }
            _ => None,
        })
        .await;
        recv_until(
            &mut events,
            "timeline message reverted to global name",
            |e| match e {
                MatrixEvent::Timeline {
                    room_id: r,
                    messages,
                    ..
                } if r == room_id
                    && messages.iter().any(|m| {
                        m.own && m.body.contains("hi under room nick") && m.sender == global_name
                    }) =>
                {
                    Some(())
                }
                _ => None,
            },
        )
        .await;

        // A name in the room given on another device of ours: it comes only through the
        // sync, as a member event of ours (`follow_members`), and the details, our entry
        // in the member list and our messages take it.
        let elsewhere = format!("Alice Elsewhere {tag}");
        let other = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        other
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat people test")
            .send()
            .await
            .unwrap();
        let mut renamed = RoomMemberEventContent::new(MembershipState::Join);
        renamed.displayname = Some(elsewhere.clone());
        other
            .send(
                matrix_sdk::ruma::api::client::state::send_state_event::v3::Request::new(
                    parsed_room.clone(),
                    &*own_uid,
                    &renamed,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let _ = other.logout().await;
        // Both, in either order: our messages are shown anew as soon as the name is
        // noted, the details after a look at the room.
        let (mut info, mut messages_renamed) = (None, false);
        while info.is_none() || !messages_renamed {
            let seen = recv_until(
                &mut events,
                "the name from elsewhere in the room info and the timeline",
                |e| match e {
                    MatrixEvent::Manage(ManageEvent::Info {
                        room_id: r,
                        result: Ok(d),
                    }) if r == room_id
                        && !d.members_loading
                        && d.own_display_name.as_deref() == Some(elsewhere.as_str()) =>
                    {
                        Some(Some(*d))
                    }
                    MatrixEvent::Timeline {
                        room_id: r,
                        messages,
                        ..
                    } if r == room_id
                        && messages.iter().any(|m| {
                            m.own && m.body.contains("hi under room nick") && m.sender == elsewhere
                        }) =>
                    {
                        Some(None)
                    }
                    _ => None,
                },
            )
            .await;
            match seen {
                Some(details) => info = Some(details),
                None => messages_renamed = true,
            }
        }
        let info = info.expect("room info with the name from elsewhere");
        assert!(info.members.iter().any(|m| m.own && m.name == elsewhere));

        // 4. FetchUserProfile returns Bob's shared room + room member details.
        handle.send(MatrixCmd::FetchUserProfile {
            request: 42,
            user_id: bob_id.clone(),
            room_id: Some(room_id.clone()),
        });
        let profile = recv_until(&mut events, "fetch bob profile", |e| match e {
            MatrixEvent::UserProfile {
                request: 42,
                result,
            } => Some(result.unwrap()),
            _ => None,
        })
        .await;
        assert_eq!(profile.user_id, bob_id);
        assert!(profile.shared_rooms.iter().any(|r| r.room_id == room_id));
        assert!(
            profile
                .room_member
                .member()
                .is_some_and(|m| m.user_id == bob_id)
        );

        // 5. Verify action initiates a cross-user verification request cleanly.
        handle.send(MatrixCmd::Verification(VerifyCmd::RequestUser {
            user_id: bob_id.clone(),
        }));
        let flow = recv_until(&mut events, "verification event for bob", |e| match e {
            MatrixEvent::Verification(v) if !v.own && v.peer == bob_id => Some(v.flow),
            _ => None,
        })
        .await;
        handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
            flow,
            answer: Answer::Cancel,
        }));

        // 6. Fresh session without opening the room still discovers shared_rooms via bounded fallback.
        handle.send(MatrixCmd::Logout);
        recv_until(&mut events, "logout session 1", |e| match e {
            MatrixEvent::NeedLogin { .. } => Some(()),
            _ => None,
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}

        let paths2 = Paths {
            config_dir: root.join("config2"),
            data_dir: root.join("data2"),
            log_dir: root.join("log2"),
            runtime_dir: root.join("run2"),
            profile: "it2".into(),
        };
        paths2.create_dirs().unwrap();
        let (handle2, mut events2) = spawn(paths2);
        handle2.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        recv_until(&mut events2, "login session 2", |e| match e {
            MatrixEvent::LoggedIn { .. } => Some(()),
            _ => None,
        })
        .await;
        recv_until(&mut events2, "room list sees shared room", |e| match e {
            MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => Some(()),
            _ => None,
        })
        .await;
        // Each look-up checks at most SHARED_ROOM_MAX_SYNCS rooms whose members are not
        // loaded and says when it stopped short; small rooms keep their member lists, and
        // fallback membership answers are remembered in SharedRoomChecks, so asking again
        // advances past already-checked rooms. The test accounts collect joined rooms over
        // runs, so a second or third ask can be needed.
        let mut seen = Vec::new();
        let mut found = false;
        for request in 43..46 {
            handle2.send(MatrixCmd::FetchUserProfile {
                request,
                user_id: bob_id.clone(),
                room_id: None,
            });
            let profile2 =
                recv_until(
                    &mut events2,
                    "fetch bob profile in fresh session",
                    |e| match e {
                        MatrixEvent::UserProfile { request: r, result } if r == request => {
                            Some(result.unwrap())
                        }
                        _ => None,
                    },
                )
                .await;
            found = profile2.shared_rooms.iter().any(|r| r.room_id == room_id);
            seen.push((
                profile2.shared_rooms.len(),
                profile2.shared_rooms_incomplete,
            ));
            if found || !profile2.shared_rooms_incomplete {
                break;
            }
        }
        // Shown when the test fails: what each ask found (no ids).
        assert!(
            found,
            "fresh session, (shared, incomplete) per ask: {seen:?}"
        );

        // Clean up.
        let _ = bob.get_room(&parsed_room).unwrap().leave().await;
        let _ = bob.logout().await;
        handle2.send(MatrixCmd::SetOwnDisplayName { name: None });
        let _ = recv_until(&mut events2, "cleanup clear display name", |e| match e {
            MatrixEvent::OwnProfileResult {
                what: OwnProfileAction::DisplayName,
                ..
            } => Some(()),
            _ => None,
        })
        .await;
        handle2.send(MatrixCmd::Manage(ManageCmd::Leave {
            room_id: room_id.clone(),
        }));
        let _ = recv_until(&mut events2, "cleanup leave room", |e| match e {
            MatrixEvent::Manage(_) => Some(()),
            _ => None,
        })
        .await;
        handle2.send(MatrixCmd::Logout);
        recv_until(&mut events2, "cleanup logout", |e| match e {
            MatrixEvent::NeedLogin { .. } => Some(()),
            _ => None,
        })
        .await;
        handle2.send(MatrixCmd::Shutdown);
        while events2.recv().await.is_some() {}
    })
    .catch_unwind()
    .await;

    if let Err(payload) = outcome {
        if let Some(room_id) = created
            .as_deref()
            .and_then(|r| OwnedRoomId::try_from(r).ok())
        {
            if let Some(room) = bob.get_room(&room_id) {
                let _ = room.leave().await;
            }
            let (homeserver, username, password) = cleanup_login;
            if let Ok(alice) = Client::builder().homeserver_url(&homeserver).build().await
                && alice
                    .matrix_auth()
                    .login_username(&username, &password)
                    .initial_device_display_name("matrix-rat people test clean-up")
                    .send()
                    .await
                    .is_ok()
            {
                if let Ok(room) = alice.join_room_by_id(&room_id).await {
                    let _ = room.leave().await;
                    let _ = room.forget().await;
                }
                let _ = alice.logout().await;
            }
        }
        let _ = bob.logout().await;
        let _ = std::fs::remove_dir_all(&root);
        std::panic::resume_unwind(payload);
    }
    let _ = std::fs::remove_dir_all(root);
}

/// The window of the own profile waits for the answer to the change it asked for.
#[tokio::test]
async fn a_change_of_the_own_profile_that_panics_is_answered_as_that_change() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut people = People::start(
        client,
        tx,
        Arc::new(watch::channel(0).0),
        OwnRoomNames::default(),
        LeftRooms::default(),
        Door::default(),
    );
    for what in [
        OwnProfileAction::DisplayName,
        OwnProfileAction::Avatar,
        OwnProfileAction::RemoveAvatar,
    ] {
        people.change_own(what.clone(), "Could not do that.", async {
            panic!("a secret name")
        });
        let answer = async {
            loop {
                if let MatrixEvent::OwnProfileResult { what, result } = rx.recv().await.unwrap() {
                    return (what, result);
                }
            }
        };
        let answer = tokio::time::timeout(Duration::from_secs(20), answer).await;
        assert_eq!(
            answer.expect("not answered"),
            (what, Err("Could not do that.".to_owned()))
        );
    }
    people.stop();
}
