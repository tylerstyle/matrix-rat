//! The tests of `doctor.rs`: what each section of the report says.

use super::*;
use crate::config::Config;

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

fn kitty_desktop() -> Facts {
    sample()
}

fn line<'a>(report: &'a Report, label: &str) -> &'a Line {
    report
        .sections
        .iter()
        .flat_map(|section| &section.lines)
        .find(|line| line.label == label)
        .unwrap_or_else(|| panic!("no line {label}"))
}

fn has_line(report: &Report, label: &str) -> bool {
    report
        .sections
        .iter()
        .flat_map(|section| &section.lines)
        .any(|line| line.label == label)
}

#[test]
fn a_well_equipped_desktop_has_nothing_missing() {
    let report = Report::new(&kitty_desktop());
    assert_eq!(report.missing(), 0, "{}", report.as_text());
    assert_eq!(
        line(&report, "Shown as").value,
        "real pictures (kitty graphics)"
    );
    assert_eq!(line(&report, "Notifications").value, "desktop service");
    assert_eq!(line(&report, "TERM_PROGRAM").value, "not set");
    let text = report.as_text();
    assert!(
        text.starts_with("Terminal\n  matrix-rat: 1.2.3\n"),
        "{text}"
    );
    assert!(text.contains("\n\nPictures\n"), "{text}");
}

#[test]
fn blocks_say_why() {
    let mut facts = kitty_desktop();
    facts.graphics = Some(Graphics::halfblocks());
    let why = |facts: &Facts| line(&Report::new(facts), "Shown as").hint.clone().unwrap();
    assert!(why(&facts).contains("did not offer"));
    facts.placeholders_broken = true;
    assert!(why(&facts).contains("not reliable"));
    facts.multiplexer = true;
    assert!(why(&facts).contains("tmux"));
    facts.image_mode = ImageMode::Halfblocks;
    assert!(why(&facts).contains("settings"));
    facts.image_mode = ImageMode::Off;
    facts.graphics = Some(Graphics::off());
    let report = Report::new(&facts);
    assert_eq!(line(&report, "Shown as").value, "not shown");
    // No pictures, no cell size to speak of.
    assert!(!has_line(&report, "Cell size"));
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
fn a_config_that_is_not_toml_is_named_and_its_keys_are_not_counted() {
    let mut facts = kitty_desktop();
    facts.config_broken = true;
    let report = Report::new(&facts);
    assert_eq!(report.missing(), 1, "{}", report.as_text());
    assert_eq!(
        line(&report, "Settings in the config").value,
        "the file is not valid TOML"
    );
    assert!(!has_line(&report, "Key bindings in the config"));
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
fn whether_big_emoji_are_drawn_is_said_and_why_not() {
    let mut facts = kitty_desktop();
    facts.text_sizing = Some(true);
    let report = Report::new(&facts);
    assert_eq!(
        line(&report, "Big emoji").value,
        "drawn (kitty's text sizing)"
    );
    // Not in this terminal: a note, nothing is missing for it.
    facts.text_sizing = Some(false);
    facts.multiplexer = false;
    let report = Report::new(&facts);
    let sizing = line(&report, "Big emoji");
    assert_eq!(
        (sizing.value.as_str(), sizing.level),
        ("not drawn", Level::Note)
    );
    assert!(sizing.hint.as_deref().unwrap().contains("this terminal"));
    facts.multiplexer = true;
    let report = Report::new(&facts);
    let sizing = line(&report, "Big emoji");
    assert!(sizing.hint.as_deref().unwrap().contains("tmux"));
    // The page draws them in the browser.
    facts.platform = Platform::Browser;
    assert!(!has_line(&Report::new(&facts), "Big emoji"));
}

#[test]
fn whether_gifs_play_is_said_where_real_pictures_are_shown() {
    let mut facts = kitty_desktop();
    let kitty = |animate| crate::images::Graphics {
        protocol: Some(crate::images::Protocol::Kitty {
            compress: true,
            animate,
        }),
        font: (9, 18),
    };
    facts.graphics = Some(kitty(true));
    assert_eq!(line(&Report::new(&facts), "GIFs").value, "play in the chat");
    // An older Ghostty, or WezTerm.
    facts.graphics = Some(kitty(false));
    let report = Report::new(&facts);
    let gifs = line(&report, "GIFs");
    assert_eq!(
        (gifs.value.as_str(), gifs.level),
        ("stand still", Level::Note)
    );
    assert!(gifs.hint.as_deref().unwrap().contains("Ghostty 1.4"));
    // Half blocks have a line that says why.
    facts.graphics = Some(crate::images::Graphics::halfblocks());
    assert!(!has_line(&Report::new(&facts), "GIFs"));
}

#[test]
fn what_the_terminal_was_not_asked_says_so() {
    let mut facts = kitty_desktop();
    facts.size = None;
    facts.keyboard_enhanced = None;
    facts.text_sizing = None;
    facts.graphics = None;
    facts.focus_reports = None;
    let report = Report::new(&facts);
    assert_eq!(line(&report, "Keyboard").value, "not asked");
    assert_eq!(line(&report, "Big emoji").value, "not asked");
    assert_eq!(line(&report, "Shown as").value, "not asked");
    assert_eq!(line(&report, "Size").value, "not known");
    assert!(!has_line(&report, "Cell size"));
    assert!(!has_line(&report, "Window focus reports"));
    // Nothing is missing for that: it was only not looked at.
    assert_eq!(report.missing(), 0);
}

#[test]
fn a_basic_keyboard_is_told_with_the_keys_that_are_bound() {
    for (keys, says) in [
        (
            "",
            "Shift-Enter cannot be told from Enter here; Alt-Enter makes a new line",
        ),
        (
            "newline = [\"ctrl-n\", \"shift-enter\"]",
            "Shift-Enter cannot be told from Enter here; Ctrl-N makes a new line",
        ),
        (
            "newline = \"shift-enter\"",
            "Shift-Enter cannot be told from Enter here; Line break in the command palette \
             makes a new line",
        ),
        (
            "newline = \"ctrl-n\"",
            "Enter with Shift or Ctrl comes as Enter here; Ctrl-N makes a new line",
        ),
        // The other way round it is the sending that takes a key which is not told.
        (
            "newline = \"enter\"\nsend = \"ctrl-enter\"",
            "Ctrl-Enter cannot be told from Enter here; Enter makes a new line",
        ),
        // With Alt it comes as something else, and what sends just as Enter loses nothing.
        (
            "newline = [\"alt-shift-enter\", \"f9\"]\nsend = [\"enter\", \"ctrl-enter\"]",
            "Enter with Shift or Ctrl comes as Enter here; F9 makes a new line",
        ),
    ] {
        let config = Config::parse(&format!("[keys.composer]\n{keys}\n")).unwrap();
        let (keymap, problems) = Keymap::from_config(&config);
        assert!(problems.is_empty(), "{keys}: {problems:?}");
        let mut facts = kitty_desktop();
        facts.enter_here = enter_here(&keymap);
        facts.keyboard_enhanced = Some(false);
        let report = Report::new(&facts);
        let keyboard = line(&report, "Keyboard");
        assert_eq!(keyboard.hint.as_deref(), Some(says), "{keys}");
        assert_eq!(keyboard.level, Level::Note);
    }
}

#[test]
fn values_from_the_environment_are_cleaned_and_cut() {
    let mut facts = kitty_desktop();
    facts.term = format!("evil\x1b[31m{}", "x".repeat(100));
    let report = Report::new(&facts);
    let term = &line(&report, "TERM").value;
    assert!(
        !term.contains('\x1b') && term.chars().count() <= 41,
        "{term}"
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

#[test]
fn actions_that_lost_their_key_are_listed_and_those_without_one_by_design_are_not() {
    let keymap = Keymap::default();
    assert_eq!(unbound(&keymap), Vec::<&str>::new());
    // `mark_all_read` has no key in the preset: not worth naming. `reply` lost its.
    let config =
        Config::parse("[keys.timeline]\nreply = \"none\"\n[keys.global]\nsearch = []\n").unwrap();
    let (keymap, problems) = Keymap::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");
    let lost = unbound(&keymap);
    assert_eq!(lost, ["Find in this room", "Reply to selected message"]);
    let mut facts = kitty_desktop();
    facts.unbound = lost;
    let report = Report::new(&facts);
    let without = line(&report, "Without a key");
    assert_eq!(without.level, Level::Note);
    assert!(without.value.contains("Reply to selected message"));
}

#[test]
fn the_popup_scrolls_and_its_debug_output_quotes_nothing() {
    let mut facts = kitty_desktop();
    facts.term = "private-terminal-name".to_owned();
    let mut popup = Popup::new(&facts);
    popup.lines.wheel(-3);
    assert_eq!(popup.lines.scroll, 0);
    popup.lines.wheel(5);
    assert_eq!(popup.lines.scroll, 5);
    let debug = format!("{popup:?}");
    assert!(!debug.contains("private"), "{debug}");
}

// --- The caches (docs/developers/WEB-PHASE-3.md, B4) -----------------------------------------

fn with_caches(platform: Platform, caches: Caches) -> Report {
    let mut facts = sample();
    facts.platform = platform;
    facts.caches = Some(caches);
    Report::new(&facts)
}

fn lines_of<'a>(report: &'a Report, title: &str) -> &'a [Line] {
    &report
        .sections
        .iter()
        .find(|section| section.title == title)
        .unwrap_or_else(|| panic!("no section {title}"))
        .lines
}

fn value_of(report: &Report, label: &str) -> String {
    line(report, label).value.clone()
}

const NONE: Caches = Caches {
    stores: None,
    media: None,
    browser_origin: None,
};

#[test]
fn nothing_measured_has_no_caches_section_and_the_command_line_stays_as_it_was() {
    let report = Report::new(&sample());
    assert!(report.sections.iter().all(|s| s.title != "Caches"));
    let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
    assert_eq!(
        titles,
        ["Terminal", "Pictures", "Desktop", "Keys and config"]
    );
    // A measurement that was not asked for adds nothing either.
    let report = with_caches(Platform::Terminal, NONE);
    assert!(lines_of(&report, "Caches").is_empty());
}

#[test]
fn the_terminal_shows_all_five_sizes_and_their_total() {
    let sizes = StoreSizes {
        state: Some(2_400_000),
        crypto: Some(180_000),
        event_cache: Some(15_000_000),
        media: Some(1_200_000_000),
        search_index: Some(90_000),
    };
    let report = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Ready(sizes)),
            ..NONE
        },
    );
    let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
    assert_eq!(
        titles,
        [
            "Terminal",
            "Pictures",
            "Desktop",
            "Caches",
            "Keys and config"
        ]
    );
    assert_eq!(value_of(&report, "State"), "2.4 MB");
    assert_eq!(value_of(&report, "Crypto"), "180 kB");
    assert_eq!(value_of(&report, "Event cache"), "15 MB");
    assert_eq!(value_of(&report, "Media cache"), "1.2 GB");
    assert_eq!(value_of(&report, "Search index"), "90 kB");
    assert_eq!(value_of(&report, "Total"), "1.2 GB");
    assert_eq!(report.missing(), 0);
}

#[test]
fn a_size_the_store_did_not_report_is_not_a_zero() {
    let sizes = StoreSizes {
        state: Some(5_000),
        crypto: Some(6_000),
        event_cache: None,
        media: Some(7_000),
        search_index: None,
    };
    let report = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Ready(sizes)),
            ..NONE
        },
    );
    assert_eq!(value_of(&report, "Event cache"), "not available");
    assert_eq!(value_of(&report, "Search index"), "not available");
    assert_eq!(line(&report, "Event cache").level, Level::Note);
    assert!(
        report
            .sections
            .iter()
            .flat_map(|s| &s.lines)
            .all(|l| l.label != "Total")
    );
    assert!(!report.as_text().contains("0 B"), "{}", report.as_text());
    assert_eq!(report.missing(), 0);
}

#[test]
fn a_measurement_under_way_or_lost_says_so() {
    let pending = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Pending),
            media: Some(Measure::Pending),
            browser_origin: None,
        },
    );
    assert_eq!(value_of(&pending, "Stores"), "measuring…");
    assert_eq!(value_of(&pending, "Cached media"), "measuring…");
    let lost = with_caches(
        Platform::Terminal,
        Caches {
            stores: Some(Measure::Unavailable),
            media: Some(Measure::Unavailable),
            browser_origin: None,
        },
    );
    assert_eq!(value_of(&lost, "Stores"), "not available");
    assert_eq!(value_of(&lost, "Cached media"), "not available");
    assert_eq!(lost.missing(), 0);
    // In the browser the stores' line is the media cache's.
    let browser = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Pending),
            ..NONE
        },
    );
    assert_eq!(value_of(&browser, "Media cache"), "measuring…");
}

#[test]
fn the_browser_shows_the_media_cache_and_says_what_it_cannot_measure() {
    let sizes = StoreSizes {
        media: Some(3_400_000),
        ..StoreSizes::default()
    };
    let report = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Ready(sizes)),
            ..NONE
        },
    );
    let titles: Vec<_> = report.sections.iter().map(|s| s.title).collect();
    assert_eq!(titles, ["Browser", "Caches", "Keys and config"]);
    assert_eq!(value_of(&report, "Media cache"), "3.4 MB");
    let other = line(&report, "Other stores");
    assert_eq!(other.value, "cannot be measured here");
    let hint = other.hint.as_deref().unwrap();
    assert!(hint.contains("state, crypto and event cache"), "{hint}");
    let text = report.as_text();
    assert!(!text.contains("0 B"), "{text}");
    assert!(
        report
            .sections
            .iter()
            .flat_map(|s| &s.lines)
            .all(|l| l.label != "State")
    );
    assert_eq!(report.missing(), 0);
    // No media size either: said, not zero.
    let report = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Ready(StoreSizes::default())),
            ..NONE
        },
    );
    assert_eq!(value_of(&report, "Media cache"), "not available");
    // N4: browser doctor surfaces video playback and voice recording capabilities
    // without reporting any missing desktop tool.
    let mut cap_facts = Facts::nothing_here();
    cap_facts.browser_video = Some(
        crate::video::Formats::default()
            .with(crate::video::Format::Mp4, true)
            .with(crate::video::Format::Webm, true),
    );
    cap_facts.browser_voice = BrowserVoice::Off;
    let cap_report = Report::new(&cap_facts);
    assert_eq!(value_of(&cap_report, "Videos"), "in the page (MP4, WebM)");
    assert_eq!(value_of(&cap_report, "Voice recording"), "off");
    assert_eq!(cap_report.missing(), 0);
    cap_facts.browser_voice = BrowserVoice::On;
    assert_eq!(
        value_of(&Report::new(&cap_facts), "Voice recording"),
        "on (WebM/Opus -> Ogg/Opus)"
    );
    cap_facts.browser_video = Some(crate::video::Formats::default());
    cap_facts.browser_voice = BrowserVoice::Unsupported;
    let unsup_report = Report::new(&cap_facts);
    assert_eq!(value_of(&unsup_report, "Videos"), "not available");
    assert_eq!(value_of(&unsup_report, "Voice recording"), "not available");
    assert_eq!(unsup_report.missing(), 0);
    // Notifications when closed: a line in the browser only where the app gives
    // one, with what to do or why not.
    assert!(
        unsup_report
            .sections
            .iter()
            .flat_map(|section| &section.lines)
            .all(|line| line.label != "Notifications when closed")
    );
    cap_facts.browser_push = Some(BrowserPush {
        value: "not offered",
        hint: Some("your server offers no push for this app"),
    });
    let push_report = Report::new(&cap_facts);
    let push = line(&push_report, "Notifications when closed");
    assert_eq!(push.value, "not offered");
    assert_eq!(
        push.hint.as_deref(),
        Some("your server offers no push for this app")
    );
    assert_eq!(push_report.missing(), 0);
    cap_facts.browser_push = Some(BrowserPush {
        value: "on",
        hint: None,
    });
    let push_report = Report::new(&cap_facts);
    assert_eq!(
        line(&push_report, "Notifications when closed").level,
        Level::Fine
    );
    // A store that does tell its size is shown, and not named as unmeasured.
    let report = with_caches(
        Platform::Browser,
        Caches {
            stores: Some(Measure::Ready(StoreSizes {
                state: Some(1_500),
                media: Some(0),
                ..StoreSizes::default()
            })),
            ..NONE
        },
    );
    assert_eq!(value_of(&report, "State"), "1.5 kB");
    assert_eq!(value_of(&report, "Media cache"), "0 B");
    assert!(
        line(&report, "Other stores")
            .hint
            .as_deref()
            .unwrap()
            .contains("crypto and event cache")
    );
}

#[test]
fn the_sites_storage_is_the_browsers_estimate() {
    let site = |origin| {
        value_of(
            &with_caches(
                Platform::Browser,
                Caches {
                    browser_origin: Some(origin),
                    ..NONE
                },
            ),
            "Site storage",
        )
    };
    let estimate = |usage, quota| Measure::Ready(StorageEstimate { usage, quota });
    assert_eq!(site(Measure::Pending), "measuring…");
    assert_eq!(site(Measure::Unavailable), "not available");
    assert_eq!(site(estimate(None, None)), "not available");
    assert_eq!(
        site(estimate(Some(25_000_000), Some(60_000_000_000))),
        "25 MB of 60 GB"
    );
    assert_eq!(site(estimate(Some(1_200), None)), "1.2 kB used");
    assert_eq!(site(estimate(None, Some(2_000_000))), "up to 2.0 MB");
}

#[test]
fn the_cached_media_says_how_many_and_how_big_without_a_name() {
    let media = |metrics| {
        line(
            &with_caches(
                Platform::Terminal,
                Caches {
                    media: Some(Measure::Ready(metrics)),
                    ..NONE
                },
            ),
            "Cached media",
        )
        .clone()
    };
    let none = media(MediaCacheMetrics::default());
    assert_eq!(none.value, "0 B (0 items)");
    assert_eq!(none.hint, None);
    let one = media(MediaCacheMetrics {
        total_count: 1,
        total_size: 42_000,
        images: MediaKindUsage {
            count: 1,
            size: 42_000,
        },
        ..MediaCacheMetrics::default()
    });
    assert_eq!(one.value, "42 kB (1 item)");
    assert_eq!(one.hint.as_deref(), Some("1 image (42 kB)"));
    let many = media(MediaCacheMetrics {
        total_count: 12,
        total_size: 1_400_000,
        images: MediaKindUsage {
            count: 9,
            size: 900_000,
        },
        videos: MediaKindUsage {
            count: 1,
            size: 400_000,
        },
        audio: MediaKindUsage::default(),
        files: MediaKindUsage {
            count: 2,
            size: 100_000,
        },
    });
    assert_eq!(many.value, "1.4 MB (12 items)");
    assert_eq!(
        many.hint.as_deref(),
        Some("9 images (900 kB), 1 video (400 kB), 2 files (100 kB)")
    );
}

#[test]
fn the_caches_leave_nothing_private_in_debug_output() {
    let caches = Caches {
        stores: Some(Measure::Ready(StoreSizes {
            state: Some(1),
            crypto: Some(2),
            event_cache: None,
            media: Some(4),
            search_index: None,
        })),
        media: Some(Measure::Ready(MediaCacheMetrics::default())),
        browser_origin: Some(Measure::Pending),
    };
    let mut facts = kitty_desktop();
    facts.term = "private-terminal-name".to_owned();
    facts.caches = Some(caches);
    let popup = Popup::with_generation(facts, 3);
    let shown = format!("{caches:?} {popup:?}");
    assert!(!shown.contains("private"), "{shown}");
    assert!(shown.contains("generation: 3"), "{shown}");
    // A measurement that arrives is put in and the report made again.
    let mut popup = popup;
    popup.update_caches(|c| c.browser_origin = Some(Measure::Unavailable));
    assert_eq!(value_of(&popup.report, "Site storage"), "not available");
}

#[test]
fn doctor_report_includes_preview_commit_when_present() {
    let mut facts = Facts::nothing_here();
    facts.preview = Some("1a2b3c4".to_owned());
    let text = Report::new(&facts).as_text();
    assert!(
        text.contains(&format!("matrix-rat: {} · preview 1a2b3c4", facts.version)),
        "{text}"
    );
}
