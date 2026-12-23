use std::cell::RefCell;
use std::rc::Rc;

use ratatui::layout::Rect;
use ratatui::{Terminal, TerminalOptions, Viewport};

use super::*;
use crate::app::App;
use crate::images::kitty_model::KittyModel;
use crate::images::testing::kitty_that_plays;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::shell::terminal::{draw_frame, flush_images};

/// What was written and not looked at yet.
#[derive(Clone, Default)]
struct Written(Rc<RefCell<Vec<u8>>>);

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The demo in the room with the pictures that move, as the event loop runs it.
struct Run {
    app: App,
    window: Terminal<TermBackend<Written>>,
    written: Written,
    terminal: KittyModel,
    pace: Pace,
    /// What the panic hook knows.
    crash: &'static ForCrash,
}

impl Run {
    fn new() -> Self {
        let mut app = App::demo();
        app.images = ImageStore::new(kitty_that_plays());
        let room = app
            .rooms
            .iter()
            .position(|room| room.name == "off-topic")
            .unwrap();
        app.rooms.swap(0, room);
        // The large one takes long to make without the compiler's optimisations.
        app.rooms[0].messages.retain(|message| {
            let key = message.image.as_ref().map(|image| image.key.as_str());
            key != Some(crate::model::DEMO_LARGE_ANIMATION)
        });
        let written = Written::default();
        // Not the app's own: other tests draw at the same time.
        let crash: &'static ForCrash = Box::leak(Box::new(ForCrash::new()));
        let window = Terminal::with_options(
            TermBackend::with_crash_notes(written.clone(), crash),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 100, 40)),
            },
        )
        .unwrap();
        Self {
            app,
            window,
            written,
            terminal: KittyModel::default(),
            // Over SSH: little at a time, so that there is a middle to look at.
            pace: Pace::new(true),
            crash,
        }
    }

    /// What was written since the last call; the terminal has taken it.
    fn read(&mut self) -> String {
        let bytes = std::mem::take(&mut *self.written.0.borrow_mut());
        self.terminal.take(&bytes);
        String::from_utf8(bytes).unwrap()
    }

    fn draw(&mut self) -> String {
        draw_frame(&mut self.window, &mut self.app).unwrap();
        self.read()
    }

    /// Draws if something asked for it, as the loop does.
    fn draw_if_dirty(&mut self) -> String {
        if self.app.take_dirty() {
            self.draw()
        } else {
            String::new()
        }
    }

    fn turn(&mut self, writable: bool) -> String {
        let backend = self.window.backend_mut();
        self.pace
            .turn(backend, &mut self.app.images, || writable)
            .unwrap();
        self.read()
    }

    /// The app crashes here: the panic hook writes what it knows to be needed.
    fn crash(&mut self) {
        self.terminal.take(self.crash.take_down().as_bytes());
    }

    fn has_more(&self) -> bool {
        self.pace
            .due(self.window.backend(), &self.app.images)
            .is_some()
    }

    /// Up to where the first frame waits to be sent.
    fn until_there_are_frames(&mut self) {
        let start = Instant::now();
        while !self.has_more() {
            assert!(start.elapsed() < Duration::from_secs(30), "no frame came");
            std::thread::sleep(Duration::from_millis(20));
            self.app.on_tick();
            self.draw();
        }
        assert!(self.terminal.playing().is_empty());
    }

    /// Up to the first bytes of the first frame.
    fn until_frames_go_out(&mut self) {
        self.until_there_are_frames();
        assert!(!self.turn(true).is_empty());
        assert!(self.terminal.is_open());
    }

    fn until_it_plays(&mut self) {
        self.until_frames_go_out();
        while self.has_more() {
            self.turn(true);
        }
        assert_eq!(self.terminal.playing().len(), 1);
    }

    fn key(&mut self, key: char) {
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
        self.app.on_event(InputEvent::Key(key));
    }
}

/// What is typed is on screen although a picture is only half sent, and the picture is
/// none the worse for it: the terminal's model refuses what must not come in between.
#[test]
fn typing_is_seen_while_a_picture_is_being_sent() {
    let mut run = Run::new();
    run.app.focus = crate::action::Pane::Composer;
    run.until_frames_go_out();
    for key in ['q', 'z', 'j'] {
        run.key(key);
        let drawn = run.draw_if_dirty();
        assert!(drawn.contains(key), "{key} in {drawn:?}");
        assert!(run.terminal.is_open());
        assert!(!run.turn(true).is_empty());
    }
    while run.has_more() {
        let sent = run.turn(true);
        assert!(sent.len() <= SSH_TURN_BYTES + 8 * 1024, "{}", sent.len());
    }
    let [playing] = run.terminal.playing()[..] else {
        panic!("one of the two plays");
    };
    assert_eq!(run.terminal.pictures[&playing].gaps, [50; 24]);
    // Sent once: however often it is drawn, no more is said about it.
    run.terminal.told();
    run.app.mark_dirty();
    run.draw_if_dirty();
    assert!(!run.has_more());
    assert!(run.terminal.told().is_empty());
}

#[test]
fn a_picture_stops_when_the_window_or_the_chat_is_not_looked_at() {
    let mut run = Run::new();
    run.until_it_plays();
    let playing = run.terminal.playing();

    run.app.on_event(InputEvent::FocusLost);
    run.draw_if_dirty();
    assert!(run.terminal.playing().is_empty());
    run.app.on_event(InputEvent::FocusGained);
    run.draw_if_dirty();
    assert_eq!(run.terminal.playing(), playing);

    // The help over the chat, and gone again.
    run.app.perform(crate::action::Action::ToggleHelp);
    run.draw_if_dirty();
    assert!(run.terminal.playing().is_empty());
    run.app.perform(crate::action::Action::ToggleHelp);
    run.draw_if_dirty();
    assert_eq!(run.terminal.playing(), playing);

    // Another room.
    run.app.perform(crate::action::Action::RoomNext);
    run.draw_if_dirty();
    assert!(run.terminal.playing().is_empty());
}

/// On quitting, for an editor and for Ctrl-Z, in the middle of a frame too.
#[test]
fn nothing_plays_on_in_a_terminal_that_is_handed_back() {
    for playing in [false, true] {
        let mut run = Run::new();
        if playing {
            run.until_it_plays();
        } else {
            run.until_frames_go_out();
        }
        assert!(!run.terminal.pictures.is_empty());
        flush_images(&mut run.app, run.window.backend_mut());
        run.read();
        assert!(run.terminal.pictures.is_empty(), "playing: {playing}");
        assert!(!run.terminal.is_open());
        assert!(!run.has_more());
        assert_eq!(run.turn(true), "");
    }
}

#[test]
fn a_terminal_that_takes_nothing_is_written_nothing() {
    let mut run = Run::new();
    run.until_frames_go_out();
    let before = Instant::now();
    assert_eq!(run.turn(false), "");
    let next = run.pace.due(run.window.backend(), &run.app.images).unwrap();
    assert!(next >= before + BUSY_PAUSE);
    assert!(!run.turn(true).is_empty());
}

/// A frame is taken when it can be sent, not before: until then somebody may look at
/// something else.
#[test]
fn no_frame_is_begun_while_the_terminal_takes_nothing() {
    let mut run = Run::new();
    run.until_there_are_frames();
    for _ in 0..3 {
        assert_eq!(run.turn(false), "");
        assert!(!run.window.backend().frame_open());
    }
    run.app.perform(crate::action::Action::RoomNext);
    run.draw();
    assert!(!run.has_more());
    assert_eq!(run.turn(true), "");
    assert!(!run.terminal.is_open());

    // Back again: all of them are still to come.
    run.app.perform(crate::action::Action::RoomPrev);
    run.draw();
    while run.has_more() {
        run.turn(true);
    }
    let [playing] = run.terminal.playing()[..] else {
        panic!("one of the two plays");
    };
    assert_eq!(run.terminal.pictures[&playing].gaps, [50; 24]);
}

#[test]
fn the_pause_between_two_turns_follows_the_line() {
    let milliseconds = Duration::from_millis;
    let here = Pace::new(false);
    // As long as the writing took, within limits.
    assert_eq!(here.pause(TURN_BYTES, Duration::ZERO, false), PAUSE);
    assert_eq!(
        here.pause(TURN_BYTES, milliseconds(7), false),
        milliseconds(7)
    );
    assert_eq!(
        here.pause(TURN_BYTES, milliseconds(9000), false),
        LONGEST_PAUSE
    );
    assert_eq!(here.pause(0, Duration::ZERO, true), BUSY_PAUSE);

    // Over SSH: at most half a megabyte in a second, whatever the server swallows.
    let there = Pace::new(true);
    let pause = there.pause(SSH_TURN_BYTES, Duration::ZERO, false);
    assert_eq!(
        pause * (SSH_BYTES_PER_SECOND / SSH_TURN_BYTES as u32),
        Duration::from_secs(1)
    );
    assert_eq!(there.pause(0, Duration::ZERO, true), BUSY_PAUSE);
}

/// The panic hook knows no app. What it writes ends the frame that may be under way, and
/// takes every picture with frames down.
#[test]
fn a_crash_leaves_no_picture_playing() {
    for playing in [false, true] {
        let mut run = Run::new();
        if playing {
            run.until_it_plays();
            run.draw();
        } else {
            run.until_frames_go_out();
        }
        let ids: Vec<u32> = run.app.images.ids_in_motion().collect();
        assert_eq!(ids.len(), 1);
        assert!(run.terminal.pictures.contains_key(&ids[0]));
        run.crash();
        assert!(!run.terminal.is_open());
        assert!(!run.terminal.pictures.contains_key(&ids[0]));
        // Once.
        assert_eq!(run.crash.take_down(), "");
    }
}

/// A frame is half sent when its picture is dropped: that it is to be deleted waits for the
/// end of the frame. A crash before that ends the frame and deletes the picture.
#[test]
fn a_crash_takes_down_a_picture_that_was_just_dropped() {
    for sent in [false, true] {
        let mut run = Run::new();
        // What else is in the other room is there already.
        run.app.perform(crate::action::Action::RoomNext);
        run.draw();
        run.app.perform(crate::action::Action::RoomPrev);
        run.draw();
        run.until_frames_go_out();
        let ids: Vec<u32> = run.app.images.ids_in_motion().collect();
        run.app.perform(crate::action::Action::RoomNext);
        run.app
            .images
            .set_animated_images(crate::config::AnimatedImages::Off);
        run.draw();
        assert_eq!(run.app.images.ids_in_motion().count(), 0);
        assert!(run.terminal.is_open());
        assert!(run.terminal.pictures.contains_key(&ids[0]));
        if sent {
            while run.has_more() {
                run.turn(true);
            }
            run.draw();
            assert_eq!(run.crash.take_down(), "");
        } else {
            run.crash();
        }
        assert!(!run.terminal.is_open());
        assert!(!run.terminal.pictures.contains_key(&ids[0]));
    }
}

#[test]
fn the_panic_hook_forgets_a_picture_once_the_terminal_was_told_to_delete_it() {
    let crash = ForCrash::new();
    let deletes = |ids: &[u32]| -> String {
        let one = |id| format!("\x1b_Ga=d,d=I,q=2,i={id}\x1b\\");
        ids.iter().map(one).collect()
    };
    crash.remember([5, 6, 7], &[]);
    // The first two are dropped, one of them only after a frame; and one is new.
    crash.remember([7, 9], &[6, 100]);
    crash.remember([7, 9], &[6, 100]);
    assert_eq!(crash.take_down(), deletes(&[7, 9, 6]));
    crash.remember([7], &[]);
    crash.remember([], &[]);
    assert_eq!(crash.take_down(), "");
    // More than there is room for are not more than are kept.
    crash.remember(1..1000, &[]);
    crash.remember([8, 9], &[]);
    crash.frame_open(true);
    let end = "\x1b_Ga=f,q=2,m=0;\x1b\\";
    assert_eq!(crash.take_down(), format!("{end}{}", deletes(&[8, 9])));
}
