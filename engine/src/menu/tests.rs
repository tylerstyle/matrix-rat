use super::*;
use crate::model::{Attachment, ImageInfo, ImageSource, ReadBy, Reader, Room, ThreadSummary};
use crate::platform::Platform;

fn keys() -> Keymap {
    Keymap::from_preset(crate::keymap::Preset::Default)
}

fn room_target() -> Target {
    Target::Room {
        id: "r".into(),
        kind: RoomKind::Room,
    }
}

fn labels(items: &[Item]) -> Vec<&str> {
    items.iter().map(|item| item.label.as_str()).collect()
}

fn text(own: bool) -> Message {
    Message {
        id: "m1".into(),
        item: Some(ItemRef::Event("$event".into())),
        sender: if own { "you" } else { "bob" }.into(),
        body: "hello".into(),
        own,
        ..Message::default()
    }
}

const CONNECTED: MessageFacts = MessageFacts {
    connected: true,
    in_thread: false,
    permalink: true,
    read_markers: true,
    sender_ignored: false,
    can_redact_other: false,
    can_pin: false,
    can_ban_sender: false,
    permissions_pending: false,
    audio: crate::palette::AudioCaps::NONE,
    notes: crate::palette::NoteCaps {
        transcribe: crate::palette::NoteOffer::NotThis,
        translate: crate::palette::NoteOffer::NotThis,
        transcribe_again: crate::palette::NoteOffer::NotThis,
        translate_again: crate::palette::NoteOffer::NotThis,
    },
    can_keep: false,
    picture_plays: false,
    wants_recovery_key: false,
    browser: false,
};

#[test]
fn a_menu_and_its_entries_keep_names_rooms_links_and_code_out_of_debug() {
    let message = MessageRef {
        room_id: "!secret-room:example.org".into(),
        thread: Some("$secret-root:example.org".into()),
        id: "$secret-event:example.org".into(),
        ids_of: 0,
        item: Some(ItemRef::Event("$secret-event:example.org".into())),
        index: 3,
        state: SendState::Sent,
        kind: MsgKind::Text,
        on_server: true,
        pinned: false,
    };
    let read_by = ReadBy {
        readers: vec![Reader {
            name: "Alice Secret".into(),
            time: "14:05".into(),
            ..Default::default()
        }],
        total: 1,
    };
    let code = [crate::rich::CodeBlock {
        lang: Some("secretlang".into()),
        text: "let secret = 1;".into(),
    }];
    let menus = [
        Menu::new(
            Target::Message(message.clone()),
            "Read by",
            read_by_items(&read_by),
            Anchor::at(0, 0),
        ),
        Menu::new(
            Target::Link {
                message,
                url: "https://secret.example.org/plans".into(),
            },
            "https://secret.example.org/plans",
            link_items(),
            Anchor::at(0, 0),
        ),
        Menu::new(
            Target::Room {
                id: "!secret-room:example.org".into(),
                kind: RoomKind::Favourite,
            },
            "Secret Room",
            code_items(&code),
            Anchor::at(0, 0),
        ),
        Menu::new(
            Target::Composer {
                room_id: "!secret-room:example.org".into(),
            },
            "",
            composer_items(true, false, false, ComposerVoiceNote::None, true, &keys()),
            Anchor::at(0, 0),
        ),
        Menu::new(
            Target::Space {
                id: Some("!secret-space:example.org".into()),
            },
            "Secret Space",
            space_items(Some(true), &keys()),
            Anchor::at(0, 0),
        ),
    ];
    for menu in menus {
        let menu = menu.unwrap();
        let shown = format!("{menu:?} {:?}", menu.items);
        for private in ["secret", "Secret", "Alice", "14:05"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }
}

fn file() -> Attachment {
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::mxc_uri;
    Attachment {
        key: "mxc://example.org/f".into(),
        name: "notes.pdf".into(),
        size: None,
        kind: crate::model::MediaKind::File,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/f").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    }
}

#[test]
fn a_message_of_someone_else() {
    let items = message_items(&text(false), CONNECTED, &keys());
    assert_eq!(
        labels(&items),
        [
            "Reply",
            "Reply in thread",
            "React…",
            "Copy text",
            "Copy link to message",
            "Forward…",
            "Message details",
            "Report…",
        ]
    );
    // Nothing to edit or delete there, and nothing is listed as unavailable.
    assert!(items.iter().all(|item| item.run.is_some()));
}

#[test]
fn a_message_of_ours() {
    let items = message_items(&text(true), CONNECTED, &keys());
    assert_eq!(
        labels(&items),
        [
            "Reply",
            "Reply in thread",
            "React…",
            "Edit",
            "Copy text",
            "Copy link to message",
            "Forward…",
            "Message details",
            "Delete",
            "Delete with a reason…"
        ]
    );
    assert_eq!(items[3].run, Some(Run::Do(Action::Edit)));
    assert_eq!(items[8].run, Some(Run::Do(Action::Delete)));
    // Del deletes at once; this one asks for the reason, so it asks nothing first.
    assert_eq!(items[9].run, Some(Run::Do(Action::DeleteWithReason)));
    assert!(items[9].confirm.is_none());
}

/// Deleting with a reason is offered where Delete is: on our own messages that are
/// on the server and not deleted yet. Someone else's message is deleted with a
/// reason by "Delete…" already.
#[test]
fn delete_with_a_reason_only_on_our_own_sent_messages() {
    let with_reason = |message: &Message, facts: MessageFacts| {
        labels(&message_items(message, facts, &keys())).contains(&"Delete with a reason…")
    };
    let moderator = MessageFacts {
        can_redact_other: true,
        ..CONNECTED
    };
    assert!(with_reason(&text(true), CONNECTED));
    assert!(!with_reason(&text(false), moderator));
    assert!(labels(&message_items(&text(false), moderator, &keys())).contains(&"Delete…"));
    let mut deleted = text(true);
    deleted.kind = MsgKind::Redacted;
    assert!(!with_reason(&deleted, moderator));
    for state in [SendState::Sending, SendState::Failed] {
        let mut unsent = text(true);
        unsent.state = state;
        unsent.item = Some(ItemRef::Transaction("t".into()));
        assert!(!with_reason(&unsent, CONNECTED));
    }
    // Sent, but the server has not said so yet: not addressable.
    let mut echo = text(true);
    echo.item = Some(ItemRef::Transaction("t".into()));
    assert!(!with_reason(&echo, CONNECTED));
}

#[test]
fn key_hints_come_from_the_keymap() {
    let items = message_items(&text(true), CONNECTED, &keys());
    for item in &items {
        let Some(Run::Do(action)) = item.run else {
            assert_eq!(item.hint, "", "{}", item.label);
            continue;
        };
        let keys = keys();
        if item.hint.is_empty() {
            assert!(
                !keys.bindings().iter().any(|binding| {
                    binding.action == action
                        && matches!(binding.context, Context::Timeline | Context::Global)
                }),
                "{} has a binding in Timeline/Global but no hint",
                item.label
            );
            continue;
        }
        let bound = keys.bindings().iter().any(|binding| {
            binding.action == action
                && binding.label == item.hint
                && matches!(binding.context, Context::Timeline | Context::Global)
        });
        assert!(bound, "{}: {:?}", item.label, item.hint);
    }
    let keys = keys();
    // The context's own key wins over a global one, and a missing one is no hint.
    assert_eq!(
        key_hint(&keys, Context::Timeline, Action::Reply, false),
        "Enter"
    );
    assert_eq!(key_hint(&keys, Context::Composer, Action::Reply, false), "");
    assert_eq!(
        key_hint(&keys, Context::Timeline, Action::RoomInfo, false),
        "F4"
    );
    // Two keys open things: the first is the one for pictures.
    let first = key_hint(&keys, Context::Timeline, Action::Open, true);
    let last = key_hint(&keys, Context::Timeline, Action::Open, false);
    assert_ne!(first, last);
    assert!(!first.is_empty() && !last.is_empty());

    // The keys in effect, not the built-in ones: rebound, and unbound.
    let mut keys = keys;
    let (code, mods) = crate::keymap::parse_key(Context::Timeline, "x").unwrap();
    keys.apply_rebind(Context::Timeline, Action::Edit, code, mods);
    keys.unbind_action(Context::Timeline, Action::Copy).unwrap();
    let items = message_items(&text(true), CONNECTED, &keys);
    let hint = |label: &str| {
        let item = items.iter().find(|item| item.label == label).unwrap();
        item.hint.clone()
    };
    assert_eq!(hint("Edit"), "x");
    assert_eq!(hint("Copy text"), "");
    assert_eq!(hint("Reply"), "Enter");
    // The vim keys are added to the usual ones, and `m` stays the menu's.
    let vim = Keymap::from_preset(crate::keymap::Preset::Vim);
    assert_eq!(
        key_hint(&vim, Context::Timeline, Action::ContextMenu, true),
        "m"
    );
    assert_eq!(
        key_hint(&vim, Context::Composer, Action::ContextMenu, true),
        "Menu"
    );
}

#[test]
fn threads_links_pictures_and_files() {
    let mut message = text(false);
    message.thread = Some(ThreadSummary::default());
    message.body = "see https://example.org".into();
    let items = message_items(&message, CONNECTED, &keys());
    assert!(labels(&items).contains(&"Open thread"));
    assert!(!labels(&items).contains(&"Reply in thread"));
    assert!(labels(&items).contains(&"Open link"));
    assert!(!labels(&items).contains(&"Download original"));

    // Inside a thread there is no thread to open.
    let in_thread = MessageFacts {
        in_thread: true,
        ..CONNECTED
    };
    let items = message_items(&message, in_thread, &keys());
    assert!(!labels(&items).iter().any(|label| label.contains("thread")));

    let mut picture = text(true);
    picture.image = Some(ImageInfo {
        key: "demo".into(),
        source: ImageSource::Demo,
        name: "cat.png".into(),
        caption: None,
        dimensions: None,
        size: None,
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    let items = message_items(&picture, CONNECTED, &keys());
    assert!(labels(&items).contains(&"View picture"));
    assert!(labels(&items).contains(&"Open in system viewer"));
    // The open key does one thing first with a picture that moves: so does this.
    let plays = MessageFacts {
        picture_plays: true,
        ..CONNECTED
    };
    let items = message_items(&picture, plays, &keys());
    assert!(labels(&items).contains(&"Play picture"));
    assert!(!labels(&items).contains(&"View picture"));
    // Pictures are not edited; the demo picture has no file to save.
    assert!(!labels(&items).contains(&"Edit"));
    assert!(!labels(&items).contains(&"Download original"));

    // Real Matrix picture and sticker both offer "Download original".
    let mut matrix_picture = text(false);
    matrix_picture.image = Some(ImageInfo {
        key: "mxc://example.org/pic".into(),
        source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
            full: matrix_sdk::ruma::events::room::MediaSource::Plain(
                matrix_sdk::ruma::mxc_uri!("mxc://example.org/pic").to_owned(),
            ),
            thumbnail: None,
        })),
        name: "photo.jpg".into(),
        caption: None,
        dimensions: None,
        size: None,
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    let pic_items = message_items(&matrix_picture, CONNECTED, &keys());
    assert!(labels(&pic_items).contains(&"Download original"));

    let mut sticker = matrix_picture.clone();
    sticker.image.as_mut().unwrap().sticker = true;
    let sticker_items = message_items(&sticker, CONNECTED, &keys());
    assert!(labels(&sticker_items).contains(&"Download original"));

    let mut with_file = text(false);
    with_file.file = Some(file());
    let items = message_items(&with_file, CONNECTED, &keys());
    assert!(labels(&items).contains(&"Open file"));
    assert!(labels(&items).contains(&"Download original"));
    assert!(!labels(&items).contains(&"Open link"));

    let mut voice = text(false);
    voice.file = Some(Attachment {
        kind: crate::model::MediaKind::Voice,
        ..file()
    });
    let voice_items = message_items(&voice, CONNECTED, &keys());
    let voice_labels = labels(&voice_items);
    assert!(voice_labels.contains(&"Play audio"));
    assert!(voice_labels.contains(&"Download original"));
    // Played in here: the system's player is the other way, but not in the browser,
    // where opening it would only download it again.
    let plays = MessageFacts {
        audio: crate::palette::AudioCaps {
            can_play: true,
            ..crate::palette::AudioCaps::NONE
        },
        ..CONNECTED
    };
    let in_app = message_items(&voice, plays, &keys());
    assert!(labels(&in_app).contains(&"Play in system player"));
    let in_browser = message_items(
        &voice,
        MessageFacts {
            browser: true,
            ..plays
        },
        &keys(),
    );
    let browser_labels = labels(&in_browser);
    assert!(browser_labels.contains(&"Play audio"), "{browser_labels:?}");
    assert!(!browser_labels.contains(&"Play in system player"));
    assert!(browser_labels.contains(&"Download original"));

    let mut video = text(false);
    video.file = Some(Attachment {
        kind: crate::model::MediaKind::Video,
        ..file()
    });
    video.image = picture.image.clone();
    let video_items = message_items(&video, CONNECTED, &keys());
    let video_labels = labels(&video_items);
    assert!(video_labels.contains(&"Play video"));
    assert!(video_labels.contains(&"Download original"));
    assert!(!video_labels.contains(&"View picture"));
}

#[test]
fn unsent_messages_can_be_retried_or_discarded() {
    let mut failed = text(true);
    failed.item = Some(ItemRef::Transaction("txn".into()));
    failed.state = SendState::Failed;
    assert_eq!(
        labels(&message_items(&failed, CONNECTED, &keys())),
        [
            "Try sending again",
            "Edit",
            "Copy text",
            "Message details",
            "Discard"
        ]
    );
    let mut sending = failed.clone();
    sending.state = SendState::Sending;
    assert_eq!(
        labels(&message_items(&sending, CONNECTED, &keys())),
        ["Edit", "Copy text", "Message details", "Discard"]
    );
    // Its file lost (a reload of the page): not tried again, only discarded.
    let mut lost = failed.clone();
    lost.send_lost = true;
    lost.file = Some(crate::gallery::testing::attachment(
        "a.txt",
        crate::model::MediaKind::File,
    ));
    assert_eq!(
        labels(&message_items(&lost, CONNECTED, &keys())),
        [
            "Copy text",
            "Open file",
            "Download original",
            "Message details",
            "Discard"
        ]
    );
}

/// A change of ours that could not be sent: tried again at the top, and the Del
/// entry names what it throws away, in place of the deletions; on someone else's
/// message too.
#[test]
fn failed_changes_can_be_retried_or_discarded() {
    let facts = MessageFacts {
        can_redact_other: true,
        ..CONNECTED
    };
    let reaction = |failed| crate::model::Reaction {
        key: "👍".into(),
        count: 1,
        own: true,
        failed,
    };
    let mut edited = text(true);
    edited.edit_error = Some("not allowed in this room".into());
    let mut deleted = text(false);
    deleted.kind = MsgKind::Redacted;
    deleted.delete_error = Some(String::new());
    let mut reacted = text(false);
    reacted.reactions = vec![reaction(true)];
    let mut voted = text(false);
    voted.poll = Some(crate::model::PollInfo::default());
    voted.vote_error = Some(String::new());
    let mut both = edited.clone();
    both.reactions = vec![reaction(true)];
    for (message, del) in [
        (&edited, "Discard edit"),
        (&deleted, "Keep the message"),
        (&reacted, "Remove the reaction"),
        (&voted, "Discard vote"),
        (&both, "Discard what was not sent"),
    ] {
        let items = message_items(message, facts, &keys());
        let labels = labels(&items);
        assert_eq!(labels[0], "Try sending again", "{labels:?}");
        assert_eq!(items[0].hint, "Enter", "{labels:?}");
        let entry = items.iter().find(|item| item.label == del).unwrap();
        assert_eq!(entry.hint, "Del");
        for gone in ["Reply", "Delete", "Delete…", "Delete with a reason…"] {
            assert!(!labels.contains(&gone), "{labels:?}");
        }
    }
    // Once it went out: as before.
    reacted.reactions = vec![reaction(false)];
    let items = message_items(&reacted, facts, &keys());
    let labels = labels(&items);
    assert!(labels.contains(&"Reply") && labels.contains(&"Delete…"));
    assert!(!labels.contains(&"Try sending again"));
}

#[test]
fn deleted_unreadable_and_system_lines() {
    let mut deleted = text(true);
    deleted.kind = MsgKind::Redacted;
    deleted.body = "Message deleted".into();
    assert_eq!(
        labels(&message_items(&deleted, CONNECTED, &keys())),
        ["Copy link to message", "Message details"]
    );
    let mut locked = text(false);
    locked.kind = MsgKind::Undecryptable;
    let items = message_items(&locked, CONNECTED, &keys());
    assert!(labels(&items).contains(&"Reply"));
    assert!(!labels(&items).contains(&"React…"));
    let mut system = text(false);
    system.kind = MsgKind::System;
    assert!(message_items(&system, CONNECTED, &keys()).is_empty());
}

#[test]
fn the_demo_has_no_links_to_messages_but_everything_else() {
    let mut message = text(true);
    message.item = None;
    let items = message_items(&message, MessageFacts::default(), &keys());
    assert_eq!(
        labels(&items),
        [
            "Reply",
            "Reply in thread",
            "React…",
            "Edit",
            "Copy text",
            "Forward…",
            "Message details",
            "Delete",
            "Delete with a reason…"
        ]
    );
}

#[test]
fn readers_are_listed_with_their_times() {
    let mut message = text(true);
    assert!(!labels(&message_items(&message, CONNECTED, &keys())).contains(&"Read by…"));
    message.read_by = ReadBy {
        readers: vec![
            Reader {
                name: "bob".into(),
                time: "14:05".into(),
                ..Default::default()
            },
            Reader {
                name: "carol\u{1b}[2J".into(),
                time: String::new(),
                ..Default::default()
            },
        ],
        total: 5,
    };
    assert!(labels(&message_items(&message, CONNECTED, &keys())).contains(&"Read by…"));
    // Not wanted: not offered either.
    let quiet = MessageFacts {
        read_markers: false,
        ..CONNECTED
    };
    assert!(!labels(&message_items(&message, quiet, &keys())).contains(&"Read by…"));
    let items = read_by_items(&message.read_by);
    assert_eq!(labels(&items), ["bob", "carol[2J", "and 3 more"]);
    assert_eq!(items[0].hint, "14:05");
    assert!(items.iter().all(|item| item.run.is_none()));
}

/// A long name someone else has too is shortened before the user ID, which tells
/// the two apart: the ID stays whole.
#[test]
fn a_reader_of_a_shared_long_name_keeps_the_id_whole() {
    let read_by = ReadBy {
        readers: vec![Reader {
            name: "Alexander Hamilton".into(),
            id: Some("@alexander:example.org".into()),
            ambiguous: true,
            time: "14:05".into(),
            ..Reader::default()
        }],
        total: 1,
    };
    let items = read_by_items(&read_by);
    assert_eq!(labels(&items), ["Alex… (@alexander:example.org)"]);
}

#[test]
fn rooms_invitations_links_and_the_composer() {
    let mut room = Room::new("!a:example.org", "rust", RoomKind::Room);
    assert_eq!(
        labels(&room_items(&room, &RoomSpaces::default(), &keys())),
        [
            "Open",
            "Room info",
            "Media and files",
            "Threads",
            "Archive as Markdown…",
            "Mark as unread",
            "Add to favourites",
            "Move to low priority",
            "Notification mode…",
            "Leave…"
        ]
    );
    room.kind = RoomKind::Favourite;
    room.bold = true;
    let items = room_items(&room, &RoomSpaces::default(), &keys());
    assert_eq!(
        labels(&items),
        [
            "Open",
            "Room info",
            "Media and files",
            "Threads",
            "Archive as Markdown…",
            "Mark as read",
            "Remove from favourites",
            "Move to low priority",
            "Notification mode…",
            "Leave…"
        ]
    );
    // Leaving goes through the question in the room info.
    assert_eq!(items[9].run, Some(Run::Do(Action::LeaveRoom)));
    assert_eq!(items[2].run, Some(Run::Do(Action::OpenGallery)));
    assert_eq!(items[4].run, Some(Run::Do(Action::ArchiveRoom)));
    // Catching up: only with a summary command, and only where something is unread.
    let with_command = RoomSpaces {
        catch_up: true,
        ..RoomSpaces::default()
    };
    let items = room_items(&room, &with_command, &keys());
    assert_eq!(items[5].label, "Catch up (summary)");
    assert_eq!(items[5].run, Some(Run::Do(Action::CatchUp)));
    room.bold = false;
    assert!(!labels(&room_items(&room, &with_command, &keys())).contains(&"Catch up (summary)"));
    room.bold = true;
    let items = room_items(&room, &RoomSpaces::default(), &keys());
    assert_eq!(items[3].run, Some(Run::Do(Action::OpenThreads)));
    assert_eq!(items[1].hint, "F4");
    room.kind = RoomKind::Invite;
    assert_eq!(
        labels(&room_items(&room, &RoomSpaces::default(), &keys())),
        ["Open", "Room info", "Decline invitation…"]
    );

    assert_eq!(labels(&link_items()), ["Open link", "Copy link"]);

    assert_eq!(
        labels(&composer_items(
            true,
            false,
            false,
            ComposerVoiceNote::None,
            true,
            &keys()
        )),
        ["Attach file…", "Emoji…", "Line break", "Clear draft"]
    );
    assert_eq!(
        labels(&composer_items(
            false,
            true,
            false,
            ComposerVoiceNote::None,
            false,
            &keys()
        )),
        ["Emoji…", "Line break"]
    );
    // Recording has its entry where the machine can record.
    assert_eq!(
        labels(&composer_items(
            true,
            true,
            false,
            ComposerVoiceNote::None,
            false,
            &keys()
        )),
        [
            "Attach file…",
            "Record voice message",
            "Emoji…",
            "Line break"
        ]
    );
    // While a recording runs, the entry says "Stop recording" even if attaching
    // or the recorder is unavailable.
    assert_eq!(
        labels(&composer_items(
            false,
            false,
            true,
            ComposerVoiceNote::None,
            false,
            &keys()
        )),
        ["Stop recording", "Emoji…", "Line break"]
    );
    // Waiting voice draft exposes Listen/Stop in the composer menu and respects
    // browser voice opt-in filtering.
    let mut waiting = composer_items(true, true, false, ComposerVoiceNote::Waiting, true, &keys());
    assert_eq!(
        labels(&waiting),
        [
            "Attach file…",
            "Record voice message",
            "Listen to waiting voice message",
            "Emoji…",
            "Line break",
            "Clear draft"
        ]
    );
    let mut browser_off = waiting.clone();
    filter_for_platform_with_voice(&mut browser_off, Platform::Browser, false);
    assert!(!labels(&browser_off).contains(&"Listen to waiting voice message"));
    filter_for_platform_with_voice(&mut waiting, Platform::Browser, true);
    assert!(labels(&waiting).contains(&"Listen to waiting voice message"));
    assert_eq!(
        labels(&composer_items(
            true,
            true,
            false,
            ComposerVoiceNote::Playing,
            true,
            &keys()
        )),
        [
            "Attach file…",
            "Record voice message",
            "Stop waiting voice message",
            "Emoji…",
            "Line break",
            "Clear draft"
        ]
    );
    // No word about pasting: that is the terminal's.
    assert!(
        composer_items(true, false, false, ComposerVoiceNote::None, true, &keys())
            .iter()
            .all(|item| !item.label.contains("Paste"))
    );
}

fn menu(count: usize, anchor: (u16, u16)) -> Menu {
    let items = (0..count)
        .map(|n| Item::new(&format!("Entry {n}"), "Ctrl-X", Run::OpenLink))
        .collect();
    let anchor = Anchor::at(anchor.0, anchor.1);
    Menu::new(room_target(), "", items, anchor).unwrap()
}

#[test]
fn nothing_to_offer_is_no_menu() {
    let target = room_target();
    assert!(Menu::new(target, "", Vec::new(), Anchor::at(0, 0)).is_none());
}

#[test]
fn the_menu_stays_on_screen() {
    let screen = Rect::new(0, 0, 80, 24);
    // In the open: right below the pointer.
    let (rect, first) = menu(5, (10, 5)).place(screen).unwrap();
    assert_eq!((rect.x, rect.y, rect.height, first), (10, 6, 7, 0));
    // Wherever it is asked for, and whatever the size of the screen, it is
    // inside, and the selected entry is among those shown.
    for (width, height) in [(80, 24), (30, 8), (12, 4), (8, 3), (200, 60)] {
        let screen = Rect::new(0, 0, width, height);
        for anchor in [
            (0, 0),
            (width - 1, 0),
            (0, height - 1),
            (width - 1, height - 1),
            (width / 2, height / 2),
            (u16::MAX, u16::MAX),
        ] {
            for selected in [0, 4, 8] {
                let mut menu = menu(9, anchor);
                menu.selected = selected;
                let (rect, first) = menu.place(screen).unwrap();
                let what = format!("{width}x{height} at {anchor:?}");
                assert!(rect.width >= 3 && rect.height >= 3, "{what}");
                assert_eq!(screen.intersection(rect), rect, "{what}");
                let shown = (rect.height - 2) as usize;
                assert!((first..first + shown).contains(&selected), "{what}");
                assert!(first + shown <= 9, "{what}");
            }
        }
    }
    // Near the bottom it opens upwards, and does not cover its anchor row.
    let (rect, _) = menu(5, (10, 22)).place(screen).unwrap();
    assert_eq!(rect.bottom(), 22);
    // About something of several rows: below it, or above all of it.
    let mut tall = menu(5, (10, 0));
    tall.anchor = Anchor::below(Rect::new(4, 8, 30, 3), 2);
    let (rect, _) = tall.place(screen).unwrap();
    assert_eq!((rect.x, rect.y), (6, 11));
    tall.anchor = Anchor::below(Rect::new(4, 18, 30, 3), 2);
    let (rect, _) = tall.place(screen).unwrap();
    assert_eq!(rect.bottom(), 18);
    // Too small for anything.
    assert!(menu(5, (0, 0)).place(Rect::new(0, 0, 7, 10)).is_none());
    assert!(menu(5, (0, 0)).place(Rect::new(0, 0, 40, 2)).is_none());
    // Not at the origin either.
    let offset = Rect::new(5, 3, 20, 6);
    let (rect, _) = menu(9, (0, 0)).place(offset).unwrap();
    assert_eq!(offset.intersection(rect), rect);
}

#[test]
fn moving_goes_round_and_letters_only_select() {
    let items = vec![
        Item::new("Reply", "", Run::Do(Action::Reply)),
        Item::new("React…", "", Run::Do(Action::React)),
        Item::new("Delete", "", Run::Do(Action::Delete)),
    ];
    let target = room_target();
    let mut menu = Menu::new(target, "", items, Anchor::at(0, 0)).unwrap();
    menu.go(Move::Up);
    assert_eq!(menu.selected, 2);
    menu.go(Move::Down);
    assert_eq!(menu.selected, 0);
    menu.jump('r');
    assert_eq!(menu.selected, 1);
    menu.jump('R');
    assert_eq!(menu.selected, 0);
    menu.jump('d');
    assert_eq!(menu.selected, 2);
    menu.jump('x');
    assert_eq!(menu.selected, 2);
    assert_eq!(menu.run_at(2), Some(Run::Do(Action::Delete)));
    assert_eq!(menu.run_at(3), None);
}

#[test]
fn delete_asks_before_it_runs() {
    let items = message_items(&text(true), CONNECTED, &keys());
    let delete = items
        .iter()
        .position(|item| item.label == "Delete")
        .unwrap();
    assert!(items[delete].confirm.is_some());
    // Nothing else asks; discarding what was never sent does not either.
    assert_eq!(
        items.iter().filter(|item| item.confirm.is_some()).count(),
        1
    );
    let mut failed = text(true);
    failed.state = SendState::Failed;
    let unsent = message_items(&failed, CONNECTED, &keys());
    assert!(unsent.iter().all(|item| item.confirm.is_none()));

    let target = room_target();
    let menu = Menu::new(target, "", items, Anchor::at(0, 0)).unwrap();
    let run = Some(Run::Do(Action::Delete));
    assert_eq!((menu.asks_first(0), menu.asks_first(delete)), (None, run));
    assert_eq!(menu.items[delete].confirm, Some("Again to delete"));
    // The question fits whatever else is in the menu, also without a key.
    let mut bare = keys();
    for action in [
        Action::Delete,
        Action::Reply,
        Action::Copy,
        Action::OpenThread,
        Action::MessageDetails,
    ] {
        bare.unbind_action(Context::Timeline, action).unwrap();
    }
    let mut short = text(true);
    short.item = None;
    let facts = MessageFacts {
        in_thread: true,
        ..MessageFacts::default()
    };
    let mut items = message_items(&short, facts, &bare);
    // Without the one entry wider than the question.
    items.retain(|item| item.run != Some(Run::Do(Action::DeleteWithReason)));
    let narrow = Menu::new(room_target(), "", items, Anchor::at(0, 0)).unwrap();
    let (rect, _) = narrow.place(Rect::new(0, 0, 80, 24)).unwrap();
    assert_eq!(rect.width as usize, width("Again to delete") + 4);
    // A message that changed is not what its menu was made for.
    let mut wanted = MessageRef {
        room_id: "!r".into(),
        thread: None,
        id: "m1".into(),
        ids_of: 0,
        item: None,
        index: 0,
        state: SendState::Sending,
        kind: MsgKind::Text,
        on_server: false,
        pinned: false,
    };
    let mut message = text(true);
    message.item = Some(ItemRef::Transaction("t".into()));
    message.state = SendState::Sending;
    assert!(wanted.fits(&message));
    message.state = SendState::Sent;
    assert!(!wanted.fits(&message));
    wanted.state = SendState::Sent;
    message.item = Some(ItemRef::Event("$e".into()));
    assert!(!wanted.fits(&message));
    wanted.on_server = true;
    assert!(wanted.fits(&message));
    message.kind = MsgKind::Redacted;
    assert!(!wanted.fits(&message));
}

#[test]
fn links_to_messages() {
    assert_eq!(
        permalink(
            "!room:example.org",
            "$event:example.org",
            Some("@me:home.example")
        )
        .as_deref(),
        Some("https://matrix.to/#/!room:example.org/$event:example.org?via=home.example")
    );
    assert!(
        permalink("!room:example.org", "$abc", None)
            .unwrap()
            .starts_with("https://matrix.to/#/!room:example.org/$abc")
    );
    // The demo's rooms and messages have no address.
    assert_eq!(permalink("rust", "$event", None), None);
    assert_eq!(permalink("!room:example.org", "", None), None);
}

#[test]
fn remote_message_offers_ignore_and_report_with_custom_confirm_labels() {
    let mut message = text(false);
    message.sender_id = Some("@bob:example.org".into());

    let items = message_items(&message, CONNECTED, &keys());
    assert!(
        items
            .iter()
            .any(|i| i.label == "Report…" && i.confirm.is_none())
    );
    let ignore_at = items
        .iter()
        .position(|i| i.run == Some(Run::IgnoreUser))
        .unwrap();
    assert_eq!(items[ignore_at].label, "Ignore user");
    assert_eq!(items[ignore_at].confirm, Some("Again to ignore"));

    let unignore_facts = MessageFacts {
        sender_ignored: true,
        ..CONNECTED
    };
    let items = message_items(&message, unignore_facts, &keys());
    let unignore_at = items
        .iter()
        .position(|i| i.run == Some(Run::UnignoreUser))
        .unwrap();
    assert_eq!(items[unignore_at].label, "Stop ignoring");
    assert_eq!(items[unignore_at].confirm, Some("Again to stop ignoring"));
}
