use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::*;
use crate::images::animation::{Caps, prepare_within};
use crate::images::kitty_model::KittyModel;
use crate::images::testing::{decoded, kitty, kitty_that_plays, remote_image};
use crate::images::{Graphics, MAX_DOWNLOAD, prepare_animation};
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::image::{Inline, draw_inline};

/// The size the pictures are drawn at, in cells of ten by twenty pixels.
const SIZE: (u16, u16) = (12, 3);
/// What one frame of that size takes.
const FRAME: usize = 12 * 10 * 3 * 20 * 4;

/// A GIF of the pixels that `SIZE` has room for, each frame of a colour of its own.
fn gif(frames: u8) -> Vec<u8> {
    let (width, height) = (120, 60);
    let palette: Vec<u8> = (0..=255u8).flat_map(|shade| [shade, 40, 90]).collect();
    let mut file = Vec::new();
    let mut encoder = gif::Encoder::new(&mut file, width, height, &palette).unwrap();
    for frame in 0..frames {
        encoder
            .write_frame(&gif::Frame {
                width,
                height,
                delay: 8,
                buffer: vec![frame; usize::from(width) * usize::from(height)].into(),
                ..gif::Frame::default()
            })
            .unwrap();
    }
    drop(encoder);
    file
}

/// A message's GIF.
fn moving(name: &str) -> ImageInfo {
    ImageInfo {
        mime: Some("image/gif".to_owned()),
        ..remote_image(&format!("mxc://example.org/{name}"), Some((120, 60)))
    }
}

/// The app's window with pictures one below the other, and the terminal it is in.
struct Screen {
    images: ImageStore,
    window: Terminal<TestBackend>,
    terminal: KittyModel,
    size: (u16, u16),
    /// Of the still pictures.
    pixels: (u32, u32),
    focused: bool,
    covered: bool,
    /// Something is drawn over the first cell of each picture.
    painted_over: bool,
}

impl Screen {
    fn new() -> Self {
        Self::with(kitty_that_plays(), AnimatedImages::Auto)
    }

    fn with(graphics: Graphics, mode: AnimatedImages) -> Self {
        let mut images = ImageStore::new(graphics);
        images.set_animated_images(mode);
        images.playing.rest = Duration::ZERO;
        // So that they are easy to tell: 1, 2, 3.
        images.next_id = 0;
        Self {
            images,
            window: Terminal::new(TestBackend::new(40, 24)).unwrap(),
            terminal: KittyModel::default(),
            size: SIZE,
            pixels: (120, 60),
            focused: true,
            covered: false,
            painted_over: false,
        }
    }

    /// Draws these pictures and nothing else. Returns what the terminal is told.
    fn draw(&mut self, pictures: &[&ImageInfo]) -> Vec<String> {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let before = self.window.backend().buffer().clone();
        let images = &mut self.images;
        images.begin_frame();
        for info in pictures {
            images.request(info);
            if images.is_loading(&info.key) {
                images.on_loaded(&info.key, false, Ok(decoded(self.pixels.0, self.pixels.1)));
            }
        }
        let (size, covered, painted_over) = (self.size, self.covered, self.painted_over);
        self.window
            .draw(|frame| {
                for (row, info) in (0u16..).zip(pictures) {
                    let inline = Inline {
                        info,
                        area: Rect::new(0, row * 5, size.0, size.1),
                        skip: 0,
                        size,
                        play_mark: false,
                        covered,
                        gif_loop: false,
                    };
                    draw_inline(frame, images, &theme, inline);
                    if painted_over {
                        frame.buffer_mut()[(0, row * 5)].set_symbol("x");
                    }
                }
                let buffer = frame.buffer_mut();
                images.verify(|x, y| buffer[(x, y)].symbol().starts_with('\x1b'));
            })
            .unwrap();
        for (_, _, cell) in before.diff(self.window.backend().buffer()) {
            self.terminal.take(cell.symbol().as_bytes());
        }
        let mut tail = self.images.cleanup_sequence(false);
        let (focused, covered) = (self.focused, self.covered);
        tail.push_str(&self.images.motion_commands(focused, covered, false));
        self.terminal.take(tail.as_bytes());
        self.terminal.told()
    }

    /// The worker's answer to every request, with `file` for each. Returns how many
    /// there were.
    fn answer(&mut self, file: &[u8]) -> usize {
        let requests = self.images.take_animation_requests();
        for request in &requests {
            let result = prepare_animation(file, request.job).map(Box::new);
            self.images
                .on_animation(&request.key, request.viewer, request.job, result);
        }
        requests.len()
    }

    /// One frame goes out.
    fn send_one(&mut self) -> Vec<String> {
        if let Some(frame) = self.images.next_frame_of_motion() {
            self.terminal.take(&frame);
        }
        self.terminal.told()
    }

    /// All frames that are wanted go out.
    fn send(&mut self) -> Vec<String> {
        while let Some(frame) = self.images.next_frame_of_motion() {
            self.terminal.take(&frame);
        }
        assert!(!self.images.has_frame_of_motion());
        self.terminal.told()
    }

    /// Draws until every picture has its frames in the terminal.
    fn play(&mut self, pictures: &[&ImageInfo], file: &[u8]) {
        for _ in 0..8 {
            self.draw(pictures);
            self.answer(file);
            self.draw(pictures);
            self.send();
        }
    }

    /// The end of the last row of a picture.
    fn badge(&self, row: u16) -> String {
        self.badge_in(row, self.size.1 - 1)
    }

    /// The end of one of its rows.
    fn badge_in(&self, row: u16, line: u16) -> String {
        let buffer = self.window.backend().buffer();
        (self.size.0 - 5..self.size.0)
            .map(|x| buffer[(x, row * 5 + line)].symbol())
            .collect()
    }

    /// The frames for a picture are being made: it was last on screen in the frame `seen`.
    fn makes_frames(&mut self, info: &ImageInfo, viewer: bool, seen: u64) -> Job {
        let place = Place {
            key: info.key.clone(),
            viewer,
        };
        let id = self.images.fresh_id();
        let since = Instant::now();
        let loading = Known::Loading { since, id, seen };
        self.images.playing.known.insert(place, loading);
        Job {
            id,
            size: self.size,
            graphics: self.images.graphics,
        }
    }

    /// They are ready: three of them.
    fn comes(&mut self, info: &ImageInfo, viewer: bool, job: Job) {
        let result = prepare_animation(&gif(3), job).map(Box::new);
        self.images.on_animation(&info.key, viewer, job, result);
    }

    /// Whose frames there are.
    fn kept(&self) -> Vec<&str> {
        let motions = self.images.playing.motions.iter();
        motions.map(|motion| motion.place.key.as_str()).collect()
    }
}

/// The whole way: the still picture at once, the frames after it, one by one, and then
/// nothing more to say however often it is drawn.
#[test]
fn a_gif_is_shown_still_at_first_then_sent_once_and_played() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    assert_eq!(screen.draw(&[&cat]), ["show 1"]);
    // The still picture first: only once it is there is anything else asked for.
    assert_eq!(screen.answer(&gif(3)), 0);
    assert!(screen.draw(&[&cat]).is_empty());
    assert_eq!(screen.answer(&gif(3)), 1);
    assert!(screen.terminal.playing().is_empty());

    // Its first frame takes the place of the still picture, in the cells.
    assert_eq!(screen.draw(&[&cat]), ["show 2", "free 1"]);
    assert!(screen.images.has_frame_of_motion());
    assert_eq!(screen.send_one(), ["frame 2"]);
    assert!(screen.terminal.playing().is_empty());
    // It plays when all of it is there, and the first frame is shown as long as it should.
    assert_eq!(screen.send_one(), ["frame 2", "gap 2", "play 2"]);
    assert_eq!(screen.terminal.pictures[&2].gaps, [80, 80, 80]);
    assert_eq!(screen.terminal.playing(), [2]);

    for _ in 0..3 {
        assert!(screen.draw(&[&cat]).is_empty());
        assert!(screen.send().is_empty());
        assert_eq!(screen.answer(&gif(3)), 0);
    }
}

#[test]
fn a_gif_that_nobody_looks_at_stops_and_goes_on_later() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.play(&[&cat], &gif(3));
    assert_eq!(screen.terminal.playing(), [2]);

    // Scrolled away, or another room.
    assert_eq!(screen.draw(&[]), ["stop 2"]);
    assert!(!screen.images.in_motion());
    assert!(screen.draw(&[]).is_empty());
    // It is not sent again when it comes back.
    assert_eq!(screen.draw(&[&cat]), ["play 2"]);
    assert!(screen.images.in_motion());

    // The window lost the focus.
    screen.focused = false;
    assert_eq!(screen.draw(&[&cat]), ["stop 2"]);
    screen.focused = true;
    assert_eq!(screen.draw(&[&cat]), ["play 2"]);

    // Under a popup.
    screen.covered = true;
    assert_eq!(screen.draw(&[&cat]), ["stop 2"]);
    assert!(screen.draw(&[&cat]).is_empty());
    screen.covered = false;
    assert_eq!(screen.draw(&[&cat]), ["play 2"]);
}

#[test]
fn frames_go_out_only_while_the_picture_is_looked_at() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    screen.answer(&gif(5));
    screen.draw(&[&cat]);
    assert_eq!(screen.send_one(), ["frame 2"]);

    for (focused, covered, pictures) in [
        (true, false, &[][..]),
        (false, false, &[&cat][..]),
        (true, true, &[&cat][..]),
    ] {
        (screen.focused, screen.covered) = (focused, covered);
        // It does not play yet: there is nothing to stop.
        assert!(screen.draw(pictures).is_empty());
        assert!(!screen.images.has_frame_of_motion());
        assert!(screen.send().is_empty());
    }

    // Back again: the ones that are missing, no more.
    (screen.focused, screen.covered) = (true, false);
    assert!(screen.draw(&[&cat]).is_empty());
    assert_eq!(
        screen.send(),
        ["frame 2", "frame 2", "frame 2", "gap 2", "play 2"]
    );
    assert_eq!(screen.terminal.pictures[&2].gaps.len(), 5);
}

/// While a popup is open nothing new is sent, not the first frame either.
#[test]
fn frames_that_arrive_under_a_popup_wait_for_it_to_close() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    screen.covered = true;
    assert_eq!(screen.answer(&gif(3)), 1);
    assert!(screen.draw(&[&cat]).is_empty());
    assert!(screen.send().is_empty());
    screen.covered = false;
    assert_eq!(screen.draw(&[&cat]), ["show 2", "free 1"]);
    screen.send();
    assert_eq!(screen.terminal.playing(), [2]);
}

#[test]
fn a_picture_the_cache_drops_takes_its_frames_along() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.play(&[&cat], &gif(3));
    // The terminal forgot everything, or is to.
    screen.images.forget_encoded();
    assert_eq!(screen.draw(&[]), ["free 2"]);
    assert!(screen.terminal.pictures.is_empty());
    assert!(screen.images.playing.motions.is_empty());

    // Evicted for others.
    let mut screen = Screen::new();
    screen.play(&[&cat], &gif(3));
    screen.images.entries.clear();
    assert!(screen.draw(&[]).is_empty());
    assert!(screen.images.playing.motions.is_empty());
}

/// The same through the cache's own limit, with pictures that do not move.
#[test]
fn a_gif_far_up_is_evicted_like_any_picture() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.play(&[&cat], &gif(3));
    for number in 0..300 {
        let still = remote_image(&format!("mxc://example.org/{number}"), Some((120, 60)));
        screen.draw(&[&still]);
    }
    assert!(!screen.images.entries.contains_key(&cat.key));
    assert!(!screen.terminal.pictures.contains_key(&2));
    assert!(screen.images.playing.motions.is_empty());
}

#[test]
fn a_gif_drawn_at_another_size_is_made_anew() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.play(&[&cat], &gif(3));
    screen.size = (8, 2);
    // Still first, as ever.
    assert_eq!(screen.draw(&[&cat]), ["show 3", "free 2"]);
    assert!(screen.terminal.playing().is_empty());
    screen.play(&[&cat], &gif(3));
    assert_eq!(screen.terminal.playing(), [4]);
    assert_eq!(screen.terminal.pictures.len(), 1);

    // The size changed while its frames were made: they are not sent, and made again
    // only after a while. A picture shown in two sizes would keep the worker busy.
    screen.size = (6, 2);
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    screen.size = (9, 2);
    assert_eq!(screen.answer(&gif(3)), 1);
    let told = screen.draw(&[&cat]);
    assert!(
        told.iter()
            .all(|said| said.starts_with("show") || said.starts_with("free")),
        "{told:?}"
    );
    screen.draw(&[&cat]);
    assert_eq!(screen.answer(&gif(3)), 0);
    assert!(screen.images.playing.motions.is_empty());
}

/// Before quitting, an editor, or Ctrl-Z: every picture goes, and nothing follows.
#[test]
fn nothing_is_left_playing_or_sent_when_the_terminal_is_handed_back() {
    let mut screen = Screen::new();
    let (cat, dog) = (moving("cat"), moving("dog"));
    screen.play(&[&cat], &gif(3));
    screen.draw(&[&cat, &dog]);
    screen.draw(&[&cat, &dog]);
    screen.answer(&gif(5));
    screen.draw(&[&cat, &dog]);
    screen.send_one();
    assert!(screen.images.has_frame_of_motion());
    assert_eq!(screen.images.ids_in_motion().count(), 2);

    let last = screen.images.cleanup_sequence(true);
    screen.terminal.take(last.as_bytes());
    assert!(screen.terminal.pictures.is_empty());
    assert!(!screen.images.has_frame_of_motion());
    assert_eq!(screen.images.next_frame_of_motion(), None);
    assert_eq!(screen.images.ids_in_motion().count(), 0);
    assert!(!screen.images.in_motion());
}

/// The fourth of four that each take a third of the memory.
#[test]
fn gifs_that_would_take_too_much_memory_together_stay_still() {
    let mut screen = Screen::new();
    screen.images.playing.most_bytes = 9 * FRAME;
    let gifs = ["one", "two", "three", "four"].map(moving);
    let all: Vec<&ImageInfo> = gifs.iter().collect();
    screen.play(&all, &gif(3));
    assert_eq!(screen.terminal.playing().len(), 3);
    assert_eq!(screen.images.playing.bytes(), 9 * FRAME);
    assert_eq!(screen.badge(3), " GIF ");
    // It is not asked for again and again.
    screen.draw(&all);
    assert_eq!(screen.answer(&gif(3)), 0);

    // The first is scrolled away: the last gets its room, and the first is freed.
    let first = screen.terminal.playing()[0];
    screen.play(&all[1..], &gif(3));
    assert_eq!(screen.terminal.playing().len(), 3);
    assert!(!screen.terminal.pictures.contains_key(&first));
    assert_ne!(screen.badge(2), " GIF ");
    assert_eq!(screen.images.playing.bytes(), 9 * FRAME);

    // One that is larger than all the room there is.
    let mut screen = Screen::new();
    screen.images.playing.most_bytes = 2 * FRAME;
    screen.play(&all[..1], &gif(3));
    assert!(screen.terminal.playing().is_empty());
    assert_eq!(screen.badge(0), " GIF ");
}

/// The picture went (evicted, or its viewer was closed) while its frames were made. Others
/// keep theirs: they would have gone for nothing.
#[test]
fn frames_for_a_picture_that_is_gone_take_nobodys_room() {
    let (cat, dog) = (moving("cat"), moving("dog"));
    for viewer in [false, true] {
        let mut screen = Screen::new();
        screen.images.playing.most_bytes = 3 * FRAME;
        screen.play(&[&cat], &gif(3));
        // Off screen, so that it could go.
        screen.draw(&[]);
        let job = screen.makes_frames(&dog, viewer, screen.images.frame);
        screen.comes(&dog, viewer, job);
        assert_eq!(screen.kept(), [&cat.key], "viewer: {viewer}");
        assert_eq!(screen.draw(&[&cat]), ["play 2"]);
        // It is asked for again if it comes back.
        assert!(
            !screen
                .images
                .playing
                .known
                .keys()
                .any(|place| place.key == dog.key)
        );
    }
}

/// Somebody scrolled on while the frames were made: such a picture is the first to go, not
/// one that counts as looked at.
#[test]
fn frames_for_a_picture_off_screen_give_way_to_one_that_is_seen() {
    let (cat, dog) = (moving("cat"), moving("dog"));
    for cat_first in [true, false] {
        let mut screen = Screen::new();
        screen.images.playing.most_bytes = 3 * FRAME;
        screen.draw(&[&cat]);
        screen.draw(&[&cat]);
        let for_cat = screen.images.take_animation_requests()[0].job;
        screen.draw(&[&dog]);
        screen.draw(&[&dog]);
        let for_dog = screen.images.take_animation_requests()[0].job;
        if cat_first {
            screen.comes(&cat, false, for_cat);
            assert_eq!(screen.kept(), [&cat.key]);
            screen.comes(&dog, false, for_dog);
        } else {
            screen.comes(&dog, false, for_dog);
            screen.comes(&cat, false, for_cat);
        }
        assert_eq!(screen.kept(), [&dog.key], "the cat first: {cat_first}");
        screen.draw(&[&dog]);
        screen.send();
        assert_eq!(screen.terminal.playing(), [for_dog.id]);
        // The cat is made anew when it is on screen again.
        screen.play(&[&cat], &gif(3));
        assert_eq!(screen.kept(), [&cat.key]);
    }

    // Nor does it take the room of one that was seen after it.
    let mut screen = Screen::new();
    screen.images.playing.most_bytes = 3 * FRAME;
    screen.draw(&[&dog]);
    let long_ago = screen.images.frame;
    screen.play(&[&cat], &gif(3));
    screen.draw(&[]);
    let job = screen.makes_frames(&dog, false, long_ago);
    screen.comes(&dog, false, job);
    assert_eq!(screen.kept(), [&cat.key]);
}

/// More than there is memory for at the size it is shown at: it plays at a lower
/// resolution, in the same cells as the picture that stood still there.
#[test]
fn a_gif_that_is_too_large_plays_with_fewer_pixels_in_the_same_cells() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.draw(&[&cat]);
    let still = screen.terminal.pictures[&1].clone();
    assert_eq!(
        (still.pixels, still.cells),
        ([Some(120), Some(60)], [Some(12), Some(3)])
    );
    screen.draw(&[&cat]);
    let request = screen.images.take_animation_requests().remove(0);
    let caps = Caps {
        bytes: 2 * FRAME,
        ..Caps::USUAL
    };
    let made = prepare_within(&gif(4), request.job, caps).map(Box::new);
    screen
        .images
        .on_animation(&request.key, false, request.job, made);
    assert_eq!(screen.draw(&[&cat]), ["show 2", "free 1"]);
    screen.send();
    let plays = &screen.terminal.pictures[&2];
    assert!(plays.playing && plays.gaps.len() == 4);
    assert_eq!(
        (plays.pixels, plays.cells),
        ([Some(84), Some(42)], still.cells)
    );
    // What counts is what it takes, not what it would.
    assert_eq!(screen.images.playing.bytes(), 4 * 4 * 84 * 42);
}

/// A picture seldom ends where a row of cells does.
#[test]
fn the_badge_is_in_the_last_row_that_the_picture_covers_completely() {
    // Rows of twenty pixels, three of them.
    for (height, line) in [(60, 2), (59, 1), (45, 1), (41, 1)] {
        let mut screen = Screen::with(kitty_that_plays(), AnimatedImages::Click);
        screen.pixels = (120, height);
        let cat = moving("cat");
        // Also while its frames are on their way.
        for badge in [" GIF ", "GIF "] {
            screen.draw(&[&cat]);
            for other in 0..SIZE.1 {
                let there = screen.badge_in(0, other).ends_with(badge);
                assert_eq!(there, other == line, "{height} pixels, row {other}");
            }
            screen.images.start_on_click(&cat);
        }
    }
}

#[test]
fn a_first_frame_that_was_painted_over_is_not_built_on() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    screen.answer(&gif(3));
    screen.painted_over = true;
    let told = screen.draw(&[&cat]);
    assert_eq!(told, ["free 1", "free 2"]);
    // Frames of a picture the terminal never got would be refused by it.
    assert!(screen.send().is_empty());
    assert!(screen.images.take_redraw());

    // The still picture is back at once; its frames are tried again after a while.
    screen.painted_over = false;
    assert_eq!(screen.draw(&[&cat]), ["show 3"]);
    screen.draw(&[&cat]);
    assert_eq!(screen.answer(&gif(3)), 0);
    screen.images.playing.known.clear();
    screen.play(&[&cat], &gif(3));
    assert_eq!(screen.terminal.playing().len(), 1);
}

#[test]
fn the_setting_stops_what_plays() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.play(&[&cat], &gif(3));
    screen.images.set_animated_images(AnimatedImages::Off);
    assert_eq!(screen.draw(&[&cat]), ["show 3", "free 2"]);
    screen.draw(&[&cat]);
    assert_eq!(screen.answer(&gif(3)), 0);
    // Off is off: nothing says that it could.
    assert_ne!(screen.badge(0), " GIF ");
    assert!(!screen.images.plays_on_click(&cat));

    screen.images.set_animated_images(AnimatedImages::Auto);
    screen.play(&[&cat], &gif(3));
    assert_eq!(screen.terminal.playing().len(), 1);
}

#[test]
fn on_click_a_gif_plays_when_it_is_told_to() {
    let mut screen = Screen::with(kitty_that_plays(), AnimatedImages::Click);
    let cat = moving("cat");
    for _ in 0..3 {
        screen.draw(&[&cat]);
        assert_eq!(screen.answer(&gif(3)), 0);
    }
    assert_eq!(screen.badge(0), " GIF ");
    assert!(screen.images.plays_on_click(&cat));

    assert!(screen.images.start_on_click(&cat));
    screen.draw(&[&cat]);
    // On its way, and the next click is the viewer's.
    assert!(screen.badge(0).ends_with("GIF "), "{:?}", screen.badge(0));
    assert!(!screen.images.plays_on_click(&cat));
    assert!(!screen.images.start_on_click(&cat));
    screen.play(&[&cat], &gif(3));
    assert_eq!(screen.terminal.playing().len(), 1);
    assert!(!screen.badge(0).contains("GIF"));

    // One that does not move has nothing to play.
    let still = remote_image("mxc://example.org/still", Some((120, 60)));
    assert!(!screen.images.start_on_click(&still));
}

/// Who clicked is told why nothing happens; and then a click opens the viewer again.
#[test]
fn a_click_that_cannot_play_says_why() {
    for (result, still) in [
        (Refused::Still, true),
        (Refused::TooMuch, false),
        (Refused::NoRoom, false),
        (Refused::Failed, false),
    ] {
        let mut screen = Screen::with(kitty_that_plays(), AnimatedImages::Click);
        let cat = moving("cat");
        screen.draw(&[&cat]);
        screen.images.start_on_click(&cat);
        screen.draw(&[&cat]);
        let asked = screen.images.take_animation_requests();
        let job = asked[0].job;
        let said = screen
            .images
            .on_animation(&cat.key, false, job, Err(result));
        assert_eq!(said, Some(result));
        screen.draw(&[&cat]);
        assert_eq!(screen.badge(0) == " GIF ", !still, "{result:?}");
        assert!(!screen.images.plays_on_click(&cat), "{result:?}");
        assert_eq!(screen.answer(&gif(3)), 0);
    }
    // Nobody asked for it: nothing is said.
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    let job = screen.images.take_animation_requests()[0].job;
    let failed = Err(Refused::Failed);
    let said = screen.images.on_animation(&cat.key, false, job, failed);
    assert_eq!(said, None);
}

#[test]
fn a_picture_that_cannot_play_is_not_asked_for_over_and_over() {
    // One frame: it is as still as any other from then on, at any size.
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.play(&[&cat], &gif(1));
    assert_ne!(screen.badge(0), " GIF ");
    assert_eq!(screen.images.motion_of(&cat), Stated::Still);
    screen.size = (6, 2);
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    assert_eq!(screen.answer(&gif(1)), 0);

    // Too large at this size: tried again at another one.
    let mut screen = Screen::new();
    let result = |screen: &mut Screen, why: Refused| {
        screen.draw(&[&moving("cat")]);
        screen.draw(&[&moving("cat")]);
        let asked = screen.images.take_animation_requests();
        for request in &asked {
            let answer = Err(why);
            let images = &mut screen.images;
            images.on_animation(&request.key, false, request.job, answer);
        }
        asked.len()
    };
    assert_eq!(result(&mut screen, Refused::TooMuch), 1);
    assert_eq!(result(&mut screen, Refused::TooMuch), 0);
    screen.size = (6, 2);
    assert_eq!(result(&mut screen, Refused::TooMuch), 1);

    // A file that could not be loaded: after a while.
    let mut screen = Screen::new();
    assert_eq!(result(&mut screen, Refused::Failed), 1);
    assert_eq!(result(&mut screen, Refused::Failed), 0);
    assert_eq!(screen.badge(0), " GIF ");
    let place = Place {
        key: cat.key.clone(),
        viewer: false,
    };
    let again = Instant::now();
    screen
        .images
        .playing
        .known
        .insert(place, Known::Failed { again });
    assert_eq!(result(&mut screen, Refused::Failed), 1);
}

#[test]
fn a_file_that_says_it_is_enormous_is_not_loaded() {
    let mut screen = Screen::new();
    let large = ImageInfo {
        size: Some(MAX_DOWNLOAD + 1),
        ..moving("large")
    };
    screen.draw(&[&large]);
    screen.draw(&[&large]);
    assert_eq!(screen.answer(&gif(3)), 0);
    screen.draw(&[&large]);
    assert_eq!(screen.badge(0), " GIF ");
}

/// A hundred GIFs scrolled past are not downloaded.
#[test]
fn only_a_gif_that_stays_on_screen_is_asked_for() {
    let mut screen = Screen::new();
    let (cat, dog, cow) = (moving("cat"), moving("dog"), moving("cow"));
    screen.images.playing.rest = Duration::from_secs(3600);
    for _ in 0..3 {
        screen.draw(&[&cat, &dog, &cow]);
    }
    assert_eq!(screen.answer(&gif(3)), 0);
    assert!(!screen.images.playing.due(screen.images.frame));

    // It was there for long enough: the clock has it drawn, and it is asked for.
    screen.images.playing.rest = Duration::ZERO;
    assert!(screen.images.playing.due(screen.images.frame));
    screen.draw(&[&cat, &dog, &cow]);
    // Two at a time.
    assert_eq!(screen.images.playing.loading(), 2);
    assert_eq!(screen.answer(&gif(3)), 2);
    screen.draw(&[&cat, &dog, &cow]);
    assert_eq!(screen.answer(&gif(3)), 1);

    // Under a popup it waits, and does not have the window drawn over and over.
    let mut screen = Screen::new();
    screen.covered = true;
    screen
        .images
        .on_loaded(&cat.key, false, Ok(decoded(120, 60)));
    screen.draw(&[&cat]);
    screen.covered = false;
    screen.draw(&[&cat]);
    screen.covered = true;
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    assert!(!screen.images.playing.due(screen.images.frame));
    assert_eq!(screen.answer(&gif(3)), 0);
    screen.covered = false;
    screen.draw(&[&cat]);
    assert_eq!(screen.answer(&gif(3)), 1);

    // One that is not on screen any more is not waited for.
    let mut screen = Screen::new();
    screen.images.playing.rest = Duration::from_secs(3600);
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    screen.draw(&[]);
    screen.images.playing.rest = Duration::ZERO;
    assert!(!screen.images.playing.due(screen.images.frame));
}

#[test]
fn an_answer_nobody_waits_for_is_dropped() {
    let mut screen = Screen::new();
    let cat = moving("cat");
    screen.draw(&[&cat]);
    screen.draw(&[&cat]);
    let asked = screen.images.take_animation_requests();
    let job = asked[0].job;
    let made = |job| prepare_animation(&gif(3), job).map(Box::new);
    // Turned off and on meanwhile: that one is of the past.
    screen.images.set_animated_images(AnimatedImages::Off);
    screen.images.set_animated_images(AnimatedImages::Auto);
    screen.images.on_animation(&cat.key, false, job, made(job));
    assert!(screen.images.playing.motions.is_empty());
    screen.draw(&[&cat]);
    let again = screen.images.take_animation_requests();
    assert_ne!(again[0].job.id, job.id);
    screen.images.on_animation(&cat.key, false, job, made(job));
    assert!(screen.images.playing.motions.is_empty());
    // Another account.
    screen.images.clear();
    let job = again[0].job;
    screen.images.on_animation(&cat.key, false, job, made(job));
    assert!(screen.images.playing.motions.is_empty());
}

#[test]
fn the_viewer_plays_a_picture_of_its_own() {
    let mut screen = Screen::with(kitty_that_plays(), AnimatedImages::Click);
    let cat = moving("cat");
    screen.images.open_viewer(&cat);
    screen
        .images
        .on_loaded(&cat.key, true, Ok(decoded(120, 60)));
    let draw = |screen: &mut Screen, over: bool| {
        let images = &mut screen.images;
        images.begin_frame();
        images.place_first_frame(&cat.key, true, SIZE, over);
        let new = match images.viewer_content(SIZE, over) {
            super::super::ViewerContent::Ready(encoded) => !encoded.shown,
            _ => panic!("the viewer has its picture"),
        };
        if new {
            images.sent_viewer(0, 0);
            // It travels in the first cell.
            let id = images
                .viewer
                .as_ref()
                .and_then(|viewer| viewer.encoded.as_ref()?.kitty_id)
                .unwrap();
            let shown = format!("\x1b_Gq=2,i={id},a=T,U=1,m=0;\x1b\\");
            screen.terminal.take(shown.as_bytes());
        }
        // Opening it is a click of its own: it plays with "On click" too.
        assert_eq!(images.motion_drawn(&cat, true, SIZE, over), None);
        images.verify(|_, _| true);
        let mut tail = images.cleanup_sequence(false);
        tail.push_str(&images.motion_commands(true, true, over));
        screen.terminal.take(tail.as_bytes());
        screen.terminal.told()
    };
    draw(&mut screen, false);
    draw(&mut screen, false);
    assert_eq!(screen.answer(&gif(3)), 1);
    assert_eq!(draw(&mut screen, false), ["show 2", "free 1"]);
    screen.send();
    // The chat is covered by it, it is not.
    assert_eq!(screen.terminal.playing(), [2]);
    // The help over the viewer.
    assert_eq!(draw(&mut screen, true), ["stop 2"]);
    assert_eq!(draw(&mut screen, false), ["play 2"]);

    screen.images.close_viewer();
    screen.draw(&[]);
    assert!(screen.terminal.pictures.is_empty());
    assert!(screen.images.playing.motions.is_empty());
}

#[test]
fn a_terminal_that_cannot_play_is_asked_nothing_and_shows_no_badge() {
    for graphics in [kitty(), Graphics::halfblocks(), Graphics::off()] {
        for mode in [AnimatedImages::Auto, AnimatedImages::Click] {
            let mut screen = Screen::with(graphics, mode);
            let cat = moving("cat");
            for _ in 0..3 {
                screen.draw(&[&cat]);
            }
            assert_eq!(screen.answer(&gif(3)), 0);
            assert!(!screen.badge(0).contains("GIF"), "{graphics:?}");
            assert!(!screen.images.plays_on_click(&cat));
        }
    }
}

/// What a message says is a hint; what the file is decides.
#[test]
fn a_picture_whose_file_moves_plays_although_its_message_does_not_say_so() {
    let mut screen = Screen::with(kitty_that_plays(), AnimatedImages::Click);
    let mut sticker = remote_image("mxc://example.org/sticker", Some((120, 60)));
    screen.draw(&[&sticker]);
    assert!(!screen.images.plays_on_click(&sticker));
    screen.images.note_moves(&sticker.key, true);
    assert!(screen.images.plays_on_click(&sticker));
    screen.draw(&[&sticker]);
    assert_eq!(screen.badge(0), " GIF ");
    // Unless its sender looked and says that it does not.
    sticker.animated = Some(false);
    assert!(!screen.images.plays_on_click(&sticker));

    // A WebP that may move is tried, and nothing is said about it before.
    let mut screen = Screen::new();
    let webp = ImageInfo {
        mime: Some("image/webp".to_owned()),
        ..remote_image("mxc://example.org/webp", Some((120, 60)))
    };
    screen.draw(&[&webp]);
    screen.draw(&[&webp]);
    assert_ne!(screen.badge(0), " GIF ");
    assert_eq!(screen.answer(&gif(1)), 1);
}

/// The demo has no worker: what plays there, and what does not.
#[test]
fn the_demo_has_a_picture_that_plays_and_one_that_is_too_long() {
    use crate::model::{DEMO_ANIMATION, DEMO_IMAGE, DEMO_LONG_ANIMATION, demo_rooms};
    let rooms = demo_rooms();
    let picture = |key: &str| {
        let mut messages = rooms.iter().flat_map(|room| &room.messages);
        messages
            .find_map(|message| message.image.clone().filter(|info| info.key == key))
            .unwrap()
    };
    let mut screen = Screen::new();
    let (plays, long) = (picture(DEMO_ANIMATION), picture(DEMO_LONG_ANIMATION));
    let still = picture(DEMO_IMAGE);
    for _ in 0..4 {
        screen.draw(&[&plays, &long, &still]);
        screen.send();
    }
    assert_eq!(screen.terminal.playing().len(), 1);
    let motion = &screen.images.playing.motions[0];
    assert_eq!(motion.place.key, DEMO_ANIMATION);
    assert_eq!(screen.badge(1), " GIF ");
    assert!(!screen.badge(0).contains("GIF"));
    assert!(!screen.badge(2).contains("GIF"));
}

/// The same, made on a thread, as in the running app.
#[tokio::test]
async fn the_demo_makes_its_frames_on_a_thread() {
    use crate::model::{DEMO_ANIMATION, demo_rooms};
    let rooms = demo_rooms();
    let mut messages = rooms.iter().flat_map(|room| &room.messages);
    let info = messages
        .find_map(|message| {
            message
                .image
                .clone()
                .filter(|info| info.key == DEMO_ANIMATION)
        })
        .unwrap();
    let mut screen = Screen::new();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    screen.images.set_encoder(sender);
    screen.draw(&[&info]);
    screen.draw(&[&info]);
    assert!(screen.images.playing.motions.is_empty());
    let done = tokio::time::timeout(Duration::from_secs(30), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    screen.images.on_encoded(done);
    screen.draw(&[&info]);
    screen.send();
    assert_eq!(screen.terminal.playing().len(), 1);
}

/// What the browser's part is told of each picture, once it says that it plays them.
#[test]
fn the_browser_is_told_which_pictures_play() {
    use crate::app::{App, OsRequest};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    let plays = |browser: bool, mode: AnimatedImages, info: &ImageInfo, clicked: bool| {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        app.set_picture_animations(browser);
        app.images.set_animated_images(mode);
        app.images.request(info);
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (120, 60),
            target: (120, 60),
            moves: false,
            from_full: false,
        });
        let requests = app.take_os_requests();
        let [OsRequest::DecodeImage { id, .. }] = requests.as_slice() else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(*id, Ok((120, 60)));
        if browser && mode != AnimatedImages::Off && info.mime.as_deref() == Some("image/gif") {
            let aid = app.images.anim_id_for(&info.key);
            app.on_browser_anim_stored(aid);
        }
        assert_eq!(app.images.start_on_click(info), clicked);
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                let inline = Inline {
                    info,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
        // The frames are the page's to make: none are asked of the worker.
        assert!(app.images.take_animation_requests().is_empty());
        app.picture_placements()[0].plays
    };
    let cat = moving("cat");
    let still = remote_image("mxc://example.org/still", Some((120, 60)));
    assert!(plays(true, AnimatedImages::Auto, &cat, false));
    assert!(plays(true, AnimatedImages::Click, &cat, true));
    assert!(!plays(true, AnimatedImages::Off, &cat, false));
    assert!(!plays(true, AnimatedImages::Auto, &still, false));
    // Until then all of them stand still.
    assert!(!plays(false, AnimatedImages::Auto, &cat, false));
    assert!(!plays(false, AnimatedImages::Click, &cat, false));
}

#[test]
fn browser_reduced_motion_byte_cap_badge_and_full_anim_fetch() {
    use crate::app::{App, OsRequest};
    use crate::images::{BrowserAnim, BrowserAnimError};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let draw_once = |app: &mut App, info: &ImageInfo, gif_loop: bool| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                let inline = Inline {
                    info,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    gif_loop,
                    covered: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
    };

    // 1. Reduced motion treats Auto like Click (still + GIF badge; click plays; Off stays off).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.set_reduced_motion(true);
    let cat = moving("cat");
    app.images.request(&cat);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: cat.key.clone(),
        full: false,
        bytes: b"GIF89a...".to_vec(),
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: true,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    let cat_aid =
        anim_id.expect("small moving GIF keeps its blob on first fetch under stable anim_id");
    app.on_browser_anim_stored(cat_aid);
    app.on_browser_image_decoded(id, Ok((120, 60)));

    draw_once(&mut app, &cat, false);
    assert!(!app.picture_placements()[0].plays);
    assert!(app.picture_placements()[0].gif_badge);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Explicit click still plays even under reduced motion.
    assert!(app.images.start_on_click(&cat));
    draw_once(&mut app, &cat, false);
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(cat_aid));
    assert!(!app.picture_placements()[0].gif_badge);

    // Off stays Off with no badge under reduced motion.
    app.images.set_animated_images(AnimatedImages::Off);
    draw_once(&mut app, &cat, false);
    assert!(!app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);

    // 2. Over byte cap shows GIF badge, refuses click-to-play and keeps no blob.
    let mut capped = App::demo();
    capped.set_platform(Platform::Browser);
    capped.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    capped.set_picture_animations(true);
    capped.set_browser_animation_limit(100);
    let mut big = moving("big");
    big.size = Some(500);
    capped.images.request(&big);
    capped.on_matrix(MatrixEvent::ImageBytes {
        key: big.key.clone(),
        full: false,
        bytes: vec![0; 150],
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: true,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = capped.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    assert_eq!(anim_id, None, "over-limit GIF must not retain blob");
    capped.on_browser_image_decoded(id, Ok((120, 60)));
    draw_once(&mut capped, &big, false);
    assert!(!capped.picture_placements()[0].plays);
    assert!(capped.picture_placements()[0].gif_badge);
    assert!(!capped.images.plays_on_click(&big));

    // 3. fi.mau.gif video thumbnail gets gif_badge = true, plays = false.
    let mut video_app = App::demo();
    video_app.set_platform(Platform::Browser);
    video_app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    video_app.set_picture_animations(true);
    let mut thumb = remote_image("mxc://example.org/mau", Some((120, 60)));
    thumb.animated = Some(false);
    video_app.images.request(&thumb);
    video_app.on_matrix(MatrixEvent::ImageBytes {
        key: thumb.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, .. }] = video_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    video_app.on_browser_image_decoded(id, Ok((120, 60)));
    draw_once(&mut video_app, &thumb, true);
    assert!(!video_app.picture_placements()[0].plays);
    assert!(video_app.picture_placements()[0].gif_badge);

    // 4. Thumbnailed GIF triggers one debounced BrowserAnim fetch and emits StoreAnimBlob;
    //    !moves marks still and never loops; Invalid never loops.
    let mut thumb_app = App::demo();
    thumb_app.set_platform(Platform::Browser);
    thumb_app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    thumb_app.set_picture_animations(true);
    thumb_app.set_browser_animation_limit(10 * 1024 * 1024);
    let mut gif = moving("thumb-gif");
    gif.size = Some(400_000);
    thumb_app.images.request(&gif);
    thumb_app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = thumb_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    assert_eq!(anim_id, None);
    thumb_app.on_browser_image_decoded(id, Ok((120, 60)));
    // Wait past REST (200 ms) so debounced fetch triggers.
    thumb_app.images.playing.rest = Duration::ZERO;
    draw_once(&mut thumb_app, &gif, false);
    // Before the blob arrives, shows GIF badge and does not claim plays = true.
    assert!(!thumb_app.picture_placements()[0].plays);
    assert!(thumb_app.picture_placements()[0].gif_badge);
    let reqs = thumb_app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, gif.key);
    assert_eq!(reqs[0].max_bytes, 10 * 1024 * 1024);
    // Second draw does not re-request.
    draw_once(&mut thumb_app, &gif, false);
    assert!(thumb_app.images.take_browser_anim_requests().is_empty());
    // Arriving animated bytes emit StoreAnimBlob under the stable anim_id.
    let expected_aid = thumb_app.picture_placements()[0].anim_id.unwrap();
    thumb_app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a!".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    assert!(matches!(
        thumb_app.take_os_requests().as_slice(),
        [OsRequest::StoreAnimBlob { anim_id: got, mime: "image/gif", .. }] if *got == expected_aid
    ));
    thumb_app.on_browser_anim_stored(expected_aid);
    draw_once(&mut thumb_app, &gif, false);
    assert!(thumb_app.picture_placements()[0].plays);
    assert!(!thumb_app.picture_placements()[0].gif_badge);

    // Still response marks still and removes badge without looping.
    let mut still_webp = remote_image("mxc://example.org/still-webp", Some((120, 60)));
    still_webp.mime = Some("image/webp".to_owned());
    thumb_app.images.request(&still_webp);
    thumb_app.on_matrix(MatrixEvent::ImageBytes {
        key: still_webp.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: wid, .. }] = thumb_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    thumb_app.on_browser_image_decoded(wid, Ok((120, 60)));
    draw_once(&mut thumb_app, &still_webp, false);
    assert_eq!(thumb_app.images.take_browser_anim_requests().len(), 1);
    thumb_app.on_matrix(MatrixEvent::BrowserAnim {
        key: still_webp.key.clone(),
        result: Ok(BrowserAnim {
            bytes: Vec::new(),
            mime: "image/webp",
            moves: false,
        }),
    });
    draw_once(&mut thumb_app, &still_webp, false);
    assert!(
        !thumb_app
            .picture_placements()
            .iter()
            .any(|p| p.id == wid && (p.plays || p.gif_badge))
    );
    assert!(thumb_app.images.take_browser_anim_requests().is_empty());

    // Invalid header response stays final and never loops.
    let mut err_gif = moving("err-gif");
    err_gif.size = Some(400_000);
    thumb_app.images.request(&err_gif);
    thumb_app.on_matrix(MatrixEvent::ImageBytes {
        key: err_gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: eid, .. }] = thumb_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    thumb_app.on_browser_image_decoded(eid, Ok((120, 60)));
    draw_once(&mut thumb_app, &err_gif, false);
    assert_eq!(thumb_app.images.take_browser_anim_requests().len(), 1);
    thumb_app.on_matrix(MatrixEvent::BrowserAnim {
        key: err_gif.key.clone(),
        result: Err(BrowserAnimError::Invalid),
    });
    draw_once(&mut thumb_app, &err_gif, false);
    assert!(thumb_app.images.take_browser_anim_requests().is_empty());
}

#[test]
fn browser_static_full_file_never_refetches_but_thumbnail_does() {
    use crate::app::{App, OsRequest};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let draw_once = |app: &mut App, info: &ImageInfo| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                let inline = Inline {
                    info,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    gif_loop: false,
                    covered: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
    };

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    // 1. Static full WebP (`from_full: true, moves: false`) emits zero BrowserAnimRequests.
    let mut full_webp = remote_image("mxc://example.org/full-static-webp", Some((120, 60)));
    full_webp.mime = Some("image/webp".to_owned());
    app.images.request(&full_webp);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: full_webp.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/webp",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: true,
    });
    let [OsRequest::DecodeImage { id: wid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for full WebP");
    };
    app.on_browser_image_decoded(wid, Ok((120, 60)));
    draw_once(&mut app, &full_webp);
    assert!(app.images.take_browser_anim_requests().is_empty());
    assert!(
        !app.picture_placements()
            .iter()
            .any(|p| p.id == wid && (p.plays || p.gif_badge))
    );

    // 2. Single-frame full GIF (`from_full: true, moves: false`) emits zero BrowserAnimRequests.
    let full_gif = moving("full-single-gif");
    app.images.request(&full_gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: full_gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: true,
    });
    let [OsRequest::DecodeImage { id: gid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for full GIF");
    };
    app.on_browser_image_decoded(gid, Ok((120, 60)));
    draw_once(&mut app, &full_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());
    assert!(
        !app.picture_placements()
            .iter()
            .any(|p| p.id == gid && (p.plays || p.gif_badge))
    );

    // 3. Thumbnail (`from_full: false, moves: false`) still schedules one debounced fetch.
    let mut thumb_webp = remote_image("mxc://example.org/thumb-webp", Some((120, 60)));
    thumb_webp.mime = Some("image/webp".to_owned());
    app.images.request(&thumb_webp);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: thumb_webp.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: tid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for thumb WebP");
    };
    app.on_browser_image_decoded(tid, Ok((120, 60)));
    draw_once(&mut app, &thumb_webp);
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, thumb_webp.key);

    // 4. Viewer thumbnail (`full: true, from_full: false, moves: false`) does NOT mark a
    //    large animated GIF permanently still before inline fetches the full file.
    let viewer_gif = moving("viewer-thumb-gif");
    app.images.open_viewer(&viewer_gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: viewer_gif.key.clone(),
        full: true,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for viewer thumb GIF");
    };
    app.on_browser_image_decoded(vid, Ok((120, 60)));
    app.images.close_viewer();
    let _ = app.take_os_requests();
    app.images.request(&viewer_gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: viewer_gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: ivid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for inline thumb GIF");
    };
    app.on_browser_image_decoded(ivid, Ok((120, 60)));
    draw_once(&mut app, &viewer_gif);
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, viewer_gif.key);
}

#[test]
fn browser_anim_eviction_paths_still_reload_and_not_ready_store() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let setup_app = || {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        app.set_picture_animations(true);
        app.set_browser_animation_limit(10 * 1024 * 1024);
        app.images.playing.rest = Duration::ZERO;
        app
    };
    let draw_inline_one = |app: &mut App, info: &ImageInfo| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut app.images,
                    &app.theme,
                    Inline {
                        info,
                        area: Rect::new(0, 0, SIZE.0, SIZE.1),
                        skip: 0,
                        size: SIZE,
                        play_mark: false,
                        gif_loop: false,
                        covered: false,
                    },
                );
            })
            .unwrap();
    };

    // Path 1: AnimBlobCache eviction notifies engine, restores GIF badge, and re-fetches cleanly.
    let mut app = setup_app();
    let mut gif1 = moving("m1-evict");
    gif1.size = Some(400_000);
    app.images.request(&gif1);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif1.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: id1, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    app.on_browser_image_decoded(id1, Ok((120, 60)));
    draw_inline_one(&mut app, &gif1);
    let aid1 = app.picture_placements()[0].anim_id.unwrap();
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif1.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a1".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    let _ = app.take_os_requests();
    app.on_browser_anim_stored(aid1);
    draw_inline_one(&mut app, &gif1);
    assert!(app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);

    // Evicted from AnimBlobCache -> shows GIF badge again and re-requests full bytes.
    app.on_browser_anim_evicted(&[aid1]);
    draw_inline_one(&mut app, &gif1);
    assert!(!app.picture_placements()[0].plays);
    assert!(app.picture_placements()[0].gif_badge);
    let refetch = app.images.take_browser_anim_requests();
    assert_eq!(refetch.len(), 1);
    assert_eq!(refetch[0].key, gif1.key);

    // Path 2: Still bitmap eviction + thumbnail reload keeps playing via stable anim_id (0 re-fetch).
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif1.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a1".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    let _ = app.take_os_requests();
    app.on_browser_anim_stored(aid1);
    app.images.entries.clear();
    app.images.request(&gif1);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif1.key.clone(),
        full: false,
        bytes: vec![4, 5, 6],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: id2, .. }] = app.take_os_requests()[..] else {
        panic!("expected reloaded DecodeImage");
    };
    assert_ne!(id1, id2);
    app.on_browser_image_decoded(id2, Ok((120, 60)));
    draw_inline_one(&mut app, &gif1);
    assert_eq!(app.picture_placements()[0].id, id2);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid1));
    assert!(app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Path 3: BrowserAnim arriving while entry is NOT Ready still emits StoreAnimBlob under anim_id.
    let mut app3 = setup_app();
    let gif3 = moving("m1-not-ready");
    let expected_aid3 = app3.images.anim_id_for(&gif3.key);
    assert!(!app3.images.entries.contains_key(&gif3.key));
    app3.on_matrix(MatrixEvent::BrowserAnim {
        key: gif3.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a3".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    assert!(matches!(
        app3.take_os_requests().as_slice(),
        [OsRequest::StoreAnimBlob { anim_id, mime: "image/gif", .. }] if *anim_id == expected_aid3
    ));
    app3.on_browser_anim_stored(expected_aid3);
    // Later thumbnail decode reuses that already-stored blob immediately.
    app3.images.request(&gif3);
    app3.on_matrix(MatrixEvent::ImageBytes {
        key: gif3.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: id3, .. }] = app3.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    app3.on_browser_image_decoded(id3, Ok((120, 60)));
    draw_inline_one(&mut app3, &gif3);
    assert!(app3.picture_placements()[0].plays);
    assert!(app3.images.take_browser_anim_requests().is_empty());
}

#[test]
fn browser_anim_no_room_does_not_loop_and_retries_after_room_or_reentry() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    let draw_many = |app: &mut App, infos: &[&ImageInfo]| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                for (row, info) in (0u16..).zip(infos) {
                    draw_inline(
                        frame,
                        &mut app.images,
                        &app.theme,
                        Inline {
                            info,
                            area: Rect::new(0, row * 4, SIZE.0, SIZE.1),
                            skip: 0,
                            size: SIZE,
                            play_mark: false,
                            gif_loop: false,
                            covered: false,
                        },
                    );
                }
            })
            .unwrap();
    };

    let gifs: Vec<ImageInfo> = ["g1", "g2", "g3", "g4"]
        .into_iter()
        .map(|name| {
            let mut g = moving(name);
            g.size = Some(400_000);
            g
        })
        .collect();
    for g in &gifs {
        app.images.request(g);
        app.on_matrix(MatrixEvent::ImageBytes {
            key: g.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/jpeg",
            original: (120, 60),
            target: (120, 60),
            moves: false,
            from_full: false,
        });
        let [OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(id, Ok((120, 60)));
    }
    let refs: Vec<&ImageInfo> = gifs.iter().collect();
    let max_blobs = 3usize;
    let mut stored_count = 0usize;
    let mut total_requests = 0usize;

    for _ in 0..50 {
        draw_many(&mut app, &refs);
        let reqs = app.images.take_browser_anim_requests();
        total_requests += reqs.len();
        for req in reqs {
            app.on_matrix(MatrixEvent::BrowserAnim {
                key: req.key.clone(),
                result: Ok(BrowserAnim {
                    bytes: b"GIF89a!".to_vec(),
                    mime: "image/gif",
                    moves: true,
                }),
            });
            for os in app.take_os_requests() {
                if let OsRequest::StoreAnimBlob { anim_id, .. } = os {
                    if stored_count < max_blobs {
                        stored_count += 1;
                        app.on_browser_anim_stored(anim_id);
                    } else {
                        app.on_browser_anim_no_room(anim_id);
                    }
                }
            }
        }
    }
    assert_eq!(total_requests, 4, "extra GIF must NOT loop over 50 frames");
    let g4_placed = app.picture_placements()[3];
    assert!(!g4_placed.plays);
    assert!(g4_placed.gif_badge);

    // Leaving view for a frame and returning allows retrying g4 once.
    draw_many(&mut app, &refs[..3]);
    draw_many(&mut app, &refs);
    let after_reentry = app.images.take_browser_anim_requests();
    assert_eq!(after_reentry.len(), 1);
    assert_eq!(after_reentry[0].key, gifs[3].key);

    // Mark g4 no_room again, then verify eviction (room freeing) clears no_room.
    let g4_aid = g4_placed.anim_id.unwrap();
    let g1_aid = app.picture_placements()[0].anim_id.unwrap();
    app.on_browser_anim_no_room(g4_aid);
    draw_many(&mut app, &refs);
    assert!(app.images.take_browser_anim_requests().is_empty());
    app.on_browser_anim_evicted(&[g1_aid]);
    draw_many(&mut app, &refs);
    let after_evict = app.images.take_browser_anim_requests();
    assert_eq!(after_evict.len(), 2);
}

#[test]
fn browser_viewer_clears_inline_no_room_and_fetches_once() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    use crate::ui::image::draw_viewer;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    let mut gif = moving("l5-no-room-viewer");
    gif.size = Some(400_000);
    app.images.request(&gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
        panic!("expected inline DecodeImage");
    };
    app.on_browser_image_decoded(id, Ok((120, 60)));

    let draw_inline_one = |app: &mut App| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut app.images,
                    &app.theme,
                    Inline {
                        info: &gif,
                        area: Rect::new(0, 0, SIZE.0, SIZE.1),
                        skip: 0,
                        size: SIZE,
                        play_mark: false,
                        gif_loop: false,
                        covered: false,
                    },
                );
            })
            .unwrap();
    };
    draw_inline_one(&mut app);
    let aid = app.picture_placements()[0].anim_id.unwrap();
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    app.on_browser_anim_no_room(aid);
    // Keep inline on screen right before opening viewer so `last_seen + 1 >= frame`.
    draw_inline_one(&mut app);
    assert!(!app.picture_placements()[0].plays);
    assert!(app.picture_placements()[0].gif_badge);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Open viewer: `open_viewer` clears `no_room` so the viewer fetches once immediately.
    app.images.open_viewer(&gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: true,
        bytes: vec![4, 5, 6],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid, .. }] = app.take_os_requests()[..] else {
        panic!("expected viewer DecodeImage");
    };
    app.on_browser_image_decoded(vid, Ok((120, 60)));
    app.images.begin_frame();
    let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
    window
        .draw(|frame| {
            draw_viewer(frame, &mut app, Rect::new(0, 0, 40, 24));
        })
        .unwrap();
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, gif.key);

    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a!".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    let _ = app.take_os_requests();
    app.on_browser_anim_stored(aid);
    app.images.begin_frame();
    window
        .draw(|frame| {
            draw_viewer(frame, &mut app, Rect::new(0, 0, 40, 24));
        })
        .unwrap();
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid));
}

#[test]
fn browser_viewer_reuses_inline_blob_or_fetches_immediately() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    use crate::ui::image::draw_viewer;

    let draw_viewer_once = |app: &mut App| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_viewer(frame, app, Rect::new(0, 0, 40, 24));
            })
            .unwrap();
    };

    // 1. Viewer opened on a thumbnailed GIF with no inline blob fetches immediately (no REST wait).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::from_secs(3600);
    let mut gif = moving("viewer-direct-gif");
    gif.size = Some(400_000);
    app.images.open_viewer(&gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: true,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid, .. }] = app.take_os_requests()[..] else {
        panic!("expected viewer DecodeImage");
    };
    app.on_browser_image_decoded(vid, Ok((120, 60)));
    draw_viewer_once(&mut app);
    assert!(!app.picture_placements()[0].plays);
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, gif.key);
    let aid = app.picture_placements()[0].anim_id.unwrap();
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a!".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    assert!(matches!(
        app.take_os_requests().as_slice(),
        [OsRequest::StoreAnimBlob { anim_id, .. }] if *anim_id == aid
    ));
    app.on_browser_anim_stored(aid);
    draw_viewer_once(&mut app);
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid));

    // 2. Re-opening viewer reuses the exact same anim_id with zero extra fetches.
    app.images.close_viewer();
    let _ = app.take_os_requests();
    app.images.open_viewer(&gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: true,
        bytes: vec![4, 5, 6],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid2, .. }] = app.take_os_requests()[..] else {
        panic!("expected second viewer DecodeImage");
    };
    app.on_browser_image_decoded(vid2, Ok((120, 60)));
    draw_viewer_once(&mut app);
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid));
    assert!(app.images.take_browser_anim_requests().is_empty());
}

#[test]
fn browser_anim_transient_retries_after_retry_while_invalid_stays_final() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnimError;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let draw_inline_one = |app: &mut App, info: &ImageInfo| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut app.images,
                    &app.theme,
                    Inline {
                        info,
                        area: Rect::new(0, 0, SIZE.0, SIZE.1),
                        skip: 0,
                        size: SIZE,
                        play_mark: false,
                        gif_loop: false,
                        covered: false,
                    },
                );
            })
            .unwrap();
    };

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    let mut t_gif = moving("transient-gif");
    t_gif.size = Some(400_000);
    let mut i_gif = moving("invalid-gif");
    i_gif.size = Some(400_000);
    for g in [&t_gif, &i_gif] {
        app.images.request(g);
        app.on_matrix(MatrixEvent::ImageBytes {
            key: g.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/jpeg",
            original: (120, 60),
            target: (120, 60),
            moves: false,
            from_full: false,
        });
        let [OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(id, Ok((120, 60)));
    }

    // Both request once.
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    draw_inline_one(&mut app, &i_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);

    app.on_matrix(MatrixEvent::BrowserAnim {
        key: t_gif.key.clone(),
        result: Err(BrowserAnimError::Transient),
    });
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: i_gif.key.clone(),
        result: Err(BrowserAnimError::Invalid),
    });

    // Immediately after failure, neither retries.
    draw_inline_one(&mut app, &t_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());
    draw_inline_one(&mut app, &i_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Once RETRY expires, Transient retries while Invalid stays final.
    app.images
        .playing
        .browser_anim_retry
        .insert(t_gif.key.clone(), Instant::now());
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    draw_inline_one(&mut app, &i_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // In Click mode, Transient does NOT tight-loop, and explicit re-click retries immediately.
    app.images.set_animated_images(AnimatedImages::Click);
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: t_gif.key.clone(),
        result: Err(BrowserAnimError::Transient),
    });
    assert!(app.images.start_on_click(&t_gif));
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: t_gif.key.clone(),
        result: Err(BrowserAnimError::Transient),
    });
    draw_inline_one(&mut app, &t_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());
    assert!(app.images.plays_on_click(&t_gif));
    assert!(app.images.start_on_click(&t_gif));
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
}

#[test]
fn browser_anim_failed_load_marks_unplayable_without_badge() {
    use crate::app::{App, OsRequest};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);

    let gif = moving("bad-payload-gif");
    app.images.request(&gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: false,
        bytes: b"GIF89a!".to_vec(),
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: true,
        from_full: true,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    let aid = anim_id.unwrap();
    app.on_browser_anim_stored(aid);
    app.on_browser_image_decoded(id, Ok((120, 60)));

    app.on_browser_anim_failed(aid);
    app.images.begin_frame();
    let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
    window
        .draw(|frame| {
            draw_inline(
                frame,
                &mut app.images,
                &app.theme,
                Inline {
                    info: &gif,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    gif_loop: false,
                    covered: false,
                },
            );
        })
        .unwrap();
    assert!(!app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);
    assert_eq!(app.picture_placements()[0].anim_id, None);
    assert!(app.images.take_browser_anim_requests().is_empty());
}
