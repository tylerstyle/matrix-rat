//! Whether this machine can record at all: the programs that are looked for, the setting that names
//! another one, and the reason that is said where there is none.

use std::path::PathBuf;

use super::{Bin, began, offered, toast, tool};
use crate::action::Action;
use crate::app::{App, ComposeMode};
use crate::audio::recorder::{Env, NoRecorder, Seen};
use crate::ui::Mic;

#[test]
fn recording_is_refused_with_its_own_reason() {
    let mut app = App::demo();
    app.perform(Action::RecordVoice);
    assert_eq!(toast(&app), NoRecorder::NoMicrophone.message());
    assert!(toast(&app).contains("audio_recorder"));

    // While editing: said in words about recording, not about files.
    let mut app = offered();
    app.compose_mode = ComposeMode::Edit(0);
    app.perform(Action::RecordVoice);
    assert_eq!(
        toast(&app),
        "Finish editing before recording a voice message"
    );
    // That comes first, also where nothing records.
    let mut app = App::demo();
    app.compose_mode = ComposeMode::Edit(0);
    app.perform(Action::RecordVoice);
    assert!(toast(&app).starts_with("Finish editing"));
}

#[test]
fn a_refused_recording_looks_at_the_machine_again() {
    let bin = Bin::new("again", &["arecord"]);
    let mut app = App::demo();
    app.set_recorder_env(bin.env());
    // Set by the event loop: there is somewhere to keep a recording.
    app.audio.dir = Some(PathBuf::from("/nonexistent/matrix-rat-voice"));
    app.perform(Action::RecordVoice);
    assert_eq!(toast(&app), "No Opus encoder found (opusenc or ffmpeg)");
    assert_eq!(app.mic_button(), Mic::Hidden);
    // The encoder is installed meanwhile: the next try finds it, and from then
    // on the button is there.
    bin.add("opusenc");
    assert_eq!(app.mic_button(), Mic::Hidden);
    app.perform(Action::RecordVoice);
    assert!(began(&mut app));
    assert_eq!(app.mic_button(), Mic::Idle);
    assert_eq!(app.audio.recorder_setting_text(), "auto: arecord + opusenc");
    // What is offered is not looked up again on every key.
    std::fs::remove_file(bin.0.join("arecord")).unwrap();
    app.perform(Action::RecordVoice);
    assert!(began(&mut app));
}

#[test]
fn over_ssh_recording_is_refused_as_playing_is_unless_the_user_names_a_recorder() {
    let bin = Bin::new("ssh", &["arecord", "ffmpeg"]);
    let mut app = App::demo();
    app.set_recorder_env(bin.env());
    app.set_audio_recorder("auto");
    assert_eq!(app.mic_button(), Mic::Idle);

    // The far machine has a microphone and all the programs.
    app.audio.ssh = true;
    app.set_audio_recorder("auto");
    assert_eq!(app.recording_refused(), Some(NoRecorder::OverSsh));
    assert_eq!(toast(&app), NoRecorder::OverSsh.message());
    assert_eq!(app.audio.recorder_setting_text(), "auto: not over SSH");
    assert_eq!(app.mic_button(), Mic::Hidden);
    assert_eq!(app.recording_found(), crate::doctor::Recording::OverSsh);
    // Asking again changes nothing.
    app.perform(Action::RecordVoice);
    assert_eq!(toast(&app), NoRecorder::OverSsh.message());
    // In the palette it is greyed with that reason.
    assert_eq!(app.palette_context().record_refused, Some("not over SSH"));

    // A command of the user's own says they mean it.
    app.set_audio_recorder("arecord -q -t raw -f S16_LE -r 48000 -c 1");
    assert_eq!(app.recording_refused(), None);
    assert_eq!(app.mic_button(), Mic::Idle);
    assert_eq!(
        app.recording_found(),
        crate::doctor::Recording::Own(crate::audio::recorder::Encoder::Ffmpeg)
    );
}

#[test]
fn the_recorder_setting_names_a_command_of_the_users() {
    let bin = Bin::new("setting", &["my-recorder", "ffmpeg"]);
    let mut app = App::demo();
    assert_eq!(
        app.audio.recorder_setting_text(),
        "auto: no microphone found"
    );
    // No microphone is seen on this machine: with a command that is not asked.
    app.set_recorder_env(Env {
        seen: Seen::default(),
        ..bin.env()
    });
    let command = format!("{} --raw", bin.0.join("my-recorder").display());
    app.set_audio_recorder(&command);
    assert_eq!(app.audio.recorder_setting_text(), command);
    assert_eq!(
        toast(&app),
        "Voice messages are recorded with my-recorder + ffmpeg"
    );
    assert_eq!(app.mic_button(), Mic::Idle);
    // Found on the path as well.
    app.set_audio_recorder("  my-recorder  ");
    assert_eq!(app.audio.recorder_setting, "my-recorder");
    assert_eq!(app.recording_refused(), None);

    app.set_audio_recorder("no-such-recorder-anywhere-really");
    assert_eq!(
        app.audio.recorder_setting_text(),
        "no-such-recorder-anywhere-really (not found)"
    );
    assert_eq!(
        toast(&app),
        "The recorder named in the settings was not found"
    );
    assert_eq!(app.mic_button(), Mic::Hidden);
    // A quote left open is not "not found".
    app.set_audio_recorder("my-recorder 'open");
    assert_eq!(
        app.audio.recorder_setting_text(),
        "my-recorder 'open (could not be read)"
    );
    assert!(toast(&app).contains("quote"));
    // Without an encoder the command is there, and that is what is said.
    std::fs::remove_file(bin.0.join("ffmpeg")).unwrap();
    app.set_audio_recorder("my-recorder");
    assert_eq!(
        app.audio.recorder_setting_text(),
        "my-recorder (no Opus encoder found)"
    );
    app.set_audio_recorder("  ");
    assert_eq!(app.audio.recorder_setting, "auto");
    assert_eq!(app.recording_refused(), Some(NoRecorder::NoMicrophone));

    let mut app = offered();
    assert_eq!(app.audio.recorder_setting_text(), "auto: capture + encoder");
    // Debug output names neither the setting nor the programs nor the folders.
    app.audio.recorder_setting = "/home/alice/bin/secret-recorder".to_owned();
    app.set_recorder_env(Env {
        path: Some("/home/alice/secret-bin".into()),
        ..Env::default()
    });
    app.set_test_recorder(tool("secret-capture"), tool("secret-encoder"));
    let shown = format!("{app:?}");
    assert!(shown.contains("recorder_auto: false"), "{shown}");
    for private in ["secret-", "/home/alice"] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
}
