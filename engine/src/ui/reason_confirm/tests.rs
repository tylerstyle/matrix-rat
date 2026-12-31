use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::modal::{Modal, ReasonConfirmPopup};
use crate::model::ItemRef;
use crate::ui::hit::HitId;
use crate::ui::pills::tests::rows_with;

#[test]
fn both_buttons_are_there_in_the_narrowest_window() {
    for width in 22..=80 {
        let mut app = App::demo();
        let room = "!room:example.org".to_owned();
        let popup = ReasonConfirmPopup::kick(room, "@bob:example.org".into(), "Bob".into());
        app.modal = Some(Modal::ReasonConfirm(popup));
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for yes in [true, false] {
            let at = app.hits.rect_of(HitId::ReasonConfirmBtn(yes));
            let screen = terminal.backend();
            assert!(
                at.is_some_and(|at| at.width > 5),
                "{width}, {yes}\n{screen}"
            );
        }
    }
}

/// On a phone with its keyboard open the question takes two lines, and there is room for one:
/// four rows, for it, for whom it is about, for the field and for both buttons.
#[test]
fn whom_it_is_about_is_in_sight_on_a_low_screen() {
    let (room, eve) = ("!room:example.org", "@eve:example.org");
    for width in 22..=60 {
        for (make, question, go) in [
            (
                ReasonConfirmPopup::kick as fn(String, String, String) -> _,
                "Remove this",
                "[Remove]",
            ),
            (ReasonConfirmPopup::ban, "Ban this user", "[Ban]"),
            (ReasonConfirmPopup::unban, "Let this user", "[Unban]"),
        ] {
            let mut app = App::demo();
            let popup = make(room.into(), eve.into(), "Eve Adams".into());
            app.modal = Some(Modal::ReasonConfirm(popup));
            // With 22 columns the line at the bottom of the terminal has two rows.
            let height = if width == 22 { 8 } else { 7 };
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let screen = terminal.backend().to_string();
            for wanted in [question, "Eve Adams", go] {
                assert!(screen.contains(wanted), "{width}: {wanted}\n{screen}");
            }
            let cancel = app.hits.rect_of(HitId::ReasonConfirmBtn(false));
            assert!(cancel.is_some_and(|at| at.width >= 6), "{width}\n{screen}");
        }
    }
}

/// In the longest words that have the room for it, at any height: a second row for one of them
/// takes the place of whom it is about.
#[test]
fn the_buttons_stand_beside_each_other() {
    let (room, eve) = ("!room:example.org", "@eve:example.org");
    let user = |make: fn(String, String, String) -> ReasonConfirmPopup| {
        make(room.into(), eve.into(), "Eve Adams".into())
    };
    let message = ReasonConfirmPopup::redact(
        room.into(),
        ItemRef::Event("$message".into()),
        "Eve Adams".into(),
        "Hello".into(),
        false,
    );
    let mut wrong = Vec::new();
    // Each with the columns it takes. The blanks around the words of the longest are theirs.
    for (popup, ways) in [
        (
            message,
            [
                (22, " [Delete]    [Cancel] "),
                (18, "[Delete]  [Cancel]"),
                (16, "[Delete]  [Back]"),
            ],
        ),
        (
            user(ReasonConfirmPopup::kick),
            [
                (22, " [Remove]    [Cancel] "),
                (18, "[Remove]  [Cancel]"),
                (16, "[Remove]  [Back]"),
            ],
        ),
        (
            user(ReasonConfirmPopup::ban),
            [
                (19, " [Ban]    [Cancel] "),
                (15, "[Ban]  [Cancel]"),
                (13, "[Ban]  [Back]"),
            ],
        ),
        (
            user(ReasonConfirmPopup::unban),
            [
                (21, " [Unban]    [Cancel] "),
                (17, "[Unban]  [Cancel]"),
                (15, "[Unban]  [Back]"),
            ],
        ),
    ] {
        let mut app = App::demo();
        app.modal = Some(Modal::ReasonConfirm(popup));
        for (width, height) in
            (22..=60).flat_map(|width| (8..=24).map(move |height| (width, height)))
        {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let buttons = [true, false].map(HitId::ReasonConfirmBtn);
            let rows = rows_with(terminal.backend().buffer(), &app.hits, &buttons);
            // The window and its frame take six columns.
            let fits = ways.iter().find(|(columns, _)| *columns <= width - 6);
            if fits.is_none_or(|(_, words)| rows != [*words]) {
                wrong.push(format!("{width}x{height}: {rows:?}"));
            }
        }
    }
    let some = wrong.iter().step_by(wrong.len().div_ceil(40).max(1));
    let some = some.collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{} screens: {some:#?}", wrong.len());
}
