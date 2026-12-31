//! The rooms of the demo (`matrix-rat --demo`), with their messages, pictures and a thread. Tests
//! that begin with `App::demo` have them, too. The space of the demo is in `app/spaces/demo.rs`.

use super::room::room;
use super::{
    ImageInfo, ImageSource, Message, MsgKind, OWN_NAME, Reaction, Room, RoomKind, ThreadSummary,
};

/// Cache key of the picture in the demo data.
pub const DEMO_IMAGE: &str = "demo:palette";
/// Those of its pictures that move, of the one that is so large that it plays at a lower
/// resolution, and of the one that is too long to play.
pub const DEMO_ANIMATION: &str = "demo:orbit";
pub const DEMO_LARGE_ANIMATION: &str = "demo:parade";
pub const DEMO_LONG_ANIMATION: &str = "demo:marathon";

fn msg(sender: &str, day: &str, time: &str, body: &str) -> Message {
    Message {
        sender: sender.into(),
        time: time.into(),
        day: day.into(),
        body: body.into(),
        own: sender == OWN_NAME,
        ..Message::default()
    }
}

pub fn demo_rooms() -> Vec<Room> {
    let mut rust = room(
        "rust",
        RoomKind::Favourite,
        0,
        vec![
            msg(
                "alice",
                "Yesterday",
                "21:40",
                "Has anyone tried the new event cache yet?",
            ),
            msg(
                "bob",
                "Yesterday",
                "21:44",
                "Yes — startup is instant now. Room previews come straight from disk.",
            ),
            msg(
                "bob",
                "Yesterday",
                "21:45",
                "Back-pagination also survives restarts, which is a big deal for large rooms like this one where scrolling up used to refetch everything from the server every single time.",
            ),
            msg(
                "carol",
                "Today",
                "09:12",
                "Morning! Is the sliding sync proxy still needed?",
            ),
            msg(
                "alice",
                "Today",
                "09:15",
                "No, it is native in the homeserver now.",
            ),
            msg(OWN_NAME, "Today", "09:20", "Good to know, thanks."),
            msg(
                "dave",
                "Today",
                "10:02",
                "Shipping a TUI client on top of it this week 🐀",
            ),
        ],
    );
    rust.messages[1].reactions = vec![
        Reaction {
            key: "👍".into(),
            count: 2,
            own: false,
            failed: false,
        },
        Reaction {
            key: "🎉".into(),
            count: 1,
            own: true,
            failed: false,
        },
    ];
    rust.messages[4].reply_to = Some((
        "carol".into(),
        "Morning! Is the sliding sync proxy still needed?".into(),
    ));
    rust.messages[5].edited = true;
    rust.typing = Some("carol".into());

    let mut bob = room(
        "bob",
        RoomKind::Person,
        2,
        vec![
            msg(OWN_NAME, "Today", "08:01", "Lunch at 12?"),
            msg("bob", "Today", "08:30", "Sure. The usual place?"),
            msg(
                "bob",
                "Today",
                "08:31",
                "I'll bring the laptop so we can look at the theme files.",
            ),
        ],
    );
    bob.online = true;

    let mut design = room(
        "design",
        RoomKind::Room,
        5,
        vec![
            msg("erin", "Today", "07:55", "New palette is up for review."),
            msg(
                "erin",
                "Today",
                "07:55",
                "🖼  palette.png\nWarm to cool, light at the top.",
            ),
            msg(
                "erin",
                "Today",
                "07:56",
                "@you can you check the contrast of the unread badge?",
            ),
        ],
    );
    design.mention = true;
    design.mentions = 1;
    design.messages[1].image = Some(ImageInfo {
        key: DEMO_IMAGE.into(),
        source: ImageSource::Demo,
        name: "palette.png".into(),
        caption: Some("Warm to cool, light at the top.".into()),
        dimensions: Some((480, 270)),
        size: None,
        mime: Some("image/png".into()),
        sticker: false,
        blurhash: None,
        animated: None,
    });

    let mut welcome = room(
        "matrix-rat",
        RoomKind::Favourite,
        0,
        vec![msg(
            "alice",
            "Today",
            "10:30",
            "Welcome to the demo. Click a room, type, press Enter.",
        )],
    );
    welcome.messages[0].thread = ThreadSummary::of(vec![
        msg("bob", "Today", "10:32", "Threads work too."),
        msg(
            "carol",
            "Today",
            "10:35",
            "Press t on a message to open its thread, or click the line under it.",
        ),
    ]);

    let mut carol = room(
        "carol",
        RoomKind::Person,
        0,
        vec![
            Message {
                kind: MsgKind::Notice,
                ..msg(
                    "Signal bridge",
                    "Yesterday",
                    "17:58",
                    "Warning: failed to bridge reaction (recipient key changed)",
                )
            },
            // Last, so that the room list of the demo and of the pictures shows a chat's line.
            msg("carol", "Yesterday", "18:03", "See you tomorrow!"),
        ],
    );
    carol.bridges = vec!["Signal".into()];

    let mut off_topic = room(
        "off-topic",
        RoomKind::Room,
        12,
        vec![
            msg(
                "grace",
                "Today",
                "10:08",
                "🖼  parade.gif\nToo much memory at its size: it plays at a lower resolution.",
            ),
            msg(
                "grace",
                "Today",
                "10:09",
                "🖼  marathon.gif\nToo many frames to play in a terminal.",
            ),
            msg("grace", "Today", "10:10", "🖼  orbit.gif\nThis one plays."),
            msg(
                "grace",
                "Today",
                "10:11",
                "Anyone else watching the launch tonight?",
            ),
        ],
    );
    let moving = |key: &str, name: &str, caption: &str| ImageInfo {
        key: key.into(),
        source: ImageSource::Demo,
        name: name.into(),
        caption: Some(caption.into()),
        dimensions: crate::images::demo_animation_pixels(key),
        size: None,
        mime: Some("image/gif".into()),
        sticker: false,
        blurhash: None,
        animated: Some(true),
    };
    off_topic.messages[0].image = Some(moving(
        DEMO_LARGE_ANIMATION,
        "parade.gif",
        "Too much memory at its size: it plays at a lower resolution.",
    ));
    off_topic.messages[1].image = Some(moving(
        DEMO_LONG_ANIMATION,
        "marathon.gif",
        "Too many frames to play in a terminal.",
    ));
    off_topic.messages[2].image = Some(moving(DEMO_ANIMATION, "orbit.gif", "This one plays."));

    vec![
        rust,
        welcome,
        bob,
        carol,
        design,
        room(
            "nixos",
            RoomKind::Room,
            0,
            vec![msg(
                "frank",
                "Today",
                "06:10",
                "Unstable channel bumped the kernel again.",
            )],
        ),
        off_topic,
    ]
}
