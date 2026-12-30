//! The voice message that is recorded and not sent yet: it waits beside the message box, can be
//! played there or taken off, and goes when the user sends it.

use std::time::Duration;

use super::{Bin, done, key, mouse, offered, recording, screen, toast, update};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::audio::record::RecordEvent;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use crate::matrix::VoiceMeta;
use crate::ui::hit::HitId;

#[test]
fn the_worker_is_handed_a_voice_message_with_its_length_and_waveform() {
    use crate::matrix::{MatrixCmd, MatrixHandle, OutgoingFile};
    use crate::model::{Room, RoomKind};
    let dir = Bin::new("worker", &[]);
    let mut app = offered();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms = vec![Room::new("!alpha", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let path = done(&mut app, &dir, 12);
    app.on_event(key(KeyCode::Enter));
    let mut sent = None;
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::SendFiles { files, .. } = command {
            sent = Some(files);
        }
    }
    let files: Vec<OutgoingFile> = sent.expect("the files to be sent");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].source.path(), Some(path.as_path()));
    assert_eq!(
        files[0].voice,
        Some(VoiceMeta {
            duration: Duration::from_secs(12),
            waveform: vec![100, 1024, 3],
        })
    );
    // The worker reads the file some time later: it stays until it has answered.
    assert!(app.attachments().is_empty());
    assert!(path.exists());
    assert!(app.attach.sends_out());

    // Shutting down closes the command channel while keeping `app` (and the voice
    // file) alive so the worker can finish reading it before `app` drops.
    app.shut_down_worker();
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Shutdown)));
    assert!(matches!(
        commands.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));
    assert!(path.exists());
    drop(app);
    assert!(!path.exists());
}

#[test]
fn keep_recording_checks_size_limit_restores_upload_draft_and_hides_temp_name_on_send_error() {
    let dir = Bin::new("limits", &[]);
    let mut app = offered();
    // Recording larger than the server's limit is dropped with a clear toast.
    app.attach.limit = Some(10_000);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let too_big = done(&mut app, &dir, 12);
    assert!(!too_big.exists());
    assert!(app.attachments().is_empty());
    assert!(
        toast(&app).starts_with("Voice message is too large"),
        "{}",
        toast(&app)
    );
    assert!(!toast(&app).contains("voice-"));

    // Finishing while `/upload ` is typed restores the stashed caption draft.
    app.attach.limit = None;
    app.set_focus(Pane::Composer);
    app.composer.set_text("my caption");
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let path = done(&mut app, &dir, 4);
    assert!(path.exists());
    assert_eq!(app.composer.text(), "my caption");

    // If the server limit becomes smaller before Enter, toast names "Voice message".
    app.attach.limit = Some(5);
    app.on_event(key(KeyCode::Enter));
    assert!(
        toast(&app).starts_with("Voice message is too large"),
        "{}",
        toast(&app)
    );
    assert!(!toast(&app).contains("voice-"));

    // If the file vanished from disk before Enter, toast does not expose temp name.
    app.attach.limit = None;
    std::fs::remove_file(&path).unwrap();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(toast(&app), "The voice message is no longer available");
}

#[test]
fn clicking_play_on_a_waiting_voice_note_plays_and_stops_it_without_removing_the_file() {
    use crate::audio::{Control, End, Kind, NoPlayer, PlayerEvent, PlayerUpdate};

    let alt_l = || InputEvent::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT));
    let down = MouseEventKind::Down(MouseButton::Left);

    let dir = Bin::new("preview", &[]);
    let mut app = offered();
    app.set_focus(Pane::Composer);

    // No waiting note: Alt-L says so.
    app.on_event(alt_l());
    assert_eq!(toast(&app), "No voice message waiting in the composer");

    // Record a waiting voice note in demo mode (no Matrix worker needed).
    app.perform(Action::RecordVoice);
    let _rec = recording(&mut app);
    let path = done(&mut app, &dir, 12);
    assert!(path.exists());

    // Without a player: clicking ▶ explains why.
    let text = screen(&mut app, 100);
    assert!(text.contains("▶"), "{text}");
    let play_hit = app.hits.rect_of(HitId::AttachmentPlay(0)).unwrap();
    app.on_event(mouse(down, play_hit.x, play_hit.y));
    assert_eq!(toast(&app), NoPlayer::NoneFound.message());
    assert!(app.take_audio_start().is_none());

    // Over SSH: explains why.
    app.set_test_player(Kind::Other, dir.0.clone());
    app.audio.ssh = true;
    app.on_event(mouse(down, play_hit.x, play_hit.y));
    assert_eq!(toast(&app), "Audio plays on the machine matrix-rat runs on");
    assert!(app.take_audio_start().is_none());
    app.audio.ssh = false;

    // Click ▶: starts playback on the note's file; chip flips to ■ and shows 0:00 / 0:12.
    app.toast = None;
    app.on_event(mouse(down, play_hit.x, play_hit.y));
    let req = app.take_audio_start().expect("player request");
    assert_eq!(req.file.path(), path.as_path());
    let play_id = req.id;
    assert!(app.playing_voice_note_here());
    let text = screen(&mut app, 100);
    assert!(text.contains("■"), "{text}");
    assert!(text.contains("0:00 / 0:12"), "{text}");
    assert!(text.contains("stop voice"), "{text}");

    // Player finishes and drops its Arc<TempAudio>: the note's file MUST stay intact!
    drop(req);
    app.on_audio(PlayerUpdate {
        id: play_id,
        event: PlayerEvent::Ended(End::Finished),
    });
    assert!(!app.playing_voice_note_here());
    assert!(
        path.exists(),
        "playing must not remove the waiting note's file"
    );

    // Alt-L plays it; clicking ■ stops it, file still intact.
    app.on_event(alt_l());
    let mut req = app.take_audio_start().expect("player request via Alt-L");
    let _ = screen(&mut app, 100);
    let stop_hit = app.hits.rect_of(HitId::AttachmentPlay(0)).unwrap();
    app.on_event(mouse(down, stop_hit.x, stop_hit.y));
    assert_eq!(req.control.try_recv(), Ok(Control::Stop));
    drop(req);
    assert!(path.exists());

    // Starting a recording stops a playing waiting note; playing while recording is refused.
    app.on_event(alt_l());
    let mut req = app.take_audio_start().expect("player request");
    app.perform(Action::RecordVoice);
    let _rec = recording(&mut app);
    assert_eq!(req.control.try_recv(), Ok(Control::Stop));
    drop(req);
    assert!(!app.playing_voice_note_here());
    app.on_event(alt_l());
    assert_eq!(toast(&app), "Stop the recording before playing a sound");
    app.cancel_recording();

    // Opening a thread stops composer draft playback immediately.
    app.on_event(alt_l());
    let mut req = app.take_audio_start().expect("player request");
    let msg_idx = app
        .messages()
        .iter()
        .position(|m| matches!(m.kind, crate::model::MsgKind::Text))
        .unwrap();
    app.open_thread(msg_idx);
    assert_eq!(req.control.try_recv(), Ok(Control::Stop));
    drop(req);
    app.close_thread();

    // Removing the waiting note (✕) stops its playback and unlinks once the player drops.
    app.on_event(alt_l());
    let mut req = app.take_audio_start().expect("player request");
    let _ = screen(&mut app, 100);
    let close_hit = app.hits.rect_of(HitId::Attachment(0)).unwrap();
    app.on_event(mouse(down, close_hit.x, close_hit.y));
    assert_eq!(req.control.try_recv(), Ok(Control::Stop));
    assert!(app.attachments().is_empty());
    drop(req);
    assert!(!path.exists());
}

/// Ctrl-C leaves a voice message that has just come back into the composer, and so it goes
/// on playing. The next one takes it, and it stops.
#[test]
fn a_voice_message_that_has_just_come_back_plays_on_as_the_draft_is_cleared() {
    use crate::audio::{Control, Kind};

    let dir = Bin::new("back", &[]);
    let mut app = offered();
    app.set_test_player(Kind::Other, dir.0.clone());
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _rec = recording(&mut app);
    let _path = done(&mut app, &dir, 5);
    app.on_event(key(KeyCode::Char('a')));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('l'),
        KeyModifiers::ALT,
    )));
    let mut req = app.take_audio_start().expect("player request");
    let (scope, note) = (app.attach_scope().unwrap(), app.attachments()[0].clone());
    app.note_file_back(scope, note.source);
    let clear = InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    app.on_event(clear.clone());
    assert!(app.composer.is_empty());
    assert_eq!(app.attachments().len(), 1);
    assert!(app.playing_voice_note_here());
    assert!(req.control.try_recv().is_err());
    app.after_a_pause();
    app.on_event(clear);
    assert!(app.attachments().is_empty());
    assert_eq!(req.control.try_recv(), Ok(Control::Stop));
}

#[test]
fn multiple_waiting_voice_notes_can_be_played_removed_and_sent_independently() {
    use crate::audio::{Control, Kind};

    let alt_l = || InputEvent::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT));
    let dir = Bin::new("multi", &[]);
    let mut app = offered();
    app.set_test_player(Kind::Other, dir.0.clone());
    app.set_focus(Pane::Composer);

    app.perform(Action::RecordVoice);
    let _r1 = recording(&mut app);
    let path1 = done(&mut app, &dir, 5);

    app.perform(Action::RecordVoice);
    let _r2 = recording(&mut app);
    let path2 = done(&mut app, &dir, 12);

    assert_eq!(app.attachments().len(), 2);
    let _ = screen(&mut app, 100);
    assert!(app.hits.rect_of(HitId::AttachmentPlay(0)).is_some());
    assert!(app.hits.rect_of(HitId::AttachmentPlay(1)).is_some());
    assert!(app.hits.rect_of(HitId::Attachment(0)).is_some());
    assert!(app.hits.rect_of(HitId::Attachment(1)).is_some());

    // Alt-L plays the newest waiting note (index 1, 0:12).
    app.on_event(alt_l());
    let mut req = app.take_audio_start().expect("newest note plays");
    assert_eq!(req.file.path(), path2.as_path());

    // Removing the OTHER note (index 0) leaves index 1's playback running.
    app.remove_attachment(0);
    assert!(!path1.exists());
    assert!(req.control.try_recv().is_err());
    assert!(app.playing_voice_note_here());

    // Record a third note, then send both: stops playback and sends both notes.
    app.stop_audio();
    drop(req);
    app.perform(Action::RecordVoice);
    let _r3 = recording(&mut app);
    let path3 = done(&mut app, &dir, 8);
    assert_eq!(app.attachments().len(), 2);

    app.on_event(alt_l());
    let mut req = app.take_audio_start().expect("plays newest before send");
    let before = app.messages().len();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(req.control.try_recv(), Ok(Control::Stop));
    drop(req);
    assert_eq!(app.messages().len(), before + 2);
    assert_eq!(app.messages()[before].body, "🎤 Voice message · 0:12");
    assert_eq!(app.messages()[before + 1].body, "🎤 Voice message · 0:08");
    assert!(!path2.exists());
    assert!(!path3.exists());
}

#[test]
fn voice_chip_and_recording_line_render_cleanly_at_80x24_and_narrow_widths() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    let dir = Bin::new("widths", &[]);
    let mut app = offered();
    app.set_focus(Pane::Composer);

    // 80x24 while recording: full recording row fits cleanly.
    app.perform(Action::RecordVoice);
    let _req = recording(&mut app);
    update(
        &mut app,
        RecordEvent::Level {
            elapsed: Duration::from_secs(7),
            level: 1024,
        },
    );
    let text_80 = screen(&mut app, 80);
    assert!(
        text_80.contains("● 0:07 █ · Alt-M stops · Esc discards"),
        "{text_80}"
    );

    // 80x24 with waiting voice note: full chip + ▶ and ✕ clickable.
    let _path1 = done(&mut app, &dir, 12);
    let text_80 = screen(&mut app, 80);
    assert!(text_80.contains("🎤 Voice message · 0:12 · "), "{text_80}");
    assert!(text_80.contains("▶"), "{text_80}");
    assert!(text_80.contains("✕"), "{text_80}");
    assert!(app.hits.rect_of(HitId::AttachmentPlay(0)).is_some());
    assert!(app.hits.rect_of(HitId::Attachment(0)).is_some());

    // Narrow screen (26 cols): drops size & label to `🎤 0:12 ▶  ✕`, both clickable!
    let text_26 = screen(&mut app, 26);
    assert!(text_26.contains("🎤 0:12"), "{text_26}");
    assert!(app.hits.rect_of(HitId::AttachmentPlay(0)).is_some());
    assert!(app.hits.rect_of(HitId::Attachment(0)).is_some());

    // Direct chip progressive-drop check across exact widths:
    // 30 cols -> drops size first ("🎤 Voice message · 0:12"), keeps ▶ and ✕.
    // 22 cols and 14 cols -> drops label next ("🎤 0:12"), keeps ▶ and ✕.
    let render_chip = |app: &App, w: u16, h: u16| -> (String, crate::ui::hit::HitMap) {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = crate::ui::hit::HitMap::default();
        let files = app.attachments();
        terminal
            .draw(|frame| {
                crate::ui::attach::draw(
                    frame,
                    files,
                    app.attach_scope().as_ref(),
                    &app.attach,
                    &app.audio,
                    app.platform,
                    app.browser_voice_enabled(),
                    &app.theme,
                    &mut hits,
                    Rect::new(0, 0, w, h),
                );
            })
            .unwrap();
        (format!("{}", terminal.backend()), hits)
    };

    let (r30, h30) = render_chip(&app, 30, 1);
    assert!(r30.contains("🎤 Voice message · 0:12"), "{r30}");
    assert!(!r30.contains("kB"), "{r30}");
    assert!(h30.rect_of(HitId::AttachmentPlay(0)).is_some());
    assert!(h30.rect_of(HitId::Attachment(0)).is_some());

    for w in [22u16, 14u16] {
        let (row, hits) = render_chip(&app, w, 1);
        assert!(row.contains("🎤 0:12"), "width={w}: {row}");
        assert!(row.contains("▶"), "width={w}: {row}");
        assert!(row.contains("✕"), "width={w}: {row}");
        assert!(
            hits.rect_of(HitId::AttachmentPlay(0)).is_some(),
            "width={w}"
        );
        assert!(hits.rect_of(HitId::Attachment(0)).is_some(), "width={w}");
    }

    // Overflow single row with a voice note first uses 🎤, not 📎.
    app.perform(Action::RecordVoice);
    let _req2 = recording(&mut app);
    let _path2 = done(&mut app, &dir, 5);
    let (overflow, _) = render_chip(&app, 30, 1);
    assert!(overflow.contains("🎤 Voice message  +1 more"), "{overflow}");
    assert!(!overflow.contains("📎"), "{overflow}");
}

#[test]
fn recording_finishing_after_room_or_thread_switch_restores_stashed_draft() {
    let dir = Bin::new("voice-switch-stash", &[]);
    let mut app = offered();
    // Room draft stashed by /upload, then switch to room 1 before recording finishes.
    app.composer.set_text("voice caption");
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");
    app.perform(Action::RecordVoice);
    let _req = recording(&mut app);
    app.open_room(1);
    assert_eq!(app.rooms[0].draft, "/upload ");
    let _path = done(&mut app, &dir, 4);
    assert_eq!(app.rooms[0].draft, "voice caption");
    app.open_room(0);
    assert_eq!(app.composer.text(), "voice caption");

    // Thread draft stashed by /upload, then close the thread before recording finishes.
    let msg_idx = app
        .messages()
        .iter()
        .position(|m| matches!(m.kind, crate::model::MsgKind::Text))
        .unwrap();
    app.open_thread(msg_idx);
    assert!(app.thread_open());
    app.composer.set_text("thread caption");
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");
    app.perform(Action::RecordVoice);
    let _req = recording(&mut app);
    app.close_thread();
    let _path = done(&mut app, &dir, 4);
    app.open_thread(msg_idx);
    assert_eq!(app.composer.text(), "thread caption");
}
