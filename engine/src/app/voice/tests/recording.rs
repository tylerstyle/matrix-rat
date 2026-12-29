//! A recording from the first press to its end: by the key, by holding the microphone or by a
//! click, what Esc and Enter do meanwhile, what else is refused as long as it runs, and what is
//! said when it fails or ends by itself.

use std::time::Duration;

use super::{Bin, alt_m, began, done, key, mouse, offered, recording, screen, toast, told, update};
use crate::action::{Action, Pane};
use crate::app::voice::{HOLD, TakePhase};
use crate::app::{App, ComposeMode};
use crate::audio::TempAudio;
use crate::audio::record::{Failure, RecordControl, RecordEvent, RecordUpdate, Recording};
use crate::audio::recorder::NoRecorder;
use crate::input::{InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use crate::modal::Modal;
use crate::time::Instant;
use crate::ui::Mic;
use crate::ui::hit::HitId;

#[test]
fn the_microphone_is_drawn_and_clickable_only_where_recording_is_offered() {
    let symbols = &crate::ui::SYMBOLS;
    let mut app = App::demo();
    let text = screen(&mut app, 100);
    assert!(!text.contains(symbols.mic), "{text}");
    assert!(text.contains(symbols.clip), "{text}");
    assert!(app.hits.rect_of(HitId::Do(Action::RecordVoice)).is_none());

    let mut app = offered();
    let text = screen(&mut app, 100);
    let row = text
        .lines()
        .find(|line| line.contains(symbols.mic))
        .unwrap();
    // In the order microphone, paperclip, smiley.
    let at = |symbol: &str| row.find(symbol).unwrap();
    assert!(
        at(symbols.mic) < at(symbols.clip) && at(symbols.clip) < at(symbols.smiley),
        "{row}"
    );
    let mic = app.hits.rect_of(HitId::Do(Action::RecordVoice)).unwrap();
    let clip = app.hits.rect_of(HitId::Do(Action::Attach)).unwrap();
    let smiley = app.hits.rect_of(HitId::Do(Action::OpenEmoji)).unwrap();
    assert_eq!((mic.width, clip.width, smiley.width), (2, 2, 2));
    assert_eq!((clip.x, smiley.x), (mic.x + 3, mic.x + 6));

    // While a recording runs the button is a stop sign, in the same place.
    app.perform(Action::RecordVoice);
    let text = screen(&mut app, 100);
    assert!(
        !text.contains(symbols.mic) && text.contains(symbols.stop),
        "{text}"
    );
    assert_eq!(app.hits.rect_of(HitId::Do(Action::RecordVoice)), Some(mic));
    // And it stays, should the recorder be gone meanwhile: it is what stops it.
    app.audio.recorder = Err(NoRecorder::Missing);
    assert_eq!(app.mic_button(), Mic::Recording);
    app.cancel_recording();
    assert_eq!(app.mic_button(), Mic::Hidden);
}

#[test]
fn the_key_starts_a_recording_in_every_pane() {
    for pane in [Pane::Sidebar, Pane::Timeline, Pane::Composer] {
        let mut app = offered();
        app.set_focus(pane);
        app.on_event(alt_m());
        assert_eq!(app.mic_button(), Mic::Recording, "{pane:?}");
        assert!(began(&mut app), "{pane:?}");
        assert_eq!(app.mic_button(), Mic::Idle, "{pane:?}");
    }
}

#[test]
fn the_key_starts_a_recording_and_the_same_key_ends_it_into_a_waiting_note() {
    let dir = Bin::new("key", &[]);
    let mut app = offered();
    app.on_event(alt_m());
    assert!(screen(&mut app, 100).contains("● starting…"));
    let mut request = recording(&mut app);
    update(
        &mut app,
        RecordEvent::Level {
            elapsed: Duration::from_secs(7),
            level: 1024,
        },
    );
    let stops = format!("{} stops", app.record_key().unwrap());
    let text = screen(&mut app, 100);
    let row = format!("● 0:07 █ · {stops} · Esc discards");
    assert!(text.contains(&row), "{text}");
    // The status line says it too, whatever covers the composer.
    assert_eq!(text.matches("● 0:07").count(), 2, "{text}");
    assert_eq!(told(&mut request), None);

    app.on_event(alt_m());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    assert!(screen(&mut app, 100).contains("● 0:07 saving…"));
    // It is ending: the key has nothing more to say, and the stop sign stays.
    app.on_event(alt_m());
    assert_eq!(told(&mut request), None);
    assert_eq!(app.mic_button(), Mic::Recording);

    let path = done(&mut app, &dir, 12);
    assert_eq!(app.mic_button(), Mic::Idle);
    assert_eq!(app.focus, Pane::Composer);
    let text = screen(&mut app, 100);
    assert!(text.contains("🎤 Voice message · 0:12 · "), "{text}");
    assert!(!text.contains("● 0:07"), "{text}");
    assert_eq!(app.attachments().len(), 1);
    assert!(path.exists());
    // Nothing went anywhere by itself: Enter sends it (here, in the demo, as a
    // row of its own), and its file goes.
    let before = app.messages().len();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.messages().len(), before + 1);
    let sent = &app.messages().last().unwrap().body;
    assert_eq!(sent, "🎤 Voice message · 0:12");
    assert!(app.attachments().is_empty());
    assert!(!path.exists());
}

#[test]
fn holding_the_microphone_records_until_it_is_let_go_and_a_click_latches() {
    let mut app = offered();
    let _ = screen(&mut app, 100);
    let mic = app.hits.rect_of(HitId::Do(Action::RecordVoice)).unwrap();
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);

    // Let go at once: that was a click, and the recording runs on.
    app.on_event(mouse(down, mic.x, mic.y));
    let mut request = recording(&mut app);
    assert!(screen(&mut app, 100).contains("let go to stop"));
    app.on_event(mouse(up, mic.x, mic.y));
    assert_eq!(told(&mut request), None);
    assert!(screen(&mut app, 100).contains(" stops · Esc discards"));
    // The next click, on what is the stop sign now, ends it; its letting go
    // says nothing more.
    app.on_event(mouse(down, mic.x, mic.y));
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    app.on_event(mouse(up, mic.x, mic.y));
    assert_eq!(told(&mut request), None);
    update(&mut app, RecordEvent::Failed(Failure::TooShort));
    assert!(toast(&app).starts_with("Too short to keep"));
    assert_eq!(app.mic_button(), Mic::Idle);

    // Held for real: letting go ends it, wherever the pointer is by then.
    app.on_event(mouse(down, mic.x, mic.y));
    let mut request = recording(&mut app);
    app.audio.take.as_mut().unwrap().held = Some(Instant::now() - HOLD);
    app.on_event(mouse(up, 0, 0));
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    // And the key ends a held one as well.
    app.cancel_recording();
    app.on_event(mouse(down, mic.x, mic.y));
    let mut request = recording(&mut app);
    app.on_event(alt_m());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
}

#[test]
fn esc_discards_a_recording_wherever_the_keys_go_and_a_late_file_goes_with_it() {
    let dir = Bin::new("esc", &[]);
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.set_focus(Pane::Timeline);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(told(&mut request), Some(RecordControl::Cancel));
    assert_eq!(app.mic_button(), Mic::Idle);
    assert_eq!(toast(&app), "The recording was discarded");
    // That was all Esc did.
    assert_eq!(app.focus, Pane::Timeline);
    // The task had finished meanwhile: what it brings is not kept.
    let path = done(&mut app, &dir, 5);
    assert!(!path.exists());
    assert!(app.attachments().is_empty());
    // With nothing recording, Esc is what it always was.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);

    // One that was not even started yet never is.
    app.perform(Action::RecordVoice);
    app.on_event(key(KeyCode::Esc));
    assert!(app.take_record_start().is_none());
}

#[test]
fn enter_sends_nothing_from_under_a_recording() {
    let mut app = offered();
    app.set_focus(Pane::Composer);
    for c in "hello".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let before = app.messages().len();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.messages().len(), before);
    assert_eq!(app.composer.text(), "hello");
    assert!(toast(&app).starts_with("The recording still runs"));
    assert_eq!(app.mic_button(), Mic::Recording);

    // While a recording runs (even with draft text or empty composer), Submit / the
    // phone Send block stays dimmed and inert so it only lights up when a tap sends.
    assert!(!app.text_focus().unwrap().submit_enabled());
    app.composer.take();
    assert!(!app.text_focus().unwrap().submit_enabled());
    app.toast = None;
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::Submit));
    assert_eq!(app.messages().len(), before);
    assert!(app.toast.is_none());
}

#[test]
fn a_failure_is_said_and_a_note_taken_off_again_loses_its_file() {
    let dir = Bin::new("fail", &[]);
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let _request = app.take_record_start().unwrap();
    update(&mut app, RecordEvent::Failed(Failure::NoSound));
    assert_eq!(toast(&app), "No sound arrived from the microphone");
    assert_eq!(app.mic_button(), Mic::Idle);
    // An answer about another recording than the one that runs is dropped.
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    app.on_recording(RecordUpdate {
        id: app.audio.next_id - 1,
        event: RecordEvent::Failed(Failure::Encoder),
    });
    assert_eq!(app.mic_button(), Mic::Recording);

    let path = done(&mut app, &dir, 3);
    assert!(path.exists());
    // Backspace in the empty message takes the note off, as it does a file.
    app.on_event(key(KeyCode::Backspace));
    assert!(app.attachments().is_empty());
    assert!(!path.exists());
}

#[test]
fn a_silent_recording_and_one_stopped_by_its_length_are_kept_and_said() {
    let dir = Bin::new("said", &[]);
    for (silent, full, said) in [
        (true, false, "Only silence was recorded"),
        (false, true, "The longest voice message was reached"),
    ] {
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let file = TempAudio::voice(&dir.0, b"OggS").unwrap();
        update(
            &mut app,
            RecordEvent::Done(Recording::from_file(
                file,
                Duration::from_secs(300),
                Vec::new(),
                4,
                silent,
                full,
            )),
        );
        assert!(toast(&app).starts_with(said), "{}", toast(&app));
        assert_eq!(app.attachments().len(), 1);
    }
}

#[test]
fn with_a_popup_open_the_key_does_nothing() {
    let mut app = offered();
    app.perform(Action::OpenSettings);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    app.on_event(alt_m());
    app.perform(Action::RecordVoice);
    assert_eq!(toast(&app), "");
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
}

#[test]
fn the_palette_entry_runs_the_action_and_is_refused_where_nothing_records() {
    let find = |app: &App| -> (usize, bool) {
        let Some(Modal::Palette(palette)) = &app.modal else {
            panic!("the palette is not open");
        };
        (0..)
            .map_while(|index| palette.entry_at(index).map(|entry| (index, entry)))
            .find(|(_, entry)| entry.target == crate::palette::Target::Action(Action::RecordVoice))
            .map(|(index, entry)| (index, entry.enabled))
            .expect("the entry is listed")
    };
    let mut app = offered();
    app.perform(Action::OpenPalette);
    let (index, enabled) = find(&app);
    assert!(enabled);
    app.run_palette_at(index);
    assert!(app.modal.is_none());
    assert!(began(&mut app));

    // Greyed where the machine cannot record: choosing it does nothing.
    let mut app = App::demo();
    app.perform(Action::OpenPalette);
    let (index, enabled) = find(&app);
    assert!(!enabled);
    app.run_palette_at(index);
    assert_eq!(toast(&app), "");
}

#[test]
fn editor_stops_a_running_recording_and_clears_an_unspawned_start() {
    let dir = Bin::new("editor", &[]);
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.request_editor_with(Ok(vec!["fake-editor".to_owned()]));
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    assert!(app.take_editor_request().is_some());
    let path = done(&mut app, &dir, 5);
    assert!(path.exists());
    assert_eq!(app.attachments().len(), 1);

    // If `stop_recording` (via `$EDITOR`, `Suspend`, room change, etc.) arrives
    // before the event loop takes `record_start`, nothing is ever spawned.
    let mut app = offered();
    app.perform(Action::RecordVoice);
    app.request_editor_with(Ok(vec!["fake-editor".to_owned()]));
    assert!(app.take_record_start().is_none());
    assert_eq!(app.mic_button(), Mic::Idle);
    assert!(app.recording().is_none());

    let mut app = offered();
    app.perform(Action::RecordVoice);
    app.perform(Action::Suspend);
    assert!(app.suspend_requested);
    assert!(app.take_record_start().is_none());
    assert_eq!(app.mic_button(), Mic::Idle);
}

#[test]
fn suspending_from_the_picture_viewer_stops_a_recording() {
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.on_viewer_key(KeyCode::Char('z'), KeyModifiers::CONTROL);
    assert!(app.suspend_requested);
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
}

#[test]
fn esc_lets_popups_go_first_and_never_discards_a_saving_or_other_room_recording() {
    let dir = Bin::new("esc-popups", &[]);
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    update(
        &mut app,
        RecordEvent::Level {
            elapsed: Duration::from_secs(7),
            level: 512,
        },
    );

    // Emoji popup: Esc closes it, recording keeps running and status keeps ● 0:07.
    app.perform(Action::OpenEmoji);
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    assert!(screen(&mut app, 100).contains("● 0:07"));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(told(&mut request), None);
    assert_eq!(app.mic_button(), Mic::Recording);

    // Settings popup with an edited field: first Esc leaves field edit, second
    // closes settings, recording still runs.
    app.perform(Action::OpenSettings);
    if let Some(Modal::Settings(menu)) = &mut app.modal {
        menu.editing = Some(crate::lineedit::LineEdit::from("auto"));
    }
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.editing.is_none()
    ));
    assert_eq!(told(&mut request), None);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(told(&mut request), None);

    // Help overlay: Esc closes help, recording still runs.
    app.perform(Action::ToggleHelp);
    assert!(app.help_open);
    app.on_event(key(KeyCode::Esc));
    assert!(!app.help_open);
    assert_eq!(told(&mut request), None);

    // Image viewer: Esc closes viewer, recording still runs.
    app.images.open_viewer(&crate::model::ImageInfo {
        key: crate::model::DEMO_IMAGE.to_owned(),
        source: crate::model::ImageSource::Demo,
        name: "photo.png".to_owned(),
        caption: None,
        dimensions: Some((10, 10)),
        size: Some(10),
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    assert!(app.images.viewer_open());
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    assert_eq!(told(&mut request), None);

    // Saving in the open chat: Esc does NOT discard it (it does its normal job
    // instead, here returning focus from Timeline to Composer).
    app.set_focus(Pane::Timeline);
    app.on_event(alt_m());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(told(&mut request), None);
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.mic_button(), Mic::Recording);
    let path = done(&mut app, &dir, 7);
    assert!(path.exists());
    assert_eq!(app.attachments().len(), 1);

    // Saving in another room after switching rooms: Esc in the new room does NOT
    // discard the old room's recording.
    let origin = app.attach_scope().unwrap();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.open_room(1);
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(told(&mut request), None);
    let other_path = done(&mut app, &dir, 4);
    assert!(other_path.exists());
    assert_eq!(app.attach.files(Some(&origin)).len(), 2);
}

#[test]
fn enter_refuses_starting_and_saving_recordings_with_accurate_toasts() {
    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let mut request = app.take_record_start().unwrap();
    let before = app.messages().len();

    // Starting: refuses and names the key that stops it.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.messages().len(), before);
    assert!(toast(&app).starts_with("The recording still runs"));
    assert!(toast(&app).contains(app.record_key().unwrap()));

    // Saving: refuses with a wait message, NOT telling the user to press Alt-M.
    update(&mut app, RecordEvent::Started);
    app.on_event(alt_m());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.messages().len(), before);
    assert_eq!(
        toast(&app),
        "Still saving the recording: wait a moment, then send it"
    );
}

#[test]
fn edit_and_edit_last_are_refused_while_recording() {
    let mut app = offered();
    let own_idx = app
        .messages()
        .iter()
        .rposition(|m| m.editable())
        .expect("demo room has an editable own message");
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);

    app.timeline.selected = Some(own_idx);
    app.perform(Action::Edit);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(toast(&app).contains(app.record_key().unwrap()));

    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(toast(&app).contains(app.record_key().unwrap()));

    // While Saving: distinct wait toast.
    app.on_event(alt_m());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(
        toast(&app),
        "Still saving the recording: wait a moment before editing"
    );
}

#[test]
fn clicking_elsewhere_clears_a_stale_mouse_hold_on_the_microphone() {
    let mut app = offered();
    let _ = screen(&mut app, 100);
    let mic = app.hits.rect_of(HitId::Do(Action::RecordVoice)).unwrap();
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);

    app.on_event(mouse(down, mic.x, mic.y));
    let mut request = recording(&mut app);
    app.audio.take.as_mut().unwrap().held = Some(Instant::now() - HOLD);
    assert!(screen(&mut app, 100).contains("let go to stop"));

    // Left-clicking elsewhere drops the stale hold; its release must not stop it.
    app.on_event(mouse(down, 0, 0));
    assert!(app.audio.take.as_ref().unwrap().held.is_none());
    assert!(!screen(&mut app, 100).contains("let go to stop"));
    app.on_event(mouse(up, 0, 0));
    assert_eq!(told(&mut request), None);
}

#[test]
fn palette_menu_and_status_hint_offer_stop_recording_while_one_runs() {
    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    // Even if the recorder disappears mid-recording, stopping stays offered.
    app.audio.recorder = Err(NoRecorder::Missing);

    // Status line hint says "stop recording" (wide enough for the 5th composer hint).
    let text = screen(&mut app, 180);
    assert!(text.contains("stop recording"), "{text}");

    // Palette entry says "Stop recording" and is enabled.
    let ctx = app.palette_context();
    assert!(ctx.recording);
    let palette = crate::palette::Palette::open(ctx);
    let entry = palette
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::RecordVoice))
        .unwrap();
    assert!(entry.enabled);
    assert_eq!(entry.title, "Stop recording");

    // Composer context menu says "Stop recording".
    app.open_menu_by_key();
    let Some(Modal::Menu(menu)) = &app.modal else {
        panic!("composer menu did not open");
    };
    assert!(menu.items.iter().any(|item| item.label == "Stop recording"));
}

#[test]
fn composer_submit_is_disabled_while_recording_starts_runs_or_saves() {
    let dir = Bin::new("voice-submit-disabled", &[]);
    let mut app = offered();
    app.set_key_bar(true);
    // Empty composer: disabled.
    assert!(!app.composer_submit_enabled());
    // With draft text: enabled before recording starts.
    app.composer.set_text("hello");
    assert!(app.composer_submit_enabled());

    // Starting phase: disabled (Enter / Send block would refuse to send).
    app.perform(Action::RecordVoice);
    assert!(
        matches!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Starting)
        ),
        "expected Starting phase"
    );
    assert!(!app.composer_submit_enabled());
    assert!(!app.composer_send_available());

    // Running phase: disabled (with and without draft text).
    let _req = recording(&mut app);
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Running)
    );
    assert!(!app.composer_submit_enabled());
    app.composer.set_text("");
    assert!(!app.composer_submit_enabled());

    // Saving phase: still disabled until encoding finishes.
    app.perform(Action::RecordVoice);
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Saving)
    );
    assert!(!app.composer_submit_enabled());

    // Once the recording finishes and attaches as a file, Send lights up again.
    let _path = done(&mut app, &dir, 3);
    assert!(app.recording_here().is_none());
    assert!(app.composer_submit_enabled());
    assert!(app.composer_send_available());
}
