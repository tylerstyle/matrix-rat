use super::*;
use crate::way_out::WayOut;

fn room(target: &str, via: &[&str]) -> Result<Address, String> {
    Ok(Address::Room {
        target: target.to_owned(),
        via: via.iter().map(|s| (*s).to_owned()).collect(),
    })
}

/// The sigil was cut off as the first byte, which panicked on an id starting with
/// a letter of more than one byte (as from a tombstone's replacement room).
#[test]
fn a_room_id_starting_with_a_letter_beyond_ascii_is_refused_without_a_panic() {
    assert_eq!(checked_room_id("é!abc:example.org"), None);
    assert_eq!(checked_room("ü#room:example.org"), None);
    assert_eq!(server_of_room("€x:example.org"), None);
    assert_eq!(
        checked_room_id("!abc:example.org"),
        Some("!abc:example.org".to_owned())
    );
}

#[test]
fn aliases_and_ids() {
    assert_eq!(
        parse_address("#rust:matrix.org"),
        room("#rust:matrix.org", &[])
    );
    assert_eq!(
        parse_address("  <#rust:matrix.org>\n"),
        room("#rust:matrix.org", &[])
    );
    assert_eq!(
        parse_address("!abc123:example.org"),
        room("!abc123:example.org", &[])
    );
    assert_eq!(
        parse_address("!abc123:example.org?via=example.org&via=matrix.org"),
        room("!abc123:example.org", &["example.org", "matrix.org"])
    );
    assert_eq!(
        parse_address("!abc123:example.org example.org, via=matrix.org:8448"),
        room("!abc123:example.org", &["example.org", "matrix.org:8448"])
    );
    assert_eq!(
        parse_address("@alice:example.org"),
        Ok(Address::User("@alice:example.org".to_owned()))
    );
}

#[test]
fn matrix_to_links() {
    assert_eq!(
        parse_address("https://matrix.to/#/#rust:matrix.org"),
        room("#rust:matrix.org", &[])
    );
    assert_eq!(
        parse_address("https://matrix.to/#/%23rust%3Amatrix.org"),
        room("#rust:matrix.org", &[])
    );
    assert_eq!(
        parse_address("https://matrix.to/#/!abc:example.org?via=example.org&via=matrix.org"),
        room("!abc:example.org", &["example.org", "matrix.org"])
    );
    // A link to a message identifies both its room and event.
    assert_eq!(
        parse_address("https://matrix.to/#/!abc:example.org/$event?via=example.org"),
        Ok(Address::Event {
            room: "!abc:example.org".to_owned(),
            event: "$event".to_owned(),
            via: vec!["example.org".to_owned()],
        })
    );
    assert_eq!(
        parse_address("https://matrix.to/#/@bob:example.org"),
        Ok(Address::User("@bob:example.org".to_owned()))
    );
    assert!(parse_address("https://matrix.to/#/").is_err());
    assert!(parse_address("https://matrix.to/#/nonsense").is_err());
}

#[test]
fn browse_recognises_room_addresses_and_links() {
    let mut form = NewPopup::new(Stage::Browse);
    let mut address = |text: &str| {
        form.dir_query.set(text);
        form.dir_address()
    };
    let found = |target: &str, via: &[&str]| {
        Some(BrowseTarget::Room {
            target: target.to_owned(),
            via: via.iter().map(|&s| s.to_owned()).collect(),
        })
    };
    assert_eq!(address("#rust:matrix.org"), found("#rust:matrix.org", &[]));
    assert_eq!(
        address("  https://matrix.to/#/%23rust%3Amatrix.org  "),
        found("#rust:matrix.org", &[])
    );
    assert_eq!(
        address("https://matrix.to/#/!abc:example.org?via=other.org"),
        found("!abc:example.org", &["other.org"])
    );
    // A link to a message: its room.
    assert_eq!(
        address("https://matrix.to/#/!abc:example.org/$event?via=example.org"),
        found("!abc:example.org", &["example.org"])
    );
    // A person, by their ID or a link to them.
    for person in ["@bob:example.org", "https://matrix.to/#/@bob:example.org"] {
        assert_eq!(
            address(person),
            Some(BrowseTarget::Person("@bob:example.org".to_owned())),
            "{person}"
        );
    }
    for words in [
        "",
        "rust",
        "#rust",
        "rust:matrix.org",
        "https://example.org",
    ] {
        assert_eq!(address(words), None, "{words}");
    }
}

#[test]
fn matrix_scheme_links() {
    assert_eq!(
        parse_address("matrix:r/rust:matrix.org"),
        room("#rust:matrix.org", &[])
    );
    assert_eq!(
        parse_address("matrix:roomid/abc:example.org?via=example.org&action=join"),
        room("!abc:example.org", &["example.org"])
    );
    assert_eq!(
        parse_address("matrix:roomid/abc:example.org/e/event?via=example.org"),
        Ok(Address::Event {
            room: "!abc:example.org".to_owned(),
            event: "$event".to_owned(),
            via: vec!["example.org".to_owned()],
        })
    );
    assert_eq!(
        parse_address("matrix:u/bob:example.org?action=chat"),
        Ok(Address::User("@bob:example.org".to_owned()))
    );
    assert!(parse_address("matrix:nothing").is_err());
}

#[test]
fn garbage_is_refused_with_a_sentence() {
    for input in [
        "",
        "   ",
        "rust",
        "#rust",
        "#:matrix.org extra words here!",
        "https://example.org/#/#rust:matrix.org",
        "!abc:example.org not_a_server!",
        "#rust:matrix.org\u{1b}[31m",
        "$event:example.org",
        "javascript:alert(1)",
    ] {
        let err = parse_address(input).expect_err(input);
        assert!(err.ends_with('.'), "{input:?}: {err}");
        assert!(!err.contains('\u{1b}'));
    }
}

#[test]
fn user_ids() {
    assert_eq!(
        parse_user(" @bob:example.org "),
        Ok("@bob:example.org".into())
    );
    assert_eq!(parse_user("bob:example.org"), Ok("@bob:example.org".into()));
    assert_eq!(
        parse_user("https://matrix.to/#/@bob:example.org"),
        Ok("@bob:example.org".into())
    );
    for input in [
        "",
        "bob",
        "@bob",
        "@bob:",
        "@bo b:example.org",
        "#room:example.org",
        "https://matrix.to/#/#room:example.org",
    ] {
        assert!(parse_user(input).is_err(), "{input:?}");
    }
}

#[test]
fn alias_local_parts() {
    assert_eq!(parse_alias_local(" #rats "), Ok("rats".into()));
    assert_eq!(parse_alias_local("rat-room_2"), Ok("rat-room_2".into()));
    for input in ["", "#", "rats:example.org", "two words", "a#b"] {
        assert!(parse_alias_local(input).is_err(), "{input:?}");
    }
}

fn details(members: &[(&str, bool)]) -> RoomDetails {
    RoomDetails {
        name: "Rats".into(),
        can_rename: true,
        can_set_topic: true,
        can_invite: true,
        notify: Some(NotifyLevel::All),
        members: members
            .iter()
            .map(|(name, invited)| RoomMember {
                user_id: format!("@{name}:example.org"),
                name: (*name).to_owned(),
                role: MemberRole::User,
                invited: *invited,
                own: false,
                removable: false,
                ..RoomMember::default()
            })
            .collect(),
        ..RoomDetails::default()
    }
}

#[test]
fn info_rows_follow_permissions_and_the_filter() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Favourite,
            InfoRow::LowPriority,
            InfoRow::Pinned,
            InfoRow::Gallery,
            InfoRow::Leave
        ]
    );
    popup.set_details(details(&[
        ("alice", false),
        ("bob", false),
        ("carol", true),
    ]));
    assert_eq!(popup.rows().len(), 11 + 3);
    popup.set_filter("BO".into());
    assert_eq!(popup.rows().len(), 11 + 1);
    assert_eq!(popup.selected_member().unwrap().name, "bob");
    // Emptying the filter keeps the member selected, wherever it is now.
    popup.set_filter(String::new());
    assert_eq!(popup.selected_member().unwrap().name, "bob");
    popup.set_filter("zzz".into());
    assert_eq!(popup.current(), Some(InfoRow::SettingsToggle));
    // The selection stays with the member when the list changes under it.
    popup.set_filter(String::new());
    popup.select(InfoRow::Member(1));
    popup.set_details(details(&[("zed", false), ("alice", false), ("bob", false)]));
    assert_eq!(popup.selected_member().unwrap().name, "bob");
    // Nothing to edit or invite to without the rights.
    let mut plain = details(&[("alice", false)]);
    plain.can_rename = false;
    plain.can_set_topic = false;
    plain.can_invite = false;
    popup.set_details(plain);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Favourite,
            InfoRow::LowPriority,
            InfoRow::Pinned,
            InfoRow::Gallery,
            InfoRow::Notify,
            InfoRow::OwnName,
            InfoRow::Leave,
            InfoRow::SettingsToggle,
            InfoRow::Member(0)
        ]
    );
    popup.step(100);
    assert_eq!(popup.current(), Some(InfoRow::Member(0)));
    popup.step(-100);
    assert_eq!(popup.current(), Some(InfoRow::Favourite));
}

#[test]
fn an_invitation_can_only_be_declined() {
    let popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Invite);
    assert_eq!(popup.rows(), [InfoRow::Leave]);
    assert_eq!(popup.leave_label(), "Decline invitation");
}

#[test]
fn the_name_input_stops_at_what_a_server_takes_and_the_topic_does_not() {
    let mut form = NewPopup::new(Stage::Create);
    form.name.insert(&"x".repeat(NAME_MAX + 10));
    assert_eq!(form.name.len(), NAME_MAX);
    // A character is never split: 2-byte "é" cannot take the last byte.
    let mut form = NewPopup::new(Stage::CreateSpace);
    form.name.insert(&"x".repeat(NAME_MAX - 1));
    form.name.insert("é");
    assert_eq!(form.name.len(), NAME_MAX - 1);
    form.topic.insert(&"y".repeat(FIELD_MAX + 10));
    assert_eq!(form.topic.len(), FIELD_MAX);
}

#[test]
fn a_popup_opened_anew_keeps_nothing_that_was_said_of_a_person() {
    let mut popup = NewPopup::new(Stage::Invite);
    popup.past = Some(crate::matrix::PastMessages::Shareable);
    popup.user.set("@bob:example.org");
    popup.set_doubt("@bob:example.org".into(), Doubt::NoLongerVerified);
    assert!(!popup.share_offered());
    popup.go(Stage::Invite);
    assert_eq!(popup.doubt(), None);
    assert!(popup.share_offered());
    assert!(popup.share_past);
    // And whoever is in the field is asked about again.
    assert_eq!(popup.person_to_check().as_deref(), Some("@bob:example.org"));
}

#[test]
fn debug_output_names_nothing_private() {
    let mut popup = NewPopup::new(Stage::Create);
    popup.name = "Secret plans".into();
    popup.user = "@bob:example.org".into();
    let text = format!("{popup:?}");
    assert!(!text.contains("Secret") && !text.contains("bob"));
    let mut info = InfoPopup::new("!r:example.org", "Secret plans", RoomKind::Room);
    info.set_details(details(&[("alice", false)]));
    let text = format!("{info:?}");
    assert!(!text.contains("Secret") && !text.contains("alice"));
}

#[test]
fn links_with_empty_parts_are_refused_not_fatal() {
    // The library behind the links indexes into each part of the path; these
    // used to end the program.
    for input in [
        "https://matrix.to/#/!room:host///",
        "https://matrix.to/#///!room:host",
        "https://matrix.to/#////",
        "https://matrix.to/#//",
        "https://matrix.to/#/!room:host//$event",
        "https://matrix.to/#/!room:host/",
        "https://matrix.to/#/%",
        "https://matrix.to/#/?via=example.org",
        "matrix:r//",
        "matrix:r/",
        "matrix:roomid//e/",
        "matrix:///",
        "matrix:",
    ] {
        let _ = parse_address(input);
        let _ = parse_user(input);
    }
    // Nothing but slashes, or an empty part in the middle: not a link to anything.
    for input in [
        "https://matrix.to/#////",
        "https://matrix.to/#/!room:host//$event",
        "matrix:r//",
        "matrix:roomid//e/",
    ] {
        assert!(parse_address(input).is_err(), "{input}");
    }
    // Slashes too many around the address are only untidy.
    for input in [
        "https://matrix.to/#/!room:host/",
        "https://matrix.to/#/!room:host///",
        "https://matrix.to/#///!room:host",
    ] {
        assert_eq!(parse_address(input), room("!room:host", &[]), "{input}");
    }
}

#[test]
fn no_link_can_panic() {
    // Every arrangement of the characters that matter, behind each kind of link.
    let pieces = [
        "/", "%", "?", "#", "!", "@", "$", ":", "a", "%2F", "&via=", "=", "r", "u",
    ];
    let mut tried = 0;
    for base in [
        "https://matrix.to/#/",
        "https://matrix.to/",
        "matrix:",
        "matrix:r/",
        "!",
        "#",
        "@",
    ] {
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    for d in pieces {
                        let input = format!("{base}{a}{b}{c}{d}");
                        let _ = parse_address(&input);
                        let _ = parse_user(&input);
                        tried += 1;
                    }
                }
            }
        }
    }
    assert!(tried > 200_000);
}

#[test]
fn nothing_hides_behind_percent_signs() {
    for input in [
        // Escape, newline, tab and space, encoded.
        "https://matrix.to/#/%23room%1b[31m:example.org",
        "https://matrix.to/#/%23room%0a:example.org",
        "https://matrix.to/#/%23ro%20om:example.org",
        "https://matrix.to/#/!room%09:example.org",
        "https://matrix.to/#/@bob%0a:example.org",
        "matrix:u/bob%0a:example.org",
        "matrix:r/room%1b:example.org",
        "matrix:roomid/room%20x:example.org",
        // Direction overrides and characters that cannot be seen, as they are
        // and encoded.
        "#room\u{202e}moor:example.org",
        "#room\u{200b}:example.org",
        "@bob\u{200b}:example.org",
        "@bob\u{202e}evil:example.org",
        "@bob\u{feff}:example.org",
        "https://matrix.to/#/%40bob%E2%80%8B:example.org",
        "https://matrix.to/#/%23room%E2%80%AE:example.org",
        "!room:example.org?via=exa\u{200b}mple.org",
        "https://matrix.to/#/!room:example.org?via=exa%E2%80%8Bmple.org",
    ] {
        assert!(parse_address(input).is_err(), "{input:?}");
        assert!(parse_user(input).is_err(), "{input:?}");
    }
    // The complaint itself carries nothing of the kind to the screen.
    let err = parse_address("!room:example.org exa\u{202e}mple").unwrap_err();
    assert!(!err.contains('\u{202e}'));
    assert!(parse_alias_local("ra\u{200b}ts").is_err());
    assert!(parse_alias_local("ra\u{202e}ts").is_err());
}

#[test]
fn spellings_of_matrix_to() {
    for input in [
        "http://matrix.to/#/#rust:matrix.org",
        "HTTPS://MATRIX.TO/#/#rust:matrix.org",
        "Https://Matrix.To/#/%23rust:matrix.org",
    ] {
        assert_eq!(
            parse_address(input),
            room("#rust:matrix.org", &[]),
            "{input}"
        );
    }
    assert_eq!(
        parse_user("HTTP://matrix.to/#/@bob:example.org"),
        Ok("@bob:example.org".into())
    );
    // matrix.to, but not a link to anything.
    for input in [
        "https://matrix.to",
        "https://matrix.to/",
        "https://matrix.to/docs",
    ] {
        assert_eq!(parse_address(input).unwrap_err(), BAD_MATRIX_TO, "{input}");
    }
}

#[test]
fn empty_and_malformed_parts() {
    for input in [
        "#:matrix.org",
        "#room:",
        "@:example.org",
        "@bob:",
        "!",
        "!:example.org",
        "!r:host#extra",
        "!r:host/extra",
        "!r:not_a_host!",
        "matrix:r/:example.org",
        "matrix:u/:example.org",
        "matrix://evil.example:999/r/rust:matrix.org",
        "matrix:r/rust:matrix.org#frag",
        "MATRIX://x/r/rust:matrix.org",
    ] {
        assert!(parse_address(input).is_err(), "{input:?}");
    }
    assert!(parse_user(":example.org").is_err());
    assert!(parse_user("@:example.org").is_err());
    // Rooms of the newest version have ids without a server part.
    assert_eq!(
        parse_address("!9xcIvO0s67btxlOiSEwIkDmmmso1C8694gNflknIm1k"),
        room("!9xcIvO0s67btxlOiSEwIkDmmmso1C8694gNflknIm1k", &[])
    );
    // The scheme in capitals is still the scheme.
    assert_eq!(
        parse_address("MATRIX:r/rust:matrix.org"),
        room("#rust:matrix.org", &[])
    );
    // Too long to be anything.
    assert!(parse_address(&format!("#{}:example.org", "a".repeat(300))).is_err());
    assert!(parse_address(&"#".repeat(5000)).is_err());
    assert!(parse_user(&format!("@{}:example.org", "a".repeat(300))).is_err());
}

#[test]
fn servers_to_ask_once_each_and_not_too_many() {
    // Repeats do not crowd out the others, wherever they come from.
    assert_eq!(
        parse_address("!r:a.org a.org a.org, a.org b.org"),
        room("!r:a.org", &["a.org", "b.org"])
    );
    assert_eq!(
        parse_address("!r:a.org?via=a.org&via=a.org&via=b.org a.org c.org"),
        room("!r:a.org", &["a.org", "c.org", "b.org"])
    );
    assert_eq!(
        parse_address("https://matrix.to/#/!r:a.org?via=a.org&via=b.org&via=a.org b.org"),
        room("!r:a.org", &["b.org", "a.org"])
    );
    let many: Vec<String> = (0..40).map(|n| format!("s{n}.org")).collect();
    let Ok(Address::Room { via, .. }) = parse_address(&format!("!r:a.org {}", many.join(" ")))
    else {
        panic!("not a room");
    };
    assert_eq!(via.len(), VIA_MAX);
    assert_eq!(via[0], "s0.org");
    // A comma belongs to the list, not to the address before it.
    assert_eq!(
        parse_address("#rust:matrix.org, matrix.org"),
        room("#rust:matrix.org", &["matrix.org"])
    );
}

#[test]
fn user_ids_in_brackets() {
    assert_eq!(
        parse_user("<@bob:example.org>"),
        Ok("@bob:example.org".into())
    );
    assert_eq!(
        parse_address("<@bob:example.org>"),
        Ok(Address::User("@bob:example.org".into()))
    );
}

#[test]
fn what_is_typed_into_a_field_is_text() {
    assert_eq!(
        clean_input("a\u{1b}[31mb\u{202e}c\td\ne\u{7}"),
        "a[31mbc    d e"
    );
    // Names may hold characters that join others into one picture.
    assert_eq!(
        clean_input("👨\u{200d}👩\u{200d}👧"),
        "👨\u{200d}👩\u{200d}👧"
    );
}

fn child(id: &str) -> SpaceChild {
    SpaceChild {
        room_id: id.to_owned(),
        name: id.trim_start_matches('!').to_owned(),
        joined: true,
        ..SpaceChild::default()
    }
}

fn space_details(children: &[&str], can_edit: bool) -> RoomDetails {
    RoomDetails {
        space: Some(crate::matrix::SpaceDetails {
            children: children.iter().map(|id| child(id)).collect(),
            more: false,
            can_edit,
        }),
        ..details(&[("alice", false)])
    }
}

#[test]
fn a_space_keeps_the_selection_on_its_room_and_drops_questions_that_no_longer_apply() {
    let mut popup = InfoPopup::for_space("!s:example.org", "Space");
    assert_eq!(popup.leave_label(), "Leave space");
    popup.set_details(space_details(&["!a", "!b"], true));
    popup.select(InfoRow::Child(1));
    let question = Confirm::RemoveChild("!b".into());
    assert!(popup.question_stands(&question));
    // A room added in front: the selection and the question stay with "!b".
    popup.set_details(space_details(&["!new", "!a", "!b"], true));
    assert_eq!(popup.selected_child().unwrap().room_id, "!b");
    assert!(popup.question_stands(&question));
    // The right is gone: so is the question.
    popup.set_details(space_details(&["!new", "!a", "!b"], false));
    assert!(!popup.question_stands(&question));
    popup.set_details(space_details(&["!new", "!a", "!b"], true));
    assert!(popup.question_stands(&question));
    // Not known (any more), it goes by the defaults, and is as good as none.
    let mut pending = space_details(&["!new", "!a", "!b"], true);
    pending.permissions_pending = true;
    popup.set_details(pending);
    assert!(!popup.question_stands(&question));
    popup.set_details(space_details(&["!new", "!a"], true));
    assert!(!popup.question_stands(&question));

    // A room's info: the question about its space goes when the space does.
    let mut room = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let work = SpaceRef {
        id: "!work:example.org".into(),
        name: "Work".into(),
        can_edit: true,
    };
    room.set_space_context(Some(work.clone()), true);
    room.select(InfoRow::RemoveFromSpace);
    let question = Confirm::RemoveFromSpace(work.id.clone());
    room.set_space_context(Some(work.clone()), false);
    assert!(room.question_stands(&question));
    assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
    // Another space is not the one it was asked about.
    let other = SpaceRef {
        id: "!other:example.org".into(),
        ..work.clone()
    };
    room.set_space_context(Some(other), false);
    assert!(!room.question_stands(&question));
    assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
    // Nor while we may no longer change the space.
    let read_only = SpaceRef {
        can_edit: false,
        ..work
    };
    room.set_space_context(Some(read_only), false);
    assert!(!room.question_stands(&question));
    assert_eq!(room.current(), Some(InfoRow::RemoveFromSpace));
    room.set_space_context(None, false);
    assert!(!room.question_stands(&question));
    // Its row is gone, and none is highlighted: not Leave, which has come to its place.
    assert_eq!(room.current(), None);
    assert!(
        !format!(
            "{:?}",
            SpaceRef {
                id: "!secret:example.org".into(),
                name: "Secret".into(),
                can_edit: true
            }
        )
        .contains("ecret")
    );
}

#[test]
fn a_private_space_has_no_slot_for_encryption() {
    let mut form = NewPopup::new(Stage::CreateSpace);
    form.focus = NewPopup::ACCESS;
    form.step(1);
    assert_eq!(form.focus, NewPopup::BUTTON);
    form.step(-1);
    assert_eq!(form.focus, NewPopup::ACCESS);
    assert!(!form.flip(NewPopup::EXTRA));
    assert!(form.flip(NewPopup::ACCESS));
    form.step(1);
    assert_eq!(form.focus, NewPopup::EXTRA);
    assert!(form.field_mut().is_some());
}

#[test]
fn form_state() {
    let mut form = NewPopup::new(Stage::Choose);
    assert!(!form.single && form.field_mut().is_none());
    assert_eq!(Stage::CHOICES[form.choice], Stage::Browse);
    form.step(-1);
    assert_eq!(form.choice, Stage::CHOICES.len() - 1);
    assert_eq!(Stage::CHOICES[form.choice], Stage::CreateSpace);
    form.step(-1);
    assert_eq!(form.choice, 2);
    form.go(Stage::CHOICES[form.choice]);
    assert_eq!(form.stage, Stage::Create);
    // Name, topic, a switch, the encryption switch, the button.
    form.field_mut().unwrap().insert("n");
    form.step(2);
    assert!(form.field_mut().is_none() && form.flip(NewPopup::ACCESS));
    assert!(form.public);
    form.step(1);
    form.field_mut().unwrap().insert("a");
    assert_eq!((form.name.as_str(), form.alias.as_str()), ("n", "a"));
    assert!(!form.flip(NewPopup::EXTRA) && form.encrypted);
    form.flip(NewPopup::ACCESS);
    assert!(form.field_mut().is_none() && form.flip(NewPopup::EXTRA) && !form.encrypted);
    form.step(1);
    form.step(1);
    assert_eq!(form.focus, NewPopup::NAME);
    // Going elsewhere drops the complaint, not what was typed.
    form.error = Some("no".into());
    form.go(Stage::Browse);
    assert!(form.error.is_none());
    form.go(Stage::Create);
    assert_eq!(form.name, "n");
}

#[test]
fn questions_and_edits_end_when_their_reason_does() {
    let mut list = details(&[("alice", false), ("bob", false)]);
    list.members[1].removable = true;
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.set_details(list.clone());
    popup.select(InfoRow::Member(1));
    // The member is still there and still removable: the question stands.
    let remove = Confirm::Remove("@bob:example.org".into());
    popup.set_details(list.clone());
    assert!(popup.question_stands(&remove));
    // No longer removable, or gone.
    let mut demoted = list.clone();
    demoted.members[1].removable = false;
    popup.set_details(demoted);
    assert!(!popup.question_stands(&remove));
    let chat = Confirm::NewChat("@bob:example.org".into());
    assert!(popup.question_stands(&chat));
    // (Of somebody else it is not, and those who are not banned cannot be let in again.)
    popup.select(InfoRow::Member(0));
    assert!(!popup.question_stands(&chat));
    popup.select(InfoRow::Member(1));
    let unban = Confirm::Unban("@bob:example.org".into());
    assert!(!popup.question_stands(&unban));
    let mut banned = list.clone();
    banned.members[1].unbannable = true;
    popup.set_details(banned);
    assert!(popup.question_stands(&unban) && popup.question_stands(&chat));
    popup.set_details(details(&[("alice", false)]));
    assert!(!popup.question_stands(&chat));
    // It is about the row that is selected, and only while nothing is under way.
    popup.select(InfoRow::Leave);
    assert!(popup.question_stands(&Confirm::Leave));
    popup.wait_for(Pending::Leave, WayOut::Leave.busy());
    assert!(!popup.question_stands(&Confirm::Leave));
    assert!(popup.answered(Pending::Leave));
    popup.select(InfoRow::Favourite);
    assert!(!popup.question_stands(&Confirm::Leave));
    // An edit we lost the right to make is over, and says why.
    popup.on_top = OnTop::Field(InfoRow::Topic, "new".into());
    let mut plain = details(&[("alice", false)]);
    plain.can_set_topic = false;
    popup.set_details(plain);
    assert!(popup.on_top.field().is_none() && popup.error.is_some());
}

/// The one that is highlighted, if it is on our own server and we may change them.
#[test]
fn a_question_about_an_address_is_about_one_that_can_be_deleted() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut list = details(&[("alice", true)]);
    list.canonical_alias = Some("#main:elsewhere.org".into());
    list.local_aliases = vec!["#rats:example.org".into(), "#mice:example.org".into()];
    list.settings_power.can_aliases = true;
    popup.set_details(list.clone());
    let entries = address_entries(&list);
    for (at, entry) in entries.iter().enumerate() {
        popup.on_top = OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::new(),
            focus: 1,
            selected: at,
            error: None,
            notice: None,
        });
        for other in &entries {
            let may = other.alias == entry.alias && entry.is_local;
            assert_eq!(popup.may_delete(&other.alias), may);
        }
        popup.busy = Some("Saving…");
        assert!(!popup.may_delete(&entry.alias));
        popup.busy = None;
        popup.details.as_mut().unwrap().settings_power.can_aliases = false;
        assert!(!popup.may_delete(&entry.alias));
        popup.set_details(list.clone());
    }
    assert_eq!(entries.iter().filter(|entry| entry.is_local).count(), 2);
    popup.on_top = OnTop::Nothing;
    assert!(!popup.may_delete("#rats:example.org"));
}

#[test]
fn an_accepted_invitation_becomes_a_room() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Invite);
    popup.set_kind(RoomKind::Favourite);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Favourite,
            InfoRow::LowPriority,
            InfoRow::Pinned,
            InfoRow::Gallery,
            InfoRow::Leave
        ]
    );
    assert_eq!(popup.leave_label(), "Leave room");
}

#[test]
fn up_from_the_first_row_scrolls_to_the_top() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.set_details(details(&[("alice", false)]));
    popup.scroll = 5;
    popup.step(-1);
    assert_eq!((popup.selected, popup.scroll), (0, 4));
    popup.step(-10);
    assert_eq!(popup.scroll, 0);
    assert!(!popup.reveal);
    popup.step(1);
    assert!(popup.selected == 1 && popup.reveal);
}

#[test]
fn only_the_awaited_answer_ends_the_wait() {
    use crate::matrix::Change;
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.wait_for(Pending::Step(2), "Removing…");
    assert!(!popup.answered(Pending::Change(Change::Name)));
    assert!(!popup.answered(Pending::Step(1)));
    assert!(!popup.answered(Pending::Chat(1)));
    assert!(popup.busy.is_some());
    assert!(popup.answered(Pending::Step(2)));
    assert!(popup.busy.is_none() && popup.pending.is_none());
    assert!(!popup.answered(Pending::Step(2)));
}

#[test]
fn debug_output_of_addresses_and_questions() {
    let text = format!(
        "{:?} {:?} {:?} {:?} {:?} {:?}",
        parse_address("#secret:example.org").unwrap(),
        parse_address("@bob:example.org").unwrap(),
        Confirm::Remove("@bob:example.org".into()),
        Confirm::NewChat("@bob:example.org".into()),
        BrowseTarget::Room {
            target: "#secret:example.org".into(),
            via: vec!["hidden.example".into()],
        },
        BrowseTarget::Person("@bob:example.org".into()),
    );
    assert!(
        !text.contains("secret") && !text.contains("bob") && !text.contains("hidden"),
        "{text}"
    );
    assert!(text.contains("BrowseTarget::Room(via 1 servers)"), "{text}");
    assert_eq!(
        confirm_keys("Enter again, Esc to stay · and more"),
        "Enter again, Esc to stay"
    );
    assert_eq!(confirm_keys("no more"), "no more");
}

#[test]
fn role_display_and_moderation_prompts_cover_custom_levels_guard_and_redacted_debug() {
    assert_eq!(member_role_display(MemberRole::Owner, i64::MAX), "owner");
    assert_eq!(member_role_display(MemberRole::Admin, 100), "admin");
    assert_eq!(member_role_display(MemberRole::Moderator, 50), "moderator");
    assert_eq!(member_role_display(MemberRole::User, 0), "");
    assert_eq!(member_role_display(MemberRole::Moderator, 75), "75");
    assert_eq!(member_role_display(MemberRole::User, -5), "-5");

    let custom_mod = RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        role: MemberRole::Moderator,
        power_level: 75,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    };
    let mut chooser = RoleChooser::new(
        &Person::from_member(&custom_mod, true),
        Own {
            creator: false,
            level: 80,
            admins: 1,
        },
    );
    assert_eq!(
        chooser.options,
        [(75, "Custom"), (50, "Moderator"), (0, "Default")]
    );
    assert_eq!(chooser.chosen(), Some((75, "Custom")));
    assert!(!chooser.needs_last_admin_confirm(50));
    assert!(chooser.select(2));
    assert_eq!(chooser.chosen(), Some((0, "Default")));

    let sole_admin = RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        role: MemberRole::Admin,
        power_level: 100,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    };
    let self_admin_chooser = RoleChooser::new(
        &Person::from_member(&sole_admin, true),
        Own {
            creator: false,
            level: 100,
            admins: 1,
        },
    );
    assert!(self_admin_chooser.needs_last_admin_confirm(50));
    assert!(!self_admin_chooser.needs_last_admin_confirm(100));

    let other = RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        role: MemberRole::Admin,
        power_level: 100,
        own: false,
        role_editable: true,
        ..RoomMember::default()
    };
    let chooser_other = RoleChooser::new(
        &Person::from_member(&other, true),
        Own {
            creator: true,
            level: 100,
            admins: 1,
        },
    );
    assert!(!chooser_other.needs_last_admin_confirm(50));

    let mut ban = BanPrompt::new("@bob:example.org".into(), "Bob Secret".into());
    ban.reason.set("spamming links");
    let debug = format!(
        "{:?} {:?} {:?}",
        ban,
        chooser_other,
        Confirm::Unban("@bob:example.org".into())
    );
    for secret in ["bob", "Bob", "Secret", "spamming", "alice"] {
        assert!(!debug.contains(secret), "{debug}");
    }
}

#[test]
fn knock_requests_rows_selection_and_permission_guards() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let alice = RoomKnockRequest {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        reason: Some("secret reason".into()),
        acceptable: true,
        declinable: true,
        bannable: true,
    };
    let bob = RoomKnockRequest {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        reason: None,
        acceptable: true,
        declinable: true,
        bannable: true,
    };
    let mut d = details(&[("mod", false)]);
    d.knock_requests = vec![alice.clone(), bob.clone()];
    popup.set_details(d);

    // Knock requests appear above Members and remain visible when filtering members.
    popup.set_filter("zzz".to_owned());
    let rows = popup.rows();
    assert!(rows.contains(&InfoRow::KnockRequest(0)));
    assert!(rows.contains(&InfoRow::KnockRequest(1)));
    assert!(!rows.iter().any(|r| matches!(r, InfoRow::Member(_))));

    // Select Bob (index 1); removing Alice shifts Bob to index 0, keeping Bob selected.
    popup.select(InfoRow::KnockRequest(1));
    assert_eq!(
        popup.selected_knock_request().map(|k| k.user_id.as_str()),
        Some("@bob:example.org")
    );
    let question = Confirm::DeclineKnock("@bob:example.org".into());
    assert!(popup.question_stands(&question));
    popup.on_top = OnTop::Reason(BanPrompt::for_knock(
        "@bob:example.org".into(),
        "Bob".into(),
    ));
    let dbg = format!("{:?} {:?}", question, popup.on_top.reason().unwrap());
    assert!(!dbg.contains("bob") && !dbg.contains("Bob"), "{dbg}");

    let mut d2 = details(&[("mod", false)]);
    let mut bob_no_ban = bob;
    bob_no_ban.declinable = false;
    bob_no_ban.bannable = false;
    d2.knock_requests = vec![bob_no_ban];
    popup.set_details(d2);
    assert_eq!(popup.current(), Some(InfoRow::KnockRequest(0)));
    assert!(!popup.question_stands(&question));
    assert!(popup.on_top.reason().is_none());
    assert!(
        popup
            .error
            .as_deref()
            .is_some_and(|e| e.contains("no longer allowed to ban"))
    );
}

#[test]
fn address_entries_normalize_and_permissions_validation() {
    let mut d = details(&[("admin", false)]);
    d.canonical_alias = Some("#main:example.org".into());
    d.alt_aliases = vec!["#alt:example.org".into(), "#main:example.org".into()];
    d.local_aliases = vec!["#main:example.org".into(), "#local-only:example.org".into()];
    let entries = address_entries(&d);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].alias, "#main:example.org");
    assert!(entries[0].is_canonical && entries[0].is_alt && entries[0].is_local);
    assert_eq!(entries[1].alias, "#alt:example.org");
    assert!(!entries[1].is_canonical && entries[1].is_alt && !entries[1].is_local);
    assert_eq!(entries[2].alias, "#local-only:example.org");
    assert!(!entries[2].is_canonical && !entries[2].is_alt && entries[2].is_local);

    assert_eq!(
        normalize_alias_input("chat", Some("example.org")).as_deref(),
        Ok("#chat:example.org")
    );
    assert_eq!(
        normalize_alias_input(" #other:matrix.org ", Some("example.org")).as_deref(),
        Ok("#other:matrix.org")
    );
    assert!(normalize_alias_input("chat", None).is_err());
    assert!(normalize_alias_input("   ", Some("example.org")).is_err());
    assert!(normalize_alias_input("bad alias", Some("example.org")).is_err());

    // Permissions draft validation: non-creator level cap & self-lockout guard.
    let mut perm_details = details(&[("mod", false)]);
    perm_details.own_power_level = 50;
    perm_details.settings_power.can_permissions = true;
    perm_details.permissions = RoomPermissions {
        change_settings: 50,
        power_levels_event_level: 50,
        explicit_power_levels_rule: false,
        ..RoomPermissions::default()
    };
    let mut too_high = PermissionsEdit::of(perm_details.permissions);
    too_high.next.ban = 100;
    assert!(validate_permissions_draft(&perm_details, &too_high).is_err());

    // Without permission, validation refuses.
    perm_details.settings_power.can_permissions = false;
    let unchanged = PermissionsEdit::of(perm_details.permissions);
    assert!(validate_permissions_draft(&perm_details, &unchanged).is_err());

    // Self-lockout when raising `change_settings` above own level even with lower PL cap check.
    perm_details.settings_power.can_permissions = true;
    perm_details.own_power_level = 75;
    let mut ok_mod = PermissionsEdit::of(perm_details.permissions);
    ok_mod.next.ban = 50;
    assert!(validate_permissions_draft(&perm_details, &ok_mod).is_ok());

    // Another admin lowered one while the window was open: it was not raised here.
    let mut left_alone = PermissionsEdit::of(RoomPermissions {
        ban: 100,
        change_settings: 100,
        ..perm_details.permissions
    });
    left_alone.next.invite = 50;
    assert_eq!(
        validate_permissions_draft(&perm_details, &left_alone),
        Ok(())
    );

    // Creator bypasses numeric limits.
    perm_details.own_is_creator = true;
    perm_details.own_power_level = i64::MAX;
    assert!(validate_permissions_draft(&perm_details, &too_high).is_ok());
}

#[test]
fn upgrading_is_greyed_without_the_power_in_a_bridged_room_and_once_replaced() {
    use crate::matrix::RoomSettingsPower;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    // Nothing known yet: nothing to do.
    assert_eq!(popup.upgrade_refused(), None);
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    let mut d = details(&[("admin", false)]);
    d.settings_power = RoomSettingsPower {
        can_upgrade: true,
        ..RoomSettingsPower::default()
    };
    popup.set_details(d.clone());
    assert_eq!(popup.upgrade_refused(), None);
    assert!(popup.setting_editable(RoomSetting::Upgrade));
    assert!(popup.settings().contains(&RoomSetting::Upgrade));
    // Bridged: the words the plan gives.
    popup.bridged = true;
    assert_eq!(popup.upgrade_refused(), Some(BRIDGED_NO_UPGRADE));
    assert_eq!(BRIDGED_NO_UPGRADE, "A bridged room can't be upgraded here.");
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    popup.bridged = false;
    // Without the power to close the room.
    let mut weak = d.clone();
    weak.settings_power.can_upgrade = false;
    popup.set_details(weak);
    assert_eq!(popup.upgrade_refused(), Some(NO_UPGRADE_RIGHTS));
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    // Without the power, bridged or not, the power is the reason.
    popup.bridged = true;
    assert_eq!(popup.upgrade_refused(), Some(NO_UPGRADE_RIGHTS));
    popup.bridged = false;
    // The permissions not arrived yet (just joined): that is the reason, not the
    // rights, whatever the defaults meanwhile say; and an open confirmation goes.
    let mut pending = d.clone();
    pending.settings_power.can_upgrade = false;
    pending.permissions_pending = true;
    popup.set_details(pending.clone());
    assert_eq!(popup.upgrade_refused(), Some(PERMISSIONS_NOT_YET));
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
        focus: 2,
        error: None,
        scroll: 0,
    });
    popup.set_details(pending);
    assert!(popup.on_top.page().is_none());
    assert_eq!(popup.error.as_deref(), Some(PERMISSIONS_NOT_YET));
    popup.error = None;
    popup.set_details(d.clone());
    assert_eq!(popup.upgrade_refused(), None);
    // Replaced already.
    let mut done = d.clone();
    done.tombstoned = true;
    popup.set_details(done);
    assert_eq!(popup.upgrade_refused(), Some(UPGRADED_ALREADY));
    assert!(!popup.setting_editable(RoomSetting::Upgrade));
    // A space is not upgraded from here: its rooms would stay with the old one.
    let mut space = InfoPopup::for_space("!s:example.org", "Space");
    space.set_details(d);
    assert!(!space.settings().contains(&RoomSetting::Upgrade));
    assert!(!space.setting_editable(RoomSetting::Upgrade));
}

#[test]
fn the_upgrade_confirmation_goes_with_the_power_but_waits_for_its_own_answer() {
    use crate::matrix::RoomSettingsPower;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut d = details(&[("admin", false)]);
    d.settings_power = RoomSettingsPower {
        can_upgrade: true,
        ..RoomSettingsPower::default()
    };
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
        focus: 2,
        error: None,
        scroll: 0,
    });
    let mut weak = d.clone();
    weak.settings_power.can_upgrade = false;
    popup.set_details(weak);
    assert!(popup.on_top.page().is_none());
    assert!(
        popup
            .error
            .as_deref()
            .is_some_and(|e| e.contains("upgrade"))
    );
    // Under way: the tombstone the upgrade itself makes does not withdraw it.
    popup.error = None;
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::UpgradeConfirm {
        focus: 1,
        error: None,
        scroll: 0,
    });
    popup.wait_for(Pending::Upgrade(7), "Upgrading the room…");
    let mut done = d.clone();
    done.tombstoned = true;
    popup.set_details(done.clone());
    assert!(popup.on_top.page().is_some());
    // Not under way (upgraded elsewhere): withdrawn, and said why.
    assert!(popup.answered(Pending::Upgrade(7)));
    popup.set_details(done);
    assert!(popup.on_top.page().is_none());
    assert_eq!(popup.notice.as_deref(), Some(UPGRADED_ALREADY));
}

#[test]
fn bridges_found_while_the_upgrade_is_confirmed_withdraw_it() {
    use crate::matrix::RoomSettingsPower;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut d = details(&[("admin", false)]);
    d.settings_power = RoomSettingsPower {
        can_upgrade: true,
        ..RoomSettingsPower::default()
    };
    popup.set_details(d);
    let confirm = || {
        OnTop::Page(SettingSubview::UpgradeConfirm {
            focus: 2,
            error: None,
            scroll: 0,
        })
    };
    // None found: it stays.
    popup.on_top = confirm();
    popup.set_bridged(false);
    assert!(popup.on_top.page().is_some());
    assert_eq!(popup.error, None);
    // Found: withdrawn, with the reason the row gives too.
    popup.set_bridged(true);
    assert!(popup.on_top.page().is_none());
    assert_eq!(popup.error.as_deref(), Some(BRIDGED_NO_UPGRADE));
    assert_eq!(popup.upgrade_refused(), Some(BRIDGED_NO_UPGRADE));
    // Under way already: its answer is waited for.
    popup.error = None;
    popup.set_bridged(false);
    popup.on_top = confirm();
    popup.wait_for(Pending::Upgrade(3), "Upgrading the room…");
    popup.set_bridged(true);
    assert!(popup.on_top.page().is_some());
    assert_eq!(popup.error, None);
}

#[test]
fn room_settings_rows_debug_redaction_and_permission_withdrawal() {
    use crate::matrix::{RoomJoinRule, RoomSettingsPower};

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    let mut d = details(&[("admin", false)]);
    d.encrypted = Some(false);
    d.join_rule = Some(RoomJoinRule::Invite);
    d.settings_power = RoomSettingsPower {
        can_join_rule: true,
        can_history: true,
        can_guests: true,
        can_encrypt: true,
        can_avatar: true,
        can_aliases: true,
        can_permissions: true,
        can_upgrade: true,
    };
    d.local_aliases = vec!["#secret-alias:example.org".into()];
    popup.set_details(d.clone());

    let collapsed = popup.rows();
    let st_idx = collapsed
        .iter()
        .position(|r| *r == InfoRow::SettingsToggle)
        .unwrap();
    let mem_idx = collapsed
        .iter()
        .position(|r| *r == InfoRow::Member(0))
        .unwrap();
    assert_eq!(st_idx + 1, mem_idx);
    assert!(!collapsed.iter().any(|r| matches!(r, InfoRow::Setting(_))));

    popup.settings_open = true;
    let expanded = popup.rows();
    let exp_st = expanded
        .iter()
        .position(|r| *r == InfoRow::SettingsToggle)
        .unwrap();
    for (i, s) in RoomSetting::ALL.iter().enumerate() {
        assert_eq!(expanded[exp_st + 1 + i], InfoRow::Setting(*s));
    }
    assert_eq!(
        expanded[exp_st + 1 + RoomSetting::ALL.len()],
        InfoRow::Member(0)
    );

    assert!(popup.setting_editable(RoomSetting::JoinRule));
    assert!(popup.setting_editable(RoomSetting::Encryption));
    assert!(popup.setting_editable(RoomSetting::Direct));

    // A rule that lets the members of a space in can be changed, as the plain ones.
    for rule in RoomJoinRule::EDITABLE {
        let mut other = d.clone();
        other.join_rule = Some(rule);
        popup.set_details(other);
        assert!(popup.setting_editable(RoomSetting::JoinRule), "{rule:?}");
    }
    // A private or custom one is not, even if the power permits state events.
    for rule in [RoomJoinRule::Private, RoomJoinRule::Custom] {
        let mut other = d.clone();
        other.join_rule = Some(rule);
        other.encrypted = Some(true);
        popup.set_details(other);
        assert!(!popup.setting_editable(RoomSetting::JoinRule), "{rule:?}");
        assert!(!popup.setting_editable(RoomSetting::Encryption));
        assert!(popup.setting_editable(RoomSetting::Direct));
    }

    // Debug redaction across all SettingSubview variants.
    let views = [
        SettingSubview::JoinRule { selected: 0 },
        SettingSubview::JoinSpaces {
            rule: RoomJoinRule::Restricted,
            rows: vec![SpaceChoice {
                id: "!secret-space:example.org".into(),
                name: Some("SECRET_SPACE".into()),
                on: true,
                was: false,
            }],
            selected: 0,
            focus: 0,
            error: Some("SECRET_ERR".into()),
        },
        SettingSubview::GuestAccess { selected: 0 },
        SettingSubview::ListConfirm {
            focus: 1,
            scroll: 0,
        },
        SettingSubview::History { selected: 1 },
        SettingSubview::EncryptConfirm {
            confirm: LineEdit::with_text("SECRET_CONFIRM"),
            focus: 0,
            error: Some("SECRET_ERR".into()),
        },
        SettingSubview::Picture {
            path: LineEdit::with_text("/tmp/secret-pic.png"),
            focus: 0,
            error: Some("SECRET_ERR".into()),
            notice: Some("SECRET_NOTE".into()),
            picked: Some(crate::files::Source::Bytes {
                name: "secret-picked.png".into(),
                mime: "image/png".into(),
                data: b"SECRET_BYTES".to_vec().into(),
                video: None,
                small: None,
            }),
        },
        SettingSubview::Addresses {
            input: LineEdit::with_text("#secret-typed:example.org"),
            focus: 0,
            selected: 0,
            error: Some("SECRET_ERR".into()),
            notice: Some("SECRET_NOTE".into()),
        },
        SettingSubview::Permissions {
            draft: PermissionsEdit::default(),
            selected: 0,
            error: Some("SECRET_ERR".into()),
        },
        SettingSubview::UpgradeConfirm {
            focus: 1,
            error: Some("SECRET_ERR".into()),
            scroll: 0,
        },
    ];
    let dbg = format!("{views:?}");
    for secret in [
        "SECRET_CONFIRM",
        "SECRET_ERR",
        "SECRET_NOTE",
        "secret-pic",
        "SECRET_BYTES",
        "secret-typed",
        "secret-space",
        "SECRET_SPACE",
    ] {
        assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
    }

    // Permission loss withdraws active editing subviews in set_details.
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::Picture {
        path: LineEdit::new(),
        focus: 0,
        error: None,
        notice: None,
        picked: None,
    });
    let mut revoked = d.clone();
    revoked.settings_power.can_avatar = false;
    popup.set_details(revoked);
    assert!(popup.on_top.page().is_none());
    assert!(popup.error.is_some());

    // Encryption becoming true withdraws EncryptConfirm with notice.
    popup.set_details(d.clone());
    popup.on_top = OnTop::Page(SettingSubview::EncryptConfirm {
        confirm: LineEdit::new(),
        focus: 0,
        error: None,
    });
    let mut now_enc = d;
    now_enc.encrypted = Some(true);
    popup.set_details(now_enc);
    assert!(popup.on_top.page().is_none());
    assert!(popup.notice.is_some());
}

#[test]
fn info_rows_are_cached_until_inputs_change() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    popup.set_details(details(&[
        ("Alice", false),
        ("Bob", false),
        ("Übung", false),
    ]));
    let base_builds = popup.rows_build_count();

    // Repeated reads and navigation within unchanged state must not recompute rows.
    let first = popup.rows();
    let _ = popup.current();
    let _ = popup.selected_member();
    let _ = popup.typing_blind();
    popup.step(1);
    popup.step(-1);
    let second = popup.rows();
    assert_eq!(first, second);
    assert_eq!(popup.rows_build_count(), base_builds);

    // Changing the filter recomputes once and matches Unicode case-insensitively.
    popup.set_filter("üb".into());
    assert_eq!(popup.rows_build_count(), base_builds + 1);
    assert_eq!(popup.selected_member().unwrap().name, "Übung");
    assert_eq!(popup.rows_build_count(), base_builds + 1);

    // Direct field mutation on settings_open invalidates the cache on next read.
    popup.settings_open = true;
    assert!(
        popup
            .rows()
            .iter()
            .any(|row| matches!(row, InfoRow::Setting(_)))
    );
    assert_eq!(popup.rows_build_count(), base_builds + 2);
    let _ = popup.rows();
    assert_eq!(popup.rows_build_count(), base_builds + 2);

    // Updating space context rebuilds once.
    popup.set_space_context(
        Some(SpaceRef {
            id: "!s:example.org".into(),
            name: "Space".into(),
            can_edit: true,
        }),
        true,
    );
    assert!(popup.rows().contains(&InfoRow::AddToSpace));
    assert!(popup.rows().contains(&InfoRow::RemoveFromSpace));
    assert_eq!(popup.rows_build_count(), base_builds + 3);

    // Replacing details with the same member count still invalidates via details_rev.
    popup.set_filter(String::new());
    let before_details = popup.rows_build_count();
    popup.set_details(details(&[("Zoe", false), ("Yara", false), ("Xan", false)]));
    assert_eq!(popup.rows_build_count(), before_details + 1);

    // Switching kind to pending invalidates and drops joined-only action rows.
    popup.set_kind(RoomKind::Invite);
    assert_eq!(
        popup.rows(),
        [
            InfoRow::Leave,
            InfoRow::Member(0),
            InfoRow::Member(1),
            InfoRow::Member(2),
        ]
    );
    assert_eq!(popup.rows_build_count(), before_details + 2);
}

fn allowed(id: &str, name: Option<&str>) -> crate::matrix::AllowedSpace {
    crate::matrix::AllowedSpace {
        id: id.to_owned(),
        name: name.map(str::to_owned),
    }
}

#[test]
fn an_answer_counts_only_for_the_request_waited_for() {
    let mut asked = Asked::<bool>::default();
    assert!(asked.value().is_none());
    // Never asked.
    asked.answer(1, Ok(true));
    assert!(asked.value().is_none());
    asked.ask(2);
    asked.ask(3);
    asked.answer(2, Ok(true));
    assert!(asked.value().is_none());
    asked.answer(3, Ok(false));
    assert_eq!(asked.known(), Some(&false));
    // Asked again, what is known stays until the answer; a failure does not.
    asked.ask(4);
    assert_eq!(asked.known(), Some(&false));
    asked.answer(4, Err("no".into()));
    assert_eq!(asked.known(), None);
    assert!(asked.value().is_some());
    asked.ask(5);
    assert!(asked.value().is_none());
    // A change of ours is newer than an answer still on its way.
    asked.set(Ok(true));
    asked.answer(5, Ok(false));
    assert_eq!(asked.known(), Some(&true));
    // The connection goes: what is known stays, what is waited for does not come.
    asked.ask(6);
    asked.give_up();
    assert_eq!(asked.known(), Some(&true));
    let mut asked = Asked::<bool>::default();
    asked.give_up();
    assert!(asked.value().is_none());
    asked.ask(7);
    asked.give_up();
    assert!(matches!(asked.value(), Some(Err(_))));
}

#[test]
fn the_spaces_to_choose_from_are_the_rooms_own_first_and_follow_it() {
    let mut allow = RoomAllow {
        spaces: vec![allowed("!a", None), allowed("!b", Some("Old name"))],
        ..RoomAllow::default()
    };
    let mut rows = space_choices(
        &allow,
        [
            ("!c".to_owned(), "C".to_owned()),
            ("!b".to_owned(), "B".to_owned()),
            ("!d".to_owned(), "D".to_owned()),
        ],
    );
    let shown = |rows: &[SpaceChoice]| -> Vec<(String, Option<String>, bool, bool)> {
        rows.iter()
            .map(|row| (row.id.clone(), row.name.clone(), row.on, row.was))
            .collect()
    };
    let row =
        |id: &str, name: Option<&str>, on, was| (id.to_owned(), name.map(str::to_owned), on, was);
    assert_eq!(
        shown(&rows),
        [
            row("!a", None, true, true),
            row("!b", Some("B"), true, true),
            row("!c", Some("C"), false, false),
            row("!d", Some("D"), false, false),
        ]
    );
    // The user takes out B and lets C in; someone else takes out A and B, and lets
    // D and one more in. No row moves, and what the user did stays.
    rows[1].on = false;
    rows[2].on = true;
    allow.spaces = vec![allowed("!d", None), allowed("!e", None)];
    follow_allow(&mut rows, &allow);
    assert_eq!(
        shown(&rows),
        [
            row("!a", None, false, false),
            row("!b", Some("B"), false, false),
            row("!c", Some("C"), true, false),
            row("!d", Some("D"), true, true),
            row("!e", None, true, true),
        ]
    );
    // The user gets into E: its name is known from now on. D is called as the room list
    // calls it, whatever the room says.
    allow.spaces = vec![allowed("!d", Some("Other")), allowed("!e", Some("E"))];
    follow_allow(&mut rows, &allow);
    assert_eq!(
        shown(&rows)[3..],
        [
            row("!d", Some("D"), true, true),
            row("!e", Some("E"), true, true),
        ]
    );
}

/// The versions the reasons name are the ones ruma's own rules for them begin with.
#[test]
fn the_versions_named_for_the_rules_of_spaces_are_the_ones_that_have_them() {
    use matrix_sdk::ruma::RoomVersionId as Version;

    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    assert_eq!(popup.join_rule_refused(RoomJoinRule::Restricted), None);
    for (version, knock, restricted, knock_restricted) in [
        (Version::V1, false, false, false),
        (Version::V6, false, false, false),
        (Version::V7, true, false, false),
        (Version::V8, true, true, false),
        (Version::V9, true, true, false),
        (Version::V10, true, true, true),
        (Version::V11, true, true, true),
        (Version::V12, true, true, true),
    ] {
        let mut d = details(&[]);
        d.join_rule = Some(RoomJoinRule::Invite);
        d.known_rules = crate::matrix::KnownRules::of(&version);
        assert!(d.known_rules.is_some(), "{version}");
        popup.set_details(d);
        let refused = |rule| popup.join_rule_refused(rule);
        assert_eq!(
            refused(RoomJoinRule::Restricted),
            (!restricted).then_some("needs room version 8 or newer"),
            "{version}"
        );
        assert_eq!(
            refused(RoomJoinRule::KnockRestricted),
            (!knock_restricted).then_some("needs room version 10 or newer"),
            "{version}"
        );
        assert_eq!(
            refused(RoomJoinRule::Knock),
            (!knock).then_some("needs room version 7 or newer"),
            "{version}"
        );
        for rule in [RoomJoinRule::Invite, RoomJoinRule::Public] {
            assert_eq!(refused(rule), None, "{version}");
        }
    }
    // The rule a room has already was possible, whatever its version is said to know;
    // and of a version not known here, knocking is left to the server.
    let mut d = details(&[]);
    d.join_rule = Some(RoomJoinRule::Knock);
    d.known_rules = crate::matrix::KnownRules::of(&Version::V1);
    popup.set_details(d.clone());
    assert_eq!(popup.join_rule_refused(RoomJoinRule::Knock), None);
    d.join_rule = Some(RoomJoinRule::Invite);
    d.known_rules = None;
    popup.set_details(d);
    assert_eq!(popup.join_rule_refused(RoomJoinRule::Knock), None);
}

#[test]
fn a_locked_list_of_spaces_locks_the_rule_that_uses_it_and_no_other() {
    let mut popup = InfoPopup::new("!r:example.org", "Rats", RoomKind::Room);
    for lock in [AllowLock::TooLong, AllowLock::Unreadable] {
        for rule in RoomJoinRule::EDITABLE {
            let mut d = details(&[]);
            d.settings_power.can_join_rule = true;
            d.join_rule = Some(rule);
            d.allow.locked = Some(lock);
            popup.set_details(d.clone());
            assert_eq!(
                popup.setting_editable(RoomSetting::JoinRule),
                !rule.through_spaces(),
                "{lock:?} {rule:?}"
            );
            assert_eq!(
                popup.join_rule_locked(),
                rule.through_spaces().then(|| lock.reason())
            );
            assert!(popup.join_rule_refused(RoomJoinRule::Restricted).is_some());
            assert_eq!(popup.join_rule_refused(RoomJoinRule::Public), None);
            d.allow.locked = None;
            popup.set_details(d);
            assert!(popup.setting_editable(RoomSetting::JoinRule));
        }
    }
}
