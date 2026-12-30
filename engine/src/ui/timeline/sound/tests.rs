use super::sound_row;
use crate::images::{Graphics, ImageStore};
use crate::model::demo_rooms;
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::timeline::lay::build_rows;
use crate::ui::timeline::tests::{by, dotted, rows_of};

/// A voice message that is a further one of a run: its first line is drawn over
/// while it loads or plays, and the dot stays.
#[test]
fn a_further_voice_message_keeps_its_dot_while_it_plays() {
    use crate::app::AudioView;
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::mxc_uri;
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut images = ImageStore::new(Graphics::halfblocks());
    let alice = "@alice:example.org";
    let mut voice = by(alice, "alice", "🎤 note.ogg · 0:12 · 2 kB");
    voice.file = Some(crate::model::Attachment {
        key: "mxc://example.org/v".into(),
        name: "note.ogg".into(),
        size: Some(2000),
        kind: crate::model::MediaKind::Voice,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/v").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    let mut room = demo_rooms().remove(0);
    room.messages = vec![by(alice, "alice", "listen"), voice];
    let rows = build_rows(&room, 60, &theme, None, &images);
    let head = rows_of(&rows, 1)[0];
    assert!(dotted(head), "{:?}", head.line);
    let part = head.audio.expect("the first line of a sound");
    assert!(part.dot);
    for view in [
        AudioView::Loading,
        AudioView::Playing {
            position: std::time::Duration::from_secs(3),
            length: Some(std::time::Duration::from_secs(12)),
            paused: false,
        },
    ] {
        let (line, _) = sound_row(
            part,
            view,
            None,
            &room.messages[1],
            (58, 60),
            &theme,
            &mut images,
        )
        .expect("drawn over");
        assert!(line.to_string().starts_with("· ■ "), "{line:?}");
    }
    // The first message's rows have no part of a sound, and no dot.
    assert!(rows_of(&rows, 0).iter().all(|row| !dotted(row)));
}
