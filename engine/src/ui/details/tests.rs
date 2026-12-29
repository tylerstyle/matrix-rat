use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::details::DetailsPopup;
use crate::modal::Modal;
use crate::ui::hit::HitId;

/// The facts on a screen of this size, after `down` lines of scrolling.
fn facts(width: u16, height: u16, down: isize) -> (Vec<String>, App) {
    let mut app = App::demo();
    let message = app.rooms[app.active].messages[0].clone();
    let mut popup = DetailsPopup::new(&message, true, true, 1);
    popup.lines.wheel(down);
    app.modal = Some(Modal::Details(Box::new(popup)));
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    (rows, app)
}

/// Every other window that scrolls says which lines are on the screen; here only the source
/// did, and nothing showed that the facts go on.
#[test]
fn the_title_of_the_facts_says_which_lines_are_shown() {
    let title = |height| {
        let (rows, _) = facts(40, height, 0);
        let title = rows.into_iter().find(|row| row.contains("Message details"));
        title.expect("the window is there")
    };
    assert!(title(10).contains("Message details · 1–"), "{}", title(10));
    assert!(!title(40).contains('·'), "{}", title(40));
}

/// They are the end of the text: in a low window they come into sight at its end, each with
/// its click.
#[test]
fn the_buttons_scroll_with_the_facts() {
    let buttons = [HitId::DetailsFlip, HitId::DetailsCopy];
    let (_, app) = facts(40, 10, 0);
    assert!(buttons.iter().all(|hit| app.hits.rect_of(*hit).is_none()));
    let (rows, app) = facts(40, 10, 1000);
    for (hit, words) in buttons
        .into_iter()
        .zip([" View source ", " Copy event ID "])
    {
        let at = app.hits.rect_of(hit).expect("a button");
        let row = rows[usize::from(at.y)].chars();
        let shown: String = row.skip(at.x.into()).take(at.width.into()).collect();
        assert_eq!(shown, words);
    }
}
