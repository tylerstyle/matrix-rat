use super::{BrowseTarget, NAME_MAX, NewPopup, Stage};
use crate::manage::FIELD_MAX;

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
