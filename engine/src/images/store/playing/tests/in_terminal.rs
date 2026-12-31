//! What the terminal is told of a picture that moves: its frames once, one by one, and only while
//! it is looked at; to stop and to go on; and that they go when the picture goes. Then how much of
//! its memory the frames of all pictures may take together and which of them wait, the picture in
//! the viewer, and a terminal that cannot play.

use super::*;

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
            super::super::super::ViewerContent::Ready(encoded) => !encoded.shown,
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
