//! What the tests of the saved messages share: a moment for a clock that stands still ([`friday`],
//! for those of `app/saved` as well), a saved message, an account, and a time zone whose clocks
//! jump.
//!
//! The tests here are those of the file: where a reminder stands, and that nothing private is in
//! `Debug`.

use jiff::{ZonedDateTime, civil};

use super::*;
use crate::time::Zone;

/// 2026-11-20 (a Friday) at 14:30, two hours east of Greenwich.
pub fn friday() -> ZonedDateTime {
    civil::date(2026, 11, 20)
        .at(14, 30, 0, 0)
        .to_zoned_datetime(jiff::tz::TimeZone::fixed(jiff::tz::Offset::constant(2)))
        .unwrap()
}

pub(super) fn at(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> civil::DateTime {
    civil::date(y, mo, d).at(h, mi, 0, 0)
}

pub(super) fn item(event: &str, saved_at: i64) -> SavedItem {
    SavedItem {
        room_id: "!room:example.org".into(),
        event_id: event.into(),
        thread: None,
        saved_at,
        remind_at: None,
        done: false,
    }
}

pub(super) const ME: &str = "@me:example.org";

/// A zone whose clocks jump: one hour east of Greenwich, two in summer. On
/// 2026-03-29 the wall clock goes from 02:00 to 03:00 (01:00 UTC), on 2026-10-25
/// from 03:00 back to 02:00 (01:00 UTC); in other years on the last Sundays of
/// March and October too (the rule of central Europe).
pub(super) fn jumpy_zone() -> Zone {
    Zone::Given(jiff::tz::TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap())
}

#[test]
fn a_reminder_waits_is_due_and_is_done() {
    let mut saved = item("$a", 100);
    assert_eq!(saved.reminder(1000), Reminder::None);
    saved.remind_at = Some(2000);
    assert_eq!(saved.reminder(1999), Reminder::Waiting(2000));
    assert_eq!(saved.reminder(2000), Reminder::Due(2000));
    saved.done = true;
    assert_eq!(saved.reminder(5000), Reminder::Done(2000));
}

#[test]
fn debug_output_names_no_room_no_message_and_no_text() {
    let mut store = SavedStore::default();
    let mut saved = item("$secret-event", 1);
    saved.room_id = "!secret-room:example.org".into();
    saved.thread = Some("$secret-root".into());
    store.add(saved.clone()).unwrap();
    let mut popup = SavedPopup::form(RemindForm::new(
        "!secret-room:example.org".into(),
        "$secret-event".into(),
        false,
    ));
    if let Stage::Remind(form) = &mut popup.stage {
        form.input.set("secret typing");
    }
    popup
        .asked
        .insert(("!secret-room:example.org".into(), "$secret-event".into()));
    let details = SavedDetails {
        room_id: "!secret-room:example.org".into(),
        event_id: "$secret-event".into(),
        sender: "Alice Secret".into(),
        sender_id: Some("@secret:example.org".into()),
        snippet: "a secret text".into(),
        text: SavedText::Text,
    };
    popup.put_details(details.clone());
    let state = SavedState {
        store,
        stored: true,
        waiting: vec![Waiting {
            request: 1,
            items: vec![saved.clone()],
            since: crate::time::Instant::now(),
        }],
        notices: vec![crate::notify::DueReminder {
            notice: crate::matrix::Notice {
                room_id: "!secret-room:example.org".into(),
                room: "Secret room".into(),
                sender: "Alice Secret".into(),
                body: "a secret text".into(),
                highlight: false,
                thread: None,
            },
            event: Some(("$secret-event".into(), Some("$secret-root".into()))),
            count: 1,
        }],
        confirm: Some((
            ("!secret-room:example.org".into(), "$secret-event".into()),
            crate::time::Instant::now(),
        )),
        ..SavedState::default()
    };
    let shown = format!("{saved:?} {popup:?} {details:?} {state:?}");
    assert!(!shown.to_lowercase().contains("secret"), "{shown}");
    assert!(!shown.contains("example.org"), "{shown}");
}
