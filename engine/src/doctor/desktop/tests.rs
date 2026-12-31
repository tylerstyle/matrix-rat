//! What the section "Desktop" says of each program: found, set up wrongly, not there, or not
//! offered.

use super::*;
use crate::doctor::tests::{kitty_desktop, line};
use crate::doctor::{Report, sample};

#[test]
fn converting_hevc_videos_says_what_ffmpeg_can_do() {
    use crate::transcode::Found;
    let line = |facts: &Facts| {
        Report::new(facts)
            .sections
            .iter()
            .flat_map(|section| section.lines.clone())
            .find(|line| line.label == "Converting HEVC videos")
    };
    let mut facts = sample();
    let fine = line(&facts).unwrap();
    assert_eq!(
        (fine.value.as_str(), fine.level),
        ("ffmpeg with libx264", Level::Fine)
    );
    assert_eq!(fine.hint, None);
    facts.video = Some(Found::Ready { tone_map: false });
    let pale = line(&facts).unwrap();
    assert_eq!(pale.level, Level::Note);
    assert!(pale.hint.unwrap().contains("HDR"));
    // Not asked yet (the app, before the first HEVC video): fine, and says when.
    facts.video = None;
    let later = line(&facts).unwrap();
    assert_eq!((later.value.as_str(), later.level), ("ffmpeg", Level::Fine));
    assert!(
        later
            .hint
            .unwrap()
            .contains("when an HEVC video is attached")
    );
    // Without it they go as they are: optional, so a remark that says what it means.
    for (found, why) in [
        (Found::NoH264, "ffmpeg has no libx264"),
        (Found::NoFfmpeg, "ffmpeg was not found"),
    ] {
        facts.video = Some(found);
        let line = line(&facts).unwrap();
        assert_eq!(
            (line.value.as_str(), line.level),
            ("not possible", Level::Note)
        );
        assert_eq!(
            line.hint.unwrap(),
            format!("{why}: HEVC videos go as they are, and Signal Desktop may not play them")
        );
    }
    // The browser converts nothing, and says nothing of it.
    assert!(line(&Facts::nothing_here()).is_none());
}

#[test]
fn transcribing_and_translating_say_what_is_set_up_and_why_not() {
    use crate::notes::{NoTranscriber, NoTranslator, TranscribeFound, TranslateFound};
    let line = |facts: &Facts, label: &str| {
        Report::new(facts)
            .sections
            .iter()
            .flat_map(|section| section.lines.clone())
            .find(|line| line.label == label)
            .unwrap()
    };
    let mut facts = sample();
    let heard = "Transcribing voice messages";
    assert_eq!(line(&facts, heard).value, "whisper-cli, with ffmpeg");
    assert_eq!(line(&facts, heard).level, Level::Fine);
    facts.transcribe = TranscribeFound::Whisper { ffmpeg: false };
    assert!(line(&facts, heard).hint.unwrap().contains("Ogg/Opus"));
    facts.transcribe = TranscribeFound::Own;
    assert_eq!(line(&facts, heard).value, "a command of your own");
    // Not installed, or no model yet: optional, so a remark.
    facts.transcribe = TranscribeFound::Not(NoTranscriber::NoProgram);
    assert_eq!(line(&facts, heard).value, "not offered");
    assert_eq!(line(&facts, heard).level, Level::Note);
    assert!(line(&facts, heard).hint.unwrap().contains("whisper-cli"));
    facts.transcribe = TranscribeFound::Not(NoTranscriber::NoModel);
    assert_eq!(line(&facts, heard).level, Level::Note);
    assert!(
        line(&facts, heard)
            .hint
            .unwrap()
            .contains("transcribe_model")
    );
    // Set, and wrong.
    for why in [
        NoTranscriber::ModelMissing,
        NoTranscriber::BadCommand,
        NoTranscriber::Missing,
    ] {
        facts.transcribe = TranscribeFound::Not(why);
        assert_eq!(line(&facts, heard).level, Level::Missing);
    }

    let read = "Translating messages";
    assert_eq!(line(&facts, read).value, "not offered");
    assert_eq!(line(&facts, read).level, Level::Note);
    facts.translate = TranslateFound::Own;
    assert_eq!(line(&facts, read).value, "a command of your own");
    assert!(
        line(&facts, read)
            .hint
            .unwrap()
            .contains("leaves this machine")
    );
    facts.translate = TranslateFound::Not(NoTranslator::Missing);
    assert_eq!(line(&facts, read).level, Level::Missing);
    assert!(
        line(&facts, read)
            .hint
            .unwrap()
            .contains("translate_command")
    );
}

#[test]
fn the_audio_line_says_what_plays_and_never_the_users_command() {
    let line = |facts: &Facts| {
        Report::new(facts)
            .sections
            .iter()
            .flat_map(|section| section.lines.clone())
            .find(|line| line.label == "Playing voice messages")
            .unwrap()
    };
    let mut facts = sample();
    assert_eq!(line(&facts).value, "mpv");
    assert_eq!(line(&facts).level, Level::Fine);
    facts.audio = Audio::Known(crate::audio::Kind::Aplay);
    assert_eq!(line(&facts).value, "aplay");
    assert!(line(&facts).hint.unwrap().contains("need mpv"));
    facts.audio = Audio::Own;
    assert_eq!(line(&facts).value, "a command of your own");
    facts.audio = Audio::NoneFound;
    assert_eq!(line(&facts).level, Level::Missing);
    facts.audio = Audio::OwnMissing;
    assert!(line(&facts).hint.unwrap().contains("audio_player"));
    // Over SSH nothing plays, whatever is installed.
    facts.audio = Audio::Known(crate::audio::Kind::Mpv);
    facts.ssh = true;
    assert_eq!(line(&facts).value, "not offered");
    // The choice is told apart without the command being kept.
    assert_eq!(
        Audio::from_choice(&crate::audio::choose("no-such-player-x", None, None)),
        Audio::OwnMissing
    );
    assert_eq!(
        Audio::from_choice(&crate::audio::choose("auto", None, None)),
        Audio::NoneFound
    );
}

#[test]
fn the_recording_line_says_what_was_found_or_is_missing_and_never_the_users_command() {
    use crate::audio::recorder::{Capture, Encoder, Env, Seen, choose};
    let line = |facts: &Facts| {
        Report::new(facts)
            .sections
            .iter()
            .flat_map(|section| section.lines.clone())
            .find(|line| line.label == "Recording voice messages")
            .unwrap()
    };
    let mut facts = sample();
    assert_eq!(line(&facts).value, "pw-record and opusenc");
    assert_eq!(line(&facts).level, Level::Fine);
    facts.recording = Recording::Known(Capture::FfmpegAlsa, Encoder::Ffmpeg);
    assert_eq!(line(&facts).value, "ffmpeg and ffmpeg");
    facts.recording = Recording::Own(Encoder::Ffmpeg);
    assert_eq!(line(&facts).value, "a command of your own and ffmpeg");
    facts.recording = Recording::NoMicrophone;
    assert_eq!(line(&facts).value, "not offered");
    assert_eq!(line(&facts).level, Level::Note);
    assert!(line(&facts).hint.unwrap().contains("microphone"));
    facts.recording = Recording::NoRecorder;
    assert_eq!(line(&facts).level, Level::Missing);
    assert!(line(&facts).hint.unwrap().contains("pw-record"));
    facts.recording = Recording::NoEncoder;
    assert!(line(&facts).hint.unwrap().contains("opusenc"));
    facts.recording = Recording::OwnMissing;
    assert!(line(&facts).hint.unwrap().contains("audio_recorder"));

    // The choice is told apart without the command being kept.
    let bin = std::env::temp_dir().join(format!(
        "matrix-rat-doctor-recording-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["secret-recorder", "ffmpeg", "arecord"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(bin.join(name), "").unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let microphone = Seen {
        alsa_capture: true,
        ..Seen::default()
    };
    let env = |seen: &Seen, ssh: bool| Env {
        path: Some(bin.clone().into_os_string()),
        home: None,
        seen: *seen,
        ssh,
    };
    let found =
        |setting: &str, seen: &Seen| Recording::from_choice(&choose(setting, &env(seen, false)));
    // Over SSH nothing is recorded by itself; a command of the user's own is.
    facts.recording = Recording::from_choice(&choose("auto", &env(&microphone, true)));
    assert_eq!(facts.recording, Recording::OverSsh);
    assert_eq!(line(&facts).value, "not offered");
    assert_eq!(line(&facts).level, Level::Note);
    assert!(line(&facts).hint.unwrap().contains("SSH"));
    assert_eq!(
        Recording::from_choice(&choose("secret-recorder", &env(&microphone, true))),
        Recording::Own(Encoder::Ffmpeg)
    );
    let own = found("secret-recorder --device /home/alice/mic", &Seen::default());
    assert_eq!(own, Recording::Own(Encoder::Ffmpeg));
    facts.recording = own;
    let shown = format!("{:?} {:?}", line(&facts), facts.recording);
    assert!(
        !shown.contains("secret") && !shown.contains("alice"),
        "{shown}"
    );
    assert_eq!(
        found("auto", &microphone),
        Recording::Known(Capture::Arecord, Encoder::Ffmpeg)
    );
    assert_eq!(found("auto", &Seen::default()), Recording::NoMicrophone);
    assert_eq!(
        found("no-such-recorder-x", &microphone),
        Recording::OwnMissing
    );
    assert_eq!(found("'open", &microphone), Recording::OwnMissing);
    // Without arecord, ffmpeg records from ALSA; without both, nothing does.
    std::fs::remove_file(bin.join("arecord")).unwrap();
    assert_eq!(
        found("auto", &microphone),
        Recording::Known(Capture::FfmpegAlsa, Encoder::Ffmpeg)
    );
    std::fs::remove_file(bin.join("ffmpeg")).unwrap();
    assert_eq!(found("auto", &microphone), Recording::NoRecorder);
    assert_eq!(found("secret-recorder", &microphone), Recording::NoEncoder);
    std::fs::remove_dir_all(&bin).unwrap();
}

#[test]
fn the_summary_line_says_whether_catching_up_works_and_never_the_users_command() {
    let line = |facts: &Facts| {
        Report::new(facts)
            .sections
            .iter()
            .flat_map(|section| section.lines.clone())
            .find(|line| line.label == "Catching up on a room")
            .unwrap()
    };
    let mut facts = sample();
    assert_eq!(line(&facts).value, "a command of your own");
    assert_eq!(line(&facts).level, Level::Fine);
    facts.summary = Summary::NotSet;
    assert_eq!(line(&facts).value, "not offered");
    assert_eq!(line(&facts).level, Level::Note);
    facts.summary = Summary::Missing;
    assert_eq!(line(&facts).level, Level::Missing);
    assert!(line(&facts).hint.unwrap().contains("summary_command"));
    assert_eq!(
        Summary::from_choice(&crate::catchup::choose("", None, None)),
        Summary::NotSet
    );
    assert_eq!(
        Summary::from_choice(&crate::catchup::choose(
            "no-such-program-x --key=1",
            None,
            None
        )),
        Summary::Missing
    );
}

#[test]
fn what_is_missing_is_marked_and_says_what_to_install() {
    let mut facts = kitty_desktop();
    facts.wl_paste = false;
    facts.opener = false;
    facts.key_problems = 2;
    facts.ignored_settings = vec!["mouse".to_owned()];
    let report = Report::new(&facts);
    assert_eq!(report.missing(), 4, "{}", report.as_text());
    assert_eq!(
        line(&report, "Pasting a picture").hint.as_deref(),
        Some("install wl-clipboard")
    );
    assert!(
        report
            .as_text()
            .contains("! Settings in the config: not understood: mouse")
    );
    // What a wrong value does is said, also of the one setting that is on then.
    let hint = |settings: &[&str]| {
        let mut facts = kitty_desktop();
        facts.ignored_settings = settings.iter().map(|&name| name.to_owned()).collect();
        line(&Report::new(&facts), "Settings in the config")
            .hint
            .clone()
    };
    assert_eq!(
        hint(&["mouse"]).as_deref(),
        Some("they keep their defaults")
    );
    assert_eq!(
        hint(&["remove_picture_metadata"]).as_deref(),
        Some("it counts as on")
    );
    assert_eq!(
        hint(&["mouse", "remove_picture_metadata"]).as_deref(),
        Some("they keep their defaults, but remove_picture_metadata counts as on")
    );
    // X11 only, with its tool.
    facts.wayland = false;
    facts.x11 = true;
    facts.xclip = true;
    assert_eq!(
        line(&Report::new(&facts), "Pasting a picture").value,
        "xclip"
    );
}

#[test]
fn over_ssh_notifications_go_through_the_terminal_and_say_so() {
    let mut facts = kitty_desktop();
    facts.ssh = true;
    let report = Report::new(&facts);
    let notifications = line(&report, "Notifications");
    assert_eq!(notifications.value, "through the terminal");
    assert!(notifications.hint.as_deref().unwrap().contains("SSH"));
    // Asked for by name without a bus: that cannot work.
    facts.ssh = false;
    facts.session_bus = false;
    facts.notifications = NotifyMode::Desktop;
    assert_eq!(
        line(&Report::new(&facts), "Notifications").level,
        Level::Missing
    );
}

#[test]
fn the_secret_store_is_named_by_its_setting() {
    let mut facts = kitty_desktop();
    for (mode, name) in [
        (SecretStoreMode::File, "secret_store = file"),
        (SecretStoreMode::Keyring, "secret_store = keyring"),
        (SecretStoreMode::Auto, "secret_store = auto"),
    ] {
        facts.secret_store = mode;
        let report = Report::new(&facts);
        let value = &line(&report, "Store key kept").value;
        assert!(value.contains(name), "{value}");
    }
}
