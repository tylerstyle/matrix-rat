//! The list of rooms the app shows: the rooms as the SDK brings them, and one [`RoomSummary`] of each
//! (name, unread counts, picture, latest message), made anew when something changed. Which rooms
//! belong to which space is asked from here too ([`SpacesSummarizer`]) and worked out in `spaces.rs`.
//!
//! The latest message under a name is in `room_list_previews.rs`, the names are in `names.rs`,
//! invitations in `invited.rs`. What the user does with a room is in `rooms.rs` and `manage.rs`.

use matrix_sdk::notification_settings::RoomNotificationMode;
use matrix_sdk::{Client, RoomState};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use matrix_sdk_ui::room_list_service::filters::new_filter_non_left;

use super::room_list_previews::Previews;
use super::{invited, left, manage, names, notify, safety, spaces};
use crate::matrix::{RoomCategory, RoomSummary, SpaceSummary};
use crate::rt;

/// The page of the room list: more rooms than anybody is in, so there is never a second one.
const ROOM_PAGE: usize = 10_000;

/// How long after a change of the room list (its rooms, their counts, members, who is
/// ignored) its summary is made: once for all the changes in that time. A sync brings
/// several at once, and each summary reads every room: made per change, a phone's page
/// had them back to back. The first list after a start goes at once.
const ROOMS_SETTLE: std::time::Duration = std::time::Duration::from_millis(30);

/// Single-slot coalescing off-loop runner for `spaces::summarize` so SQLite reads for
/// space children/power levels never block `run_session`'s `select!` loop.
#[derive(Default)]
pub(super) struct SpacesSummarizer {
    task: Option<rt::JoinHandle<Vec<SpaceSummary>>>,
    dirty: bool,
}

impl SpacesSummarizer {
    pub(super) fn request(
        &mut self,
        client: &Client,
        filters: &Vector<matrix_sdk_ui::spaces::SpaceFilter>,
        left: &left::LeftRooms,
    ) {
        if self.task.is_some() {
            self.dirty = true;
            return;
        }
        self.spawn(client, filters, left);
    }

    fn spawn(
        &mut self,
        client: &Client,
        filters: &Vector<matrix_sdk_ui::spaces::SpaceFilter>,
        left: &left::LeftRooms,
    ) {
        let client = client.clone();
        let filters = filters.clone();
        let left = left.clone();
        self.dirty = false;
        self.task = Some(rt::spawn(async move {
            match crate::crash::catch_unwind_future(spaces::summarize(&client, &filters, &left))
                .await
            {
                Ok(out) => out,
                Err(_) => {
                    tracing::warn!("spaces::summarize panicked");
                    Vec::new()
                }
            }
        }));
    }

    pub(super) async fn finished(&mut self) -> Option<Vec<SpaceSummary>> {
        let Some(handle) = self.task.as_mut() else {
            return std::future::pending().await;
        };
        let res = handle.await;
        self.task = None;
        res.ok()
    }

    pub(super) fn finish_and_reschedule(
        &mut self,
        client: &Client,
        filters: &Vector<matrix_sdk_ui::spaces::SpaceFilter>,
        left: &left::LeftRooms,
    ) {
        if self.dirty {
            self.spawn(client, filters, left);
        }
    }

    pub(super) fn cancel(&mut self) {
        self.dirty = false;
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for SpacesSummarizer {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// When the room list's summary is next made: once for the changes that come within
/// [`ROOMS_SETTLE`] of each other, the first list after a start at once.
#[derive(Default)]
pub(super) struct RoomsDue {
    /// When it is due, if a change waits for it.
    pub(super) at: Option<crate::time::Instant>,
    /// Whether rooms came since the start: the summary of the first ones goes at once.
    /// A summary made before them (of no rooms yet) does not count.
    listed: bool,
}

impl RoomsDue {
    /// The list changed at `now`: its summary is due [`ROOMS_SETTLE`] later, unless it
    /// is due already. Changes that come meanwhile wait for the same one; none puts it
    /// off.
    pub(super) fn soon(&mut self, now: crate::time::Instant) {
        self.at.get_or_insert(now + ROOMS_SETTLE);
    }

    /// Rooms came at `now`: whether the summary is to be made at once, as the first after
    /// a start is (then [`Self::made`]); else as [`Self::soon`].
    pub(super) fn rooms_came(&mut self, now: crate::time::Instant) -> bool {
        if self.listed {
            self.soon(now);
            return false;
        }
        self.listed = true;
        true
    }

    /// The summary is made now: nothing waits for it.
    pub(super) fn made(&mut self) {
        self.at = None;
    }
}

/// The rooms of `room_list` for the session loop (all but those left, `ROOM_PAGE` of
/// them), polled only when they woke.
///
/// The list's page size is an eyeball observable, which the list polls on each of its
/// own polls; a poll that finds no new size keeps a waker until the size changes. It
/// never does here (no page is added or taken away), so it kept one or two of the
/// loop's wakers for every batch of the list, for the whole session. The controller,
/// which holds the observable, is let go of once the filter is set: that closes the
/// observable, whose subscriber then answers that it ended and keeps nothing, and the
/// list keeps the size it has. Nothing else of the controller is needed: the filter is
/// set once, and the list holds the filter's cell itself.
pub(super) fn room_list_entries(
    room_list: &matrix_sdk_ui::room_list_service::RoomList,
) -> crate::wakers::Woken<
    impl futures::Stream<Item = Vec<matrix_sdk_ui::eyeball_im::VectorDiff<RoomListItem>>> + '_,
> {
    let (entries, controller) = room_list.entries_with_dynamic_adapters(ROOM_PAGE);
    // Nothing is emitted until a filter is set.
    controller.set_filter(Box::new(new_filter_non_left()));
    drop(controller);
    crate::wakers::Woken::new(entries)
}

/// [`summarize_rooms`], made on the heap here: what it waits for comes to a future of
/// some 9 KB, and the session loop waits for it at seven places. Each would hold that
/// much in the loop's future and, in a build without optimisation, again on its stack,
/// under every command the worker handles (see
/// `the_future_of_the_session_loop_stays_small`).
pub(super) fn summarize<'a>(
    rooms: &'a Vector<RoomListItem>,
    previews: &'a Previews,
    names: &'a names::Names,
    ignored: &'a tokio::sync::watch::Receiver<safety::IgnoredSet>,
    left: &'a left::LeftRooms,
    notify_settings: &'a matrix_sdk::notification_settings::NotificationSettings,
    own_members: &'a notify::OwnMembers,
) -> matrix_sdk::BoxFuture<'a, Vec<RoomSummary>> {
    Box::pin(summarize_rooms(
        rooms,
        previews,
        names,
        ignored,
        left,
        notify_settings,
        own_members,
    ))
}

/// Starts what the list of rooms still needs from the store, beyond what [`summarize`] has at hand:
/// the user's own membership in each room, the latest messages and the names. It comes bit by bit,
/// in the background. Whether something new is there already.
pub(super) fn read_for_the_list(
    client: &Client,
    rooms: &Vector<RoomListItem>,
    left: &left::LeftRooms,
    ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
    own_members: &mut notify::OwnMembers,
    previews: &mut Previews,
    names: &mut names::Names,
) -> bool {
    let more_own = own_members.ensure(rooms, left);
    // The SDK works out a room's latest message only for rooms it was asked to; ask once for each
    // (from the event cache), then hydrate preview lines in bounded background batches (top rooms
    // first).
    previews.listen(client, rooms, left);
    let more_previews = previews.hydrate(rooms, left, ignored);
    names.look(names::still_there(rooms, left), true);
    more_own || more_previews
}

async fn summarize_rooms(
    rooms: &Vector<RoomListItem>,
    previews: &Previews,
    names: &names::Names,
    ignored: &tokio::sync::watch::Receiver<safety::IgnoredSet>,
    left: &left::LeftRooms,
    notify_settings: &matrix_sdk::notification_settings::NotificationSettings,
    own_members: &notify::OwnMembers,
) -> Vec<RoomSummary> {
    let mut summaries = Vec::with_capacity(rooms.len());
    let mut invitations = invited::read(rooms.iter().map(|room| &**room)).await;
    for room in rooms {
        // Left in this session and brought back by a late answer: not a room of ours.
        if left.hides(room) {
            continue;
        }
        // Spaces we are in have their own navigation, they are not chats; an
        // invitation to one, or our request to join one, is answered here.
        if room.is_space() && !matches!(room.state(), RoomState::Invited | RoomState::Knocked) {
            continue;
        }
        let invited = room.state() == RoomState::Invited;
        let knocked = room.state() == RoomState::Knocked;
        let mut invitation = invitations.remove(room.room_id()).filter(|_| invited);
        if invited && invitation.is_none() {
            // It came while the others were read.
            invitation = invited::read_one(room).await;
        }
        let from = invitation.as_ref().map(|invitation| &invitation.by);
        if from.is_some_and(|inviter| safety::is_ignored_in(ignored, inviter)) {
            continue;
        }
        let direct = match invited {
            true => invitation.is_some_and(|invitation| invitation.direct),
            // (Known without a look into the store.)
            false => room.is_direct().await.unwrap_or(false),
        };
        let muted = manage::notification_mode(notify_settings, room).await
            == Some(RoomNotificationMode::Mute);
        let category = if invited {
            RoomCategory::Invite
        } else if knocked {
            RoomCategory::Knock
        } else if room.is_favourite() {
            RoomCategory::Favourite
        } else if room.is_low_priority() {
            RoomCategory::LowPriority
        } else if direct {
            RoomCategory::Person
        } else {
            RoomCategory::Room
        };
        let name = names.of(room);
        // No picture for invitations or unaccepted knocks: fetching one would tell
        // a stranger's server that it was seen, before joining.
        let avatar = if invited || knocked {
            None
        } else if let Some(avatar) = room.avatar_url() {
            Some(avatar)
        } else if let Some(known) = names.known(room).filter(|_| direct) {
            // Somebody who has not accepted yet: the summary does not have them.
            known.picture.clone()
        } else if direct {
            // The other person's picture, known from the room's summary: no members
            // have to be loaded for it.
            match room.heroes().await.as_slice() {
                [other] => other.avatar_url.clone(),
                _ => None,
            }
        } else {
            None
        };
        // Server push-rule counts intentionally remain faithful to `/sync` (so ignored
        // senders still count until marked read): subtracting them reliably would require
        // fetching unread history for every room and would otherwise mask real unread
        // messages sitting before an ignored latest message.
        // What the SDK took in before our membership was known, it counts as neither.
        // Read synchronously from `OwnMembers`'s background cache so `summarize()` never
        // awaits event-cache reads on the hot session loop.
        let (late_notifications, late_mentions) = own_members.cached_late_counts(room);
        let notifications = room.num_unread_notifications() + late_notifications;
        let call_participants = if !invited && !knocked && room.has_active_room_call() {
            let unique: std::collections::HashSet<_> =
                room.active_room_call_participants().into_iter().collect();
            unique.len().max(1)
        } else {
            0
        };
        let mentions = room.num_unread_mentions() + late_mentions;
        // What an invitation's state says of other rooms is not looked at before joining.
        let lineage = if invited || knocked {
            crate::replaced::Lineage::default()
        } else {
            lineage_of(room)
        };
        summaries.push(RoomSummary {
            id: room.room_id().to_string(),
            name: crate::text::sanitize_line(&name),
            category,
            notifications,
            preview: previews.cached(room),
            server_notifications: room.unread_notification_counts().notification_count,
            mention: mentions > 0,
            mentions,
            unread: notifications > 0 || room.num_unread_messages() > 0,
            marked_unread: room.is_marked_unread(),
            avatar: avatar.as_deref().and_then(safety::safe_mxc),
            alias: room
                .canonical_alias()
                .map(|alias| crate::text::sanitize_line(alias.as_str())),
            direct,
            muted,
            encrypted: !matches!(
                room.encryption_state(),
                matrix_sdk::EncryptionState::NotEncrypted
            ),
            call_participants,
            lineage,
        });
    }
    summaries
}

/// The room it continues in and the room it continues, from what the store has of
/// its state (the room list asks for the tombstone and the creation with every room).
fn lineage_of(room: &matrix_sdk::Room) -> crate::replaced::Lineage {
    let tombstone = room.tombstone_content();
    let create = room.create_content();
    let replacement = tombstone
        .as_ref()
        .and_then(|content| content.replacement_room.as_ref())
        .map(|id| id.as_str());
    let predecessor = create
        .as_ref()
        .and_then(|content| content.predecessor.as_ref())
        .map(|previous| previous.room_id.as_str());
    crate::replaced::Lineage::read(
        room.room_id().as_str(),
        tombstone
            .as_ref()
            .map(|content| crate::replaced::TombstoneText {
                replacement,
                body: content.body.as_deref(),
            }),
        predecessor,
        create.as_ref().map(|content| content.creator.as_str()),
    )
}

#[cfg(test)]
mod tests;
