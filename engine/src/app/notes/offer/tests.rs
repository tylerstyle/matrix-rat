//! What is offered for which message, what a translation is made from, and when a note is out of
//! date.

use super::*;
use crate::action::Action;
use crate::app::notes::tests::{
    app_with, asked, bare_app, fetched, key, screen, select, text, toast, voice, wrote,
};
use crate::input::KeyCode;
use crate::textcmd::tests::Dir;

#[test]
fn what_is_translated_is_the_text_the_caption_or_the_transcript() {
    let dir = Dir::new("notes-what");
    let mut captioned = voice("v2");
    captioned.body.push_str("\nhör mal");
    let redacted = Message {
        kind: MsgKind::Redacted,
        ..text("r", "Message deleted")
    };
    let undecryptable = Message {
        kind: MsgKind::Undecryptable,
        ..text("u", "Unable to decrypt")
    };
    let unsent = Message {
        state: SendState::Sending,
        ..text("s", "not yet")
    };
    let (mut app, _commands) = app_with(
        vec![
            voice("v1"),
            captioned,
            redacted,
            undecryptable,
            unsent,
            text("e", "neuer Text"),
        ],
        &dir,
        true,
    );
    let offer = |app: &App, index: usize| {
        app.note_offer(&app.rooms[0].messages[index], NoteKind::Translation)
    };
    // A voice message without a caption: only once it has a transcript.
    assert_eq!(offer(&app, 0), NoteOffer::NotThis);
    assert_eq!(offer(&app, 1), NoteOffer::Run);
    assert_eq!(offer(&app, 2), NoteOffer::NotThis);
    assert_eq!(offer(&app, 3), NoteOffer::NotThis);
    assert_eq!(offer(&app, 4), NoteOffer::NotThis);
    assert_eq!(offer(&app, 5), NoteOffer::Run);
    select(&mut app, 2);
    app.perform(Action::Translate);
    assert_eq!(toast(&app), "This message has no text to translate");
    assert!(app.take_note_starts().is_empty());

    // The caption, without the file's line.
    select(&mut app, 1);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    assert_eq!(
        request.steps[0].command.stdin.as_deref(),
        Some("hör mal".as_bytes())
    );

    // The transcript of the first, once it is there.
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    fetched(&mut app, 2, &dir);
    wrote(&mut app, 2, "gesprochene Worte");
    assert_eq!(offer(&app, 0), NoteOffer::Run);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    assert_eq!(
        request.steps[0].command.stdin.as_deref(),
        Some("gesprochene Worte".as_bytes())
    );
}

#[test]
fn nothing_is_offered_until_it_is_set_up() {
    let (mut app, mut commands) = bare_app(vec![voice("v1"), text("t", "hallo")]);
    select(&mut app, 0);
    assert!(matches!(
        app.note_caps().transcribe,
        NoteOffer::Unavailable(why) if why.contains("whisper-cli")
    ));
    select(&mut app, 1);
    assert!(matches!(
        app.note_caps().translate,
        NoteOffer::Unavailable(why) if why.contains("translate_command")
    ));
    // No hint, no button, no entry in the message's menu.
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("transcribe") && !shown.contains("translate"),
        "{shown}"
    );
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("Translate") && !shown.contains("Transcribe"),
        "{shown}"
    );
    app.modal = None;
    // The key says why, and nothing runs.
    app.on_event(key(KeyCode::Char('L')));
    assert!(toast(&app).starts_with("Translating is not set up: "));
    select(&mut app, 0);
    app.on_event(key(KeyCode::Char('W')));
    assert!(toast(&app).starts_with("Transcribing is not set up: "));
    assert!(app.take_note_starts().is_empty());
    assert!(asked(&mut commands).is_empty());
    assert!(app.notes().is_empty());
    // The palette has both, greyed, with the reason.
    let context = app.palette_context();
    assert!(!context.notes.transcribe.possible());
    assert!(!context.notes.translate.possible());
    app.toast = None;
    app.perform(Action::OpenPalette);
    for letter in "Translate message".chars() {
        app.on_event(key(KeyCode::Char(letter)));
    }
    let shown = screen(&mut app, 120, 30);
    assert!(
        shown.contains("Translate message (set translate_command"),
        "{shown}"
    );
    // So are the two that make one again, also where a finished one is there from before.
    let set_up = |app: &App| {
        let notes = app.note_caps();
        [notes.transcribe_again, notes.translate_again]
            .map(|offer| !matches!(offer, NoteOffer::Unavailable(_)))
    };
    assert_eq!(set_up(&app), [false, false]);
    for (at, event, kind) in [
        (0, "$v1", NoteKind::Transcript),
        (1, "$t", NoteKind::Translation),
    ] {
        let message = app.messages()[at].clone();
        let source = app.note_source(&message, kind).unwrap_or(0);
        let done = NoteState::Done("Guten Tag".into());
        app.notes.notes.set_from(event, kind, done, source);
        app.timeline.selected = Some(at);
        assert_eq!(app.note_offer(&message, kind), NoteOffer::Hide);
        assert_eq!(set_up(&app), [false, false]);
    }
}

#[test]
fn the_menu_of_a_message_offers_both() {
    let dir = Dir::new("notes-menu");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, _commands) = app_with(vec![captioned], &dir, true);
    select(&mut app, 0);
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 40);
    assert!(
        shown.contains("Transcribe") && shown.contains("Translate"),
        "{shown}"
    );
    app.modal = None;
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "listen");
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 40);
    assert!(shown.contains("Hide translation"), "{shown}");
}

#[test]
fn a_note_of_an_edited_message_or_another_language_is_stale_and_made_anew() {
    let dir = Dir::new("notes-stale");
    let (mut app, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    select(&mut app, 0);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "Good morning");
    assert_eq!(app.note_caps().translate, NoteOffer::Hide);
    assert!(app.note_caps().translate_again.possible());
    assert!(screen(&mut app, 100, 30).contains("Good morning"));

    // Edited: the translation is of a text that is no more. It is not shown, and
    // the key translates the new text instead of hiding the old translation.
    app.rooms[0].messages[0].body = "Guten Abend".into();
    app.rooms[0].messages[0].edited = true;
    app.timeline_rev += 1;
    assert_eq!(app.note_caps().translate, NoteOffer::Run);
    assert!(!app.note_caps().translate_again.possible());
    assert!(!screen(&mut app, 100, 30).contains("Good morning"));
    app.on_event(key(KeyCode::Char('L')));
    let request = app.take_note_starts().remove(0);
    assert_eq!(
        request.steps[0].command.stdin.as_deref(),
        Some("Guten Abend".as_bytes())
    );
    wrote(&mut app, request.id, "Good evening");
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("Good evening") && !shown.contains("Good morning"),
        "{shown}"
    );

    // Another language set: the same.
    app.set_translate_language("fr");
    assert_eq!(app.note_caps().translate, NoteOffer::Run);
    assert!(!screen(&mut app, 100, 30).contains("Good evening"));
    // Back to the language it is in: it is current again, nothing was run.
    app.set_translate_language("en");
    assert_eq!(app.note_caps().translate, NoteOffer::Hide);
    assert!(screen(&mut app, 100, 30).contains("Good evening"));
    assert!(app.take_note_starts().is_empty());
}
