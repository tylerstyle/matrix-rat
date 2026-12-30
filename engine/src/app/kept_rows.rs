//! The rows of the open room that were kept from the frame before are what they would be laid out as
//! now, whatever the app was told or set to since.
//!
//! They are laid out again when something changes that `RowKey` (`ui/timeline/cache.rs`) names. An input
//! that is missing there, or one whose number was not raised, leaves on the screen what was right
//! before, until the next message comes. Each input is changed here in the way the app itself does it;
//! the random runs (`app/random.rs`) look for the same after every step.
//!
//! A frame is drawn only when the app asks for one, as in the terminal and in the browser: rows that would
//! be right in the next frame are wrong if there is none. And an app that nobody touches stops asking.

use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedReceiver;

use super::samples::{self, Asked};
use super::{App, random};
use crate::config::LinkPreviews;
use crate::images::testing::{decoded, kitty, remote_image};
use crate::images::{Graphics, ImageStore};
use crate::input::InputEvent;
use crate::matrix::{
    EmoteCatalog, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
};
use crate::modal::{Setting, SettingKind};
use crate::model::{Message, MsgKind};
use crate::notes::{NoteKind, NoteState, source};
use crate::platform::Platform;
use crate::previews::Raw;
use crate::time::given::GivenClock;
use crate::ui::timeline_samples as sample;

/// An app with one of everything that is laid out in its open room.
struct Seat {
    app: App,
    terminal: Terminal<TestBackend>,
    commands: UnboundedReceiver<MatrixCmd>,
    told: Vec<MatrixCmd>,
    clock: GivenClock,
    room: RoomSummary,
    messages: Vec<Message>,
}

impl Seat {
    fn new(platform: Platform, graphics: Graphics) -> Self {
        let clock = GivenClock::start();
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = random::demo();
        app.is_demo = false;
        app.matrix = Some(handle);
        app.images = ImageStore::new(graphics);
        app.set_platform(platform);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: samples::ME.to_owned(),
        });
        app.on_tick();
        let mut room = samples::room(samples::ROOM, "Lunch", RoomCategory::Room);
        room.encrypted = false;
        let mut seat = Self {
            app,
            // Everything is on the screen: what is not there is not asked for either.
            terminal: Terminal::new(TestBackend::new(120, 200)).unwrap(),
            commands,
            told: Vec::new(),
            clock,
            room,
            messages: messages(),
        };
        seat.tell_room(|_| {});
        let open = seat
            .app
            .rooms
            .iter()
            .position(|room| room.id == samples::ROOM);
        seat.app.show_room(open.unwrap());
        seat.tell_messages(|_| {});
        seat.frames("the room was opened");
        seat
    }

    /// The worker tells of the room, `change`d.
    fn tell_room(&mut self, change: impl FnOnce(&mut RoomSummary)) {
        change(&mut self.room);
        self.app
            .on_matrix(MatrixEvent::Rooms(vec![self.room.clone()]));
    }

    /// The worker tells of the messages, `change`d.
    fn tell_messages(&mut self, change: impl FnOnce(&mut Vec<Message>)) {
        change(&mut self.messages);
        self.app.on_matrix(MatrixEvent::Timeline {
            room_id: samples::ROOM.to_owned(),
            generation: self.app.generation,
            messages: self.messages.clone(),
            reached_start: true,
            detached: None,
        });
    }

    /// The user changes a setting, with a key after which there is a frame.
    fn set(&mut self, setting: Setting, delta: i8) {
        self.app.change_setting(setting, delta);
        self.app.mark_dirty();
    }

    /// One frame, and what the run loop does after it.
    fn draw(&mut self) {
        self.draw_with(|_| {});
    }

    /// One frame, in which `over` is drawn after everything else, and what the run loop does after it.
    fn draw_with(&mut self, over: impl FnOnce(&mut App)) {
        let app = &mut self.app;
        self.terminal
            .draw(|frame| {
                crate::ui::draw(frame, app);
                over(app);
            })
            .unwrap();
        self.app.after_draw();
        while let Ok(command) = self.commands.try_recv() {
            self.told.push(command);
        }
    }

    /// Frames as long as the app asks for them, as both shells draw them. How many there were.
    fn frames(&mut self, after: &str) -> usize {
        // (The browser prepares two new pictures in a frame, and the tests have up to 24.)
        const MOST: usize = 20;
        for drawn in 0..MOST {
            if !self.app.take_dirty() {
                return drawn;
            }
            self.draw();
        }
        panic!("after {after}, the app goes on asking for frames");
    }

    /// The rows when the app asks for no more frames. None of them is out of date then: one that nobody
    /// asked for has the same.
    fn rows(&mut self, after: &str) -> Vec<String> {
        self.frames(after);
        let rows = crate::ui::kept_rows(&self.app);
        self.draw();
        assert!(
            rows == crate::ui::kept_rows(&self.app),
            "after {after}, rows are of before, and no frame is asked for"
        );
        if let Some(row) = crate::ui::outdated_row(&self.app) {
            panic!("after {after}, row {row} is of before: {:?}", rows.get(row));
        }
        rows
    }

    /// The worker answers all that was asked for since its last answers: links, custom emoji, and
    /// pictures, unless it says `why_not`. How many answers there were.
    fn answer(&mut self, why_not: Option<&str>) -> usize {
        let browser = self.app.platform().is_browser();
        let mut answers = Vec::new();
        for command in std::mem::take(&mut self.told) {
            answers.push(match command {
                MatrixCmd::FetchImage { key, .. } => MatrixEvent::Image {
                    key,
                    full: false,
                    result: why_not.map_or_else(|| Ok(decoded(16, 16)), |why| Err(why.to_owned())),
                },
                MatrixCmd::LinkPreview { url } => MatrixEvent::LinkPreview {
                    url,
                    result: Some(page()),
                },
                MatrixCmd::FetchEmotePicture { url } if browser => emoji_file(&url),
                MatrixCmd::FetchEmotePicture { url } => MatrixEvent::EmotePicture {
                    url,
                    result: Ok(decoded(16, 16)),
                },
                _ => continue,
            });
        }
        let number = answers.len();
        for answer in answers {
            self.app.on_matrix(answer);
        }
        number
    }

    fn index(&self, id: &str) -> usize {
        self.messages.iter().position(|m| m.id == id).unwrap()
    }

    /// Whether the app asked for a picture, a preview or an emoji's picture that `is` knows.
    fn asked(&self, is: impl Fn(&MatrixCmd) -> bool) -> bool {
        self.told.iter().any(is)
    }
}

const TODAY: jiff::civil::Date = jiff::civil::date(2026, 12, 16);

/// One of today's messages.
fn message(id: &str, body: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(crate::model::ItemRef::Event(format!("${id}"))),
        sender: "greta".to_owned(),
        sender_id: Some("@greta:example.org".to_owned()),
        time: "09:00".to_owned(),
        day: "Today".to_owned(),
        date: Some(TODAY),
        body: body.to_owned(),
        ..Message::default()
    }
}

/// One of everything, and what only some rooms have: where an older room goes on, a message of today's,
/// one of emoji alone.
fn messages() -> Vec<Message> {
    let mut created = message("g0", "greta created the room");
    created.kind = MsgKind::System;
    created.continues = true;
    let mut messages = sample::all();
    messages.extend([created, message("g1", "Good morning"), message("g2", "🎉")]);
    messages
}

/// What the homeserver says of a page.
fn page() -> Raw {
    Raw {
        title: Some("The plan".to_owned()),
        site: None,
        description: Some("What the page says about itself.".to_owned()),
    }
}

/// A custom emoji's picture as it comes to the browser.
fn emoji_file(url: &str) -> MatrixEvent {
    MatrixEvent::EmoteBytes {
        url: url.to_owned(),
        bytes: vec![1; 8],
        mime: "image/png",
        original: (64, 64),
    }
}

type Step = fn(&mut Seat);

fn nothing(_: &mut Seat) {}

fn preview_arrives(seat: &mut Seat) {
    let link = |command: &MatrixCmd| matches!(command, MatrixCmd::LinkPreview { url } if url == sample::LINK);
    assert!(seat.asked(link));
    seat.app.on_matrix(MatrixEvent::LinkPreview {
        url: sample::LINK.to_owned(),
        result: Some(page()),
    });
}

/// Previews are off until they are switched on: in rooms that are not encrypted, as this one.
fn previews_on(seat: &mut Seat) {
    assert_eq!(seat.app.link_previews, LinkPreviews::Off);
    seat.set(Setting::LinkPreviews, 1);
    assert_eq!(seat.app.link_previews, LinkPreviews::Unencrypted);
    seat.frames("previews were switched on");
}

fn preview_shown(seat: &mut Seat) {
    previews_on(seat);
    preview_arrives(seat);
}

/// The picture among the samples.
const CAT: &str = "mxc://example.org/cat";

fn picture_arrives(seat: &mut Seat, result: Result<crate::images::Decoded, String>) {
    let asked = |told: &MatrixCmd| matches!(told, MatrixCmd::FetchImage { key, .. } if key == CAT);
    assert!(seat.asked(asked));
    seat.app.on_matrix(MatrixEvent::Image {
        key: CAT.to_owned(),
        full: false,
        result,
    });
}

fn translated(seat: &mut Seat) {
    let made_from = source(&["Good morning", "en"]);
    let done = NoteState::Done("Guten Morgen".to_owned());
    let notes = &mut seat.app.notes.notes;
    notes.set_from("$a1", NoteKind::Translation, done, made_from);
    // As the end of the program that translates does.
    seat.app.mark_dirty();
}

/// Each input of the rows: what it is, what goes before, and its change, after which they are others.
const CHANGES: &[(&str, Step, Step)] = &[
    ("a new message", nothing, |seat| {
        seat.tell_messages(|messages| {
            let mut new = messages[0].clone();
            new.id = "new".to_owned();
            messages.push(new);
        });
    }),
    ("a wider window", nothing, |seat| {
        seat.terminal = Terminal::new(TestBackend::new(150, 200)).unwrap();
        seat.app.on_event(InputEvent::Resize(150, 200));
    }),
    ("another theme", nothing, |seat| {
        seat.set(Setting::Theme, 1);
    }),
    ("a spoiler uncovered", nothing, |seat| {
        seat.app.timeline.selected = Some(seat.index("b2"));
        // As the key that selects it does.
        seat.app.mark_dirty();
    }),
    ("a picture that came", nothing, |seat| {
        picture_arrives(seat, Ok(decoded(400, 100)));
    }),
    ("a picture that cannot be had", nothing, |seat| {
        picture_arrives(seat, Err("not a picture".to_owned()));
    }),
    // The line that says why becomes space for the picture again.
    (
        "a picture asked for again after a pause",
        |seat| picture_arrives(seat, Err(crate::matrix::BUSY_DOWNLOAD.to_owned())),
        |seat| {
            seat.clock.pass(Duration::from_secs(10));
            seat.app.on_tick();
        },
    ),
    ("a link's preview", previews_on, preview_arrives),
    ("previews switched off", preview_shown, |seat| {
        for _ in 0..LinkPreviews::ALL.len() {
            if seat.app.link_previews != LinkPreviews::Off {
                seat.set(Setting::LinkPreviews, 1);
            }
        }
    }),
    ("a room encrypted now", preview_shown, |seat| {
        seat.tell_room(|room| room.encrypted = true);
    }),
    (
        "somebody ignored whose custom emoji was shown",
        |seat| emoji_arrives(seat, sample::BLOB),
        |seat| {
            let people = vec!["@carol:example.org".to_owned()];
            seat.app.on_matrix(MatrixEvent::IgnoredUsers(people));
        },
    ),
    ("the names of custom emoji", nothing, |seat| {
        let catalog = EmoteCatalog {
            packs: vec![sample::party_pack()],
        };
        assert!(seat.asked(|command| matches!(command, MatrixCmd::EnsureEmotePacks { .. })));
        seat.app.on_matrix(MatrixEvent::EmotePacks {
            room_id: Some(samples::ROOM.to_owned()),
            catalog,
        });
    }),
    ("the picture of a custom emoji", nothing, |seat| {
        emoji_arrives(seat, sample::BLOB);
    }),
    ("a translation", nothing, translated),
    ("another language to translate into", translated, |seat| {
        seat.app.set_translate_language("fr");
        // As the key that ends the field does.
        seat.app.mark_dirty();
    }),
    ("the older room this one goes on from", nothing, |seat| {
        seat.tell_room(|room| room.lineage.predecessor = Some("!older:example.org".to_owned()));
    }),
    ("a chat with one person", nothing, |seat| {
        seat.tell_room(|room| room.category = RoomCategory::Person);
    }),
    ("a new day", nothing, |seat| {
        seat.clock.pass(Duration::from_secs(86_400));
        seat.app.on_tick();
    }),
    (
        "another style of dates",
        |seat| {
            seat.clock.pass(Duration::from_secs(86_400));
            seat.app.on_tick();
        },
        |seat| {
            seat.set(Setting::DateStyle, 1);
        },
    ),
    ("emoji drawn big, or not", larger_text, |seat| {
        seat.set(Setting::BigEmoji, 1)
    }),
    ("a terminal that draws larger text", nothing, larger_text),
    ("no marks of who has read", nothing, |seat| {
        seat.set(Setting::ReadMarkers, 1);
    }),
];

/// The shell finds that out before the first frame.
fn larger_text(seat: &mut Seat) {
    seat.app.set_text_sizing(true);
    seat.app.mark_dirty();
}

fn emoji_arrives(seat: &mut Seat, url: &str) {
    seat.app.on_matrix(MatrixEvent::EmotePicture {
        url: url.to_owned(),
        result: Ok(decoded(64, 64)),
    });
}

#[test]
fn whatever_the_rows_are_made_from_lays_them_out_again_when_it_changes() {
    for (what, before, change) in CHANGES {
        let mut seat = Seat::new(Platform::Terminal, kitty());
        before(&mut seat);
        let old = seat.rows(&format!("what goes before {what}"));
        change(&mut seat);
        let new = seat.rows(what);
        assert!(
            old != new,
            "{what} changes nothing: the test looks at nothing"
        );
    }
}

/// Who has read a message is a name among several people, and "read" in a chat with one.
#[test]
fn a_room_that_becomes_a_chat_with_one_person_says_read_at_once() {
    let mut seat = Seat::new(Platform::Terminal, kitty());
    let says = |seat: &mut Seat, what: &str| {
        seat.frames(what);
        let screen = seat.terminal.backend().to_string();
        screen.contains(what)
    };
    assert!(says(&mut seat, "✓ carol") && !says(&mut seat, "✓ read"));
    seat.tell_room(|room| room.category = RoomCategory::Person);
    assert!(says(&mut seat, "✓ read") && !says(&mut seat, "✓ carol"));
    seat.tell_room(|room| room.category = RoomCategory::Room);
    assert!(says(&mut seat, "✓ carol") && !says(&mut seat, "✓ read"));
}

/// In the browser a picture waits for a large download that takes all the room there is. If that takes
/// too long, a line says so, and the picture comes by itself later. One that cannot be had does not.
#[test]
fn a_picture_that_waited_in_vain_for_another_download_is_asked_for_again() {
    let times = |seat: &Seat| {
        let of_cat =
            |told: &&MatrixCmd| matches!(told, MatrixCmd::FetchImage { key, .. } if key == CAT);
        seat.told.iter().filter(of_cat).count()
    };
    for (platform, graphics) in [
        (Platform::Browser, Graphics::halfblocks()),
        (Platform::Terminal, kitty()),
    ] {
        for (why, again) in [(crate::matrix::BUSY_DOWNLOAD, 1), ("not a picture", 0)] {
            let mut seat = Seat::new(platform, graphics);
            assert_eq!(times(&seat), 1);
            picture_arrives(&mut seat, Err(why.to_owned()));
            seat.rows(why);
            assert_eq!(times(&seat), 1, "{why}: before its pause is over");
            seat.clock.pass(Duration::from_secs(10));
            seat.app.on_tick();
            seat.rows(why);
            assert_eq!(times(&seat), 1 + again, "{why} on {platform:?}");
        }
    }
}

/// The picture of a custom emoji that the page could not show has a pause, with its name in the messages.
/// Something drawn over them, a list to choose emoji from, may end it before the tick finds it over.
#[test]
fn a_custom_emoji_whose_pause_ends_as_it_is_drawn_over_the_messages_is_among_them_at_once() {
    let mut seat = Seat::new(Platform::Browser, Graphics::halfblocks());
    seat.app.on_matrix(emoji_file(sample::BLOB));
    let pictured = seat.rows("its picture came");
    let (id, ..) = seat.app.images.emote_image(sample::BLOB).unwrap();
    seat.app.on_browser_avatar_failed(id);
    assert!(seat.rows("the page could not show it") != pictured);
    seat.clock.pass(Duration::from_secs(1));
    seat.draw_with(|app| {
        let place = Rect::new(4, 2, 2, 1);
        assert!(app.images.place_emote(sample::BLOB, place, false));
    });
    assert!(seat.rows("its pause ended over the messages") == pictured);
}

/// As much is in the stores as they hold, and the messages have some of it, the first to be dropped, and
/// some that is not there yet: what a frame asks for takes the place of what is on the screen, which the
/// next one asks for again.
#[test]
fn an_app_that_nobody_touches_comes_to_rest() {
    /// The messages have the first ones that were kept, and these.
    const NEW: std::ops::Range<usize> = 1000..1012;
    let picture = |n: usize| format!("mxc://example.org/picture{n}");
    let emoji = |n: usize| format!("mxc://example.org/emoji{n}");
    let link = |n: usize| format!("https://example.org/{n}");
    for (platform, graphics) in [
        (Platform::Browser, Graphics::halfblocks()),
        (Platform::Terminal, kitty()),
    ] {
        for why_not in [
            None,
            Some("not a picture"),
            Some(crate::matrix::BUSY_DOWNLOAD),
        ] {
            let what = format!("{why_not:?} on {platform:?}");
            let mut seat = Seat::new(platform, graphics);
            previews_on(&mut seat);
            for n in 0..256 {
                let images = &mut seat.app.images;
                images.begin_frame();
                images.request(&remote_image(&picture(n), None));
                images.on_loaded(&picture(n), false, Err("not a picture".to_owned()));
                images.request_emote(&emoji(n));
                if platform.is_browser() {
                    images.on_emote_bytes(&emoji(n), vec![1; 8], "image/png", (64, 64));
                } else {
                    images.on_emote(&emoji(n), Ok(decoded(16, 16)));
                }
                if n < crate::previews::MAX_ENTRIES {
                    seat.app.previews.request(&link(n));
                    seat.app.previews.on_loaded(&link(n), Some(page()));
                }
            }
            let of = |n: usize| {
                let mut shows = message(&format!("picture{n}"), "cat.png");
                shows.image = Some(remote_image(&picture(n), Some((16, 16))));
                let mut says = message(&format!("text{n}"), &format!("See {} :cat:", link(n)));
                says.html = Some(format!(
                    "See <a href=\"{0}\">{0}</a> <img data-mx-emoticon src=\"{1}\" alt=\":cat:\">",
                    link(n),
                    emoji(n)
                ));
                [shows, says]
            };
            seat.terminal = Terminal::new(TestBackend::new(120, 300)).unwrap();
            seat.tell_messages(|messages| *messages = NEW.chain(0..12).flat_map(of).collect());
            seat.rows(&what);
            let mut rounds = 0;
            while seat.answer(why_not) > 0 {
                seat.rows(&what);
                rounds += 1;
                assert!(rounds < 30, "{what}: one answer asks for the next");
            }
            assert!(rounds > 0, "{what}: nothing was asked for");

            // Notices go in the first ten seconds.
            let (mut frames, mut answers) = (0, 0);
            for tick in 0..160 {
                seat.clock.pass(Duration::from_millis(250));
                seat.app.on_tick();
                let drawn = seat.frames(&what);
                answers += seat.answer(why_not);
                if tick >= 40 {
                    frames += drawn;
                }
            }
            if why_not == Some(crate::matrix::BUSY_DOWNLOAD) {
                // Each is asked for again after every pause of ten seconds, and only then.
                assert!((24..=24 * 4).contains(&answers), "{what}: {answers}");
            } else {
                assert_eq!((frames, answers), (0, 0), "{what}");
            }
        }
    }
}

/// The rows of before are still kept while there are no messages, and are not what is drawn.
#[test]
fn an_empty_room_comes_to_rest_too() {
    let mut seat = Seat::new(Platform::Terminal, kitty());
    seat.tell_messages(Vec::clear);
    assert!(seat.frames("its messages went") > 0);
    picture_arrives(&mut seat, Ok(decoded(400, 100)));
    assert!(seat.frames("a picture came") > 0);
}

/// Also what the list above does not think of: every setting, and whatever a worker says.
#[test]
fn no_setting_and_nothing_a_worker_says_leaves_rows_of_before() {
    for platform in [Platform::Terminal, Platform::Browser] {
        for graphics in [kitty(), Graphics::halfblocks()] {
            for setting in Setting::ALL {
                if !matches!(setting.kind(), SettingKind::Switch | SettingKind::Choice) {
                    continue;
                }
                let mut seat = Seat::new(platform, graphics);
                for delta in [1, 1, -1] {
                    seat.set(setting, delta);
                    seat.rows(&format!("{setting:?} on {platform:?}"));
                }
            }
            for (name, make) in samples::EVENTS {
                let mut seat = Seat::new(platform, graphics);
                let made = make(&Asked {
                    app: &seat.app,
                    commands: &seat.told,
                });
                for event in made {
                    seat.app.on_matrix(event);
                    seat.rows(&format!("{name} on {platform:?}"));
                }
            }
        }
    }
}
