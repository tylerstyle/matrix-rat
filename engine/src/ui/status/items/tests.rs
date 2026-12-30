use super::{Item, Thing, item};
use crate::app::App;
use crate::ui::rows_in_view::none;
use crate::ui::status::fit::segs_width;
use crate::ui::status::{browser, terminal};

/// Makes [`ALL`] from one list, which does not compile while a thing is missing in it.
macro_rules! things {
    ($($thing:ident,)*) => {
        const ALL: &[Thing] = &[$(Thing::$thing),*];

        const _: fn(Thing) = |thing| match thing {
            $(Thing::$thing => {})*
        };
    };
}

things! {
    Recording,
    Playback,
    Speed,
    Upload,
    Reading,
    Mentions,
    Reminder,
    DoNotDisturb,
    Note,
    Waits,
    Crash,
}

/// The terminal does not say them in its list, where it is said why.
const NOT_IN_THE_TERMINAL: &[Thing] = &[
    Thing::Playback,
    Thing::Speed,
    Thing::Upload,
    Thing::Reading,
    Thing::Mentions,
    Thing::Crash,
];

fn said(app: &App) -> Vec<Item> {
    ALL.iter().filter_map(|thing| item(app, *thing)).collect()
}

#[test]
fn everything_there_is_to_say_is_said_by_both_apps_or_left_out_on_purpose() {
    let mut wrong = Vec::new();
    for thing in ALL {
        if !browser::THINGS.contains(thing) {
            wrong.push(format!(
                "the browser never says `Thing::{thing:?}`: add it to THINGS in \
                 engine/src/ui/status/browser.rs, at the place that it is worth"
            ));
        }
        match (
            terminal::THINGS.contains(thing),
            NOT_IN_THE_TERMINAL.contains(thing),
        ) {
            (true, false) | (false, true) => {}
            (true, true) => wrong.push(format!(
                "the terminal says `Thing::{thing:?}`: take it out of NOT_IN_THE_TERMINAL in \
                 engine/src/ui/status/items/tests.rs"
            )),
            (false, false) => wrong.push(format!(
                "the terminal never says `Thing::{thing:?}`: add it to THINGS in \
                 engine/src/ui/status/terminal.rs, at the place that it is worth. If the terminal \
                 is not to say it, say why above that list, and name it in NOT_IN_THE_TERMINAL in \
                 engine/src/ui/status/items/tests.rs"
            )),
        }
    }
    none(&wrong);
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
