use super::{Item, Thing, item};
use crate::app::App;
use crate::ui::status::fit::segs_width;

const ALL: [Thing; 11] = [
    Thing::Recording,
    Thing::Playback,
    Thing::Speed,
    Thing::Upload,
    Thing::Reading,
    Thing::Mentions,
    Thing::Reminder,
    Thing::DoNotDisturb,
    Thing::Note,
    Thing::Waits,
    Thing::Crash,
];

fn said(app: &App) -> Vec<Item> {
    ALL.into_iter()
        .filter_map(|thing| item(app, thing))
        .collect()
}

#[test]
fn nothing_is_said_where_there_is_nothing_to_say() {
    let mut app = App::demo();
    for room in &mut app.rooms {
        room.mention = false;
        room.mentions = 0;
    }
    assert!(said(&app).is_empty());
}

#[test]
fn the_short_words_are_never_wider_than_the_long_ones() {
    let mut app = App::demo();
    let _recording = app.start_test_recording(std::time::Duration::from_secs(7));
    app.do_not_disturb = true;
    app.session_unsaved = true;
    app.tell_later.push_back("read me".to_owned());
    app.set_reading_files(2);
    app.bookmarks
        .store
        .add(crate::saved::SavedItem {
            room_id: "rust".into(),
            event_id: "$e1".into(),
            thread: None,
            saved_at: 0,
            remind_at: Some(0),
            done: false,
        })
        .unwrap();
    let said = said(&app);
    // With the mention of the demo.
    assert_eq!(said.len(), 7);
    for item in said {
        assert!(
            segs_width(&item.short) <= segs_width(&item.long),
            "{:?}",
            item.short
        );
        assert!(segs_width(&item.short) > 0);
    }
}
