//! Sound, videos and pictures. The page plays a voice message or a video itself, where the terminal
//! starts a player, and has no buttons for what needs another program (a transcript, a
//! translation). Pictures it draws in blocks of colour, never in a terminal's own way.

use std::time::Duration;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::{click, picture_message, render, rich_app};
use crate::action::Pane;
use crate::app::{App, OsRequest};
use crate::audio;
use crate::model::{Attachment, MediaKind};
use crate::platform::Platform;
use crate::ui::hit::HitId;
use crate::ui::{self, Mic};

#[test]
fn browser_hides_note_and_voice_play_targets_and_shows_play_media_note() {
    // --- PlayMedia stays drawn; tapping a voice message's plays it in the page ---
    let mut web = rich_app(Platform::Browser);
    web.set_focus(Pane::Timeline);
    web.timeline.selected = Some(0);
    let (_, screen) = render(&mut web, 100, 30);
    assert!(screen.contains("▶"), "{screen}");
    let play_rect = web
        .hits
        .rect_of(HitId::PlayMedia(0))
        .expect("PlayMedia badge stays in Browser");
    web.take_os_requests();
    click(&mut web, play_rect.x, play_rect.y);
    assert!(web.toast.is_none(), "{:?}", web.toast);
    assert!(
        web.take_os_requests()
            .contains(&OsRequest::UnlockAudio { voice: true })
    );
    assert!(web.audio_caps().active);
    // Clicking a video in the browser opens the video overlay, stops active audio, and
    // unlocks the `<video>` element inside the gesture.
    let mut video = picture_message("vid");
    let key = "mxc://example.org/vid-clip".to_owned();
    video.file = Some(Attachment {
        source: Box::new(MediaSource::Plain(key.clone().into())),
        key,
        name: "clip.mp4".into(),
        kind: MediaKind::Video,
        size: Some(1024),
        audio: None,
        mime: Some("video/mp4".into()),
        gif_loop: false,
    });
    web.rooms[0].messages.push(video);
    web.take_os_requests();
    web.click_image(3);
    assert!(web.toast.is_none(), "{:?}", web.toast);
    assert!(web.video_open());
    assert!(!web.audio_caps().active);
    assert!(web.take_os_requests().contains(&OsRequest::UnlockVideo));
    web.close_video();

    // --- NoteButton (transcribe / translate) drawn on Terminal, absent on Browser ---
    let has_note_button = |app: &App| -> bool {
        (0..30u16)
            .flat_map(|r| (0..100u16).map(move |c| (c, r)))
            .any(|(c, r)| matches!(app.hits.at(c, r), Some(HitId::NoteButton(_, _))))
    };

    let mut term = rich_app(Platform::Terminal);
    term.set_focus(Pane::Timeline);
    term.timeline.selected = Some(2);
    let _ = render(&mut term, 100, 30);
    assert!(
        has_note_button(&term),
        "expected NoteButton hits on Terminal"
    );

    let mut web = rich_app(Platform::Browser);
    web.set_focus(Pane::Timeline);
    web.timeline.selected = Some(2);
    let _ = render(&mut web, 100, 30);
    assert!(
        !has_note_button(&web),
        "NoteButton hits must not be drawn on Browser"
    );

    // --- Mic button hidden on Browser, Idle on Terminal ---
    assert_eq!(term.mic_button(), Mic::Idle);
    assert_eq!(web.mic_button(), Mic::Hidden);

    // --- Waiting voice AttachmentPlay (▶) drawn on Terminal, absent on Browser ---
    let mut voice_app = App::demo();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-browser-platform-voice-{}",
        std::process::id()
    ));
    let temp = audio::TempAudio::voice(&dir, b"ogg").expect("temp voice file");
    let chosen = crate::upload::Chosen {
        source: temp.path().to_path_buf().into(),
        name: "Voice message".into(),
        size: 12_000,
    };
    let voice_note = crate::app::voice::VoiceNote::for_test(temp, Duration::from_secs(12));
    voice_app.attach.voices.push(voice_note);

    let draw_attach = |platform: Platform| -> (String, crate::ui::hit::HitMap) {
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        let mut hits = crate::ui::hit::HitMap::default();
        let files = [chosen.clone()];
        terminal
            .draw(|frame| {
                ui::attach::draw(
                    frame,
                    &files,
                    None,
                    &voice_app.attach,
                    &voice_app.audio,
                    platform,
                    false,
                    &voice_app.theme,
                    &mut hits,
                    Rect::new(0, 0, 40, 1),
                );
            })
            .unwrap();
        (format!("{}", terminal.backend()), hits)
    };

    let (term_chip, term_hits) = draw_attach(Platform::Terminal);
    assert!(term_chip.contains("▶"), "{term_chip}");
    assert!(term_hits.rect_of(HitId::AttachmentPlay(0)).is_some());
    assert!(term_hits.rect_of(HitId::Attachment(0)).is_some());

    let (web_chip, web_hits) = draw_attach(Platform::Browser);
    assert!(!web_chip.contains("▶"), "{web_chip}");
    assert!(web_hits.rect_of(HitId::AttachmentPlay(0)).is_none());
    assert!(web_hits.rect_of(HitId::Attachment(0)).is_some());

    drop(voice_app);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn browser_platform_enables_halfblock_pictures_and_disables_kitty() {
    let mut app = App::demo();
    app.images = crate::images::ImageStore::new(crate::images::testing::kitty());
    assert!(app.images.is_kitty());

    app.set_platform(Platform::Browser);
    assert!(!app.images.is_kitty());
    assert_eq!(app.images.graphics, crate::images::Graphics::halfblocks());
    assert!(app.images.enabled());
    assert!(app.images.browser_pictures());
    assert!(app.images.browser_emotes());
    assert!(app.images.emote_pictures());
}
