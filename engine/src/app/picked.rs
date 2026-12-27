//! Files a shell hands over (docs/developers/WEB-PHASE-2.md §4): what the browser's file picker
//! gives ([`OsRequest::PickFiles`] asks for it), and files pasted or dropped on the page.
//! They become chips in the composer, as files dropped on a terminal do, or the picture
//! an avatar field waits with. The terminal takes paths, and never comes here.

use super::attach::Scope;
use super::{App, OsRequest};
use crate::action::Pane;
use crate::files::{Picked, Source};
use crate::manage::SettingSubview;
use crate::modal::Modal;
use crate::people::OwnProfilePopup;
use crate::picture_metadata::{self, Metadata, Told, What};
use crate::upload::{self, Chosen};

/// How much of a file is looked at here for what it is: it is not read through on this
/// thread.
const LOOKED_AT: usize = 64 * 1024;

/// Where files handed over go ([`App::file_place`]). It is taken as they are chosen, pasted
/// or dropped: a browser may take seconds to read them, and the user goes on meanwhile.
#[derive(Clone, PartialEq, Eq)]
pub struct FilePlace {
    place: Place,
    /// The login it was in ([`AttachState::session`](super::attach::AttachState)).
    session: u64,
}

#[derive(Clone, PartialEq, Eq)]
enum Place {
    /// The picture for your avatar, in your profile, as it was opened then (`modal_gen`).
    OwnAvatar(u64),
    /// The picture for this room, in its picture view, as it was opened then.
    RoomAvatar(String, u64),
    /// The files waiting in the composer of this conversation, if one is open, along with
    /// whether the room list already had focus when they were handed over (a paste or drop
    /// while in the room list brings focus to the composer; moving to the room list while a
    /// picked file is still reading keeps focus in the room list).
    Composer {
        scope: Option<Scope>,
        from_sidebar: bool,
    },
    /// Something without a field for files is open.
    Nowhere,
}

impl FilePlace {
    /// A field for one picture (your avatar, or a room's), which takes its bytes
    /// ([`Source::Bytes`]) rather than a file that stays with the browser.
    pub fn is_avatar(&self) -> bool {
        matches!(self.place, Place::OwnAvatar(_) | Place::RoomAvatar(..))
    }

    /// Whether files are taken there at all: if not, the shell need not read them.
    pub fn takes_files(&self) -> bool {
        self.place != Place::Nowhere
    }
}

/// Hand-written: which room it is stays out of logs.
impl std::fmt::Debug for FilePlace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.place {
            Place::OwnAvatar(_) => "FilePlace(own avatar)",
            Place::RoomAvatar(..) => "FilePlace(room avatar)",
            Place::Composer { .. } => "FilePlace(composer)",
            Place::Nowhere => "FilePlace(nowhere)",
        })
    }
}

impl App {
    /// Asks the shell for the browser's file picker, in the gesture being handled: only
    /// pictures if `images_only`, several files if `multiple`.
    pub(super) fn pick_files(&mut self, images_only: bool, multiple: bool) {
        self.os_requests.push(OsRequest::PickFiles {
            images_only,
            multiple,
        });
    }

    /// Where files go that are chosen, pasted or dropped now. In your profile and in the
    /// room's picture they are the picture its field waits with; elsewhere they join the
    /// files waiting in the composer of the open conversation, as files dropped on a
    /// terminal do. Other popups, a popup waiting for an answer, the help and the picture
    /// viewer take none (as they take no dropped paths): nothing is attached where it
    /// cannot be seen.
    pub fn file_place(&self) -> FilePlace {
        let place = match &self.modal {
            Some(Modal::OwnProfile(form)) if form.busy.is_none() => {
                Place::OwnAvatar(self.modal_gen)
            }
            Some(Modal::RoomInfo(info))
                if info.busy.is_none()
                    && matches!(info.on_top.page(), Some(SettingSubview::Picture { .. })) =>
            {
                Place::RoomAvatar(info.room_id.clone(), self.modal_gen)
            }
            _ if self.composer_covered() => Place::Nowhere,
            _ => Place::Composer {
                scope: self.attach_scope(),
                from_sidebar: self.focus == Pane::Sidebar,
            },
        };
        FilePlace {
            place,
            session: self.attach.session,
        }
    }

    /// A popup, the help, the picture viewer or a video is over the composer.
    fn composer_covered(&self) -> bool {
        self.modal.is_some() || self.help_open || self.images.viewer_open() || self.video_open()
    }

    /// Files that were chosen and read in one go.
    pub fn on_files(&mut self, files: Vec<Picked>) {
        let place = self.file_place();
        self.on_files_for(&place, files);
    }

    /// The files the shell was given: chosen in its file picker, pasted or dropped, while
    /// `place` was where they go. That is where they go now, whatever is open by the time
    /// they are read: files for a conversation wait there, and a picture for a field that
    /// is gone is not used. An avatar field takes one picture, checked as a path is. In the
    /// browser a file larger than it sends ([`Self::send_limit`]) is refused with a note
    /// (there it would sit in memory whole), unless the server takes less; the shell
    /// need not read it for that ([`Picked::TooLarge`]).
    pub fn on_files_for(&mut self, place: &FilePlace, files: Vec<Picked>) {
        self.dirty = true;
        // Files that go nowhere (or were for a login that is over) are not read, nor asked
        // about on disk.
        if files.is_empty() || !place.takes_files() || place.session != self.attach.session {
            return;
        }
        if place.is_avatar() && self.file_place() != *place {
            self.show_toast("Picture not used: choose it again");
            return;
        }
        let given = files.len();
        // An avatar field takes one picture: more are refused as they are.
        let (taken, refusal) = if place.is_avatar() && given > 1 {
            (Vec::new(), None)
        } else {
            self.read_picked(files)
        };
        match &place.place {
            Place::OwnAvatar(_) => self.own_avatar_picked(given, taken, refusal),
            Place::RoomAvatar(..) => self.room_avatar_picked(given, taken, refusal),
            Place::Composer {
                scope,
                from_sidebar,
            } => self.attach_picked(scope.as_ref(), *from_sidebar, taken, refusal),
            Place::Nowhere => {}
        }
    }

    /// The most one file the browser sends, on a phone or tablet as on a computer:
    /// [`crate::files::BROWSER_SEND_LIMIT`] (100 MiB), or the server's limit where that is
    /// smaller. The shell reads no larger file, and none larger than
    /// [`crate::files::BIG_FILE`] whole (it holds those: [`crate::files::PickedFile`]).
    pub fn send_limit(&self) -> u64 {
        let own = crate::files::BROWSER_SEND_LIMIT;
        self.attach.limit.map_or(own, |server| server.min(own))
    }

    /// Why a file of `size` bytes is not sent from here, if it is not: the one rule for
    /// every check of a file's size, when it is picked, attached, pasted, recorded or
    /// sent. The browser sends up to [`Self::send_limit`]: the server's limit where that
    /// is the smaller (said as the server's), else its own 100 MiB, also where the
    /// server's is not known. The terminal holds to the server's limit, or where that
    /// is not known to [`upload::FALLBACK_LIMIT`].
    pub(super) fn size_refusal(&self, name: &str, size: u64) -> Option<String> {
        if !self.platform.is_browser() {
            return upload::too_large(name, size, self.attach.limit);
        }
        match self.attach.limit {
            Some(server) if server < crate::files::BROWSER_SEND_LIMIT => {
                upload::too_large(name, size, Some(server))
            }
            _ => upload::too_large_to_send(name, size),
        }
    }

    /// What becomes of the metadata of the pictures sent from now on: said to the worker
    /// with every command that sends one, as the setting is at that moment.
    pub(super) fn picture_metadata(&self) -> Metadata {
        Metadata::from_setting(self.remove_picture_metadata)
    }

    /// Why `file` is not sent while pictures lose their metadata, as far as its first
    /// bytes, its name and its type tell: it is a picture none is removed from. Told
    /// before anything is handed over, so that the files and the text stay as they are.
    /// The worker reads the rest, and files on the disk, and refuses there what it cannot
    /// clean.
    pub(super) fn metadata_refusal(&self, file: &Chosen) -> Option<String> {
        if self.picture_metadata() == Metadata::Keep {
            return None;
        }
        match &file.source {
            Source::Path(_) => None,
            Source::Bytes {
                name, mime, data, ..
            } => {
                let head = data.get(..LOOKED_AT).unwrap_or(data);
                (picture_metadata::what(name, Some(mime), head) == What::Uncleanable)
                    .then(|| upload::picture_not_sent(&file.name, upload::METADATA_STAYS))
            }
            // Its bytes stay with the browser until its turn comes.
            Source::Picked(picked) => match picture_metadata::told(picked.name(), picked.mime()) {
                Told::Uncleanable => {
                    Some(upload::picture_not_sent(&file.name, upload::METADATA_STAYS))
                }
                Told::Picture if file.size > crate::files::BIG_FILE => Some(
                    upload::picture_not_sent(&file.name, &upload::too_large_to_clean()),
                ),
                Told::Picture | Told::Other => None,
            },
        }
    }

    /// The files given that can be taken, and why the last of the others cannot. In
    /// the browser a file larger than it sends ([`Self::send_limit`]) is refused.
    fn read_picked(&self, files: Vec<Picked>) -> (Vec<Chosen>, Option<String>) {
        let mut taken = Vec::new();
        let mut refusal = None;
        for file in files {
            match file {
                Picked::Read(source) => match upload::chosen(source) {
                    Ok(file) => match self.size_refusal(&file.name, file.size) {
                        Some(reason) => refusal = Some(reason),
                        None => taken.push(file),
                    },
                    Err(reason) => refusal = Some(reason),
                },
                Picked::TooLarge { name, size } => {
                    let name = upload::bytes_name(&name);
                    refusal = Some(
                        self.size_refusal(&name, size)
                            .unwrap_or_else(|| format!("{name} could not be read")),
                    );
                }
            }
        }
        (taken, refusal)
    }

    /// The files given with no popup open: they join the files waiting in the composer
    /// of `scope`, the conversation that was open then.
    fn attach_picked(
        &mut self,
        scope: Option<&Scope>,
        from_sidebar: bool,
        taken: Vec<Chosen>,
        refusal: Option<String>,
    ) {
        let open = scope.is_some() && self.attach_scope().as_ref() == scope;
        let moved_to_sidebar = self.focus == Pane::Sidebar && !from_sidebar;
        if open && !self.composer_covered() && !moved_to_sidebar {
            self.cancel_pending_jump();
        }
        let refused = refusal.is_some();
        if let Some(reason) = refusal {
            self.show_toast(reason);
        }
        if taken.is_empty() {
            return;
        }
        let Some(scope) = scope else {
            self.show_toast("Open a room to attach files");
            return;
        };
        if open && !self.can_attach() {
            return;
        }
        if !open || self.composer_covered() || moved_to_sidebar {
            self.attach_behind(scope, open, taken, refused);
            return;
        }
        // Files answer an `/upload` command that was being typed (natively; the
        // browser's picker brings the draft back as it opens).
        if self.attach_files(taken) > 0 && upload::command_argument(self.composer.text()).is_some()
        {
            self.restore_draft();
        }
    }

    /// Files for a conversation the user has left meanwhile, or (`open`) opened something
    /// over: they wait there, and what is on screen stays as it is.
    fn attach_behind(&mut self, scope: &Scope, open: bool, files: Vec<Chosen>, refused: bool) {
        let Some(room) = self.rooms.iter().find(|room| room.id == scope.0) else {
            self.show_toast("Not attached: that chat is gone");
            return;
        };
        if room.is_pending() {
            let hint = room.kind.pending_hint();
            self.show_toast(hint);
            return;
        }
        let given = files.len();
        let taken = self.attach_files_to(scope, files);
        if taken == 0 {
            return;
        }
        let sidebar_hides_composer = open
            && self.focus == Pane::Sidebar
            && !self.composer_covered()
            && self.screen.width > 0
            && self.screen.width < crate::ui::NARROW_WIDTH;
        if open {
            self.fs_queries.pending_send = None;
        }
        if (!open || sidebar_hides_composer) && taken == given && !refused {
            self.show_toast(if taken == 1 {
                "The file waits in the chat you left"
            } else {
                "The files wait in the chat you left"
            });
        }
        self.restore_draft_for(scope);
    }

    /// The files given while your profile is open: the picture for Set avatar.
    fn own_avatar_picked(&mut self, given: usize, taken: Vec<Chosen>, refusal: Option<String>) {
        let limit = self.attach.limit;
        let Some(Modal::OwnProfile(form)) = &mut self.modal else {
            return;
        };
        form.notice = None;
        match one_picture(given, taken, refusal, limit) {
            Ok(file) => {
                form.error = None;
                form.avatar_path.set(&file.name);
                form.avatar_file = Some(file.source);
                form.set_focus(OwnProfilePopup::SET_AVATAR);
                form.notice = Some("Picture ready — Set avatar.".to_owned());
            }
            Err(err) => form.error = Some(err),
        }
    }

    /// The files given while the room's picture is being changed: the picture for Set
    /// picture.
    fn room_avatar_picked(&mut self, given: usize, taken: Vec<Chosen>, refusal: Option<String>) {
        let limit = self.attach.limit;
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(SettingSubview::Picture {
            path,
            focus,
            error,
            notice,
            picked,
        }) = info.on_top.page_mut()
        else {
            return;
        };
        *notice = None;
        match one_picture(given, taken, refusal, limit) {
            Ok(file) => {
                *error = None;
                path.set(&file.name);
                *picked = Some(file.source);
                // The Set picture button.
                *focus = 1;
                *notice = Some("Picture ready — Set picture.".to_owned());
            }
            Err(err) => *error = Some(err),
        }
    }
}

/// The one picture an avatar field takes of the `given` files: checked as a typed path
/// is (`validate_avatar_path`), or why not.
fn one_picture(
    given: usize,
    taken: Vec<Chosen>,
    refusal: Option<String>,
    limit: Option<u64>,
) -> Result<Chosen, String> {
    if given > 1 {
        return Err("Choose a single image file.".to_owned());
    }
    if let Some(reason) = refusal {
        return Err(reason);
    }
    let [file] =
        <[Chosen; 1]>::try_from(taken).map_err(|_| "Choose a single image file.".to_owned())?;
    super::validate_avatar_source(&file.source, limit)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::app::ComposeMode;
    use crate::files::{BROWSER_SEND_LIMIT, LARGE_FILE};
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::lineedit::LineEdit;
    use crate::manage::{InfoPopup, OnTop};
    use crate::matrix::{ManageCmd, MatrixCmd, MatrixHandle, RoomDetails};
    use crate::model::{Room, RoomKind};
    use crate::platform::Platform;
    use crate::ui::hit::{HitId, InputTarget};
    use crate::upload::tests::{Scratch, png};

    fn key(app: &mut App, code: KeyCode) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            key(app, KeyCode::Char(c));
        }
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    fn bytes(name: &str, data: &[u8]) -> Picked {
        Picked::Read(Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: data.into(),
            video: None,
            small: None,
        })
    }

    /// Connected, signed in, on `platform`, with one room open.
    fn connected(platform: Platform) -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.user_id = Some("@me:example.org".into());
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        (app, commands)
    }

    fn commands(receiver: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
        std::iter::from_fn(|| receiver.try_recv().ok()).collect()
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    /// A tap on the field `target` as last drawn.
    fn tap(app: &mut App, target: InputTarget) {
        let rect = app
            .hits
            .rect_of(HitId::Input(target))
            .expect("the field on screen");
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 1,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    /// Files the browser hands over become chips, under the names they are shown with,
    /// and Enter sends their bytes (the same bytes, not copies) with the caption.
    #[test]
    fn bytes_from_the_browser_become_chips_and_are_sent() {
        let (mut app, mut receiver) = connected(Platform::Browser);
        type_text(&mut app, "look");
        let picture = png(40, 30);
        app.on_files(vec![
            bytes("../holiday/beach.png", &picture),
            bytes("notes.txt", b"some notes"),
        ]);
        let chips: Vec<_> = app
            .attachments()
            .iter()
            .map(|file| (file.name.as_str(), file.size, file.path().is_none()))
            .collect();
        assert_eq!(
            chips,
            [
                ("beach.png", picture.len() as u64, true),
                ("notes.txt", 10, true)
            ]
        );
        // The draft stays: it is the caption.
        assert_eq!(app.composer.text(), "look");
        assert_eq!(app.focus, crate::action::Pane::Composer);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("beach.png"), "{shown}");
        assert!(shown.contains("notes.txt"), "{shown}");

        // The same file again is the same chip.
        app.on_files(vec![bytes("notes.txt", b"some notes")]);
        assert_eq!(app.attachments().len(), 2);
        assert_eq!(toast(&app), "notes.txt is already attached");

        let waiting = Arc::clone(match &app.attachments()[0].source {
            Source::Bytes { data, .. } => data,
            Source::Path(_) | Source::Picked(_) => panic!("not bytes"),
        });
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver)
            .into_iter()
            .find_map(|command| match command {
                MatrixCmd::SendFiles { files, caption, .. } => Some((files, caption)),
                _ => None,
            })
            .expect("the files to be sent");
        let (files, caption) = sent;
        assert!(caption.is_some());
        assert_eq!(files.len(), 2);
        match &files[0].source {
            Source::Bytes { name, data, .. } => {
                assert_eq!(name, "../holiday/beach.png");
                assert!(Arc::ptr_eq(data, &waiting), "the bytes were copied");
            }
            Source::Path(_) | Source::Picked(_) => panic!("not bytes"),
        }
        assert!(files.iter().all(|file| file.voice.is_none()));
        assert!(app.attachments().is_empty());
        assert!(app.sends_out());
    }

    /// Files that were picked and wait to be sent are gone once the page loads again: the
    /// browser asks first, an update waits, and the page does not load again by itself.
    #[test]
    fn files_picked_and_not_sent_hold_a_reload_of_the_page() {
        use crate::app::{OsRequest, ReloadLoses, UpdateBanner};
        let files = ReloadLoses {
            files: true,
            ..ReloadLoses::default()
        };
        let (mut app, mut receiver) = connected(Platform::Browser);
        assert_eq!(app.reload_loses(), ReloadLoses::default());
        assert!(!app.reload_held());
        // Being read for the composer, waiting in it, and on their way.
        app.set_reading_files(1);
        assert_eq!(app.reload_loses(), files);
        app.set_reading_files(0);
        assert!(!app.reload_held());
        app.on_files(vec![bytes("notes.txt", b"some notes")]);
        assert_eq!(app.reload_loses(), files);
        assert!(app.reload_held() && !app.sends_out());
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        assert!(app.reload_held() && app.sends_out());
        // Taken off the composer: nothing to lose any more.
        let (mut app, _receiver) = connected(Platform::Browser);
        app.on_files(vec![bytes("notes.txt", b"some notes")]);
        app.remove_attachment(0);
        assert!(!app.reload_held());

        // The Reload pill asks first; asked twice, the update goes ahead, and the page no
        // longer holds it. Another file does.
        app.on_files(vec![bytes("notes.txt", b"some notes")]);
        app.set_update_banner(UpdateBanner::Offer);
        app.perform(Action::ApplyUpdate);
        assert!(app.take_os_requests().is_empty());
        assert_eq!(
            toast(&app),
            "A file is not sent yet. Reload again to leave anyway: you would have to add it \
             again."
        );
        assert!(app.reload_held());
        app.perform(Action::ApplyUpdate);
        assert_eq!(app.take_os_requests(), [OsRequest::ApplyUpdate]);
        assert!(!app.reload_held());
        app.on_files(vec![bytes("more.txt", b"more notes")]);
        assert_eq!(app.reload_loses(), files);
        app.perform(Action::ApplyUpdate);
        assert!(app.take_os_requests().is_empty());
        assert!(toast(&app).starts_with("2 files are not sent yet. Reload again"));
    }

    /// Above the browser's limit a file is refused with a note, read or not; the
    /// terminal, sending the same file from its disk, holds to the server's limit only.
    #[test]
    fn the_browser_refuses_what_would_sit_in_memory_and_the_terminal_does_not() {
        let scratch = Scratch::new("in-memory");
        let large = scratch.0.join("film.mkv");
        // Sparse: as large as it says, without taking the room.
        std::fs::File::create(&large)
            .unwrap()
            .set_len(BROWSER_SEND_LIMIT + 1)
            .unwrap();

        let (mut app, _receiver) = connected(Platform::Browser);
        app.attach.limit = Some(4 * LARGE_FILE);
        app.on_files(vec![Picked::TooLarge {
            name: "dir/film.mkv".into(),
            size: 3 * LARGE_FILE / 2,
        }]);
        assert!(app.attachments().is_empty());
        assert_eq!(
            toast(&app),
            "film.mkv is 150 MB, too large to send from the browser (limit 104 MB). \
             Send it with the terminal app instead."
        );
        // Read anyway (a shell that did not look first): the same.
        app.on_files(vec![Picked::Read(Source::Path(large.clone()))]);
        assert!(app.attachments().is_empty());
        assert_eq!(
            toast(&app),
            "film.mkv is 105 MB, too large to send from the browser (limit 104 MB). \
             Send it with the terminal app instead."
        );
        // One too large among others: the others are taken.
        app.on_files(vec![
            Picked::TooLarge {
                name: "film.mkv".into(),
                size: 2 * LARGE_FILE,
            },
            bytes("notes.txt", b"notes"),
        ]);
        assert_eq!(app.attachments().len(), 1);
        assert!(toast(&app).starts_with("film.mkv is 200 MB, too large"));

        // The terminal: the file dropped (pasted as its path) is taken, the server
        // takes it.
        let (mut app, _receiver) = connected(Platform::Terminal);
        app.attach.limit = Some(4 * LARGE_FILE);
        app.on_event(InputEvent::Paste(large.display().to_string()));
        assert_eq!(app.attachments().len(), 1);
        assert_eq!(app.attachments()[0].path(), Some(large.as_path()));
        // And where the server's limit is not known, the fallback holds as before.
        let (mut app, _receiver) = connected(Platform::Terminal);
        app.on_event(InputEvent::Paste(large.display().to_string()));
        assert!(app.attachments().is_empty());
        assert!(
            toast(&app).contains("the server's limit is not known"),
            "{}",
            toast(&app)
        );
    }

    /// A phone or tablet sends as much of one file as a computer: 100 MiB, read or not
    /// (one over 20 MB, `BIG_FILE`, is not read whole: the page holds it, and it is read in
    /// slices as it goes); a server that takes less says so itself, and the shell reads no more.
    #[test]
    fn a_phone_and_a_computer_send_up_to_100_mib_unless_the_server_takes_less() {
        let scratch = Scratch::new("send-limit");
        // Sparse: as large as they say, without taking the room.
        let sized = |name: &str, len: u64| {
            let path = scratch.0.join(name);
            std::fs::File::create(&path).unwrap().set_len(len).unwrap();
            path
        };
        let at_limit = sized("at.mp4", BROWSER_SEND_LIMIT);
        let big = sized("big.mp4", 70_000_000);
        for coarse in [true, false] {
            let (mut app, _receiver) = connected(Platform::Browser);
            app.set_coarse_pointer(coarse);
            app.attach.limit = Some(4 * LARGE_FILE);
            assert_eq!(app.send_limit(), BROWSER_SEND_LIMIT);
            app.on_files(vec![Picked::Read(Source::Path(at_limit.clone()))]);
            app.on_files(vec![Picked::Read(Source::Path(big.clone()))]);
            assert_eq!(app.attachments().len(), 2, "coarse: {coarse}");
            // Not read by the shell, being larger: refused all the same.
            app.on_files(vec![Picked::TooLarge {
                name: "film.mkv".into(),
                size: 3 * LARGE_FILE / 2,
            }]);
            assert_eq!(app.attachments().len(), 2);
            assert_eq!(
                toast(&app),
                "film.mkv is 150 MB, too large to send from the browser (limit 104 MB). \
                 Send it with the terminal app instead."
            );
            // A server that takes less: its limit is the one said and the one read to.
            app.attach.limit = Some(20_000_000);
            assert_eq!(app.send_limit(), 20_000_000);
            app.on_files(vec![Picked::TooLarge {
                name: "holiday.mp4".into(),
                size: 80_000_000,
            }]);
            assert_eq!(
                toast(&app),
                "holiday.mp4 is too large: 80 MB, the server takes up to 20 MB"
            );
        }
    }

    /// Where the server's limit is not known the browser holds to its own (100 MiB) at
    /// every step, as the shell does before it reads: a file of 102 MB is taken when it
    /// is picked and goes when it is sent, not refused at either with the terminal's
    /// fallback (100 MB: "the server's limit is not known"). One over 100 MiB is refused
    /// as the browser's; a smaller limit the server announces in between is the one said.
    #[test]
    fn the_browsers_limit_is_the_one_held_to_at_every_step() {
        let film = |name: &str, size: u64| {
            Picked::Read(Source::Picked(crate::files::PickedFile::sized(
                name,
                "video/mp4",
                size,
            )))
        };
        let started = |sent: &[MatrixCmd]| {
            sent.iter()
                .filter(|command| {
                    matches!(
                        command,
                        MatrixCmd::BigUpload(crate::matrix::BigUploadCmd::Start { .. })
                    )
                })
                .count()
        };
        let (mut app, mut receiver) = connected(Platform::Browser);
        assert_eq!(app.attach.limit, None);
        // Between the terminal's fallback and the browser's own limit.
        const { assert!(102_000_000 > LARGE_FILE && 102_000_000 < BROWSER_SEND_LIMIT) };
        app.on_files(vec![film("film.mp4", 102_000_000)]);
        assert_eq!(app.attachments().len(), 1, "{}", toast(&app));
        key(&mut app, KeyCode::Enter);
        assert_eq!(started(&commands(&mut receiver)), 1, "{}", toast(&app));
        assert!(app.attachments().is_empty());

        app.on_files(vec![film("huge.mp4", BROWSER_SEND_LIMIT + 1)]);
        assert!(app.attachments().is_empty());
        assert_eq!(
            toast(&app),
            "huge.mp4 is 105 MB, too large to send from the browser (limit 104 MB). \
             Send it with the terminal app instead."
        );

        // Taken while the server's limit was not known; by Enter it says it takes less.
        app.on_files(vec![film("later.mp4", 102_000_000)]);
        assert_eq!(app.attachments().len(), 1, "{}", toast(&app));
        app.attach.limit = Some(50_000_000);
        key(&mut app, KeyCode::Enter);
        assert_eq!(started(&commands(&mut receiver)), 0);
        assert_eq!(app.attachments().len(), 1);
        assert_eq!(
            toast(&app),
            "later.mp4 is too large: 102 MB, the server takes up to 50 MB"
        );
        // A server that takes more than the browser sends: the browser's limit holds.
        // Because big uploads run one at a time (`H3-1`), `later.mp4` queues until
        // `film.mp4` completes and then starts immediately.
        app.attach.limit = Some(4 * LARGE_FILE);
        key(&mut app, KeyCode::Enter);
        assert!(app.attachments().is_empty());
        assert_eq!(started(&commands(&mut receiver)), 0);
        app.on_matrix(crate::matrix::MatrixEvent::BigUpload(
            crate::matrix::BigUploadUpdate {
                upload: 1,
                attempt: 1,
                state: crate::matrix::BigUploadState::Sent,
            },
        ));
        assert_eq!(started(&commands(&mut receiver)), 1, "{}", toast(&app));
    }

    /// Attach asks for the browser's file picker (several files, any kind); the
    /// terminal starts an `/upload` command as before and asks for nothing.
    #[test]
    fn the_file_picker_is_asked_for_only_in_the_browser() {
        let (mut app, _receiver) = connected(Platform::Terminal);
        type_text(&mut app, "draft");
        app.perform(Action::Attach);
        assert_eq!(app.composer.text(), "/upload ");
        assert!(app.take_os_requests().is_empty());

        let (mut app, _receiver) = connected(Platform::Browser);
        type_text(&mut app, "draft");
        app.perform(Action::Attach);
        assert_eq!(
            app.take_os_requests(),
            [OsRequest::PickFiles {
                images_only: false,
                multiple: true
            }]
        );
        assert_eq!(app.composer.text(), "draft");
        // An `/upload` command typed out asks for the picker too, and the draft is back.
        app.composer.set_text("");
        app.perform(Action::Attach);
        app.take_os_requests();
        app.composer.set_text("/upload /etc/hostname");
        key(&mut app, KeyCode::Enter);
        assert_eq!(
            app.take_os_requests(),
            [OsRequest::PickFiles {
                images_only: false,
                multiple: true
            }]
        );
        assert_eq!(app.composer.text(), "");
        assert!(app.attachments().is_empty());
        // Where nothing can be attached, no picker either.
        app.rooms[0] = Room::new("!a", "Alpha", RoomKind::Invite);
        app.perform(Action::Attach);
        assert!(app.take_os_requests().is_empty());
        assert_eq!(
            format!(
                "{:?}",
                OsRequest::PickFiles {
                    images_only: true,
                    multiple: false
                }
            ),
            "PickFiles { images_only: true, multiple: false }"
        );
    }

    /// Files given while a popup without a file field is open, or the help, go
    /// nowhere; with no room open, the note says where they would go.
    #[test]
    fn files_go_only_where_they_can_be_seen() {
        let (mut app, _receiver) = connected(Platform::Browser);
        app.help_open = true;
        app.on_files(vec![bytes("a.txt", b"a")]);
        app.help_open = false;
        app.perform(Action::OpenPalette);
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        app.on_files(vec![bytes("a.txt", b"a")]);
        app.modal = None;
        assert!(app.attachments().is_empty());
        app.chat_closed = true;
        app.on_files(vec![bytes("a.txt", b"a")]);
        assert_eq!(toast(&app), "Open a room to attach files");
        app.chat_closed = false;
        app.on_files(Vec::new());
        assert!(app.attachments().is_empty());
        // Your profile while the avatar is being uploaded: nothing is taken, nothing said.
        own_profile(&mut app).busy = Some("Uploading avatar…");
        app.on_files(vec![bytes("me.png", &png(8, 8))]);
        let form = own_profile(&mut app);
        assert!(form.avatar_file.is_none() && form.error.is_none());
        assert_eq!(form.avatar_path.as_str(), "");
        app.modal = None;
        app.on_files(vec![bytes("a.txt", b"a")]);
        assert_eq!(app.attachments().len(), 1);
    }

    /// Where `label` begins on `screen`: the column and row of its field.
    fn label_at(screen: &str, label: &str) -> (u16, u16) {
        // An empty field: its label, padded, then its line.
        let needle = format!("{label:<13}_");
        screen
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                // Each line of the test screen begins with a quote.
                line.find(&needle)
                    .map(|at| ((crate::text::width(&line[..at]) - 1) as u16, row as u16))
            })
            .unwrap_or_else(|| panic!("{label:?} not on screen:\n{screen}"))
    }

    fn click(app: &mut App, column: u16, row: u16) {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    /// The hint says to tap the field's name: in the browser the whole row, its label
    /// too, opens the picker. In the terminal the field is its value only, where a click
    /// places the cursor.
    #[test]
    fn the_whole_avatar_row_opens_the_picker_in_the_browser() {
        let picker = || OsRequest::PickFiles {
            images_only: true,
            multiple: false,
        };
        let (mut app, _receiver) = connected(Platform::Browser);
        own_profile(&mut app);
        let (column, row) = label_at(&screen(&mut app, 100, 30), "Avatar file");
        click(&mut app, column, row);
        assert_eq!(app.take_os_requests(), [picker()]);
        assert_eq!(own_profile(&mut app).focus, OwnProfilePopup::AVATAR_PATH);

        app.modal = None;
        picture_view(&mut app);
        let (column, row) = label_at(&screen(&mut app, 100, 30), "Picture");
        click(&mut app, column, row);
        assert_eq!(app.take_os_requests(), [picker()]);

        let (mut app, _receiver) = connected(Platform::Terminal);
        own_profile(&mut app);
        let (column, row) = label_at(&screen(&mut app, 100, 30), "Avatar file");
        let field = HitId::Input(InputTarget::OwnProfileAvatar);
        assert_ne!(app.hits.at(column, row), Some(field));
        assert_eq!(app.hits.at(column + 13, row), Some(field));
        app.modal = None;
        picture_view(&mut app);
        let (column, row) = label_at(&screen(&mut app, 100, 30), "Image path");
        let field = HitId::Input(InputTarget::RoomSettingAvatar);
        assert_ne!(app.hits.at(column, row), Some(field));
        assert_eq!(app.hits.at(column + 13, row), Some(field));
        click(&mut app, column, row);
        assert!(app.take_os_requests().is_empty());
    }

    /// A pasted path attaches a file and Tab completes one in an `/upload` command in
    /// the terminal; in the browser no path names a file, so neither happens there.
    #[test]
    fn pasted_paths_and_completed_paths_are_the_terminals_only() {
        let scratch = Scratch::new("browser-paths");
        let notes = scratch.file("notes.txt", b"notes");
        let typed = format!("/upload {}", scratch.0.join("no").display());

        let (mut app, _receiver) = connected(Platform::Terminal);
        app.perform(Action::Focus(crate::action::Pane::Composer));
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert_eq!(app.attachments().len(), 1);
        app.composer.set_text(&typed);
        key(&mut app, KeyCode::Tab);
        assert!(
            app.composer.text().ends_with("notes.txt"),
            "{}",
            app.composer.text()
        );

        let (mut app, _receiver) = connected(Platform::Browser);
        app.perform(Action::Focus(crate::action::Pane::Composer));
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert!(app.attachments().is_empty());
        // It is text.
        assert_eq!(app.composer.text(), notes.display().to_string());
        app.composer.set_text(&typed);
        key(&mut app, KeyCode::Tab);
        assert!(
            !app.composer.text().contains("notes.txt"),
            "{}",
            app.composer.text()
        );
        assert_ne!(toast(&app), "No file or folder matches");
        assert!(app.attachments().is_empty());
    }

    fn own_profile(app: &mut App) -> &mut OwnProfilePopup {
        if !matches!(app.modal, Some(Modal::OwnProfile(_))) {
            app.modal = Some(Modal::OwnProfile(OwnProfilePopup::new(
                app.user_id.clone(),
                None,
            )));
        }
        match &mut app.modal {
            Some(Modal::OwnProfile(form)) => form,
            _ => unreachable!(),
        }
    }

    /// In the browser the avatar field opens the picker (a tap, Enter, Set avatar with
    /// nothing picked); the picture picked is checked as a path is, waits in the field
    /// under its name, and Set avatar sends its bytes. Nothing is typed into the field.
    #[test]
    fn your_avatar_from_the_browsers_picker() {
        let (mut app, mut receiver) = connected(Platform::Browser);
        own_profile(&mut app).set_focus(OwnProfilePopup::AVATAR_PATH);
        // Not a text target: the browser's field closes its keyboard.
        assert!(app.text_focus().is_none());
        let shown = screen(&mut app, 100, 30);
        assert!(
            shown.contains("Tap Avatar file to choose a picture"),
            "{shown}"
        );
        // A tap on the field.
        tap(&mut app, InputTarget::OwnProfileAvatar);
        let picker = || OsRequest::PickFiles {
            images_only: true,
            multiple: false,
        };
        assert_eq!(app.take_os_requests(), [picker()]);
        // Enter, and Set avatar, with nothing picked.
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.take_os_requests(), [picker()]);
        own_profile(&mut app).set_focus(OwnProfilePopup::SET_AVATAR);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.take_os_requests(), [picker()]);
        assert!(commands(&mut receiver).is_empty());

        // What is refused: the form says why, and nothing waits.
        app.attach.limit = Some(1_000);
        let refused = |app: &mut App, files: Vec<Picked>| {
            app.on_files(files);
            let form = own_profile(app);
            assert!(form.avatar_file.is_none());
            assert_eq!(form.avatar_path.as_str(), "");
            form.error.clone().unwrap_or_default()
        };
        assert_eq!(
            refused(
                &mut app,
                vec![bytes("me.png", b"plain text, not a picture")]
            ),
            "me.png is not a supported image"
        );
        let mut broken = png(16, 16)[..8].to_vec();
        broken.extend_from_slice(b"no header follows");
        assert_eq!(
            refused(&mut app, vec![bytes("cut.png", &broken)]),
            "cut.png is not a supported image"
        );
        let large = png(400, 300);
        assert!(large.len() > 1_000);
        assert!(
            refused(&mut app, vec![bytes("big.png", &large)]).starts_with("big.png is too large:")
        );
        let small = png(16, 10);
        assert_eq!(
            refused(
                &mut app,
                vec![bytes("a.png", &small), bytes("b.png", &small)]
            ),
            "Choose a single image file."
        );
        assert_eq!(
            refused(
                &mut app,
                vec![Picked::TooLarge {
                    name: "huge.png".into(),
                    size: 2 * LARGE_FILE
                }]
            ),
            // The server's limit, the smaller, is the one said.
            "huge.png is too large: 200 MB, the server takes up to 1.0 kB"
        );
        assert!(commands(&mut receiver).is_empty());

        // A picture: it waits, named, with Set avatar in focus.
        app.on_files(vec![bytes("../me/face.png", &small)]);
        let form = own_profile(&mut app);
        assert_eq!(form.error, None);
        assert_eq!(form.avatar_path.as_str(), "face.png");
        assert_eq!(form.focus, OwnProfilePopup::SET_AVATAR);
        assert!(form.avatar_file.is_some());
        // Typing in the field changes nothing; Backspace takes the picture off.
        form.set_focus(OwnProfilePopup::AVATAR_PATH);
        type_text(&mut app, "/etc/passwd");
        assert_eq!(own_profile(&mut app).avatar_path.as_str(), "face.png");
        key(&mut app, KeyCode::Backspace);
        assert!(own_profile(&mut app).avatar_file.is_none());
        assert_eq!(own_profile(&mut app).avatar_path.as_str(), "");
        app.on_files(vec![bytes("face.png", &small)]);

        // Set avatar: its bytes go, as they came.
        key(&mut app, KeyCode::Enter);
        assert!(app.take_os_requests().is_empty());
        let sent = commands(&mut receiver);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::SetOwnAvatar { source: Source::Bytes { data, .. }, .. }] if **data == *small
            ),
            "{sent:?}"
        );
        assert_eq!(own_profile(&mut app).busy, Some("Uploading avatar…"));
        app.on_matrix(crate::matrix::MatrixEvent::OwnProfileResult {
            what: crate::matrix::OwnProfileAction::Avatar,
            result: Ok(()),
        });
        let form = own_profile(&mut app);
        assert!(form.avatar_file.is_none());
        assert_eq!(form.avatar_path.as_str(), "");
    }

    /// The terminal's avatar field takes a path, as before, and asks for no picker.
    #[test]
    fn your_avatar_in_the_terminal_is_still_a_path() {
        let (mut app, mut receiver) = connected(Platform::Terminal);
        own_profile(&mut app).set_focus(OwnProfilePopup::AVATAR_PATH);
        assert!(app.text_focus().is_some());
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("Tab completes image paths"), "{shown}");
        tap(&mut app, InputTarget::OwnProfileAvatar);
        key(&mut app, KeyCode::Enter);
        assert!(app.take_os_requests().is_empty());
        assert_eq!(
            own_profile(&mut app).error.as_deref(),
            Some("Enter an image file path first.")
        );
        let scratch = Scratch::new("terminal-avatar");
        let face = scratch.file("face.png", &png(16, 10));
        type_text(&mut app, &face.display().to_string());
        key(&mut app, KeyCode::Enter);
        assert!(matches!(
            commands(&mut receiver).as_slice(),
            [MatrixCmd::SetOwnAvatar { source: Source::Path(path), .. }] if *path == face
        ));
    }

    fn picture_view(app: &mut App) -> &mut InfoPopup {
        if !matches!(app.modal, Some(Modal::RoomInfo(_))) {
            let mut info = InfoPopup::new("!a", "Alpha", RoomKind::Room);
            let mut details = RoomDetails::default();
            details.settings_power.can_avatar = true;
            info.details = Some(details);
            info.on_top = OnTop::Page(SettingSubview::Picture {
                path: LineEdit::new(),
                focus: 0,
                error: None,
                notice: None,
                picked: None,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
        }
        match &mut app.modal {
            Some(Modal::RoomInfo(info)) => info,
            _ => unreachable!(),
        }
    }

    fn picked(app: &mut App) -> (String, bool, Option<String>) {
        match picture_view(app).on_top.page() {
            Some(SettingSubview::Picture {
                path,
                picked,
                error,
                ..
            }) => (path.as_str().to_owned(), picked.is_some(), error.clone()),
            _ => panic!("not the picture view"),
        }
    }

    /// The room's picture in the browser, as your avatar: the picker, the checks on the
    /// bytes, and Set picture sends them.
    #[test]
    fn the_rooms_picture_from_the_browsers_picker() {
        let (mut app, mut receiver) = connected(Platform::Browser);
        picture_view(&mut app);
        assert!(app.text_focus().is_none());
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("Tap Picture to choose an image"), "{shown}");
        let picker = || OsRequest::PickFiles {
            images_only: true,
            multiple: false,
        };
        tap(&mut app, InputTarget::RoomSettingAvatar);
        assert_eq!(app.take_os_requests(), [picker()]);
        // Enter with nothing picked: the picker again, nothing sent.
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.take_os_requests(), [picker()]);
        assert!(commands(&mut receiver).is_empty());

        app.on_files(vec![bytes("crest.png", b"GIF89a but not really")]);
        assert_eq!(
            picked(&mut app),
            (
                String::new(),
                false,
                Some("crest.png is not a supported image".into())
            )
        );
        let crest = png(32, 20);
        app.on_files(vec![bytes("crest.png", &crest)]);
        assert_eq!(picked(&mut app), ("crest.png".into(), true, None));
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("Picture ready — Set picture."), "{shown}");
        for (w, h) in [(41u16, 23u16), (36, 23)] {
            let narrow = screen(&mut app, w, h);
            assert!(
                narrow.contains("Picture ready — Set picture."),
                "{w}x{h}:\n{narrow}"
            );
        }
        // Pasted text is not a path here.
        app.on_event(InputEvent::Paste("/etc/passwd".into()));
        assert_eq!(picked(&mut app), ("crest.png".into(), true, None));
        key(&mut app, KeyCode::Enter);
        let sent: Vec<_> = commands(&mut receiver)
            .into_iter()
            .filter_map(|command| match command {
                MatrixCmd::Manage(command) => Some(command),
                _ => None,
            })
            .collect();
        assert!(
            matches!(
                sent.as_slice(),
                [ManageCmd::SetRoomAvatar { room_id, source: Source::Bytes { data, .. }, .. }]
                    if room_id == "!a" && **data == *crest
            ),
            "{sent:?}"
        );
    }

    /// Bytes as an avatar never go as a path would: a `Source::Path` handed over (a
    /// shell of another kind) is checked as a typed path is.
    #[test]
    fn a_path_handed_over_is_checked_as_a_typed_one() {
        let (mut app, _receiver) = connected(Platform::Browser);
        own_profile(&mut app);
        let scratch = Scratch::new("handed-path");
        let text = scratch.file("face.png", b"not a picture");
        app.on_files(vec![Picked::Read(Source::Path(text))]);
        assert_eq!(
            own_profile(&mut app).error.as_deref(),
            Some("face.png is not a supported image")
        );
        let face = scratch.file("real.png", &png(8, 8));
        app.on_files(vec![Picked::Read(Source::Path(face.clone()))]);
        assert_eq!(
            own_profile(&mut app).avatar_file,
            Some(Source::Path(PathBuf::from(&face)))
        );
    }

    fn names(app: &App) -> Vec<&str> {
        app.attachments()
            .iter()
            .map(|file| file.name.as_str())
            .collect()
    }

    /// The browser takes seconds to read a photo: it waits in the chat it was chosen for,
    /// not in the one that is open by then, and nothing on screen changes for it.
    #[test]
    fn files_wait_in_the_chat_they_were_chosen_for() {
        let (mut app, mut receiver) = connected(Platform::Browser);
        app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
        type_text(&mut app, "look");
        let place = app.file_place();
        app.open_room(1);
        type_text(&mut app, "hello");
        app.on_files_for(&place, vec![bytes("a.txt", b"a")]);
        assert!(names(&app).is_empty());
        assert_eq!(toast(&app), "The file waits in the chat you left");
        // Two, of which one is there already: that is what is said.
        app.on_files_for(&place, vec![bytes("a.txt", b"a"), bytes("b.txt", b"b")]);
        assert_eq!(toast(&app), "a.txt is already attached");
        app.on_files_for(&place, vec![bytes("c.txt", b"c"), bytes("d.txt", b"d")]);
        assert_eq!(toast(&app), "The files wait in the chat you left");
        // The message written meanwhile goes without them.
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        assert!(
            !sent
                .iter()
                .any(|command| matches!(command, MatrixCmd::SendFiles { .. })),
            "{sent:?}"
        );
        app.open_room(0);
        assert_eq!(names(&app), ["a.txt", "b.txt", "c.txt", "d.txt"]);
        assert_eq!(app.composer.text(), "look");

        // The list or the settings opened in the same chat: nothing gets lost, and what
        // is open stays.
        let place = app.file_place();
        app.perform(Action::OpenPalette);
        app.on_files_for(&place, vec![bytes("e.txt", b"e")]);
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        app.modal = None;
        assert_eq!(names(&app).last(), Some(&"e.txt"));
        // A message being edited takes no files, with the list open or not.
        app.compose_mode = ComposeMode::Edit(0);
        for covered in [false, true] {
            app.help_open = covered;
            app.toast = None;
            app.on_files_for(&place, vec![bytes("f.txt", b"f")]);
            assert_eq!(toast(&app), "Finish editing before attaching a file");
        }
        app.help_open = false;
        app.compose_mode = ComposeMode::Normal;
        assert_eq!(names(&app).last(), Some(&"e.txt"));
    }

    /// Chosen for a room, then a thread of it is opened, or the other way round.
    #[test]
    fn a_thread_and_its_room_are_two_places() {
        let (mut app, _receiver) = connected(Platform::Browser);
        let room = app.file_place();
        assert!(
            room.place
                == Place::Composer {
                    scope: Some(("!a".to_owned(), None)),
                    from_sidebar: false,
                }
        );
        let thread = FilePlace {
            place: Place::Composer {
                scope: Some(("!a".to_owned(), Some("$root".to_owned()))),
                from_sidebar: false,
            },
            ..room.clone()
        };
        app.on_files_for(&thread, vec![bytes("a.txt", b"a")]);
        assert!(names(&app).is_empty());
        assert_eq!(toast(&app), "The file waits in the chat you left");
        app.on_files_for(&room, vec![bytes("b.txt", b"b")]);
        assert_eq!(names(&app), ["b.txt"]);
    }

    /// The chat went, turned into one that cannot be written in, or the login ended.
    #[test]
    fn files_for_a_chat_that_is_gone_go_nowhere() {
        let (mut app, _receiver) = connected(Platform::Browser);
        app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
        app.open_room(1);
        let place = app.file_place();
        app.open_room(0);
        app.rooms[1].kind = RoomKind::Invite;
        app.on_files_for(&place, vec![bytes("a.txt", b"a")]);
        assert_eq!(toast(&app), RoomKind::Invite.pending_hint());
        app.rooms.pop();
        app.on_files_for(&place, vec![bytes("a.txt", b"a")]);
        assert_eq!(toast(&app), "Not attached: that chat is gone");
        assert!(names(&app).is_empty() && app.attach.pending.values().all(Vec::is_empty));

        let place = app.file_place();
        app.attach.clear();
        app.toast = None;
        app.on_files_for(&place, vec![bytes("a.txt", b"a")]);
        assert!(names(&app).is_empty());
        assert_eq!(toast(&app), "");
        app.on_files(vec![bytes("a.txt", b"a")]);
        assert_eq!(names(&app), ["a.txt"]);
    }

    /// A picture for your avatar or a room's never lands in a chat or in another room's
    /// picture view, nor a photo for the chat in an avatar's field.
    #[test]
    fn a_picture_for_a_field_that_is_gone_is_not_used() {
        let (mut app, _receiver) = connected(Platform::Browser);
        let img = png(8, 8);
        let chat = app.file_place();
        own_profile(&mut app);
        let own = app.file_place();
        app.on_files_for(&chat, vec![bytes("photo.png", &img)]);
        assert!(own_profile(&mut app).avatar_file.is_none());
        app.modal = None;
        assert_eq!(names(&app), ["photo.png"]);

        app.on_files_for(&own, vec![bytes("me.png", &img)]);
        assert_eq!(toast(&app), "Picture not used: choose it again");
        assert_eq!(names(&app), ["photo.png"]);

        picture_view(&mut app);
        let room = app.file_place();
        app.on_files_for(&own, vec![bytes("me.png", &img)]);
        assert!(!picked(&mut app).1);
        picture_view(&mut app).room_id = "!b".to_owned();
        app.on_files_for(&room, vec![bytes("room.png", &img)]);
        assert!(!picked(&mut app).1);
        picture_view(&mut app).room_id = "!a".to_owned();
        app.on_files_for(&room, vec![bytes("room.png", &img)]);
        assert!(picked(&mut app).1);

        // Closed and opened again, for the name this time: the picture was given up.
        let profile = || Modal::OwnProfile(OwnProfilePopup::new(None, None));
        app.open_modal(profile());
        let first = app.file_place();
        app.modal = None;
        app.open_modal(profile());
        let focus = own_profile(&mut app).focus;
        app.on_files_for(&first, vec![bytes("me.png", &img)]);
        let form = own_profile(&mut app);
        assert!(form.avatar_file.is_none() && form.focus == focus);
        assert_eq!(toast(&app), "Picture not used: choose it again");

        // Nothing of the room in the logs.
        for place in [&chat, &own, &room] {
            let shown = format!("{place:?}");
            assert!(!shown.contains("!a"), "{shown}");
        }
    }

    #[test]
    fn only_an_idle_avatar_field_is_a_place_for_an_avatar() {
        let (mut app, _receiver) = connected(Platform::Browser);
        // Plain chat -> composer, not avatar.
        assert!(!app.file_place().is_avatar());

        // Idle OwnProfile -> avatar.
        own_profile(&mut app);
        assert!(app.file_place().is_avatar());
        // Busy OwnProfile -> not accepting avatar picks.
        own_profile(&mut app).busy = Some("Saving…");
        assert!(!app.file_place().is_avatar());
        app.modal = None;

        // RoomInfo on main overview -> not avatar.
        let info = InfoPopup::new("!a", "Alpha", RoomKind::Room);
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        assert!(!app.file_place().is_avatar());
        app.modal = None;

        // RoomInfo on Picture subview (idle) -> avatar.
        picture_view(&mut app);
        assert!(app.file_place().is_avatar());
        // Verify on_files routes a valid image into the room picture field (not composer).
        let img = png(8, 8);
        app.on_files(vec![bytes("room.png", &img)]);
        assert!(app.attachments().is_empty());

        // RoomInfo on Picture subview while busy -> not accepting picks.
        picture_view(&mut app).busy = Some("Uploading…");
        assert!(!app.file_place().is_avatar());
    }

    // ----- the metadata of pictures (`remove_picture_metadata`) -----------------------

    fn turn_metadata_removal(app: &mut App) {
        app.perform(Action::Setting(
            crate::modal::Setting::RemovePictureMetadata,
        ));
    }

    /// How the files of the one send among `sent` go.
    fn send_of(sent: &[MatrixCmd]) -> Option<(usize, Metadata)> {
        let mut sends = sent.iter().filter_map(|command| match command {
            MatrixCmd::SendFiles {
                files, metadata, ..
            } => Some((files.len(), *metadata)),
            _ => None,
        });
        let first = sends.next();
        assert!(sends.next().is_none());
        first
    }

    /// With the setting on a picture whose metadata cannot be removed stays in the
    /// composer, with the other files and the text, whether it was picked, pasted or
    /// dropped (its bytes) or is one the browser holds; nothing goes. Turned off, all of it
    /// goes as it is.
    #[test]
    fn a_picture_that_cannot_be_cleaned_stays_in_the_composer_with_all_else() {
        use crate::files::{BIG_FILE, PickedFile};
        use crate::picture_metadata::tests::heic;

        let held = |name: &str, mime: &str, size: u64| {
            Picked::Read(Source::Picked(PickedFile::sized(name, mime, size)))
        };
        let refusal = "its metadata could not be removed";
        let too_large = "too large for the browser to remove its metadata (over 20 MB)";
        for (name, file, why) in [
            ("IMG_1.heic", bytes("IMG_1.heic", &heic()), refusal),
            // Nothing but its bytes says so.
            ("photo", bytes("photo", &heic()), refusal),
            ("IMG_2.heic", held("IMG_2.heic", "", 6_000_000), refusal),
            ("shot", held("shot", "image/avif", 6_000_000), refusal),
            (
                "huge.jpg",
                held("huge.jpg", "image/jpeg", BIG_FILE + 1),
                too_large,
            ),
        ] {
            let (mut app, mut receiver) = connected(Platform::Browser);
            turn_metadata_removal(&mut app);
            commands(&mut receiver);
            type_text(&mut app, "look");
            app.on_files(vec![bytes("notes.txt", b"some notes"), file]);
            assert_eq!(app.attachments().len(), 2);
            for _ in 0..2 {
                key(&mut app, KeyCode::Enter);
                let sent = commands(&mut receiver);
                assert!(
                    !sent.iter().any(|command| matches!(
                        command,
                        MatrixCmd::SendFiles { .. } | MatrixCmd::BigUpload(_)
                    )),
                    "{sent:?}"
                );
                assert_eq!(
                    toast(&app),
                    format!(
                        "Not sent, {why}: {name}. Turn off Remove picture metadata to send it as \
                         it is"
                    )
                );
                assert_eq!(app.attachments().len(), 2);
                assert_eq!(app.composer.text(), "look");
            }
            turn_metadata_removal(&mut app);
            key(&mut app, KeyCode::Enter);
            let sent = commands(&mut receiver);
            assert!(send_of(&sent).is_some_and(|(_, metadata)| metadata == Metadata::Keep));
            assert!(app.attachments().is_empty() && app.composer.is_empty());
        }
    }

    /// What can be cleaned, or may be, goes to the worker, which is told to clean it: also
    /// a picture the browser holds, whose bytes are not looked at here.
    #[test]
    fn the_worker_is_told_with_every_send_whether_to_remove_metadata() {
        use crate::files::PickedFile;
        use crate::matrix::BigUploadCmd;
        use crate::picture_metadata::tests::full;

        let started = |sent: &[MatrixCmd]| {
            sent.iter().find_map(|command| match command {
                MatrixCmd::BigUpload(BigUploadCmd::Start { metadata, .. }) => Some(*metadata),
                _ => None,
            })
        };
        for (on, wanted) in [(false, Metadata::Keep), (true, Metadata::Remove)] {
            let (mut app, mut receiver) = connected(Platform::Browser);
            if on {
                turn_metadata_removal(&mut app);
            }
            commands(&mut receiver);
            let photo = full(image::ImageFormat::Jpeg, 6);
            app.on_files(vec![
                bytes("photo.jpg", &photo),
                // By its bytes a JPEG.
                bytes("IMG_1.heic", &photo),
                bytes("notes.txt", b"some notes"),
            ]);
            key(&mut app, KeyCode::Enter);
            assert_eq!(send_of(&commands(&mut receiver)), Some((3, wanted)));

            for name in ["photo.jpg", "film.mp4", "notes"] {
                let (mut app, mut receiver) = connected(Platform::Browser);
                if on {
                    turn_metadata_removal(&mut app);
                }
                commands(&mut receiver);
                let file = PickedFile::sized(name, "", 6_000_000);
                app.on_files(vec![Picked::Read(Source::Picked(file))]);
                key(&mut app, KeyCode::Enter);
                assert_eq!(started(&commands(&mut receiver)), Some(wanted), "{name}");
            }
        }
    }

    /// Your picture and the room's: the same, from the browser's picker and from a path.
    #[test]
    fn the_worker_is_told_with_every_avatar_whether_to_remove_metadata() {
        let scratch = Scratch::new("avatar-setting");
        let face = scratch.file("face.png", &png(16, 10));
        for (on, wanted) in [(false, Metadata::Keep), (true, Metadata::Remove)] {
            for platform in [Platform::Browser, Platform::Terminal] {
                let given = |app: &mut App| {
                    if platform.is_browser() {
                        app.on_files(vec![bytes("face.png", &png(16, 10))]);
                    } else {
                        type_text(app, &face.display().to_string());
                    }
                    key(app, KeyCode::Enter);
                };
                let (mut app, mut receiver) = connected(platform);
                if on {
                    turn_metadata_removal(&mut app);
                }
                own_profile(&mut app).set_focus(OwnProfilePopup::AVATAR_PATH);
                commands(&mut receiver);
                given(&mut app);
                let sent = commands(&mut receiver);
                assert!(
                    matches!(
                        sent.as_slice(),
                        [MatrixCmd::SetOwnAvatar { metadata, .. }] if *metadata == wanted
                    ),
                    "{sent:?}"
                );

                app.modal = None;
                picture_view(&mut app);
                given(&mut app);
                let sent = commands(&mut receiver);
                assert!(
                    sent.iter().any(|command| matches!(
                        command,
                        MatrixCmd::Manage(ManageCmd::SetRoomAvatar { metadata, .. })
                            if *metadata == wanted
                    )),
                    "{sent:?}"
                );
            }
        }
    }

    #[test]
    fn own_avatar_ready_notice_fits_narrow_phone_widths() {
        let (mut app, _receiver) = connected(Platform::Browser);
        own_profile(&mut app).current_avatar = Some("mxc://example.org/pic".to_owned());
        app.on_files(vec![bytes("face.png", &png(16, 10))]);
        for (w, h, rm) in [(41u16, 23u16, "[Remove avatar]"), (36, 23, "[Remove]")] {
            let shown = screen(&mut app, w, h);
            assert!(
                shown.contains("Picture ready — Set avatar."),
                "{w}x{h}:\n{shown}"
            );
            assert!(shown.contains("[Set avatar]"), "{w}x{h}:\n{shown}");
            assert!(shown.contains(rm), "{w}x{h}:\n{shown}");
        }
    }

    #[test]
    fn reading_files_indicator_shows_counts_narrows_and_clears() {
        let (mut app, _receiver) = connected(Platform::Browser);
        assert_eq!(app.reading_files(), 0);

        app.set_reading_files(1);
        assert_eq!(app.reading_files(), 1);
        assert!(format!("{:?}", app.attach).contains("reading_files: 1"));
        let wide_one = screen(&mut app, 100, 30);
        assert!(wide_one.contains("Reading file…"), "{wide_one}");

        app.set_reading_files(2);
        let wide_two = screen(&mut app, 100, 30);
        assert!(wide_two.contains("Reading 2 files…"), "{wide_two}");

        app.key_bar = true;
        let narrow = screen(&mut app, 41, 23);
        assert!(narrow.contains("Reading…"), "{narrow}");
        assert!(!narrow.contains("Reading 2 files…"), "{narrow}");

        app.attach.clear();
        assert_eq!(app.reading_files(), 0);
        assert!(format!("{:?}", app.attach).contains("reading_files: 0"));
        let cleared = screen(&mut app, 100, 30);
        assert!(!cleared.contains("Reading"), "{cleared}");
    }

    #[test]
    fn late_files_keep_sidebar_focus_and_toast_only_when_composer_is_hidden() {
        // 1. Phone width (41x23): focus stays in Sidebar and toast tells the user it waits.
        let (mut app, _receiver) = connected(Platform::Browser);
        app.key_bar = true;
        let _ = screen(&mut app, 41, 23);
        let place = app.file_place();
        app.set_focus(Pane::Sidebar);
        app.on_files_for(&place, vec![bytes("photo.png", &png(8, 8))]);
        assert_eq!(app.focus, Pane::Sidebar);
        assert_eq!(names(&app), ["photo.png"]);
        assert_eq!(toast(&app), "The file waits in the chat you left");

        app.toast = None;
        app.on_files_for(&place, vec![bytes("one.txt", b"1"), bytes("two.txt", b"2")]);
        assert_eq!(app.focus, Pane::Sidebar);
        assert_eq!(names(&app), ["photo.png", "one.txt", "two.txt"]);
        assert_eq!(toast(&app), "The files wait in the chat you left");

        // 2. Desktop width (100x30): focus stays in Sidebar quietly (composer is visible).
        let (mut app, _receiver) = connected(Platform::Browser);
        let _ = screen(&mut app, 100, 30);
        let place = app.file_place();
        app.set_focus(Pane::Sidebar);
        app.on_files_for(&place, vec![bytes("note.txt", b"hello")]);
        assert_eq!(app.focus, Pane::Sidebar);
        assert_eq!(names(&app), ["note.txt"]);
        assert_eq!(toast(&app), "");

        // 3. Edit mode is still rejected even when focus is in Sidebar.
        app.compose_mode = ComposeMode::Edit(0);
        app.on_files_for(&place, vec![bytes("blocked.txt", b"nope")]);
        assert_eq!(toast(&app), "Finish editing before attaching a file");
        assert_eq!(names(&app), ["note.txt"]);

        // 4. Staying in Timeline still attaches and focuses Composer as before.
        let (mut app, _receiver) = connected(Platform::Browser);
        let _ = screen(&mut app, 100, 30);
        let place = app.file_place();
        app.set_focus(Pane::Timeline);
        app.on_files_for(&place, vec![bytes("pic.png", &png(8, 8))]);
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(names(&app), ["pic.png"]);

        // 5. Pasting or dropping while Sidebar ALREADY had focus focuses Composer (as in 1.9.1)
        // so Enter sends the file instead of opening the room under the sidebar cursor.
        let (mut app, _receiver) = connected(Platform::Browser);
        let _ = screen(&mut app, 100, 30);
        app.set_focus(Pane::Sidebar);
        let place = app.file_place();
        app.on_files_for(&place, vec![bytes("dropped.png", &png(8, 8))]);
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(names(&app), ["dropped.png"]);
        assert_eq!(toast(&app), "");
    }
}
