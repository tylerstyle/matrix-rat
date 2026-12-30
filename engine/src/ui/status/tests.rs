use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::audio::record::RecordControl;
use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::platform::Platform;
use crate::ui::hit::HitId;

/// What a recording of seven seconds says.
const TIME: &str = "● 0:07";
const HEIGHT: u16 = 24;

/// The whole screen, and the column in its last row at which `words` begin, if they are there.
fn drawn(app: &mut App, width: u16, words: &str) -> Option<u16> {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let row: Vec<&str> = (0..width)
        .map(|x| buffer[(x, HEIGHT - 1)].symbol())
        .collect();
    let words: Vec<String> = words.chars().map(String::from).collect();
    let at = row.windows(words.len()).position(|here| here == words)?;
    u16::try_from(at).ok()
}

fn recording(platform: Platform) -> (App, tokio::sync::mpsc::UnboundedReceiver<RecordControl>) {
    let mut app = App::demo();
    app.platform = platform;
    // In the browser this would stand beside the time, and going there ends the recording, too.
    for room in &mut app.rooms {
        (room.mentions, room.mention) = (0, false);
    }
    let asked = app.start_test_recording(Duration::from_secs(7));
    (app, asked)
}

/// A click on the time of a recording ends it and keeps what was recorded, in the terminal as in
/// the browser. One beside it does nothing to it. (In the browser, where it may be a finger, the
/// column next to the time counts as the time.)
#[test]
fn a_click_on_the_time_of_a_recording_ends_it_and_one_beside_it_does_not() {
    const WIDTH: u16 = 120;
    for (platform, spare) in [(Platform::Terminal, 0), (Platform::Browser, 1)] {
        let (mut app, _asked) = recording(platform);
        let at = drawn(&mut app, WIDTH, TIME).expect("the time is there");
        let time = at..at + 6;
        let row = HEIGHT - 1;
        let beside = (at.saturating_sub(2)..time.end + 2).map(|x| (x, row));
        let over = time.clone().map(|x| (x, row - 1));
        for (column, row) in beside.chain(over) {
            let (mut app, mut asked) = recording(platform);
            assert_eq!(drawn(&mut app, WIDTH, TIME), Some(at));
            let is_on_it = row == HEIGHT - 1
                && (time.start.saturating_sub(spare)..time.end + spare).contains(&column);
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
            let said = asked.try_recv().ok();
            let expected = is_on_it.then_some(RecordControl::Stop);
            assert_eq!(said, expected, "{platform:?}, {column} of {time:?}, {row}");
            assert!(app.recording().is_some(), "it waits for what is kept");
        }
    }
}

/// In a terminal of 80 columns or fewer the time is only read. Nor is there anything to click where
/// something else takes its place.
#[test]
fn a_narrow_terminal_has_no_click_on_the_time_of_a_recording() {
    let mut without = 0;
    for toast in [None, Some("a word about something that has just been done")] {
        for width in 30..=160 {
            let (mut app, _asked) = recording(Platform::Terminal);
            if let Some(toast) = toast {
                app.show_toast(toast);
            }
            let time = drawn(&mut app, width, TIME);
            without += usize::from(time.is_none());
            let clicked = (0..HEIGHT).flat_map(|y| (0..width).map(move |x| (x, y)));
            let clicked =
                clicked.filter(|(x, y)| app.hits.at(*x, *y) == Some(HitId::StatusRecording));
            let clicked: Vec<_> = clicked.collect();
            let expected: Vec<_> = time
                .filter(|_| width > 80)
                .map(|at| (at..at + 6).map(|x| (x, HEIGHT - 1)).collect())
                .unwrap_or_default();
            assert_eq!(clicked, expected, "{width}, {toast:?}");
        }
    }
    assert!(without > 0, "it is always there");
}
