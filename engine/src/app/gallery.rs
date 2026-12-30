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
mod tests;
