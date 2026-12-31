//! Saving attachments (files, and the originals of pictures) to the download folder
//! (terminal) or as bytes for a browser download (`Platform::Browser`).

use std::path::PathBuf;

use super::{App, OsRequest};
use crate::files::{self, SaveTo, Saved};
use crate::images::human_size;
use crate::matrix::MatrixCmd;
use crate::model::Attachment;

impl App {
    /// What `s` would save right now: the open video overlay, else the gallery's entry
    /// in the viewer, else the picture in the viewer, else the selected message's file
    /// or picture.
    fn current_attachment(&self) -> Option<Attachment> {
        if self.video_open() {
            return self.video_attachment();
        }
        // A video of the gallery is shown by its still picture: what is saved is the
        // video.
        if let Some(item) = self.gallery_viewed() {
            return item.attachment();
        }
        if let Some(tv) = self.timeline_viewed() {
            return tv.attachment.clone();
        }
        if let Some(info) = self.images.viewer_info() {
            return info.attachment();
        }
        let index = self.timeline.selected?;
        self.messages().get(index)?.attachment()
    }

    /// Whether the status line should offer saving.
    pub(crate) fn can_save(&self) -> bool {
        self.current_attachment().is_some()
    }

    /// Whether saving acts on what the picture viewer shows (a picture, or the
    /// gallery's video) or on the video that plays over the chat: with no message
    /// selected and no chat open too, as from the gallery, which needs neither.
    pub(crate) fn viewer_saves(&self) -> bool {
        (self.images.viewer_open() || self.video_open()) && self.can_save()
    }

    pub(crate) fn download_dir(&self) -> PathBuf {
        files::resolve_dir(&self.download_dir)
    }

    /// Saves the current attachment; with `open` it is then handed to the desktop's
    /// program for it. False if there is nothing to save.
    pub(super) fn save_attachment(&mut self, open: bool) -> bool {
        let asked_by = if open {
            crate::action::Action::Open
        } else {
            crate::action::Action::Save
        };
        self.save_attachment_for(open, asked_by)
    }

    /// [`Self::save_attachment`] for the action that asked: a question about a large
    /// download names that action's key as the one to press again.
    pub(super) fn save_attachment_for(
        &mut self,
        open: bool,
        asked_by: crate::action::Action,
    ) -> bool {
        if self.platform.is_browser() && self.video_has_blob() {
            self.save_video_original();
            return true;
        }
        let Some(file) = self.current_attachment() else {
            return false;
        };
        let timeline = crate::keymap::Context::Timeline;
        let again = if asked_by == crate::action::Action::Open {
            // Its last key: the first one is the picture viewer's.
            self.keymap.last_label_in(timeline, asked_by)
        } else {
            self.keymap.label_in(timeline, asked_by)
        }
        .or_else(|| self.keymap.label_for(asked_by))
        .unwrap_or("this action")
        .to_owned();
        self.save_file_for(file, open, &again);
        true
    }

    /// Saves `file`; with `open` it is then handed to the desktop's program for it (in
    /// the browser: downloaded). A question before a large download names `again` as
    /// the key to press again.
    pub(super) fn save_file_for(&mut self, file: Attachment, open: bool, again: &str) {
        if self.is_demo() {
            self.show_toast("Not connected to an account");
            return;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; try again once reconnected");
            return;
        }
        if !self.platform.is_browser()
            && open
            && let Some(path) = self.saved.get(&file.key).cloned()
        {
            let id = self.fs_queries.alloc_id();
            self.fs_queries.saved_file = Some(super::fs_query::PendingSavedFile {
                id,
                started_at: crate::time::Instant::now(),
                path: path.clone(),
                file,
                again: again.to_owned(),
            });
            self.dispatch_fs_query(super::fs_query::FsQuery {
                id,
                kind: super::fs_query::FsQueryKind::CheckSavedFile { path },
            });
            return;
        }
        self.continue_save_file_for(file, open, again);
    }

    pub(super) fn finish_check_saved_file(&mut self, id: u64, exists: bool) {
        if self
            .fs_queries
            .saved_file
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.saved_file.take() else {
            return;
        };
        if self.logged_out {
            return;
        }
        if exists {
            self.open_saved(&pending.path);
        } else {
            if self.saved.get(&pending.file.key) == Some(&pending.path) {
                self.saved.remove(&pending.file.key);
            }
            self.continue_save_file_for(pending.file, true, &pending.again);
        }
        self.dirty = true;
    }

    fn continue_save_file_for(&mut self, file: Attachment, open: bool, again: &str) {
        if self.is_demo() {
            self.show_toast("Not connected to an account");
            return;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; try again once reconnected");
            return;
        }
        if self.saving.contains(&file.key) {
            let shown = if self.platform.is_browser() {
                files::safe_name(&file.name)
            } else {
                file.name.clone()
            };
            self.show_toast(format!("Still saving {shown}…"));
            return;
        }
        if self.platform.is_browser() {
            let shown = files::safe_name(&file.name);
            let limit = files::browser_download_limit(self.coarse_pointer);
            // The page holds a browser download until it is saved (100 MB on phones,
            // 250 MB on desktop; docs/developers/WEB-PHASE-2.md §4): refuse above `limit` before
            // starting the fetch when the sender stated a size. Files without a stated
            // size are bounded while streaming in the worker and re-checked on arrival.
            if let Some(size) = file.size
                && let Some(reason) = crate::upload::too_large_for_limit(&shown, size, limit)
            {
                self.confirm_large = None;
                self.show_toast(reason);
                return;
            }
            self.confirm_large = None;
            self.saving.insert(file.key.clone());
            self.show_toast(format!("Saving {shown}…"));
            self.send_matrix(MatrixCmd::SaveFile {
                file,
                to: SaveTo::Download,
                open,
                max_bytes: Some(limit),
            });
            return;
        }
        // Over the cap: refused at once, before the question and the request. (The
        // size is only the sender's word: the worker holds the cap while it saves.)
        if let Some(size) = file.size.filter(|size| *size > files::SAVE_MAX) {
            self.confirm_large = None;
            self.show_toast(files::too_large_to_save(
                &files::safe_name(&file.name),
                Some(size),
                files::SAVE_MAX,
            ));
            return;
        }
        // A large file takes a while and fills the disk, and the size is only the
        // sender's word: ask once for large files and for those that do not state one.
        let question = match file.size {
            Some(size) if size > files::LARGE_FILE => Some(format!(
                "{} is {}. Press {again} again to download it",
                file.name,
                human_size(size)
            )),
            Some(_) => None,
            None => Some(format!(
                "{} does not say how large it is. Press {again} again to download it",
                file.name
            )),
        };
        if let Some(question) = question
            && self.confirm_large.as_deref() != Some(&file.key)
        {
            self.show_toast(question);
            self.confirm_large = Some(file.key);
            self.asks_for_it_again();
            return;
        }
        self.confirm_large = None;
        self.saving.insert(file.key.clone());
        self.show_toast(format!("Saving {}…", file.name));
        self.send_matrix(MatrixCmd::SaveFile {
            file,
            to: SaveTo::Dir(self.download_dir()),
            open,
            max_bytes: None,
        });
    }

    pub(super) fn on_file_saved(&mut self, key: String, open: bool, result: Result<Saved, String>) {
        // Not ours any more (logged out since): a file on disk stays, one for the browser
        // is dropped, nothing is shown or opened.
        if !self.saving.remove(&key) {
            return;
        }
        match result {
            Ok(Saved::Path(path)) => {
                self.show_toast(format!("Saved to {}", files::display(&path)));
                if open {
                    self.open_saved(&path);
                }
                self.saved.insert(key, path);
            }
            // Not remembered as saved: opened again, it is downloaded again, and may have come
            // empty only this time. Nor is it opened: no program shows anything of it.
            Ok(Saved::Empty(path)) => {
                self.show_toast(format!(
                    "Saved to {}. The file is empty",
                    files::display(&path)
                ));
            }
            Ok(Saved::Bytes { name, mime, data }) => {
                let name = files::safe_name(&name);
                let limit = files::browser_download_limit(self.coarse_pointer);
                if let Some(reason) = crate::upload::too_large_for_limit(&name, data.size(), limit)
                {
                    self.show_toast(reason);
                    return;
                }
                // `open: true` downloads too: opening needs a gesture, and the finished
                // download has none (docs/developers/WEB-PHASE-2.md §4).
                self.show_toast(if data.size() == 0 {
                    format!("Downloading {name}. The file is empty")
                } else {
                    format!("Downloading {name}")
                });
                self.os_requests.push(OsRequest::Download {
                    name,
                    mime,
                    content: data,
                });
            }
            Err(err) => self.show_toast(format!("Could not save: {err}")),
        }
    }

    /// Hands a saved file to the desktop's program for it, if its type is one that only
    /// gets shown or played. Anything else stays saved and is named, not launched.
    fn open_saved(&mut self, path: &std::path::Path) {
        if files::opens_safely(path) {
            self.open_externally(path.to_string_lossy().into_owned());
        } else {
            self.show_toast(format!(
                "Saved to {} (this file type is not opened automatically)",
                files::display(path)
            ));
        }
    }

    /// Enter on the download folder row finishes typing: the folder is remembered.
    pub(super) fn set_download_dir(&mut self, text: &str) {
        self.download_dir = text.trim().to_owned();
        self.saved.clear();
        self.save_setting("download_dir", self.download_dir.clone());
        self.show_toast(format!(
            "Files are saved to {}",
            files::display(&self.download_dir())
        ));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::MediaSource;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::{Action, Pane};
    use crate::files::{Content, HeldDownload};
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::modal::Modal;
    use crate::model::{ItemRef, Message, Room, RoomKind};

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    pub fn file_message(name: &str, size: u64) -> Message {
        let key = format!("mxc://example.org/{name}");
        Message {
            id: name.to_owned(),
            item: Some(ItemRef::Event(format!("${name}"))),
            sender: "ann".to_owned(),
            body: format!("📎 {name}"),
            file: Some(Attachment {
                key: key.clone(),
                name: name.to_owned(),
                size: Some(size),
                kind: crate::model::MediaKind::File,
                source: Box::new(MediaSource::Plain(OwnedMxcUri::from(key))),
                audio: None,
                mime: None,
                gif_loop: false,
            }),
            ..Message::default()
        }
    }

    fn app_with(messages: Vec<Message>) -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        let mut room = Room::new("!a", "Alpha", RoomKind::Room);
        room.messages = messages;
        app.rooms = vec![room];
        app.active = 0;
        app.focus = Pane::Timeline;
        (app, commands)
    }

    fn saves(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, SaveTo, bool)> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::SaveFile {
                file,
                to,
                open,
                max_bytes: _,
            } = command
            {
                seen.push((file.name, to, open));
            }
        }
        seen
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    #[test]
    fn s_saves_the_selected_file_once() {
        let mut text = file_message("plain", 0);
        text.file = None;
        let (mut app, mut commands) = app_with(vec![text, file_message("report.pdf", 5000)]);
        app.download_dir = "/srv/inbox".to_owned();

        app.timeline.selected = Some(0);
        assert!(!app.can_save());
        app.on_event(key(KeyCode::Char('s')));
        assert!(saves(&mut commands).is_empty());
        assert!(toast(&app).starts_with("Nothing to save"));

        app.timeline.selected = Some(1);
        assert!(app.can_save());
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saves(&mut commands),
            [(
                "report.pdf".to_owned(),
                SaveTo::Dir(PathBuf::from("/srv/inbox")),
                false
            )]
        );
        // Pressing again while it is on its way does not download it twice.
        app.on_event(key(KeyCode::Char('s')));
        assert!(saves(&mut commands).is_empty());

        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/report.pdf".to_owned(),
            open: false,
            result: Ok(Saved::Path(PathBuf::from("/srv/inbox/report.pdf"))),
        });
        assert_eq!(toast(&app), "Saved to /srv/inbox/report.pdf");
        // Saving again is allowed and makes a second copy.
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(saves(&mut commands).len(), 1);
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/report.pdf".to_owned(),
            open: false,
            result: Err("the download failed".to_owned()),
        });
        assert_eq!(toast(&app), "Could not save: the download failed");
    }

    /// A file that says it is larger than a save into a folder takes is refused at once:
    /// the user was asked to confirm, and the server was asked, for a save that could
    /// only fail.
    #[test]
    fn a_file_over_the_save_cap_is_refused_before_anything_is_asked() {
        let (mut app, mut commands) = app_with(vec![file_message("disk.img", 5_000_000_000)]);
        app.timeline.selected = Some(0);
        app.perform(Action::Save);
        assert!(saves(&mut commands).is_empty());
        assert_eq!(
            toast(&app),
            "disk.img is too large: 5.0 GB, more than 4.0 GB is not saved"
        );
        app.perform(Action::Save);
        assert!(saves(&mut commands).is_empty(), "not when asked again");
    }

    #[test]
    fn large_files_ask_first_and_o_opens_after_saving() {
        let (mut app, mut commands) = app_with(vec![file_message("film.mkv", 3_000_000_000)]);
        app.timeline.selected = Some(0);
        app.perform(Action::Save);
        assert!(saves(&mut commands).is_empty());
        assert!(toast(&app).contains("3.0 GB"), "{}", toast(&app));
        app.perform(Action::Save);
        assert_eq!(saves(&mut commands).len(), 1);
        // A file that does not state its size is asked about too.
        let mut unknown = file_message("blob.bin", 0);
        unknown.file.as_mut().unwrap().size = None;
        let (mut app, mut commands) = app_with(vec![unknown]);
        app.timeline.selected = Some(0);
        app.perform(Action::Save);
        assert!(saves(&mut commands).is_empty());
        app.perform(Action::Save);
        assert_eq!(saves(&mut commands).len(), 1);
        // A result that arrives after logging out opens nothing and says nothing.
        app.reset_session();
        app.toast = None;
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/blob.bin".to_owned(),
            open: true,
            result: Ok(Saved::Path(PathBuf::from("/tmp/blob.bin"))),
        });
        assert!(app.toast.is_none());
        assert!(app.saved.is_empty());

        // `o` on a file saves it and asks for it to be opened.
        let (mut app, mut commands) = app_with(vec![file_message("notes.txt", 10)]);
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Char('o')));
        let sent = saves(&mut commands);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].2);
        // Opening a file wins over a link in its caption.
        let mut with_link = file_message("notes.txt", 10);
        with_link.body.push_str("\nsee https://example.org");
        let (mut app, mut commands) = app_with(vec![with_link]);
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Char('o')));
        assert_eq!(saves(&mut commands).len(), 1);
        // A launcher is saved but not started.
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/notes.txt".to_owned(),
            open: true,
            result: Ok(Saved::Path(PathBuf::from("/tmp/evil.desktop"))),
        });
        assert!(
            toast(&app).contains("not opened automatically"),
            "{}",
            toast(&app)
        );
    }

    #[test]
    fn download_folder_is_typed_in_the_settings() {
        let (mut app, _commands) = app_with(Vec::new());
        app.perform(Action::OpenSettings);
        let row = match &app.modal {
            Some(Modal::Settings(m)) => crate::modal::Setting::ALL
                .iter()
                .filter(|s| m.shows(**s))
                .position(|s| *s == crate::modal::Setting::DownloadDir)
                .unwrap(),
            _ => unreachable!(),
        };
        for _ in 0..row {
            app.on_event(key(KeyCode::Down));
        }
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::Settings(m)) if m.editing.is_some()));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        for c in "~/inbox".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        // Esc leaves the old folder; typing again and Enter sets the new one.
        app.on_event(key(KeyCode::Esc));
        assert!(matches!(&app.modal, Some(Modal::Settings(m)) if m.editing.is_none()));
        assert_eq!(app.download_dir, "~/Downloads");
        app.on_event(key(KeyCode::Enter));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        app.on_event(InputEvent::Paste("~/inbox\nsecond line".to_owned()));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.download_dir, "~/inbox");
        assert!(app.download_dir().ends_with("inbox"));
        assert!(app.download_dir().is_absolute());
    }

    #[test]
    fn a_picture_opens_in_the_systems_viewer_on_request() {
        let mut picture = file_message("cat.png", 2048);
        picture.file = None;
        picture.image = Some(crate::images::testing::remote_image(
            "mxc://example.org/cat",
            Some((640, 480)),
        ));
        let (mut app, mut commands) = app_with(vec![picture]);
        app.timeline.selected = Some(0);

        // `O`: saved to the download folder and handed to the desktop (`open: true`),
        // without the viewer in here.
        app.on_event(key(KeyCode::Char('O')));
        assert!(!app.images.viewer_open());
        let saved = saves(&mut commands);
        assert_eq!(saved.len(), 1);
        assert!(saved[0].2, "opened after saving");

        // From inside the viewer as well, where what it says is shown too (the viewer
        // covers the status line).
        app.saving.clear();
        app.on_event(key(KeyCode::Char('v')));
        assert!(app.images.viewer_open());
        app.on_event(key(KeyCode::Char('O')));
        assert_eq!(saves(&mut commands).len(), 1);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let screen = format!("{}", terminal.backend());
        assert!(screen.contains("Saving cat.png"), "{screen}");
        assert!(screen.contains("system viewer"), "{screen}");
    }

    #[test]
    fn voice_video_and_location_play_and_open() {
        let mut voice = file_message("voice.ogg", 1024);
        voice.body = "🎤 voice.ogg · 0:12 · 1.0 kB".into();
        voice.file.as_mut().unwrap().kind = crate::model::MediaKind::Voice;

        let mut video = file_message("clip.mp4", 4096);
        video.body = "🎞  clip.mp4 · 0:30 · 4.0 kB".into();
        video.file.as_mut().unwrap().kind = crate::model::MediaKind::Video;
        video.image = Some(crate::images::testing::remote_image(
            "mxc://example.org/vthumb",
            Some((320, 180)),
        ));

        let mut loc = file_message("loc", 0);
        loc.file = None;
        loc.body = "📍 Big Ben · geo:51.5074,-0.1278".into();

        let (mut app, mut commands) = app_with(vec![voice, video, loc]);

        // Enter replies, as on every message; `o` plays (`open: true`).
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            app.compose_mode,
            crate::app::ComposeMode::Reply(_)
        ));
        assert!(saves(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        app.focus = crate::app::Pane::Timeline;
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Char('o')));
        assert_eq!(
            saves(&mut commands),
            [(
                "voice.ogg".to_owned(),
                SaveTo::Dir(app.download_dir()),
                true
            )]
        );

        // `o` and clicking the thumbnail of a video play the video instead of viewing its thumbnail.
        app.timeline.selected = Some(1);
        app.on_event(key(KeyCode::Char('o')));
        assert!(!app.images.viewer_open());
        assert_eq!(
            saves(&mut commands),
            [("clip.mp4".to_owned(), SaveTo::Dir(app.download_dir()), true)]
        );
        app.saving.clear();
        app.click_image(1);
        assert!(!app.images.viewer_open());
        assert_eq!(saves(&mut commands).len(), 1);

        // `s` still saves without playing (`open: false`).
        app.saving.clear();
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saves(&mut commands),
            [(
                "clip.mp4".to_owned(),
                SaveTo::Dir(app.download_dir()),
                false
            )]
        );

        // `o` on a location opens its geo: URI.
        let _ = app.take_opened();
        app.timeline.selected = Some(2);
        app.on_event(key(KeyCode::Char('o')));
        assert_eq!(app.take_opened(), ["geo:51.5074,-0.1278"]);
    }

    /// A saved file without content is said to be empty: it may be a download that brought
    /// nothing. It is not opened, and not remembered, so that `o` downloads it again.
    #[test]
    fn a_file_saved_without_content_is_said_to_be_empty_and_downloaded_again_when_opened() {
        let (mut app, mut commands) = app_with(vec![file_message("notes.txt", 0)]);
        // (A file that is remembered is opened only if it is still there.)
        let dir = crate::upload::tests::Scratch::new("saved-and-empty");
        let path = dir.0.join("notes.txt");
        std::fs::write(&path, b"").unwrap();
        app.timeline.selected = Some(0);
        for _ in 0..2 {
            app.on_event(key(KeyCode::Char('o')));
            assert_eq!(saves(&mut commands).len(), 1);
            app.on_matrix(MatrixEvent::FileSaved {
                key: "mxc://example.org/notes.txt".to_owned(),
                open: true,
                result: Ok(Saved::Empty(path.clone())),
            });
            assert_eq!(
                toast(&app),
                format!("Saved to {}. The file is empty", files::display(&path))
            );
            assert!(app.take_opened().is_empty());
        }

        app.set_platform(crate::platform::Platform::Browser);
        for (content, said) in [
            (b"".to_vec(), "Downloading notes.txt. The file is empty"),
            (b"a note".to_vec(), "Downloading notes.txt"),
        ] {
            app.perform(Action::Save);
            app.take_os_requests();
            app.on_matrix(MatrixEvent::FileSaved {
                key: "mxc://example.org/notes.txt".to_owned(),
                open: false,
                result: Ok(Saved::Bytes {
                    name: "notes.txt".to_owned(),
                    mime: "text/plain".to_owned(),
                    data: content.into(),
                }),
            });
            assert_eq!(toast(&app), said);
            assert_eq!(app.take_os_requests().len(), 1);
        }
    }

    /// A file that lies outside the app's memory is let go of with the last that names it:
    /// one whose login has ended, or that is too large after all, leaves nothing.
    #[test]
    fn a_saved_file_nobody_waits_for_is_let_go_of() {
        let saved = |held: &HeldDownload| MatrixEvent::FileSaved {
            key: "mxc://example.org/report.pdf".to_owned(),
            open: false,
            result: Ok(Saved::Bytes {
                name: "report.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                data: Content::Held(held.clone()),
            }),
        };
        let phone = files::browser_download_limit(true);
        let desktop = files::browser_download_limit(false);
        for (case, logged_out, on_phone, size, wanted) in [
            ("saved", false, false, desktop, true),
            ("saved on a phone", false, true, phone, true),
            ("logged out since", true, false, 5000, false),
            ("too large", false, false, desktop + 1, false),
            ("too large for a phone", false, true, phone + 1, false),
        ] {
            let mut message = file_message("report.pdf", 5000);
            // Its sender says no size, so that it shows only once the file is there.
            message.file.as_mut().unwrap().size = None;
            let (mut app, _commands) = app_with(vec![message]);
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(on_phone);
            app.timeline.selected = Some(0);
            app.perform(Action::Save);
            if logged_out {
                app.reset_session();
            }
            app.take_os_requests();
            let held = HeldDownload::new(crate::matrix::Checked::of_size(b"%PDF-1.7", size));
            let is_held = held.watch();
            app.on_matrix(saved(&held));
            drop(held);
            assert_eq!(is_held(), wanted, "{case}");
            assert_eq!(
                toast(&app).starts_with("report.pdf is too large"),
                size > desktop || (on_phone && size > phone),
                "{case}: {}",
                toast(&app)
            );
            // The page takes it with the request.
            let requests = app.take_os_requests();
            assert_eq!(requests.len(), usize::from(wanted), "{case}");
            assert_eq!(is_held(), wanted, "{case}");
            drop(requests);
            assert!(!is_held(), "{case}");
        }
    }

    #[test]
    fn browser_saves_and_opens_into_downloads_with_cleaned_names() {
        let (mut app, mut commands) = app_with(vec![file_message("../dir/report.pdf", 5000)]);
        app.set_platform(crate::platform::Platform::Browser);
        app.timeline.selected = Some(0);

        // Save asks the worker for bytes, not a folder on disk.
        app.perform(Action::Save);
        assert_eq!(
            saves(&mut commands),
            [("../dir/report.pdf".to_owned(), SaveTo::Download, false)]
        );
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/../dir/report.pdf".to_owned(),
            open: false,
            result: Ok(Saved::Bytes {
                name: "../../.hidden/report\x1b[31m.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                data: b"%PDF-1.7".to_vec().into(),
            }),
        });
        assert_eq!(toast(&app), "Downloading report[31m.pdf");
        assert!(app.saved.is_empty());
        assert_eq!(
            app.take_os_requests(),
            [OsRequest::Download {
                name: "report[31m.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                content: b"%PDF-1.7".to_vec().into(),
            }]
        );

        // `open: true` downloads too instead of trying to open a local path.
        app.on_event(key(KeyCode::Char('o')));
        assert_eq!(
            saves(&mut commands),
            [("../dir/report.pdf".to_owned(), SaveTo::Download, true)]
        );
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/../dir/report.pdf".to_owned(),
            open: true,
            result: Ok(Saved::Bytes {
                name: "report.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                data: b"pdf".to_vec().into(),
            }),
        });
        assert_eq!(
            app.take_os_requests(),
            [OsRequest::Download {
                name: "report.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                content: b"pdf".to_vec().into(),
            }]
        );

        // Bytes arriving after logout are dropped without emitting a download.
        app.perform(Action::Save);
        let _ = saves(&mut commands);
        app.reset_session();
        let _ = app.take_os_requests();
        app.toast = None;
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/../dir/report.pdf".to_owned(),
            open: false,
            result: Ok(Saved::Bytes {
                name: "report.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                data: b"late".to_vec().into(),
            }),
        });
        assert!(app.toast.is_none());
        assert!(app.take_os_requests().is_empty());
    }

    #[test]
    fn browser_refuses_files_over_the_limit_before_and_after_fetch() {
        let phone_huge = file_message("../secret/film.mkv", files::LARGE_FILE + 1);
        let phone_exact = file_message("exact.bin", files::LARGE_FILE);
        let mid_150 = file_message("mid.mp4", 150_000_000);
        let desk_exact = file_message("desk.mp4", files::DESKTOP_DOWNLOAD_LIMIT);
        let desk_huge = file_message("../secret/giant.mp4", files::DESKTOP_DOWNLOAD_LIMIT + 1);
        let mut unstated = file_message("mystery.bin", 0);
        unstated.file.as_mut().unwrap().size = None;

        // Phone (coarse pointer): 100 MB limit before and after fetch.
        let (mut app, mut commands) =
            app_with(vec![phone_huge, phone_exact, mid_150.clone(), unstated]);
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);

        // 1. Stated size over 100 MB: refused BEFORE the fetch, no SaveFile sent.
        app.timeline.selected = Some(0);
        app.perform(Action::Save);
        assert!(saves(&mut commands).is_empty());
        assert!(
            toast(&app).starts_with("film.mkv is too large"),
            "{}",
            toast(&app)
        );
        assert!(toast(&app).contains("100 MB"), "{}", toast(&app));
        // Pressing again still refuses (no terminal-style second-press override).
        app.perform(Action::Save);
        assert!(saves(&mut commands).is_empty());

        // 2. Exactly 100 MB: allowed to fetch with phone cap.
        app.timeline.selected = Some(1);
        app.perform(Action::Save);
        assert_eq!(
            saves(&mut commands),
            [("exact.bin".to_owned(), SaveTo::Download, false)]
        );

        // 3. No stated size: fetched directly, then refused and dropped if over 100 MB.
        app.timeline.selected = Some(3);
        app.perform(Action::Save);
        assert_eq!(
            saves(&mut commands),
            [("mystery.bin".to_owned(), SaveTo::Download, false)]
        );
        app.on_matrix(MatrixEvent::FileSaved {
            key: "mxc://example.org/mystery.bin".to_owned(),
            open: false,
            result: Ok(Saved::Bytes {
                name: "../mystery.bin".to_owned(),
                mime: "application/octet-stream".to_owned(),
                data: vec![0u8; files::LARGE_FILE as usize + 1].into(),
            }),
        });
        assert!(
            toast(&app).starts_with("mystery.bin is too large"),
            "{}",
            toast(&app)
        );
        assert!(app.take_os_requests().is_empty());

        // Desktop (fine pointer): 250 MB limit — 150 MB and 250 MB allowed, >250 MB refused.
        let (mut desk, mut desk_cmds) = app_with(vec![mid_150, desk_exact, desk_huge]);
        desk.set_platform(crate::platform::Platform::Browser);
        desk.set_coarse_pointer(false);

        desk.timeline.selected = Some(0);
        desk.perform(Action::Save);
        match desk_cmds.try_recv().unwrap() {
            MatrixCmd::SaveFile {
                file,
                to: SaveTo::Download,
                max_bytes,
                ..
            } => {
                assert_eq!(file.name, "mid.mp4");
                assert_eq!(max_bytes, Some(files::DESKTOP_DOWNLOAD_LIMIT));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        desk.timeline.selected = Some(1);
        desk.perform(Action::Save);
        assert_eq!(
            saves(&mut desk_cmds),
            [("desk.mp4".to_owned(), SaveTo::Download, false)]
        );

        desk.timeline.selected = Some(2);
        desk.perform(Action::Save);
        assert!(saves(&mut desk_cmds).is_empty());
        assert!(
            toast(&desk).starts_with("giant.mp4 is too large") && toast(&desk).contains("250 MB"),
            "{}",
            toast(&desk)
        );
    }

    #[test]
    fn os_request_download_debug_hides_name_mime_and_content() {
        let request = OsRequest::Download {
            name: "secret-report.pdf".to_owned(),
            mime: "application/x-secret".to_owned(),
            content: b"classified payload".to_vec().into(),
        };
        let held = OsRequest::Download {
            name: "secret-report.pdf".to_owned(),
            mime: "application/x-secret".to_owned(),
            content: Content::Held(HeldDownload::new(crate::matrix::Checked::of(
                b"classified payload",
            ))),
        };
        for request in [request, held] {
            let shown = format!("{request:?}");
            assert_eq!(shown, "Download(18 bytes)");
            for leaked in ["secret-report", "x-secret", "classified", "payload"] {
                assert!(!shown.contains(leaked), "{shown}");
            }
        }
    }
}
