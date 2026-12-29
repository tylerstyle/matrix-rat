//! Recording in the browser app, where the page records: what it is asked for, its limit of ten
//! minutes, and what happens as the page goes to the background or is closed.

use std::time::Duration;

use super::{Bin, done, offered, recording, screen, toast};
use crate::action::{Action, Pane};
use crate::app::voice::{BROWSER_SAVING_ESCAPE_AFTER, TakePhase};
use crate::app::{App, OsRequest};
use crate::audio::record::{Failure, RecordControl, RecordEvent, RecordUpdate, Recording};
use crate::files::Source;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::modal::Modal;
use crate::time::Instant;
use crate::ui::Mic;

#[test]
fn browser_voice_is_off_by_default_and_refuses_when_unsupported() {
    use crate::modal::Setting;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_voice_recording_supported(false);
    app.set_key_bar(true);
    app.take_os_requests();

    assert_eq!(app.setting_value(Setting::RecordVoice), "not available");
    assert!(!app.browser_voice_enabled());
    assert_eq!(app.mic_button(), Mic::Hidden);
    assert!(!app.binds(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)));
    // Attempting to toggle ON when browser lacks MediaRecorder/WebM-Opus stays off.
    app.change_setting(Setting::RecordVoice, 0);
    assert!(!app.record_voice);
    assert!(toast(&app).contains("MediaRecorder"), "{}", toast(&app));
    assert!(app.take_os_requests().is_empty());

    // Phone key bar has no Rec chip while off.
    let bar_off = screen(&mut app, 41);
    assert!(!bar_off.contains("Rec"), "{bar_off}");

    // Supported browser still starts OFF by default and hides RecordVoice everywhere.
    app.set_voice_recording_supported(true);
    assert_eq!(app.setting_value(Setting::RecordVoice), "off");
    assert!(!app.browser_voice_enabled());
    assert_eq!(app.mic_button(), Mic::Hidden);
    assert!(!app.binds(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)));
    app.perform(Action::RecordVoice);
    app.press_mic();
    assert!(app.take_os_requests().is_empty());
    assert!(app.recording().is_none());

    // Palette hides RecordVoice while off.
    app.perform(Action::OpenPalette);
    if let Some(Modal::Palette(p)) = &app.modal {
        assert!(
            !p.entries
                .iter()
                .any(|e| e.target == crate::palette::Target::Action(Action::RecordVoice))
        );
    } else {
        panic!("expected palette");
    }
    app.modal = None;

    // Switching ON does NOT call StartRecording (mic asked only on first recording).
    app.change_setting(Setting::RecordVoice, 0);
    assert!(app.browser_voice_enabled());
    assert_eq!(app.setting_value(Setting::RecordVoice), "on");
    assert!(app.take_os_requests().is_empty());
    assert_eq!(app.mic_button(), Mic::Idle);
    assert!(app.binds(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)));
    let bar_on = screen(&mut app, 41);
    assert!(bar_on.contains("Rec"), "{bar_on}");

    // Palette exposes RecordVoice when ON.
    app.perform(Action::OpenPalette);
    if let Some(Modal::Palette(p)) = &app.modal {
        assert!(
            p.entries
                .iter()
                .any(|e| e.target == crate::palette::Target::Action(Action::RecordVoice))
        );
    } else {
        panic!("expected palette");
    }
    app.modal = None;

    // Help exposes RecordVoice only when ON (render tall enough to avoid scrolling).
    app.help_open = true;
    let mut help_term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 50)).unwrap();
    help_term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let help_on = format!("{}", help_term.backend());
    assert!(help_on.contains("Record a voice message"), "{help_on}");
    app.help_open = false;

    // Toggling OFF hides everything again.
    app.change_setting(Setting::RecordVoice, 0);
    assert!(!app.browser_voice_enabled());
    assert_eq!(app.mic_button(), Mic::Hidden);
    app.toast = None;
    let bar_off2 = screen(&mut app, 41);
    assert!(!bar_off2.contains("Rec"), "{bar_off2}");
}

/// Whether the page had its turn since, or not: then it does not ask for the microphone.
#[test]
fn in_the_browser_a_session_that_ends_gives_the_recording_up() {
    use crate::audio::{Format, Formats};
    for begun in [false, true] {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_audio_formats(Formats::default().with(Format::OggOpus, true));
        app.set_voice_recording_supported(true);
        app.record_voice = true;
        app.perform(Action::RecordVoice);
        let id = app.audio.next_id;
        if begun {
            app.take_os_requests();
            let event = RecordEvent::Started;
            app.on_recording(RecordUpdate { id, event });
        }
        app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
        let mut asked = app.take_os_requests();
        asked.retain(|it| *it != OsRequest::ClearNoticeIcons);
        let control = RecordControl::Cancel;
        assert_eq!(asked, [OsRequest::RecordControl { id, control }]);
    }
}

#[test]
fn browser_ten_minute_state_machine_warns_at_nine_thirty_and_stops_without_sending() {
    use crate::audio::Formats;
    use crate::matrix::{MatrixCmd, MatrixHandle, SyncStatus};
    use crate::modal::Setting;
    use crate::platform::Platform;

    let mut app = App::demo();
    let (handle, mut cmds) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    app.set_platform(Platform::Browser);
    app.set_audio_formats(Formats::default().with(crate::audio::Format::OggOpus, true));
    app.set_voice_recording_supported(true);
    app.change_setting(Setting::RecordVoice, 0);
    app.take_os_requests();

    // Tap / Alt-M starts recording (tap-to-start, never held on browser).
    app.press_mic();
    let reqs = app.take_os_requests();
    assert_eq!(reqs.len(), 1);
    let id = match reqs[0] {
        OsRequest::StartRecording { id, limits } => {
            assert_eq!(limits.longest, Duration::from_secs(600));
            id
        }
        ref other => panic!("expected StartRecording, got {other:?}"),
    };
    assert_eq!(app.recording_here().map(|v| v.held), Some(false));
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Started,
    });

    // At 9:29 (569 s): no warning yet.
    app.toast = None;
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Level {
            elapsed: Duration::from_secs(569),
            level: 200,
        },
    });
    assert_eq!(app.recording_here().unwrap().remaining, None);
    assert_eq!(toast(&app), "");
    assert!(app.take_os_requests().is_empty());

    // At 9:30 (570 s): one-shot 30-second hint toast and countdown in recording line.
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Level {
            elapsed: Duration::from_secs(570),
            level: 400,
        },
    });
    assert_eq!(app.recording_here().unwrap().remaining, Some(30));
    assert!(toast(&app).contains("30 seconds left"), "{}", toast(&app));
    let rendered = screen(&mut app, 100);
    assert!(
        rendered.contains("9:30") && rendered.contains("30s left"),
        "{rendered}"
    );

    // At 9:31 (571 s): countdown updates to 29s without repeating the toast.
    app.toast = None;
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Level {
            elapsed: Duration::from_secs(571),
            level: 300,
        },
    });
    assert_eq!(app.recording_here().unwrap().remaining, Some(29));
    assert_eq!(toast(&app), "");

    // At 10:00 (600 s): auto-stops (RecordControl::Stop), enters Saving, does NOT send.
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Level {
            elapsed: Duration::from_secs(600),
            level: 100,
        },
    });
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Saving)
    );
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id,
            control: RecordControl::Stop,
        }]
    );
    while let Ok(cmd) = cmds.try_recv() {
        assert!(!matches!(cmd, MatrixCmd::SendFiles { .. }), "auto-sent!");
    }

    // Remuxed Ogg/Opus completes -> waiting chip (still NOT sent!), clear toast.
    let mut fake_ogg = vec![0u8; 40];
    fake_ogg[..4].copy_from_slice(b"OggS");
    fake_ogg[28..36].copy_from_slice(b"OpusHead");
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Done(Recording::from_bytes(
            fake_ogg.clone(),
            Duration::from_secs(600),
            vec![256, 1024, 512],
            false,
            true,
        )),
    });
    assert!(app.recording().is_none());
    assert_eq!(app.attachments().len(), 1);
    assert!(
        toast(&app).contains("10-minute limit reached"),
        "{}",
        toast(&app)
    );
    while let Ok(cmd) = cmds.try_recv() {
        assert!(!matches!(cmd, MatrixCmd::SendFiles { .. }), "auto-sent!");
    }

    // Preview playback uses PlayVoicePreview (no Media Session metadata) with audio/ogg.
    app.perform(Action::PlayVoiceNote);
    let preview_reqs = app.take_os_requests();
    assert_eq!(preview_reqs.len(), 1);
    assert!(matches!(
        &preview_reqs[0],
        OsRequest::PlayVoicePreview { bytes, mime: "audio/ogg", .. } if bytes == &fake_ogg
    ));
    let dbg = format!("{:?}", preview_reqs[0]);
    assert!(
        dbg.contains("bytes_len: 40") && !dbg.contains("OggS"),
        "{dbg}"
    );

    // Permission-denied failure gives clear browser-settings instruction.
    app.stop_audio();
    app.take_os_requests();
    app.perform(Action::RecordVoice);
    let id2 = match app.take_os_requests()[0] {
        OsRequest::StartRecording { id, .. } => id,
        ref other => panic!("{other:?}"),
    };
    app.on_recording(RecordUpdate {
        id: id2,
        event: RecordEvent::Failed(Failure::PermissionDenied),
    });
    assert!(
        toast(&app).contains("Microphone access was denied")
            && toast(&app).contains("browser settings"),
        "{}",
        toast(&app)
    );

    // Sending transmits Source::Bytes audio/ogg + VoiceMeta.
    app.perform(Action::Send);
    let mut sent_voice = false;
    while let Ok(cmd) = cmds.try_recv() {
        if let MatrixCmd::SendFiles { files, .. } = cmd {
            assert_eq!(files.len(), 1);
            let out = &files[0];
            let meta = out.voice.as_ref().expect("voice metadata");
            assert_eq!(meta.duration, Duration::from_secs(600));
            assert_eq!(meta.waveform, vec![256, 1024, 512]);
            match &out.source {
                Source::Bytes { mime, data, .. } => {
                    assert_eq!(mime, "audio/ogg");
                    assert!(crate::audio::record::is_ogg_opus(data));
                }
                Source::Path(_) | Source::Picked(_) => panic!("expected in-memory bytes"),
            }
            sent_voice = true;
        }
    }
    assert!(sent_voice);
}

#[test]
fn browser_recording_stops_on_room_change_and_cancels_on_esc_logout_and_toggle_off() {
    use crate::modal::Setting;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_voice_recording_supported(true);
    app.change_setting(Setting::RecordVoice, 0);
    app.take_os_requests();

    // Esc discards and sends Cancel.
    app.perform(Action::RecordVoice);
    let id1 = match app.take_os_requests()[0] {
        OsRequest::StartRecording { id, .. } => id,
        _ => panic!("expected StartRecording"),
    };
    app.on_recording(RecordUpdate {
        id: id1,
        event: RecordEvent::Started,
    });
    assert!(app.discard_active_recording());
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id: id1,
            control: RecordControl::Cancel,
        }]
    );

    // Room switch stops recording (which releases mic tracks in web shell).
    app.perform(Action::RecordVoice);
    let id2 = match app.take_os_requests()[0] {
        OsRequest::StartRecording { id, .. } => id,
        _ => panic!("expected StartRecording"),
    };
    app.on_recording(RecordUpdate {
        id: id2,
        event: RecordEvent::Started,
    });
    app.perform(Action::OpenRoom(1));
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id: id2,
            control: RecordControl::Stop,
        }]
    );
    app.cancel_recording();
    app.take_os_requests();

    // Toggling setting off mid-recording sends Cancel immediately.
    app.perform(Action::RecordVoice);
    let id3 = match app.take_os_requests()[0] {
        OsRequest::StartRecording { id, .. } => id,
        _ => panic!("expected StartRecording"),
    };
    app.change_setting(Setting::RecordVoice, 0);
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id: id3,
            control: RecordControl::Cancel,
        }]
    );
}

#[test]
fn browser_focus_lost_keeps_recording_and_pagehide_cancel_never_sticks_in_saving() {
    use crate::audio::{Control as AudioControl, End, Format, Formats, PlayerEvent, PlayerUpdate};
    use crate::config::Config;
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::keymap::Keymap;
    use crate::modal::Setting;
    use crate::platform::Platform;

    // Doctor unbound_with_voice hides unbound Alt-M on browser when OFF, reports when ON.
    let cfg = Config::parse("[keys.global]\nrecord_voice = \"none\"\n").unwrap();
    let (km, problems) = Keymap::from_config(&cfg);
    assert!(problems.is_empty(), "{problems:?}");
    assert!(
        !crate::doctor::unbound_with_voice(&km, Platform::Browser, false)
            .contains(&"Record a voice message")
    );
    assert!(
        crate::doctor::unbound_with_voice(&km, Platform::Browser, true)
            .contains(&"Record a voice message")
    );

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_audio_formats(Formats::default().with(Format::OggOpus, true));
    app.set_voice_recording_supported(true);
    app.change_setting(Setting::RecordVoice, 0);
    app.take_os_requests();

    // Finding 1: plain window blur (FocusLost) while Starting (permission prompt open)
    // must NOT stop or cancel a browser recording.
    app.perform(Action::RecordVoice);
    let id = match app.take_os_requests().as_slice() {
        [OsRequest::StartRecording { id, .. }] => *id,
        other => panic!("expected StartRecording, got {other:?}"),
    };
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Starting)
    );
    app.on_event(InputEvent::FocusLost);
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Starting)
    );
    assert!(app.take_os_requests().is_empty());

    // Plain blur while Running also keeps recording.
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Started,
    });
    app.on_event(InputEvent::FocusLost);
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Running)
    );
    assert!(app.take_os_requests().is_empty());

    // visibilitychange -> hidden calls stop_browser_recording(), which stops & keeps.
    app.stop_browser_recording();
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Saving)
    );
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id,
            control: RecordControl::Stop,
        }]
    );

    // Finding 2 (unknown-id reply): Cancelled clears Saving cleanly so user isn't stuck.
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Cancelled,
    });
    assert!(app.recording_here().is_none());

    // Finding 2 (pagehide sync cancel): clears take without sticking in Saving on Stop.
    app.perform(Action::RecordVoice);
    let id2 = match app.take_os_requests().as_slice() {
        [OsRequest::StartRecording { id, .. }] => *id,
        other => panic!("expected StartRecording, got {other:?}"),
    };
    app.on_recording(RecordUpdate {
        id: id2,
        event: RecordEvent::Started,
    });
    app.cancel_browser_recording();
    assert!(app.recording_here().is_none());
    app.stop_browser_recording();
    assert!(app.recording_here().is_none());
    assert!(app.take_os_requests().is_empty());

    // Finding 2 + N2: Esc during a fresh browser Saving window does NOT discard a
    // normal save (e.g. remuxing a 10-minute take); only once Saving stalls past
    // BROWSER_SAVING_ESCAPE_AFTER does Esc discard it with a toast.
    app.perform(Action::RecordVoice);
    let id3 = match app.take_os_requests().as_slice() {
        [OsRequest::StartRecording { id, .. }] => *id,
        other => panic!("expected StartRecording, got {other:?}"),
    };
    app.stop_browser_recording();
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Saving)
    );
    app.take_os_requests();
    app.toast = None;
    app.set_focus(Pane::Timeline);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(
        app.recording_here().map(|v| v.phase),
        Some(TakePhase::Saving)
    );
    assert!(app.take_os_requests().is_empty());
    assert_eq!(toast(&app), "");
    app.audio.take.as_mut().unwrap().saving_since =
        Some(Instant::now() - BROWSER_SAVING_ESCAPE_AFTER - Duration::from_millis(10));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(!app.chat_closed());
    assert!(app.recording_here().is_none());
    assert_eq!(toast(&app), "The recording was discarded");
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id: id3,
            control: RecordControl::Cancel,
        }]
    );

    // Nit 9c: starting a recording while a preview plays emits AudioControl::Stop
    // strictly BEFORE StartRecording.
    let mut ogg = b"OggS".to_vec();
    ogg.resize(40, 0);
    app.perform(Action::RecordVoice);
    let id4 = match app.take_os_requests().as_slice() {
        [OsRequest::StartRecording { id, .. }] => *id,
        other => panic!("expected StartRecording, got {other:?}"),
    };
    app.on_recording(RecordUpdate {
        id: id4,
        event: RecordEvent::Done(Recording::from_bytes(
            ogg,
            Duration::from_secs(2),
            vec![100, 400],
            false,
            false,
        )),
    });
    app.perform(Action::PlayVoiceNote);
    let preview_id = match app.take_os_requests().as_slice() {
        [OsRequest::PlayVoicePreview { id, .. }] => *id,
        other => panic!("expected PlayVoicePreview, got {other:?}"),
    };
    app.perform(Action::RecordVoice);
    let ordered = app.take_os_requests();
    assert_eq!(ordered.len(), 2, "{ordered:?}");
    assert_eq!(
        ordered[0],
        OsRequest::AudioControl {
            id: preview_id,
            control: AudioControl::Stop,
        }
    );
    assert!(matches!(ordered[1], OsRequest::StartRecording { .. }));
    app.cancel_browser_recording();

    // Nit 9d: browser failed draft preview uses browser wording, terminal keeps original.
    app.perform(Action::PlayVoiceNote);
    let preview_id2 = match app.take_os_requests().as_slice() {
        [OsRequest::PlayVoicePreview { id, .. }] => *id,
        other => panic!("expected PlayVoicePreview, got {other:?}"),
    };
    app.on_audio(PlayerUpdate {
        id: preview_id2,
        event: PlayerEvent::Ended(End::Failed),
    });
    assert_eq!(
        toast(&app),
        "Could not play back the recorded voice message"
    );

    // Terminal FocusLost still stops recording, and failed draft keeps terminal wording.
    let dir = Bin::new("term-focus-and-draft", &[]);
    let mut term = offered();
    term.perform(Action::RecordVoice);
    let mut term_req = recording(&mut term);
    term.on_event(InputEvent::FocusLost);
    assert_eq!(
        term.recording_here().map(|v| v.phase),
        Some(TakePhase::Saving)
    );
    assert_eq!(term_req.control.try_recv(), Ok(RecordControl::Stop));
    done(&mut term, &dir, 2);
    term.set_test_player(crate::audio::Kind::Mpv, dir.0.clone());
    term.perform(Action::PlayVoiceNote);
    let play_req = term.take_audio_start().expect("terminal draft start");
    term.on_audio(PlayerUpdate {
        id: play_req.id,
        event: PlayerEvent::Ended(End::Failed),
    });
    assert_eq!(toast(&term), "The player could not play this file");
}

#[test]
fn phone_keybar_stop_works_over_modals_and_phone_hints_use_stop_glyph() {
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};
    use crate::modal::Setting;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_coarse_pointer(true);
    app.set_key_bar(true);
    app.set_voice_recording_supported(true);
    app.change_setting(Setting::RecordVoice, 0);
    app.take_os_requests();

    app.perform(Action::RecordVoice);
    let id = match app.take_os_requests().as_slice() {
        [OsRequest::StartRecording { id, .. }] => *id,
        other => panic!("expected StartRecording, got {other:?}"),
    };
    app.on_recording(RecordUpdate {
        id,
        event: RecordEvent::Started,
    });

    // L6: phone recording banner, send-refusal toast, and edit-refusal toast say `■`,
    // not desktop `Alt-M`.
    let rendered = screen(&mut app, 41);
    assert!(rendered.contains("■ stops"), "{rendered}");
    assert!(!rendered.contains("Alt-M"), "{rendered}");
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(toast(&app).contains("tap ■ to stop"), "{}", toast(&app));
    assert!(!toast(&app).contains("Alt-M"), "{}", toast(&app));
    app.perform(Action::EditLast);
    assert!(
        toast(&app).contains("tap ■ to stop before editing"),
        "{}",
        toast(&app)
    );
    assert!(!toast(&app).contains("Alt-M"), "{}", toast(&app));

    // H3: tapping phone key bar ` ■ ` stops an active recording even while a modal
    // (e.g. Command Palette) is open on top.
    app.perform(Action::OpenPalette);
    assert!(app.modal.is_some());
    app.on_event(InputEvent::Shell(ShellCommand::RecordVoice));
    assert_eq!(app.recording().map(|v| v.phase), Some(TakePhase::Saving));
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RecordControl {
            id,
            control: RecordControl::Stop,
        }]
    );
}

#[test]
fn record_chip_is_disabled_under_video_overlay_and_during_saving() {
    use crate::keybar::BarKey;
    use crate::modal::Setting;
    use crate::platform::Platform;
    use crate::ui::hit::HitId;
    use crate::video::Formats;
    use ratatui::style::Modifier;
    use ratatui::{Terminal, backend::TestBackend};

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_coarse_pointer(true);
    app.set_key_bar(true);
    app.set_video_formats(Formats::ALL);
    app.set_voice_recording_supported(true);
    app.change_setting(Setting::RecordVoice, 0);
    app.take_os_requests();

    let render = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(41, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, app))
            .expect("draw frame");
        let buf = terminal.backend().buffer().clone();
        let hit = app.hits.rect_of(HitId::KeyBar(BarKey::Record));
        (buf, hit)
    };

    // Idle Rec in open chat: interactive (hit present, not dimmed).
    let (buf, idle_hit) = render(&mut app);
    let rect = idle_hit.expect("idle Rec hit rect");
    let mid_y = rect.y + rect.height / 2;
    let idle_style = buf[(rect.x + 1, mid_y)].style();
    assert!(
        !idle_style.add_modifier.contains(Modifier::DIM),
        "idle Rec should be interactive: {idle_style:?}"
    );

    // H2: while a video overlay is open, idle Rec MUST be dimmed and inert (no hit).
    let vid_file = crate::model::Attachment {
        key: "mxc://example.org/v".to_owned(),
        name: "clip.mp4".to_owned(),
        size: Some(1024),
        kind: crate::model::MediaKind::Video,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            "mxc://example.org/v".into(),
        )),
        audio: None,
        mime: Some("video/mp4".to_owned()),
        gif_loop: false,
    };
    let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
    app.matrix = Some(handle);
    assert!(app.open_gallery_video("!a".to_owned(), "$v".to_owned(), vid_file, true));
    let (buf, video_hit) = render(&mut app);
    assert_eq!(video_hit, None, "Rec hit must be omitted under video");
    let under_video = buf[(rect.x + 1, mid_y)].style();
    assert!(
        under_video.add_modifier.contains(Modifier::DIM),
        "Rec must be dimmed while video overlay is open: {under_video:?}"
    );
    app.close_video();
    app.take_os_requests();

    // L8: active recording ` ■ ` is reversed/bright + interactive while Running,
    // then dimmed + inert (no hit) while Saving.
    app.perform(Action::RecordVoice);
    let rec_id = match app.take_os_requests().as_slice() {
        [OsRequest::StartRecording { id, .. }] => *id,
        other => panic!("expected StartRecording, got {other:?}"),
    };
    app.on_recording(RecordUpdate {
        id: rec_id,
        event: RecordEvent::Started,
    });
    let (buf, run_hit) = render(&mut app);
    let run_rect = run_hit.expect("Running ■ must have a hit rect");
    assert_eq!(run_rect.x, rect.x, "■ must not shift horizontally");
    assert_eq!(run_rect.width, rect.width);
    let run_mid_y = run_rect.y + run_rect.height / 2;
    let running_stop = buf[(run_rect.x + 1, run_mid_y)].style();
    assert!(
        running_stop.add_modifier.contains(Modifier::REVERSED)
            && !running_stop.add_modifier.contains(Modifier::DIM),
        "Running ■ must be bright reversed: {running_stop:?}"
    );
    app.stop_browser_recording();
    let (buf, save_hit) = render(&mut app);
    assert_eq!(save_hit, None, "Saving ■ must be inert (no hit rect)");
    let saving_stop = buf[(run_rect.x + 1, run_mid_y)].style();
    assert!(
        saving_stop.add_modifier.contains(Modifier::DIM),
        "Saving ■ must be dimmed: {saving_stop:?}"
    );
}
