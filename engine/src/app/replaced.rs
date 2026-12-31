//! Replaced rooms on the app's side (see `crate::replaced`): an old room leaves the room
//! list once the room it continues in is joined, the banner's "Go to new room" joins
//! that room (only then, never on its own) and opens it, and the new room leads back.
//!
//! An old room is left out of `rooms` rather than marked, so that nothing that goes
//! through the rooms (unread counts, the next unread room, the rooms bar, the palette)
//! has to know of it. The last whole list is kept while a room is left out of it: the
//! old room is listed again from it when it is asked for (by the way back, or a link).

use std::collections::{HashMap, HashSet};
use std::fmt;

use super::App;
use crate::manage::Pending;
use crate::matrix::{ManageCmd, RoomCategory, RoomSummary};
use crate::modal::Modal;
use crate::model::Room;
use crate::replaced::{CHAIN_MAX, Links};

/// What the app keeps of replaced rooms.
#[derive(Default)]
pub(super) struct Replaced {
    /// The last room list as the worker sent it, while it had a room to leave out.
    last: Vec<RoomSummary>,
    /// The rooms left out of the list.
    hidden: HashSet<String>,
    /// Rooms that would have been left out, kept because they were open (or asked for),
    /// or because something of the user's is on its way there (see `App::outgoing_for`).
    kept: HashSet<String>,
    /// What is written and not sent in the rooms left out, each as it was in its room when that
    /// left the list. (That of their threads stays where it is.)
    drafts: HashMap<String, String>,
    /// An old room asked for: listed again from `last`, for the one list that does it.
    shown: Option<String>,
    /// A "Go to new room" waiting for its join: the number of its request.
    following: Option<u64>,
    /// An upgrade waiting for its new room: the number of its request.
    upgrading: Option<u64>,
}

/// Hand-written: which rooms stay out of logs.
impl fmt::Debug for Replaced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Replaced")
            .field("last", &self.last.len())
            .field("hidden", &self.hidden.len())
            .field("kept", &self.kept.len())
            .field("drafts", &self.drafts.len())
            .field("shown", &self.shown.is_some())
            .field("following", &self.following)
            .field("upgrading", &self.upgrading)
            .finish()
    }
}

/// We are in the room: an invitation or a request to join is not enough to leave the
/// old room behind.
fn joined(category: RoomCategory) -> bool {
    !matches!(category, RoomCategory::Invite | RoomCategory::Knock)
}

impl App {
    /// The room list without the rooms that continue in a room we are in. The open room
    /// stays while it is open, and so does an old room just asked for, and one that something of
    /// the user's is on its way to (see `outgoing_for`).
    pub(super) fn leave_out_replaced(&mut self, summaries: Vec<RoomSummary>) -> Vec<RoomSummary> {
        // A room left out that is not even in the worker's list any more is gone (left,
        // forgotten): its drafts go with it, as those of any room that goes.
        let gone: Vec<String> = self
            .replaced
            .hidden
            .iter()
            .filter(|id| !summaries.iter().any(|summary| summary.id == **id))
            .cloned()
            .collect();
        for room_id in gone {
            self.replaced.hidden.remove(&room_id);
            self.forget_what_is_written_in(&room_id);
            self.end_work_in(&room_id, false);
        }
        let superseded = crate::replaced::superseded(summaries.iter().map(|summary| {
            (
                summary.id.as_str(),
                &summary.lineage,
                joined(summary.category),
            )
        }));
        self.replaced.kept.clear();
        if superseded.is_empty() {
            self.replaced.last = Vec::new();
            self.replaced.hidden.clear();
            return summaries;
        }
        let open = self.room().map(|room| room.id.clone());
        self.replaced.last = summaries.clone();
        let mut hidden = HashSet::new();
        let mut listed = Vec::with_capacity(summaries.len());
        for summary in summaries {
            if !superseded.contains(&summary.id) {
                listed.push(summary);
            } else if open.as_ref() == Some(&summary.id)
                || self.replaced.shown.as_ref() == Some(&summary.id)
                || self.outgoing_for(&summary.id)
            {
                self.replaced.kept.insert(summary.id.clone());
                listed.push(summary);
            } else {
                hidden.insert(summary.id);
            }
        }
        self.replaced.hidden = hidden;
        listed
    }

    /// Room `room_id` is gone: what the user wrote for it goes with it, and its unread mark.
    pub(super) fn forget_what_is_written_in(&mut self, room_id: &str) {
        self.replaced.drafts.remove(room_id);
        self.forget_room_drafts(room_id);
        self.edits.forget_room(room_id);
        self.unread.forget(room_id);
    }

    /// Room `room_id` left the list (`replaced`: left out as an old room, else gone):
    /// its gallery closes (a view: nothing is lost). A voice message being recorded for
    /// a room that is gone is discarded, as there is nowhere for it to go; an old room
    /// is not left out while one is on its way there (see `outgoing_for`).
    pub(super) fn end_work_in(&mut self, room_id: &str, replaced: bool) {
        if !replaced && self.cancel_recording_in(room_id) {
            self.show_toast("That room is gone: the recording was discarded");
        }
        self.close_gallery_of(room_id);
        if self.timeline_viewer_in(room_id) {
            self.close_timeline_viewer();
        }
    }

    /// Something of the user's is on its way to room `room_id`: a voice message being
    /// recorded for it, files waiting there to be sent (a saved voice message among
    /// them), a send from there not answered yet (a failed one gives its files back
    /// to the room's list of waiting files, which a room left out would drop, and its
    /// text to the message box there, where nobody would see it), a big upload there,
    /// running or failed (a failed one in a room no longer listed would be dropped, with
    /// no way to try it again), or a change of a message there, on its way, kept as it
    /// was not sent, or one that the SDK may still drop. An old room stays listed until it
    /// is sent or discarded, so that nothing is lost. (A change of a message that the user
    /// has deleted does not count, see `list_again_what_needs_it`.)
    pub(super) fn outgoing_for(&self, room_id: &str) -> bool {
        self.recording_in(room_id)
            || self.attach.outgoing_in(room_id)
            || self.drafts.texts_out_in(room_id)
            || self.big_uploads.in_room(room_id)
            || self.edits.needs_room(room_id)
    }

    /// Room `room_id` as if it had been left out of the list as replaced without
    /// anything that ran in it ending: for the tests of what ends once it is gone.
    #[cfg(test)]
    pub(super) fn left_out_for_test(&mut self, room_id: &str) {
        self.rooms.retain(|room| room.id != room_id);
        self.replaced.hidden.insert(room_id.to_owned());
    }

    /// Whether `room_id` is left out of the list as replaced: not gone, its drafts stay.
    pub(super) fn is_left_out(&self, room_id: &str) -> bool {
        self.replaced.hidden.contains(room_id)
    }

    /// Room `room_id` leaves the list as replaced, with `draft` written in it.
    pub(super) fn keep_draft_of(&mut self, room_id: &str, draft: String) {
        self.replaced.drafts.insert(room_id.to_owned(), draft);
    }

    /// The draft of the room `room_id`, while that is left out of the list and was in it before.
    pub(super) fn left_out_draft(&self, room_id: &str) -> Option<&str> {
        self.replaced.drafts.get(room_id).map(String::as_str)
    }

    /// The rooms that left the list so, whose draft is here: it may be empty.
    pub(super) fn left_out_drafts(&self) -> impl Iterator<Item = &String> {
        self.replaced.drafts.keys()
    }

    pub(super) fn left_out_draft_mut(&mut self, room_id: &str) -> Option<&mut String> {
        self.replaced.drafts.get_mut(room_id)
    }

    /// Whether what is written in the room `room_id` and in its threads is kept here: the room is
    /// listed, or was until it was left out.
    pub(super) fn has_drafts_of(&self, room_id: &str) -> bool {
        self.rooms.iter().any(|room| room.id == room_id) || self.left_out_draft(room_id).is_some()
    }

    /// The draft of a room that was left out, for the room as it is listed again.
    pub(super) fn take_left_out_draft(&mut self, room_id: &str) -> Option<String> {
        self.replaced.drafts.remove(room_id)
    }

    /// A replaced room kept in the list while it was open leaves it once another room
    /// is open, and nothing of the user's is on its way there any more (sent, or
    /// discarded).
    pub(super) fn hide_left_replaced(&mut self) {
        let open = self.room().map(|room| room.id.as_str());
        if self
            .replaced
            .kept
            .iter()
            .any(|id| Some(id.as_str()) != open && !self.outgoing_for(id))
        {
            let last = self.replaced.last.clone();
            self.apply_rooms(last);
        }
    }

    /// Something of the user's is on its way again in a room that left the list meanwhile, as a message
    /// there is not deleted after all: the room is listed again.
    pub(super) fn list_again_what_needs_it(&mut self) {
        let mut hidden = self.replaced.hidden.iter();
        if hidden.any(|id| self.outgoing_for(id)) {
            let last = self.replaced.last.clone();
            self.apply_rooms(last);
            self.apply_pending_restored_drafts();
        }
    }

    /// The old room `target` (an id or an address), listed again if it was left out as
    /// replaced; where it is now in `rooms`.
    pub(super) fn reveal_replaced(&mut self, target: &str) -> Option<usize> {
        let id = self
            .replaced
            .last
            .iter()
            .find(|summary| {
                self.replaced.hidden.contains(&summary.id)
                    && (summary.id == target || summary.alias.as_deref() == Some(target))
            })?
            .id
            .clone();
        self.replaced.shown = Some(id.clone());
        let last = self.replaced.last.clone();
        self.apply_rooms(last);
        // What was kept for it since before it was first listed, too.
        self.apply_pending_restored_drafts();
        self.replaced.shown = None;
        self.rooms.iter().position(|room| room.id == id)
    }

    /// The older versions that go along when the user leaves room `room_id`, the newest first. The
    /// worker asks the same of the rooms it has (`matrix::manage::leaving`). (The last list is only
    /// kept while a room is left out of the one shown: else all rooms are in that.)
    pub(crate) fn older_versions(&self, room_id: &str) -> Vec<String> {
        let lineage = |id: &String| {
            let mut last = self.replaced.last.iter();
            let summary = last.find(|summary| summary.id == *id);
            let summary = summary.map(|it| (joined(it.category), &it.lineage));
            let is_it = |room: &&Room| room.id == *id;
            let listed = || self.rooms.iter().find(is_it);
            summary.or_else(|| listed().map(|room| (!room.is_pending(), &room.lineage)))
        };
        crate::replaced::older_versions(&room_id.to_owned(), |id| {
            let (_, lineage) = lineage(id).filter(|(joined, _)| *joined)?;
            Some(Links {
                replaced: lineage.predecessor.clone(),
                goes_on_in: lineage.successor.clone(),
            })
        })
    }

    /// `room_id`, or the room its chain of replaced rooms that we are in ends with: the
    /// one the list shows.
    fn newest_of(&self, room_id: &str) -> String {
        let mut at = room_id.to_owned();
        for _ in 0..CHAIN_MAX {
            if !self.replaced.hidden.contains(&at) {
                break;
            }
            let next = self
                .replaced
                .last
                .iter()
                .find(|summary| summary.id == at)
                .and_then(|summary| summary.lineage.successor.clone());
            match next {
                Some(next) => at = next,
                None => break,
            }
        }
        at
    }

    /// "Go to new room": the room the open room continues in, joined first if it is
    /// not one of ours yet.
    pub(super) fn go_to_new_room(&mut self) {
        let Some(room) = self.room() else {
            self.show_toast("No room is open");
            return;
        };
        let Some(successor) = room.lineage.successor.clone() else {
            self.show_toast("This room does not continue in another one");
            return;
        };
        let old = room.id.clone();
        let target = self.newest_of(&successor);
        if let Some(index) = self.rooms.iter().position(|room| room.id == target) {
            self.show_room(index);
            self.hide_left_replaced();
            return;
        }
        if self.replaced.following.is_some() {
            self.show_toast("Already joining the new room…");
            return;
        }
        let request = self.next_request();
        if !self.manage(ManageCmd::FollowTombstone {
            request,
            room_id: old,
        }) {
            self.show_toast(super::rooms::NO_ACCOUNT);
            return;
        }
        self.replaced.following = Some(request);
        self.show_toast("Joining the new room…");
    }

    /// The answer to "Go to new room": the room joined is opened once listed. Whether
    /// it was this answer.
    pub(super) fn on_followed(&mut self, request: u64, result: &Result<String, String>) -> bool {
        if self.replaced.following != Some(request) {
            return false;
        }
        self.replaced.following = None;
        match result {
            Ok(room_id) => {
                self.manage.record_pending_open(room_id.clone());
                self.open_pending_room();
                self.hide_left_replaced();
            }
            Err(error) => self.show_toast(error.clone()),
        }
        true
    }

    /// An upgrade was asked for (by the room info, see `submit_upgrade`): its answer
    /// opens the new room, whether the room info is still open or not.
    pub(super) fn note_upgrade(&mut self, request: u64) {
        self.replaced.upgrading = Some(request);
    }

    /// The answer to an upgrade: the room info closes and the new room opens once it is
    /// listed (the old one then leaves the list). Whether it was this answer.
    pub(super) fn on_upgraded(&mut self, request: u64, result: &Result<String, String>) -> bool {
        if self.replaced.upgrading != Some(request) {
            return false;
        }
        self.replaced.upgrading = None;
        let asked_here = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.answered(Pending::Upgrade(request)),
            _ => false,
        };
        match result {
            Ok(room_id) => {
                if asked_here {
                    self.close_manage();
                }
                self.manage.record_pending_open(room_id.clone());
                self.open_pending_room();
                // The old room, open until now, leaves the list if the new one came
                // before this answer.
                self.hide_left_replaced();
                self.show_toast("Room upgraded: opening the new room…");
            }
            Err(error) if asked_here => self.setting_view_error(error.clone()),
            Err(error) => self.show_toast(error.clone()),
        }
        true
    }

    /// "Go to old room": the room the open room continues; one we are not in (any
    /// more) is shown as a preview, to join from there or not.
    pub(super) fn go_to_old_room(&mut self) {
        let Some(room) = self.room() else {
            self.show_toast("No room is open");
            return;
        };
        let Some(old) = room.lineage.predecessor.clone() else {
            self.show_toast("This room does not continue an older one");
            return;
        };
        let via = room.lineage.predecessor_via.clone();
        let listed = self.rooms.iter().position(|room| room.id == old);
        if let Some(index) = listed.or_else(|| self.reveal_replaced(&old)) {
            self.show_room(index);
            // Walking back along a chain: the room left (itself an old room listed only
            // while it was open) leaves the list.
            self.hide_left_replaced();
            return;
        }
        self.open_room_preview(&old, via);
    }

    /// The banner over the open room if it was replaced: what it says, and whether it
    /// offers to go to the new room.
    pub(crate) fn replaced_banner(&self) -> Option<(String, bool)> {
        let room = self.room()?;
        if !room.lineage.tombstoned {
            return None;
        }
        let name = room.lineage.successor.as_deref().and_then(|successor| {
            let newest = self.newest_of(successor);
            self.rooms
                .iter()
                .find(|room| room.id == newest)
                .map(|room| room.name.as_str())
        });
        crate::replaced::banner(&room.lineage, name)
    }

    /// The commands sent so far, for tests.
    #[cfg(test)]
    pub(super) fn following_for_test(&self) -> Option<u64> {
        self.replaced.following
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Replaced {
    last,
    hidden,
    kept,
    drafts,
    shown,
    following,
    upgrading,
});

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::action::Action;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::replaced::Lineage;
    use crate::ui::hit::HitId;

    const OLD: &str = "!old:example.org";
    const NEW: &str = "!new:example.org";
    const OTHER: &str = "!other:example.org";

    fn summary(id: &str, name: &str, category: RoomCategory) -> RoomSummary {
        RoomSummary {
            id: id.into(),
            name: name.into(),
            category,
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
            encrypted: true,
            call_participants: 0,
            lineage: Lineage::default(),
        }
    }

    /// The old room, replaced by the new one.
    fn old_room() -> RoomSummary {
        RoomSummary {
            lineage: Lineage {
                tombstoned: true,
                successor: Some(NEW.into()),
                reason: Some("This room has been replaced".into()),
                ..Lineage::default()
            },
            ..summary(OLD, "Old Garden", RoomCategory::Room)
        }
    }

    /// The new room, continuing the old one.
    fn new_room(category: RoomCategory) -> RoomSummary {
        RoomSummary {
            lineage: Lineage {
                predecessor: Some(OLD.into()),
                predecessor_via: vec!["example.org".into()],
                ..Lineage::default()
            },
            ..summary(NEW, "New Garden", category)
        }
    }

    fn connected() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        (app, commands)
    }

    fn listed(app: &App) -> Vec<&str> {
        app.rooms.iter().map(|room| room.id.as_str()).collect()
    }

    fn open(app: &mut App, id: &str) {
        let index = app.rooms.iter().position(|room| room.id == id).unwrap();
        app.show_room(index);
    }

    fn manage_commands(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
    ) -> Vec<ManageCmd> {
        let mut out = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::Manage(command) = command {
                out.push(command);
            }
        }
        out
    }

    #[test]
    fn the_old_room_leaves_the_list_once_the_new_room_is_joined() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary(OTHER, "Other", RoomCategory::Room),
            old_room(),
        ]));
        assert_eq!(listed(&app), [OTHER, OLD]);
        // An invitation to the new room is not enough.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary(OTHER, "Other", RoomCategory::Room),
            old_room(),
            new_room(RoomCategory::Invite),
        ]));
        assert_eq!(listed(&app), [OTHER, OLD, NEW]);
        // Joined: the old room goes, the rest stays as it was.
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary(OTHER, "Other", RoomCategory::Room),
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OTHER, NEW]);
        assert!(app.is_left_out(OLD));
        assert!(!format!("{app:?}").contains("example.org"));
    }

    #[test]
    fn the_open_old_room_stays_listed_until_another_room_is_opened() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
        ]));
        open(&mut app, OLD);
        // Joined elsewhere while the old room is read here: it is not pulled away.
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OLD));
        assert_eq!(listed(&app), [OLD, OTHER, NEW]);
        // "Go to new room" with the new room listed: it opens, and the old one goes.
        app.perform(Action::GoToNewRoom);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(NEW));
        assert_eq!(listed(&app), [OTHER, NEW]);
    }

    /// A change of a message in the old room that is on its way, or was not sent, has nowhere
    /// else to come back to; and it goes with the room.
    #[test]
    fn an_old_room_stays_listed_while_a_change_of_a_message_there_is_not_sent() {
        let (mut app, mut commands) = connected();
        let there = summary(OTHER, "Other", RoomCategory::Room);
        app.on_matrix(MatrixEvent::Rooms(vec![old_room(), there.clone()]));
        open(&mut app, OLD);
        app.rooms[0].messages = vec![crate::model::Message {
            item: Some(crate::model::ItemRef::Event("$ours".into())),
            own: true,
            ..Default::default()
        }];
        app.set_focus(crate::action::Pane::Composer);
        app.edit_message(0);
        app.composer.set_text("better");
        app.perform(Action::Send);
        let send = std::iter::from_fn(|| commands.try_recv().ok()).find_map(|command| {
            let MatrixCmd::Edit { send, .. } = command else {
                return None;
            };
            Some(send)
        });
        let send = send.expect("the change goes to the worker");
        let new = new_room(RoomCategory::Room);
        app.on_matrix(MatrixEvent::Rooms(vec![old_room(), there.clone(), new]));
        open(&mut app, OTHER);
        app.on_tick();
        assert_eq!(listed(&app), [OLD, OTHER, NEW]);
        app.on_matrix(MatrixEvent::EditNotSent {
            send,
            reason: "Could not edit: no answer".into(),
        });
        app.on_tick();
        assert_eq!(listed(&app), [OLD, OTHER, NEW]);
        assert!(app.edits.any());

        app.left_out_for_test(OLD);
        app.on_matrix(MatrixEvent::Rooms(vec![there]));
        assert!(!app.edits.any(), "it goes with the room");
    }

    /// A change that is noted beside the send queue is in the store, and the SDK may still drop it.
    #[test]
    fn an_old_room_stays_listed_until_a_change_there_is_dropped_no_more() {
        for is_dropped in [true, false] {
            let (mut app, mut commands) = connected();
            let there = summary(OTHER, "Other", RoomCategory::Room);
            app.on_matrix(MatrixEvent::Rooms(vec![old_room(), there.clone()]));
            open(&mut app, OLD);
            app.rooms[0].messages = vec![crate::model::Message {
                item: Some(crate::model::ItemRef::Event("$ours".into())),
                own: true,
                ..Default::default()
            }];
            app.set_focus(crate::action::Pane::Composer);
            app.edit_message(0);
            app.composer.set_text("better");
            app.perform(Action::Send);
            let sent = std::iter::from_fn(|| commands.try_recv().ok());
            let mut sent = sent.filter_map(|command| match command {
                MatrixCmd::Edit { send, .. } => Some(send),
                _ => None,
            });
            let send = sent.next().expect("the change goes to the worker");
            app.on_matrix(MatrixEvent::EditNoted(crate::matrix::NotedEdit {
                send,
                room_id: OLD.into(),
                message: "1".into(),
                change: "2".into(),
            }));
            let new = new_room(RoomCategory::Room);
            app.on_matrix(MatrixEvent::Rooms(vec![old_room(), there, new]));
            open(&mut app, OTHER);
            app.on_tick();
            assert_eq!(listed(&app), [OLD, OTHER, NEW]);
            app.on_matrix(match is_dropped {
                true => MatrixEvent::EditNotSent {
                    send,
                    reason: "Could not edit: no answer".into(),
                },
                false => MatrixEvent::EditQueued(send),
            });
            app.on_tick();
            assert_eq!(app.edits.any(), is_dropped);
            match is_dropped {
                true => assert_eq!(listed(&app), [OLD, OTHER, NEW]),
                false => assert_eq!(listed(&app), [OTHER, NEW]),
            }
        }
    }

    /// A text on its way comes back into its room if it is not sent. So the old room stays until
    /// it is with the send queue.
    #[test]
    fn an_old_room_stays_listed_while_a_text_is_on_its_way_there() {
        for is_sent in [true, false] {
            let (mut app, _commands) = connected();
            let there = summary(OTHER, "Other", RoomCategory::Room);
            app.on_matrix(MatrixEvent::Rooms(vec![old_room(), there.clone()]));
            open(&mut app, OLD);
            app.set_focus(crate::action::Pane::Composer);
            app.composer.set_text("on its way");
            app.perform(Action::Send);
            let send = app.drafts.last_send();
            let new = new_room(RoomCategory::Room);
            app.on_matrix(MatrixEvent::Rooms(vec![old_room(), there, new]));
            open(&mut app, OTHER);
            app.on_tick();
            assert_eq!(listed(&app), [OLD, OTHER, NEW]);
            app.on_matrix(match is_sent {
                true => MatrixEvent::TextQueued(send),
                false => MatrixEvent::TextNotSent {
                    send,
                    reason: "Could not send: no answer".into(),
                },
            });
            app.on_tick();
            assert_eq!(listed(&app), [OTHER, NEW]);
            let back = app.left_out_draft(OLD);
            assert_eq!(back, Some(if is_sent { "" } else { "on its way" }));
        }
    }

    /// Leaving a kept old room any other way than to the new room (a key for the next
    /// room, here) takes it out of the list too.
    #[test]
    fn a_kept_old_room_leaves_the_list_when_another_room_is_opened_by_a_key() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
        ]));
        open(&mut app, OLD);
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OLD, OTHER, NEW]);
        app.on_event(InputEvent::Key(crate::input::KeyEvent::new(
            crate::input::KeyCode::Down,
            KeyModifiers::CONTROL,
        )));
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OTHER));
        assert_eq!(listed(&app), [OTHER, NEW]);
        assert!(app.is_left_out(OLD));
    }

    /// The session ends while a replaced room is open, by the server or by "Log out": the
    /// list it was kept in belongs to the account that left. (The login form comes with
    /// the server's word; after "Log out" there is a while without one.)
    #[test]
    fn a_kept_old_room_does_not_bring_the_rooms_back_once_the_session_has_ended() {
        fn need_login(app: &mut App) {
            app.on_matrix(MatrixEvent::NeedLogin {
                reason: Some("the session has ended".into()),
            });
        }
        fn need_reauth(app: &mut App) {
            app.on_matrix(MatrixEvent::NeedReauth {
                target: crate::matrix::ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: "@me:example.org".into(),
                    device_id: "DEV1".into(),
                    kind: crate::matrix::ReauthKind::Password,
                    client_id: None,
                },
                reason: "the session has expired".into(),
            });
        }
        fn log_out(app: &mut App) {
            app.perform(Action::OpenSettings);
            app.set_window_asks(Some(crate::app::question::About::Logout));
            app.change_setting(crate::modal::Setting::Logout, 0);
        }
        type Step = (&'static str, fn(&mut App));
        let ends: [Step; 3] = [
            ("the server ends it", need_login),
            ("it has to be logged in to again", need_reauth),
            ("log out", log_out),
        ];
        let whats_next: [Step; 3] = [
            ("an event", |app| {
                app.on_matrix(MatrixEvent::EarlierStores(0));
            }),
            ("a key", |app| {
                app.on_event(InputEvent::Key(crate::input::KeyEvent::new(
                    crate::input::KeyCode::Down,
                    KeyModifiers::NONE,
                )));
            }),
            ("a tick", |app| {
                app.on_tick();
            }),
        ];
        let rooms = || {
            vec![
                old_room(),
                summary(OTHER, "Pond", RoomCategory::Room),
                new_room(RoomCategory::Room),
            ]
        };
        let mut came_back = Vec::new();
        for (end, session_ends) in ends {
            for (next, comes) in whats_next {
                let what = format!("{end}, then {next}");
                let (mut app, mut commands) = connected();
                app.on_matrix(MatrixEvent::LoggedIn {
                    user_id: "@me:example.org".into(),
                });
                app.on_matrix(MatrixEvent::Rooms(vec![
                    old_room(),
                    summary(OTHER, "Pond", RoomCategory::Room),
                ]));
                open(&mut app, OLD);
                app.on_matrix(MatrixEvent::Rooms(rooms()));
                assert_eq!(listed(&app), [OLD, OTHER, NEW], "{what}");
                assert!(screen(&mut app, 100, 24).contains("Garden"), "{what}");

                session_ends(&mut app);
                // What the end itself sends (the logout) is none of it.
                while commands.try_recv().is_ok() {}
                comes(&mut app);
                let drawn = screen(&mut app, 100, 24);
                let seen = (
                    listed(&app).len(),
                    commands.try_recv().is_ok(),
                    drawn.contains("Garden") || drawn.contains("Pond"),
                );
                if seen != (0, false, false) {
                    came_back.push((what, seen));
                    continue;
                }

                // The next session lists its rooms as any does.
                app.on_matrix(MatrixEvent::LoggedIn {
                    user_id: "@me:example.org".into(),
                });
                assert!(listed(&app).is_empty(), "{what}: {:?}", listed(&app));
                app.on_matrix(MatrixEvent::Rooms(rooms()));
                assert_eq!(listed(&app), [OTHER, NEW], "{what}");
            }
        }
        assert!(
            came_back.is_empty(),
            "(rooms listed, a command sent, a room on the screen): {came_back:#?}"
        );
    }

    /// Closing the chat leaves the kept old room too: no room is open to keep it.
    #[test]
    fn a_kept_old_room_leaves_the_list_when_the_chat_is_closed() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
        ]));
        open(&mut app, OLD);
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OLD, OTHER, NEW]);
        app.perform(Action::CloseChat);
        assert!(app.room().is_none());
        assert_eq!(listed(&app), [OTHER, NEW]);
    }

    /// An upgrade whose new room came in the list before its answer: the answer opens
    /// the new room, and the old one, kept while it was open, goes.
    #[test]
    fn an_upgrade_answered_after_its_new_room_came_leaves_the_old_room_out() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            OLD,
            "Old Garden",
            RoomCategory::Room,
        )]));
        open(&mut app, OLD);
        app.note_upgrade(7);
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OLD, NEW]);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OLD));
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: 7,
            result: Ok(NEW.into()),
        }));
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(NEW));
        assert_eq!(listed(&app), [NEW]);
    }

    /// A chain of three rooms (the first replaced by the second, the second by the
    /// third): only the newest is listed; walking back lists each old room while it is
    /// open, and the one walked away from goes; the way forward goes to the newest.
    #[test]
    fn walking_a_chain_of_replaced_rooms_lists_only_the_room_that_is_open() {
        const FIRST: &str = "!first:example.org";
        const SECOND: &str = "!second:example.org";
        const THIRD: &str = "!third:example.org";
        let chain = || {
            vec![
                RoomSummary {
                    lineage: Lineage {
                        tombstoned: true,
                        successor: Some(SECOND.into()),
                        ..Lineage::default()
                    },
                    ..summary(FIRST, "First", RoomCategory::Room)
                },
                RoomSummary {
                    lineage: Lineage {
                        tombstoned: true,
                        successor: Some(THIRD.into()),
                        predecessor: Some(FIRST.into()),
                        ..Lineage::default()
                    },
                    ..summary(SECOND, "Second", RoomCategory::Room)
                },
                RoomSummary {
                    lineage: Lineage {
                        predecessor: Some(SECOND.into()),
                        ..Lineage::default()
                    },
                    ..summary(THIRD, "Third", RoomCategory::Room)
                },
            ]
        };
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(chain()));
        open(&mut app, THIRD);
        assert_eq!(listed(&app), [THIRD]);
        // Whoever leaves one of them leaves those before it, too.
        assert_eq!(app.older_versions(THIRD), [SECOND, FIRST]);
        assert_eq!(app.older_versions(SECOND), [FIRST]);
        assert!(app.older_versions(FIRST).is_empty());
        app.perform(Action::GoToOldRoom);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(SECOND));
        assert_eq!(listed(&app), [SECOND, THIRD]);
        app.perform(Action::GoToOldRoom);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(FIRST));
        assert_eq!(listed(&app), [FIRST, THIRD]);
        // The lists that come keep it so while it is open.
        app.on_matrix(MatrixEvent::Rooms(chain()));
        assert_eq!(listed(&app), [FIRST, THIRD]);
        // Forward from the first goes past the second, to the room the chain ends in.
        app.perform(Action::GoToNewRoom);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(THIRD));
        assert_eq!(listed(&app), [THIRD]);
    }

    /// Only what both rooms say counts, and only of rooms the user is in, as at the worker. The same
    /// with another room that was replaced: the last list is kept then.
    #[test]
    fn an_older_room_goes_along_only_if_both_name_each_other() {
        let other = || RoomSummary {
            lineage: Lineage {
                tombstoned: true,
                successor: Some(NEW.into()),
                ..Lineage::default()
            },
            ..summary(OTHER, "Other", RoomCategory::Room)
        };
        let goes = |old: RoomSummary, new: RoomSummary| {
            let of_lists = [vec![], vec![other()]].map(|mut rooms| {
                let (mut app, _commands) = connected();
                rooms.extend([old.clone(), new.clone()]);
                app.on_matrix(MatrixEvent::Rooms(rooms));
                app.older_versions(NEW)
            });
            let [older, beside_another] = of_lists;
            assert_eq!(older, beside_another);
            older
        };
        let new = || new_room(RoomCategory::Room);
        assert_eq!(goes(old_room(), new()), [OLD]);
        let none: [&str; 0] = [];
        let invited = RoomSummary {
            category: RoomCategory::Invite,
            ..old_room()
        };
        assert_eq!(goes(invited, new()), none);
        assert_eq!(goes(summary(OLD, "Old", RoomCategory::Room), new()), none);
        let unrelated = summary(NEW, "New", RoomCategory::Room);
        assert_eq!(goes(old_room(), unrelated), none);
    }

    /// Neither of two rooms that replace each other is the old one: both are listed, and still
    /// whoever leaves one leaves the other, too, as at the worker.
    #[test]
    fn two_rooms_that_replace_each_other_are_left_together() {
        let replaces = |id: &str, other: &str, category| RoomSummary {
            lineage: Lineage {
                tombstoned: true,
                successor: Some(other.into()),
                predecessor: Some(other.into()),
                ..Lineage::default()
            },
            ..summary(id, id, category)
        };
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            replaces(OLD, NEW, RoomCategory::Room),
            replaces(NEW, OLD, RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OLD, NEW]);
        assert_eq!(app.older_versions(NEW), [OLD]);
        assert_eq!(app.older_versions(OLD), [NEW]);
        app.on_matrix(MatrixEvent::Rooms(vec![
            replaces(OLD, NEW, RoomCategory::Invite),
            replaces(NEW, OLD, RoomCategory::Room),
        ]));
        let none: [&str; 0] = [];
        assert_eq!(app.older_versions(NEW), none);
    }

    #[test]
    fn go_to_new_room_joins_it_only_when_asked_and_then_opens_it() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![old_room()]));
        open(&mut app, OLD);
        // The list alone joins nothing.
        assert!(manage_commands(&mut commands).is_empty());
        app.perform(Action::GoToNewRoom);
        let sent = manage_commands(&mut commands);
        let request = match sent.as_slice() {
            [ManageCmd::FollowTombstone { request, room_id }] if room_id == OLD => *request,
            other => panic!("{other:?}"),
        };
        // Asked twice while the first is under way: one join.
        app.perform(Action::GoToNewRoom);
        assert!(manage_commands(&mut commands).is_empty());
        // Another request's answer is not this one's.
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: request + 100,
            result: Ok(NEW.into()),
        }));
        assert_eq!(app.following_for_test(), Some(request));
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request,
            result: Ok(NEW.into()),
        }));
        assert_eq!(app.following_for_test(), None);
        // Opened as soon as the list has it; the old room leaves the list then.
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(NEW));
        assert_eq!(listed(&app), [NEW]);
    }

    #[test]
    fn a_failed_join_of_the_new_room_says_why() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![old_room()]));
        open(&mut app, OLD);
        app.perform(Action::GoToNewRoom);
        let request = match manage_commands(&mut commands).as_slice() {
            [ManageCmd::FollowTombstone { request, .. }] => *request,
            other => panic!("{other:?}"),
        };
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request,
            result: Err("Could not join: not allowed".into()),
        }));
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("Could not join: not allowed")
        );
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OLD));
        assert_eq!(app.following_for_test(), None);
    }

    #[test]
    fn go_to_old_room_lists_the_left_out_room_again_and_opens_it() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        open(&mut app, NEW);
        assert_eq!(listed(&app), [NEW]);
        app.perform(Action::GoToOldRoom);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OLD));
        assert_eq!(listed(&app), [OLD, NEW]);
        // It stays while it is read, through the lists that come.
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OLD, NEW]);
        // And back again: the old room goes.
        app.perform(Action::GoToNewRoom);
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(NEW));
        assert_eq!(listed(&app), [NEW]);
    }

    #[test]
    fn go_to_old_room_previews_an_old_room_we_are_not_in() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![new_room(RoomCategory::Room)]));
        open(&mut app, NEW);
        app.perform(Action::GoToOldRoom);
        match manage_commands(&mut commands).as_slice() {
            [ManageCmd::Preview { target, via, .. }] => {
                assert_eq!(target, OLD);
                assert_eq!(via, &["example.org".to_owned()]);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(app.modal, Some(crate::modal::Modal::New(_))));
    }

    #[test]
    fn a_link_to_a_left_out_room_lists_it_again() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        open(&mut app, NEW);
        assert!(app.try_open_matrix_link("https://matrix.to/#/!old:example.org"));
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OLD));
    }

    #[test]
    fn the_drafts_of_a_left_out_room_are_kept() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
        ]));
        open(&mut app, OTHER);
        while commands.try_recv().is_ok() {}
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            summary(OTHER, "Other", RoomCategory::Room),
            new_room(RoomCategory::Room),
        ]));
        assert_eq!(listed(&app), [OTHER, NEW]);
        // Not forgotten as those of a room that is gone are.
        let mut forgotten = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::ForgetDrafts { room_id, .. } = command {
                forgotten.push(room_id);
            }
        }
        assert!(forgotten.is_empty(), "{forgotten:?}");
        // A room that is gone indeed still has them forgotten.
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        let mut forgotten = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::ForgetDrafts { room_id, .. } = command {
                forgotten.push(room_id);
            }
        }
        assert_eq!(forgotten, [OTHER.to_owned()]);
    }

    #[test]
    fn a_left_out_room_that_is_gone_from_the_worker_list_has_its_drafts_forgotten() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Room),
        ]));
        open(&mut app, NEW);
        while commands.try_recv().is_ok() {}
        // The old room was left (elsewhere): not in the list at all now.
        app.on_matrix(MatrixEvent::Rooms(vec![new_room(RoomCategory::Room)]));
        let mut forgotten = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::ForgetDrafts { room_id, .. } = command {
                forgotten.push(room_id);
            }
        }
        assert_eq!(forgotten, [OLD.to_owned()]);
        assert!(!app.is_left_out(OLD));
    }

    #[test]
    fn the_banner_of_a_replaced_room_goes_to_the_new_room_when_clicked() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![old_room()]));
        open(&mut app, OLD);
        assert_eq!(
            app.replaced_banner(),
            Some((" This room continues in a new room".to_owned(), true))
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let rect = app
            .hits
            .rect_of(HitId::Do(Action::GoToNewRoom))
            .expect("the banner's button");
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(
            manage_commands(&mut commands).as_slice(),
            [ManageCmd::FollowTombstone { .. }]
        ));
        // With the new room invited to (in the list), the banner names it.
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Invite),
        ]));
        assert_eq!(
            app.replaced_banner(),
            Some((" This room continues in New Garden".to_owned(), true))
        );
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    /// The demo with its open room replaced by its "design" room.
    fn replaced_demo() -> App {
        let mut app = App::demo();
        let open = app.open_index().expect("a room is open");
        assert_ne!(app.rooms[open].id, "design");
        app.rooms[open].lineage = Lineage {
            tombstoned: true,
            successor: Some("design".into()),
            reason: Some("This room has been replaced".into()),
            ..Lineage::default()
        };
        app
    }

    #[test]
    fn a_replaced_room_80x24() {
        let mut app = replaced_demo();
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("This room continues in design"), "{shown}");
        assert!(shown.contains(" Go to new room "), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn a_replaced_room_phone() {
        let mut app = replaced_demo();
        let shown = screen(&mut app, 41, 24);
        assert!(shown.contains("This room continues"), "{shown}");
        assert!(shown.contains(" Go to new room "), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn a_room_that_was_not_replaced_has_no_banner_and_no_way_back_or_forth() {
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![summary(
            OTHER,
            "Other",
            RoomCategory::Room,
        )]));
        open(&mut app, OTHER);
        assert_eq!(app.replaced_banner(), None);
        let context = app.palette_context();
        assert!(!context.has_successor && !context.has_predecessor);
        app.perform(Action::GoToNewRoom);
        app.perform(Action::GoToOldRoom);
        assert!(manage_commands(&mut commands).is_empty());
        assert_eq!(app.room().map(|room| room.id.as_str()), Some(OTHER));
    }

    #[test]
    fn the_palette_offers_the_way_to_the_new_room_and_back() {
        let (mut app, _commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            old_room(),
            new_room(RoomCategory::Invite),
        ]));
        open(&mut app, OLD);
        let titles = |app: &App| -> Vec<String> {
            crate::palette::Palette::open(app.palette_context())
                .entries
                .into_iter()
                .filter(|entry| {
                    matches!(
                        entry.target,
                        crate::palette::Target::Action(Action::GoToNewRoom | Action::GoToOldRoom)
                    )
                })
                .map(|entry| entry.title)
                .collect()
        };
        assert_eq!(titles(&app), ["Go to new room"]);
        open(&mut app, NEW);
        assert_eq!(titles(&app), ["Go to old room"]);
    }
}
