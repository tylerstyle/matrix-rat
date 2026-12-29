use super::{
    Address, BAD_MATRIX_TO, VIA_MAX, checked_room, checked_room_id, clean_input, parse_address,
    parse_alias_local, parse_user, server_of_room,
};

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
