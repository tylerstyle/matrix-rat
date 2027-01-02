//! Snapshot-coalescing queue of [`MatrixEvent`]s shared by the terminal shell (while an
//! external editor or event-loop drain holds events) and the browser shell (when draining
//! bursts without starving animation frames). How many of them the app then gets in one go is
//! in [`super::event_batch`].

use std::collections::VecDeque;

use crate::matrix::{MatrixEvent, MatrixEventRx};

/// Queued [`MatrixEvent`]s waiting to be handed to the app in arrival order, with
/// snapshot events deduplicated per session.
///
/// Some events are snapshots that a later one of the same kind replaces whole: the open
/// timeline's messages, the room list, the spaces, who is typing, the count of new
/// messages behind a detached view. Each is kept once: a newer one takes the place of the
/// one held before (as if the worker had been quicker), so what came between is handled
/// after the newest state, never before an older one. A timeline of 5000 messages is
/// about 6 MB, and the open room changes with every message, reaction and receipt.
#[derive(Default)]
pub struct HeldEvents {
    events: VecDeque<MatrixEvent>,
    /// The events before this index came before a session began or ended: a snapshot
    /// after it is of another session, and never takes the place of one of them.
    session_start: usize,
}

/// What a snapshot is of: of two events that are of the same, the later says all the
/// earlier said. Two timelines are of the same when they are of the same room and
/// generation: each opening (a room, a thread, a detached slice) has a generation of its
/// own and one forwarder, which sends nothing but whole timelines.
#[derive(PartialEq, Eq)]
enum Snapshot<'a> {
    Timeline(&'a str, u64),
    Rooms,
    Spaces,
    Typing(u64),
    DetachedNew(u64),
    PinnedEvents(&'a str),
    OwnProfile,
}

fn snapshot_of(event: &MatrixEvent) -> Option<Snapshot<'_>> {
    match event {
        // A reset is of its timeline too: a timeline after it is held after it (see
        // `resets_a_timeline`).
        MatrixEvent::Timeline {
            room_id,
            generation,
            ..
        }
        | MatrixEvent::TimelineReset {
            room_id,
            generation,
        } => Some(Snapshot::Timeline(room_id, *generation)),
        MatrixEvent::Rooms(_) => Some(Snapshot::Rooms),
        MatrixEvent::Spaces(_) => Some(Snapshot::Spaces),
        MatrixEvent::Typing { generation, .. } => Some(Snapshot::Typing(*generation)),
        MatrixEvent::DetachedNew { generation, .. } => Some(Snapshot::DetachedNew(*generation)),
        MatrixEvent::PinnedEvents { room_id, .. } => Some(Snapshot::PinnedEvents(room_id)),
        MatrixEvent::OwnProfile(_) => Some(Snapshot::OwnProfile),
        MatrixEvent::NeedLogin { .. }
        | MatrixEvent::Blocked { .. }
        | MatrixEvent::LoginFailed(_)
        | MatrixEvent::LoginTooLateToStop
        | MatrixEvent::SessionSaved(_)
        | MatrixEvent::EarlierStores(_)
        | MatrixEvent::Queued { .. }
        | MatrixEvent::BrowserLoginUrl(_)
        | MatrixEvent::LoginQr { .. }
        | MatrixEvent::BrowserLoginBack { .. }
        | MatrixEvent::NewLogin
        | MatrixEvent::LoggedIn { .. }
        | MatrixEvent::LoggedOut
        | MatrixEvent::WorkerCrashed
        | MatrixEvent::WorkerCrashing
        | MatrixEvent::WorkerNeedsRestart
        | MatrixEvent::SessionRestarting
        | MatrixEvent::Sync(_)
        | MatrixEvent::SyncTrouble(_)
        | MatrixEvent::CaughtUp
        | MatrixEvent::Recovery(_)
        | MatrixEvent::RecoverResult(_)
        | MatrixEvent::Paginated { .. }
        | MatrixEvent::PaginateFailed { .. }
        | MatrixEvent::PaginatedForwards { .. }
        | MatrixEvent::JumpFailed { .. }
        | MatrixEvent::ActionFailed(_)
        | MatrixEvent::Error(_)
        | MatrixEvent::Image { .. }
        | MatrixEvent::ImageBytes { .. }
        | MatrixEvent::BrowserAnim { .. }
        | MatrixEvent::Security(_)
        | MatrixEvent::Verification(_)
        | MatrixEvent::CrossSigningSetUp(_)
        | MatrixEvent::Notice(_)
        | MatrixEvent::LateNotice(_)
        | MatrixEvent::SuppressedNotice { .. }
        | MatrixEvent::NoticeClicked { .. }
        | MatrixEvent::FileSaved { .. }
        | MatrixEvent::AudioFetched { .. }
        | MatrixEvent::VideoFetched { .. }
        | MatrixEvent::SpeechFetched { .. }
        | MatrixEvent::LinkPreview { .. }
        | MatrixEvent::Avatar { .. }
        | MatrixEvent::AvatarBytes { .. }
        | MatrixEvent::EmotePicture { .. }
        | MatrixEvent::Animation { .. }
        | MatrixEvent::EmoteBytes { .. }
        | MatrixEvent::UploadLimit(_)
        | MatrixEvent::FilesNotSent { .. }
        | MatrixEvent::FileOfSend { .. }
        | MatrixEvent::FileTakenOut { .. }
        | MatrixEvent::FilesSent(_)
        | MatrixEvent::FilesPartlySent { .. }
        | MatrixEvent::TextQueued(_)
        | MatrixEvent::TextNotSent { .. }
        | MatrixEvent::TextUnsure(_)
        | MatrixEvent::EditQueued(_)
        | MatrixEvent::EditNoted(_)
        | MatrixEvent::EditNotSent { .. }
        | MatrixEvent::EditUnsure(_)
        | MatrixEvent::NotDeleted(_)
        | MatrixEvent::MessageWent { .. }
        | MatrixEvent::MessagesFound(_)
        | MatrixEvent::FilesUnsure { .. }
        | MatrixEvent::NotSent(_)
        | MatrixEvent::AloneUnsure(_)
        | MatrixEvent::SendsWait { .. }
        | MatrixEvent::QueueWaits { .. }
        | MatrixEvent::BigUpload(_)
        | MatrixEvent::BigUploadsInterrupted { .. }
        | MatrixEvent::Waited(_)
        | MatrixEvent::NothingWaited
        | MatrixEvent::DraftsCameBack { .. }
        | MatrixEvent::DraftsKept { .. }
        | MatrixEvent::RoomMembers { .. }
        | MatrixEvent::Manage(_)
        | MatrixEvent::NeedReauth { .. }
        | MatrixEvent::SearchHistory(_)
        | MatrixEvent::SearchResults { .. }
        | MatrixEvent::Draft { .. }
        | MatrixEvent::DraftNotSaved { .. }
        | MatrixEvent::DraftSaved { .. }
        | MatrixEvent::IgnoredUsers(_)
        | MatrixEvent::IgnoreResult { .. }
        | MatrixEvent::ReportResult(_)
        | MatrixEvent::UserSearchResults { .. }
        | MatrixEvent::RoomPower { .. }
        | MatrixEvent::RoomBridges { .. }
        | MatrixEvent::PinnedList { .. }
        | MatrixEvent::ForwardResult { .. }
        | MatrixEvent::TryEnded { .. }
        | MatrixEvent::Devices(_)
        | MatrixEvent::Keywords(_)
        | MatrixEvent::Push(_)
        | MatrixEvent::Identity(_)
        | MatrixEvent::Saved(_)
        | MatrixEvent::DecryptionRetried { .. }
        | MatrixEvent::OwnProfileResult { .. }
        | MatrixEvent::Source { .. }
        | MatrixEvent::EditHistory { .. }
        | MatrixEvent::UserProfile { .. }
        | MatrixEvent::DirectoryResults(_)
        | MatrixEvent::DirectoryError { .. }
        | MatrixEvent::EmotePacks { .. }
        | MatrixEvent::ImagePackGlobalResult { .. }
        | MatrixEvent::Threads(_)
        | MatrixEvent::ThreadsFailed { .. }
        | MatrixEvent::DoctorStoreSizes { .. }
        | MatrixEvent::DoctorMediaMetrics { .. }
        | MatrixEvent::CallRinging(_)
        | MatrixEvent::CallStoppedRinging { .. }
        | MatrixEvent::CallDeclineResult { .. }
        | MatrixEvent::CallLink { .. }
        | MatrixEvent::DateEvent { .. }
        | MatrixEvent::Collect(_) => None,
        #[cfg(not(target_family = "wasm"))]
        MatrixEvent::Agent(_) => None,
    }
}

/// The worker says so when the SDK cleared the room (a sync that missed messages, an
/// ignore-list change): the app forgets that the start was reached, where a timeline
/// only adds to what it knows. So it takes no earlier timeline's place (it would come
/// before what came between) and gives its own up to no later one (the reset would be
/// lost, and the room stuck short of its start, never asking for older messages): a
/// timeline after it is held after it.
fn resets_a_timeline(event: &MatrixEvent) -> bool {
    matches!(event, MatrixEvent::TimelineReset { .. })
}

impl HeldEvents {
    /// Whether `event` begins or ends a Matrix session (used both as a snapshot coalescing
    /// barrier inside [`HeldEvents`] and to isolate session boundaries into single-event
    /// batches in the browser shell).
    pub fn is_session_boundary(event: &MatrixEvent) -> bool {
        matches!(
            event,
            MatrixEvent::NeedLogin { .. }
                | MatrixEvent::Blocked { .. }
                | MatrixEvent::NeedReauth { .. }
                | MatrixEvent::LoggedIn { .. }
                | MatrixEvent::LoggedOut
                | MatrixEvent::WorkerCrashed
                | MatrixEvent::WorkerNeedsRestart
                | MatrixEvent::SessionRestarting
        )
    }

    /// Queues `event`, coalescing snapshots per session segment.
    pub fn push(&mut self, event: MatrixEvent) {
        drop(self.push_returning_replaced(event));
    }

    /// Queues what is ready in the channel, `most` events of it at most.
    pub fn take_from(&mut self, events: &mut MatrixEventRx, most: usize) {
        for _ in 0..most {
            let Ok(event) = events.try_recv() else {
                return;
            };
            self.push(event);
        }
    }

    /// Queues `event`, returning any replaced or moot earlier snapshot events so callers
    /// holding a mutex (such as [`crate::matrix::MatrixEventTx`]) can free large payloads
    /// after releasing the lock.
    pub fn push_returning_replaced(&mut self, event: MatrixEvent) -> Vec<MatrixEvent> {
        if Self::is_session_boundary(&event) {
            self.events.push_back(event);
            self.session_start = self.events.len();
            return Vec::new();
        }
        if let MatrixEvent::TimelineReset {
            room_id,
            generation,
        } = &event
        {
            // A reset makes any earlier `Timeline` or `TimelineReset` of the same key
            // within this session segment moot; drop them while still appending the new
            // reset at the back so it stays ordered after intervening events (such as
            // `Paginated`). At most one reset and one timeline per key stay queued.
            let target = Snapshot::Timeline(room_id.as_str(), *generation);
            let mut dropped = Vec::new();
            let mut i = self.session_start;
            while i < self.events.len() {
                if self.events.get(i).and_then(snapshot_of).as_ref() == Some(&target) {
                    if let Some(old) = self.events.remove(i) {
                        dropped.push(old);
                    }
                } else {
                    i += 1;
                }
            }
            self.events.push_back(event);
            return dropped;
        }
        // The last held one of the same: after a reset, a timeline replaces only one
        // after the reset (never the reset itself).
        let earlier = snapshot_of(&event)
            .and_then(|what| {
                self.events
                    .range(self.session_start..)
                    .rposition(|held| snapshot_of(held).as_ref() == Some(&what))
            })
            .filter(|&at| {
                self.events
                    .get(self.session_start + at)
                    .is_some_and(|held| !resets_a_timeline(held))
            });
        match earlier {
            Some(at) => {
                if let Some(slot) = self.events.get_mut(self.session_start + at) {
                    vec![std::mem::replace(slot, event)]
                } else {
                    self.events.push_back(event);
                    Vec::new()
                }
            }
            None => {
                self.events.push_back(event);
                Vec::new()
            }
        }
    }

    /// Whether no events are currently queued.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Number of coalesced events currently queued.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// The next event that would be returned by [`Self::pop`], without removing it.
    pub fn peek(&self) -> Option<&MatrixEvent> {
        self.events.front()
    }

    /// The event that came first.
    pub fn pop(&mut self) -> Option<MatrixEvent> {
        let event = self.events.pop_front()?;
        self.session_start = self.session_start.saturating_sub(1);
        Some(event)
    }

    /// `event`, which [`Self::pop`] gave last, goes back to where it was.
    pub fn put_back(&mut self, event: MatrixEvent) {
        if self.session_start > 0 || Self::is_session_boundary(&event) {
            self.session_start += 1;
        }
        self.events.push_front(event);
    }

    /// Drops every queued event (used when the receiving end closes).
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        drop(self.clear_returning());
    }

    /// Empties the queue and returns all drained events so callers holding a lock can
    /// free large payloads after releasing the lock.
    pub fn clear_returning(&mut self) -> Vec<MatrixEvent> {
        self.session_start = 0;
        self.events.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A login goes back in front of all that came after it, and a snapshot of the session it
    /// begins takes the place of none before it.
    #[test]
    fn an_event_that_is_put_back_comes_first_again() {
        let login = || MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        };
        let mut held = HeldEvents::default();
        held.push(login());
        held.push(MatrixEvent::Rooms(Vec::new()));
        let first = held.pop().unwrap();
        held.put_back(first);
        held.push(MatrixEvent::Rooms(Vec::new()));
        assert_eq!(held.len(), 2);
        assert!(matches!(held.pop(), Some(MatrixEvent::LoggedIn { .. })));
        assert!(matches!(held.pop(), Some(MatrixEvent::Rooms(_))));

        held.push(MatrixEvent::Rooms(Vec::new()));
        held.push(login());
        let first = held.pop().unwrap();
        held.put_back(first);
        held.push(MatrixEvent::Rooms(Vec::new()));
        assert_eq!(held.len(), 3);
    }

    #[test]
    fn logged_out_acts_as_session_boundary_for_snapshots() {
        let mut held = HeldEvents::default();
        held.push(MatrixEvent::Rooms(Vec::new()));
        held.push(MatrixEvent::LoggedOut);
        held.push(MatrixEvent::Rooms(Vec::new()));
        assert_eq!(held.len(), 3);
        assert!(matches!(held.pop(), Some(MatrixEvent::Rooms(_))));
        assert!(matches!(held.pop(), Some(MatrixEvent::LoggedOut)));
        assert!(matches!(held.pop(), Some(MatrixEvent::Rooms(_))));
        assert!(held.is_empty());
    }
}
