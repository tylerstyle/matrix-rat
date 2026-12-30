//! The gallery of a room's pictures, videos and files (`crate::gallery` holds the
//! list): opening it, filling it from the worker's walk back through the room's
//! history, its keys and clicks, and the picture viewer stepping through it.
//!
//! The walk runs while the gallery is open and stops at a bound (one archive's worth
//! of events) or at the room's first message; going further is the user's call, on
//! the last row. While the viewer shows an entry, or a video of it plays (in the
//! browser, over the chat: `app::video`), the list waits in `App::gallery_behind`
//! (the walk goes on into it) and comes back when the viewer or the video closes.

use super::App;
use crate::gallery::{GalleryPopup, GalleryView, Item, Kind, Pause, ViewerChange, Walk};
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{CollectCmd, GalleryEnd, MatrixCmd, WalkMemory};
use crate::modal::Modal;
use crate::time::Zone;

/// The key that opens an entry, named when a large download asks to be confirmed.
const ENTER: &str = "Enter";

/// What is said when the entry the viewer shows, or a video plays from, went.
const DELETED: &str = "That message was deleted or changed";
/// ... or is a file now, which the viewer does not show.
const A_FILE_NOW: &str = "That message is a file now";

impl App {
    /// Opens the gallery of the room the room-level commands act on now (in the room
    /// list: the one under the cursor).
    pub(super) fn open_gallery(&mut self) {
        let Some(index) = self.target_room() else {
            return self.show_toast("No room is open");
        };
        let room_id = self.rooms[index].id.clone();
        self.open_gallery_of(&room_id);
    }

    /// Opens the gallery of room `room_id`: what the app holds of it shows at once,
    /// and the walk back through its history starts.
    pub(super) fn open_gallery_of(&mut self, room_id: &str) {
        let Some(index) = self.rooms.iter().position(|room| room.id == room_id) else {
            return;
        };
        let room = &self.rooms[index];
        if room.is_pending() {
            return self.show_toast(room.kind.pending_hint());
        }
        let (room_id, room_name) = (room.id.clone(), room.name.clone());
        let held = Item::all_of(self.room_messages_of(index), &Zone::Local);
        // Connected, the walk starts from the newest message right below.
        let walk = if !self.is_demo() {
            Walk::Paused {
                why: Pause::Stopped,
                from: None,
            }
        } else {
            Walk::Offline
        };
        self.gallery_behind = None;
        let popup = GalleryPopup::new(room_id, room_name, held, walk);
        self.open_modal(Modal::Gallery(Box::new(popup)));
        if self.worker_live() {
            self.walk_gallery_on();
        }
    }

    /// The gallery's list, shown or waiting behind the viewer.
    fn gallery_mut(&mut self) -> Option<&mut GalleryPopup> {
        match &mut self.modal {
            Some(Modal::Gallery(list)) => Some(list),
            _ => self.gallery_behind.as_deref_mut(),
        }
    }

    /// Goes on with the walk where it stopped, if it stopped: the worker is asked
    /// for the next stretch of history. Not while an archive is written: the worker
    /// does one collection at a time.
    pub(super) fn walk_gallery_on(&mut self) {
        let busy = self.archive_runs();
        let Some(list) = self.gallery_mut() else {
            return;
        };
        let Walk::Paused { from, .. } = &list.walk else {
            return;
        };
        let from = from.clone();
        if busy {
            list.walk = Walk::Paused {
                why: Pause::Busy,
                from,
            };
            return;
        }
        let room_id = list.room_id.clone();
        // Shared, not copied: the walk learns on a copy of its own, in the worker.
        let memory = list.memory.clone();
        let request = self.next_collect_request();
        if let Some(list) = self.gallery_mut() {
            list.walk = Walk::Running {
                request,
                from: from.clone(),
            };
        }
        self.collect.gallery = Some(request);
        self.send_matrix(MatrixCmd::Collect(CollectCmd::Gallery {
            request,
            room_id,
            from,
            most: GalleryPopup::WALK,
            memory,
        }));
    }

    /// A page of the walk: what it found, and what is no longer an entry.
    pub(super) fn on_gallery_found(&mut self, request: u64, found: Vec<Item>, gone: &[String]) {
        let Some(list) = self.gallery_mut().filter(|list| list.walk.runs(request)) else {
            // The gallery it was for is gone: the walk ends here.
            if self.collect.gallery == Some(request) {
                self.collect.gallery = None;
                self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel));
            }
            return;
        };
        let change = list.take(found, gone);
        if self.video_from_gallery().is_some() {
            return self.check_gallery_video();
        }
        // What the viewer shows changed: it shows it anew, or the nearest picture or
        // video if it is none any more; with none left, the list comes back.
        let Some(change) = change.filter(|_| self.images.viewer_open()) else {
            return;
        };
        let Some(list) = &mut self.gallery_behind else {
            return;
        };
        let shown = list.viewed().cloned();
        if let Some(at) = shown
            .as_ref()
            .and_then(|item| list.found.position(&item.id))
        {
            list.place.select(at);
        }
        match shown {
            Some(item) => self.view_gallery_item(&item),
            None => self.close_viewer(),
        }
        match change {
            ViewerChange::Changed => {}
            ViewerChange::Lost { deleted: true } => self.show_toast(DELETED),
            ViewerChange::Lost { deleted: false } => self.show_toast(A_FILE_NOW),
        }
    }

    /// After a page of the walk, while a video of the gallery plays: it plays on while
    /// its entry is a video still (edited into another one too, as a message of the
    /// timeline plays on). Deleted, or no video any more, it closes, and the gallery
    /// comes back as the page left it: its viewer on the nearest picture or video, if
    /// Play was pressed there, else its list.
    fn check_gallery_video(&mut self) {
        let (Some(event), Some(list)) = (self.video_from_gallery(), &self.gallery_behind) else {
            return;
        };
        let why = match list
            .found
            .position(event)
            .map(|at| list.found.items()[at].kind)
        {
            Some(Kind::Video) => return,
            Some(Kind::Picture) => "That message is a picture now",
            Some(Kind::File) => A_FILE_NOW,
            None => DELETED,
        };
        self.close_video();
        self.show_toast(why);
    }

    /// The message a video of the gallery plays from was deleted, as the messages the
    /// app holds say: the gallery leaves it out, as a page of its walk would, and the
    /// video closes back to it.
    pub(super) fn gallery_video_deleted(&mut self) {
        let Some(event) = self.video_from_gallery().map(str::to_owned) else {
            return;
        };
        if let Some(list) = &mut self.gallery_behind {
            list.take(Vec::new(), &[event]);
        }
        self.close_video();
        self.show_toast(DELETED);
    }

    /// A video played from the gallery closed: back to where Play was pressed, the
    /// viewer on its entry (or, if that went meanwhile, on the nearest picture or
    /// video; with none left, the list), or the list.
    pub(super) fn back_to_gallery(&mut self, viewer: bool) {
        let Some(list) = &mut self.gallery_behind else {
            return;
        };
        let shown = if viewer { list.viewed().cloned() } else { None };
        match shown {
            Some(item) => {
                if let Some(at) = list.found.position(&item.id) {
                    list.place.select(at);
                }
                self.view_gallery_item(&item);
            }
            None => self.close_viewer(),
        }
    }

    /// The gallery's list waiting with nothing left in front of it (its viewer, or a
    /// video of it, went while a window or the help was over them) comes back once
    /// nothing is over it: at once, or when that window or the help closes.
    pub(super) fn gallery_back(&mut self) {
        if self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
            && let Some(list) = self.gallery_behind.take()
        {
            self.bump_modal_gen();
            self.modal = Some(Modal::Gallery(list));
            // Also when a tick brings it back: nothing else may draw meanwhile.
            self.dirty = true;
        }
    }

    /// Room `room_id` is gone (left, or the user was removed from it): its gallery
    /// goes with it, shown or waiting behind the viewer, a video of it or a window
    /// over them, and its walk ends. Nothing of it comes back.
    pub(super) fn close_gallery_of(&mut self, room_id: &str) {
        if matches!(&self.modal, Some(Modal::Gallery(list)) if list.room_id == room_id) {
            self.close_gallery();
        }
        if self
            .gallery_behind
            .as_ref()
            .is_some_and(|list| list.room_id == room_id)
        {
            self.gallery_behind = None;
            // What showed one of its entries: the viewer (none other has the gallery
            // behind it), or a video played from it.
            self.images.close_viewer();
            if self.video_from_gallery().is_some() {
                self.drop_video();
            }
            self.end_lost_gallery_walk();
        }
    }

    /// A walk whose gallery went without Esc (another window took its place, or the
    /// viewer it waited behind gave way to another picture) ends here, at the next
    /// tick, rather than when its next page finds no gallery.
    pub(super) fn end_lost_gallery_walk(&mut self) {
        let Some(request) = self.collect.gallery else {
            return;
        };
        let shown = matches!(&self.modal, Some(Modal::Gallery(list)) if list.walk.runs(request));
        let behind = self
            .gallery_behind
            .as_ref()
            .is_some_and(|list| list.walk.runs(request));
        if !shown && !behind {
            self.collect.gallery = None;
            self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel));
        }
    }

    /// The walk ended: at the room's first message, or where it stopped, with what
    /// the walk that goes on from there needs to know.
    pub(super) fn on_gallery_done(
        &mut self,
        request: u64,
        end: GalleryEnd,
        memory: Option<WalkMemory>,
    ) {
        if self.collect.gallery == Some(request) {
            self.collect.gallery = None;
        }
        let Some(list) = self.gallery_mut().filter(|list| list.walk.runs(request)) else {
            return;
        };
        list.walk = match end.cut {
            None => Walk::Start,
            Some(cut) => Walk::Paused {
                why: Pause::of(cut),
                from: end.from,
            },
        };
        list.memory = memory;
    }

    /// Another collection took the worker: the walk stopped where it was, and the
    /// last row offers to go on from there.
    pub(super) fn gallery_walk_stopped(&mut self) {
        if let Some(list) = self.gallery_mut()
            && let Walk::Running { from, .. } = &list.walk
        {
            list.walk = Walk::Paused {
                why: Pause::Stopped,
                from: from.clone(),
            };
        }
    }

    /// Esc: the gallery closes, and its walk ends.
    pub(super) fn close_gallery(&mut self) {
        if let Some(Modal::Gallery(list)) = self.modal.take()
            && matches!(list.walk, Walk::Running { .. })
            && self.collect.gallery.take().is_some()
        {
            self.send_matrix(MatrixCmd::Collect(CollectCmd::Cancel));
        }
    }

    /// `held`: the key is said to be held down, and so was done with as it was pressed.
    pub(super) fn on_gallery_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Gallery(list)) = &mut self.modal else {
            return;
        };
        match (code, mods) {
            (KeyCode::Enter, _) => {
                let selected = list.place.selected;
                self.activate_gallery_row(selected);
            }
            (KeyCode::Char('s'), KeyModifiers::NONE) => {
                if let Some(item) = list.selected_item().cloned() {
                    self.save_gallery_item(&item, false, "s");
                }
            }
            _ => {}
        }
    }

    /// A click (or a tap) on an entry opens it.
    pub(super) fn click_gallery_row(&mut self, row: usize) {
        self.activate_gallery_row(row);
    }

    /// Enter on a row: an entry opens; the last row goes on with the walk.
    fn activate_gallery_row(&mut self, row: usize) {
        let Some(Modal::Gallery(list)) = &mut self.modal else {
            return;
        };
        if row < list.rows() {
            list.place.select(row);
        }
        let Some(item) = list.found.get(row).cloned() else {
            if row == list.found.len() && list.can_walk_on() {
                self.walk_gallery_on();
            }
            return;
        };
        match item.kind {
            Kind::File => self.save_gallery_item(&item, true, ENTER),
            // No pictures in here: the system's viewer has it instead, and a video
            // plays without its still picture first.
            Kind::Picture if !self.images.enabled() => self.save_gallery_item(&item, true, ENTER),
            Kind::Video if !self.images.enabled() => self.play_gallery_entry(&item, false),
            Kind::Picture | Kind::Video => {
                // Nothing to show: the list stays.
                if item.viewer_picture().is_none() {
                    return;
                }
                if let Some(Modal::Gallery(list)) = self.modal.take() {
                    self.gallery_behind = Some(list);
                }
                self.view_gallery_item(&item);
            }
        }
    }

    /// Saves an entry's file, or the picture's original; with `open` the desktop's
    /// program for it gets it.
    fn save_gallery_item(&mut self, item: &Item, open: bool, again: &str) {
        match item.attachment() {
            Some(file) => self.save_file_for(file, open, again),
            None => self.show_toast("This picture cannot be saved"),
        }
    }

    /// Shows the entry in the viewer, the list waiting behind it: the picture, or the
    /// video's still picture (a video without one by its name). The help stays as it
    /// is: a key or a click that opens an entry comes with the help closed, and an
    /// entry shown in place of one that went (a page of the walk, a video that
    /// closed) is no reason to close it.
    fn view_gallery_item(&mut self, item: &Item) {
        let Some((info, why)) = item.viewer_picture() else {
            return;
        };
        if let Some(list) = &mut self.gallery_behind {
            list.viewing = Some(item.id.clone());
        }
        self.timeline_viewer = None;
        self.confirm_large = None;
        self.cancel_pending_jump();
        self.composer.set_selection(None);
        match why {
            Some(why) => self.images.open_viewer_without_picture(&info, why),
            None => self.images.open_viewer(&info),
        }
        // The request goes out with the next frame.
        self.dirty = true;
    }

    /// The gallery's entry the viewer shows, if it shows one.
    pub(crate) fn gallery_viewed(&self) -> Option<&Item> {
        if !self.images.viewer_open() {
            return None;
        }
        self.gallery_behind.as_ref()?.viewed()
    }

    /// Where the viewer's entry is in the gallery, for drawing; `None` when the viewer
    /// was not opened from the gallery.
    pub(crate) fn gallery_view(&self) -> Option<GalleryView> {
        if !self.images.viewer_open() {
            return None;
        }
        self.gallery_behind.as_ref()?.view()
    }

    /// The viewer's keys that are the gallery's alone: Enter plays a video.
    /// (`←`/`→` and `h`/`l` step in both viewers through `App::step_viewer`.)
    /// True if the key was handled here.
    pub(super) fn on_gallery_viewer_key(&mut self, code: KeyCode, _mods: KeyModifiers) -> bool {
        let video = self
            .gallery_viewed()
            .is_some_and(|item| item.kind == Kind::Video);
        if code == KeyCode::Enter && video {
            self.play_gallery_video();
            return true;
        }
        false
    }

    /// Shows the next picture or video of the gallery, towards older ones (`older`)
    /// or newer ones. At either end the viewer stays, and says so.
    pub(super) fn step_gallery_viewer(&mut self, older: bool) {
        let Some(list) = &mut self.gallery_behind else {
            return;
        };
        let Some(from) = list
            .viewing
            .as_deref()
            .and_then(|id| list.found.position(id))
        else {
            return;
        };
        let Some(at) = list.found.step(from, older) else {
            let end = gallery_end(list, older);
            return self.show_toast(end);
        };
        list.place.select(at);
        let item = list.found.items()[at].clone();
        self.view_gallery_item(&item);
    }

    /// "Play" on a video in the viewer.
    pub(super) fn play_gallery_video(&mut self) {
        if let Some(item) = self
            .gallery_viewed()
            .filter(|item| item.kind == Kind::Video)
            .cloned()
        {
            self.play_gallery_entry(&item, true);
        }
    }

    /// Plays a video entry of the gallery: in the browser in the page's player over
    /// the chat, as a video of the timeline plays (with no chat open too), the list
    /// waiting behind it; in the terminal in the desktop's player, saved first as `o`
    /// does. `viewer`: Play was pressed in the viewer, which comes back when the video
    /// closes; else the list does.
    fn play_gallery_entry(&mut self, item: &Item, viewer: bool) {
        let Some(file) = item.attachment() else {
            return;
        };
        if !self.platform.is_browser() {
            return self.save_file_for(file, true, ENTER);
        }
        let Some(room_id) = self.gallery_mut().map(|list| list.room_id.clone()) else {
            return;
        };
        if !self.open_gallery_video(room_id, item.id.clone(), file, viewer) {
            return;
        }
        if matches!(self.modal, Some(Modal::Gallery(_)))
            && let Some(Modal::Gallery(mut list)) = self.modal.take()
        {
            list.viewing = None;
            self.gallery_behind = Some(list);
        }
    }
}

/// What the viewer says at the end of the gallery, towards `older` ones or newer.
fn gallery_end(list: &GalleryPopup, older: bool) -> &'static str {
    if !older {
        return "This is the newest picture or video";
    }
    match list.walk {
        Walk::Running { .. } => "Still looking further back…",
        Walk::Start => "This is the oldest picture or video",
        Walk::Offline => "This is the oldest in the loaded messages",
        Walk::Paused { .. } => "The oldest found so far: the list's last row looks further back",
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::{Action, Pane};
    use crate::app::OsRequest;
    use crate::collect::Cut;
    use crate::gallery::testing::{picture, with_file, with_picture, with_video};
    use crate::images::{Graphics, ImageStore};
    use crate::input::{InputEvent, KeyEvent, KeyEventKind};
    use crate::manage::InfoRow;
    use crate::matrix::{CollectEvent, MatrixEvent, MatrixHandle};
    use crate::model::{MediaKind, Message, MsgKind, Room, RoomKind};
    use crate::ui;
    use crate::ui::hit::HitId;
    use crate::video::{Event, Format, Formats, Phase, Update};

    const ROOM: &str = "!a:example.org";
    /// 2026-12-08 12:00 UTC.
    const NOON: u64 = 1_796_731_200_000;
    const HOUR: u64 = 3_600_000;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Oldest first, as a room holds them: a picture, a video with its still picture,
    /// a file, a newer picture.
    fn held() -> Vec<Message> {
        vec![
            with_picture("$p1", NOON - 4 * HOUR),
            with_video("$v", NOON - 3 * HOUR, true),
            with_file("$f", NOON - 2 * HOUR, MediaKind::File),
            with_picture("$p2", NOON - HOUR),
        ]
    }

    /// Connected, pictures shown in here, the room holding `messages`.
    fn app_with(messages: Vec<Message>) -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.images = ImageStore::new(Graphics::halfblocks());
        app.rooms = vec![Room::new(ROOM, "Alpha Plans", RoomKind::Room)];
        app.rooms[0].messages = messages;
        app.active = 0;
        app.focus = Pane::Timeline;
        app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
        (app, commands)
    }

    /// The entries of `messages`, their times in UTC.
    fn entries(messages: &[Message]) -> Vec<Item> {
        messages
            .iter()
            .filter_map(|message| Item::of(message, &Zone::UTC))
            .collect()
    }

    fn list(app: &App) -> &GalleryPopup {
        match &app.modal {
            Some(Modal::Gallery(list)) => list,
            other => panic!("no gallery: {other:?}"),
        }
    }

    fn ids(list: &GalleryPopup) -> Vec<&str> {
        list.found
            .items()
            .iter()
            .map(|item| item.id.as_str())
            .collect()
    }

    /// The walks asked of the worker (request, where from), and how many were
    /// cancelled.
    fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> (Vec<(u64, Option<String>)>, usize) {
        let (mut walks, mut cancels) = (Vec::new(), 0);
        while let Ok(command) = commands.try_recv() {
            match command {
                MatrixCmd::Collect(CollectCmd::Gallery {
                    request,
                    room_id,
                    from,
                    most,
                    memory: _,
                }) => {
                    assert_eq!((room_id.as_str(), most), (ROOM, 5_000));
                    walks.push((request, from));
                }
                MatrixCmd::Collect(CollectCmd::Cancel) => cancels += 1,
                _ => {}
            }
        }
        (walks, cancels)
    }

    /// The files saved (their keys), and whether each was to be opened.
    fn saved(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, bool)> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::SaveFile { file, open, .. } => Some((file.key, open)),
                _ => None,
            })
            .collect()
    }

    fn page(app: &mut App, request: u64, found: Vec<Item>, gone: &[&str]) {
        app.on_matrix(MatrixEvent::Collect(CollectEvent::Gallery {
            request,
            found,
            gone: gone.iter().map(|id| (*id).to_owned()).collect(),
            looked: 100,
        }));
    }

    /// What the walks asked of the worker were to go on with.
    fn memories(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<Option<WalkMemory>> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::Collect(CollectCmd::Gallery { memory, .. }) => Some(memory),
                _ => None,
            })
            .collect()
    }

    fn done(app: &mut App, request: u64, cut: Option<Cut>, from: Option<&str>) {
        done_with(app, request, cut, from, None);
    }

    fn done_with(
        app: &mut App,
        request: u64,
        cut: Option<Cut>,
        from: Option<&str>,
        memory: Option<WalkMemory>,
    ) {
        app.on_matrix(MatrixEvent::Collect(CollectEvent::GalleryDone {
            request,
            end: GalleryEnd {
                cut,
                from: from.map(str::to_owned),
            },
            memory,
        }));
    }

    fn screen(app: &mut App, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn shown_key(app: &App) -> Option<&str> {
        app.images.viewer_info().map(|info| info.key.as_str())
    }

    fn toast(app: &App) -> String {
        app.toast.clone().map(|(text, _)| text).unwrap_or_default()
    }

    #[test]
    fn a_held_key_saves_an_entry_of_the_list_once() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        let plain = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
        let mut files = Vec::new();
        for kind in [
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Repeat,
        ] {
            app.on_event(InputEvent::Key(KeyEvent { kind, ..plain }));
            files.extend(saved(&mut commands));
            app.saving.clear();
        }
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn room_info_and_the_palette_open_it_with_what_is_held_and_a_walk_back() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::RoomInfo);
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("no room info");
        };
        info.select(InfoRow::Gallery);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(ids(list(&app)), ["$p2", "$f", "$v", "$p1"]);
        assert_eq!(
            list(&app).walk,
            Walk::Running {
                request: 1,
                from: None
            }
        );
        assert_eq!(asked(&mut commands), (vec![(1, None)], 0));
        assert!(screen(&mut app, 80).contains("Looking further back… (4 found)"));
        // Esc closes it, and the walk ends.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1));

        app.perform(Action::OpenPalette);
        for c in "media and files".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_event(key(KeyCode::Enter));
        assert_eq!(ids(list(&app)).len(), 4);
        assert_eq!(asked(&mut commands), (vec![(2, None)], 0));
    }

    #[test]
    fn pages_come_into_the_list_and_its_last_row_goes_further_back() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        // An older picture, one held already, and the file deleted meanwhile.
        let older = entries(&[
            with_picture("$p0", NOON - 30 * HOUR),
            with_picture("$p2", NOON - HOUR),
        ]);
        page(&mut app, 1, older, &["$f"]);
        assert_eq!(ids(list(&app)), ["$p2", "$v", "$p1", "$p0"]);
        // The walk stopped at its bound.
        done(&mut app, 1, Some(Cut::Limit), Some("t9"));
        assert_eq!(
            list(&app).walk,
            Walk::Paused {
                why: Pause::Bound,
                from: Some("t9".to_owned())
            }
        );
        assert!(screen(&mut app, 80).contains("Look further back (4 so far)"));
        // Enter on the last row goes on from there.
        app.on_event(key(KeyCode::End));
        assert_eq!(list(&app).place.selected, 4);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(asked(&mut commands), (vec![(2, Some("t9".to_owned()))], 0));
        // What is left of the walk before is no longer taken.
        page(&mut app, 1, entries(&[with_picture("$late", NOON)]), &[]);
        assert_eq!(list(&app).found.len(), 4);
        done(&mut app, 2, None, None);
        assert_eq!(list(&app).walk, Walk::Start);
        assert!(screen(&mut app, 80).contains("That is all, back to the room's start (4 found)"));
        // Nothing more to walk: Enter there does nothing.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(asked(&mut commands), (vec![], 0));
    }

    #[test]
    fn the_viewer_steps_over_files_stops_at_the_ends_and_esc_goes_back_to_the_list() {
        let (mut app, _commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        // The file is stepped over; the video shows by its still picture.
        // Left = older, Right = newer (both viewers agree).
        app.on_event(key(KeyCode::Left));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        app.on_event(key(KeyCode::Left));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        app.on_event(key(KeyCode::Left));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        assert_eq!(toast(&app), "Still looking further back…");
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Right));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        assert_eq!(toast(&app), "This is the newest picture or video");
        // Back in the list, on the entry shown last.
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert_eq!(list(&app).place.selected, 2);
        assert_eq!(list(&app).viewing, None);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    /// In the terminal, the desktop's player plays a video of the gallery, from the
    /// viewer and from the list without pictures: it is saved first, as `o` does.
    #[test]
    fn a_video_plays_in_the_desktops_player_in_the_terminal() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        assert!(screen(&mut app, 80).contains("▶ Play"));
        // The system's viewer is not named beside Play: for a video they are the same.
        let shown = screen(&mut app, 120);
        assert!(
            shown.contains("Enter play · s download · Esc back"),
            "{shown}"
        );
        assert!(!shown.contains("system viewer"), "{shown}");
        // For a picture it is.
        app.on_event(key(KeyCode::Left));
        let shown = screen(&mut app, 120);
        assert!(shown.contains("system viewer"), "{shown}");
        app.on_event(key(KeyCode::Right));
        // Enter plays the video (not its still picture); the viewer stays.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            saved(&mut commands),
            [("mxc://example.org/$v.bin".to_owned(), true)]
        );
        assert!(app.images.viewer_open());
        assert!(!app.video_open());
        assert!(app.take_os_requests().is_empty());

        let (mut app, mut commands) = app_with(held());
        app.images = ImageStore::new(Graphics::off());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            saved(&mut commands),
            [("mxc://example.org/$v.bin".to_owned(), true)]
        );
        assert!(matches!(app.modal, Some(Modal::Gallery(_))));
        assert!(!app.video_open());
    }

    #[test]
    fn a_video_without_a_still_picture_says_so_and_nothing_is_fetched_for_it() {
        let (mut app, mut commands) = app_with(vec![with_video("$v", NOON, false)]);
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        let shown = screen(&mut app, 80);
        assert!(
            shown.contains("no still picture; play it to see it"),
            "{shown}"
        );
        assert!(
            std::iter::from_fn(|| commands.try_recv().ok())
                .all(|command| !matches!(command, MatrixCmd::FetchImage { .. }))
        );
    }

    #[test]
    fn a_file_opens_and_s_saves_any_entry() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(!app.images.viewer_open());
        assert!(matches!(app.modal, Some(Modal::Gallery(_))));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            saved(&mut commands),
            [
                ("mxc://example.org/$f.bin".to_owned(), true),
                // The video, not its still picture.
                ("mxc://example.org/$v.bin".to_owned(), false)
            ]
        );
    }

    #[test]
    fn another_collection_stops_the_walk_and_it_goes_on_from_where_it_was() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        done(&mut app, 1, Some(Cut::Limit), Some("t9"));
        app.on_event(key(KeyCode::End));
        app.on_event(key(KeyCode::Enter));
        asked(&mut commands);
        // An archive, say, takes the worker.
        app.next_collect_request();
        assert_eq!(
            list(&app).walk,
            Walk::Paused {
                why: Pause::Stopped,
                from: Some("t9".to_owned())
            }
        );
        app.on_event(key(KeyCode::Enter));
        assert_eq!(asked(&mut commands), (vec![(4, Some("t9".to_owned()))], 0));
    }

    /// The walk that goes on takes what the one before learned, also when another
    /// collection stopped it half-way; the gallery holds it, not the worker.
    #[test]
    fn the_walk_that_goes_on_takes_what_the_walk_before_learned() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        assert!(matches!(memories(&mut commands).as_slice(), [None]));
        let learned = WalkMemory::default();
        done_with(
            &mut app,
            1,
            Some(Cut::Limit),
            Some("t9"),
            Some(learned.clone()),
        );
        app.on_event(key(KeyCode::End));
        app.on_event(key(KeyCode::Enter));
        let sent = memories(&mut commands);
        assert!(
            matches!(sent.as_slice(), [Some(memory)] if memory.same(&learned)),
            "{sent:?}"
        );
        // An archive, say, takes the worker; going on again from the same place takes
        // the same.
        app.next_collect_request();
        app.on_event(key(KeyCode::Enter));
        let sent = memories(&mut commands);
        assert!(
            matches!(sent.as_slice(), [Some(memory)] if memory.same(&learned)),
            "{sent:?}"
        );
        // At the room's first message there is nothing left to know.
        done_with(&mut app, 4, None, None, None);
        assert_eq!(list(&app).walk, Walk::Start);
        assert!(list(&app).memory.is_none());
    }

    #[test]
    fn while_an_archive_is_written_the_walk_waits() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::ArchiveRoom);
        app.on_event(key(KeyCode::Enter));
        // The archive's popup made way; the worker is still at it.
        app.modal = None;
        asked(&mut commands);
        app.perform(Action::OpenGallery);
        assert_eq!(
            list(&app).walk,
            Walk::Paused {
                why: Pause::Busy,
                from: None
            }
        );
        assert_eq!(asked(&mut commands), (vec![], 0));
        assert!(screen(&mut app, 80).contains("An archive is being written · Try again"));
    }

    /// A phone has no room for all of it: why the walk stopped is said in fewer words there.
    #[test]
    fn what_to_do_about_a_walk_that_stopped_can_be_read_on_a_phone() {
        let (mut app, _commands) = app_with(held());
        app.perform(Action::OpenGallery);
        for (why, whole, short) in [
            (
                Pause::Failed,
                "Could not load older messages · Try again",
                "Could not load · Try again",
            ),
            (
                Pause::Busy,
                "An archive is being written · Try again",
                "Archive running · Try again",
            ),
        ] {
            let Some(Modal::Gallery(list)) = &mut app.modal else {
                panic!("no gallery")
            };
            list.walk = Walk::Paused { why, from: None };
            for (columns, words) in [(80, whole), (41, short), (36, short)] {
                let shown = screen(&mut app, columns);
                assert!(shown.contains(words), "{columns} columns: {shown}");
            }
        }
    }

    #[test]
    fn a_page_for_a_gallery_that_is_gone_ends_its_walk() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        // Another popup took its place.
        app.modal = None;
        page(&mut app, 1, Vec::new(), &[]);
        assert_eq!(asked(&mut commands), (vec![], 1));
        page(&mut app, 1, Vec::new(), &[]);
        assert_eq!(asked(&mut commands), (vec![], 0));
    }

    /// The first place on screen that `hit` covers, as last drawn.
    fn hit_at(app: &App, hit: crate::ui::hit::HitId) -> Option<(u16, u16)> {
        (0..24u16)
            .flat_map(|y| (0..80u16).map(move |x| (x, y)))
            .find(|&(x, y)| app.hits.at(x, y) == Some(hit))
    }

    fn click(app: &mut App, (column, row): (u16, u16)) {
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    /// "Download original" saves the viewer's picture with no chat open too, as the
    /// gallery is opened from the room list then; so does the palette.
    #[test]
    fn the_viewer_saves_with_no_chat_open() {
        let (mut app, mut commands) = app_with(held());
        app.close_chat();
        assert!(app.chat_closed);
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        screen(&mut app, 80);
        let download = hit_at(&app, crate::ui::hit::HitId::Do(Action::Save)).expect("a button");
        saved(&mut commands);
        click(&mut app, download);
        assert_eq!(
            saved(&mut commands),
            [("mxc://example.org/$p2.png".to_owned(), false)]
        );
        assert!(app.palette_context().viewer_saves);
        // As if that download had ended.
        app.saving.clear();
        app.perform(Action::OpenExternal);
        assert_eq!(
            saved(&mut commands),
            [("mxc://example.org/$p2.png".to_owned(), true)]
        );
        // Without the viewer, there is nothing for them to act on.
        app.on_event(key(KeyCode::Esc));
        assert!(!app.palette_context().viewer_saves);
        app.perform(Action::Save);
        assert_eq!(toast(&app), "No chat is open");
        assert!(saved(&mut commands).is_empty());
    }

    /// An entry in the viewer that a page changes is shown anew; one that is a file
    /// now, or went, gives way to the nearest picture or video, older first; with
    /// none left the list comes back.
    #[test]
    fn the_viewer_follows_what_pages_do_to_its_entry() {
        let (mut app, _commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        // Found again as it is (the walk passes what the app holds): nothing changes.
        page(
            &mut app,
            1,
            entries(&[with_picture("$p2", NOON - HOUR)]),
            &[],
        );
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        assert_eq!(toast(&app), "");
        // Edited into another picture.
        let mut changed = with_picture("$p2", NOON - HOUR);
        changed.image = Some(picture("$p2-new.png"));
        page(&mut app, 1, entries(&[changed]), &[]);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2-new.png"));
        assert_eq!(toast(&app), "");
        // Edited into a file: the video, the next older one, shows.
        let file = with_file("$p2", NOON - HOUR, MediaKind::File);
        page(&mut app, 1, entries(&[file]), &[]);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        assert_eq!(toast(&app), "That message is a file now");
        let view = app.gallery_view().unwrap();
        assert_eq!((view.at, view.of, view.newer), (2, 2, false));
        assert_eq!(app.gallery_behind.as_ref().unwrap().place.selected, 2);
        // Deleted while shown.
        page(&mut app, 1, Vec::new(), &["$v"]);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        assert_eq!(toast(&app), "That message was deleted or changed");
        assert_eq!(
            app.gallery_view().map(|view| (view.at, view.of)),
            Some((1, 1))
        );
        // The last picture goes: the list comes back.
        page(&mut app, 1, Vec::new(), &["$p1"]);
        assert!(!app.images.viewer_open());
        assert_eq!(ids(list(&app)), ["$p2", "$f"]);
        assert_eq!(list(&app).viewing, None);
    }

    /// The newest picture going gives way to the one after it, a newer one when
    /// there is no older one.
    #[test]
    fn the_viewer_steps_to_a_newer_one_when_no_older_one_is_left() {
        let (mut app, _commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::End));
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        page(&mut app, 1, Vec::new(), &["$p1"]);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
    }

    /// A gallery that goes some other way than Esc (another window took its place)
    /// ends its walk at the next tick; one waiting behind the viewer does not.
    #[test]
    fn a_gallery_that_went_ends_its_walk_at_the_next_tick() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Enter));
        asked(&mut commands);
        app.on_tick();
        assert_eq!(asked(&mut commands), (vec![], 0), "behind the viewer");
        app.on_event(key(KeyCode::Esc));
        app.modal = None;
        app.on_tick();
        assert_eq!(asked(&mut commands), (vec![], 1));
        app.on_tick();
        page(&mut app, 1, Vec::new(), &[]);
        assert_eq!(asked(&mut commands), (vec![], 0), "once");
    }

    /// A click on a notification takes the gallery's place: its walk ends at once,
    /// also when the gallery waited behind its viewer.
    #[test]
    fn a_notification_clicked_ends_the_gallerys_walk() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_notice_click(ROOM, None);
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1));

        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert!(app.images.viewer_open() && app.gallery_behind.is_some());
        app.on_notice_click(ROOM, None);
        assert!(!app.images.viewer_open() && app.gallery_behind.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1));
    }

    /// A gallery that waited behind a window comes back on the screen when the window
    /// closes by itself (a tick finds it gone), not only once something else is drawn.
    #[test]
    fn a_gallery_back_after_a_window_closed_by_itself_is_drawn() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert!(app.images.viewer_open());
        app.perform(Action::OpenSettings);
        assert!(app.modal.is_some() && app.images.viewer_open());
        // What the viewer showed went meanwhile: the list waits behind the window.
        app.close_viewer();
        assert!(app.gallery_behind.is_some());
        // The window closes by itself (as the verification's does), and that is drawn.
        app.modal = None;
        app.take_dirty();
        app.on_tick();
        assert!(matches!(app.modal, Some(Modal::Gallery(_))));
        assert!(app.take_dirty());
        assert_eq!(asked(&mut commands), (vec![], 0));
    }

    /// What a walk of the session before brings, after a logout, is dropped.
    #[test]
    fn a_walk_of_the_session_before_is_dropped() {
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.reset_session();
        assert!(app.collect.gallery.is_none());
        page(&mut app, 1, entries(&[with_picture("$late", NOON)]), &[]);
        done(&mut app, 1, Some(Cut::Limit), Some("t9"));
        assert!(app.modal.is_none());
        assert!(app.gallery_behind.is_none());
        assert_eq!(asked(&mut commands), (vec![], 0));
    }

    /// On a phone, a notice in the viewer gets room beside the hint, and where the
    /// buttons do not both fit, Download stays.
    #[test]
    fn the_viewer_on_a_phone_says_its_notice_and_keeps_download() {
        let (mut app, _commands) = app_with(held());
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        // A page without a player: Play says so, and the viewer stays.
        app.on_event(key(KeyCode::Enter));
        assert!(app.images.viewer_open());
        assert!(!app.video_open());
        let shown = screen(&mut app, 41);
        assert!(shown.contains("This browser cannot"), "{shown}");
        app.toast = None;
        // Play and Download side by side take 20 columns; 19 are inside the frame.
        let mut terminal = Terminal::new(TestBackend::new(21, 24)).unwrap();
        terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        let narrow = format!("{}", terminal.backend());
        assert!(narrow.contains("Download"), "{narrow}");
        assert!(!narrow.contains("Play"), "{narrow}");
    }

    /// In the browser, its page's player playing every kind; on a phone or not.
    fn browser_with(messages: Vec<Message>, phone: bool) -> (App, UnboundedReceiver<MatrixCmd>) {
        let (mut app, commands) = app_with(messages);
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(phone);
        app.set_video_formats(Formats::ALL);
        app.take_os_requests();
        (app, commands)
    }

    /// What the worker was asked to download: videos to play (their number, file and
    /// the most they may be), files to save, and downloads given up.
    fn downloads(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::FetchVideo {
                    id,
                    file,
                    max_bytes,
                } => Some(format!("play {id} {} {max_bytes}", file.key)),
                MatrixCmd::SaveFile { file, open, .. } => Some(format!("save {} {open}", file.key)),
                MatrixCmd::CancelVideo => Some("cancel".to_owned()),
                _ => None,
            })
            .collect()
    }

    /// Opens the gallery, the viewer on its video, and presses Play.
    fn play_from_viewer(app: &mut App) {
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(app), Some("mxc://example.org/$v-still.jpg"));
        app.on_event(key(KeyCode::Enter));
        assert!(app.video_open());
    }

    /// Video `id` came, and plays.
    fn plays(app: &mut App, id: u64) {
        app.on_matrix(MatrixEvent::VideoFetched {
            id,
            result: Ok(b"\0\0\0\x18ftypisom\0\0\x02\0".to_vec().into()),
        });
        app.on_video(Update {
            id,
            event: Event::Ready,
        });
        assert_eq!(
            app.video_overlay().map(|shown| shown.phase),
            Some(Phase::Playing)
        );
    }

    fn ctrl_p() -> InputEvent {
        InputEvent::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL))
    }

    /// In the browser, Play in the viewer plays the video in the page's player over
    /// the chat, the gallery waiting behind it; Esc, a click outside it and the
    /// page's own close come back to the viewer on its entry.
    #[test]
    fn the_browser_plays_a_video_of_the_viewer_and_closing_it_comes_back() {
        let (mut app, mut commands) = browser_with(held(), false);
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        let shown = screen(&mut app, 80);
        assert!(shown.contains("▶ Play"), "{shown}");
        assert!(shown.contains("Enter play"), "{shown}");
        app.take_os_requests();
        app.on_event(key(KeyCode::Enter));
        assert!(app.video_interactive());
        assert!(!app.images.viewer_open());
        assert!(app.modal.is_none());
        assert_eq!(app.video_overlay().unwrap().title, "$v.bin");
        assert_eq!(app.take_os_requests(), [OsRequest::UnlockVideo]);
        assert_eq!(
            downloads(&mut commands),
            ["play 1 mxc://example.org/$v.bin 250000000"]
        );
        plays(&mut app, 1);
        // The walk goes on behind it.
        page(
            &mut app,
            1,
            entries(&[with_picture("$old", NOON - 5 * HOUR)]),
            &[],
        );
        assert!(app.video_open());
        assert!(matches!(
            app.take_os_requests().as_slice(),
            [OsRequest::PlayVideo { id: 1, .. }]
        ));

        app.on_event(key(KeyCode::Esc));
        assert!(!app.video_open());
        assert_eq!(app.take_os_requests(), [OsRequest::CloseVideo]);
        assert!(app.modal.is_none());
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        let view = app.gallery_view().unwrap();
        assert_eq!((view.at, view.of), (3, 4));
        // ← (older) and → (newer) step from it as before.
        app.on_event(key(KeyCode::Left));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        app.on_event(key(KeyCode::Right));

        // A click outside the video.
        app.on_event(key(KeyCode::Enter));
        screen(&mut app, 80);
        let outside = hit_at(&app, HitId::Backdrop).expect("a backdrop");
        click(&mut app, outside);
        assert!(!app.video_open());
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        assert_eq!(
            app.take_os_requests(),
            [OsRequest::UnlockVideo, OsRequest::ReleaseVideo]
        );
        assert_eq!(
            downloads(&mut commands),
            ["play 2 mxc://example.org/$v.bin 250000000", "cancel"]
        );

        // The page's own close.
        app.on_event(key(KeyCode::Enter));
        plays(&mut app, 3);
        app.on_video(Update {
            id: 3,
            event: Event::Closed,
        });
        assert!(!app.video_open());
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        // Esc then goes back to the list, on the video.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(list(&app).place.selected, 2);
        assert_eq!(toast(&app), "");
    }

    /// In the browser's list without pictures, Enter on a video plays it; closing it
    /// comes back to the list.
    #[test]
    fn the_browsers_list_without_pictures_plays_a_video() {
        let (mut app, mut commands) = browser_with(held(), false);
        app.images = ImageStore::new(Graphics::off());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(app.video_interactive());
        assert!(app.modal.is_none());
        assert_eq!(
            downloads(&mut commands),
            ["play 1 mxc://example.org/$v.bin 250000000"]
        );
        app.on_event(key(KeyCode::Esc));
        assert!(!app.video_open());
        // It was still on its way: given up.
        assert_eq!(downloads(&mut commands), ["cancel"]);
        assert!(!app.images.viewer_open());
        assert_eq!(list(&app).place.selected, 2);
        assert_eq!(list(&app).viewing, None);
        assert_eq!(toast(&app), "");
        // Enter on a file still saves it.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            downloads(&mut commands),
            ["save mxc://example.org/$f.bin true"]
        );
        assert!(!app.video_open());
    }

    /// A bridge's GIF plays from the gallery as it does from the chat, silent and over and
    /// over: as the entry says that the walk put in the place of the held one.
    #[test]
    fn a_bridges_gif_found_by_the_walk_loops_in_the_player() {
        for gif_loop in [true, false] {
            let (mut app, _commands) = browser_with(held(), false);
            app.perform(Action::OpenGallery);
            let mut video = with_video("$v", NOON - 3 * HOUR, true);
            video.file.as_mut().unwrap().gif_loop = gif_loop;
            page(&mut app, 1, entries(&[video]), &[]);
            for code in [KeyCode::Down, KeyCode::Down, KeyCode::Enter, KeyCode::Enter] {
                app.on_event(key(code));
            }
            plays(&mut app, 1);
            let looped = app.take_os_requests().into_iter().find_map(|request| {
                let OsRequest::PlayVideo { gif_loop, .. } = request else {
                    return None;
                };
                Some(gif_loop)
            });
            assert_eq!(looped, Some(gif_loop));
        }
    }

    /// The gallery's video has the player's caps (100 MB on a phone, 250 MB on a
    /// desktop) and checks: what is refused says why at once, with nothing fetched;
    /// what the browser cannot play offers Download original.
    #[test]
    fn a_video_of_the_gallery_has_the_players_caps_and_checks() {
        let sized = |size: u64, mime: Option<&str>| {
            let mut messages = held();
            let file = messages[1].file.as_mut().unwrap();
            file.size = Some(size);
            file.mime = mime.map(str::to_owned);
            messages
        };
        // A phone: 150 MB is too large; nothing is fetched, nor saved by `s`.
        let (mut app, mut commands) = browser_with(sized(150_000_000, None), true);
        play_from_viewer(&mut app);
        let shown = app.video_overlay().unwrap();
        assert_eq!(shown.phase, Phase::Failed);
        assert!(!shown.can_download);
        let why = shown.message.unwrap();
        assert!(
            why.contains("on phones") && why.contains("terminal app"),
            "{why}"
        );
        app.on_event(key(KeyCode::Char('s')));
        assert!(app.take_os_requests().is_empty());
        assert!(downloads(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        // ... 50 MB plays, up to 100 MB.
        let (mut app, mut commands) = browser_with(sized(50_000_000, None), true);
        play_from_viewer(&mut app);
        assert_eq!(
            downloads(&mut commands),
            ["play 1 mxc://example.org/$v.bin 100000000"]
        );
        // A desktop: 150 MB plays; 300 MB is too large.
        let (mut app, mut commands) = browser_with(sized(150_000_000, None), false);
        play_from_viewer(&mut app);
        assert_eq!(
            downloads(&mut commands),
            ["play 1 mxc://example.org/$v.bin 250000000"]
        );
        let (mut app, mut commands) = browser_with(sized(300_000_000, None), false);
        play_from_viewer(&mut app);
        let shown = app.video_overlay().unwrap();
        assert_eq!(shown.phase, Phase::Failed);
        assert!(!shown.can_download);
        assert!(downloads(&mut commands).is_empty());
        // A kind the browser cannot play: Download original saves it.
        let (mut app, mut commands) =
            browser_with(sized(1_000_000, Some("video/x-msvideo")), false);
        app.set_video_formats(Formats::default().with(Format::Mp4, true));
        play_from_viewer(&mut app);
        let shown = app.video_overlay().unwrap();
        assert_eq!(shown.phase, Phase::Failed);
        assert!(shown.can_download);
        assert!(shown.message.unwrap().contains("AVI"));
        assert!(app.take_os_requests().is_empty());
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(
            downloads(&mut commands),
            ["save mxc://example.org/$v.bin false"]
        );
        assert!(app.video_open());
    }

    /// `s`, Save in the palette, and the palette's own Save over it save the video
    /// that plays (from the page's copy, nothing downloaded again), with no chat
    /// open too; while it loads, nothing is saved, not the gallery's entry either.
    #[test]
    fn saving_while_a_video_of_the_gallery_plays_saves_it() {
        let (mut app, mut commands) = browser_with(held(), false);
        app.close_chat();
        play_from_viewer(&mut app);
        downloads(&mut commands);
        app.take_os_requests();
        app.on_event(key(KeyCode::Char('s')));
        app.perform(Action::Save);
        assert!(!app.palette_context().viewer_saves);
        assert!(app.take_os_requests().is_empty());
        assert!(downloads(&mut commands).is_empty());

        plays(&mut app, 1);
        app.take_os_requests();
        let downloaded = || OsRequest::DownloadVideo {
            name: "$v.bin".to_owned(),
        };
        app.on_event(key(KeyCode::Char('s')));
        assert_eq!(app.take_os_requests(), [downloaded()]);
        assert!(app.palette_context().viewer_saves);
        app.perform(Action::Save);
        assert_eq!(app.take_os_requests(), [downloaded()]);
        app.on_event(ctrl_p());
        for c in "save file".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.take_os_requests(), [downloaded()]);
        assert!(app.video_open());
        assert!(downloads(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
    }

    /// A video of the gallery plays on while its entry is a video still (edited into
    /// another one too). Gone, or no video any more, it closes, says why, and the
    /// gallery comes back as the page left it: its viewer on the nearest picture or
    /// video, or its list. So it does when the app learns of a deletion first.
    #[test]
    fn a_video_of_the_gallery_closes_when_its_entry_goes() {
        let at = NOON - 3 * HOUR;
        // Edited into another video: it plays on. Into a file: it closes, and the
        // viewer shows the nearest picture, older first.
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        plays(&mut app, 1);
        app.take_os_requests();
        let mut renamed = with_video("$v", at, true);
        renamed.file.as_mut().unwrap().name = "renamed.mp4".to_owned();
        page(&mut app, 1, entries(&[renamed]), &[]);
        assert!(app.video_open());
        assert_eq!(toast(&app), "");
        page(
            &mut app,
            1,
            entries(&[with_file("$v", at, MediaKind::File)]),
            &[],
        );
        assert!(!app.video_open());
        assert_eq!(app.take_os_requests(), [OsRequest::CloseVideo]);
        assert_eq!(toast(&app), "That message is a file now");
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));

        // Into a picture: the viewer shows it.
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        page(&mut app, 1, entries(&[with_picture("$v", at)]), &[]);
        assert!(!app.video_open());
        assert_eq!(toast(&app), "That message is a picture now");
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v.png"));

        // Deleted, in a page of the walk.
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        page(&mut app, 1, Vec::new(), &["$v"]);
        assert!(!app.video_open());
        assert_eq!(toast(&app), "That message was deleted or changed");
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));

        // Deleted, in the messages the app holds: the gallery leaves it out too.
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        plays(&mut app, 1);
        app.take_os_requests();
        app.on_tick();
        assert!(app.video_open());
        app.rooms[0].messages[1].kind = MsgKind::Redacted;
        app.rooms[0].messages[1].file = None;
        app.on_tick();
        assert!(!app.video_open());
        assert!(app.take_os_requests().contains(&OsRequest::CloseVideo));
        assert_eq!(toast(&app), "That message was deleted or changed");
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(ids(list(&app)), ["$p2", "$f", "$p1"]);

        // Played from the list, the list comes back without it.
        let (mut app, _commands) = browser_with(held(), false);
        app.images = ImageStore::new(Graphics::off());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(app.video_open());
        page(&mut app, 1, Vec::new(), &["$v"]);
        assert!(!app.video_open());
        assert_eq!(toast(&app), "That message was deleted or changed");
        assert_eq!(ids(list(&app)), ["$p2", "$f", "$p1"]);
    }

    /// What the viewer shows, or a video plays from, going while a window is over
    /// it (the palette, the settings): the gallery waits behind that window, its walk
    /// going on, and comes back when the window closes.
    #[test]
    fn the_gallery_waits_behind_a_window_over_its_viewer_or_video() {
        // The viewer's last picture or video goes.
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        app.on_event(ctrl_p());
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        page(&mut app, 1, Vec::new(), &["$p2", "$v", "$p1"]);
        assert!(!app.images.viewer_open());
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        app.on_tick();
        assert_eq!(asked(&mut commands), (vec![], 0), "the walk goes on");
        app.on_event(key(KeyCode::Esc));
        assert_eq!(ids(list(&app)), ["$f"]);
        assert_eq!(list(&app).viewing, None);
        assert_eq!(toast(&app), "That message was deleted or changed");

        // A video played from the list, stopped from the desktop (its media keys)
        // under the settings.
        let (mut app, mut commands) = browser_with(held(), false);
        app.images = ImageStore::new(Graphics::off());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        plays(&mut app, 1);
        // As the palette opens them over the video.
        app.perform(Action::OpenSettings);
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        assert!(app.video_open());
        app.on_video(Update {
            id: 1,
            event: Event::Closed,
        });
        assert!(!app.video_open());
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        app.on_tick();
        assert_eq!(asked(&mut commands), (vec![], 0), "the walk goes on");
        app.on_event(key(KeyCode::Esc));
        assert_eq!(list(&app).place.selected, 2);

        // Something else picked in the palette instead: the gallery does not come back.
        let (mut app, mut commands) = app_with(held());
        app.rooms
            .push(Room::new("!b:example.org", "Beta Notes", RoomKind::Room));
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        app.on_event(ctrl_p());
        page(&mut app, 1, Vec::new(), &["$p2", "$v", "$p1"]);
        for c in "beta notes".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            app.room().map(|room| room.name.as_str()),
            Some("Beta Notes")
        );
        assert!(app.modal.is_none());
        assert!(app.gallery_behind.is_none());
        app.on_tick();
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");
    }

    /// The help stays open over what goes behind it: the viewer moves on to the
    /// nearest picture or video, and a gallery's list waits until the help closes.
    #[test]
    fn the_help_stays_open_when_the_gallery_changes_behind_it() {
        // A video played from the viewer is deleted: the viewer shows the nearest
        // picture behind the help.
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        plays(&mut app, 1);
        app.on_event(key(KeyCode::F(1)));
        assert!(app.help_open);
        page(&mut app, 1, Vec::new(), &["$v"]);
        assert!(!app.video_open());
        assert!(app.help_open);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));

        // The viewer's picture changed into a file: the next one shows behind it.
        let (mut app, _commands) = app_with(held());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::F(1)));
        assert!(app.help_open);
        let file = with_file("$p2", NOON - HOUR, MediaKind::File);
        page(&mut app, 1, entries(&[file]), &[]);
        assert!(app.help_open);
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));

        // A video played from the list closes: the list waits for the help to close.
        let (mut app, _commands) = browser_with(held(), false);
        app.images = ImageStore::new(Graphics::off());
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        plays(&mut app, 1);
        app.on_event(key(KeyCode::F(1)));
        app.on_video(Update {
            id: 1,
            event: Event::Closed,
        });
        assert!(!app.video_open());
        assert!(app.help_open);
        assert!(app.modal.is_none());
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        assert_eq!(list(&app).place.selected, 2);
    }

    /// A video of the gallery goes with the gallery, not with the open room (the
    /// gallery is of a room, open or not): a room change under it, or the chat
    /// closing, leaves it playing. What takes the place of both (a pick in the
    /// palette, a logout) closes it, and the gallery does not come back.
    #[test]
    fn a_video_of_the_gallery_goes_with_the_gallery() {
        let (mut app, mut commands) = browser_with(held(), false);
        app.rooms
            .push(Room::new("!b:example.org", "Beta Notes", RoomKind::Room));
        play_from_viewer(&mut app);
        plays(&mut app, 1);
        app.take_os_requests();
        app.open_room(1);
        app.on_tick();
        assert!(app.video_open());
        app.close_chat();
        app.on_tick();
        assert!(app.video_open());
        let requests = app.take_os_requests();
        assert!(
            !requests
                .iter()
                .any(|request| matches!(request, OsRequest::CloseVideo | OsRequest::ReleaseVideo)),
            "{requests:?}"
        );
        app.on_event(key(KeyCode::Esc));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));

        // A room picked in the palette.
        app.on_event(key(KeyCode::Enter));
        downloads(&mut commands);
        app.take_os_requests();
        app.on_event(ctrl_p());
        for c in "beta notes".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            app.room().map(|room| room.name.as_str()),
            Some("Beta Notes")
        );
        assert!(!app.video_open());
        assert!(!app.images.viewer_open());
        assert!(app.modal.is_none());
        assert!(app.gallery_behind.is_none());
        assert_eq!(downloads(&mut commands), ["cancel"]);
        assert!(app.take_os_requests().contains(&OsRequest::ReleaseVideo));
        app.on_tick();
        assert!(app.modal.is_none());

        // A logout.
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        plays(&mut app, 1);
        app.take_os_requests();
        app.reset_session();
        assert!(!app.video_open());
        assert!(app.take_os_requests().contains(&OsRequest::CloseVideo));
        assert!(app.modal.is_none());
        assert!(app.gallery_behind.is_none());
        assert!(!app.images.viewer_open());
    }

    /// The room list as the server sends it, with only `id` in it.
    fn only(id: &str) -> MatrixEvent {
        MatrixEvent::Rooms(vec![crate::matrix::RoomSummary {
            id: id.to_owned(),
            name: "Beta Notes".to_owned(),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        }])
    }

    /// A room gone from the list (left, or the user was removed from it) takes its
    /// gallery with it, shown or waiting behind the viewer or a video of it: its walk
    /// ends, and nothing of it comes back.
    #[test]
    fn a_room_that_is_gone_takes_its_gallery_with_it() {
        const BETA: &str = "!b:example.org";
        // The list.
        let (mut app, mut commands) = app_with(held());
        app.rooms
            .push(Room::new(BETA, "Beta Notes", RoomKind::Room));
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_matrix(only(BETA));
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");

        // The viewer.
        let (mut app, mut commands) = app_with(held());
        app.rooms
            .push(Room::new(BETA, "Beta Notes", RoomKind::Room));
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert!(app.images.viewer_open());
        app.on_matrix(only(BETA));
        assert!(!app.images.viewer_open());
        assert!(app.gallery_behind.is_none());
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");

        // A video played from the viewer.
        let (mut app, mut commands) = browser_with(held(), false);
        app.rooms
            .push(Room::new(BETA, "Beta Notes", RoomKind::Room));
        play_from_viewer(&mut app);
        plays(&mut app, 1);
        asked(&mut commands);
        app.take_os_requests();
        app.on_matrix(only(BETA));
        assert!(!app.video_open());
        assert!(app.take_os_requests().contains(&OsRequest::CloseVideo));
        assert!(!app.images.viewer_open());
        assert!(app.gallery_behind.is_none());
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");
        app.on_tick();
        assert!(app.modal.is_none() && !app.images.viewer_open());
    }

    /// A room that leaves the list as replaced (another room opened under its gallery,
    /// and the room it continues in is joined) takes its gallery with it; so does one
    /// left out before, once it is gone from the list altogether.
    #[test]
    fn a_room_that_leaves_the_list_as_replaced_takes_its_gallery_with_it() {
        const BETA: &str = "!b:example.org";
        let replaced = || {
            let MatrixEvent::Rooms(mut list) = only(BETA) else {
                unreachable!()
            };
            list[0].lineage.predecessor = Some(ROOM.to_owned());
            let MatrixEvent::Rooms(old) = only(ROOM) else {
                unreachable!()
            };
            let mut old = old.into_iter().next().expect("one room");
            old.lineage.tombstoned = true;
            old.lineage.successor = Some(BETA.to_owned());
            list.insert(0, old);
            MatrixEvent::Rooms(list)
        };
        let (mut app, mut commands) = app_with(held());
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        // Open: it stays listed while it is, and its gallery stays.
        app.on_matrix(replaced());
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(ROOM));
        assert!(matches!(app.modal, Some(Modal::Gallery(_))));
        // The new room opened under the gallery (as a join asked for before would).
        app.manage.record_pending_open(BETA.to_owned());
        app.on_matrix(replaced());
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(BETA));
        assert!(app.rooms.iter().all(|room| room.id != ROOM));
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");

        // Left out with its gallery still there, then gone.
        let (mut app, mut commands) = app_with(held());
        app.rooms
            .push(Room::new(BETA, "Beta Notes", RoomKind::Room));
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.left_out_for_test(ROOM);
        app.on_matrix(only(BETA));
        assert!(app.modal.is_none());
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");
    }

    /// The gallery going some other way than through the video (a picture of the
    /// timeline opened over it, say) takes its video with it at the next tick.
    #[test]
    fn a_video_of_a_gallery_that_went_closes() {
        let (mut app, _commands) = browser_with(held(), false);
        play_from_viewer(&mut app);
        app.gallery_behind = None;
        app.on_tick();
        assert!(!app.video_open());
        assert!(app.modal.is_none());
        assert!(!app.images.viewer_open());
    }

    /// A video of the timeline played while the gallery waits behind the viewer (no
    /// key or click does that now) is none of the gallery's: the gallery goes, as for
    /// a picture of the timeline, and its walk ends at the next tick. Left waiting,
    /// its entry would be what `s` saves once the video closes.
    #[test]
    fn a_video_of_the_timeline_takes_the_gallerys_place() {
        let (mut app, mut commands) = browser_with(held(), false);
        app.perform(Action::OpenGallery);
        asked(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        assert!(app.gallery_behind.is_some());
        assert!(app.open_video(1));
        assert!(app.video_open());
        assert_eq!(app.video_from_gallery(), None);
        assert!(app.gallery_behind.is_none());
        app.on_tick();
        assert_eq!(asked(&mut commands), (vec![], 1), "its walk ends");
        app.on_event(key(KeyCode::Esc));
        assert!(!app.video_open());
        assert!(!app.images.viewer_open());
        assert!(app.modal.is_none());
        assert!(app.gallery_viewed().is_none());
    }

    #[test]
    fn the_demo_lists_what_it_holds() {
        let mut app = App::demo();
        let design = app
            .rooms
            .iter()
            .find(|room| room.name == "design")
            .unwrap()
            .id
            .clone();
        app.open_gallery_of(&design);
        assert_eq!(list(&app).walk, Walk::Offline);
        assert_eq!(list(&app).found.len(), 1);
        let shown = screen(&mut app, 80);
        assert!(shown.contains("palette.png"), "{shown}");
        assert!(
            shown.contains("In the loaded messages (1 found)"),
            "{shown}"
        );
    }

    /// A list as a walk leaves it at its bound: long names, a year-old file.
    fn walked_list() -> GalleryPopup {
        let mut sunset = with_picture("$sunset", NOON - HOUR);
        if let Some(image) = &mut sunset.image {
            image.name = "sunset-over-the-harbour-at-low-tide.jpg".to_owned();
        }
        let mut report = with_file("$report", NOON - 2 * HOUR, MediaKind::File);
        let mut trip = with_video("$trip", NOON - 26 * HOUR, false);
        let mut song = with_file("$song", NOON - 400 * 24 * HOUR, MediaKind::Audio);
        for (message, name) in [
            (&mut report, "quarterly-report-final-v3.pdf"),
            (&mut trip, "boat-trip.mp4"),
            (&mut song, "sea-shanty.ogg"),
        ] {
            if let Some(file) = &mut message.file {
                file.name = name.to_owned();
            }
        }
        GalleryPopup::new(
            ROOM.to_owned(),
            "Alpha Plans".to_owned(),
            entries(&[sunset, report, trip, song]),
            Walk::Paused {
                why: Pause::Bound,
                from: Some("t9".to_owned()),
            },
        )
    }

    /// The demo on the day of [`NOON`]: a row is dated on the day it is drawn.
    fn demo_on_noons_day() -> App {
        let mut app = App::demo();
        app.date_clock = crate::dates::Clock::Fixed(jiff::civil::date(2026, 12, 8));
        app.on_tick();
        app
    }

    #[test]
    fn the_list_on_a_desktop_and_on_a_phone() {
        let mut app = demo_on_noons_day();
        app.modal = Some(Modal::Gallery(Box::new(walked_list())));
        insta::assert_snapshot!("gallery_list_80", screen(&mut app, 80));
        let mut app = demo_on_noons_day();
        app.set_platform(crate::platform::Platform::Browser);
        app.modal = Some(Modal::Gallery(Box::new(walked_list())));
        insta::assert_snapshot!("gallery_list_41", screen(&mut app, 41));
    }

    #[test]
    fn the_viewer_from_the_gallery_has_sides_to_step_and_a_play_button() {
        let mut app = App::demo();
        app.images = ImageStore::new(Graphics::halfblocks());
        app.modal = Some(Modal::Gallery(Box::new(walked_list())));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        let shown = screen(&mut app, 80);
        insta::assert_snapshot!("gallery_viewer_80", shown);
        // The sides are clicked (or tapped) to step: left is older (the end here),
        // right is newer ($sunset).
        let (width, height) = (80, 24);
        let at = |x: u16| app.hits.at(x, height / 2);
        assert_eq!(at(2), Some(crate::ui::hit::HitId::ViewerStep(true)));
        assert_eq!(
            at(width - 3),
            Some(crate::ui::hit::HitId::ViewerStep(false))
        );
        // Clicking the left (older) side at the oldest loaded entry stays and says so.
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: 2,
            row: height / 2,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$trip.bin"));
        assert_eq!(
            toast(&app),
            "The oldest found so far: the list's last row looks further back"
        );
        // Clicking the right (newer) side steps to the newer picture.
        app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: width - 3,
            row: height / 2,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$sunset.png"));
    }

    /// The text cursor of the message box, or of the room filter, does not show
    /// through the viewer of the gallery (which leaves the focus where it was), nor
    /// stay lit under a video playing over the chat.
    #[test]
    fn no_text_cursor_shows_over_the_viewer_or_under_a_video() {
        let cursor_shown = |app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| ui::draw(frame, app)).unwrap();
            terminal.backend().cursor_visible()
        };
        let (mut app, _commands) = browser_with(held(), false);
        app.focus = Pane::Composer;
        app.composer.set_text("draft");
        assert!(cursor_shown(&mut app));
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(app.images.viewer_open());
        assert_eq!(app.focus, Pane::Composer);
        assert!(!cursor_shown(&mut app), "over the viewer");
        app.on_event(key(KeyCode::Enter));
        assert!(app.video_open());
        assert!(!cursor_shown(&mut app), "under the video");
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none() && !app.images.viewer_open());
        assert!(cursor_shown(&mut app));

        // The room filter's.
        app.focus = Pane::Sidebar;
        app.sidebar.filter.set("al");
        assert!(cursor_shown(&mut app));
        app.perform(Action::OpenGallery);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(app.images.viewer_open());
        assert!(!cursor_shown(&mut app), "over the viewer");
        app.on_event(key(KeyCode::Enter));
        assert!(app.video_open());
        assert!(!cursor_shown(&mut app), "under the video");
    }

    #[test]
    fn gallery_video_ignores_deleted_message_with_same_event_id_in_other_room() {
        let (mut app, _commands) = browser_with(held(), false);
        let mut other = Room::new("!b:example.org", "Beta Notes", RoomKind::Room);
        let mut redacted = with_video("$v", NOON - 3 * HOUR, true);
        redacted.kind = MsgKind::Redacted;
        redacted.file = None;
        other.messages.push(redacted);
        app.rooms.push(other);

        play_from_viewer(&mut app);
        plays(&mut app, 1);
        app.take_os_requests();

        // Switch the open room under the gallery to Beta Notes, whose own redacted
        // message shares the event ID "$v": must NOT close Alpha's gallery video.
        app.open_room(1);
        app.on_tick();
        assert!(app.video_open());
        assert_eq!(toast(&app), "");

        // Editing the video's message in Alpha itself into a file closes it on tick.
        app.rooms[0].messages[1]
            .file
            .as_mut()
            .expect("video attachment")
            .kind = MediaKind::File;
        app.on_tick();
        assert!(!app.video_open());
        assert_eq!(toast(&app), "That message was deleted or changed");
    }

    /// agy's note on labels that go stale, for the gallery: a list left open over
    /// midnight dates the evening's entries, and writes dates as the Date style says
    /// as soon as it changes.
    #[test]
    fn a_gallery_open_over_midnight_dates_the_evenings_entries_as_the_user_writes_dates() {
        let today = jiff::civil::date(2026, 12, 16);
        let evening = Zone::Local
            .earliest(today.at(23, 50, 0, 0))
            .and_then(|at| u64::try_from(at.as_millisecond()).ok())
            .unwrap();
        let (mut app, _commands) = app_with(vec![with_picture("$p", evening)]);
        app.date_clock = crate::dates::Clock::Fixed(today);
        app.on_tick();
        app.open_gallery();
        let row = |app: &mut App| {
            screen(app, 80)
                .lines()
                .find(|line| line.contains("$p.png"))
                .map(str::to_owned)
                .unwrap_or_default()
        };
        let before = row(&mut app);
        assert!(before.contains("erin · 23:50 "), "{before}");
        app.take_dirty();
        app.date_clock = crate::dates::Clock::Fixed(today.tomorrow().unwrap());
        app.on_tick();
        assert!(app.take_dirty(), "midnight draws again");
        let after = row(&mut app);
        assert!(after.contains("erin · 16 Dec "), "{after}");
        app.date_style = crate::dates::DateStyle::Iso;
        let iso = row(&mut app);
        assert!(iso.contains("erin · 2026-12-16 "), "{iso}");
        app.date_style = crate::dates::DateStyle::Off;
        let off = row(&mut app);
        assert!(off.contains("erin · 16 Dec "), "no day lines here: {off}");
    }

    #[test]
    fn gallery_viewer_steps_older_with_left_h_and_swipe_and_newer_with_right_l_and_swipe() {
        let (mut app, _commands) = app_with(held());
        app.perform(Action::OpenGallery);
        done(&mut app, 1, None, None);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        assert_eq!(
            app.gallery_view().map(|v| (v.at, v.of, v.older, v.newer)),
            Some((3, 3, true, false))
        );
        // `h` steps older (skips file to video), swipe-right (`ViewerStep(true)`) steps older to $p1.
        app.on_event(key(KeyCode::Char('h')));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            true,
        )));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p1.png"));
        assert_eq!(
            app.gallery_view().map(|v| (v.at, v.of, v.older, v.newer)),
            Some((1, 3, false, true))
        );
        // Walk reached Start: stepping left at oldest says so.
        app.on_event(key(KeyCode::Left));
        assert_eq!(toast(&app), "This is the oldest picture or video");
        // `l` and swipe-left (`ViewerStep(false)`) step newer.
        app.on_event(key(KeyCode::Char('l')));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$v-still.jpg"));
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
            false,
        )));
        assert_eq!(shown_key(&app), Some("mxc://example.org/$p2.png"));
        app.on_event(key(KeyCode::Right));
        assert_eq!(toast(&app), "This is the newest picture or video");
        // Esc still returns to the Gallery list.
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert!(matches!(app.modal, Some(Modal::Gallery(_))));
    }

    #[test]
    fn gallery_viewer_disables_timeline_message_actions_in_palette_while_keeping_save() {
        let mut msgs = held();
        for m in &mut msgs {
            m.own = true;
        }
        // Add a translatable text message and a playable/transcribable voice message to
        // verify Translate, Transcribe, and PlayAudio are greyed over the gallery viewer.
        let mut text_msg = Message {
            id: "txt".into(),
            item: Some(crate::model::ItemRef::Event("$txt".into())),
            sender: "alice".into(),
            body: "Bonjour tout le monde".into(),
            own: true,
            ..Message::default()
        };
        text_msg.sent_at = Some(NOON + HOUR * 4);
        let mut voice_msg = with_file("$vox", NOON + HOUR * 5, MediaKind::Voice);
        voice_msg.own = true;
        msgs.push(text_msg);
        msgs.push(voice_msg);

        let (mut app, _commands) = app_with(msgs);
        app.set_test_notes(std::path::PathBuf::from("/tmp"), true);
        app.set_test_player(crate::audio::Kind::Mpv, std::path::PathBuf::from("/tmp"));
        let text_idx = app.messages().len() - 2;
        let voice_idx = app.messages().len() - 1;

        // Sanity check: without the gallery viewer, Translate (on text) and Transcribe +
        // PlayAudio (on voice) are enabled.
        app.timeline.selected = Some(text_idx);
        assert!(app.palette_context().notes.translate.possible());
        app.timeline.selected = Some(voice_idx);
        assert!(app.palette_context().notes.transcribe.possible());
        assert!(app.palette_context().audio.can_play);

        // Open the gallery and view an entry.
        app.perform(Action::OpenGallery);
        done(&mut app, 1, None, None);
        app.on_event(key(KeyCode::Enter));
        assert!(app.gallery_viewed().is_some());

        // Over the gallery viewer: timeline message actions (Delete, Forward, React, Reply,
        // Transcribe, Translate, PlayAudio, and timeline ContextMenu) MUST all be present
        // and disabled for both selected text and selected voice messages, while Save stays enabled!
        app.focus = Pane::Timeline;
        for selected in [text_idx, voice_idx] {
            app.timeline.selected = Some(selected);
            let ctx = app.palette_context();
            assert!(!ctx.selection.has_selection);
            assert!(!ctx.notes.translate.possible());
            assert!(!ctx.notes.transcribe.possible());
            assert!(!ctx.audio.can_play);
            assert!(ctx.viewer_saves);
            app.perform(Action::OpenPalette);
            let Some(Modal::Palette(palette)) = &app.modal else {
                panic!("palette should open over gallery viewer");
            };
            assert!(palette.message_target.is_none());
            for disabled in [
                Action::Delete,
                Action::ForwardMessage,
                Action::React,
                Action::Reply,
                Action::Translate,
                Action::Transcribe,
                Action::PlayAudio,
                Action::ContextMenu,
            ] {
                let entry = palette
                    .entries
                    .iter()
                    .find(|e| e.target == crate::palette::Target::Action(disabled))
                    .unwrap_or_else(|| {
                        panic!("{disabled:?} entry missing from palette (selected={selected})")
                    });
                assert!(
                    !entry.enabled,
                    "{disabled:?} must be disabled over gallery viewer (selected={selected})"
                );
                if disabled == Action::ContextMenu {
                    assert!(
                        entry.title.contains("no message is selected"),
                        "ContextMenu disabled title should explain why, got {:?}",
                        entry.title
                    );
                }
            }
            let save = palette
                .entries
                .iter()
                .find(|e| e.target == crate::palette::Target::Action(Action::Save))
                .expect("Save entry present");
            assert!(save.enabled, "Save must stay enabled over gallery viewer");
            app.on_event(key(KeyCode::Esc));
        }
    }

    #[test]
    fn gallery_viewer_palette_stop_audio_stops_playing_and_never_starts_selected_voice() {
        let mut msgs = held();
        let mut voice_a = with_file("$voxa", NOON + HOUR * 4, MediaKind::Voice);
        voice_a.own = true;
        let mut voice_b = with_file("$voxb", NOON + HOUR * 5, MediaKind::Voice);
        voice_b.own = true;
        msgs.push(voice_a);
        msgs.push(voice_b);

        let (mut app, mut commands) = app_with(msgs);
        app.set_test_player(crate::audio::Kind::Mpv, std::path::PathBuf::from("/tmp"));
        let idx_a = app.messages().len() - 2;
        let idx_b = app.messages().len() - 1;

        let drain_fetch_audio = |rx: &mut UnboundedReceiver<MatrixCmd>| -> usize {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|cmd| matches!(cmd, MatrixCmd::FetchAudio { .. }))
                .count()
        };
        let pick_play_audio = |app: &mut App| -> (bool, String) {
            let (idx, title, is_stop) = match &app.modal {
                Some(Modal::Palette(palette)) => {
                    let pos = palette
                        .filtered
                        .iter()
                        .position(|&i| {
                            palette.entries[i].target
                                == crate::palette::Target::Action(Action::PlayAudio)
                        })
                        .expect("PlayAudio entry present");
                    let title = palette.entries[palette.filtered[pos]].title.clone();
                    (pos, title, palette.audio_is_stop)
                }
                _ => panic!("palette should be open"),
            };
            if let Some(Modal::Palette(palette)) = &mut app.modal {
                palette.place.selected = idx;
            }
            app.after_a_pause();
            app.on_event(key(KeyCode::Enter));
            (is_stop, title)
        };

        // Start voice A playing, then move timeline selection to voice B and open the
        // gallery viewer.
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(idx_a);
        app.perform(Action::PlayAudio);
        assert!(app.audio_active());
        assert_eq!(drain_fetch_audio(&mut commands), 1);
        app.timeline.selected = Some(idx_b);

        app.perform(Action::OpenGallery);
        done(&mut app, 1, None, None);
        app.on_event(key(KeyCode::Enter));
        assert!(app.gallery_viewed().is_some());

        // (a) Palette over gallery viewer offers "Stop audio": picking it stops A, sends
        //     ZERO FetchAudio requests for B, and keeps the gallery viewer open.
        app.perform(Action::OpenPalette);
        let (is_stop, title) = pick_play_audio(&mut app);
        assert!(is_stop);
        assert_eq!(title, "Stop audio");
        assert!(!app.audio_active(), "voice A should have stopped");
        assert_eq!(
            drain_fetch_audio(&mut commands),
            0,
            "Stop audio must never start selected voice B"
        );
        assert!(app.gallery_viewed().is_some());

        // (b) Ended-meanwhile case over gallery viewer: voice A plays when the palette
        //     opens ("Stop audio"), ends before Enter -> says "Nothing is playing" and
        //     never starts B.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        app.timeline.selected = Some(idx_a);
        app.perform(Action::PlayAudio);
        assert!(app.audio_active());
        assert_eq!(drain_fetch_audio(&mut commands), 1);
        app.timeline.selected = Some(idx_b);
        app.perform(Action::OpenGallery);
        done(&mut app, 2, None, None);
        app.on_event(key(KeyCode::Enter));
        assert!(app.gallery_viewed().is_some());

        app.perform(Action::OpenPalette);
        // Sound ends while the palette is open.
        app.stop_audio();
        let _ = drain_fetch_audio(&mut commands);
        let (is_stop, title) = pick_play_audio(&mut app);
        assert!(is_stop);
        assert_eq!(title, "Stop audio");
        assert!(!app.audio_active());
        assert_eq!(drain_fetch_audio(&mut commands), 0);
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Nothing is playing")
        );

        // (c) Ended-meanwhile case in the timeline itself (voice A selected and playing
        //     when palette opens -> ends before Enter): must NOT replay A!
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        app.timeline.selected = Some(idx_a);
        app.perform(Action::PlayAudio);
        assert!(app.audio_active());
        assert_eq!(drain_fetch_audio(&mut commands), 1);
        app.perform(Action::OpenPalette);
        app.stop_audio();
        let _ = drain_fetch_audio(&mut commands);
        let (is_stop, title) = pick_play_audio(&mut app);
        assert!(is_stop);
        assert_eq!(title, "Stop audio");
        assert!(!app.audio_active());
        assert_eq!(
            drain_fetch_audio(&mut commands),
            0,
            "Stop audio after playback ended must never replay A"
        );
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Nothing is playing")
        );
    }
}
