//! Against a homeserver, through the worker (`--ignored`): summaries, archives and the gallery of
//! rooms that hold more than the app has loaded, or that a flood of messages comes into meanwhile.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::ruma::UserId;

use super::{Joined, answer, bodies, joined_room};
use crate::collect::{self, Span};
use crate::matrix::MatrixEvent;
use crate::matrix::collect::{
    ARCHIVE_EVENTS, CollectCmd, CollectEvent, MIN_PAGE, UNREAD_EVENTS, UnreadText,
};
use crate::time::Zone;

// The texts in order, a run of consecutive numbers of one kind written as a range
// ("flood-7-012..=015, flood-7-003"), so a failure shows the whole shape.
fn runs(got: &[String]) -> String {
    let split = |text: &str| {
        let (kind, number) = text.rsplit_once('-')?;
        Some((kind.to_owned(), number.parse::<usize>().ok()?, number.len()))
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < got.len() {
        let Some((kind, first, width)) = split(&got[i]) else {
            out.push(got[i].clone());
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < got.len()
            && split(&got[j]).is_some_and(|(k, n, _)| k == kind && n == first + (j - i))
        {
            j += 1;
        }
        out.push(if j - i > 1 {
            format!("{kind}-{first:0width$}..={}", first + (j - i - 1))
        } else {
            got[i].clone()
        });
        i = j;
    }
    out.join(", ")
}

// What the probe saw in the last collection: the timeline before
// `without_repeats`, and the SDK's event cache.
fn seen() -> String {
    let seen = crate::matrix::collect::probe::SEEN.lock().unwrap().clone();
    let Some((timeline, cache)) = seen else {
        return "the probe saw nothing".to_owned();
    };
    let repeated = {
        let mut met = std::collections::HashSet::new();
        timeline
            .iter()
            .filter(|text| !text.starts_with(['(', '|']) && !met.insert(*text))
            .count()
    };
    format!(
        "timeline ({} items, {repeated} repeated): [{}]; event cache ({} events): [{}]",
        timeline.len(),
        runs(&timeline),
        cache.len(),
        runs(&cache),
    )
}

fn shape(unread: &UnreadText) -> String {
    let got = bodies(unread);
    format!(
        "known={}, messages={}, cut={}, all=[{}]",
        unread.known,
        unread.messages,
        unread.cut,
        runs(&got),
    )
}

/// Against a real homeserver, through the worker, with two accounts: the test
/// account (ours) and a second one that writes. In a fresh room of theirs:
///
/// 1. "What is loaded now" of an open room that shows more than a timeline of
///    its own starts with: the archive holds every message the app holds.
/// 2. With a known read position, what is unread is exactly what came after it.
/// 3. With more unread than a summary holds: the newest unread, cut, where the
///    read position is still among what the SDK holds; otherwise the answer says
///    that it is not known what is unread, and holds only the newest asked for.
///
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass cargo test -- --ignored`
/// (the second account: `MATRIX_RAT_TEST_USER2` and `MATRIX_RAT_TEST_PASSWORD2`,
/// by default bob and bobpass). The third part sends several hundred messages.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn an_open_room_is_archived_whole_and_unread_is_what_came_after_reading_or_not_known() {
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::MatrixCmd;
    use crate::model::MsgKind;

    let Joined {
        handle,
        mut events,
        other,
        other_room,
        room_id,
        room_name,
        root,
        run,
    } = joined_room("archive").await;
    let within = Duration::from_secs;

    let say = |body: String| {
        let other_room = other_room.clone();
        async move {
            other_room
                .send(RoomMessageEventContent::text_plain(body))
                .await
                .expect("message of the second user");
        }
    };
    // What is unread, asked again until `done` accepts it (our sync may be behind
    // what the other one just sent).
    async fn unread_until(
        handle: &crate::matrix::MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        first_request: u64,
        newest: usize,
        done: impl Fn(&UnreadText) -> bool,
    ) -> Result<UnreadText, String> {
        let mut last = String::new();
        for attempt in 0..30 {
            let request = first_request + attempt;
            handle.send(MatrixCmd::Collect(CollectCmd::Unread {
                request,
                room_id: room_id.to_owned(),
                from: None,
                newest,
            }));
            let CollectEvent::Unread { result, .. } = answer(events, request).await else {
                panic!("not the answer to what is unread");
            };
            let unread = result.expect("what is unread");
            if done(&unread) {
                return Ok(unread);
            }
            last = shape(&unread);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(last)
    }
    // The newest texts of `room` in the server's order (`/messages`, oldest first), to
    // set beside ours when they disagree.
    async fn server_order(room: &matrix_sdk::Room, newest: u32) -> String {
        let mut options = matrix_sdk::room::MessagesOptions::backward();
        options.limit = newest.into();
        let Ok(page) = room.messages(options).await else {
            return "the server's order could not be read".to_owned();
        };
        let mut got: Vec<String> = page
            .chunk
            .iter()
            .filter_map(|event| {
                let matrix_sdk::ruma::events::AnySyncTimelineEvent::MessageLike(
                    matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomMessage(
                        matrix_sdk::ruma::events::SyncMessageLikeEvent::Original(message),
                    ),
                ) = event.raw().deserialize().ok()?
                else {
                    return None;
                };
                Some(message.content.body().to_owned())
            })
            .collect();
        got.reverse();
        runs(&got)
    }

    // 1. More messages than a fresh timeline shows, all of them on our screen.
    let early: Vec<String> = (0..30).map(|n| format!("early-{run}-{n:02}")).collect();
    for body in &early {
        say(body.clone()).await;
    }
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    let shown = async {
        loop {
            let MatrixEvent::Timeline {
                messages,
                generation: 1,
                ..
            } = events.recv().await.expect("worker stopped")
            else {
                continue;
            };
            let has = |body: &String| messages.iter().any(|m| &m.body == body);
            if early.iter().all(has) {
                return messages
                    .iter()
                    .filter(|m| m.kind != MsgKind::ReadMarker)
                    .count();
            }
            // Not all of them yet: older ones are asked for, as the app does
            // when one scrolls up.
            if has(&early[29]) {
                handle.send(MatrixCmd::Paginate {
                    room_id: room_id.clone(),
                    generation: 1,
                });
            }
        }
    };
    let held = tokio::time::timeout(within(60), shown)
        .await
        .expect("the open room shows all the messages");
    assert!(held >= 30, "{held}");
    let out = root.join("archives");
    handle.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 1,
        room_id: room_id.clone(),
        span: Span::Loaded,
        to: crate::files::SaveTo::Dir(out.clone()),
        room_name: room_name.clone(),
        file_name: crate::archive::file_name(&room_name, Zone::Local.now().date()),
    }));
    let CollectEvent::Archived { result, .. } = answer(&mut events, 1).await else {
        panic!("not the answer to an archive");
    };
    let archived = result.expect("the archive is written");
    let crate::files::Saved::Path(path) = &archived.saved else {
        panic!("expected Saved::Path, got {:?}", archived.saved);
    };
    assert!(path.starts_with(&out));
    assert!(archived.messages >= 30, "{}", archived.messages);
    let text = std::fs::read_to_string(path).expect("the archive");
    for body in &early {
        assert!(text.contains(body.as_str()), "{body} is not in the archive");
    }
    assert_eq!(archived.cut, None);

    // 2. We read everything; then three more come.
    handle.send(MatrixCmd::MarkRead {
        room_id: room_id.clone(),
        public: false,
    });
    // Reading is not answered: give it the time to reach the server, or what
    // comes next would be read along with the rest.
    tokio::time::sleep(within(2)).await;
    let news: Vec<String> = (0..3).map(|n| format!("news-{run}-{n}")).collect();
    for body in &news {
        say(body.clone()).await;
    }
    let unread = unread_until(&handle, &mut events, &room_id, 100, 50, |unread| {
        unread.known && unread.messages >= 3
    })
    .await
    .unwrap_or_else(|last| panic!("what is unread never came to the news; last: {last}"));
    let info = shape(&unread);
    assert_eq!(bodies(&unread), news, "exactly what was not read ({info})");
    assert_eq!(unread.messages, news.len(), "unread count ({info})");
    assert!(!unread.cut, "unread should not be cut ({info})");

    // 3. So many more that the newest ones alone fill a summary. Whether the place
    // where we stopped reading is still among what the SDK holds depends on its
    // cache (an open room keeps what sync brought; `RoomEventCache` reloads stored
    // chunks whole, 128 events, whatever page was asked for), so either answer may
    // come, and each must be the truth:
    // - the place was found: exactly the newest unread, cut to `SUMMARY_MESSAGES`;
    // - it was not: that is said, and only the newest asked for are given.
    // What must never come is "known" with a place guessed among the flood.
    // (The unknown answer is pinned without a server by the tests of `unread_text`.)
    const STORE_CHUNK: usize = 128;
    let many = UNREAD_EVENTS + STORE_CHUNK + usize::from(MIN_PAGE) + 20;
    let flood: Vec<String> = (0..many).map(|n| format!("flood-{run}-{n:03}")).collect();
    for body in &flood {
        say(body.clone()).await;
    }
    let unread = match unread_until(&handle, &mut events, &room_id, 200, 7, |unread| {
        unread.text.trim_end().ends_with(flood[many - 1].as_str())
    })
    .await
    {
        Ok(unread) => unread,
        Err(last) => panic!(
            "what is unread never ended with the newest of the flood; last: {last}; \
             the server's newest 40: {}",
            server_order(&other_room, 40).await
        ),
    };
    let info = format!("{}; {}", shape(&unread), seen());
    if unread.known {
        let newest = &flood[many - collect::SUMMARY_MESSAGES..];
        assert!(unread.cut, "more is unread than a summary holds ({info})");
        assert_eq!(
            unread.messages,
            collect::SUMMARY_MESSAGES,
            "a full summary ({info})"
        );
        assert_eq!(bodies(&unread), newest, "the newest unread ({info})");
    } else {
        let newest = &flood[many - 7..];
        assert!(!unread.cut, "newest slice should not be cut ({info})");
        assert_eq!(unread.messages, newest.len(), "message count ({info})");
        assert_eq!(bodies(&unread), newest, "newest bodies ({info})");
    }

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// While a flood comes in, each collection opens a timeline as sync brings more:
/// a timeline that held messages twice then, a copy even after newer ones, is what
/// [`without_repeats`](crate::matrix::collect::without_repeats) is a net for. What is
/// collected is each message once, in the order sent.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn while_a_flood_comes_in_what_is_collected_is_in_order_and_once() {
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::MatrixCmd;

    let Joined {
        handle,
        mut events,
        other,
        other_room,
        room_id,
        root,
        run,
        ..
    } = joined_room("flood").await;
    // The ids of what was sent, in order: each collection starts a little before the
    // newest, so it loads little and many fit into the flood.
    let sent = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let say = |room: matrix_sdk::Room, body: String| async move {
        room.send(RoomMessageEventContent::text_plain(body))
            .await
            .expect("message of the second user")
            .response
            .event_id
            .to_string()
    };
    let first = say(other_room.clone(), format!("storm-{run}-start")).await;
    const STORM: usize = 1500;
    let flood = tokio::spawn({
        let (room, sent) = (other_room.clone(), sent.clone());
        async move {
            for n in 0..STORM {
                let id = say(room.clone(), format!("storm-{run}-{n:03}")).await;
                sent.lock().unwrap().push(id);
            }
        }
    });
    let prefix = format!("storm-{run}-");
    let mut collections = 0;
    for request in 1000.. {
        let flooding = !flood.is_finished();
        // Every other one from the very first: that one pages back through what the
        // event cache keeps on disk while sync brings more.
        let from = {
            let sent = sent.lock().unwrap();
            sent.len()
                .checked_sub(40)
                .filter(|_| request % 2 == 0)
                .map_or_else(|| first.clone(), |at| sent[at].clone())
        };
        handle.send(MatrixCmd::Collect(CollectCmd::Unread {
            request,
            room_id: room_id.clone(),
            from: Some(from),
            newest: 50,
        }));
        let CollectEvent::Unread { result, .. } = answer(&mut events, request).await else {
            panic!("not the answer to what is unread");
        };
        let unread = result.expect("what is unread");
        collections += 1;
        let numbers: Vec<usize> = bodies(&unread)
            .iter()
            .filter_map(|body| body.strip_prefix(&prefix)?.parse().ok())
            .collect();
        assert!(
            numbers.windows(2).all(|pair| pair[0] < pair[1]),
            "collection {collections} holds a message twice or out of order: {}; {}",
            shape(&unread),
            seen()
        );
        if !flooding {
            break;
        }
    }
    flood.await.expect("the flood was sent");
    // The worker's sync and store stop before their folder goes.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// Against a real homeserver, through the worker, as `/catchup N` asks: in a fresh
/// room of a second account,
///
/// 1. more messages than asked for, all of them read: the last N are exactly the
///    newest N, oldest first;
/// 2. three more, unread: the last N are the newest N, read or not, and collecting
///    them moved no read marker (what is unread is still exactly those three);
/// 3. more asked for than the room has: all of it, and that the room has no more.
///
/// Run as the first server test here; it sends some 70 messages.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn the_last_messages_are_the_newest_ones_read_or_not_and_move_no_read_marker() {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::{MatrixCmd, MatrixHandle, RoomCategory, spawn};

    const ASKED: usize = 40;
    let var = |name: &str| std::env::var(name).ok();
    let homeserver =
        var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
    let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
    let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());
    let run = std::process::id();
    let within = Duration::from_secs;

    let other = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client");
    other
        .matrix_auth()
        .login_username(&other_name, &other_password)
        .initial_device_display_name("matrix-rat collect test")
        .send()
        .await
        .expect("login of the second user");
    other
        .sync_once(SyncSettings::default())
        .await
        .expect("sync");

    let root = std::env::temp_dir().join(format!("matrix-rat-collect-last-{run}"));
    let _ = std::fs::remove_dir_all(&root);
    let paths = crate::paths::Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let logged_in = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::LoggedIn { user_id } => return user_id,
                _ => {}
            }
        }
    };
    let own_id = tokio::time::timeout(within(30), logged_in)
        .await
        .expect("login in time");

    // A room of the other's, without encryption, that we are invited to and join.
    let mut create = CreateRoom::new();
    create.invite = vec![UserId::parse(&own_id).expect("a user id")];
    create.name = Some(format!("collect last test {run}"));
    let other_room = other.create_room(create).await.expect("room");
    let room_id = other_room.room_id().to_string();
    let joined = async {
        let mut asked = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => match rooms.iter().find(|room| room.id == room_id) {
                    Some(room) if room.category == RoomCategory::Invite => {
                        if !asked {
                            asked = true;
                            handle.send(MatrixCmd::Join {
                                room_id: room_id.clone(),
                            });
                        }
                    }
                    Some(_) => return,
                    None => {}
                },
                _ => {}
            }
        }
    };
    tokio::time::timeout(within(60), joined)
        .await
        .expect("the invitation arrives and is accepted");

    let say = |body: String| {
        let other_room = other_room.clone();
        async move {
            other_room
                .send(RoomMessageEventContent::text_plain(body))
                .await
                .expect("message of the second user");
        }
    };
    // The answer to a collection, whatever else the worker says meanwhile.
    async fn answer(
        events: &mut crate::matrix::MatrixEventRx,
        request: u64,
    ) -> Result<UnreadText, String> {
        let wait = async {
            loop {
                let MatrixEvent::Collect(event) = events.recv().await.expect("worker stopped")
                else {
                    continue;
                };
                match event {
                    CollectEvent::Unread {
                        request: of,
                        result,
                    } if of == request => return result,
                    CollectEvent::Unread { .. }
                    | CollectEvent::Archived { .. }
                    | CollectEvent::Progress { .. }
                    | CollectEvent::Gallery { .. }
                    | CollectEvent::GalleryDone { .. } => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(120), wait)
            .await
            .expect("the collection is answered")
    }
    // The texts of our test's lines, oldest first (not the lines of the room's
    // creation, which come with the start of the room).
    fn bodies(text: &UnreadText, run: u32) -> Vec<String> {
        text.text
            .lines()
            .filter_map(|line| line.rsplit(": ").next())
            .filter(|body| body.contains(&format!("-{run}-")))
            .map(str::to_owned)
            .collect()
    }
    // `command` asked again until `done` accepts the answer: our sync may be
    // behind what the other one just sent.
    async fn until(
        handle: &MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
        first_request: u64,
        command: impl Fn(u64) -> CollectCmd,
        done: impl Fn(&UnreadText) -> bool,
    ) -> UnreadText {
        let mut last = None;
        for attempt in 0..30 {
            let request = first_request + attempt;
            handle.send(MatrixCmd::Collect(command(request)));
            let text = answer(events, request).await.expect("the text");
            if done(&text) {
                return text;
            }
            last = Some(format!("{text:?}"));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        panic!("the answer never came to what was expected; last: {last:?}");
    }
    let last = |count: usize| {
        let room_id = room_id.clone();
        move |request| CollectCmd::Last {
            request,
            room_id: room_id.clone(),
            count,
        }
    };

    // Our joining is in our view before the other says anything: else it can reach our
    // timeline after their messages, and count as one of the last lines asked for. It
    // is the one joining after our invitation, whatever the names are.
    until(&handle, &mut events, 900, last(20), |text| {
        let lines: Vec<&str> = text.text.lines().collect();
        lines
            .iter()
            .position(|line| line.contains(" was invited by "))
            .is_some_and(|at| {
                lines[at + 1..]
                    .iter()
                    .any(|line| line.ends_with(" joined)"))
            })
    })
    .await;

    // 1. More than asked for (and than a fresh timeline holds); all of them read.
    let said: Vec<String> = (0..ASKED + 25)
        .map(|n| format!("said-{run}-{n:02}"))
        .collect();
    for body in &said {
        say(body.clone()).await;
    }
    let newest = said.last().cloned().unwrap();
    until(&handle, &mut events, 1, last(ASKED), |text| {
        bodies(text, run).last() == Some(&newest)
    })
    .await;
    handle.send(MatrixCmd::MarkRead {
        room_id: room_id.clone(),
        public: false,
    });
    // Reading is not answered: give it the time to reach the server.
    tokio::time::sleep(within(2)).await;
    let text = until(&handle, &mut events, 100, last(ASKED), |_| true).await;
    assert_eq!(bodies(&text, run), said[said.len() - ASKED..], "{text:?}");
    assert_eq!(text.messages, ASKED, "{text:?}");
    assert!(
        !text.cut && !text.known && text.stopped.is_none(),
        "{text:?}"
    );

    // 2. Three more, unread: the last N, read or not; and then what is unread is
    // still exactly the three.
    let news: Vec<String> = (0..3).map(|n| format!("news-{run}-{n}")).collect();
    for body in &news {
        say(body.clone()).await;
    }
    let text = until(&handle, &mut events, 200, last(ASKED), |text| {
        bodies(text, run).last() == news.last()
    })
    .await;
    let mut expected = said[said.len() - (ASKED - news.len())..].to_vec();
    expected.extend(news.iter().cloned());
    assert_eq!(bodies(&text, run), expected, "{text:?}");
    assert_eq!(text.messages, ASKED, "{text:?}");
    let room = room_id.clone();
    let unread = until(
        &handle,
        &mut events,
        300,
        move |request| CollectCmd::Unread {
            request,
            room_id: room.clone(),
            from: None,
            newest: 50,
        },
        |unread| unread.known && unread.messages >= news.len(),
    )
    .await;
    assert_eq!(bodies(&unread, run), news, "{unread:?}");
    assert_eq!(unread.messages, news.len(), "{unread:?}");

    // 3. More asked for than the room has: all of it, back to its start.
    let text = until(
        &handle,
        &mut events,
        400,
        last(collect::SUMMARY_MESSAGES),
        |_| true,
    )
    .await;
    let mut all = said.clone();
    all.extend(news.iter().cloned());
    assert_eq!(bodies(&text, run), all, "{text:?}");
    assert!(text.messages < collect::SUMMARY_MESSAGES, "{text:?}");
    assert!(text.messages >= all.len(), "{text:?}");
    assert!(!text.cut && text.stopped.is_none(), "{text:?}");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// Archives a room into memory ([`crate::files::SaveTo::Download`]) against the
/// dev homeserver and checks the returned Markdown bytes, filename and type.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_is_written_into_bytes() {
    use crate::matrix::MatrixCmd;
    use crate::model::MsgKind;

    let Joined {
        handle,
        mut events,
        other,
        other_room,
        room_id,
        room_name,
        root,
        run,
    } = joined_room("archive-bytes").await;

    let sent: Vec<String> = (0..5).map(|n| format!("mem-{run}-{n}")).collect();
    for body in &sent {
        other_room
            .send(
                matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(
                    body.clone(),
                ),
            )
            .await
            .unwrap();
    }
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    let shown = async {
        loop {
            let MatrixEvent::Timeline {
                messages,
                generation: 1,
                ..
            } = events.recv().await.expect("worker stopped")
            else {
                continue;
            };
            if sent
                .iter()
                .all(|body| messages.iter().any(|m| &m.body == body))
            {
                return messages
                    .iter()
                    .filter(|m| m.kind != MsgKind::ReadMarker)
                    .count();
            }
        }
    };
    let held = tokio::time::timeout(Duration::from_secs(60), shown)
        .await
        .expect("the open room shows all the messages");
    assert!(held >= sent.len(), "{held}");

    handle.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 1,
        room_id: room_id.clone(),
        span: Span::Loaded,
        to: crate::files::SaveTo::Download,
        room_name: room_name.clone(),
        file_name: crate::archive::file_name_with_time(&room_name, Zone::Local.now().datetime()),
    }));
    let CollectEvent::Archived { result, .. } = answer(&mut events, 1).await else {
        panic!("not the answer to an archive");
    };
    let archived = result.expect("the archive is written into bytes");
    assert!(archived.messages >= sent.len(), "{}", archived.messages);
    assert_eq!(archived.cut, None);
    let crate::files::Saved::Bytes { name, mime, data } = archived.saved else {
        panic!("expected Saved::Bytes, got {:?}", archived.saved);
    };
    assert!(name.ends_with(".md"), "{name}");
    assert_eq!(mime, "text/markdown");
    let text = String::from_utf8(data.to_vec()).expect("archive is UTF-8 Markdown");
    assert!(text.contains(&room_name), "{text}");
    for body in &sent {
        assert!(text.contains(body.as_str()), "{body} is not in the archive");
    }

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// Archiving `Span::Everything` on an open room must emit ZERO `MatrixEvent::Timeline`
/// updates for that room and must not grow the room's loaded `RoomEventCache` slice.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_does_not_grow_open_room_timeline() {
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::MatrixCmd;
    use crate::model::MsgKind;

    let Joined {
        handle,
        mut events,
        other,
        other_room,
        room_id,
        room_name,
        root,
        run,
    } = joined_room("no-grow").await;

    const TOTAL: usize = 160;
    for n in 0..TOTAL {
        other_room
            .send(RoomMessageEventContent::text_plain(format!(
                "nogrow-{run}-{n:03}"
            )))
            .await
            .unwrap();
    }
    let newest = format!("nogrow-{run}-{:03}", TOTAL - 1);

    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    let initial_len = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let MatrixEvent::Timeline {
                messages,
                generation: 1,
                ..
            } = events.recv().await.expect("worker stopped")
                && messages.iter().any(|m| m.body == newest)
            {
                return messages
                    .iter()
                    .filter(|m| m.kind != MsgKind::ReadMarker)
                    .count();
            }
        }
    })
    .await
    .expect("open room initial timeline");
    assert!(
        initial_len < TOTAL,
        "initial window should be smaller than {TOTAL}, got {initial_len}"
    );
    // Drain any settling timeline update before starting archive.
    tokio::time::sleep(Duration::from_millis(500)).await;
    while events.try_recv().is_ok() {}

    // Archive `Span::Loaded` before `Span::Everything`.
    handle.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 1,
        room_id: room_id.clone(),
        span: Span::Loaded,
        to: crate::files::SaveTo::Download,
        room_name: room_name.clone(),
        file_name: crate::archive::file_name_with_time(&room_name, Zone::Local.now().datetime()),
    }));
    let CollectEvent::Archived { result, .. } = answer(&mut events, 1).await else {
        panic!("expected Archived for Span::Loaded before");
    };
    let loaded_before = result.expect("loaded before").messages;

    // Now archive `Span::Everything` and count EVERY MatrixEvent::Timeline arriving!
    handle.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 2,
        room_id: room_id.clone(),
        span: Span::Everything,
        to: crate::files::SaveTo::Download,
        room_name: room_name.clone(),
        file_name: crate::archive::file_name_with_time(&room_name, Zone::Local.now().datetime()),
    }));
    let mut timeline_updates_during_archive = 0usize;
    let archived_all = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline { generation: 1, .. } => {
                    timeline_updates_during_archive += 1;
                }
                MatrixEvent::Collect(CollectEvent::Archived { request: 2, result }) => {
                    return result.expect("Span::Everything archive");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("Span::Everything finished");
    assert!(
        archived_all.messages >= TOTAL,
        "expected >= {TOTAL}, got {}",
        archived_all.messages
    );
    assert_eq!(
        timeline_updates_during_archive, 0,
        "open room received timeline updates while archiving!"
    );

    // `Span::Loaded` AFTER `Span::Everything` must stay at `loaded_before`.
    handle.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 3,
        room_id: room_id.clone(),
        span: Span::Loaded,
        to: crate::files::SaveTo::Download,
        room_name: room_name.clone(),
        file_name: crate::archive::file_name_with_time(&room_name, Zone::Local.now().datetime()),
    }));
    let CollectEvent::Archived { result, .. } = answer(&mut events, 3).await else {
        panic!("expected Archived for Span::Loaded after");
    };
    let loaded_after = result.expect("loaded after").messages;
    assert_eq!(
        loaded_after, loaded_before,
        "RoomEventCache grew from {loaded_before} to {loaded_after}!"
    );

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

/// The gallery's walk against a real homeserver, through the worker, in a fresh
/// room: a picture, a video and a file sent there long before the newest messages
/// (the file edited, another picture deleted) are found newest first, each once,
/// the file with its new name and the video, a bridge's GIF, with its type and mark,
/// and the walk ends at the room's start. Walking back past what the open room shows
/// puts nothing into its timeline.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn the_gallery_finds_pictures_videos_and_files_newest_first() {
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::message::{
        FileMessageEventContent, ImageMessageEventContent, MessageType, ReplacementMetadata,
        RoomMessageEventContent,
    };

    use crate::gallery::{Found, Kind};
    use crate::matrix::MatrixCmd;

    let Joined {
        handle,
        mut events,
        other,
        other_room,
        room_id,
        root,
        run,
        ..
    } = joined_room("gallery").await;
    let mxc = |name: &str| OwnedMxcUri::from(format!("mxc://example.org/{name}-{run}"));
    let send = |content: RoomMessageEventContent| {
        let room = other_room.clone();
        async move {
            room.send(content)
                .await
                .expect("a message of the second user")
                .response
                .event_id
        }
    };
    let picture = format!("picture-{run}.png");
    let video = format!("video-{run}.mp4");
    let draft = format!("draft-{run}.pdf");
    let file = format!("final-{run}.pdf");
    send(RoomMessageEventContent::new(MessageType::Image(
        ImageMessageEventContent::plain(picture.clone(), mxc("picture")),
    )))
    .await;
    // As a bridge sends a GIF: with a mark that ruma's content does not hold.
    let gif = serde_json::json!({
        "msgtype": "m.video", "body": video, "url": mxc("video"),
        "info": { "mimetype": "video/mp4", "fi.mau.gif": true },
    });
    other_room
        .send_raw("m.room.message", gif)
        .await
        .expect("the video of the second user");
    let deleted = send(RoomMessageEventContent::new(MessageType::Image(
        ImageMessageEventContent::plain(format!("deleted-{run}.png"), mxc("deleted")),
    )))
    .await;
    other_room
        .redact(&deleted, None, None)
        .await
        .expect("the deletion");
    let first = send(RoomMessageEventContent::new(MessageType::File(
        FileMessageEventContent::plain(draft, mxc("draft")),
    )))
    .await;
    send(
        RoomMessageEventContent::new(MessageType::File(FileMessageEventContent::plain(
            file.clone(),
            mxc("final"),
        )))
        .make_replacement(ReplacementMetadata::new(first, None)),
    )
    .await;
    // More than the open room shows at first and than one page holds.
    const TEXTS: usize = 150;
    for n in 0..TEXTS {
        send(RoomMessageEventContent::text_plain(format!(
            "gallery-{run}-{n:03}"
        )))
        .await;
    }
    let newest = format!("gallery-{run}-{:03}", TEXTS - 1);

    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let MatrixEvent::Timeline {
                messages,
                generation: 1,
                ..
            } = events.recv().await.expect("worker stopped")
                && messages.iter().any(|m| m.body == newest)
            {
                return;
            }
        }
    })
    .await
    .expect("the open room's timeline");
    tokio::time::sleep(Duration::from_millis(500)).await;
    while events.try_recv().is_ok() {}

    handle.send(MatrixCmd::Collect(CollectCmd::Gallery {
        request: 1,
        room_id: room_id.clone(),
        from: None,
        most: ARCHIVE_EVENTS,
        memory: None,
    }));
    let mut found = Found::default();
    let mut pages = 0usize;
    let mut timeline_updates = 0usize;
    let end = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline { generation: 1, .. } => timeline_updates += 1,
                MatrixEvent::Collect(CollectEvent::Gallery {
                    request: 1,
                    found: page,
                    gone,
                    ..
                }) => {
                    pages += 1;
                    found.merge(page, &gone);
                }
                MatrixEvent::Collect(CollectEvent::GalleryDone {
                    request: 1, end, ..
                }) => {
                    return end;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the walk ends");
    let listed: Vec<(Kind, &str)> = found
        .items()
        .iter()
        .map(|item| (item.kind, item.name.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            (Kind::File, file.as_str()),
            (Kind::Video, video.as_str()),
            (Kind::Picture, picture.as_str()),
        ]
    );
    let gif = found.items()[1].file.as_ref().expect("the video's file");
    assert_eq!(gif.mime.as_deref(), Some("video/mp4"));
    assert!(gif.gif_loop, "the bridge's mark");
    assert_eq!(end.cut, None, "back to the room's start");
    assert!(pages >= 2, "page by page: {pages}");
    assert_eq!(
        timeline_updates, 0,
        "the open room's timeline got what the walk loaded"
    );

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = other.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
