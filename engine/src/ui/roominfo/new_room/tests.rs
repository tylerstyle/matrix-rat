use super::footer;
use crate::app::App;
use crate::manage::{Click, NewPopup, Stage};
use crate::matrix::PreviewMembership;
use crate::modal::Modal;
use crate::ui::hit::HitId;
use crate::ui::roominfo::hit;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

/// The preview of a room counted its rows, and placed its buttons, for a popup two
/// columns wider than the one it is drawn in where the window is no wider than that.
#[test]
fn a_room_preview_shows_all_it_says_in_a_narrow_window() {
    use crate::matrix::{PreviewJoinRule, RoomPreview};
    let mut wrong = Vec::new();
    for screen in 30..=80u16 {
        // The popup is at most 66 columns wide, with four of them for its border.
        let inner = usize::from(66.min(screen - 2) - 4);
        // On two lines, the second with only this word: one line with two columns more.
        let text = |last: &str| format!("{} {last}", "y".repeat(inner + 1 - last.len()));
        let found = || RoomPreview {
            room_id: "!club:example.org".into(),
            canonical_alias: None,
            name: Some("Tea Club".into()),
            topic: None,
            avatar: None,
            joined_members: 4,
            join_rule: PreviewJoinRule::Public,
            encrypted: Some(true),
            world_readable: false,
            membership: PreviewMembership::None,
            via: Vec::new(),
            space: false,
        };
        let topic = RoomPreview {
            topic: Some(text("tea")),
            ..found()
        };
        for (name, preview, error, wanted) in [
            ("the topic", Some(topic), None, vec!["tea", "History"]),
            (
                "the message",
                Some(found()),
                Some(text("full")),
                vec!["full", "History"],
            ),
            (
                "the message without a preview",
                None,
                Some(text("full")),
                vec!["full"],
            ),
        ] {
            let mut app = App::demo();
            let mut popup = NewPopup::new(Stage::Preview);
            popup.preview = preview;
            popup.error = error;
            let labels: Vec<_> = popup
                .preview_buttons()
                .into_iter()
                .map(|button| button.label())
                .collect();
            app.modal = Some(Modal::New(Box::new(popup)));
            let mut terminal = Terminal::new(TestBackend::new(screen, 40)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let overlay = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let shown = |area: Rect| -> Vec<String> {
                (area.y..area.bottom())
                    .map(|y| {
                        (area.x..area.right())
                            .map(|x| buffer[(x, y)].symbol())
                            .collect()
                    })
                    .collect()
            };
            let lines = shown(overlay);
            for word in wanted {
                if !lines.iter().any(|line| line.contains(word)) {
                    wrong.push(format!("{name}, {screen} columns: no {word:?}"));
                }
            }
            for (index, label) in labels.into_iter().enumerate() {
                let drawn = app
                    .hits
                    .rect_of(hit(Click::PreviewBtn(index)))
                    .map(|rect| shown(rect).concat());
                if drawn.as_deref() != Some(label) {
                    wrong.push(format!("{name}, {screen} columns: {label:?} is {drawn:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn invite_footer_mentions_tab_with_results_and_specific_enter_verb() {
    let mut form = NewPopup::new(Stage::Invite);
    form.single = true;
    form.past = Some(crate::matrix::PastMessages::Shareable);
    form.user_results.push(crate::matrix::UserMatch {
        user_id: "@bob:example.org".to_owned(),
        display_name: Some("Bob".to_owned()),
        avatar: None,
    });
    assert_eq!(footer(&form), "↑↓ pick · Tab sharing · Enter · Esc close");

    form.past = Some(crate::matrix::PastMessages::NoCrossSigning);
    assert_eq!(footer(&form), "↑↓ pick · Enter · Esc close");

    form.user_results.clear();
    assert_eq!(footer(&form), "Enter invite · Esc close");

    form.user.set("@bob:example.org");
    form.join_request = Some("@bob:example.org".to_owned());
    assert_eq!(footer(&form), "Enter accept · Esc close");
}

/// It was cut in every window, on a phone before it said what can be done.
#[test]
fn a_room_without_a_preview_can_be_joined_all_the_same_and_a_phone_says_so() {
    let whole = "Preview unavailable; you can still try to join or ask to join.";
    let short = "No preview; try joining anyway";
    for (columns, words) in [(100, whole), (80, whole), (41, short), (36, short)] {
        let mut app = App::demo();
        app.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Preview))));
        let mut terminal = Terminal::new(TestBackend::new(columns, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let shown = format!("{}", terminal.backend());
        assert!(shown.contains(words), "{columns} columns: {shown}");
    }
}
