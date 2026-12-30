use std::time::Duration;

use matrix_sdk::ruma::RoomId;
use matrix_sdk::{Client, Room};
use serde_json::{Value, json};

use super::{
    STATE_FETCH_TIMEOUT, load_global_stable_packs, load_room_packs, place_rescued,
    room_stable_packs,
};
use crate::matrix::emotes::tests::assert_tame;
use crate::matrix::emotes::{EmotePack, MAX_PACKS};
use crate::matrix::left::LeftRooms;

/// A client in "!packs:localhost" ("Cheese room") with these stable packs, of which it
/// has switched on `enabled`.
async fn with_stable_packs(packs: Vec<Value>, enabled: &[&str]) -> (Client, Room) {
    use crate::matrix::spaces::fake;

    const ROOM: &str = "!packs:localhost";
    let mut state = packs;
    state.push(fake::state(
        "m.room.name",
        "",
        json!({ "name": "Cheese room" }),
    ));
    let keys: serde_json::Map<String, Value> = enabled
        .iter()
        .map(|key| ((*key).to_owned(), json!({})))
        .collect();
    let sync = json!({
        "next_batch": "s1",
        "rooms": { "join": { ROOM: fake::joined(false, state) } },
        "account_data": { "events": [{
            "type": "m.image_pack.rooms",
            "content": { "rooms": { ROOM: keys, "!elsewhere:localhost": { "": {} } } },
        }] },
    })
    .to_string();
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            let syncs = request.path.ends_with("/sync");
            syncs.then(|| fake::Reply::Json(sync.clone()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.get_room(&RoomId::parse(ROOM).unwrap()).unwrap();
    (client, room)
}

#[tokio::test]
async fn the_packs_of_the_room_info_and_those_switched_on_are_read_alike() {
    use crate::matrix::spaces::fake;

    let pack = |key: &str, content: Value| fake::state("m.room.image_pack", key, content);
    let good = json!({ "url": "mxc://example.org/a" });
    let mut redacted = pack("redacted", json!({}));
    redacted["unsigned"] = json!({ "redacted_because": {
        "type": "m.room.redaction", "sender": fake::ME, "event_id": "$gone",
        "origin_server_ts": 1, "content": {}, "redacts": "$pack",
    } });
    let packs = vec![
        pack(
            "named",
            json!({
                "pack": { "display_name": "Cats", "usage": ["emoticon"] },
                "images": { "a": good, "b": good },
            }),
        ),
        pack("nameless", json!({ "images": { "a": good } })),
        // The SDK's type refuses these two.
        pack(
            "broken",
            json!({
                "pack": { "display_name": "Dogs" },
                "images": { "a": good, "b": {}, "c": { "url": "mxc://example.org/c", "body": 7 } },
            }),
        ),
        pack(
            "broken nameless",
            json!({ "images": { "a": good, "b": {} } }),
        ),
        pack("off", json!({ "images": { "a": good } })),
        pack("broken off", json!({ "images": { "a": good, "b": {} } })),
        // No packs.
        pack("deleted", json!({})),
        pack("empty", json!({ "images": {} })),
        pack(&"k".repeat(256), json!({ "images": { "a": good } })),
        redacted,
    ];
    let on = [
        "named",
        "nameless",
        "broken",
        "broken nameless",
        "deleted",
        "empty",
    ];
    let (client, room) = with_stable_packs(packs, &on).await;

    let info: Vec<_> = room_stable_packs(&room)
        .await
        .into_iter()
        .map(|p| {
            (
                p.state_key,
                p.name,
                p.emojis,
                p.stickers,
                p.is_enabled_globally,
            )
        })
        .collect();
    let shown = |key: &str, name: &str, emojis, stickers, on| {
        (key.to_owned(), name.to_owned(), emojis, stickers, on)
    };
    assert_eq!(
        info,
        [
            shown("broken", "Dogs", 2, 2, true),
            shown("broken nameless", "Cheese room", 1, 1, true),
            shown("broken off", "Cheese room", 1, 1, false),
            shown("named", "Cats", 2, 0, true),
            shown("nameless", "Cheese room", 1, 1, true),
            shown("off", "Cheese room", 1, 1, false),
        ]
    );

    let switched_on = load_global_stable_packs(&client, &LeftRooms::default()).await;
    let of_info: Vec<_> = info.into_iter().filter(|(.., on)| *on).collect();
    let of_global: Vec<_> = switched_on
        .iter()
        .map(|p| {
            assert_tame(p);
            let (room_id, key) = p.global_target().unwrap();
            assert_eq!(p.id, format!("{room_id}|{key}"));
            assert_eq!(room_id, room.room_id().as_str());
            shown(
                key,
                &p.name,
                p.emojis.len(),
                p.stickers.len(),
                p.is_enabled_globally,
            )
        })
        .collect();
    assert_eq!(of_global, of_info);

    // Nothing of a room left here.
    let left = LeftRooms::default();
    left.mark(room.room_id());
    assert!(load_global_stable_packs(&client, &left).await.is_empty());
}

/// The older packs of a room are asked for one by one; one that does not come leaves
/// the others alone.
#[tokio::test]
async fn an_older_pack_that_the_server_does_not_give_is_left_out() {
    use crate::matrix::spaces::fake::{self, Reply};

    const ROOM: &str = "!packs:localhost";
    const ASKS: &str = "/rooms/!packs:localhost/state/im.ponies.room_emotes/";
    let room = json!({ "join": { ROOM: fake::joined(false, Vec::new()) } });
    let asked = |server: &fake::Server| -> Vec<String> {
        let requests = server.requests().into_iter();
        requests
            .filter_map(|r| Some(r.path.split_once(ASKS)?.1.to_owned()))
            .collect()
    };
    let error = |status: u16, code: &str| {
        Reply::Status(status, json!({ "errcode": code, "error": "" }).to_string())
    };
    let answers = [
        ("", error(404, "M_NOT_FOUND")),
        ("forbidden", error(403, "M_FORBIDDEN")),
        ("odd", Reply::Json("[7]".to_owned())),
        (
            "there",
            Reply::Json(json!({ "images": { "a": { "url": "mxc://x/a" } } }).to_string()),
        ),
    ];
    let listed: Vec<String> = answers[1..].iter().map(|(k, _)| (*k).to_owned()).collect();
    let keys: Vec<String> = answers.iter().map(|(k, _)| (*k).to_owned()).collect();
    let server = fake::Server::answering(
        room.clone(),
        Box::new(move |request| {
            let (_, key) = request.path.split_once(ASKS)?;
            let (_, answer) = answers.iter().find(|(known, _)| *known == key)?;
            Some(answer.clone())
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let packs = load_room_packs(&client, &left, ROOM, &listed).await;
    let found: Vec<_> = packs.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(found, ["there"]);
    assert_eq!(asked(&server), keys, "each once, in this order");

    // A server that says nothing costs each pack its own time, no more.
    let server = fake::Server::answering(
        room,
        Box::new(|request| request.path.contains(ASKS).then_some(Reply::Never)),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    // Nothing answers from here on: the clock goes straight to the next limit.
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    assert!(
        load_room_packs(&client, &left, ROOM, &listed)
            .await
            .is_empty()
    );
    let limits = STATE_FETCH_TIMEOUT * u32::try_from(keys.len()).unwrap();
    assert!(began.elapsed() >= limits);
    assert!(began.elapsed() < limits + Duration::from_secs(1));
}

/// A room left in this session can look joined again (a sync answer that was on its
/// way brings it back so; see `super::left`): its packs are not asked for.
#[tokio::test]
async fn the_packs_of_a_room_left_here_are_not_asked_for() {
    use crate::matrix::left::testing::Server;
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!packs:localhost");
    let server = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    };
    let seen = server.seen.clone();
    let client = server.client().await;
    let asked = || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|path| path.contains("/state/"))
    };
    let left = LeftRooms::default();
    left.mark(room);
    seen.lock().unwrap().clear();
    let packs = load_room_packs(&client, &left, room.as_str(), &[]).await;
    assert!(packs.is_empty());
    assert!(!asked(), "nothing is asked about a room left here");
    // Not left: the usual legacy pack is asked for (never m.room.image_pack).
    load_room_packs(&client, &LeftRooms::default(), room.as_str(), &[]).await;
    assert!(asked());
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|path| !path.contains("m.room.image_pack")),
        "legacy loader must not fetch m.room.image_pack: {:?}",
        seen.lock().unwrap()
    );
}

#[test]
fn a_rooms_late_pack_goes_before_its_spaces_packs() {
    let pack = |room: &str, key: &str, enabled: bool| EmotePack {
        id: format!("{room}|{key}"),
        room_id: Some(room.to_owned()),
        state_key: Some(key.to_owned()),
        is_enabled_globally: enabled,
        ..EmotePack::default()
    };
    let ids = |packs: &[EmotePack]| packs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let room = "!room:example.org";

    // The race: the space's pack was in the store, the room's own came a moment later.
    let mut out = vec![pack("!space:example.org", "", false)];
    place_rescued(&mut out, vec![pack(room, "late", false)], room);
    assert_eq!(ids(&out), ["!room:example.org|late", "!space:example.org|"]);

    // Globally enabled packs stay first, the room's others before its late ones.
    let mut out = vec![
        pack("!other:example.org", "fav", true),
        pack(room, "a", false),
        pack("!space:example.org", "", false),
    ];
    place_rescued(&mut out, vec![pack(room, "b", false)], room);
    assert_eq!(
        ids(&out),
        [
            "!other:example.org|fav",
            "!room:example.org|a",
            "!room:example.org|b",
            "!space:example.org|"
        ]
    );

    // Nothing else listed: they simply follow.
    let mut out = vec![pack(room, "a", false)];
    place_rescued(&mut out, vec![pack(room, "b", false)], room);
    assert_eq!(ids(&out), ["!room:example.org|a", "!room:example.org|b"]);

    // The cap holds.
    let mut out: Vec<EmotePack> = (0..MAX_PACKS - 1)
        .map(|i| pack("!space:example.org", &i.to_string(), false))
        .collect();
    place_rescued(
        &mut out,
        vec![pack(room, "a", false), pack(room, "b", false)],
        room,
    );
    assert_eq!(out.len(), MAX_PACKS);
    assert_eq!(out[0].id, "!room:example.org|a");
}
