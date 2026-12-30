mod in_the_browser;
mod leaving;
mod recorder;
mod recording;
mod waiting_note;

use std::path::PathBuf;

use super::*;
use crate::action::Action;
use crate::audio::recorder::{Env, NoRecorder, Seen, Tool};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

/// Whether a recording was begun; it is given up again.
fn began(app: &mut App) -> bool {
    let began = app.take_record_start().is_some();
    app.cancel_recording();
    began
}

/// The task of the recording that runs says `event`.
fn update(app: &mut App, event: RecordEvent) {
    let id = app.audio.next_id;
    app.on_recording(RecordUpdate { id, event });
}

/// The recording ends well: its file is in `dir`.
fn done(app: &mut App, dir: &Bin, secs: u64) -> PathBuf {
    let file = TempAudio::voice(&dir.0, b"OggS and so on").unwrap();
    let path = file.path().to_owned();
    update(
        app,
        RecordEvent::Done(Recording::from_file(
            file,
            Duration::from_secs(secs),
            vec![100, 1024, 3],
            28_000,
            false,
            false,
        )),
    );
    path
}

/// The recording is under way: its request, as the event loop would take it.
fn recording(app: &mut App) -> RecordRequest {
    let request = app.take_record_start().expect("a recording to start");
    update(app, RecordEvent::Started);
    request
}

fn told(request: &mut RecordRequest) -> Option<RecordControl> {
    request.control.try_recv().ok()
}

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn tool(name: &str) -> Tool {
    Tool::new(PathBuf::from(format!("/nonexistent/{name}")), Vec::new())
}

fn offered() -> App {
    let mut app = App::demo();
    app.set_test_recorder(tool("capture"), tool("encoder"));
    // Never written to: the tests that keep a recording bring a folder.
    app.audio.dir = Some(PathBuf::from("/nonexistent/matrix-rat-voice"));
    app
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

fn screen(app: &mut App, width: u16) -> String {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

fn alt_m() -> InputEvent {
    InputEvent::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT))
}

/// A folder of programs that are never run, removed at the end.
struct Bin(PathBuf);

impl Bin {
    fn new(name: &str, programs: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-voice-{name}-{}-{}",
            std::process::id(),
            crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = Self(dir);
        for program in programs {
            bin.add(program);
        }
        bin
    }

    fn add(&self, program: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.0.join(program);
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A machine with these programs, a device that records and nothing else.
    fn env(&self) -> Env {
        Env {
            path: Some(self.0.clone().into_os_string()),
            home: None,
            seen: Seen {
                alsa_capture: true,
                ..Seen::default()
            },
            ssh: false,
        }
    }
}

impl Drop for Bin {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_test_app_offers_no_recording_whatever_the_machine_has() {
    let config = crate::config::Config::default();
    let mut app = App::new(&config, PathBuf::from("/nonexistent/themes"), None);
    assert_eq!(app.recording_refused(), Some(NoRecorder::NoMicrophone));
    assert_eq!(app.mic_button(), Mic::Hidden);
    // Looking again finds the empty machine of the tests, not the real one.
    app.set_audio_recorder("auto");
    assert_eq!(app.recording_refused(), Some(NoRecorder::NoMicrophone));
    assert_eq!(App::demo().mic_button(), Mic::Hidden);
    assert_eq!(offered().mic_button(), Mic::Idle);
}

#[test]
fn debug_output_names_no_folder_file_or_conversation() {
    let dir = Bin::new("debug", &[]);
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let _path = done(&mut app, &dir, 3);
    app.perform(Action::RecordVoice);
    let request = recording(&mut app);
    let shown = format!("{:?} {:?} {request:?}", app.audio, app.attach);
    let room = app.attach_scope().unwrap().0;
    for private in ["matrix-rat-voice", "voice-", room.as_str(), "nonexistent"] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
    assert!(shown.contains("voices: 1"), "{shown}");
}
