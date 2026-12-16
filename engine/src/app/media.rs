//! Pictures in the app: fetching what the timeline shows, and the viewer.

use std::fmt;

#[cfg(not(target_family = "wasm"))]
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::images::{EncodeDone, Graphics, ImageStore};
use crate::model::{Attachment, ImageInfo, ImageSource, MediaKind, MediaRef, Message, MsgKind};

/// Navigation metadata for the full-window picture viewer, shared between the gallery
/// viewer and the timeline picture viewer (`ui::image::draw_viewer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerNav {
    /// 1-based chronological place (`1` = oldest, `of` = newest).
    pub at: usize,
    pub of: usize,
    /// Whether there is an older entry (`←` / left `‹`).
    pub older: bool,
    /// Whether there is a newer entry (`→` / right `›`).
    pub newer: bool,
    /// True for a gallery video entry (shows `▶ Play` and `Enter play`).
    pub video: bool,
    /// True when opened from the gallery (`Esc back` instead of `Esc close`).
    pub from_gallery: bool,
}

/// Stable identity of a timeline picture across live updates and resets.
#[derive(Clone, PartialEq, Eq)]
enum PictureKey {
    /// Confirmed server event (survives timeline resets and thread root loading).
    Event(String),
    /// Non-empty local timeline id when there is no event id.
    Local(String),
    /// Fallback for demo/synthetic messages without an event id or local id.
    Demo { index: usize, media_key: String },
}

impl PictureKey {
    fn of(msg_index: usize, message: &Message, media_key: &str) -> Self {
        if let Some(event_id) = message.event_id() {
            Self::Event(event_id.to_owned())
        } else if !message.id.is_empty() {
            Self::Local(message.id.clone())
        } else {
            Self::Demo {
                index: msg_index,
                media_key: media_key.to_owned(),
            }
        }
    }
}

/// One picture collected from the active room's or thread's loaded messages.
struct TimelinePicture {
    key: PictureKey,
    info: ImageInfo,
    attachment: Option<Attachment>,
    name: String,
    size: Option<u64>,
}

/// State while the picture viewer is stepping through the open room's or thread's loaded
/// pictures (never videos, audio, files, stickers, redacted or undecryptable messages).
#[derive(Clone)]
pub(crate) struct TimelineViewer {
    /// Room whose timeline (or open thread) the viewer was opened from.
    room_id: String,
    /// Open thread key when opened inside a thread, else `None` (main room).
    thread_key: Option<String>,
    /// Currently viewed message identity.
    current: PictureKey,
    /// Last known chronological index among the timeline's pictures (for nearest-neighbor
    /// fallback if the viewed message is deleted or changed).
    last_pic_index: usize,
    /// Last `(media_key, name)` opened in `ImageStore`, to detect in-place edits.
    shown_media: (String, String),
    /// Attachment of the currently viewed picture (handles both `m.image` and
    /// picture-as-file `MediaKind::Picture` cleanly).
    pub(crate) attachment: Option<Attachment>,
    /// Filename and stated size of the currently viewed picture.
    pub(crate) name: String,
    pub(crate) size: Option<u64>,
}

/// Hand-written: room IDs, thread IDs, event IDs, media URLs and filenames stay out of logs.
impl fmt::Debug for TimelineViewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineViewer")
            .field("in_thread", &self.thread_key.is_some())
            .field("last_pic_index", &self.last_pic_index)
            .field("has_attachment", &self.attachment.is_some())
            .finish_non_exhaustive()
    }
}

/// Extracts a viewable picture entry from a timeline message, matching `gallery::Kind::Picture`:
/// sent, not redacted/undecryptable/system/read-marker, regular `m.image` (not stickers)
/// or picture-as-file (`MediaKind::Picture`).
fn timeline_picture(msg_index: usize, message: &Message) -> Option<TimelinePicture> {
    if message.state != SendState::Sent
        || matches!(
            message.kind,
            MsgKind::Redacted | MsgKind::Undecryptable | MsgKind::System | MsgKind::ReadMarker
        )
    {
        return None;
    }
    let (info, attachment, name, size) = match (&message.file, &message.image) {
        (Some(file), image) if file.kind == MediaKind::Picture => {
            let info = image.clone().unwrap_or_else(|| ImageInfo {
                key: file.key.clone(),
                source: ImageSource::Matrix(Box::new(MediaRef {
                    full: (*file.source).clone(),
                    thumbnail: None,
                })),
                name: file.name.clone(),
                caption: None,
                dimensions: None,
                size: file.size,
                mime: file.mime.clone(),
                sticker: false,
            });
            (info, Some(file.clone()), file.name.clone(), file.size)
        }
        (Some(_), _) => return None,
        (None, Some(image)) if !image.sticker => (
            image.clone(),
            image.attachment(),
            image.name.clone(),
            image.size,
        ),
        (None, Some(_) | None) => return None,
    };
    let key = PictureKey::of(msg_index, message, &info.key);
    Some(TimelinePicture {
        key,
        info,
        attachment,
        name,
        size,
    })
}

/// What the viewer shows when opened directly on a message: eligible picture (including
/// picture-as-file `MediaKind::Picture`), or fallback `message.image` (e.g. a sticker or
/// unsent local echo, which opens standalone without stepping).
fn openable_picture(
    msg_index: usize,
    message: &Message,
) -> Option<(ImageInfo, Option<TimelinePicture>)> {
    if let Some(pic) = timeline_picture(msg_index, message) {
        return Some((pic.info.clone(), Some(pic)));
    }
    message.image.clone().map(|info| (info, None))
}

const VIEWER_DELETED: &str = "That message was deleted or changed";

impl App {
    /// Sets up pictures for the real terminal. The receiver delivers viewer pictures
    /// that were prepared on another thread; pass them to [`App::on_image_encoded`].
    /// The terminal's alone: the browser has no thread to encode on, and draws no
    /// pictures into cells yet.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn start_images(&mut self, graphics: Graphics) -> UnboundedReceiver<EncodeDone> {
        let (sender, receiver) = unbounded_channel();
        self.images = ImageStore::new(graphics);
        self.images.set_encoder(sender);
        receiver
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn on_image_encoded(&mut self, done: EncodeDone) {
        self.images.on_encoded(done);
        self.dirty = true;
    }

    /// Outcome of a browser `createImageBitmap` decode (`OsRequest::DecodeImage`).
    pub fn on_browser_image_decoded(&mut self, id: u64, result: Result<(u32, u32), String>) {
        if self.images.on_browser_image_decoded(id, result) {
            self.dirty = true;
        }
    }

    /// Sampled RGBA pixels returned by the browser shell for half-block rendering
    /// (`OsRequest::SampleBitmapRgba`). An empty or zero-sized buffer marks failure.
    pub fn on_browser_image_rgba(&mut self, id: u64, width: u32, height: u32, rgba: Vec<u8>) {
        if self.images.on_browser_image_rgba(id, width, height, rgba) {
            self.dirty = true;
        }
    }

    /// Hands any pending room picture and custom emoji picture requests to the worker
    /// immediately.
    pub(super) fn send_avatar_requests(&mut self) {
        for url in self.images.take_avatar_requests() {
            self.send_matrix(MatrixCmd::FetchAvatar { url });
        }
        for url in self.images.take_emote_requests() {
            self.send_matrix(MatrixCmd::FetchEmotePicture { url });
        }
    }

    /// Hands the picture requests of the last frame to the worker.
    pub(super) fn send_image_requests(&mut self) {
        for request in self.images.take_requests() {
            self.send_matrix(MatrixCmd::FetchImage {
                key: request.key,
                media: request.media,
                size: request.size,
                full: request.full,
                max_pixels: request.max_pixels,
            });
        }
        self.send_avatar_requests();
    }

    /// What tells the terminal to free the pictures that are no longer shown (`all`:
    /// every picture, before quitting), for the event loop to write between frames.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn image_cleanup(&mut self, all: bool) -> String {
        self.images.cleanup_sequence(all)
    }

    /// Opens the viewer for the picture of a message. False if it has none.
    pub(super) fn open_image(&mut self, index: usize) -> bool {
        let Some((info, pic)) = self
            .messages()
            .get(index)
            .and_then(|m| openable_picture(index, m))
        else {
            return false;
        };
        if !self.images.enabled() {
            // No pictures in here: the system's viewer shows it instead.
            self.timeline.selected = Some(index);
            return self.save_attachment(true);
        }
        self.cancel_pending_jump();
        self.composer.set_selection(None);
        self.help_open = false;
        self.drop_video();
        // Not one of the gallery's: Esc returns straight to the chat (never opens Gallery).
        self.gallery_behind = None;
        self.confirm_large = None;
        self.timeline_viewer = pic.and_then(|pic| {
            let room_id = self.room_id()?;
            let thread_key = self.thread_key().map(str::to_owned);
            let pics = self.timeline_pictures();
            let last_pic_index = pics.iter().position(|p| p.key == pic.key).unwrap_or(0);
            Some(TimelineViewer {
                room_id,
                thread_key,
                current: pic.key,
                last_pic_index,
                shown_media: (pic.info.key.clone(), pic.name.clone()),
                attachment: pic.attachment,
                name: pic.name,
                size: pic.size,
            })
        });
        self.images.open_viewer(&info);
        // The request goes out with the next frame.
        self.dirty = true;
        true
    }

    /// A click on a picture or playable media selects its message and opens/plays it.
    pub(super) fn click_image(&mut self, index: usize) {
        self.cancel_pending_jump();
        self.set_focus(Pane::Timeline);
        if self.selectable(index) {
            self.timeline.selected = Some(index);
        }
        // Voice, audio, and video play in the browser directly.
        if self.platform.is_browser()
            && self
                .messages()
                .get(index)
                .is_some_and(crate::model::Message::is_video)
        {
            self.open_video(index);
            return;
        }
        let sound = self.messages().get(index).is_some_and(|m| m.is_sound());
        let audio = self.audio_caps();
        let non_picture_file = self.messages().get(index).is_some_and(|m| {
            m.file
                .as_ref()
                .is_some_and(|f| f.kind != MediaKind::Picture)
        });
        if sound && self.timeline.selected == Some(index) && (audio.can_play || audio.selected) {
            // Played (or stopped) in here, as `x` does; where it cannot be (over SSH,
            // without a player), the system's player as before.
            self.perform(crate::action::Action::PlayAudio);
        } else if non_picture_file {
            self.save_attachment(true);
        } else {
            self.open_image(index);
        }
    }

    /// All viewable pictures in the active room's (or open thread's) loaded messages,
    /// in chronological order (oldest first -> newest last).
    fn timeline_pictures(&self) -> Vec<TimelinePicture> {
        self.messages()
            .iter()
            .enumerate()
            .filter_map(|(i, message)| timeline_picture(i, message))
            .collect()
    }

    /// The active timeline picture viewer entry, if open from a message.
    pub(crate) fn timeline_viewed(&self) -> Option<&TimelineViewer> {
        if !self.images.viewer_open() {
            return None;
        }
        self.timeline_viewer.as_ref()
    }

    /// Whether the timeline picture viewer is open for `room_id`.
    pub(super) fn timeline_viewer_in(&self, room_id: &str) -> bool {
        self.timeline_viewer
            .as_ref()
            .is_some_and(|tv| tv.room_id == room_id)
    }

    /// Closes the picture viewer if it belongs to the chat timeline (leaves a gallery
    /// viewer alone, since the gallery belongs to its own room).
    pub(super) fn close_timeline_viewer(&mut self) {
        if self.timeline_viewer.take().is_some() {
            self.images.close_viewer();
            self.dirty = true;
        }
    }

    /// Navigation state for `draw_viewer` and key/click/swipe dispatch:
    /// - Gallery viewer: always `Some` (`from_gallery = true`, `1..=of` oldest -> newest).
    /// - Timeline viewer: `Some` when there are `>= 2` pictures to step through (`from_gallery = false`);
    ///   `None` when only 1 picture (or a standalone sticker/local echo) is shown.
    pub(crate) fn viewer_nav(&self) -> Option<ViewerNav> {
        if !self.images.viewer_open() {
            return None;
        }
        if let Some(view) = self.gallery_view() {
            return Some(ViewerNav {
                at: view.at,
                of: view.of,
                older: view.older,
                newer: view.newer,
                video: view.video,
                from_gallery: true,
            });
        }
        let tv = self.timeline_viewer.as_ref()?;
        if self.chat_closed
            || self.room_id().as_deref() != Some(tv.room_id.as_str())
            || self.thread_key() != tv.thread_key.as_deref()
        {
            return None;
        }
        let pics = self.timeline_pictures();
        if pics.len() < 2 {
            return None;
        }
        let pos = pics.iter().position(|p| p.key == tv.current)?;
        Some(ViewerNav {
            at: pos + 1,
            of: pics.len(),
            older: pos > 0,
            newer: pos + 1 < pics.len(),
            video: false,
            from_gallery: false,
        })
    }

    /// Keeps the timeline picture viewer aligned with live room/thread timeline updates:
    /// reloads if edited, steps to the nearest surviving picture (older first) if deleted
    /// or changed into non-picture media, or closes cleanly when none remain or scope changed.
    pub(super) fn sync_timeline_viewer(&mut self) {
        if !self.images.viewer_open() {
            self.timeline_viewer = None;
            return;
        }
        let Some(tv) = self.timeline_viewer.as_ref() else {
            return;
        };
        if self.chat_closed
            || self.room_id().as_deref() != Some(tv.room_id.as_str())
            || self.thread_key() != tv.thread_key.as_deref()
        {
            self.close_timeline_viewer();
            return;
        }
        let pics = self.timeline_pictures();
        let current = tv.current.clone();
        let last_pic_index = tv.last_pic_index;
        let shown_media = tv.shown_media.clone();
        if let Some(pos) = pics.iter().position(|p| p.key == current) {
            let pic = &pics[pos];
            let next_media = (pic.info.key.clone(), pic.name.clone());
            if let Some(tv) = self.timeline_viewer.as_mut() {
                tv.last_pic_index = pos;
                tv.attachment = pic.attachment.clone();
                tv.name = pic.name.clone();
                tv.size = pic.size;
                tv.shown_media = next_media.clone();
            }
            if next_media != shown_media {
                self.confirm_large = None;
                self.images.open_viewer(&pic.info);
                self.dirty = true;
            }
            return;
        }
        // Viewed message was redacted, deleted, or edited into non-picture media.
        if pics.is_empty() {
            self.timeline_viewer = None;
            self.images.close_viewer();
            self.show_toast(VIEWER_DELETED);
            self.dirty = true;
            return;
        }
        let next_idx = last_pic_index
            .checked_sub(1)
            .map_or(0, |i| i.min(pics.len() - 1));
        let next = &pics[next_idx];
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.current = next.key.clone();
            tv.last_pic_index = next_idx;
            tv.shown_media = (next.info.key.clone(), next.name.clone());
            tv.attachment = next.attachment.clone();
            tv.name = next.name.clone();
            tv.size = next.size;
        }
        self.confirm_large = None;
        self.images.open_viewer(&next.info);
        self.show_toast(VIEWER_DELETED);
        self.dirty = true;
    }

    /// Unified stepping entry point for keys (`←`/`→`, `h`/`l`), on-screen side clicks
    /// (`HitId::ViewerStep`), and browser horizontal swipes (`ShellCommand::ViewerStep`).
    /// `older = true` steps LEFT (older); `older = false` steps RIGHT (newer).
    pub(super) fn step_viewer(&mut self, older: bool) {
        if self.gallery_behind.is_some() {
            self.step_gallery_viewer(older);
        } else {
            self.step_timeline_viewer(older);
        }
    }

    /// Steps the timeline picture viewer to the next older (`older = true`) or newer
    /// (`older = false`) picture in the active room or open thread.
    fn step_timeline_viewer(&mut self, older: bool) {
        self.sync_timeline_viewer();
        let Some(tv) = self.timeline_viewer.as_ref() else {
            return;
        };
        let pics = self.timeline_pictures();
        if pics.len() < 2 {
            return;
        }
        let Some(pos) = pics.iter().position(|p| p.key == tv.current) else {
            return;
        };
        let next_pos = if older {
            if pos == 0 {
                let msg = if self.timeline.reached_start || self.matrix.is_none() {
                    "This is the oldest picture"
                } else {
                    "This is the oldest picture in the loaded messages"
                };
                self.show_toast(msg);
                return;
            }
            pos - 1
        } else {
            if pos + 1 >= pics.len() {
                let msg = if self.timeline.detached && !self.timeline.reached_end {
                    "This is the newest picture in the loaded messages"
                } else {
                    "This is the newest picture"
                };
                self.show_toast(msg);
                return;
            }
            pos + 1
        };
        let next = &pics[next_pos];
        if let Some(tv) = self.timeline_viewer.as_mut() {
            tv.current = next.key.clone();
            tv.last_pic_index = next_pos;
            tv.shown_media = (next.info.key.clone(), next.name.clone());
            tv.attachment = next.attachment.clone();
            tv.name = next.name.clone();
            tv.size = next.size;
        }
        self.confirm_large = None;
        self.images.open_viewer(&next.info);
        self.dirty = true;
    }

    pub(super) fn on_viewer_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if let Some(action) = self
            .keymap
            .lookup_popup_global(code, mods)
            .filter(|a| a.available_on(self.platform))
        {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "lookup_popup_global only returns Action::Quit or Action::Suspend"
            )]
            match action {
                crate::action::Action::Quit => self.quit_asked(),
                crate::action::Action::Suspend => {
                    // As everywhere: the player is its own process group and would
                    // play on while the app is stopped.
                    self.stop_audio();
                    self.stop_recording();
                    self.suspend_requested = true;
                }
                _ => {}
            }
            return;
        }
        let key_event = crate::input::KeyEvent::new(code, mods);
        let timeline_action = self
            .keymap
            .lookup(crate::keymap::Context::Timeline, key_event);
        if code == KeyCode::F(1) || timeline_action == Some(crate::action::Action::ToggleHelp) {
            self.perform(crate::action::Action::ToggleHelp);
            return;
        }
        if timeline_action == Some(crate::action::Action::OpenPalette) {
            self.perform(crate::action::Action::OpenPalette);
            return;
        }
        if timeline_action == Some(crate::action::Action::Save) {
            if !self.save_attachment(false) {
                self.show_toast("This picture cannot be saved");
            }
            return;
        }
        if crate::action::Action::OpenExternal.available_on(self.platform)
            && timeline_action == Some(crate::action::Action::OpenExternal)
        {
            if !self.save_attachment_for(true, crate::action::Action::OpenExternal) {
                self.show_toast("This picture cannot be opened in another program");
            }
            return;
        }
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.viewer_nav().is_some() {
            match (code, mods) {
                (KeyCode::Left, _) if plain => {
                    self.step_viewer(true);
                    return;
                }
                (KeyCode::Right, _) if plain => {
                    self.step_viewer(false);
                    return;
                }
                (KeyCode::Char('h'), KeyModifiers::NONE) => {
                    self.step_viewer(true);
                    return;
                }
                (KeyCode::Char('l'), KeyModifiers::NONE) => {
                    self.step_viewer(false);
                    return;
                }
                _ => {}
            }
        }
        if self.gallery_behind.is_some() && self.on_gallery_viewer_key(code, mods) {
            return;
        }
        match (code, mods) {
            (KeyCode::Esc | KeyCode::Enter, _)
            | (KeyCode::Char('q' | 'o' | ' '), KeyModifiers::NONE) => self.close_viewer(),
            _ => {}
        }
    }

    /// Closes the picture viewer. Opened from the gallery, the gallery's list comes
    /// back, its selection on the entry that was shown last: at once, or, while a
    /// window or the help is over the viewer, once that closes. Opened from a chat
    /// message, returns straight to the chat (or open thread).
    pub(super) fn close_viewer(&mut self) {
        self.timeline_viewer = None;
        self.images.close_viewer();
        if let Some(list) = &mut self.gallery_behind {
            list.viewing = None;
            list.reveal = true;
        }
        self.gallery_back();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::testing::{decoded, kitty, remote_image};
    use crate::model::{ImageInfo, RoomKind};
    use crate::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use tokio::sync::mpsc::UnboundedReceiver;

    const KEY: &str = "mxc://example.org/cat";

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn text(id: &str, body: &str) -> Message {
        Message {
            id: id.into(),
            item: Some(ItemRef::Event(format!("$ev{id}"))),
            sender: "alice".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        }
    }

    fn picture(id: &str, info: ImageInfo) -> Message {
        Message {
            body: format!("🖼  {}", info.name),
            image: Some(info),
            ..text(id, "")
        }
    }

    /// An app with one room, connected to a fake worker, showing `messages`.
    fn app_with(
        graphics: Graphics,
        messages: Vec<Message>,
    ) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.images = ImageStore::new(graphics);
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.rooms[0].messages = messages;
        app.timeline.reached_start = true;
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        frame(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    /// One turn of the event loop's drawing.
    fn frame(app: &mut App, terminal: &mut Terminal<TestBackend>) {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        app.after_draw();
    }

    fn fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if matches!(command, MatrixCmd::FetchImage { .. }) {
                seen.push(command.describe());
            }
        }
        seen
    }

    fn screen(terminal: &Terminal<TestBackend>) -> String {
        format!("{}", terminal.backend())
    }

    /// Row of the first screen line containing `needle`.
    fn row_of(terminal: &Terminal<TestBackend>, needle: &str) -> usize {
        screen(terminal)
            .lines()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", screen(terminal)))
    }

    /// Cells that hold part of a half-block picture, row by row. The test pictures
    /// change colour from every pixel row to the next, so each cell is a half block.
    fn picture_cells(buffer: &Buffer) -> Vec<(u16, u16)> {
        let mut cells = Vec::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if matches!(buffer[(x, y)].symbol(), "▀" | "▄") {
                    cells.push((x, y));
                }
            }
        }
        cells
    }

    fn loaded(width: u32, height: u32) -> MatrixEvent {
        MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Ok(decoded(width, height)),
        }
    }

    #[test]
    fn placeholder_then_picture_without_moving_anything() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                text("1", "before"),
                picture("2", remote_image(KEY, Some((320, 200)))),
                text("3", "after"),
            ],
        );
        // The space is kept from the start, framed and named, and the file is asked for
        // exactly once however often the screen is drawn.
        let before = row_of(&terminal, "before");
        let after = row_of(&terminal, "after");
        let label = row_of(&terminal, "cat.png");
        assert_eq!(after - before, 11, "{}", screen(&terminal));
        assert!(before < label && label < after);
        // The frame of the placeholder starts right under the message before.
        let framed = screen(&terminal)
            .lines()
            .nth(before + 1)
            .unwrap()
            .to_owned();
        assert!(framed.contains('╭') && framed.contains('╮'), "{framed}");
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);

        // The indicator moves with the clock.
        let first = screen(&terminal);
        app.dirty = false;
        app.on_tick();
        assert!(app.dirty);
        frame(&mut app, &mut terminal);
        assert_ne!(first, screen(&terminal));

        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        assert_eq!(row_of(&terminal, "before"), before);
        assert_eq!(row_of(&terminal, "after"), after);
        assert!(!screen(&terminal).contains("cat.png"));
        // 320x200 pixels at 10x20 per cell: 32 columns, 10 rows, two columns in.
        let cells = picture_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 32 * 10);
        let (left, top) = cells[0];
        assert_eq!(top as usize, before + 1);
        assert!(
            cells
                .iter()
                .all(|(x, y)| { (left..left + 32).contains(x) && (top..top + 10).contains(y) })
        );
        // Nothing left to animate, nothing more to fetch.
        app.dirty = false;
        app.on_tick();
        assert!(!app.dirty);
        frame(&mut app, &mut terminal);
        assert!(fetches(&mut commands).is_empty());
    }

    #[test]
    fn a_picture_that_cannot_be_loaded_becomes_one_line() {
        let (mut app, mut terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("1", remote_image(KEY, Some((320, 200)))),
                text("2", "after"),
            ],
        );
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        let line = row_of(&terminal, "cat.png — could not be loaded");
        assert_eq!(row_of(&terminal, "after"), line + 1);
    }

    #[test]
    fn caption_goes_under_the_picture_and_off_shows_text_only() {
        let mut info = remote_image(KEY, Some((320, 200)));
        info.caption = Some("Look at this".into());
        let message = Message {
            body: "🖼  cat.png\nLook at this".into(),
            ..picture("1", info)
        };
        let (mut app, mut terminal, _commands) =
            app_with(Graphics::halfblocks(), vec![message.clone()]);
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        let caption = row_of(&terminal, "Look at this");
        let cells = picture_cells(terminal.backend().buffer());
        assert_eq!(cells.last().unwrap().1 as usize + 1, caption);
        assert!(!screen(&terminal).contains("cat.png"));

        // Off: the file name and the caption as text, nothing fetched, no viewer in here;
        // opening hands the picture to the system's viewer instead.
        let (mut app, mut terminal, mut commands) = app_with(Graphics::off(), vec![message]);
        assert_eq!(
            row_of(&terminal, "cat.png") + 1,
            row_of(&terminal, "Look at this")
        );
        assert!(fetches(&mut commands).is_empty());
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        frame(&mut app, &mut terminal);
        assert!(!app.images.viewer_open());
        assert!(screen(&terminal).contains("Saving cat.png"));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|command| matches!(command, MatrixCmd::SaveFile { open: true, .. })),
            "the picture is saved and opened"
        );
        assert!(
            !sent
                .iter()
                .any(|command| matches!(command, MatrixCmd::FetchImage { .. })),
            "nothing is fetched to be drawn in here"
        );
    }

    #[test]
    fn viewer_opens_by_key_and_closes_with_escape() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                text("1", "before"),
                picture("2", remote_image(KEY, Some((320, 200)))),
            ],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        fetches(&mut commands);

        // A message without a picture has nothing to open.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Up));
        assert_eq!(app.timeline.selected, Some(0));
        app.on_event(key(KeyCode::Char('o')));
        assert!(!app.images.viewer_open());

        app.on_event(key(KeyCode::Down));
        assert_eq!(app.timeline.selected, Some(1));
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open());
        frame(&mut app, &mut terminal);
        // The whole file is fetched; meanwhile the viewer says so and covers the rest.
        assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);
        let shown = screen(&terminal);
        assert!(shown.contains("Loading cat.png"), "{shown}");
        assert!(shown.contains("cat.png · 320×200 · 2.0 kB"), "{shown}");
        assert!(!shown.contains("before"));
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
        // Keys belong to the viewer while it is open.
        app.on_event(key(KeyCode::Char('r')));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.images.viewer_open());

        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(1600, 1000)),
        });
        frame(&mut app, &mut terminal);
        let shown = screen(&terminal);
        assert!(!shown.contains("Loading"));
        assert!(shown.contains("cat.png · 1600×1000 · 2.0 kB"), "{shown}");
        // As large as fits into 78x28 cells: limited by the height, 1600x1000 at
        // 10x20 per cell is 78x25 after scaling by the width.
        let cells = picture_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 78 * 25, "{shown}");

        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("before"));
        // Back in the timeline, with the message still selected.
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.timeline.selected, Some(1));
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 32 * 10);
    }

    #[test]
    fn viewer_opens_and_closes_by_click_and_reports_failure() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        fetches(&mut commands);
        let (x, y) = picture_cells(terminal.backend().buffer())[40];
        app.on_event(click(x, y));
        assert!(app.images.viewer_open());
        assert_eq!(app.timeline.selected, Some(0));
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);

        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Err("too large to show (34 MB)".into()),
        });
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("cat.png: too large to show (34 MB)"));

        // The wheel does not scroll what is behind; a click anywhere closes.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 40,
            row: 10,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.timeline.scroll, 0);
        app.on_event(click(40, 10));
        assert!(!app.images.viewer_open());
    }

    #[test]
    fn clicking_a_failed_picture_tries_again() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        fetches(&mut commands);
        let row = row_of(&terminal, "could not be loaded") as u16;
        app.on_event(click(40, row));
        assert!(app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(320, 200)),
        });
        app.on_event(key(KeyCode::Esc));
        frame(&mut app, &mut terminal);
        assert!(!screen(&terminal).contains("could not be loaded"));
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 32 * 10);
    }

    #[test]
    fn pictures_scrolled_half_out_are_cropped_and_only_near_ones_are_fetched() {
        let mut messages: Vec<Message> = (0..60)
            .map(|n| text(&format!("t{n}"), &format!("line {n}")))
            .collect();
        // One far up, one a little above the newest screenful.
        messages[2] = picture(
            "far",
            remote_image("mxc://example.org/far", Some((320, 200))),
        );
        messages[30] = picture("near", remote_image(KEY, Some((320, 200))));
        let (mut app, mut terminal, mut commands) = app_with(Graphics::halfblocks(), messages);
        // Not on screen yet, but within a page of it: fetched ahead. The far one is not.
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
        assert!(app.images.is_loading(KEY));
        app.on_matrix(loaded(320, 200));
        let timeline_rows = 1..row_of(&terminal, "Type a message") as u16 - 1;

        // Scroll up row by row: the picture comes in over the top edge, is shown in
        // full, and leaves over the bottom edge.
        let mut seen = Vec::new();
        let mut frames = Vec::new();
        for _ in 0..45 {
            app.timeline.scroll += 1;
            frame(&mut app, &mut terminal);
            let buffer = terminal.backend().buffer();
            let cells = picture_cells(buffer);
            assert_eq!(cells.len() % 32, 0);
            // Never outside the timeline.
            assert!(cells.iter().all(|(_, y)| timeline_rows.contains(y)));
            seen.push(cells.len() / 32);
            // The colours down the left edge tell which rows of the picture these are.
            let left: Vec<_> = cells
                .iter()
                .step_by(32)
                .map(|(x, y)| (buffer[(*x, *y)].fg, buffer[(*x, *y)].bg))
                .collect();
            frames.push(left);
        }
        assert!(
            seen.windows(2).all(|pair| pair[0].abs_diff(pair[1]) <= 1),
            "{seen:?}"
        );
        let full = seen
            .iter()
            .position(|rows| *rows == 10)
            .expect("shown in full");
        let entering = seen.iter().position(|rows| *rows == 4).unwrap();
        let leaving = seen.iter().rposition(|rows| *rows == 4).unwrap();
        assert!(entering < full && full < leaving, "{seen:?}");
        assert_eq!(seen.last(), Some(&0), "{seen:?}");
        // Cut by the top edge, its lower rows are shown; cut by the bottom edge, its
        // upper rows.
        assert_eq!(frames[entering][..], frames[full][6..]);
        assert_eq!(frames[leaving][..], frames[full][..4]);
        assert_ne!(frames[entering], frames[leaving]);

        // Only far up is the other picture wanted.
        app.timeline.scroll = usize::MAX;
        frame(&mut app, &mut terminal);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
    }

    #[test]
    fn the_view_stays_put_when_a_picture_below_turns_out_smaller() {
        let mut messages: Vec<Message> = (0..60)
            .map(|n| text(&format!("t{n}"), &format!("line {n}")))
            .collect();
        // The sender did not say how large the picture is.
        messages[57] = picture("p", remote_image(KEY, None));
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), messages);
        // Scrolled up so that the picture is just below the view, but near enough to
        // have been asked for.
        app.timeline.scroll = 14;
        frame(&mut app, &mut terminal);
        let before = (row_of(&terminal, "line 40"), row_of(&terminal, "line 52"));
        assert!(!screen(&terminal).contains("cat.png"));
        assert!(!screen(&terminal).contains("line 53"));
        assert!(app.images.is_loading(KEY));

        // Much flatter than the space that was kept for it.
        app.on_matrix(loaded(400, 40));
        frame(&mut app, &mut terminal);
        let after = (row_of(&terminal, "line 40"), row_of(&terminal, "line 52"));
        assert_eq!(before, after);
        assert!(!screen(&terminal).contains("line 53"));
        // At the bottom the picture now takes two rows instead of eight.
        app.timeline.scroll = 0;
        frame(&mut app, &mut terminal);
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 40 * 2);
    }

    #[test]
    fn switching_rooms_resizing_and_themes_leave_no_picture_behind() {
        let (mut app, mut terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
        app.rooms[1].messages = vec![text("b1", "nothing to see")];
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 320);

        app.perform(Action::CycleTheme);
        frame(&mut app, &mut terminal);
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 320);

        // Narrower than the picture: it is fitted to the pane again.
        terminal.backend_mut().resize(36, 20);
        app.on_event(InputEvent::Resize(36, 20));
        frame(&mut app, &mut terminal);
        let cells = picture_cells(terminal.backend().buffer());
        assert!(!cells.is_empty() && cells.len() < 320);
        assert!(cells.iter().all(|(x, _)| *x < 35));

        terminal.backend_mut().resize(80, 30);
        app.on_event(InputEvent::Resize(80, 30));
        app.open_room(1);
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("nothing to see"));
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
    }

    /// The symbol of the first cell of a kitty picture, if one is on screen.
    fn kitty_cells(buffer: &Buffer) -> Vec<(u16, u16, String)> {
        let mut cells = Vec::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                if symbol.contains('\u{10EEEE}') {
                    cells.push((x, y, symbol.to_owned()));
                }
            }
        }
        cells
    }

    #[test]
    fn kitty_pictures_are_sent_once_and_live_in_cells() {
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![
                text("0", "before"),
                picture("1", remote_image(KEY, Some((320, 200)))),
            ],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 32 * 10);
        // The first cell carries the picture itself to the terminal, once.
        assert!(cells[0].2.starts_with("\x1b_G"));
        assert!(
            cells[1..]
                .iter()
                .all(|(_, _, symbol)| !symbol.contains('\x1b'))
        );
        frame(&mut app, &mut terminal);
        let again = kitty_cells(terminal.backend().buffer());
        assert_eq!(again.len(), 320);
        assert!(again.iter().all(|(_, _, symbol)| !symbol.contains('\x1b')));
        assert!(app.images.cleanup_sequence(false).is_empty());

        // A popup on top simply replaces the cells it covers.
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).len() < 320);
        app.perform(Action::ToggleHelp);

        // Scrolled half out: the remaining rows, and nothing is sent again.
        for n in 0..40 {
            app.rooms[0]
                .messages
                .push(text(&format!("x{n}"), &format!("more {n}")));
        }
        app.timeline_rev += 1;
        app.timeline.scroll = usize::MAX;
        frame(&mut app, &mut terminal);
        // Day line, name and "before" are above the picture: this hides four of its rows.
        app.timeline.scroll -= 7;
        frame(&mut app, &mut terminal);
        let cropped = kitty_cells(terminal.backend().buffer());
        assert_eq!(cropped.len(), 32 * 6, "{}", screen(&terminal));
        assert!(
            cropped
                .iter()
                .all(|(_, _, symbol)| !symbol.contains('\x1b'))
        );

        // After a resize the terminal may have forgotten it: sent again, old one freed.
        app.timeline.scroll = usize::MAX;
        app.on_event(InputEvent::Resize(80, 30));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert!(cells[0].2.starts_with("\x1b_G"));
        assert!(
            app.images
                .cleanup_sequence(false)
                .starts_with("\x1b_Ga=d,d=I,i=")
        );
    }

    #[test]
    fn a_kitty_picture_arriving_under_a_popup_is_sent_when_the_popup_is_gone() {
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.perform(Action::ToggleHelp);
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        // Nothing was transmitted into cells the popup might cover.
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 320);
        assert!(cells[0].2.starts_with("\x1b_G"));
    }

    #[test]
    fn a_failure_dropped_from_the_cache_is_tried_again() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("1", remote_image(KEY, Some((320, 200)))),
                text("2", "after"),
            ],
        );
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        let line = row_of(&terminal, "could not be loaded");
        assert_eq!(row_of(&terminal, "after"), line + 1);
        fetches(&mut commands);

        // Many other pictures come and go until the cache drops the failure.
        for n in 0..300 {
            let other = remote_image(&format!("mxc://example.org/other{n}"), None);
            app.images.begin_frame();
            app.images.request(&other);
            app.images.on_loaded(&other.key, false, Err("no".into()));
        }
        app.images.take_requests();
        assert!(!app.images.is_loading(KEY));
        // The row does not keep saying "could not be loaded" for a picture nobody
        // remembers failing: its space is back and it is asked for again.
        frame(&mut app, &mut terminal);
        assert!(!screen(&terminal).contains("could not be loaded"));
        assert!(row_of(&terminal, "after") - row_of(&terminal, "cat.png") > 2);
        assert_eq!(fetches(&mut commands), ["FetchImage(full: false)"]);
    }

    #[test]
    fn logging_out_forgets_all_pictures_and_closes_the_viewer() {
        let (mut app, mut terminal, mut commands) = app_with(
            kitty(),
            vec![picture("1", remote_image(KEY, Some((320, 200))))],
        );
        app.on_matrix(loaded(320, 200));
        frame(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(640, 400)),
        });
        frame(&mut app, &mut terminal);
        assert!(app.images.viewer_open());
        assert!(!kitty_cells(terminal.backend().buffer()).is_empty());
        app.images.cleanup_sequence(false);
        fetches(&mut commands);

        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(!app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        // The terminal is told to free both pictures it was sent.
        assert_eq!(
            app.images
                .cleanup_sequence(false)
                .matches("a=d,d=I")
                .count(),
            2
        );

        // The next account starts from nothing: a result that was still on its way
        // is ignored, and the same picture would be fetched anew.
        app.on_matrix(loaded(320, 200));
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Ok(decoded(640, 400)),
        });
        assert!(!app.images.viewer_open());
        let info = remote_image(KEY, None);
        assert_eq!(
            app.images.slot(&info, 80),
            crate::images::Slot::Cells(24, 8)
        );
        app.images.begin_frame();
        app.images.request(&info);
        assert_eq!(app.images.take_requests().len(), 1);
    }

    fn emote_fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::FetchEmotePicture { url } = command {
                seen.push(url);
            }
        }
        seen
    }

    /// A message with custom emoji `names` in its text (their pictures at
    /// `mxc://example.org/<name>`) and a reaction made with `:party:`.
    fn with_emoji(id: &str, names: &[&str]) -> Message {
        let html: String = names
            .iter()
            .map(|name| {
                format!("<img data-mx-emoticon src=\"mxc://example.org/{name}\" alt=\":{name}:\"> ")
            })
            .collect();
        Message {
            html: Some(format!("look {html}here")),
            reactions: vec![crate::model::Reaction {
                key: "mxc://example.org/party".into(),
                count: 3,
                own: false,
                failed: false,
            }],
            ..text(id, "look here")
        }
    }

    #[test]
    fn custom_emoji_become_pictures_when_they_arrive() {
        let (mut app, mut terminal, mut commands) =
            app_with(kitty(), vec![with_emoji("1", &["blob"])]);
        // Their names until the pictures are there; both are asked for, once.
        assert!(screen(&terminal).contains("look :blob: here"));
        assert!(screen(&terminal).contains(" :?: 3 "));
        assert_eq!(
            emote_fetches(&mut commands),
            ["mxc://example.org/blob", "mxc://example.org/party"]
        );
        frame(&mut app, &mut terminal);
        assert!(emote_fetches(&mut commands).is_empty());
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());

        // One arrives: the rows are laid out again, two cells kept for it and the
        // picture in them, the data travelling in the first.
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/blob".into(),
            result: Ok(decoded(64, 64)),
        });
        frame(&mut app, &mut terminal);
        let row = row_of(&terminal, "look") as u16;
        assert!(!screen(&terminal).contains(":blob:"));
        let buffer = terminal.backend().buffer();
        let look = (0..buffer.area.width - 4)
            .find(|&x| (0..4).all(|n| buffer[(x + n, row)].symbol() == &"look"[n as usize..][..1]))
            .unwrap();
        // Right after "look ", where the name was.
        let cells = kitty_cells(buffer);
        assert_eq!(cells.len(), 2);
        assert_eq!((cells[0].0, cells[0].1), (look + 5, row));
        assert_eq!((cells[1].0, cells[1].1), (look + 6, row));
        assert!(cells[0].2.starts_with("\x1b_G"));
        assert_eq!(buffer[(look + 7, row)].symbol(), " ");
        assert_eq!(buffer[(look + 8, row)].symbol(), "h");
        // The reaction's picture failed: it keeps its name.
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/party".into(),
            result: Err("could not be loaded".into()),
        });
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains(" :?: 3 "));
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
        assert!(emote_fetches(&mut commands).is_empty());
    }

    #[test]
    fn a_screen_of_new_custom_emoji_is_fetched_a_few_at_a_time() {
        let names: Vec<String> = (0..20).map(|n| format!("e{n}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut app, mut terminal, mut commands) =
            app_with(kitty(), vec![with_emoji("1", &names)]);
        let first = emote_fetches(&mut commands);
        assert_eq!(first.len(), crate::images::EMOTE_IN_FLIGHT);
        frame(&mut app, &mut terminal);
        assert!(emote_fetches(&mut commands).is_empty());
        // Each answer lets one more go.
        app.on_matrix(MatrixEvent::EmotePicture {
            url: first[0].clone(),
            result: Ok(decoded(64, 64)),
        });
        frame(&mut app, &mut terminal);
        assert_eq!(emote_fetches(&mut commands).len(), 1);

        // Without kitty's protocol, none at all.
        for graphics in [Graphics::halfblocks(), Graphics::off()] {
            let (_app, terminal, mut commands) = app_with(graphics, vec![with_emoji("1", &names)]);
            assert!(emote_fetches(&mut commands).is_empty());
            assert!(screen(&terminal).contains(":e0:"));
        }
    }

    #[test]
    fn a_custom_emoji_arriving_under_a_popup_is_sent_when_the_popup_is_gone() {
        let (mut app, mut terminal, _commands) =
            app_with(kitty(), vec![with_emoji("1", &["blob"])]);
        app.perform(Action::ToggleHelp);
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/blob".into(),
            result: Ok(decoded(64, 64)),
        });
        frame(&mut app, &mut terminal);
        // Its cells are kept, but nothing went to the terminal under the popup.
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(cells[0].2.starts_with("\x1b_G"));
    }

    const BLOB: &str = "<img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\">";

    /// A message whose text is `html`.
    fn formatted(id: &str, html: String) -> Message {
        Message {
            html: Some(html),
            ..text(id, "text")
        }
    }

    fn blob_arrives(app: &mut App) {
        app.on_matrix(MatrixEvent::EmotePicture {
            url: "mxc://example.org/blob".into(),
            result: Ok(decoded(64, 64)),
        });
    }

    /// Cells that carry a picture's data to the terminal.
    fn transmissions(terminal: &Terminal<TestBackend>) -> Vec<(u16, u16)> {
        kitty_cells(terminal.backend().buffer())
            .into_iter()
            .filter(|cell| cell.2.starts_with("\x1b_G"))
            .map(|(x, y, _)| (x, y))
            .collect()
    }

    /// Draws a few more frames with nothing changed, as a clock or a sync would: the
    /// picture neither goes to the terminal again nor is freed there, the cells in
    /// view keep showing it, and no frame asks for another.
    fn stays_put(app: &mut App, terminal: &mut Terminal<TestBackend>, shown: &[(u16, u16)]) {
        for _ in 0..3 {
            app.dirty = false;
            frame(app, terminal);
            assert!(!app.dirty);
            assert!(transmissions(terminal).is_empty());
            assert!(app.images.cleanup_sequence(false).is_empty());
            let cells: Vec<(u16, u16)> = kitty_cells(terminal.backend().buffer())
                .into_iter()
                .map(|(x, y, _)| (x, y))
                .collect();
            assert_eq!(cells, shown);
        }
    }

    /// The popup's rectangle on screen.
    fn completion_popup(app: &App, terminal: &Terminal<TestBackend>) -> ratatui::layout::Rect {
        let area = terminal.backend().buffer().area;
        (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .find_map(|(x, y)| match app.hits.at_rect(x, y) {
                Some((rect, crate::ui::hit::HitId::Overlay)) => Some(rect),
                _ => None,
            })
            .expect("the completion popup is open")
    }

    #[test]
    fn a_custom_emoji_under_the_completion_popup_leaves_its_data_to_a_copy_in_view() {
        // The same emoji twice: on the right of a line, and at the start of the next.
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![
                formatted("1", format!("{} {BLOB}", "a".repeat(30))),
                formatted("2", format!("{BLOB} and more")),
            ],
        );
        blob_arrives(&mut app);
        // A mention typed far to the right: the popup opens over the first one.
        app.on_matrix(MatrixEvent::RoomMembers {
            room_id: "!a".into(),
            members: vec![crate::complete::Member {
                user_id: "@alice:example.org".into(),
                display_name: "Alice".into(),
            }],
            can_mention_room: false,
        });
        app.perform(Action::Focus(Pane::Composer));
        for c in format!("{} @al", "b".repeat(28)).chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(!app.dirty);
        let popup = completion_popup(&app, &terminal);
        let first = (
            row_of(&terminal, "aaaa") as u16,
            row_of(&terminal, "and more") as u16,
        );
        let cells = kitty_cells(terminal.backend().buffer());
        // Only the second one is in view, and it carries the data itself.
        assert_eq!(cells.len(), 2, "{}", screen(&terminal));
        assert_eq!(cells[0].1, first.1);
        assert!(!popup.contains(ratatui::layout::Position::new(cells[0].0, cells[0].1)));
        assert!(popup.y <= first.0 && first.0 < popup.bottom());
        assert_eq!(transmissions(&terminal), [(cells[0].0, cells[0].1)]);
        // Nothing was painted over, nothing is freed, nothing is sent again while
        // the popup stays.
        assert!(app.images.cleanup_sequence(false).is_empty());
        let shown = [(cells[0].0, cells[0].1), (cells[1].0, cells[1].1)];
        stays_put(&mut app, &mut terminal, &shown);

        // Closed: the first one shows too, without being sent again.
        app.on_event(key(KeyCode::Esc));
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(!app.dirty);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert!(transmissions(&terminal).is_empty());
        assert!(app.images.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn someone_newly_ignored_in_place_of_another_shows_no_emoji_pictures() {
        let message = Message {
            sender_id: Some("@alice:example.org".into()),
            ..formatted("1", format!("look {BLOB} here"))
        };
        let (mut app, mut terminal, _commands) = app_with(kitty(), vec![message]);
        app.ignored_users = ["@bob:example.org".to_owned()].into();
        blob_arrives(&mut app);
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
        // The list changes with its length kept: Bob is not ignored any more, Alice is.
        app.ignored_users = ["@alice:example.org".to_owned()].into();
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        assert!(screen(&terminal).contains("look :blob: here"));
    }

    #[test]
    fn a_custom_emoji_under_a_corner_pill_leaves_its_data_to_a_copy_in_view() {
        // The same emoji twice in the bottom line: at its start, where the pill of
        // newer messages being loaded goes, and further on.
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![formatted("1", format!("{BLOB} {} {BLOB}", "a".repeat(30)))],
        );
        app.timeline.loading_newer = true;
        blob_arrives(&mut app);
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(!app.dirty);
        let row = row_of(&terminal, "aaaa") as u16;
        assert!(screen(&terminal).contains("loading newer messages"));
        assert_eq!(
            row,
            row_of(&terminal, "loading newer messages") as u16,
            "{}",
            screen(&terminal)
        );
        let cells = kitty_cells(terminal.backend().buffer());
        // The first one is under the pill; the second one carries the data.
        assert_eq!(cells.len(), 2, "{}", screen(&terminal));
        assert!(cells.iter().all(|cell| cell.1 == row));
        assert_eq!(transmissions(&terminal), [(cells[0].0, row)]);
        assert!(app.images.cleanup_sequence(false).is_empty());
        let shown = [(cells[0].0, row), (cells[1].0, row)];
        stays_put(&mut app, &mut terminal, &shown);

        // Loaded: the first one shows too, without being sent again.
        app.timeline.loading_newer = false;
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert!(transmissions(&terminal).is_empty());
        assert!(app.images.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn a_picture_whose_corner_is_under_the_completion_popup_waits_for_it_to_close() {
        // Five rows high, at the bottom of the view; its data travels in its top left
        // corner.
        let (mut app, mut terminal, _commands) = app_with(
            kitty(),
            vec![picture("1", remote_image(KEY, Some((320, 100))))],
        );
        app.on_matrix(loaded(320, 100));
        frame(&mut app, &mut terminal);
        let corner = transmissions(&terminal);
        assert_eq!(corner.len(), 1);
        let corner = corner[0];
        // The terminal forgets it (as after a resize), and a shortcode at the start of
        // the draft opens the popup over that corner.
        app.images.forget_encoded();
        app.images.cleanup_sequence(false);
        app.perform(Action::Focus(Pane::Composer));
        for c in ":sm".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        frame(&mut app, &mut terminal);
        let popup = completion_popup(&app, &terminal);
        assert!(
            popup.contains(ratatui::layout::Position::new(corner.0, corner.1)),
            "{}",
            screen(&terminal)
        );
        // Nothing went to the terminal to be painted over, so nothing has to be freed
        // or sent again.
        for _ in 0..2 {
            assert!(transmissions(&terminal).is_empty());
            assert!(app.images.cleanup_sequence(false).is_empty());
            frame(&mut app, &mut terminal);
        }

        app.on_event(key(KeyCode::Esc));
        frame(&mut app, &mut terminal);
        assert_eq!(transmissions(&terminal), [corner]);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 32 * 5);
    }

    /// An app connected to a fake worker with `count` rooms, each with a picture.
    fn app_with_rooms(
        graphics: Graphics,
        count: usize,
    ) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, mut terminal, commands) = app_with(graphics, Vec::new());
        let rooms = (0..count)
            .map(|n| RoomSummary {
                encrypted: false,
                id: format!("!r{n}"),
                name: format!("Room {n:02}"),
                category: RoomCategory::Room,
                notifications: 0,
                server_notifications: 0,
                mention: false,
                mentions: 0,
                unread: false,
                marked_unread: false,
                preview: None,
                avatar: Some(format!("mxc://example.org/avatar{n}")),
                alias: None,
                direct: false,
                muted: false,
                call_participants: 0,
                lineage: Default::default(),
            })
            .collect();
        app.on_matrix(MatrixEvent::Rooms(rooms));
        frame(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    fn avatar_fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::FetchAvatar { url } = command {
                seen.push(url);
            }
        }
        seen
    }

    fn avatar(n: usize, ok: bool) -> MatrixEvent {
        MatrixEvent::Avatar {
            url: format!("mxc://example.org/avatar{n}"),
            result: if ok {
                Ok(decoded(96, 96))
            } else {
                Err("could not be loaded".into())
            },
        }
    }

    #[test]
    fn a_room_cut_by_the_edge_of_the_list_shows_half_its_picture() {
        let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 40);
        app.room_previews = true;
        frame(&mut app, &mut terminal);
        for n in 0..40 {
            app.on_matrix(avatar(n, true));
        }
        // Rows of picture cells per screen line, top to bottom.
        let lines = |terminal: &Terminal<TestBackend>| -> Vec<(u16, usize)> {
            let mut per_line: std::collections::BTreeMap<u16, usize> = Default::default();
            for (_, y, _) in kitty_cells(terminal.backend().buffer()) {
                *per_line.entry(y).or_default() += 1;
            }
            per_line.into_iter().collect()
        };
        // Whole rooms: every picture line has the four cells of one picture, and
        // lines come in pairs. Then scroll by a single line, so that the first room
        // loses its upper line and the last one its lower line.
        app.sidebar.scroll = 1;
        frame(&mut app, &mut terminal);
        let even = lines(&terminal);
        app.sidebar.scroll = 2;
        frame(&mut app, &mut terminal);
        let odd = lines(&terminal);
        for shown in [&even, &odd] {
            assert!(shown.iter().all(|(_, cells)| *cells == 4), "{shown:?}");
        }
        // Every line of the list below the heading carries a picture in both cases:
        // a half picture at an edge, not a blank or a bare tile.
        let list_lines = |shown: &Vec<(u16, usize)>| shown.len();
        assert_eq!(list_lines(&even), list_lines(&odd));
        let first_even = even.first().unwrap().0;
        let first_odd = odd.first().unwrap().0;
        assert_eq!(
            first_even, first_odd,
            "the top line has a picture either way"
        );
    }

    #[test]
    fn room_pictures_replace_the_tile_for_visible_rows_only() {
        let (mut app, mut terminal, mut commands) = app_with_rooms(kitty(), 60);
        // Asked for once, and only for the rooms on screen: 25 rows of list below
        // the filter line and quick-filter chips, one of them the section title.
        let wanted = avatar_fetches(&mut commands);
        assert_eq!(wanted.len(), 24, "{wanted:?}");
        assert!(wanted.contains(&"mxc://example.org/avatar0".to_owned()));
        assert!(!wanted.contains(&"mxc://example.org/avatar40".to_owned()));
        frame(&mut app, &mut terminal);
        assert!(avatar_fetches(&mut commands).is_empty());

        // Until it is there, the tile with the initial.
        let row = row_of(&terminal, "Room 03") as u16;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, row)].symbol(), "R");
        assert!(kitty_cells(buffer).is_empty());

        app.on_matrix(avatar(3, true));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        // Exactly the tile's two cells, the picture itself travelling in the first.
        assert_eq!(cells.len(), 2);
        assert_eq!((cells[0].0, cells[0].1), (2, row));
        assert_eq!((cells[1].0, cells[1].1), (3, row));
        assert!(cells[0].2.starts_with("\x1b_G"));
        // The row is otherwise as before, and the others keep their tiles.
        assert!(screen(&terminal).contains("Room 03"));
        assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "R");
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(!cells[0].2.contains('\x1b'));

        // A failure keeps the tile and says nothing.
        app.on_matrix(avatar(4, false));
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
        assert!(!screen(&terminal).contains("could not"));
        assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "R");
        assert!(avatar_fetches(&mut commands).is_empty());

        // Scrolled: the picture moves with its row or leaves with it, and the rows
        // that come into view are asked for.
        app.sidebar.scroll = 2;
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!((cells.len(), cells[0].1), (2, row - 2));
        assert_eq!(avatar_fetches(&mut commands).len(), 2);
        app.sidebar.scroll = 30;
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());

        // Filtered down to that room, it is shown again without being sent again.
        app.sidebar.scroll = 0;
        app.sidebar.filter = "Room 03".into();
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(!cells[0].2.contains('\x1b'));
        app.sidebar.filter.clear();
        avatar_fetches(&mut commands);

        // The room list hidden in a narrow window: nothing of it stays.
        terminal.backend_mut().resize(50, 20);
        app.on_event(InputEvent::Resize(50, 20));
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        // Back: after a resize it is sent to the terminal again.
        terminal.backend_mut().resize(80, 30);
        app.on_event(InputEvent::Resize(80, 30));
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(cells[0].2.starts_with("\x1b_G"));
        app.images.cleanup_sequence(false);

        // Logging out forgets them and has the terminal free its copy.
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(
            app.images
                .cleanup_sequence(false)
                .matches("a=d,d=I")
                .count(),
            1
        );
        // One that was still on its way is ignored.
        app.on_matrix(avatar(5, true));
        assert!(app.images.take_avatar_requests().is_empty());
    }

    #[test]
    fn a_room_picture_arriving_under_a_popup_waits_for_it_to_close() {
        let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 3);
        app.perform(Action::ToggleHelp);
        app.on_matrix(avatar(0, true));
        frame(&mut app, &mut terminal);
        assert!(kitty_cells(terminal.backend().buffer()).is_empty());
        app.perform(Action::ToggleHelp);
        frame(&mut app, &mut terminal);
        let cells = kitty_cells(terminal.backend().buffer());
        assert_eq!(cells.len(), 2);
        assert!(cells[0].2.starts_with("\x1b_G"));
        // The highlight of the open room is still there around the picture.
        let row = cells[0].1;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, row)].bg, buffer[(8, row)].bg);
        assert_eq!(
            buffer[(1, row)].bg,
            app.theme.style(crate::theme::Role::RoomActive).bg.unwrap()
        );
    }

    #[test]
    fn two_rooms_sharing_a_picture_send_it_once() {
        let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 3);
        app.rooms[1].avatar = app.rooms[0].avatar.clone();
        app.on_matrix(avatar(0, true));
        frame(&mut app, &mut terminal);
        let transmissions = |terminal: &Terminal<TestBackend>| {
            kitty_cells(terminal.backend().buffer())
                .iter()
                .filter(|cell| cell.2.starts_with("\x1b_G"))
                .count()
        };
        // Both rooms show it (4 cells), the data travels in one of them.
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert_eq!(transmissions(&terminal), 1);
        // And it stays sent: later frames neither delete nor repeat it.
        for _ in 0..3 {
            app.dirty = true;
            frame(&mut app, &mut terminal);
            assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
            assert_eq!(transmissions(&terminal), 0);
            assert!(app.images.cleanup_sequence(false).is_empty());
        }
    }

    #[test]
    fn without_real_graphics_rooms_keep_their_tiles() {
        for graphics in [Graphics::halfblocks(), Graphics::off()] {
            let (mut app, mut terminal, mut commands) = app_with_rooms(graphics, 5);
            assert!(avatar_fetches(&mut commands).is_empty());
            app.on_matrix(avatar(0, true));
            frame(&mut app, &mut terminal);
            let row = row_of(&terminal, "Room 01") as u16;
            assert_eq!(terminal.backend().buffer()[(2, row)].symbol(), "R");
            assert!(picture_cells(terminal.backend().buffer()).is_empty());
        }
    }

    #[test]
    fn image_messages_cannot_be_edited_into_text() {
        let mut message = picture("1", remote_image(KEY, Some((320, 200))));
        message.own = true;
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), vec![message]);
        app.on_event(key(KeyCode::Up));
        app.perform(Action::Edit);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("cannot be edited"));
    }

    #[test]
    fn demo_has_a_picture() {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let design = app.rooms.iter().position(|r| r.name == "design").unwrap();
        app.open_room(design);
        frame(&mut app, &mut terminal);
        // Drawn at once, without a server: 480x270 fits into 40x12 as 40x12.
        assert_eq!(picture_cells(terminal.backend().buffer()).len(), 40 * 12);
        insta::assert_snapshot!(screen(&terminal));
        // The viewer works too.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('o')));
        frame(&mut app, &mut terminal);
        assert!(app.images.viewer_open());
        assert!(screen(&terminal).contains("palette.png · 1280×720"));
        assert!(picture_cells(terminal.backend().buffer()).len() > 40 * 12);
    }

    #[test]
    fn browser_progressively_encodes_pictures_and_keeps_cache_on_height_resize() {
        let messages: Vec<Message> = (0..5)
            .map(|n| {
                picture(
                    &format!("p{n}"),
                    remote_image(&format!("mxc://example.org/p{n}"), Some((160, 60))),
                )
            })
            .collect();
        let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), messages);
        app.set_platform(crate::platform::Platform::Browser);
        terminal.backend_mut().resize(80, 45);
        app.on_event(InputEvent::Resize(80, 45));
        frame(&mut app, &mut terminal);
        for n in 0..5 {
            app.on_matrix(MatrixEvent::Image {
                key: format!("mxc://example.org/p{n}"),
                full: false,
                result: Ok(decoded(160, 60)),
            });
        }
        // First frame encodes at most BROWSER_ENCODE_PER_FRAME pictures and marks dirty
        // so the shell schedules the next animation frame.
        app.dirty = false;
        frame(&mut app, &mut terminal);
        let first_cells = picture_cells(terminal.backend().buffer()).len();
        assert!(first_cells > 0);
        assert!(
            app.dirty,
            "remaining pictures should schedule another frame"
        );

        // Subsequent frames fill in all remaining pictures and settle cleanly.
        let mut frames = 1;
        while app.take_dirty() {
            frame(&mut app, &mut terminal);
            frames += 1;
            assert!(frames <= 5, "progressive encoding did not settle");
        }
        let all_cells = picture_cells(terminal.backend().buffer()).len();
        assert!(all_cells > first_cells);

        // A height-only resize (like opening a phone keyboard) keeps the timeline width
        // unchanged, so cached half-block encodings stay warm and do not re-encode.
        terminal.backend_mut().resize(80, 35);
        app.on_event(InputEvent::Resize(80, 35));
        app.dirty = false;
        frame(&mut app, &mut terminal);
        assert!(
            !app.dirty,
            "cached half-block encodings should not trigger progressive re-encode on height-only resize"
        );
    }

    #[test]
    fn browser_oversized_picture_shows_placeholder_and_still_allows_save() {
        let mut info = remote_image(KEY, Some((4032, 3024)));
        info.name = "phone-photo.jpg".into();
        info.size = Some(2_200_000);
        let (mut app, mut terminal, mut commands) =
            app_with(Graphics::halfblocks(), vec![picture("1", info)]);
        app.set_platform(crate::platform::Platform::Browser);
        frame(&mut app, &mut terminal);
        fetches(&mut commands);

        // Simulated browser decode limit refusal (e.g. encrypted 12 MP photo without thumbnail).
        let reason = crate::images::DecodeLimits::BROWSER.too_large_reason;
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: false,
            result: Err(reason.to_owned()),
        });
        frame(&mut app, &mut terminal);
        assert!(
            screen(&terminal).contains("phone-photo.jpg — too large to show here"),
            "{}",
            screen(&terminal)
        );
        assert!(picture_cells(terminal.backend().buffer()).is_empty());

        // Save still downloads the original file from the timeline.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('s')));
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("Saving phone-photo.jpg"));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save must still work when inline decode was refused"
        );

        // Opening the viewer also reports "too large to show here" when full decode is refused,
        // and Save inside the viewer still works once the previous save completes.
        app.saving.clear();
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open());
        app.on_matrix(MatrixEvent::Image {
            key: KEY.into(),
            full: true,
            result: Err(reason.to_owned()),
        });
        frame(&mut app, &mut terminal);
        assert!(
            screen(&terminal).contains("phone-photo.jpg: too large to show here"),
            "{}",
            screen(&terminal)
        );
        app.on_event(key(KeyCode::Char('s')));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save must still work from the viewer when decode was refused"
        );
    }

    #[test]
    fn browser_skips_download_for_oversized_encrypted_picture_without_thumbnail_and_allows_save() {
        use std::io::{Cursor, Read};

        use matrix_sdk::ruma::MxcUri;
        use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypted = |url: &str| {
            let mut input = Cursor::new(b"x");
            let mut enc = AttachmentEncryptor::new(&mut input);
            let mut cipher = Vec::new();
            enc.read_to_end(&mut cipher).unwrap();
            let keys = enc.finish();
            MediaSource::Encrypted(Box::new(EncryptedFile::new(
                <&MxcUri>::from(url).to_owned(),
                keys.encryption_info,
                keys.hashes,
            )))
        };
        let make_encrypted = |key: &str,
                              name: &str,
                              mime: Option<&str>,
                              dims: Option<(u32, u32)>,
                              has_thumb: bool| ImageInfo {
            key: key.into(),
            source: crate::model::ImageSource::Matrix(Box::new(crate::model::MediaRef {
                full: encrypted(key),
                thumbnail: has_thumb.then(|| (encrypted(&format!("{key}-t")), Some(90_000))),
            })),
            name: name.into(),
            caption: None,
            dimensions: dims,
            size: Some(2_200_000),
            mime: mime.map(str::to_owned),
            sticker: false,
        };
        let app_on_platform = |platform: crate::platform::Platform, messages: Vec<Message>| {
            let mut app = App::demo();
            let (handle, commands) = MatrixHandle::for_test();
            app.matrix = Some(handle);
            app.sync = Some(SyncStatus::Synced);
            app.images = ImageStore::new(Graphics::halfblocks());
            app.set_platform(platform);
            app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
            app.active = 0;
            app.rooms[0].messages = messages;
            app.timeline.reached_start = true;
            let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
            frame(&mut app, &mut terminal);
            (app, terminal, commands)
        };

        // 1. Browser: encrypted >50 MP PNG without thumbnail exceeds `DecodeLimits::BROWSER_BITMAP`
        //    and skips download immediately, showing "too large to show here" inline and
        //    in the viewer, while Save still works.
        let huge = make_encrypted(
            "mxc://example.org/huge",
            "screenshot.png",
            Some("image/png"),
            Some((8000, 8000)),
            false,
        );
        let (mut app, mut terminal, mut commands) = app_on_platform(
            crate::platform::Platform::Browser,
            vec![picture("1", huge.clone())],
        );
        assert!(
            fetches(&mut commands).is_empty(),
            "browser must not download oversized encrypted PNG without thumbnail"
        );
        assert!(
            screen(&terminal).contains("screenshot.png — too large to show here"),
            "{}",
            screen(&terminal)
        );
        assert!(picture_cells(terminal.backend().buffer()).is_empty());

        // Clicking the placeholder opens the viewer showing "too large to show here"
        // without issuing any FetchImage command either.
        let row = row_of(&terminal, "too large to show here") as u16;
        app.on_event(click(40, row));
        assert!(app.images.viewer_open());
        frame(&mut app, &mut terminal);
        assert!(
            fetches(&mut commands).is_empty(),
            "opening viewer must not download oversized encrypted PNG without thumbnail"
        );
        assert!(
            screen(&terminal).contains("screenshot.png: too large to show here"),
            "{}",
            screen(&terminal)
        );

        // Save still works from the viewer AND from the timeline.
        app.on_event(key(KeyCode::Char('s')));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save from viewer must still download original"
        );
        app.saving.clear();
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        app.on_event(key(KeyCode::Char('s')));
        let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            sent.iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
            "Save from timeline must still download original"
        );

        // 2. Browser: colossal 100 MP encrypted JPEG without thumbnail (exceeds even 1/8
        //    DCT scaling) also skips.
        let mega = make_encrypted(
            "mxc://example.org/mega",
            "mega.jpg",
            Some("image/jpeg"),
            Some((12000, 9000)),
            false,
        );
        let (_, terminal, mut commands) =
            app_on_platform(crate::platform::Platform::Browser, vec![picture("1", mega)]);
        assert!(fetches(&mut commands).is_empty());
        assert!(screen(&terminal).contains("mega.jpg — too large to show here"));

        // 3. Browser: cases that MUST still download (plain huge, encrypted 12 MP camera
        //    JPEG/PNG without thumbnail under BROWSER_BITMAP 50 MP, encrypted with sender
        //    thumb, encrypted PNG within limit, encrypted with missing dimensions).
        let cases = vec![
            remote_image("mxc://example.org/plain-huge", Some((4032, 3024))),
            make_encrypted(
                "mxc://example.org/enc-cam",
                "phone-photo.jpg",
                Some("image/jpeg"),
                Some((4032, 3024)),
                false,
            ),
            make_encrypted(
                "mxc://example.org/enc-png-12mp",
                "photo-12mp.png",
                Some("image/png"),
                Some((4032, 3024)),
                false,
            ),
            make_encrypted(
                "mxc://example.org/enc-thumb",
                "with-thumb.png",
                Some("image/png"),
                Some((4032, 3024)),
                true,
            ),
            make_encrypted(
                "mxc://example.org/enc-cap",
                "cap.png",
                Some("image/png"),
                Some((1200, 1000)),
                false,
            ),
            make_encrypted(
                "mxc://example.org/enc-none",
                "unknown.png",
                Some("image/png"),
                None,
                false,
            ),
        ];
        for info in cases {
            let name = info.name.clone();
            let (_, _, mut commands) =
                app_on_platform(crate::platform::Platform::Browser, vec![picture("1", info)]);
            assert_eq!(
                fetches(&mut commands),
                ["FetchImage(full: false)"],
                "{name} must not be skipped on Browser"
            );
        }

        // 4. Native Terminal: same huge encrypted photo without thumbnail is fetched normally.
        let (mut term_app, mut term_ui, mut term_commands) = app_on_platform(
            crate::platform::Platform::Terminal,
            vec![picture("1", huge)],
        );
        assert_eq!(
            fetches(&mut term_commands),
            ["FetchImage(full: false)"],
            "Terminal must not skip download for browser limits"
        );
        term_app.on_event(key(KeyCode::Up));
        term_app.on_event(key(KeyCode::Char('o')));
        frame(&mut term_app, &mut term_ui);
        assert_eq!(fetches(&mut term_commands), ["FetchImage(full: true)"]);
    }

    fn named_image(key: &str, name: &str) -> ImageInfo {
        let mut info = remote_image(key, Some((640, 480)));
        info.name = name.to_owned();
        info
    }

    fn media_file(key: &str, name: &str, kind: MediaKind) -> Attachment {
        Attachment {
            key: key.to_owned(),
            name: name.to_owned(),
            size: Some(4_096),
            kind,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                matrix_sdk::ruma::OwnedMxcUri::from(key),
            )),
            audio: None,
            mime: (kind == MediaKind::Picture).then(|| "image/png".to_owned()),
        }
    }

    fn saved_files(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, String, bool)> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|cmd| match cmd {
                MatrixCmd::SaveFile { file, open, .. } => Some((file.key, file.name, open)),
                _ => None,
            })
            .collect()
    }

    fn viewer_toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    #[test]
    fn timeline_viewer_steps_through_pictures_only_saves_current_and_esc_returns_to_chat() {
        let mut sticker_info = named_image("mxc://example.org/stick", "wave.png");
        sticker_info.sticker = true;

        let mut video = text("3", "🎞  clip.mp4");
        video.file = Some(media_file(
            "mxc://example.org/vid",
            "clip.mp4",
            MediaKind::Video,
        ));
        video.image = Some(named_image("mxc://example.org/vposter", "poster.jpg"));

        let mut doc = text("5", "📎 report.pdf");
        doc.file = Some(media_file(
            "mxc://example.org/doc",
            "report.pdf",
            MediaKind::File,
        ));

        let mut audio = text("6", "🔊 tune.ogg");
        audio.file = Some(media_file(
            "mxc://example.org/aud",
            "tune.ogg",
            MediaKind::Audio,
        ));

        let mut voice = text("7", "🎤 voice.ogg");
        voice.file = Some(media_file(
            "mxc://example.org/vox",
            "voice.ogg",
            MediaKind::Voice,
        ));

        let mut redacted = picture("8", named_image("mxc://example.org/red", "gone.png"));
        redacted.kind = MsgKind::Redacted;

        let mut undecryptable = picture("9", named_image("mxc://example.org/und", "lock.png"));
        undecryptable.kind = MsgKind::Undecryptable;

        let mut pic_as_file = text("10", "🖼  raw-file.png");
        pic_as_file.file = Some(media_file(
            "mxc://example.org/p3",
            "raw-file.png",
            MediaKind::Picture,
        ));

        let messages = vec![
            text("0", "hello"),
            picture("1", named_image("mxc://example.org/p1", "first.png")),
            picture("2", sticker_info),
            video,
            picture("4", named_image("mxc://example.org/p2", "second.jpg")),
            doc,
            audio,
            voice,
            redacted,
            undecryptable,
            pic_as_file,
        ];
        let (mut app, mut terminal, mut commands) = app_with(Graphics::halfblocks(), messages);
        app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
        let _ = fetches(&mut commands);

        // Open middle picture (index 4: "second.jpg") -> 2/3, Esc returns to chat (not gallery).
        assert!(app.open_image(4));
        assert!(app.images.viewer_open());
        assert!(app.gallery_behind.is_none());
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 2,
                of: 3,
                older: true,
                newer: true,
                video: false,
                from_gallery: false,
            })
        );
        frame(&mut app, &mut terminal);
        let shown = screen(&terminal);
        assert!(shown.contains("2/3 · second.jpg"), "{shown}");
        assert!(shown.contains("Esc close"), "{shown}");
        assert!(!shown.contains("Esc back"), "{shown}");
        assert!(!shown.contains("▶ Play"), "{shown}");

        // Save on second.jpg saves second.jpg.
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p2".to_owned(),
                "second.jpg".to_owned(),
                false
            )]
        );

        // Left / ← steps to OLDER picture (first.png, skipping video and sticker!).
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 1,
                of: 3,
                older: false,
                newer: true,
                video: false,
                from_gallery: false,
            })
        );
        // Save on first.png saves first.png.
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p1".to_owned(),
                "first.png".to_owned(),
                false
            )]
        );
        // Stepping left at the oldest picture stays and shows the boundary toast.
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(viewer_toast(&app), "This is the oldest picture");

        // Right / → (and vim `l`, browser swipe `ShellCommand::ViewerStep(false)`) step NEWER.
        app.on_event(key(KeyCode::Char('l')));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            false,
        )));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 3,
                of: 3,
                older: true,
                newer: false,
                video: false,
                from_gallery: false,
            })
        );
        // Picture-as-file (`MediaKind::Picture`) saves with its exact attachment & filename!
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved_files(&mut commands),
            vec![(
                "mxc://example.org/p3".to_owned(),
                "raw-file.png".to_owned(),
                false
            )]
        );
        // Stepping right at the newest picture stays and shows the boundary toast.
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(viewer_toast(&app), "This is the newest picture");

        // On-screen side click (`‹` = older) steps back to second.jpg.
        frame(&mut app, &mut terminal);
        assert_eq!(
            app.hits.at(2, 15),
            Some(crate::ui::hit::HitId::ViewerStep(true))
        );
        assert_eq!(
            app.hits.at(77, 15),
            Some(crate::ui::hit::HitId::ViewerStep(false))
        );
        app.on_event(click(2, 15));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );

        // Privacy: Debug of App with TimelineViewer active never exposes room/event/url/filename.
        let dbg = format!("{app:?}");
        for secret in ["!a", "$ev4", "mxc://example.org/p2", "second.jpg"] {
            assert!(!dbg.contains(secret), "leaked {secret} in {dbg}");
        }

        // Esc closes viewer straight back to chat (never opens Gallery!).
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert!(app.modal.is_none());
        assert!(app.gallery_behind.is_none());

        // Opening a sticker directly opens standalone with no stepping arrows or nav.
        assert!(app.open_image(2));
        assert!(app.images.viewer_open());
        assert_eq!(app.viewer_nav(), None);
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
    }

    #[test]
    fn timeline_viewer_inside_thread_steps_only_through_that_threads_pictures() {
        let (mut app, mut terminal, mut commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("r1", named_image("mxc://example.org/room1", "room-old.png")),
                text("root", "thread starter"),
                picture("r2", named_image("mxc://example.org/room2", "room-new.png")),
            ],
        );
        // Open thread on message 1 ("$evroot").
        app.open_thread(1);
        assert!(app.thread_open());
        let generation = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                text("root", "thread starter"),
                picture("t1", named_image("mxc://example.org/th1", "thread-1.png")),
                {
                    let mut v = text("tv", "🎞  thread-clip.mp4");
                    v.file = Some(media_file(
                        "mxc://example.org/thvid",
                        "thread-clip.mp4",
                        MediaKind::Video,
                    ));
                    v
                },
                picture("t2", named_image("mxc://example.org/th2", "thread-2.png")),
            ],
            reached_start: true,
            detached: None,
        });
        let _ = fetches(&mut commands);

        // Open newest thread picture (index 3: thread-2.png).
        assert!(app.open_image(3));
        assert_eq!(
            app.viewer_nav(),
            Some(ViewerNav {
                at: 2,
                of: 2,
                older: true,
                newer: false,
                video: false,
                from_gallery: false,
            })
        );
        // Step older -> thread-1.png (skipping thread video).
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th1")
        );
        // Another Left stays at thread-1.png — NEVER jumps into main room's room-old.png!
        app.on_event(key(KeyCode::Left));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th1")
        );
        assert_eq!(viewer_toast(&app), "This is the oldest picture");

        // Step newer -> thread-2.png; another Right NEVER jumps to room-new.png!
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th2")
        );
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/th2")
        );
        assert_eq!(viewer_toast(&app), "This is the newest picture");
        frame(&mut app, &mut terminal);
        assert!(screen(&terminal).contains("2/2 · thread-2.png"));

        // Esc returns straight to the open thread (never closes thread, never opens gallery).
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert!(app.thread_open());
        assert!(app.modal.is_none());
    }

    #[test]
    fn timeline_viewer_handles_live_updates_redaction_edits_and_room_switch_safely() {
        let (mut app, _terminal, _commands) = app_with(
            Graphics::halfblocks(),
            vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture("p2", named_image("mxc://example.org/p2", "two.png")),
            ],
        );
        app.rooms.push(Room::new("!b", "Beta", RoomKind::Room));
        let generation = app.generation;

        assert!(app.open_image(1));
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.newer)),
            Some((2, 2, false))
        );

        // 1. New picture arrives while viewer is open -> counter grows and → becomes enabled.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture("p2", named_image("mxc://example.org/p2", "two.png")),
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.viewer_nav().map(|n| (n.at, n.of, n.newer)),
            Some((2, 3, true))
        );
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p2")
        );

        // 2. Current picture is edited in-place -> viewer reloads with updated media/name.
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                picture(
                    "p2",
                    named_image("mxc://example.org/p2-v2", "two-edited.png"),
                ),
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert_eq!(
            app.images
                .viewer_info()
                .map(|i| (i.key.as_str(), i.name.as_str())),
            Some(("mxc://example.org/p2-v2", "two-edited.png"))
        );

        // 3. Current picture is redacted -> moves cleanly to older neighbor (p1) with toast.
        let mut redacted_p2 = text("p2", "Message deleted");
        redacted_p2.kind = MsgKind::Redacted;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![
                picture("p1", named_image("mxc://example.org/p1", "one.png")),
                redacted_p2,
                picture("p3", named_image("mxc://example.org/p3", "three.png")),
            ],
            reached_start: true,
            detached: None,
        });
        assert!(app.images.viewer_open());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p1")
        );
        assert_eq!(app.viewer_nav().map(|n| (n.at, n.of)), Some((1, 2)));
        assert_eq!(viewer_toast(&app), "That message was deleted or changed");

        // 4. Oldest picture (p1) redacted -> moves to newer neighbor (p3); now 1 picture left (no nav arrows).
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![picture(
                "p3",
                named_image("mxc://example.org/p3", "three.png"),
            )],
            reached_start: true,
            detached: None,
        });
        assert!(app.images.viewer_open());
        assert_eq!(
            app.images.viewer_info().map(|i| i.key.as_str()),
            Some("mxc://example.org/p3")
        );
        assert_eq!(app.viewer_nav(), None);

        // 5. Last picture removed -> viewer closes cleanly with toast (never panics).
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![text("t", "only text left")],
            reached_start: true,
            detached: None,
        });
        assert!(!app.images.viewer_open());
        assert_eq!(viewer_toast(&app), "That message was deleted or changed");

        // 6. Switching rooms while timeline viewer is open closes it cleanly.
        app.rooms[0].messages = vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            picture("p2", named_image("mxc://example.org/p2", "two.png")),
        ];
        assert!(app.open_image(0));
        assert!(app.images.viewer_open());
        app.open_room(1);
        assert!(!app.images.viewer_open());
        assert!(app.timeline_viewer.is_none());
    }
}
