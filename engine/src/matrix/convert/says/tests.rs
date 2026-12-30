use std::collections::HashSet;

use matrix_sdk::ruma::events::room::message::FormattedBody;
use matrix_sdk::ruma::events::{StateEventContentChange, StateEventType};
use matrix_sdk_ui::timeline::{AnyOtherStateEventContentChange, MembershipChange, TimelineDetails};

use super::{
    Says, bounded_html, bounded_html_with_limit, continues_older, membership_change_text, say,
};
use crate::model::Message;

/// A room's creation as the timeline has it, naming `predecessor` (if any) as the
/// room it continues.
fn created(predecessor: Option<&str>) -> AnyOtherStateEventContentChange {
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::room::create::{PreviousRoom, RoomCreateEventContent};
    let mut content = RoomCreateEventContent::new_v11();
    content.predecessor =
        predecessor.map(|id| PreviousRoom::new(RoomId::parse(id).expect("a room id")));
    AnyOtherStateEventContentChange::RoomCreate(StateEventContentChange::Original {
        content,
        prev_content: None,
    })
}

/// Only the creation of a room leads back to an older one, whatever is said of another
/// event.
#[test]
fn nothing_but_the_creation_of_a_room_continues_an_older_one() {
    let nobody = HashSet::new();
    let ann = matrix_sdk::ruma::user_id!("@ann:example.org");
    let continues = |what: StateEventType| {
        let says = Says::State {
            what,
            continues: true,
        };
        let profile = TimelineDetails::Unavailable;
        say(Message::default(), says, ann, &profile, ann, &nobody).map(|m| m.continues)
    };
    assert_eq!(continues(StateEventType::RoomCreate), Some(true));
    assert_eq!(continues(StateEventType::RoomName), Some(false));
    assert_eq!(continues(StateEventType::RoomEncryption), Some(false));
    assert_eq!(continues(StateEventType::RoomJoinRules), None);
}

/// A room made by an upgrade leads back to the old room; one made from nothing does
/// not, nor one whose creation names something that is no usable room id. (A room
/// naming itself is caught where its id is known: `crate::replaced::Lineage::read`,
/// on which the timeline's link depends.)
#[test]
fn the_creation_of_a_room_made_by_an_upgrade_leads_back() {
    assert!(continues_older(&created(Some("!old:example.org"))));
    assert!(continues_older(&created(Some("!opaquev12roomid"))));
    assert!(!continues_older(&created(None)));
    // Accepted by the parser, refused as an id to go to.
    assert!(!continues_older(&created(Some("!old\u{202e}:example.org"))));
    assert!(!continues_older(&created(Some("!old:exa mple.org"))));
    // Self-referential: valid as an id, and dropped by the room's lineage.
    let own = "!new:example.org";
    assert!(continues_older(&created(Some(own))));
    let lineage = crate::replaced::Lineage::read(own, None, Some(own), Some("@alice:example.org"));
    assert_eq!(lineage.predecessor, None);
}

#[test]
fn bounded_html_drops_empty_and_oversized_and_falls_back_to_plain_body() {
    use matrix_sdk::ruma::html::{Html, HtmlSanitizerMode, Limits, RemoveReplyFallback};

    assert_eq!(bounded_html_with_limit(None, 32), None);
    let empty = FormattedBody::html("");
    assert_eq!(bounded_html_with_limit(Some(&empty), 32), None);

    let small = FormattedBody::html("<p><b>hi</b></p>");
    assert_eq!(
        bounded_html_with_limit(Some(&small), 32),
        Some("<p><b>hi</b></p>".to_owned())
    );

    let over = FormattedBody::html("<p>this formatted body is too long</p>");
    assert_eq!(bounded_html_with_limit(Some(&over), 16), None);

    // Exercise patched `ruma-html` limits via `matrix_sdk::ruma::html` inside
    // `cargo test --workspace`: input, attributes, nodes (incl. active formatting),
    // depth, and output.
    let base = Limits {
        max_input_bytes: 256,
        max_attributes: 8,
        max_nodes: 32,
        max_depth: 16,
        max_output_bytes: 256,
    };
    let too_long = Html::parse_with_limits(
        "<p>hello world from test</p>",
        Limits {
            max_input_bytes: 12,
            ..base
        },
    );
    assert!(too_long.limits_exceeded());
    assert_eq!(too_long.to_string(), "");

    let attr_cap = Limits {
        max_attributes: 2,
        ..base
    };
    let too_many_attrs = Html::parse_with_limits(r#"<a a="1" b="2" c="3">x</a>"#, attr_cap);
    assert!(too_many_attrs.limits_exceeded());
    assert_eq!(too_many_attrs.to_string(), "");
    let after_rawtext = Html::parse_with_limits(
        r#"<title><x a="</title><a a="1" b="2" c="3">x</a>"#,
        attr_cap,
    );
    assert!(after_rawtext.limits_exceeded());
    assert_eq!(after_rawtext.to_string(), "");
    let multiword_attr = Html::parse_with_limits(
        r#"<a title="one two three four" href="https://example.org">x</a>"#,
        attr_cap,
    );
    assert!(!multiword_attr.limits_exceeded());

    let node_cap = Limits {
        max_nodes: 10,
        ..base
    };
    let too_many_nodes =
        Html::parse_with_limits("<p><b><i>a</p><p>b</p><p>c</p><p>d</p>", node_cap);
    assert!(too_many_nodes.limits_exceeded());
    assert_eq!(too_many_nodes.to_string(), "");
    for edge in ["</p></p></p></p>", "<b><i><a>x</b>y</i>z</a>"] {
        let tight = Html::parse_with_limits(
            edge,
            Limits {
                max_nodes: 3,
                ..base
            },
        );
        assert!(tight.limits_exceeded(), "{edge}");
        assert_eq!(tight.to_string(), "", "{edge}");
    }

    let depth_cap = Limits {
        max_depth: 4,
        ..base
    };
    let too_deep =
        Html::parse_with_limits("<b><b><b><b><b><b>hi</b></b></b></b></b></b>", depth_cap);
    assert!(too_deep.limits_exceeded());
    assert_eq!(too_deep.to_string(), "");
    let ok_depth = Html::parse_with_limits("<b><b><b><b>hi</b></b></b></b>", depth_cap);
    assert!(!ok_depth.limits_exceeded());
    assert_eq!(ok_depth.to_string(), "<b><b><b><b>hi</b></b></b></b>");

    // End-to-end: sanitizer output limit returns empty string -> bounded_html returns
    // None -> Rich::of displays plain fallback instead of a blank message.
    let output_cap = Limits {
        max_output_bytes: 24,
        ..base
    };
    let sanitized = matrix_sdk::ruma::html::sanitize_html_with_limits(
        r#"<p><a href="https://example.org/long">x</a></p><p>y</p>"#,
        HtmlSanitizerMode::Compat,
        RemoveReplyFallback::Yes,
        output_cap,
    );
    assert_eq!(sanitized, "");
    let fb = FormattedBody::html(sanitized);
    let kept = bounded_html(Some(&fb));
    assert_eq!(kept, None);
    let rich = crate::rich::Rich::of(kept.as_deref(), "plain fallback");
    let text: String = rich.all_segments().map(|s| s.text.as_str()).collect();
    assert_eq!(text, "plain fallback");
}

#[test]
fn second_invitation_of_already_invited_user_says_invited_again() {
    assert_eq!(
        membership_change_text(Some(MembershipChange::None), true, "Alice"),
        "was invited again by Alice"
    );
    assert_eq!(
        membership_change_text(Some(MembershipChange::None), false, "Alice"),
        "changed membership"
    );
    assert_eq!(
        membership_change_text(Some(MembershipChange::Invited), true, "Alice"),
        "was invited by Alice"
    );
    assert_eq!(
        membership_change_text(None, true, "Alice"),
        "changed membership"
    );
}
