//! Of which pictures the frames are asked for, and how often: by the setting and by a click, after
//! a picture stayed on screen for a moment, and no more once it is known that it cannot play. At
//! the end the demo, which has no worker to ask.

use super::*;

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
