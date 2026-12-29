//! Every kind of question is among those that the tests of `again.rs` press, hold and answer in
//! windows of every size ([`everything_that_asks`]).

use std::collections::BTreeSet;

use super::everywhere::everything_that_asks;
use super::press_and_see;
use crate::app::question::About;
use crate::manage::Confirm;
use crate::ui;
use crate::ui::rows_in_view::none;

/// Names each kind, so that a new one does not compile until it has a line, and lists them.
macro_rules! kinds {
    ($($kind:pat => $name:literal,)*) => {
        const KINDS: &[&str] = &[$($name),*];

        fn kind(about: &About) -> &'static str {
            match about {
                $($kind => $name,)*
            }
        }
    };
}

kinds! {
    About::Entry(_) => "Entry",
    About::Logout => "Logout",
    About::LogoutAtLogin => "LogoutAtLogin",
    About::Address(_) => "Address",
    About::LastAdmin { .. } => "LastAdmin",
    About::Raise { .. } => "Raise",
    About::Keyword(_) => "Keyword",
    About::Message => "Message",
    About::Row(Confirm::Leave) => "Leave",
    About::Row(Confirm::Remove(_)) => "Remove",
    About::Row(Confirm::DeclineKnock(_)) => "DeclineKnock",
    About::Row(Confirm::Unban(_)) => "Unban",
    About::Row(Confirm::Ignore(_)) => "Ignore",
    About::Row(Confirm::Unignore(_)) => "Unignore",
    About::Row(Confirm::NewChat(_)) => "NewChat",
    About::Row(Confirm::RemoveFromSpace(_)) => "RemoveFromSpace",
    About::Row(Confirm::RemoveChild(_)) => "RemoveChild",
}

/// The kinds that no press on a row asks or answers by itself, with the test that has them.
const ELSEWHERE: &[(&str, &str)] = &[
    // The server says first that there is no chat yet.
    ("NewChat", "whether_to_start_a_chat_has_a_moment_to_be_read"),
    // Esc asks, and the answer closes the window: nothing is sent.
    (
        "Message",
        "a_second_tap_on_esc_drops_the_message_that_was_begun",
    ),
];

#[test]
fn every_kind_of_question_is_pressed_held_and_answered_here() {
    let mut asked: BTreeSet<&str> = BTreeSet::new();
    let mut wrong = Vec::new();
    for (what, mut screen, key) in everything_that_asks() {
        press_and_see(&mut screen, key);
        match screen.app.question() {
            Some(about) if ui::question_words(&screen.app).is_none() => wrong.push(format!(
                "{what}: name the words of `{}` in `question_words` in engine/src/ui/asked.rs, so \
                 that the tests see whether they fit into the window",
                kind(about)
            )),
            Some(about) => drop(asked.insert(kind(about))),
            None => wrong.push(format!(
                "{what}: nothing is asked any more once a frame was drawn. A question stays open \
                 where `About::stands_in` in engine/src/app/question.rs says so, and where what \
                 draws it calls `App::question_is_shown`"
            )),
        }
    }
    let tests = include_str!("chats.rs");
    for name in KINDS {
        let elsewhere = ELSEWHERE.iter().find(|(kind, _)| kind == name);
        if let Some((_, test)) = elsewhere {
            assert!(tests.contains(&format!("fn {test}()")), "no test {test}");
        }
        if !asked.contains(name) && elsewhere.is_none() {
            wrong.push(format!(
                "no test asks a question of the kind `{name}`: add the window where it is asked, \
                 with the key that asks, to `everything_that_asks` in \
                 engine/src/app/again/everywhere.rs"
            ));
        }
    }
    none(&wrong);
}
