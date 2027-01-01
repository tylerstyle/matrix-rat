use super::*;
use crate::action::{Action, Pane};
use crate::app::attach::Scope;
use crate::app::drafts::late::{ME, listed};
use crate::app::drafts::offline::OfflineDraft;
use crate::app::drafts::tests::type_text;
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::platform::Platform;

fn page() -> App {
    let (handle, _) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &crate::config::Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.set_platform(Platform::Browser);
    app
}

/// A page with room `!open` open, whose store has confirmed none of `drafts`: what it leaves.
fn left_with(drafts: &[(&str, usize)]) -> Vec<Vec<(String, usize)>> {
    let mut app = page();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!open")]));
    let waits = drafts.iter().map(|(room, bytes)| {
        let draft = OfflineDraft {
            text: "x".repeat(*bytes),
            below_stored: false,
        };
        let scope: Scope = ((*room).to_owned(), None);
        (scope, draft)
    });
    app.offline_drafts.file_waits = waits.collect();
    let left = app.drafts_of_a_page_that_goes().expect("it is logged in");
    let each = left.iter().map(|text| {
        assert!(text.len() <= MAX_BYTES, "{}", text.len());
        let Content::Whole(file) = content_of(text.as_bytes()) else {
            panic!("the next page cannot read it");
        };
        assert_eq!(file.owner, ME);
        let drafts = file.drafts.into_iter();
        drafts.map(|it| (it.room_id, it.text.len())).collect()
    });
    each.collect()
}

/// The browser gives the app little room, and may refuse even that: what the user was writing just
/// now goes before all others, of which as many as possible are kept, and is there a second time
/// alone.
#[test]
fn a_page_leaves_the_draft_of_the_open_conversation_before_all_others() {
    let long = MAX_BYTES - 1000;
    let left = left_with(&[("!a", 1), ("!b", 600), ("!open", long), ("!z", 500)]);
    let open = || ("!open".to_owned(), long);
    let kept = vec![("!a".to_owned(), 1), open(), ("!z".to_owned(), 500)];
    assert_eq!(left, [kept, vec![open()]]);

    // One that cannot be kept at all does not keep the others back.
    let left = left_with(&[("!a", 1), ("!open", MAX_BYTES)]);
    assert_eq!(left, [vec![("!a".to_owned(), 1)]]);

    let many: Vec<String> = (0..MAX_DRAFTS).map(|n| format!("!{n:04}")).collect();
    let mut many: Vec<(&str, usize)> = many.iter().map(|room| (room.as_str(), 1)).collect();
    many.push(("!open", 50));
    let left = left_with(&many);
    assert_eq!(left[0].len(), MAX_DRAFTS);
    assert!(left[0].contains(&("!open".to_owned(), 50)));
    // Nor does one that cannot be kept take the place of another.
    many.pop();
    many.push(("!open", MAX_BYTES));
    assert_eq!(left_with(&many)[0].len(), MAX_DRAFTS);

    assert!(left_with(&[]).is_empty());
    // Where there is no other one it is not said twice.
    assert_eq!(left_with(&[("!open", 5)]), [[("!open".to_owned(), 5)]]);
}

/// The browser may end a page in the middle of other work, before what was typed last has been
/// handed to the store: it is left all the same.
#[test]
fn a_page_leaves_what_was_typed_last_even_if_nobody_has_saved_it() {
    let mut app = page();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!open")]));
    app.perform(Action::OpenRoom(0));
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "typed just now");
    let left = app.drafts_of_a_page_that_goes().expect("it is logged in");
    assert_eq!(left.len(), 1);
    assert!(left[0].contains("typed just now"));
}

/// What is in the browser's storage may be anything.
#[test]
fn what_cannot_be_read_of_a_page_before_is_refused() {
    let whole = |version: u32, text: &str| {
        format!(
            r#"{{"version":{version},"owner":"@alice:x","drafts":[{{"room_id":"!a:x","thread":null,"text":"{text}"}}]}}"#
        )
    };
    assert!(page().keep_what_a_page_left(&whole(1, "abc")));
    let too_long = whole(1, &"x".repeat(MAX_BYTES));
    let nobodys = r#"{"version":1,"owner":"","drafts":[]}"#;
    for bad in ["", "{", "null", nobodys, &whole(2, "abc"), &too_long] {
        let mut app = page();
        assert!(!app.keep_what_a_page_left(bad), "{}", bad.len());
        assert!(app.offline_drafts.unmerged_file.is_none());
    }

    // (The first is of no room, and takes the place of none.)
    let drafts = (0..=MAX_DRAFTS + 1).map(|n| PendingDraft {
        room_id: if n == 0 {
            String::new()
        } else {
            format!("!{n}")
        },
        thread: None,
        text: "abc".to_owned(),
        below_stored: false,
    });
    let mut file = PendingDraftsFile::new(ME.to_owned(), Default::default());
    file.drafts = drafts.collect();
    let mut app = page();
    assert!(app.keep_what_a_page_left(&serde_json::to_string(&file).unwrap()));
    let kept = app.offline_drafts.unmerged_file.expect("it was read");
    assert_eq!(kept.1.len(), MAX_DRAFTS);
    assert!(kept.1.iter().all(|draft| !draft.room_id.is_empty()));
}

/// A page on which nobody is logged in leaves what it found as it is: also the demo.
#[test]
fn a_page_without_a_login_leaves_nothing_of_its_own() {
    assert!(page().drafts_of_a_page_that_goes().is_none());
    let mut demo = App::demo();
    demo.set_platform(Platform::Browser);
    assert!(demo.drafts_of_a_page_that_goes().is_none());
    assert!(demo.take_what_still_waits().is_none());
}
