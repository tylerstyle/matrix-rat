//! An HEVC video attached in the terminal, converted to H.264 before it is sent (see
//! [`crate::transcode`] for why and how).
//!
//! A video attached by its path (dropped, pasted, `/upload`) is handed to the run loop
//! to be looked at (`attach.transcode_starts`); the job's answers come back to
//! [`App::on_transcode`], which a test can call with any of them. While the job runs,
//! the chip stays the user's file and shows how far the conversion got, and Enter sends
//! nothing in that conversation (the text and the files stay): the video is not sent as
//! it is by mistake, nor the others without it. One video is converted at a time; the
//! chip of one waiting for its turn says so. Once converted, the chip is the converted
//! file (its new name and size), a file of ours kept and removed as the pasted pictures
//! are; the user's file is still the one attached, should it be attached again.
//! Taking the chip off, a logout and quitting stop the job: ffmpeg is killed and its
//! file removed. When it fails, or the converted file would be larger than the server
//! takes (than what is tried, while that is not known), the user's file goes as it is.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tokio::sync::oneshot;

use super::App;
use super::attach::Scope;
use crate::transcode::{self, Found, Request, TempVideo};
#[cfg(any(not(target_family = "wasm"), test))]
use crate::transcode::{Converted, Event, Update};
use crate::upload::Chosen;
#[cfg(any(not(target_family = "wasm"), test))]
use crate::upload::{self, Source};

/// A video attached here that is being looked at or converted, for one chip.
pub(in crate::app) struct Conversion {
    /// Answers about another are dropped.
    id: u64,
    /// The conversation its chip waits in.
    scope: Scope,
    /// The user's own file, which the chip shows until the converted one takes its place.
    original: PathBuf,
    /// The chip's name, for what is said about it.
    name: String,
    /// The server's limit when the job started, `None` while not known: ffmpeg stops
    /// once its file would be larger than it (than [`crate::upload::FALLBACK_LIMIT`]
    /// while not known), whatever is learned meanwhile.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "read when the terminal's job reports: the browser converts nothing"
        )
    )]
    limit: Option<u64>,
    view: ConvertView,
    /// Dropped with this: the job stops.
    _stop: oneshot::Sender<()>,
}

/// Hand-written: the conversation is ids, the file the user's.
impl std::fmt::Debug for Conversion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conversion")
            .field("id", &self.id)
            .field("view", &self.view)
            .finish_non_exhaustive()
    }
}

impl Conversion {
    /// Its chip is among the files waiting in `pending`.
    pub(super) fn waits_in(&self, pending: &HashMap<Scope, Vec<Chosen>>) -> bool {
        pending
            .get(&self.scope)
            .is_some_and(|files| files.iter().any(|file| self.is(file)))
    }

    /// `file` is the chip this conversion is for.
    fn is(&self, file: &Chosen) -> bool {
        file.path() == Some(self.original.as_path())
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }
}

/// A converted video of ours, kept while a chip may show it, and the user's file it
/// was made of.
pub(in crate::app) struct Kept {
    file: TempVideo,
    original: PathBuf,
}

impl Kept {
    pub(super) fn path(&self) -> &Path {
        self.file.path()
    }

    /// `chip` shows this converted video, and `file` is the user's file it was made of:
    /// attaching `file` again would attach the same video twice.
    pub(super) fn made_of(&self, chip: &Chosen, file: &Chosen) -> bool {
        chip.path() == Some(self.path()) && file.path() == Some(self.original.as_path())
    }
}

/// What a chip shows of its video's conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertView {
    /// The video is read and ffmpeg looked for, a moment; the chip shows nothing yet
    /// (most videos are no HEVC, and stay as they are).
    Checking,
    /// It is HEVC, and waits for another video's conversion to end (one at a time).
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "set when the terminal's job reports: the browser converts nothing"
        )
    )]
    Waiting,
    /// ffmpeg runs: the share done, if the video's length is known.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            dead_code,
            reason = "set when the terminal's job reports: the browser converts nothing"
        )
    )]
    Converting(Option<u8>),
}

impl super::AttachState {
    /// What the chip of `file` in `scope` shows of its conversion, if one is on.
    pub fn conversion(&self, scope: Option<&Scope>, file: &Chosen) -> Option<ConvertView> {
        let scope = scope?;
        self.conversions
            .iter()
            .find(|conversion| conversion.scope == *scope && conversion.is(file))
            .map(|conversion| conversion.view)
    }
}

impl App {
    /// A file just attached in `scope` by its path (`name` is its chip's), in the
    /// terminal: if its name says MP4 or QuickTime, it is looked at in the background
    /// and converted if it is HEVC. Never in the browser, which has no ffmpeg: an HEVC
    /// video goes from there as it is (an iPhone's Safari hands over the original .mov,
    /// sent as an MP4 where only its brand says otherwise).
    pub(super) fn look_at_video(&mut self, scope: &Scope, path: PathBuf, name: String) {
        if self.platform.is_browser() || !transcode::worth_a_look(&name) {
            return;
        }
        let (stop, stopped) = oneshot::channel();
        self.attach.conversion_ids += 1;
        let id = self.attach.conversion_ids;
        self.attach.transcode_starts.push(Request {
            id,
            input: path.clone(),
            name: transcode::converted_name(&name),
            // What the server takes, or what is tried while that is not known: ffmpeg
            // stops once its file would be larger.
            limit: self.attach.limit.unwrap_or(crate::upload::FALLBACK_LIMIT),
            stop: stopped,
        });
        self.attach.conversions.push(Conversion {
            id,
            scope: scope.clone(),
            original: path,
            name,
            limit: self.attach.limit,
            view: ConvertView::Checking,
            _stop: stop,
        });
    }

    /// The looks at videos for the run loop to start.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_transcode_starts(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.attach.transcode_starts)
    }

    /// What a look at a video, or its conversion, says. An answer about one that was
    /// stopped meanwhile (its chip taken off, a logout) is dropped, and a converted
    /// file that came with it is removed with it.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn on_transcode(&mut self, update: Update) {
        if let Event::Found(found) = update.event {
            self.attach.video_found = Some(found);
            return;
        }
        let Some(at) = self
            .attach
            .conversions
            .iter()
            .position(|conversion| conversion.id == update.id)
        else {
            return;
        };
        self.dirty = true;
        match update.event {
            Event::Found(_) => {}
            Event::Waiting => self.attach.conversions[at].view = ConvertView::Waiting,
            Event::Progress(share) => {
                self.attach.conversions[at].view = ConvertView::Converting(share);
            }
            Event::Unchanged | Event::Stopped => {
                self.attach.conversions.remove(at);
            }
            Event::Failed => {
                let conversion = self.attach.conversions.remove(at);
                self.show_toast(format!(
                    "Could not convert {}; it goes as it is",
                    conversion.name
                ));
            }
            Event::TooLarge => {
                // ffmpeg stopped at the limit the job started with; the server may have
                // named another since, so the notice names the job's.
                let conversion = self.attach.conversions.remove(at);
                self.converted_too_large(&conversion, conversion.limit);
            }
            Event::Done(converted) => {
                let conversion = self.attach.conversions.remove(at);
                self.take_converted(conversion, converted);
            }
        }
    }

    /// The converted video takes the place of the user's file among the waiting ones,
    /// unless it would be larger than the server takes: then it is removed at once, and
    /// the user's file (taken under the limit) goes as it is, as when converting fails.
    /// (ffmpeg was stopped at the limit the app knew when it started; this one is the
    /// limit known now.)
    #[cfg(any(not(target_family = "wasm"), test))]
    fn take_converted(&mut self, conversion: Conversion, converted: Converted) {
        let Some(waiting) = self.attach.pending.get_mut(&conversion.scope) else {
            return;
        };
        let Some(index) = waiting.iter().position(|file| conversion.is(file)) else {
            return;
        };
        let chip = Chosen {
            source: Source::Path(converted.file.path().to_owned()),
            name: transcode::converted_name(&conversion.name),
            size: converted.size,
        };
        if upload::too_large(&chip.name, chip.size, self.attach.limit).is_some() {
            drop(converted);
            return self.converted_too_large(&conversion, self.attach.limit);
        }
        waiting[index] = chip;
        self.attach.converted.push(Kept {
            file: converted.file,
            original: conversion.original,
        });
    }

    /// Says that the video of `conversion` would be larger, converted, than can be
    /// sent, and that the user's file goes as it is. `limit` is the server's limit it
    /// was measured against (`None`: not known, and what is tried was): the one the
    /// job started with, or the one known now. A limit learned since is not the one
    /// meant, and is not named as if it were.
    #[cfg(any(not(target_family = "wasm"), test))]
    fn converted_too_large(&mut self, conversion: &Conversion, limit: Option<u64>) {
        use crate::images::human_size_down;
        let converted = transcode::converted_name(&conversion.name);
        // The limit rounded down: "larger than" it stays true.
        let than = match (limit, self.attach.limit) {
            (Some(limit), Some(now)) if limit == now => "the server takes".to_owned(),
            (Some(limit), _) => format!(
                "{} (the server's limit when the conversion started)",
                human_size_down(limit)
            ),
            (None, None) => format!(
                "{} (the server's limit is not known)",
                human_size_down(upload::FALLBACK_LIMIT)
            ),
            (None, Some(_)) => format!(
                "{} (the server's limit was not known when the conversion started)",
                human_size_down(upload::FALLBACK_LIMIT)
            ),
        };
        self.show_toast(format!(
            "{converted} would be larger than {than}; {} goes as it is",
            conversion.name
        ));
    }

    /// Enter while a video of the open conversation is being looked at or converted:
    /// nothing is sent, and the text and the files stay; says why. False where none is.
    pub(super) fn conversion_refuses_send(&mut self) -> bool {
        let Some(scope) = self.attach_scope() else {
            return false;
        };
        let Some(conversion) = self
            .attach
            .conversions
            .iter()
            .find(|conversion| conversion.scope == scope)
        else {
            return false;
        };
        let name = &conversion.name;
        let said = match conversion.view {
            ConvertView::Checking => format!("{name} is still being checked"),
            ConvertView::Waiting => format!("{name} is waiting to be converted"),
            ConvertView::Converting(Some(share)) => {
                format!("{name} is still being converted ({share}%)")
            }
            ConvertView::Converting(None) => format!("{name} is still being converted"),
        };
        self.show_toast(said);
        true
    }

    /// Stops every conversion, at the end: ffmpeg is killed, its files removed. The
    /// chips stay as they were.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn stop_conversions(&mut self) {
        self.attach.conversions.clear();
        self.attach.transcode_starts.clear();
    }

    /// For the doctor: what the last look for ffmpeg found; `None` before the first.
    pub(super) fn video_found(&self) -> Option<Found> {
        self.attach.video_found
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Pane;
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::model::{Room, RoomKind};
    use crate::transcode::TempVideo;
    use crate::upload::tests::Scratch;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Connected to a fake worker, with two rooms, the first one open.
    fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms = vec![
            Room::new("!a", "Alpha", RoomKind::Room),
            Room::new("!b", "Beta", RoomKind::Room),
        ];
        app.active = 0;
        (app, commands)
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    fn paths(app: &App) -> Vec<PathBuf> {
        app.attachments()
            .iter()
            .map(|file| file.path().expect("a file on disk").to_owned())
            .collect()
    }

    /// The paths of the files the commands sent so far ask to send.
    fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<Vec<PathBuf>> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::SendFiles { files, .. } = command {
                seen.push(
                    files
                        .iter()
                        .map(|file| file.source.path().expect("on disk").to_owned())
                        .collect(),
                );
            }
        }
        seen
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    /// The job of the one look the app asked for says `event`.
    fn says(app: &mut App, id: u64, event: Event) {
        app.on_transcode(Update { id, event });
    }

    /// Attaches `path` as if dropped on the terminal; the look it asked for.
    fn drop_file(app: &mut App, path: &Path) -> Request {
        app.on_event(InputEvent::Paste(path.display().to_string()));
        let [request] = app.take_transcode_starts().try_into().expect("one look");
        request
    }

    /// A converted video, as the job makes it, in `dir`.
    fn converted(dir: &Path, name: &str, bytes: &[u8]) -> Converted {
        let file = TempVideo::create(dir, name).unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        Converted {
            file,
            size: bytes.len() as u64,
        }
    }

    #[test]
    fn a_video_is_converted_and_enter_sends_the_converted_file() {
        let scratch = Scratch::new("app-convert");
        let original = scratch.file("IMG_0042.MOV", &[1; 3000]);
        let (mut app, mut commands) = connected();
        app.composer.set_text("look");
        let request = drop_file(&mut app, &original);
        assert_eq!(request.input, original);
        assert_eq!(request.name, "IMG_0042.mp4");
        assert_eq!(paths(&app), std::slice::from_ref(&original));

        // While it is looked at: the chip as ever, but Enter sends nothing yet.
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("📎 IMG_0042.MOV · 3.0 kB"), "{shown}");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "IMG_0042.MOV is still being checked");
        assert!(sent(&mut commands).is_empty());

        // Converting: the bar and the share on its chip; Enter says how far it is.
        says(
            &mut app,
            request.id,
            Event::Found(Found::Ready { tone_map: true }),
        );
        says(&mut app, request.id, Event::Progress(Some(0)));
        says(&mut app, request.id, Event::Progress(Some(42)));
        let shown = screen(&mut app, 80, 24);
        assert!(
            shown.contains("📎 IMG_0042.MOV  converting ▕████░░░░░░▏ 42%  ✕"),
            "{shown}"
        );
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "IMG_0042.MOV is still being converted (42%)");
        assert!(sent(&mut commands).is_empty());
        assert_eq!(app.composer.text(), "look");
        assert_eq!(paths(&app), std::slice::from_ref(&original));
        // In another room nothing is in the way.
        app.open_room(1);
        app.focus = Pane::Composer;
        app.toast = None;
        app.composer.set_text("elsewhere");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "");
        assert!(app.composer.is_empty());
        app.open_room(0);
        app.focus = Pane::Composer;

        // Done: the chip is the converted file, under its new name; Enter sends it.
        let done = converted(&scratch.0.join("run"), "IMG_0042.mp4", &[2; 2000]);
        let made = done.file.path().to_owned();
        says(&mut app, request.id, Event::Done(done));
        assert_eq!(paths(&app), std::slice::from_ref(&made));
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("📎 IMG_0042.mp4 · 2.0 kB"), "{shown}");
        assert!(!shown.contains("converting"), "{shown}");
        // The user's file dropped again: it is attached already, converted.
        app.on_event(InputEvent::Paste(original.display().to_string()));
        assert_eq!(toast(&app), "IMG_0042.MOV is already attached");
        assert_eq!(paths(&app), std::slice::from_ref(&made));
        assert!(app.take_transcode_starts().is_empty());
        app.composer.set_text("look");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands), [vec![made.clone()]]);
        assert!(app.attachments().is_empty() && app.composer.is_empty());
        // Kept until the worker has read it, then removed with its folder; the user's
        // own file stays where it was.
        assert!(made.exists());
        app.on_matrix(MatrixEvent::FilesSent(app.attach.last_send()));
        assert!(!made.exists() && !made.parent().unwrap().exists());
        assert!(original.exists());
        assert_eq!(app.video_found(), Some(Found::Ready { tone_map: true }));
    }

    #[test]
    fn taking_the_chip_off_stops_the_conversion() {
        let scratch = Scratch::new("app-convert-stop");
        let original = scratch.file("IMG_0042.MOV", b"movie");
        let (mut app, mut commands) = connected();
        let mut request = drop_file(&mut app, &original);
        says(&mut app, request.id, Event::Progress(Some(10)));
        assert!(
            request
                .stop
                .try_recv()
                .is_err_and(|err| err == oneshot::error::TryRecvError::Empty)
        );

        // The ✕ of its chip.
        let shown = screen(&mut app, 80, 24);
        let row = shown
            .lines()
            .position(|line| line.contains("IMG_0042"))
            .unwrap();
        let line = shown.lines().nth(row).unwrap();
        let close = crate::text::width(&line[..line.find('✕').unwrap()]) as u16 - 1;
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: close,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.attachments().is_empty());
        // The job is told to stop.
        assert_eq!(
            request.stop.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        // What it says after that changes nothing, and its file goes.
        let late = converted(&scratch.0.join("run"), "IMG_0042.mp4", b"late");
        let made = late.file.path().to_owned();
        says(&mut app, request.id, Event::Done(late));
        assert!(app.attachments().is_empty());
        assert!(!made.exists());
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());

        // Taken off with Backspace before the run loop even started the job: it is
        // never started.
        app.on_event(InputEvent::Paste(original.display().to_string()));
        app.on_event(key(KeyCode::Backspace));
        assert!(app.attachments().is_empty());
        assert!(app.take_transcode_starts().is_empty());

        // Ctrl-C, the end and a logout stop it too.
        for how in ["ctrl-c", "quit", "logout"] {
            let mut request = drop_file(&mut app, &original);
            says(&mut app, request.id, Event::Progress(None));
            match how {
                "ctrl-c" => app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                ))),
                "logout" => app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
                _ => app.stop_conversions(),
            }
            assert_eq!(
                request.stop.try_recv(),
                Err(oneshot::error::TryRecvError::Closed),
                "{how}"
            );
            app.clear_attachments();
        }
    }

    #[test]
    fn a_failure_or_nothing_to_convert_leaves_the_users_file() {
        let scratch = Scratch::new("app-convert-fail");
        let original = scratch.file("IMG_0042.MOV", b"movie");
        let (mut app, mut commands) = connected();
        let request = drop_file(&mut app, &original);
        says(&mut app, request.id, Event::Progress(Some(70)));
        says(&mut app, request.id, Event::Failed);
        assert_eq!(
            toast(&app),
            "Could not convert IMG_0042.MOV; it goes as it is"
        );
        assert_eq!(paths(&app), std::slice::from_ref(&original));
        assert!(!screen(&mut app, 80, 24).contains("converting"));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands), [vec![original.clone()]]);

        // No HEVC, or no ffmpeg that can: nothing is said, and it goes as it is.
        for found in [None, Some(Found::NoFfmpeg), Some(Found::NoH264)] {
            app.toast = None;
            let request = drop_file(&mut app, &original);
            if let Some(found) = found {
                says(&mut app, request.id, Event::Found(found));
            }
            says(&mut app, request.id, Event::Unchanged);
            assert_eq!(toast(&app), "");
            app.on_event(key(KeyCode::Enter));
            assert_eq!(sent(&mut commands), [vec![original.clone()]]);
        }
        assert_eq!(app.video_found(), Some(Found::NoH264));
    }

    #[test]
    fn a_converted_video_larger_than_the_server_takes_leaves_the_users_file() {
        let scratch = Scratch::new("app-convert-large");
        let original = scratch.file("IMG_0042.MOV", &[1; 900]);
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::UploadLimit(1000));
        let request = drop_file(&mut app, &original);
        // ffmpeg is told to stop past the server's limit.
        assert_eq!(request.limit, 1000);
        says(&mut app, request.id, Event::Progress(Some(99)));
        let done = converted(&scratch.0.join("run"), "IMG_0042.mp4", &[2; 2500]);
        let made = done.file.path().to_owned();
        says(&mut app, request.id, Event::Done(done));
        assert_eq!(
            toast(&app),
            "IMG_0042.mp4 would be larger than the server takes; IMG_0042.MOV goes as it is"
        );
        // The user's own file stays, as it was; the converted one is removed at once.
        assert_eq!(paths(&app), std::slice::from_ref(&original));
        assert_eq!(app.attachments()[0].size, 900);
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("📎 IMG_0042.MOV · 900 B  ✕"), "{shown}");
        assert!(!made.exists() && !made.parent().unwrap().exists());
        assert!(app.attach.converted.is_empty() && app.attach.conversions.is_empty());
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands), [vec![original.clone()]]);
        assert!(original.exists());

        // Stopped by the job as it grew too large: the same.
        app.toast = None;
        let request = drop_file(&mut app, &original);
        says(&mut app, request.id, Event::Progress(Some(40)));
        says(&mut app, request.id, Event::TooLarge);
        assert_eq!(
            toast(&app),
            "IMG_0042.mp4 would be larger than the server takes; IMG_0042.MOV goes as it is"
        );
        assert_eq!(paths(&app), std::slice::from_ref(&original));
        assert!(app.attach.conversions.is_empty());
        app.clear_attachments();

        // The server's limit not known: what is tried is the limit, and said so.
        let (mut app, _commands) = connected();
        assert_eq!(app.attach.limit, None);
        let request = drop_file(&mut app, &original);
        assert_eq!(request.limit, upload::FALLBACK_LIMIT);
        says(&mut app, request.id, Event::TooLarge);
        assert_eq!(
            toast(&app),
            "IMG_0042.mp4 would be larger than 100 MB (the server's limit is not known); \
             IMG_0042.MOV goes as it is"
        );
        assert_eq!(paths(&app), std::slice::from_ref(&original));
    }

    /// The server names its limit (or another one) while a video is converted: ffmpeg
    /// stopped at the limit the job started with, and that is the one the notice
    /// names, not the one known by then.
    #[test]
    fn too_large_names_the_limit_the_conversion_started_with() {
        let scratch = Scratch::new("app-convert-limit");
        let original = scratch.file("IMG_0042.MOV", &[1; 900]);
        // Started while the server's limit was not known: 100 MB is tried.
        let (mut app, _commands) = connected();
        let request = drop_file(&mut app, &original);
        assert_eq!(request.limit, upload::FALLBACK_LIMIT);
        says(&mut app, request.id, Event::Progress(Some(60)));
        app.on_matrix(MatrixEvent::UploadLimit(500_000_000));
        says(&mut app, request.id, Event::TooLarge);
        assert_eq!(
            toast(&app),
            "IMG_0042.mp4 would be larger than 100 MB (the server's limit was not known \
             when the conversion started); IMG_0042.MOV goes as it is"
        );
        assert_eq!(paths(&app), std::slice::from_ref(&original));
        app.clear_attachments();

        // Started under a limit the server has changed since.
        app.on_matrix(MatrixEvent::UploadLimit(1000));
        let request = drop_file(&mut app, &original);
        assert_eq!(request.limit, 1000);
        app.on_matrix(MatrixEvent::UploadLimit(5000));
        says(&mut app, request.id, Event::TooLarge);
        assert_eq!(
            toast(&app),
            "IMG_0042.mp4 would be larger than 1.0 kB (the server's limit when the \
             conversion started); IMG_0042.MOV goes as it is"
        );
        assert_eq!(paths(&app), std::slice::from_ref(&original));
    }

    #[test]
    fn a_late_answer_for_a_chip_taken_off_leaves_the_new_one_alone() {
        let scratch = Scratch::new("app-convert-again");
        let original = scratch.file("IMG_0042.MOV", b"movie");
        let (mut app, _commands) = connected();
        let first = drop_file(&mut app, &original);
        says(&mut app, first.id, Event::Progress(Some(50)));
        app.remove_attachment(0);
        // Attached again at once: a new look, while the first job still answers.
        let second = drop_file(&mut app, &original);
        assert_ne!(first.id, second.id);
        let late = converted(&scratch.0.join("run"), "IMG_0042.mp4", b"late");
        let late_path = late.file.path().to_owned();
        says(&mut app, first.id, Event::Progress(Some(90)));
        says(&mut app, first.id, Event::Done(late));
        // Nothing of it: the chip is the user's file, being checked anew, and the late
        // file is gone.
        assert_eq!(paths(&app), std::slice::from_ref(&original));
        assert!(!late_path.exists());
        assert!(app.attach.converted.is_empty());
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "IMG_0042.MOV is still being checked");
        // Nor does a late failure say anything.
        app.toast = None;
        says(&mut app, first.id, Event::Failed);
        says(&mut app, first.id, Event::TooLarge);
        assert_eq!(toast(&app), "");
        // The new job's answer counts.
        let done = converted(&scratch.0.join("run"), "IMG_0042.mp4", b"done");
        let made = done.file.path().to_owned();
        says(&mut app, second.id, Event::Done(done));
        assert_eq!(paths(&app), std::slice::from_ref(&made));
    }

    #[test]
    fn a_video_waiting_for_its_turn_says_so() {
        let scratch = Scratch::new("app-convert-wait");
        let busy = scratch.file("IMG_0042.MOV", b"movie");
        let next = scratch.file("IMG_0043.MOV", b"movie");
        let last = scratch.file("IMG_0044.MOV", b"movie");
        let (mut app, mut commands) = connected();
        let mut first = drop_file(&mut app, &busy);
        let mut second = drop_file(&mut app, &next);
        let mut third = drop_file(&mut app, &last);
        says(&mut app, first.id, Event::Progress(Some(30)));
        for waiting in [&second, &third] {
            let ready = Event::Found(Found::Ready { tone_map: false });
            says(&mut app, waiting.id, ready);
            says(&mut app, waiting.id, Event::Waiting);
        }
        let shown = screen(&mut app, 80, 24);
        for chip in [
            "📎 IMG_0042.MOV  converting ▕███░░░░░░░▏ 30%  ✕",
            "📎 IMG_0043.MOV  waiting to convert  ✕",
            "📎 IMG_0044.MOV  waiting to convert  ✕",
        ] {
            assert!(shown.contains(chip), "{shown}");
        }
        // Enter names the first in the way.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "IMG_0042.MOV is still being converted (30%)");

        // The ✕ of a waiting chip stops its job as any other's; the rest go on.
        app.remove_attachment(2);
        let closed = Err(oneshot::error::TryRecvError::Closed);
        assert_eq!(third.stop.try_recv(), closed);
        // The first's chip taken off: Enter now names the one that waits, and its chip
        // says so until its turn comes.
        app.remove_attachment(0);
        assert_eq!(first.stop.try_recv(), closed);
        assert_eq!(paths(&app), std::slice::from_ref(&next));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "IMG_0043.MOV is waiting to be converted");
        assert!(sent(&mut commands).is_empty());
        let open = Err(oneshot::error::TryRecvError::Empty);
        assert_eq!(second.stop.try_recv(), open);
        says(&mut app, second.id, Event::Progress(Some(0)));
        let shown = screen(&mut app, 80, 24);
        assert!(
            shown.contains("📎 IMG_0043.MOV  converting ▕░░░░░░░░░░▏ 0%  ✕"),
            "{shown}"
        );
    }

    #[test]
    fn only_videos_attached_by_path_in_the_terminal_are_looked_at() {
        let scratch = Scratch::new("app-convert-which");
        let notes = scratch.file("notes.txt", b"text");
        let video = scratch.file("clip.mp4", b"movie");
        let (mut app, _commands) = connected();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert!(app.take_transcode_starts().is_empty());
        // `/upload` looks at a video as a drop does.
        app.composer
            .set_text(&format!("/upload {}", video.display()));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.take_transcode_starts().len(), 1);
        app.clear_attachments();

        // The browser converts nothing: neither the files it hands over...
        app.set_platform(crate::platform::Platform::Browser);
        let bytes = Chosen {
            source: Source::Bytes {
                name: "IMG_0042.MOV".to_owned(),
                mime: "video/quicktime".to_owned(),
                data: b"movie".as_slice().into(),
                video: None,
                small: None,
            },
            name: "IMG_0042.MOV".to_owned(),
            size: 5,
        };
        assert_eq!(app.attach_files(vec![bytes.clone()]), 1);
        // ...nor a path, should one ever come.
        let path = Chosen {
            source: Source::Path(video.clone()),
            name: "clip.mp4".to_owned(),
            size: 5,
        };
        assert_eq!(app.attach_files(vec![path]), 1);
        assert!(app.take_transcode_starts().is_empty());
        assert!(app.attach.conversions.is_empty());
        // Nor does the terminal for bytes.
        app.set_platform(crate::platform::Platform::Terminal);
        app.clear_attachments();
        assert_eq!(app.attach_files(vec![bytes]), 1);
        assert!(app.take_transcode_starts().is_empty());
    }

    #[test]
    fn the_same_video_in_two_rooms_is_two_conversions() {
        let scratch = Scratch::new("app-convert-rooms");
        let original = scratch.file("IMG_0042.MOV", b"movie");
        let (mut app, _commands) = connected();
        let first = drop_file(&mut app, &original);
        app.open_room(1);
        app.focus = Pane::Composer;
        let second = drop_file(&mut app, &original);
        assert_ne!(first.id, second.id);
        says(&mut app, second.id, Event::Progress(Some(80)));
        says(&mut app, first.id, Event::Progress(Some(5)));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "IMG_0042.MOV is still being converted (80%)");
        // The first room's chip goes when that room does; the second's stays.
        app.attach.forget_room("!a");
        assert_eq!(app.attach.conversions.len(), 1);
        assert_eq!(app.attach.conversions[0].id(), second.id);
    }

    /// The demo, with a chip in the open room whose video's conversion is at `view`.
    fn converting_demo(view: ConvertView) -> App {
        let mut app = App::demo();
        let file = Chosen {
            source: Source::Path(PathBuf::from("/nowhere/IMG_0042.MOV")),
            name: "IMG_0042.MOV".to_owned(),
            size: 48_200_000,
        };
        let other = Chosen {
            source: Source::Path(PathBuf::from("/nowhere/notes.txt")),
            name: "notes.txt".to_owned(),
            size: 1200,
        };
        assert_eq!(app.attach_files(vec![file, other]), 2);
        let [request] = app.take_transcode_starts().try_into().unwrap();
        let event = match view {
            ConvertView::Checking => return app,
            ConvertView::Waiting => Event::Waiting,
            ConvertView::Converting(share) => Event::Progress(share),
        };
        says(&mut app, request.id, event);
        app
    }

    #[test]
    fn converting_chip_snapshots() {
        let mut app = converting_demo(ConvertView::Converting(Some(42)));
        insta::assert_snapshot!("converting_chip", screen(&mut app, 80, 16));
        insta::assert_snapshot!("converting_chip_phone", screen(&mut app, 41, 16));
        let mut app = converting_demo(ConvertView::Waiting);
        insta::assert_snapshot!("waiting_chip", screen(&mut app, 80, 16));
        insta::assert_snapshot!("waiting_chip_phone", screen(&mut app, 41, 16));
        // With no length known: no number. Nothing breaks however narrow it gets.
        let mut app = converting_demo(ConvertView::Converting(None));
        let shown = screen(&mut app, 80, 16);
        assert!(shown.contains("📎 IMG_0042.MOV  converting…  ✕"), "{shown}");
        for width in [24, 30, 36, 41, 50, 60] {
            screen(&mut app, width, 16);
            for view in [ConvertView::Converting(Some(100)), ConvertView::Waiting] {
                screen(&mut converting_demo(view), width, 16);
            }
        }
    }
}
