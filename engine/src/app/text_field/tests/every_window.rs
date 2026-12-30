//! Every text field that a window of the inventory has is among the `cases`, which are what the
//! tests of this module type, paste and click into.

use super::cases::cases;
use super::*;
use crate::app::inventory::{extra_sweep_fixtures, fixtures};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::ui::rows_in_view::none;

/// Tab goes through the fields of a window; none has more rows and buttons than this.
const TABS: usize = 16;

/// The field that has the keys: the name of its target, and its label.
fn field(app: &App) -> Option<(&'static str, &'static str)> {
    let target = match app.text_target()? {
        Target::Composer { .. } => "Composer",
        Target::Line(LineTarget::RoomFilter) => "RoomFilter",
        Target::Line(LineTarget::Input(target)) => name(target),
    };
    Some((target, app.text_focus()?.label()))
}

#[test]
fn every_text_field_of_every_window_has_a_case() {
    let mut known = BTreeSet::new();
    for case in cases() {
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        known.extend(field(&app));
    }
    let mut wrong = Vec::new();
    let mut found = BTreeSet::new();
    for window in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        let (mut app, _commands) = demo();
        (window.setup)(&mut app);
        for _ in 0..TABS {
            // (Tab may have closed it.)
            if app.modal.is_none() {
                break;
            }
            if let Some(field) = field(&app)
                && found.insert(field)
                && !known.contains(&field)
            {
                wrong.push(format!(
                    "the text field \"{}\" (`InputTarget::{}`) of the window `{}` is in no test: \
                     nothing is typed, pasted or clicked into it. Add a `Case` for it to `cases` \
                     in engine/src/app/text_field/tests/cases.rs",
                    field.1, field.0, window.name
                ));
            }
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Tab,
                KeyModifiers::NONE,
            )));
        }
    }
    none(&wrong);
    assert!(found.len() >= 25, "{}", found.len());
}
