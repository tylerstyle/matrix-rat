//! Against a homeserver (`--ignored`): an archive put together from the events alone is, byte for
//! byte, the one that the SDK's own timeline would give. And how long one of 5,000 messages takes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::Room;
use tokio::sync::watch;

use super::{markdown_bytes, register_and_login_test_user, temp, write, write_bytes};
use crate::archive::Stamp;
use crate::collect::Span;
use crate::matrix::collect::{
    ARCHIVE_EVENTS, Archived, Items, OLDEST, Progress, apply_diffs, archive, event_key, load,
    member_names, messages_of, open, read_marker_item, undecryptable, without_repeats,
};
use crate::matrix::direct::Door;
use crate::matrix::safety::IgnoredSet;
use crate::time::Instant;

fn event_count(items: &Items) -> usize {
    items
        .iter()
        .filter(|item| item.as_event().is_some())
        .count()
}

/// Whether what is loaded reaches back beyond `since` (milliseconds since 1970): the
/// oldest few events were all sent before it. One event alone does not say so: the
/// time is the sender's server's word, and a forged old one must not end an archive
/// of the last days early.
fn reaches_before(items: &Items, since: u64) -> bool {
    let mut oldest = items
        .iter()
        .filter_map(|item| item.as_event())
        .take(OLDEST)
        .peekable();
    oldest.peek().is_some() && oldest.all(|event| u64::from(event.timestamp().get()) < since)
}

/// An archive by way of the SDK's own timeline (`TimelineFocus::Live`), written by the
/// same writer. `archive_option_a_matches_legacy_timeline_byte_for_byte` holds our own
/// reading of the events against it, so that a change of the SDK's rules shows.
#[allow(clippy::too_many_arguments)]
async fn archive_via_legacy_timeline(
    room: &Room,
    span: Span,
    held: usize,
    to: crate::files::SaveTo,
    room_name: String,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
    now: crate::archive::Stamp,
) -> Result<Archived> {
    let timeline = open(&Door::default(), room).await?;
    let since = span.since(u64::try_from(now.at.timestamp().as_millisecond()).unwrap_or(0));
    let (items, cut) = load(&timeline, ARCHIVE_EVENTS, progress, |items| match span {
        Span::Loaded => event_count(items) >= held,
        Span::Days(_) => since.is_some_and(|since| reaches_before(items, since)),
        Span::Everything => false,
    })
    .await;
    let items = without_repeats(items, event_key, undecryptable, read_marker_item);
    progress.tell(event_count(&items));
    let own = room.own_user_id().to_owned();
    let ignored = ignored.borrow().clone();
    let members = member_names(room).await;
    let stop = Arc::new(AtomicBool::new(false));
    let (saved, count, cut) = match to {
        crate::files::SaveTo::Dir(dir) => {
            let name = crate::archive::file_name(&room_name, now.at.date());
            let file = crate::files::NewFile::create(&dir, &name)?;
            let (path, count) = write(
                file,
                || messages_of(&items, &own, &ignored),
                &members,
                since,
                cut,
                &room_name,
                &now,
                &stop,
            )?;
            (crate::files::Saved::Path(path), count, cut)
        }
        crate::files::SaveTo::Download => {
            let name = crate::archive::file_name_with_time(&room_name, now.at.datetime());
            let cap = usize::try_from(crate::files::LARGE_FILE).unwrap_or(usize::MAX);
            let (data, count, cut) = write_bytes(
                cap,
                || messages_of(&items, &own, &ignored),
                &members,
                since,
                cut,
                &room_name,
                &now,
                &stop,
            )?;
            (
                crate::files::Saved::Bytes {
                    name: crate::files::safe_name(&name),
                    mime: "text/markdown".to_owned(),
                    data: data.into(),
                },
                count,
                cut,
            )
        }
    };
    Ok(Archived {
        saved,
        messages: count,
        cut,
    })
}

fn first_diff(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    for i in 0..old_lines.len().max(new_lines.len()) {
        let a = old_lines.get(i).copied().unwrap_or("<EOF>");
        let b = new_lines.get(i).copied().unwrap_or("<EOF>");
        if a != b {
            return format!(
                "first mismatch at line {} (old {} lines vs new {} lines):\n  OLD: {a:?}\n  NEW: {b:?}",
                i + 1,
                old_lines.len(),
                new_lines.len(),
            );
        }
    }
    format!("length differs: old={} vs new={}", old.len(), new.len())
}

/// Differential fidelity test (Task 135 Condition 2): seeds both a rich unencrypted
/// room and an encrypted room with edits (incl. edit of a reply, caption edit, and
/// unauthorized edit by another sender), redactions (of message, edit, and reaction),
/// duplicate reactions, replies (inside & outside window), thread replies, emote, poll,
/// media/sticker, membership & display-name changes (incl. namesakes), ignored sender,
/// and an undecryptable event; then compares the OLD `TimelineFocus::Live` archive
/// path against the NEW Option A `/messages` path byte-for-byte.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_option_a_matches_legacy_timeline_byte_for_byte() {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::poll::unstable_end::UnstablePollEndEventContent;
    use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
    use matrix_sdk::ruma::events::poll::unstable_start::{
        NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
        UnstablePollStartContentBlock, UnstablePollStartEventContent,
    };
    use matrix_sdk::ruma::events::reaction::ReactionEventContent;
    use matrix_sdk::ruma::events::relation::Annotation;
    use matrix_sdk::ruma::events::room::ImageInfo as RumaImageInfo;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::{
        FileMessageEventContent, ImageMessageEventContent, ReplacementMetadata,
        RoomMessageEventContent,
    };
    use matrix_sdk::ruma::events::sticker::StickerEventContent;
    use matrix_sdk::ruma::{OwnedMxcUri, mxc_uri};
    use serde_json::json;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );

    let alice = register_and_login_test_user(
        &homeserver,
        &format!("diff_a_{suffix}"),
        "pass1234",
        &reg_token,
        true,
    )
    .await;
    let bob = register_and_login_test_user(
        &homeserver,
        &format!("diff_b_{suffix}"),
        "pass1234",
        &reg_token,
        false,
    )
    .await;
    let carol = register_and_login_test_user(
        &homeserver,
        &format!("diff_c_{suffix}"),
        "pass1234",
        &reg_token,
        false,
    )
    .await;
    let troll = register_and_login_test_user(
        &homeserver,
        &format!("diff_t_{suffix}"),
        "pass1234",
        &reg_token,
        false,
    )
    .await;

    let alice_id = alice.user_id().unwrap().to_owned();
    let carol_id = carol.user_id().unwrap().to_owned();
    let troll_id = troll.user_id().unwrap().to_owned();

    // Set initial display names (Bob starts as BobBefore, Carol as SharedName).
    bob.account()
        .set_display_name(Some("BobBefore"))
        .await
        .unwrap();
    carol
        .account()
        .set_display_name(Some("SharedName"))
        .await
        .unwrap();
    troll
        .account()
        .set_display_name(Some("TrollUser"))
        .await
        .unwrap();

    // --- Part 1: Rich unencrypted room ---
    let plain_name = format!("Diff Plain {suffix}");
    let mut create = CreateRoom::new();
    create.name = Some(plain_name.clone());
    create.invite = vec![alice_id.clone(), carol_id.clone(), troll_id.clone()];
    let bob_room = bob.create_room(create).await.expect("create plain room");
    let room_id = bob_room.room_id().to_owned();

    alice.join_room_by_id(&room_id).await.unwrap();
    carol.join_room_by_id(&room_id).await.unwrap();
    troll.join_room_by_id(&room_id).await.unwrap();
    carol.sync_once(SyncSettings::default()).await.unwrap();
    troll.sync_once(SyncSettings::default()).await.unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    let carol_room = carol.get_room(&room_id).unwrap();
    let troll_room = troll.get_room(&room_id).unwrap();

    // 1. Messages before and after a display name change + namesake collision + membership change.
    bob_room
        .send(RoomMessageEventContent::text_plain("hello as BobBefore"))
        .await
        .unwrap();
    carol_room
        .send(RoomMessageEventContent::text_plain("carol as SharedName"))
        .await
        .unwrap();
    bob.account()
        .set_display_name(Some("SharedName"))
        .await
        .unwrap();
    bob_room
        .send(RoomMessageEventContent::text_plain(
            "bob after rename to SharedName",
        ))
        .await
        .unwrap();
    carol_room.leave().await.unwrap();
    bob_room.invite_user_by_id(&carol_id).await.unwrap();
    carol.join_room_by_id(&room_id).await.unwrap();
    carol.sync_once(SyncSettings::default()).await.unwrap();
    let carol_room = carol.get_room(&room_id).unwrap();

    // 2. Edits: multiple edits, redaction of an edit, and unauthorized edit by another sender.
    let m1 = bob_room
        .send(RoomMessageEventContent::text_plain("m1 original"))
        .await
        .unwrap()
        .response
        .event_id;
    let _e1 = bob_room
        .send(
            RoomMessageEventContent::text_plain("m1 edit v1")
                .make_replacement(ReplacementMetadata::new(m1.clone(), None)),
        )
        .await
        .unwrap()
        .response
        .event_id;
    let e2 = bob_room
        .send(
            RoomMessageEventContent::text_plain("m1 edit v2")
                .make_replacement(ReplacementMetadata::new(m1.clone(), None)),
        )
        .await
        .unwrap()
        .response
        .event_id;
    bob_room.redact(&e2, Some("undo v2"), None).await.unwrap();
    // Unauthorized edit of Bob's m1 by Carol (raw send so SDK doesn't block it):
    carol_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "* forged by carol",
                "m.new_content": { "msgtype": "m.text", "body": "forged by carol" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": m1.as_str() }
            }),
        )
        .await
        .unwrap();

    // 3. Reply inside window + edit of reply + edit of replied-to target + reply outside window.
    let m_target = bob_room
        .send(RoomMessageEventContent::text_plain("reply target v1"))
        .await
        .unwrap()
        .response
        .event_id;
    let reply_ev = carol_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "> <@bob> reply target v1\n\nreply text v1",
                "m.relates_to": { "m.in_reply_to": { "event_id": m_target.as_str() } }
            }),
        )
        .await
        .unwrap()
        .response
        .event_id;
    carol_room
        .send(
            RoomMessageEventContent::text_plain("reply text v2")
                .make_replacement(ReplacementMetadata::new(reply_ev, None)),
        )
        .await
        .unwrap();
    bob_room
        .send(
            RoomMessageEventContent::text_plain("reply target v2")
                .make_replacement(ReplacementMetadata::new(m_target, None)),
        )
        .await
        .unwrap();
    carol_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "replying to event outside window",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$nonexistent_outside_window_evt" } }
            }),
        )
        .await
        .unwrap();

    // 4. Redaction of a message (with a reaction attached before deletion).
    let m_del = bob_room
        .send(RoomMessageEventContent::text_plain("soon deleted"))
        .await
        .unwrap()
        .response
        .event_id;
    carol_room
        .send(ReactionEventContent::new(Annotation::new(
            m_del.clone(),
            "❤️".to_owned(),
        )))
        .await
        .unwrap();
    bob_room.redact(&m_del, None, None).await.unwrap();

    // 5. Reactions: duplicate reactions by same sender + redaction of a reaction + ignored user reaction.
    let m_rxn = bob_room
        .send(RoomMessageEventContent::text_plain("react on me"))
        .await
        .unwrap()
        .response
        .event_id;
    let r_dup1 = carol_room
        .send(ReactionEventContent::new(Annotation::new(
            m_rxn.clone(),
            "👍".to_owned(),
        )))
        .await
        .unwrap()
        .response
        .event_id;
    // Continuwuity allows duplicate reactions by the same sender (testing dedup +
    // redacting one copy); Tuwunel 2.x enforces Matrix M_DUPLICATE_ANNOTATION, in
    // which case `r_dup1` stays unredacted so Carol's single 👍 remains.
    let duplicate_accepted = match carol_room
        .send(ReactionEventContent::new(Annotation::new(
            m_rxn.clone(),
            "👍".to_owned(),
        )))
        .await
    {
        Ok(_) => true,
        Err(err)
            if matches!(
                err.client_api_error_kind(),
                Some(matrix_sdk::ruma::api::error::ErrorKind::DuplicateAnnotation)
            ) =>
        {
            false
        }
        Err(err) => panic!("unexpected duplicate reaction error: {err}"),
    };
    bob_room
        .send(ReactionEventContent::new(Annotation::new(
            m_rxn.clone(),
            "👍".to_owned(),
        )))
        .await
        .unwrap();
    let r_party = carol_room
        .send(ReactionEventContent::new(Annotation::new(
            m_rxn.clone(),
            "🎉".to_owned(),
        )))
        .await
        .unwrap()
        .response
        .event_id;
    carol_room.redact(&r_party, None, None).await.unwrap();
    if duplicate_accepted {
        carol_room.redact(&r_dup1, None, None).await.unwrap();
    }
    troll_room
        .send(ReactionEventContent::new(Annotation::new(
            m_rxn.clone(),
            "🔥".to_owned(),
        )))
        .await
        .unwrap();

    // 6. Thread replies.
    let m_thread = bob_room
        .send(RoomMessageEventContent::text_plain("thread root"))
        .await
        .unwrap()
        .response
        .event_id;
    let t1 = carol_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "first thread reply",
                "m.relates_to": {
                    "rel_type": "m.thread",
                    "event_id": m_thread.as_str(),
                    "is_falling_back": true,
                    "m.in_reply_to": { "event_id": m_thread.as_str() }
                }
            }),
        )
        .await
        .unwrap()
        .response
        .event_id;
    bob_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "second thread reply",
                "m.relates_to": {
                    "rel_type": "m.thread",
                    "event_id": m_thread.as_str(),
                    "is_falling_back": false,
                    "m.in_reply_to": { "event_id": t1.as_str() }
                }
            }),
        )
        .await
        .unwrap();

    // 7. Emote.
    bob_room
        .send(RoomMessageEventContent::emote_plain("waves cheerfully"))
        .await
        .unwrap();

    // 8. Poll (start, response, ignored voter response, end).
    let answers = UnstablePollAnswers::try_from(vec![
        UnstablePollAnswer::new("a1", "Rust"),
        UnstablePollAnswer::new("a2", "Matrix"),
    ])
    .unwrap();
    let poll_block = UnstablePollStartContentBlock::new("Favourite stack?", answers);
    let poll_ev = bob_room
        .send(UnstablePollStartEventContent::New(
            NewUnstablePollStartEventContent::plain_text("Favourite stack?", poll_block),
        ))
        .await
        .unwrap()
        .response
        .event_id;
    carol_room
        .send(UnstablePollResponseEventContent::new(
            vec!["a1".to_owned()],
            poll_ev.clone(),
        ))
        .await
        .unwrap();
    troll_room
        .send(UnstablePollResponseEventContent::new(
            vec!["a2".to_owned()],
            poll_ev.clone(),
        ))
        .await
        .unwrap();
    bob_room
        .send(UnstablePollEndEventContent::new("Poll ended", poll_ev))
        .await
        .unwrap();

    // 9. Media + caption edit + file + sticker.
    let mut img_content = ImageMessageEventContent::plain(
        "old caption".to_owned(),
        OwnedMxcUri::from("mxc://localhost/diff-img"),
    );
    img_content.filename = Some("photo.png".to_owned());
    let img_ev = bob_room
        .send(RoomMessageEventContent::new(
            matrix_sdk::ruma::events::room::message::MessageType::Image(img_content),
        ))
        .await
        .unwrap()
        .response
        .event_id;
    let mut img_edited = ImageMessageEventContent::plain(
        "new caption".to_owned(),
        OwnedMxcUri::from("mxc://localhost/diff-img"),
    );
    img_edited.filename = Some("photo.png".to_owned());
    bob_room
        .send(
            RoomMessageEventContent::new(
                matrix_sdk::ruma::events::room::message::MessageType::Image(img_edited),
            )
            .make_replacement(ReplacementMetadata::new(img_ev, None)),
        )
        .await
        .unwrap();
    let mut file_content = FileMessageEventContent::plain(
        "file caption".to_owned(),
        OwnedMxcUri::from("mxc://localhost/diff-file"),
    );
    file_content.filename = Some("notes.txt".to_owned());
    bob_room
        .send(RoomMessageEventContent::new(
            matrix_sdk::ruma::events::room::message::MessageType::File(file_content),
        ))
        .await
        .unwrap();
    bob_room
        .send(StickerEventContent::new(
            "happy cat".to_owned(),
            RumaImageInfo::new(),
            mxc_uri!("mxc://localhost/diff-sticker").to_owned(),
        ))
        .await
        .unwrap();

    // 10. Ignored sender message + reply to ignored sender.
    let troll_msg = troll_room
        .send(RoomMessageEventContent::text_plain("ignored spam"))
        .await
        .unwrap()
        .response
        .event_id;
    bob_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "answering troll",
                "m.relates_to": { "m.in_reply_to": { "event_id": troll_msg.as_str() } }
            }),
        )
        .await
        .unwrap();

    // 11. Cross-page relations (L5): targets placed >200 events (>2 pages of 100)
    // earlier than their edit, reaction, redaction, and reply.
    let cross_edit_target = bob_room
        .send(RoomMessageEventContent::text_plain(
            "cross-page edit original",
        ))
        .await
        .unwrap()
        .response
        .event_id;
    let cross_rxn_target = bob_room
        .send(RoomMessageEventContent::text_plain(
            "cross-page reaction target",
        ))
        .await
        .unwrap()
        .response
        .event_id;
    let cross_del_target = bob_room
        .send(RoomMessageEventContent::text_plain(
            "cross-page redaction target",
        ))
        .await
        .unwrap()
        .response
        .event_id;
    let cross_reply_target = bob_room
        .send(RoomMessageEventContent::text_plain(
            "cross-page reply target",
        ))
        .await
        .unwrap()
        .response
        .event_id;
    for i in 0..230 {
        bob_room
            .send(RoomMessageEventContent::text_plain(format!(
                "cross-page filler {i:03}"
            )))
            .await
            .unwrap();
    }
    bob_room
        .send(
            RoomMessageEventContent::text_plain("cross-page edited body")
                .make_replacement(ReplacementMetadata::new(cross_edit_target, None)),
        )
        .await
        .unwrap();
    carol_room
        .send(ReactionEventContent::new(Annotation::new(
            cross_rxn_target,
            "🚀".to_owned(),
        )))
        .await
        .unwrap();
    bob_room
        .redact(&cross_del_target, None, None)
        .await
        .unwrap();
    carol_room
        .send_raw(
            "m.room.message",
            json!({
                "msgtype": "m.text",
                "body": "reply across pages",
                "m.relates_to": { "m.in_reply_to": { "event_id": cross_reply_target.as_str() } }
            }),
        )
        .await
        .unwrap();

    // Sync a clean client view for Alice with a 20-event timeline window (matching
    // `TimelineFocus::Live`'s initial 20-event window, so `RoomEventCache` holds the
    // exact same slice that the legacy Timeline shows on `Span::Loaded` without paging).
    let mut sync_filter = matrix_sdk::ruma::api::client::filter::FilterDefinition::default();
    sync_filter.room.timeline.limit = Some(matrix_sdk::ruma::UInt::from(20u32));
    alice
        .sync_once(SyncSettings::default().filter(
            matrix_sdk::ruma::api::client::sync::sync_events::v3::Filter::FilterDefinition(
                sync_filter,
            ),
        ))
        .await
        .unwrap();
    let alice_room = alice.get_room(&room_id).expect("alice plain room");

    let ignored_set: IgnoredSet = Arc::new([troll_id.clone()].into_iter().collect());
    let (_ignored_tx, ignored_rx) = watch::channel(ignored_set);
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);
    let now = crate::archive::Stamp::now();

    // Run ALL NEW Option A spans FIRST (none of them touch or grow RoomEventCache),
    // then run OLD legacy Timeline spans for Span::Loaded, Span::Days(7), Span::Everything.
    let new_loaded = archive::archive_at(
        &alice_room,
        Span::Loaded,
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("new option A archive (Span::Loaded)");
    let new_days = archive::archive_at(
        &alice_room,
        Span::Days(7),
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("new option A archive (Span::Days)");
    let new_plain = archive::archive_at(
        &alice_room,
        Span::Everything,
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("new option A archive (plain)");

    // Compare Span::Loaded BEFORE legacy Everything paginates RoomEventCache, passing
    // non-zero `held` matching what the room currently holds, and again after one
    // backward pagination into the live cache so multi-page `held` is also verified.
    let held_initial = new_loaded.messages;
    assert!(held_initial > 0 && held_initial < 100);
    let old_loaded = archive_via_legacy_timeline(
        &alice_room,
        Span::Loaded,
        held_initial,
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("old legacy timeline archive (Span::Loaded initial)");
    let new_loaded_md = markdown_bytes(&new_loaded);
    let old_loaded_md = markdown_bytes(&old_loaded);
    assert_eq!(
        new_loaded_md,
        old_loaded_md,
        "Span::Loaded archive (held={held_initial}) diverged:\n{}",
        first_diff(&old_loaded_md, &new_loaded_md)
    );

    // Compare `Span::Loaded` with a larger multi-page non-zero `held` (keeping an open
    // live timeline alive so the in-memory `RoomEventCache` keeps its grown slice): the
    // legacy path paginates to satisfy `held = 50`, and Option A's `Span::Loaded` must
    // then produce the exact same Markdown from `RoomEventCache` without touching the
    // server.
    let open_tl = open(&Door::default(), &alice_room)
        .await
        .expect("open live timeline to keep cache");
    let old_loaded_more = archive_via_legacy_timeline(
        &alice_room,
        Span::Loaded,
        50,
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("old legacy timeline archive (Span::Loaded grown)");
    let new_loaded_more = archive::archive_at(
        &alice_room,
        Span::Loaded,
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("new option A archive (Span::Loaded grown)");
    drop(open_tl);
    let held_more = new_loaded_more.messages;
    assert!(
        held_more >= 50 && held_more > held_initial && held_more < 200,
        "expected grown cache {held_more} >= 50 and > initial {held_initial}"
    );
    let new_loaded_more_md = markdown_bytes(&new_loaded_more);
    let old_loaded_more_md = markdown_bytes(&old_loaded_more);
    assert_eq!(
        new_loaded_more_md,
        old_loaded_more_md,
        "Span::Loaded archive (held={held_more}) diverged:\n{}",
        first_diff(&old_loaded_more_md, &new_loaded_more_md)
    );

    let old_days = archive_via_legacy_timeline(
        &alice_room,
        Span::Days(7),
        0,
        crate::files::SaveTo::Download,
        plain_name.clone(),
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("old legacy timeline archive (Span::Days)");
    let old_plain = archive_via_legacy_timeline(
        &alice_room,
        Span::Everything,
        0,
        crate::files::SaveTo::Download,
        plain_name,
        &ignored_rx,
        &progress,
        now.clone(),
    )
    .await
    .expect("old legacy timeline archive (plain)");

    let normalize_legacy = |old_md: &str, new_md: &str| -> String {
        // Documented intentional difference #1: when a message receives a reaction
        // and is later redacted, `matrix-sdk-ui`'s backward pagination
        // processes the redaction event before the reaction and the already-
        // redacted target, so its pending-aggregation replay leaks the reaction
        // onto `*(message deleted)*`. Option A matches live redaction and omits it.
        let leaked = "*(message deleted)*\n\nReactions: ❤️ 1\n\n";
        assert!(
            old_md.contains(leaked),
            "expected legacy backward pagination to exhibit the known reaction-on-redacted quirk:\n{old_md}"
        );
        assert!(
            !new_md.contains('❤'),
            "Option A must not attach reactions to deleted messages:\n{new_md}"
        );
        let mut normalized = old_md.replacen(leaked, "*(message deleted)*\n\n", 1);

        // Documented intentional difference #2 (Task 143 L5): for a reply whose target
        // lies in an older page, the legacy Timeline leaves `↪ an earlier message`,
        // whereas Option A quotes the actual target because all fetched pages are
        // indexed together before rendering.
        let cross_reply_quote = format!(
            "↪ SharedName ({}): cross-page reply target\\\nreply across pages",
            bob.user_id().unwrap().as_str()
        );
        assert!(
            new_md.contains(&cross_reply_quote),
            "Option A must quote cross-page reply target:\n{new_md}"
        );
        let legacy_unquoted = "↪ an earlier message\\\nreply across pages";
        if normalized.contains(legacy_unquoted) {
            normalized = normalized.replacen(legacy_unquoted, &cross_reply_quote, 1);
        }
        normalized
    };

    let new_days_md = markdown_bytes(&new_days);
    let old_days_md = normalize_legacy(&markdown_bytes(&old_days), &new_days_md);
    assert_eq!(
        new_days_md,
        old_days_md,
        "Span::Days(7) archive diverged beyond documented improvements:\n{}",
        first_diff(&old_days_md, &new_days_md)
    );

    let new_md = markdown_bytes(&new_plain);
    let old_normalized = normalize_legacy(&markdown_bytes(&old_plain), &new_md);
    assert_eq!(
        new_md,
        old_normalized,
        "plain room archive diverged beyond documented improvements:\n{}",
        first_diff(&old_normalized, &new_md)
    );
    // Sanity check that key constructs (including cross-page ones) appeared.
    assert!(new_plain.messages >= 250, "got {}", new_plain.messages);
    assert!(new_md.contains("cross-page edited body"), "{new_md}");
    assert!(!new_md.contains("cross-page edit original"), "{new_md}");
    assert!(new_md.contains("Reactions: 🚀 1"), "{new_md}");
    assert!(!new_md.contains("cross-page redaction target"), "{new_md}");
    assert!(new_md.contains("reply across pages"), "{new_md}");
    assert!(new_md.contains("m1 edit v1"), "{new_md}");
    assert!(!new_md.contains("forged by carol"), "{new_md}");
    assert!(new_md.contains("reply text v2"), "{new_md}");
    assert!(new_md.contains("reply target v2"), "{new_md}");
    assert!(new_md.contains("an earlier message"), "{new_md}");
    assert!(new_md.contains("first thread reply"), "{new_md}");
    assert!(new_md.contains("second thread reply"), "{new_md}");
    assert!(new_md.contains("waves cheerfully"), "{new_md}");
    assert!(new_md.contains("Favourite stack?"), "{new_md}");
    assert!(new_md.contains("new caption"), "{new_md}");
    assert!(new_md.contains("notes.txt"), "{new_md}");
    assert!(new_md.contains("happy cat"), "{new_md}");
    assert!(new_md.contains("Reactions: 👍 2"), "{new_md}");
    assert!(!new_md.contains("🎉"), "{new_md}");
    assert!(!new_md.contains("🔥"), "{new_md}");
    assert!(!new_md.contains("ignored spam"), "{new_md}");
    assert!(new_md.contains("message from ignored user"), "{new_md}");
    assert!(new_md.contains("*(message deleted)*"), "{new_md}");
    assert!(new_md.contains("updated their profile"), "{new_md}");
    assert!(
        new_md.contains(&format!("SharedName ({})", carol_id.as_str())),
        "namesakes disambiguated:\n{new_md}"
    );

    // --- Part 2: Encrypted room with decrypted events + an undecryptable event ---
    let enc_name = format!("Diff Encrypted {suffix}");
    let mut create_enc = CreateRoom::new();
    create_enc.name = Some(enc_name.clone());
    create_enc.invite = vec![alice_id.clone()];
    create_enc.initial_state = vec![
        matrix_sdk::ruma::events::InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let bob_enc = bob.create_room(create_enc).await.expect("create enc room");
    let enc_id = bob_enc.room_id().to_owned();
    alice.join_room_by_id(&enc_id).await.unwrap();
    // Sync both sides so device lists and Megolm room keys are exchanged.
    alice.sync_once(SyncSettings::default()).await.unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    alice.sync_once(SyncSettings::default()).await.unwrap();

    let secret_ev = bob_enc
        .send(RoomMessageEventContent::text_plain("secret v1"))
        .await
        .unwrap()
        .response
        .event_id;
    bob_enc
        .send(
            RoomMessageEventContent::text_plain("secret v2")
                .make_replacement(ReplacementMetadata::new(secret_ev.clone(), None)),
        )
        .await
        .unwrap();
    bob_enc
        .send(ReactionEventContent::new(Annotation::new(
            secret_ev,
            "🔒".to_owned(),
        )))
        .await
        .unwrap();
    let secret_del = bob_enc
        .send(RoomMessageEventContent::text_plain("secret deleted"))
        .await
        .unwrap()
        .response
        .event_id;
    bob_enc.redact(&secret_del, None, None).await.unwrap();
    // Send a genuine undecryptable top-level m.room.encrypted event with a
    // nonexistent session_id via the raw CS API request (Room::send_raw would
    // double-encrypt it with Bob's real Megolm session).
    let utd_raw = matrix_sdk::ruma::serde::Raw::from_json(
        serde_json::value::RawValue::from_string(
            json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "AwgBEpACundecryptable",
                "device_id": "GHOSTDEVICE",
                "sender_key": "ghost_sender_key_43_chars_padded_0000000000",
                "session_id": format!("missing-session-{suffix}")
            })
            .to_string(),
        )
        .expect("raw utd json"),
    );
    let utd_req = matrix_sdk::ruma::api::client::message::send_message_event::v3::Request::new_raw(
        enc_id.clone(),
        matrix_sdk::ruma::TransactionId::new(),
        "m.room.encrypted".into(),
        utd_raw,
    );
    bob.send(utd_req).await.unwrap();

    // Sync Alice so she receives the room key and all encrypted events.
    for _ in 0..3 {
        alice.sync_once(SyncSettings::default()).await.unwrap();
    }
    let alice_enc = alice.get_room(&enc_id).expect("alice enc room");
    let now_enc = crate::archive::Stamp::now();

    let new_enc = archive::archive_at(
        &alice_enc,
        Span::Everything,
        crate::files::SaveTo::Download,
        enc_name.clone(),
        &ignored_rx,
        &progress,
        now_enc.clone(),
    )
    .await
    .expect("new option A archive (encrypted)");
    let old_enc = archive_via_legacy_timeline(
        &alice_enc,
        Span::Everything,
        0,
        crate::files::SaveTo::Download,
        enc_name,
        &ignored_rx,
        &progress,
        now_enc.clone(),
    )
    .await
    .expect("old legacy timeline archive (encrypted)");

    let new_enc_md = markdown_bytes(&new_enc);
    let old_enc_md = markdown_bytes(&old_enc);
    assert_eq!(
        new_enc_md,
        old_enc_md,
        "encrypted room archive diverged:\n{}",
        first_diff(&old_enc_md, &new_enc_md)
    );
    assert!(new_enc_md.contains("secret v2"), "{new_enc_md}");
    assert!(new_enc_md.contains("Reactions: 🔒 1"), "{new_enc_md}");
    assert!(new_enc_md.contains("*(message deleted)*"), "{new_enc_md}");
    assert!(
        new_enc_md.contains("*(could not be decrypted)*"),
        "{new_enc_md}"
    );

    let _ = alice.matrix_auth().logout().await;
    let _ = bob.matrix_auth().logout().await;
    let _ = carol.matrix_auth().logout().await;
    let _ = troll.matrix_auth().logout().await;
}

/// How long the terminal takes to archive a room of 5,000 messages whose timeline is
/// open, and that the open room neither grows by it nor hears of it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn bench_native_5k_archive() {
    use futures::StreamExt;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use std::sync::atomic::AtomicUsize;

    const TOTAL: usize = 5_000;
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "n5k_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );

    let bob = register_and_login_test_user(
        &homeserver,
        &format!("b_{suffix}"),
        "pass1234",
        &reg_token,
        false,
    )
    .await;
    let alice = register_and_login_test_user(
        &homeserver,
        &format!("a_{suffix}"),
        "pass1234",
        &reg_token,
        true,
    )
    .await;

    let mut create = CreateRoom::new();
    create.name = Some("Native 5K Bench".to_owned());
    create.invite = vec![alice.user_id().unwrap().to_owned()];
    let bob_room = bob.create_room(create).await.unwrap();
    let room_id = bob_room.room_id().to_owned();
    alice.join_room_by_id(&room_id).await.unwrap();

    // Seed 5,000 messages concurrently.
    let t_seed = Instant::now();
    let next = Arc::new(AtomicUsize::new(1));
    let mut seeders = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let room = bob_room.clone();
        let next = next.clone();
        seeders.spawn(async move {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i > TOTAL {
                    break;
                }
                let body = if i.is_multiple_of(5) {
                    format!("Bench message #{i}: checking *markdown* and `code`.\nLine 2 of #{i}.")
                } else {
                    format!("Bench message #{i}: realistic archive payload for native measurement.")
                };
                room.send(RoomMessageEventContent::text_plain(body))
                    .await
                    .unwrap();
            }
        });
    }
    while seeders.join_next().await.is_some() {}
    eprintln!(
        "NATIVE_BENCH seeded {TOTAL} messages in {:.2}s",
        t_seed.elapsed().as_secs_f64()
    );

    alice.sync_once(SyncSettings::default()).await.unwrap();
    let room = alice.get_room(&room_id).unwrap();
    // As in a room that is open: somebody listens to its live timeline.
    let open_timeline = open(&Door::default(), &room).await.unwrap();
    let (mut items, mut changes) = open_timeline.subscribe().await;
    let before = event_count(&items);
    let updates = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(AtomicUsize::new(before));
    let watcher = tokio::spawn({
        let (updates, shown) = (updates.clone(), shown.clone());
        async move {
            while let Some(diffs) = changes.next().await {
                apply_diffs(&mut items, diffs);
                updates.fetch_add(1, Ordering::Relaxed);
                shown.store(event_count(&items), Ordering::Relaxed);
            }
        }
    });

    let (_tx, ignored) = watch::channel(IgnoredSet::default());
    let (events, _events) = crate::matrix::matrix_event_channel();
    let dir = temp("bench-5k");
    let began = Instant::now();
    let archived = archive::archive_at(
        &room,
        Span::Everything,
        crate::files::SaveTo::Dir(dir.clone()),
        "Native 5K Bench".to_owned(),
        &ignored,
        &Progress::new(&events, 1),
        Stamp::now(),
    )
    .await
    .unwrap();
    let took = began.elapsed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    watcher.abort();
    let _ = std::fs::remove_dir_all(&dir);

    let (updates, after) = (
        updates.load(Ordering::Relaxed),
        shown.load(Ordering::Relaxed),
    );
    eprintln!(
        "NATIVE_BENCH archive: wall={:.2}s msgs={} cut={:?} open_room_events={before}->{after} \
         live_updates={updates}",
        took.as_secs_f64(),
        archived.messages,
        archived.cut,
    );
    assert!(archived.messages >= TOTAL, "{}", archived.messages);
    assert_eq!((updates, after), (0, before), "the open room heard of it");

    let _ = bob.matrix_auth().logout().await;
    let _ = alice.matrix_auth().logout().await;
}
