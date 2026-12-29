//! Pictures that move: playing by themselves or on a click, and what is said about one that cannot.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    KEY, app_with, click, fetches, frame, key, kitty_cells, loaded, picture, row_of, screen, text,
};
use crate::action::Pane;
use crate::app::App;
use crate::images::Graphics;
use crate::images::testing::{decoded, remote_image};
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::ImageInfo;

/// A message with a GIF, in a terminal that plays them, and its still picture there.
fn app_with_a_gif(
    mode: crate::config::AnimatedImages,
) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let gif = ImageInfo {
        name: "cat.gif".into(),
        mime: Some("image/gif".into()),
        animated: Some(true),
        ..remote_image(KEY, Some((320, 200)))
    };
    let (mut app, mut terminal, commands) = app_with(
        crate::images::testing::kitty_that_plays(),
        vec![text("0", "before"), picture("1", gif)],
    );
    app.animated_images = mode;
    app.images.set_animated_images(mode);
    app.on_matrix(loaded(320, 200));
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    (app, terminal, commands)
}

/// The frames that were asked for: for the viewer or not, and for which job.
fn asked_frames(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(bool, crate::images::Job)> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::FetchAnimation { viewer, job, .. } => Some((viewer, job)),
            _ => None,
        })
        .collect()
}

fn frames_for(viewer: bool, job: crate::images::Job) -> MatrixEvent {
    let file = crate::images::demo::demo_animation(crate::model::DEMO_ANIMATION);
    MatrixEvent::Animation {
        key: KEY.into(),
        viewer,
        job,
        result: crate::images::prepare_animation(&file, job).map(Box::new),
    }
}

/// "On click": the first press (a click, or `o` on the message) plays the picture
/// where it is, the next one opens the viewer, and the hint says which it is.
#[test]
fn with_on_click_the_first_press_plays_a_gif_and_the_next_opens_the_viewer() {
    use crate::config::AnimatedImages;
    for by_key in [false, true] {
        let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Click);
        assert!(asked_frames(&mut commands).is_empty());
        assert!(screen(&terminal).contains(" GIF "));
        let press = |app: &mut App, terminal: &Terminal<TestBackend>| {
            if by_key {
                app.on_event(key(KeyCode::Char('o')));
            } else {
                let (x, y, _) = kitty_cells(terminal.backend().buffer())[40];
                app.on_event(click(x, y));
            }
        };
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        frame(&mut app, &mut terminal);
        let hint = |app: &App| {
            let message = &app.messages()[1];
            crate::ui::timeline_open_hint(app, message, false)
        };
        assert_eq!(hint(&app), Some("play"));

        app.take_dirty();
        press(&mut app, &terminal);
        assert!(!app.images.viewer_open(), "by key: {by_key}");
        assert!(app.take_dirty());
        frame(&mut app, &mut terminal);
        let asked = asked_frames(&mut commands);
        assert_eq!(asked.len(), 1);
        assert!(!asked[0].0);
        // On its way: the badge says that it is.
        assert!(screen(&terminal).contains("⠋ GIF "));
        assert_eq!(hint(&app), Some("view"));

        app.on_matrix(frames_for(false, asked[0].1));
        frame(&mut app, &mut terminal);
        let _ = app.image_cleanup(false);
        assert!(app.images.has_frame_of_motion());
        assert!(app.toast.is_none());

        press(&mut app, &terminal);
        assert!(app.images.viewer_open(), "by key: {by_key}");
    }
}

#[test]
fn a_gif_plays_by_itself_with_auto_and_a_press_opens_the_viewer() {
    use crate::config::AnimatedImages;
    let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Auto);
    let mut asked = asked_frames(&mut commands);
    // Nobody scrolled past it: the clock has it asked for. (On a very busy machine the
    // moment may be over already.)
    if asked.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(250));
        app.take_dirty();
        app.on_tick();
        assert!(app.take_dirty());
        frame(&mut app, &mut terminal);
        asked = asked_frames(&mut commands);
    }
    assert_eq!(asked.len(), 1);
    app.on_matrix(frames_for(false, asked[0].1));
    frame(&mut app, &mut terminal);
    assert!(!screen(&terminal).contains("GIF "));

    // The viewer has one of its own, of the whole file.
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(1);
    app.on_event(key(KeyCode::Char('o')));
    assert!(app.images.viewer_open());
    app.on_matrix(MatrixEvent::Image {
        key: KEY.into(),
        full: true,
        result: Ok(decoded(320, 200)),
    });
    frame(&mut app, &mut terminal);
    frame(&mut app, &mut terminal);
    let asked = asked_frames(&mut commands);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].0);

    // Off: neither.
    let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Off);
    std::thread::sleep(std::time::Duration::from_millis(250));
    app.on_tick();
    frame(&mut app, &mut terminal);
    assert!(asked_frames(&mut commands).is_empty());
    assert!(!screen(&terminal).contains("GIF "));
    app.set_focus(Pane::Timeline);
    app.timeline.selected = Some(1);
    app.on_event(key(KeyCode::Char('o')));
    assert!(app.images.viewer_open());
}

/// Who clicked is told why it does not play, in words, and gets the viewer next.
#[test]
fn a_gif_that_cannot_play_says_why_to_who_clicked_it() {
    use crate::config::AnimatedImages;
    use crate::images::Refused;
    for (why, said) in [
        (Refused::Still, "This picture does not move"),
        (Refused::TooMuch, "Too long or too large"),
        (Refused::NoRoom, "No room to play it"),
        (Refused::Failed, "could not be played"),
    ] {
        let (mut app, mut terminal, mut commands) = app_with_a_gif(AnimatedImages::Click);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.on_event(key(KeyCode::Char('o')));
        frame(&mut app, &mut terminal);
        let (viewer, job) = asked_frames(&mut commands)[0];
        app.on_matrix(MatrixEvent::Animation {
            key: KEY.into(),
            viewer,
            job,
            result: Err(why),
        });
        let (toast, _) = app.toast.as_ref().unwrap();
        assert!(toast.contains(said), "{why:?}: {toast}");
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open(), "{why:?}");
    }
}

/// The badge is in the lower right corner, beside the picture's own cells, in a
/// usual window and in a narrow one; and there is none where it would not fit.
#[test]
fn a_gif_that_waits_for_a_click_says_what_it_is() {
    use crate::config::AnimatedImages;
    for width in [80, 41] {
        let (mut app, _, _commands) = app_with_a_gif(AnimatedImages::Click);
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        app.on_event(InputEvent::Resize(width, 24));
        frame(&mut app, &mut terminal);
        frame(&mut app, &mut terminal);
        // A kitty picture's cells say nothing to a reader: a sign for each of them.
        let buffer = terminal.backend_mut().buffer().clone();
        let shown: String = (0..24)
            .map(|y| {
                let row = (0..width).map(|x| {
                    let symbol = buffer[(x, y)].symbol();
                    if symbol.contains('\u{10EEEE}') {
                        "▒"
                    } else {
                        symbol
                    }
                });
                row.collect::<String>().trim_end().to_owned() + "\n"
            })
            .collect();
        insta::assert_snapshot!(format!("gif_badge_{width}x24"), shown);
    }
}

#[test]
fn a_failure_dropped_from_the_cache_is_tried_again() {
    let (mut app, mut terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![
            picture("1", remote_image(KEY, Some((320, 200)))),
            text("2", "after"),
        ],
    );
    app.on_matrix(MatrixEvent::Image {
        key: KEY.into(),
        full: false,
        result: Err("could not be loaded".into()),
    });
    frame(&mut app, &mut terminal);
    let line = row_of(&terminal, "could not be loaded");
    assert_eq!(row_of(&terminal, "after"), line + 1);
    fetches(&mut commands);

    // Many other pictures come and go until the cache drops the failure.
    for n in 0..300 {
        let other = remote_image(&format!("mxc://example.org/other{n}"), None);
        app.images.begin_frame();
        app.images.request(&other);
        app.images.on_loaded(&other.key, false, Err("no".into()));
    }
    app.images.take_requests();
    assert!(!app.images.is_loading(KEY));
    // The row does not keep saying "could not be loaded" for a picture nobody
    // remembers failing: its space is back and it is asked for again.
    frame(&mut app, &mut terminal);
    assert!(!screen(&terminal).contains("could not be loaded"));
    assert!(row_of(&terminal, "after") - row_of(&terminal, "cat.png") > 2);
    assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
}
