//! A session from its start to its end: [`Worker::run_session`], which is one long function, as all
//! that it starts lives for as long as it does. It goes in this order:
//!
//! 1. What belongs to the session is made: the sync, the keeper of the send queues, the room list,
//!    a part for each subject (`manager`, `devices`, `verifier` and so on), and handlers for some
//!    events of the rooms. What must not miss the first answer of the server is made before the
//!    sync starts; the comments say why. The app hears that it is logged in once the sync and the
//!    room list could be made.
//! 2. The loop. It waits in one `select!` for whatever comes first: news from the server, something
//!    that was started here and is done, a time that has come, or a command of the app.
//! 3. A command, once one came: its arm hands it to the part that it is for. [`Home`] says which
//!    commands have their arm here.
//! 4. The end, with its reason ([`SessionEnd`]): every part is stopped, and the sync. The order
//!    depends on the reason, and the comments say why. What comes after that is in
//!    `session_end.rs`.
//!
//! Two states of the browser's page run through all of it: `sync_paused`, while the page is asleep,
//! and the write fence ([`Worker::is_fenced`], `fence.rs`), while it may not write. Commands wait
//! then, up to a number.
//!
//! What the function holds is on the stack below every command it handles. So its size is watched
//! (`the_future_of_the_session_loop_stays_small`), and what is large is on the heap.

use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::{StreamExt, pin_mut};
use matrix_sdk::{Client, SessionChange};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use matrix_sdk_ui::sync_service::{State, SyncService};

#[cfg(not(target_family = "wasm"))]
use super::agent;
#[cfg(target_family = "wasm")]
use super::auth;
use super::between_sessions::{PAUSED_FULL, refuse_draft, refuse_send};
use super::fence::Unfenced;
use super::home::Home;
use super::keep_tokens::{
    TOKENS_RETRY, TokenSave, TokenWrites, keep_tokens_saved_with_initial, save_unless_fenced,
};
use super::room_list::{
    Came, RoomsDue, SpacesSummarizer, read_for_the_list, room_list_entries, summarize,
};
use super::room_list_previews::Previews;
use super::sdk_error::SdkResult;
use super::session_end::SessionEnd;
use super::stores::measure_stores;
use super::sync_start_stop::{
    SYNC_FOCUS_STALE, SYNC_NUDGE_STALE, SYNC_REPAIR_TIMEOUT, SYNC_START_TIMEOUT, SYNC_STOP_TIMEOUT,
    SyncOpRunner, SyncStarted, SyncStopGuard, restart_stalled, restarts_stalled, run_nudge_restart,
    should_restart_running_sync, start_sync, stop_for_pause, stop_sync, wait_sync_not_running,
};
use super::sync_state::{
    caught_up_in, event_cache_failed, list_states, sync_heard, sync_states, sync_status, sync_why,
    token_rejected,
};
use super::terminal_or_browser::{
    is_browser_panic_abandoned_any, is_browser_write_fenced_any, wait_panic_abandon,
};
use super::{
    BigUploadCmd, MatrixCmd, MatrixEvent, Queued, RecoveryKey, SyncStatus, SyncTrouble, Worker,
    big_upload, bridge, calls, collect, devices, direct, directory, emotes, first_room, identity,
    keywords, late_devices, late_members, latest, left, manage, names, notify, outbox, own_keys,
    own_lists, paging, people, push, recovery, refused_token, rooms, safety, search,
    search_history, session, still_joined, sync_retry, unwedge, upload, verify, waited,
};
use crate::rt;

impl Worker {
    pub(super) async fn run_session(
        &mut self,
        active: &session::ActiveSession,
        post_notice: Option<String>,
        left: &left::LeftRooms,
        token_writes: &TokenWrites,
    ) -> Result<SessionEnd> {
        let client = &active.client;
        let user_id = client
            .user_id()
            .ok_or_else(|| anyhow!("logged in without a user id"))?
            .to_string();

        // Refreshed tokens replace the old ones on the server at once, so they must
        // reach the disk at once too: a session file with a used-up refresh token logs
        // the user out at the next start. Listening begins before the first request
        // (the very first sync usually refreshes), in a task of its own so that no slow
        // step of the main loop can delay a save.
        let mut session_changes = client.subscribe_to_session_changes();
        let mut session_open = true;
        // Supervised in a set that aborts on drop: it holds the client, and a session
        // that fails to start (an early return below) must not leave it running. If it
        // panics, `run_session`'s loop observes it and respawns with bounded backoff,
        // saving once immediately on recovery so no rotated token is lost. A save
        // that fails is tried again every `TOKENS_RETRY`, and how it went is told (`SessionSaved`).
        // The write fence, once down, asks it for the save that was put off
        // (`MatrixHandle::disarm_write_fence`): tokens refreshed while the page was frozen
        // were not written.
        let mut token_saver = {
            let client = client.clone();
            let saving = TokenSave::of(active, &self.paths, token_writes);
            let fenced = std::sync::Arc::clone(&self.fenced);
            let events = self.events.clone();
            let again = Unfenced::of(&self.fence_is_up);
            crate::reply_guard::SupervisedTask::new("session::token_saver", move |set, save_now| {
                let changes = client.subscribe_to_session_changes();
                let saving = saving.clone();
                let events = events.clone();
                let fenced = std::sync::Arc::clone(&fenced);
                set.spawn(keep_tokens_saved_with_initial(
                    changes,
                    save_now,
                    again.clone(),
                    move || {
                        let saving = saving.clone();
                        let fenced = std::sync::Arc::clone(&fenced);
                        save_unless_fenced(
                            move || {
                                fenced.load(std::sync::atomic::Ordering::SeqCst)
                                    || is_browser_write_fenced_any()
                            },
                            saving.save(),
                        )
                    },
                    move |saved| {
                        let _ = events.send(MatrixEvent::SessionSaved(saved));
                    },
                    TOKENS_RETRY,
                ));
            })
        };

        // Without the SDK's offline mode: that starts the sync again the moment the server
        // answers `/versions`, as often as it fails (`sync_retry`; on the iPhone it failed in
        // the event cache each time, see `event_cache_failed`). The sync ends with an
        // error instead, and the loop below starts it again when `sync_retry` says.
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; SyncService holds JS handles that are not Send, while natively the Arc is shared with the cancellable sync-op task"
            )
        )]
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .with_room_list_timeline_limit(20)
                .build()
                .await
                .sdk_context("could not set up sync")?,
        );
        // Works out which rooms may send, and turns their send queues on and off. Nobody else
        // does. Everything that has to do with sending is told to it: see `outbox`. From here on
        // nothing goes out, not even what waited from before, until it begins below.
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let (patience, pauses) = (self.options.list_patience, self.options.send_retry_pauses);
        let manner = outbox::Manner::new(patience, pauses);
        #[cfg(all(test, not(target_family = "wasm")))]
        let manner = manner.that_takes(self.options.owner_takes);
        let fence_is_up = self.fence_is_up.subscribe();
        let keeper = outbox::Keeper::new(client.clone(), fence_is_up, self.events.clone(), manner);
        let mut keeper = Box::new(Box::pin(keeper).await);
        // When the sync was last started: a stop waits a moment after it (`stop_sync`).
        let sync_started = SyncStarted::telling(keeper.outbox());
        let mut sync_seen = outbox::SyncSeen::new(keeper.outbox(), sync_started.clone());
        // Ensures `sync.stop()` still runs if `run_session` exits early (`?`) or unwinds
        // on panic, so `SyncService`'s background tasks drop their strong `Client` clones
        // instead of becoming zombies over the SingleProcess SQLite stores.
        let mut sync_guard = SyncStopGuard::new(sync.clone(), sync_started.clone());
        let mut sync_ops = SyncOpRunner::default();
        // When the sync is started again after it failed, what the bar says meanwhile, and
        // whether it says that no answer comes, while it runs.
        let mut retry = sync_retry::Retry::new(self.options.sync_patience);
        // Its last failure, as the app was told.
        let mut trouble: Option<SyncTrouble> = None;
        // The rooms the store has as joined before the sync brings any, to be checked
        // against the server's list once the first sync is in (a room left in an earlier
        // session can look joined, see `left`).
        let mut start_check = left::StartCheck::new(client);
        // Before the start: a subscriber only reports what changes after it was made, and
        // the service can end at once (a token the server no longer takes, see
        // `token_rejected`). Made here, the loop below sees whatever state it reached.
        let mut sync_state = sync_states(&sync);
        // Before the start as well, so that the member events of the first responses are
        // not missed; they wait in the channel until `people::follow_members` reads them.
        let room_updates = client.subscribe_to_all_room_updates();
        let bridge_updates = client.subscribe_to_all_room_updates();
        // Before the start too: a late answer of the first ones can make a room the account
        // is in look invited (`still_joined`).
        let still_joined_updates = client.subscribe_to_all_room_updates();
        // And who came to a room or went from it is in the first ones above all.
        let late_member_updates = client.subscribe_to_all_room_updates();
        let late_members = late_members::LateMembers::new(
            std::sync::Arc::clone(&self.fenced),
            sync.room_list_service(),
        )
        .telling(keeper.outbox(), client);
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        Box::pin(late_members.begin(client)).await;
        let late_devices =
            late_devices::LateDevices::new(active.crypto.clone(), self.fence_is_up.subscribe());
        // What does not go through the send queue asks here before it goes out.
        let door = direct::Door::new(
            keeper.outbox(),
            late_members.clone(),
            late_devices.clone(),
            left.clone(),
        );
        let people_to_ask = outbox::People {
            client: client.clone(),
            devices: late_devices,
            door: door.clone(),
        };
        // Before `sync.start()` so to-device decryption failures in the very first sync
        // response are observed and can repair a wedged 1-to-1 Olm session.
        let unwedge = unwedge::Unwedge::start(client.clone(), door.clone()).await;
        // An answer of the server taken in. One listener for the whole session, made anew
        // only once it has heard one: a new one each time round the loop would miss an answer
        // that comes while another branch is at work (and the first answer after a start comes
        // with the room list's changes it brought), which `sync_retry` waits for. It listens
        // from its first poll on, so from before the start: the first answer can be in before
        // the loop is reached, and the next may take as long as a long poll.
        let mut beat = std::pin::pin!(client.wait_for_sync());
        let _ = crate::wakers::now(beat.as_mut()).await;

        let room_list = match sync.room_list_service().all_rooms().await {
            Ok(list) => list,
            Err(err) => {
                // (The sync was not started yet: there is nothing to stop.)
                unwedge.stop();
                sync_guard.disarm();
                token_saver.shutdown().await;
                return Err(err).sdk_context("could not open the room list");
            }
        };
        let mut entries = room_list_entries(&room_list);

        let fenced = || waited::fenced(&self.fenced);
        // Before anything else comes into the drafts: only what stands at the top of one is seen.
        Box::pin(waited::taken_out(client, &fenced)).await;

        // What still waited when an earlier session ended comes back as drafts, before the app
        // or the first answer has anything to do with the store.
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let mut waited = None;
        if self.options.take_waited {
            let taken = Box::pin(waited::take(client, &self.paths, &user_id, &fenced)).await;
            if taken
                .came_back
                .as_ref()
                .is_none_or(|places| !places.is_empty())
            {
                self.emit(MatrixEvent::DraftsCameBack {
                    places: taken.came_back,
                    note: taken.note,
                });
            }
            waited = taken.untold;
        }

        // Before the app opens a room, and before the owner of the send queues begins.
        Box::pin(refused_token::take_marks_off(client, &fenced)).await;

        // Emit `LoggedIn` only after `SyncService::build()` and `all_rooms()` both
        // succeeded so an early setup failure never falsely tells `App` it logged in.
        emit_session_started(&self.events, user_id.clone(), post_notice);

        // Who announces what is in place before the start: the first answers can bring news,
        // and what nobody hears of is not told again. After `LoggedIn`, though: the app shows
        // no notice while it is logged out.
        let ignore_tracker = safety::IgnoreTracker::start(
            client.clone(),
            self.events.clone(),
            self.options.ignore_grace,
        )
        .await;
        let mut ignored = ignore_tracker.subscribe();
        let notices =
            notify::watch(client, self.events.clone(), ignored.clone(), left.clone()).await;
        let read_here = notify::ReadHere::default();
        // (On the heap: see `the_future_of_the_session_loop_stays_small`.)
        let mut own_members = Box::new(notify::OwnMembers::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            read_here.clone(),
            notices.line(),
            door.clone(),
        ));

        // Before the start: with the first sync of a new login they go up.
        let keys_went_up = own_keys::went_up_before(client, &active.crypto).await;
        // Not before what waited is taken back above: it would go out and come back as a draft, too.
        let list = sync.room_list_service();
        let lists = move || outbox::is_up_to_date(&list);
        keeper.begin(client.clone(), people_to_ask, lists);
        start_sync(&sync, &sync_started).await;
        #[cfg(test)]
        rt::sleep(self.options.start_takes).await;
        let mut last_sync_response = crate::time::Instant::now();
        let mut sync_paused = false;

        // What a logout would delete besides this session, for its confirmation.
        let earlier = session::own_earlier_stores(&self.paths, &user_id).await;
        self.emit(MatrixEvent::EarlierStores(earlier));
        let mut searcher = search::Searcher::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
        );
        let mut user_searcher =
            safety::UserSearcher::new(client.clone(), self.events.clone(), ignored.clone());
        let mut dir_searcher =
            directory::DirectorySearcher::new(client.clone(), self.events.clone(), left.clone());
        // Three months of history for search; it starts once the room list is in.
        let mut history = search_history::SearchHistory::new(
            client.clone(),
            self.events.clone(),
            self.options.search_history,
            Some(self.paths.search_dir()),
        );

        // The service may already be running. `get` leaves the state unseen, so the loop
        // still checks it. One that failed at once is the loop's to tell (as offline, if it
        // goes on failing); the bar says connecting until then.
        // (Any subscriber's `get` reads the one state.)
        let state = sync.state().get();
        if !matches!(state, State::Error(_)) {
            self.emit(MatrixEvent::Sync(sync_status(&state, retry.has_answered())));
        }
        // The room list leaves its first state when the first answer of the server
        // has been worked in.
        let mut list_state = list_states(&sync);
        let mut caught_up = false;
        let caught_up_at_start = caught_up_in(&sync.room_list_service().state().get());
        if caught_up_at_start {
            caught_up = true;
            start_check.caught_up(client, left);
            history.caught_up();
            self.emit(MatrixEvent::CaughtUp);
        }
        // As the status line has it: not a stale "needs the key" of the SDK's
        // (`verify::recovery_to_ask`).
        let mut recovery_states = verify::recovery_states(&client.encryption());
        self.emit(MatrixEvent::Recovery(verify::recovery_to_ask(client).await));

        let mut rooms: Vector<RoomListItem> = Vector::new();
        let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
        let own_room_names = people::OwnRoomNames::default();
        let bridges = bridge::BridgeStates::default();
        let (bridge_fetcher, mut bridge_tasks) = bridges.start_supervised_tasks(
            client.clone(),
            left.clone(),
            self.events.clone(),
            own_refresh.clone(),
            bridge_updates,
        );
        // Big uploads a closed or killed page cut off: told once, before an upload of
        // this session's own begins, and before the first rooms (from the loop below): with
        // them the app takes it that all of it was told (`App::tell_interrupted_uploads`).
        let (uploads, more) = big_upload::take_interrupted(client, &self.fenced).await;
        if !uploads.is_empty() || more > 0 {
            self.emit(MatrixEvent::BigUploadsInterrupted { uploads, more });
        }
        let direct_chats =
            own_lists::DirectChats::default().with_late_members(late_members.clone());
        let timelines = rooms::Timelines::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            own_refresh.subscribe(),
            own_room_names.clone(),
            left.clone(),
        )
        .with_direct_chats(direct_chats.clone())
        .with_write_fence(std::sync::Arc::clone(&self.fenced))
        .with_bridges(bridges.clone(), bridge_fetcher.clone())
        .with_late_members(late_members.clone())
        .with_door(door.clone())
        .with_read_here(read_here)
        .with_outbox(keeper.outbox());
        // On the heap: whatever this loop holds itself is on the stack below every command it
        // handles.
        let mut timelines = Box::new(timelines);
        let mut people_mgr = people::People::start(
            client.clone(),
            self.events.clone(),
            own_refresh.clone(),
            own_room_names.clone(),
            left.clone(),
            door.clone(),
        );
        let mut previews = Previews::default();
        // (On the heap, for the size of this loop's future.)
        let mut names = Box::new(names::Names::default());
        let mut verifier =
            verify::Verifier::start(client, &active.crypto, self.events.clone(), door.clone())
                .with_direct_chats(direct_chats.clone());
        if caught_up_at_start {
            verifier.caught_up();
        }
        // Kept alive for the session: it follows the space hierarchy by itself.
        #[cfg_attr(
            target_family = "wasm",
            expect(
                clippy::arc_with_non_send_sync,
                reason = "the browser runs on one thread; SpaceService holds JS handles that are not Send, while natively the Arc is shared between tasks"
            )
        )]
        let space_service =
            std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let (mut space_filters, space_changes) = space_service.subscribe_to_space_filters().await;
        pin_mut!(space_changes);
        let mut spaces_summarizer = SpacesSummarizer::default();
        spaces_summarizer.request(client, &space_filters, left);
        // New rights in a space, or a change of its rooms that leaves the SDK's
        // filters as they were, is not reported by the SDK: the handlers below ask
        // for the spaces to be told again.
        let spaces_poke = std::sync::Arc::new(tokio::sync::Notify::new());

        // One instance for the whole session: it hears of changes to the push rules
        // only while it lives (dropping it removes its listener, and `notify_changes`
        // would close at once).
        let notification_settings = client.notification_settings().await;
        let mut notify_changes = notification_settings.subscribe_to_changes();
        let mut notify_open = true;
        let mut keywords = keywords::Keywords::new(
            client.clone(),
            notification_settings.clone(),
            self.events.clone(),
            retry.reach(),
        );
        let mut pusher = push::Push::new(client.clone(), self.events.clone());
        // Room management asks for the room list to be made again (a room muted here).
        let relist = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut manager = manage::Manager::new(
            client.clone(),
            self.events.clone(),
            own_room_names.clone(),
            people_mgr.sync_poke(),
            own_refresh.clone(),
            left.clone(),
            notification_settings.clone(),
            relist.clone(),
            space_service.clone(),
        )
        .with_crypto(active.crypto.clone())
        .with_bridges(bridges.clone())
        .with_direct_chats(direct_chats)
        .with_reach(retry.reach())
        .with_door(door.clone());
        let mut devices =
            devices::Devices::new(client.clone(), self.events.clone()).with_door(door.clone());
        let mut identities =
            identity::Identities::new(client.clone(), self.events.clone()).with_door(door.clone());
        devices.offer_recovery_hint(&self.options);
        devices.catch_messages(&active.crypto, &self.options);
        #[cfg(not(target_family = "wasm"))]
        let mut agent = agent::Agent::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            self.options.metadata,
        )
        .with_door(door.clone());
        let mut collector = collect::Collector::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
        )
        .with_door(door.clone());
        let mut emote_mgr = emotes::EmoteManager::new(
            client.clone(),
            self.events.clone(),
            left.clone(),
            space_service.clone(),
            manager.refresh_signal(),
        );
        let emote_handlers = emote_mgr.register_handlers(client);
        let mut calls = calls::Calls::new(
            client.clone(),
            self.events.clone(),
            ignored.clone(),
            left.clone(),
            caught_up_at_start,
            notification_settings.clone(),
        )
        .with_door(door.clone());
        let rtc_notify_handler = calls.register_handler();
        let call_relist = relist.clone();
        let call_member_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |ev: matrix_sdk::ruma::serde::Raw<matrix_sdk::ruma::events::AnySyncStateEvent>| {
                let relist = call_relist.clone();
                async move {
                    let Ok(Some(ev_type)) = ev.get_field::<String>("type") else {
                        return;
                    };
                    if ev_type == "m.call.member" || ev_type == "org.matrix.msc3401.call.member" {
                        relist.notify_one();
                    }
                }
            },
        ));
        let power_events = self.events.clone();
        let manage_refresh = manager.refresh_signal();
        let power_spaces_poke = spaces_poke.clone();
        let power_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |_ev: matrix_sdk::ruma::events::room::power_levels::SyncRoomPowerLevelsEvent,
                  room: matrix_sdk::Room| {
                let events = power_events.clone();
                let refresh = manage_refresh.clone();
                let spaces_poke = power_spaces_poke.clone();
                async move {
                    if room.is_space() {
                        spaces_poke.notify_one();
                    }
                    manage::rights_changed(&refresh, events, room).await;
                }
            },
        ));
        let child_refresh = manager.refresh_signal();
        let child_spaces_poke = spaces_poke.clone();
        // Raw: a room taken out of a space leaves an event with empty content, which
        // the typed event cannot read, and the handler would not be called for it.
        let space_child_handler = client.event_handler_drop_guard(client.add_event_handler(
            move |_ev: matrix_sdk::ruma::serde::Raw<
                matrix_sdk::ruma::events::space::child::SyncSpaceChildEvent,
            >,
                  room: matrix_sdk::Room| {
                let refresh = child_refresh.clone();
                let spaces_poke = child_spaces_poke.clone();
                async move {
                    manage::bump_refresh(&refresh, room.room_id().as_str());
                    spaces_poke.notify_one();
                }
            },
        ));
        // Member events, read from each sync response as a whole (`people::follow_members`
        // says why). Supervised so a panic logs and respawns with bounded backoff.
        let mut member_follower = {
            let mut initial = Some(room_updates);
            let client = client.clone();
            let user_id = client.user_id().map(ToOwned::to_owned);
            let shared_checks = people_mgr.shared_checks();
            let refresh = manager.refresh_signal();
            let own_refresh = own_refresh.clone();
            let sync_poke = people_mgr.sync_poke();
            crate::reply_guard::SupervisedTask::new("people::follow_members", move |set, _| {
                let updates = initial
                    .take()
                    .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                set.spawn(people::follow_members(
                    updates,
                    user_id.clone(),
                    own_room_names.clone(),
                    shared_checks.clone(),
                    refresh.clone(),
                    own_refresh.clone(),
                    sync_poke.clone(),
                ));
            })
        };
        // Whom the next message in a room is encrypted for (see `late_members`).
        let mut late_follower = {
            let mut initial = Some(late_member_updates);
            let client = client.clone();
            let late_members = late_members.clone();
            crate::reply_guard::SupervisedTask::new("late_members::follow", move |set, _| {
                let updates = initial.take().unwrap_or_else(|| {
                    let updates = client.subscribe_to_all_room_updates();
                    late_members.missed_some(&client);
                    updates
                });
                set.spawn(late_members.clone().follow(client.clone(), updates));
            })
        };
        // Rooms the account is in that a late sync answer makes look invited or knocked:
        // asked about, and handed to this loop to be marked joined again (`still_joined`),
        // which it holds while paused or fenced. Supervised as the member follower is.
        let (mut invitations, follower) = still_joined::hold();
        let mut invitation_check = {
            let mut initial = Some(still_joined_updates);
            let client = client.clone();
            crate::reply_guard::SupervisedTask::new("still_joined::follow", move |set, _| {
                let updates = initial
                    .take()
                    .unwrap_or_else(|| client.subscribe_to_all_room_updates());
                set.spawn(still_joined::follow(
                    client.clone(),
                    updates,
                    follower.clone(),
                ));
            })
        };
        let room_state_handlers = [
            watch_room_state::<matrix_sdk::ruma::events::room::join_rules::SyncRoomJoinRulesEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<
                matrix_sdk::ruma::events::room::history_visibility::SyncRoomHistoryVisibilityEvent,
            >(client, &manager.refresh_signal()),
            watch_room_state::<matrix_sdk::ruma::events::room::encryption::SyncRoomEncryptionEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::avatar::SyncRoomAvatarEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<
                matrix_sdk::ruma::events::room::canonical_alias::SyncRoomCanonicalAliasEvent,
            >(client, &manager.refresh_signal()),
            watch_room_state::<matrix_sdk::ruma::events::room::name::SyncRoomNameEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::topic::SyncRoomTopicEvent>(
                client,
                &manager.refresh_signal(),
            ),
            watch_room_state::<matrix_sdk::ruma::events::room::retention::SyncRoomRetentionEvent>(
                client,
                &manager.refresh_signal(),
            ),
        ];
        // What a command started and left running here (a recovery, a report): it
        // holds the client, so it ends with the session.
        let mut session_tasks = rt::JoinSet::new();
        if caught_up_at_start {
            session_tasks.spawn(latest::make_up(client.clone()));
            waited::tell_in(&mut session_tasks, client, waited.take(), &self.events);
        }
        // Once a session: whether the server has this device's keys, and they are signed
        // ([`own_keys::after_start`]), and in the browser the old logins (`auth::old_logins`).
        let mut looked_at_keys = false;
        // The doctor's measuring of the stores, which a newer request replaces.
        let mut measuring: Option<rt::AbortHandle> = None;
        // When the room list's summary is due.
        let mut rooms_due = RoomsDue::default();
        // Whether the reads for it wait for the room that the app opens with: whatever starts one
        // asks here first.
        let mut first_room = first_room::FirstRoom::default();
        // Commands arriving during a plain freeze (before `ResumeSync` or `Abandon`) are
        // buffered up to this cap so a plain resume does not lose UI work, while `Abandon`
        // discards the entire buffer without writing to shared stores.
        const MAX_PAUSED_COMMANDS: usize = 32;
        let mut paused_commands: std::collections::VecDeque<MatrixCmd> =
            std::collections::VecDeque::new();
        let end = loop {
            if is_browser_panic_abandoned_any() {
                self.put_fence_up();
                paused_commands.clear();
                break SessionEnd::Abandoned;
            }
            // If the write fence was armed synchronously (freeze / trap / abandon),
            // pause sync and hold what is to be sent before polling anything else.
            if self.is_fenced() && !sync_paused {
                sync_paused = true;
                invitations.pause();
                keeper.pause();
                retry.silence.over();
                // A start still on its way would write after the fence.
                sync_ops.end().await;
                stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
            }
            let pending_cmd = if !self.is_fenced() && !sync_paused {
                paused_commands.pop_front()
            } else {
                None
            };
            let incoming_cmd: Option<Option<MatrixCmd>> = if let Some(cmd) = pending_cmd {
                Some(Some(cmd))
            } else {
                let mut recv_cmd: Option<Option<MatrixCmd>> = None;
                // A room's timeline left unused for long goes (see `rooms::IDLE_TIMELINE`).
                let timelines_idle = timelines.idle_due();
                let (retry_at, silence_at) = (retry.next_due(), retry.silence.next_due());
                let stall_at = Some(last_sync_response + self.options.sync_stall);
                let retry_due = rt::until(retry_at);
                let silence_due = rt::until(silence_at);
                let rooms_now = rt::until(rooms_due.at);
                let first_room_looks = rt::until(first_room.next_look());
                let stall_due = rt::until(stall_at);
                // (While the sync fails nobody waits for the second.)
                let silence_at = silence_at.filter(|_| !retry.down());
                let wakes_at = [retry_at, silence_at, stall_at].into_iter().flatten().min();
                keeper.wakes_at(wakes_at.filter(|_| !sync_paused && !self.is_fenced()));
                tokio::select! {
                        () = wait_panic_abandon() => {
                            self.put_fence_up();
                            paused_commands.clear();
                            break SessionEnd::Abandoned;
                        }
                        () = self.fence_notify.notified(), if !sync_paused => {
                            if self.is_fenced() {
                                sync_paused = true;
                                invitations.pause();
                                keeper.pause();
                                retry.silence.over();
                                sync_ops.end().await;
                                stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
                            }
                        }
                    () = first_room_looks, if !sync_paused && !self.is_fenced() => {
                        let now = crate::time::Instant::now();
                        if first_room.is_over(timelines.view(), now)
                            && read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names)
                        {
                            rooms_due.soon(now);
                        }
                    }
                    () = rooms_now => {
                        // What the look changes at once is in the list that is made next.
                        if rooms_due.made(crate::time::Instant::now()) && !first_room.holds() {
                            let _ = read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names);
                        }
                        self.emit(MatrixEvent::Rooms(
                            summarize(&rooms, &previews, &names, &ignored, left, &notification_settings, &own_members).await,
                        ));
                    }
                    () = timelines_idle => timelines.drop_idle(crate::time::Instant::now()),
                    Some(diffs) = space_changes.next() => {
                        for diff in diffs {
                            diff.apply(&mut space_filters);
                        }
                        spaces_summarizer.request(client, &space_filters, left);
                        manage::bump_watched(&manager.refresh_signal());
                        emote_mgr.space_changed();
                    }
                    () = spaces_poke.notified() => {
                        spaces_summarizer.request(client, &space_filters, left);
                    }
                    spaces_out = spaces_summarizer.finished() => {
                        if let Some(summary) = spaces_out {
                            self.emit(MatrixEvent::Spaces(summary));
                        }
                        spaces_summarizer.finish_and_reschedule(client, &space_filters, left);
                    }
                    change = notify_changes.recv(), if notify_open => {
                        match change {
                            Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                rooms_due.soon(crate::time::Instant::now());
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                notify_open = false;
                            }
                        }
                    }
                    // A room kept out of the list is one the account is in after all, an
                    // invitation or a knock for one came (making the list showed it), or it
                    // is time to ask the server about one. (A space can be such a room, and
                    // the spaces leave out the rooms that were left: they are told again too.)
                    () = left.due() => {
                        // One that is back has its latest message followed and hydrated from now on.
                        if !first_room.holds() {
                            let _ = read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names);
                        }
                        rooms_due.soon(crate::time::Instant::now());
                        spaces_summarizer.request(client, &space_filters, left);
                    }
                    () = relist.notified() => rooms_due.soon(crate::time::Instant::now()),
                    incoming = verifier.next_incoming() => verifier.on_incoming(incoming).await,
                    // Keys came in from a file: what is on screen may be readable now.
                    () = devices.next_imported() => timelines.retry_decryption().await,
                    Some(diffs) = entries.next() => {
                        let now = crate::time::Instant::now();
                        rooms_due.apply(now, diffs, &mut rooms, |room| own_members.changed(room, left));
                        // Batches that came meanwhile are taken in with it: the members and
                        // the previews are seen to once for them all.
                        // Asked with the task's own waker (`wakers::next_now` says why).
                        while let Some(Some(diffs)) =
                            crate::wakers::next_now(std::pin::Pin::new(&mut entries)).await
                        {
                            rooms_due.apply(now, diffs, &mut rooms, |room| own_members.changed(room, left));
                        }
                        // Emit the first room list right away from in-memory metadata so
                        // startup never blocks on per-room store reads (`OwnMembers` or
                        // `Previews` profile loads).
                        let came = rooms_due.rooms_came(now);
                        if came == Came::First {
                            // (The look follows below.)
                            let _ = rooms_due.made(now);
                            self.emit(MatrixEvent::Rooms(
                                summarize(&rooms, &previews, &names, &ignored, left, &notification_settings, &own_members).await,
                            ));
                            first_room.listed(crate::time::Instant::now());
                        }
                        // While many rooms come in this waits for the list (`RoomsDue`).
                        if came != Came::Later && !first_room.holds() && read_for_the_list(client, &rooms, left, &ignored, &mut own_members, &mut previews, &mut names) {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                        notices.arm();
                    }
                    // The timelines stay: the SDK clears every room's event cache in place
                    // when the list changes (each timeline, shown or kept, starts over from
                    // the same empty cache a new one would), and their forwarders, and any
                    // opened later, leave out who is ignored now.
                    Ok(()) = ignored.changed() => {
                        previews.invalidate();
                        if !first_room.holds() {
                            let _ = previews.hydrate(&rooms, left, &ignored);
                        }
                        rooms_due.soon(crate::time::Instant::now());
                    }
                    recount = own_members.finished(), if !first_room.holds() => {
                        let more = own_members.go_on(left);
                        // With our membership came everybody's: a room may be called after them.
                        names.told(own_members.whose_members_came());
                        names.go_on(client, left);
                        // Our membership in a room with unread messages came: what came
                        // before it is counted now (see `OwnMembers::compute_late_counts`).
                        if recount || more {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    // Who came in a timeline is in the store now: the SDK's name is older.
                    // (On the heap as the names are.)
                    told = Box::pin(late_members.saved()) => {
                        names.told(told);
                        if !first_room.holds() {
                            names.go_on(client, left);
                        }
                    }
                    named = names.finished() => {
                        names.go_on(client, left);
                        if named {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    done = previews.finished() => {
                        let changed = previews.took(done, &rooms, left);
                        let more = previews.hydrate(&rooms, left, &ignored);
                        if changed || more {
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    outcome = token_saver.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Could not save refreshed session tokens; log out and back in if this persists."
                                    .to_owned(),
                            ));
                        }
                    }
                    outcome = bridge_tasks.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Bridge verification stopped unexpectedly.".to_owned(),
                            ));
                        }
                    }
                    outcome = member_follower.step() => {
                        if outcome == crate::reply_guard::SupervisedOutcome::Exhausted {
                            self.emit(MatrixEvent::ActionFailed(
                                "Live member updates stopped unexpectedly.".to_owned(),
                            ));
                        }
                    }
                    // Their end is logged; nothing for the user to do about it.
                    _ = invitation_check.step() => {}
                    _ = late_follower.step() => {}
                    bg = timelines.next_background() => timelines.on_background(bg).await,
                    () = &mut beat => {
                        beat.set(client.wait_for_sync());
                        let now = crate::time::Instant::now();
                        last_sync_response = now;
                        let first = !retry.has_answered();
                        retry.answered(now);
                        let running = matches!(sync.state().get(), State::Running);
                        let came = running && retry.silence.answered(now);
                        if retry.has_answered() {
                            sync_seen.has_answered(running);
                        }
                        if (came || first) && running && !retry.down() {
                            self.emit(MatrixEvent::Sync(SyncStatus::Synced));
                        }
                        if came || (first && retry.has_answered()) {
                            ignore_tracker.sync_is_back();
                        }
                        // The server has this device's own keys by now, or is just getting
                        // them.
                        if !looked_at_keys && !sync_paused && !self.is_fenced() {
                            looked_at_keys = true;
                            session_tasks.spawn(own_keys::after_start(
                                client.clone(),
                                door.clone(),
                                active.crypto.clone(),
                                keys_went_up,
                                std::sync::Arc::clone(&self.fenced),
                                verifier.own_keys(),
                                own_keys::Waits::new(self.options.sign_pauses),
                            ));
                            // The session works, and the clock is right enough for a server's
                            // certificate: old logins kept beside it may go.
                            #[cfg(target_family = "wasm")]
                            session_tasks.spawn(auth::old_logins::drop_old_of_page(
                                active.target.clone(),
                                self.events.clone(),
                            ));
                        }
                    }
                    // Running, and no answer for longer than a long poll takes. The sync is
                    // left alone, as the answer may still come (the next branch takes it for
                    // lost later). While it fails, the bar says what `retry` says.
                    () = silence_due,
                        if !sync_paused && !self.is_fenced() && !retry.down() =>
                    {
                        keeper.timer_comes(silence_at);
                        if retry.silence.noticed(crate::time::Instant::now()) {
                            keeper.outbox().tell(outbox::Input::NoAnswer);
                            tracing::info!("the sync gets no answer");
                            self.emit(MatrixEvent::Sync(SyncStatus::NoAnswer));
                        }
                    }
                    // Running, and no answer for long: the request hangs (a black-holed
                    // network, a hung server, a 429 with a long wait). Counted and told as a
                    // failure (`retry` says when the bar goes offline), and started again at
                    // once: the watchdog's own wait is longer than any of `retry`'s pauses.
                    // Looked at again a stall from now on, whatever the state.
                    // Not while paused or fenced: nothing may start the sync then.
                    () = stall_due => {
                        let now = crate::time::Instant::now();
                        last_sync_response = now;
                        let running = matches!(sync.state().get(), State::Running);
                        if !sync_paused && !self.is_fenced() {
                            keeper.timer_comes(stall_at);
                        }
                        if restarts_stalled(running, sync_paused, self.is_fenced()) {
                            keeper.outbox().tell(outbox::Input::Restarts);
                            let failed = retry.stalled(now);
                            tracing::warn!(in_a_row = failed.in_a_row, "the sync stalled");
                            if failed.went_down {
                                history.offline();
                            }
                            if failed.went_offline {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            let told = SyncTrouble {
                                why: crate::logsafe::TIMED_OUT.to_string(),
                                at: crate::time::Zone::Local.now().strftime("%H:%M").to_string(),
                                in_a_row: failed.in_a_row,
                                reload: failed.reload,
                                answered: false,
                            };
                            self.emit(MatrixEvent::SyncTrouble(told.clone()));
                            trouble = Some(told);
                            retry.started();
                            sync_ops.enqueue(restart_stalled(sync.clone(), sync_started.clone()));
                        }
                    }
                    // Rooms that look invited but that the server lists as joined: marked so
                    // on the queue of sync operations, as it writes to the store. Not while
                    // paused or fenced: a pause cancels what was queued, and a resume drops
                    // what waits here, as its answer is old (`still_joined::Hold`).
                    Some(rooms) = invitations.due(), if !sync_paused && !self.is_fenced() => {
                        let joins = invitations.join_again(client.clone(), rooms);
                        let (client, late_members) = (client.clone(), late_members.clone());
                        sync_ops.enqueue(async move {
                            joins.await;
                            late_members.tell_where_the_user_is_again(&client);
                        });
                    }
                    () = retry_due, if !sync_paused && !self.is_fenced() => {
                        keeper.timer_comes(retry_at);
                        let due = retry.due(crate::time::Instant::now());
                        if due.start {
                            // A sync that runs is left as it is, and what it answered since
                            // its start still counts.
                            if !matches!(sync.state().get(), State::Running) {
                                retry.started();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out");
                                    }
                                });
                                last_sync_response = crate::time::Instant::now();
                            }
                        }
                        if due.went_offline {
                            self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                        }
                        if due.came_back {
                            tracing::info!("the sync is through again");
                            // The search history catches up on what the outage left
                            // short.
                            history.online();
                            // A failure that came with this timer is the next branch's to
                            // tell (through `retry`), never as "sync error".
                            let state = sync.state().get();
                            if !matches!(state, State::Error(_)) {
                                self.emit(MatrixEvent::Sync(sync_status(
                                    &state,
                                    retry.has_answered(),
                                )));
                            }
                            if let Some(trouble) = trouble.as_mut().filter(|trouble| trouble.reload) {
                                trouble.reload = false;
                                trouble.answered = false;
                                self.emit(MatrixEvent::SyncTrouble(trouble.clone()));
                            }
                        }
                    }
                    Some(state) = sync_state.next() => {
                        if sync_paused || self.is_fenced() {
                            // Expected transition (or 401 after another tab refreshed tokens)
                            // while frozen/fenced: never spin retry timers, emit churn, or
                            // mutate shared `mr.session` with soft/hard logout.
                        } else if let State::Error(err) = &state
                            && let Some(soft_logout) = token_rejected(err)
                        {
                            // A token the server no longer takes ends the service with an
                            // error, as every failure does. The session change below says the
                            // same and comes first; this ends the session the same way should
                            // that one be missed, so that it never just stops with "sync error".
                            tracing::warn!(
                                soft_logout,
                                "the server no longer accepts this session"
                            );
                            if soft_logout {
                                break SessionEnd::SoftLogout;
                            }
                            break SessionEnd::Expired;
                        } else if let State::Error(err) = &state {
                            sync_seen.has_ended();
                            let why = sync_why(err);
                            let answered = retry.heard(sync_heard(err));
                            let failed = retry.failed(why, crate::time::Instant::now());
                            tracing::warn!(
                                %why,
                                in_a_row = failed.in_a_row,
                                pause_s = failed.pause.as_secs(),
                                "the sync failed"
                            );
                            if failed.went_down {
                                history.offline();
                            }
                            if failed.went_offline {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            let now = SyncTrouble {
                                why: why.to_string(),
                                at: crate::time::Zone::Local.now().strftime("%H:%M").to_string(),
                                in_a_row: failed.in_a_row,
                                reload: failed.reload,
                                answered,
                            };
                            self.emit(MatrixEvent::SyncTrouble(now.clone()));
                            trouble = Some(now);
                            let clear_cache = failed.repair && event_cache_failed(err);
                            let expire = failed.repair && !clear_cache;
                            let start_now = failed.pause.is_zero();
                            if start_now {
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                            }
                            if clear_cache || expire || start_now {
                                let sync = sync.clone();
                                let client = client.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if clear_cache {
                                        match rt::timeout(
                                            SYNC_REPAIR_TIMEOUT,
                                            paging::clear_caches(client),
                                        )
                                        .await
                                        {
                                            Ok(cleared) => {
                                                tracing::info!(cleared, "starting the event cache anew");
                                            }
                                            Err(_) => {
                                                tracing::warn!("clearing the event cache timed out");
                                            }
                                        }
                                    } else if expire {
                                        tracing::info!("starting the sync sessions anew");
                                        // `expire_sessions` stops the sync first, with a plain
                                        // stop; a start queued before this may have just come.
                                        let expiring = async {
                                            stop_sync(&sync, &started).await;
                                            sync.expire_sessions().await;
                                        };
                                        if rt::timeout(SYNC_REPAIR_TIMEOUT, expiring).await.is_err() {
                                            tracing::warn!("sync.expire_sessions timed out");
                                        }
                                    }
                                    if start_now
                                        && rt::timeout(
                                            SYNC_START_TIMEOUT,
                                            start_sync(&sync, &started),
                                        )
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out");
                                    }
                                });
                            }
                        } else {
                            match state {
                                State::Running => {
                                    retry.observed_running();
                                    retry.silence.waits(crate::time::Instant::now());
                                    sync_seen.runs();
                                }
                                // Unexpected Idle / Terminated (e.g. a timed-out nudge or
                                // pause stop finished late, after a `start()` that was a
                                // no-op): schedule a restart through `retry` so sync never
                                // stays parked.
                                State::Idle | State::Terminated => {
                                    sync_seen.has_ended();
                                    retry.silence.over();
                                    retry.schedule_start(
                                        crate::time::Instant::now(),
                                        Duration::from_secs(1),
                                    );
                                }
                                State::Offline | State::Error(_) => {}
                            }
                            if !retry.down() {
                                // While it fails, the bar says what `retry` says: the state says
                                // running on each start.
                                self.emit(MatrixEvent::Sync(sync_status(
                                    &state,
                                    retry.has_answered(),
                                )));
                            }
                        }
                    }
                    Some(state) = list_state.next(), if !caught_up => {
                        if caught_up_in(&state) {
                            caught_up = true;
                            start_check.caught_up(client, left);
                            verifier.caught_up();
                            history.caught_up();
                            calls.set_caught_up();
                            session_tasks.spawn(latest::make_up(client.clone()));
                            self.emit(MatrixEvent::CaughtUp);
                            waited::tell_in(
                                &mut session_tasks,
                                client,
                                waited.take(),
                                &self.events,
                            );
                        }
                    }
                    report = history.next() => history.on_report(report),
                    Some(_) = recovery_states.next() => {
                        self.emit(MatrixEvent::Recovery(verify::recovery_to_ask(client).await));
                    }
                    change = session_changes.recv(), if session_open => {
                        if let Some(end) = on_session_change(change, &mut session_open)
                            && !sync_paused
                            && !self.is_fenced()
                        {
                            break end;
                        }
                    }
                    command = self.commands.recv() => {
                        recv_cmd = Some(command);
                    }
                }
                recv_cmd
            };
            if let Some(command) = incoming_cmd {
                match command {
                    Some(MatrixCmd::Abandon) => {
                        self.put_fence_up();
                        paused_commands.clear();
                        break SessionEnd::Abandoned;
                    }
                    Some(MatrixCmd::Shutdown) | None => {
                        if self.is_fenced() {
                            paused_commands.clear();
                            break SessionEnd::Abandoned;
                        }
                        break SessionEnd::Shutdown;
                    }
                    Some(MatrixCmd::PauseSync) => {
                        if !sync_paused {
                            sync_paused = true;
                            invitations.pause();
                            keeper.pause();
                            retry.silence.over();
                            // A start still on its way would undo the pause.
                            sync_ops.end().await;
                            stop_for_pause(stop_sync(&sync, &sync_started), "pause").await;
                        }
                    }
                    Some(MatrixCmd::ResumeSync) => {
                        if !self.is_fenced() {
                            let was_paused = std::mem::replace(&mut sync_paused, false);
                            if was_paused {
                                invitations.resume();
                            }
                            let current = sync.state().get();
                            // Off the loop like a nudge: a stalled start must not
                            // hold up `Shutdown` or the commands buffered while paused. A
                            // fence that comes meanwhile cancels it before it stops the sync.
                            let runs = matches!(current, State::Running);
                            let start = was_paused || retry.nudged() || !runs;
                            if start {
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                            }
                            if was_paused {
                                keeper.resume();
                            } else if !runs {
                                // (Not `Restarts`: a start from before this may have begun, and
                                // then the one below does not.)
                                keeper.outbox().tell(outbox::Input::NetworkGone);
                            }
                            // Who comes back expects what failed to be tried now. (As for a nudge,
                            // told last.)
                            keeper.outbox().try_all();
                            if start {
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out on resume");
                                    }
                                });
                            }
                        }
                    }
                    // While fenced or paused during a freeze, buffer commands (bounded) so a
                    // plain resume delivers them in order while `Abandon` drops them untouched.
                    // Once the cap is reached, keep the first 32 commands in order and refuse
                    // the excess command instead of dropping an earlier one silently.
                    Some(command) if self.is_fenced() || sync_paused => {
                        if paused_commands.len() >= MAX_PAUSED_COMMANDS {
                            tracing::warn!("paused worker command buffer full: refusing command");
                            // A message or files go back to their conversation, as not
                            // sent, and a draft is not stored, to be tried again; what the
                            // app says of big uploads waiting or gone it says again in full
                            // on resume (`App::resume_sync`), nothing the user did; anything
                            // else is refused with a word.
                            if !refuse_send(&self.events, &command, PAUSED_FULL)
                                && !refuse_draft(&self.events, &command)
                                && !matches!(
                                    command,
                                    MatrixCmd::BigUpload(
                                        BigUploadCmd::Waiting { .. }
                                            | BigUploadCmd::Forget { .. }
                                            | BigUploadCmd::Cancel { .. }
                                            | BigUploadCmd::Told
                                            | BigUploadCmd::Keep { .. }
                                    )
                                )
                            {
                                self.emit(MatrixEvent::ActionFailed(
                                    "The Matrix side is paused; try again once this tab resumes."
                                        .to_owned(),
                                ));
                            }
                            drop(command);
                        } else {
                            paused_commands.push_back(command);
                        }
                    }
                    Some(MatrixCmd::Recover { key }) => {
                        // Can take a while (downloads keys); must not block the loop.
                        let (client, door) = (client.clone(), door.clone());
                        let events = self.events.clone();
                        let key = RecoveryKey::typed(&key);
                        let then = devices.after_recovery(key.clone());
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(async move {
                            let unlocking = recovery::unlock(&client, &key);
                            let looking = recovery::recovered(&client, &door);
                            if recovery::told(events.clone(), unlocking, looking).await {
                                recovery::fetch_caught(events, then).await;
                            }
                        });
                    }
                    Some(MatrixCmd::Logout) => {
                        // While the session can still say so: this device's pusher goes
                        // (bounded to `LOGOUT_TIME`). What ends or freezes the session is
                        // heard meanwhile, as in the loop around this; every other command
                        // goes with the session. On the heap: this loop's future is large.
                        sync_ops.cancel();
                        let logging_out = Box::pin(async {
                            let logout_push = pusher.before_logout();
                            tokio::pin!(logout_push);
                            let mut pusher_gone = false;
                            loop {
                                if is_browser_panic_abandoned_any() {
                                    self.put_fence_up();
                                    break SessionEnd::Abandoned;
                                }
                                if self.is_fenced() && !sync_paused {
                                    sync_paused = true;
                                    invitations.pause();
                                    keeper.pause();
                                    retry.silence.over();
                                    sync_ops.end().await;
                                    stop_for_pause(stop_sync(&sync, &sync_started), "fence").await;
                                }
                                // While the page is frozen nobody knows whose session it is.
                                if pusher_gone && !self.is_fenced() {
                                    break SessionEnd::LoggedOut;
                                }
                                tokio::select! {
                                    () = &mut logout_push, if !pusher_gone => pusher_gone = true,
                                    () = wait_panic_abandon() => {}
                                    () = self.fence_notify.notified(), if !sync_paused => {}
                                    next = self.commands.recv() => match next {
                                        Some(MatrixCmd::Abandon) => {
                                            self.put_fence_up();
                                            break SessionEnd::Abandoned;
                                        }
                                        Some(MatrixCmd::Shutdown) | None => {
                                            break if self.is_fenced() {
                                                SessionEnd::Abandoned
                                            } else {
                                                SessionEnd::Shutdown
                                            };
                                        }
                                        Some(_) => {}
                                    },
                                }
                            }
                        });
                        break logging_out.await;
                    }
                    Some(command @ (MatrixCmd::NudgeSync | MatrixCmd::NudgeSyncAfterFocus)) => {
                        let stale = if matches!(command, MatrixCmd::NudgeSync) {
                            SYNC_NUDGE_STALE
                        } else {
                            SYNC_FOCUS_STALE
                        };
                        // Browser refocus / nudge: flush any held timeline snapshot at
                        // once instead of waiting on a clamped background timer.
                        timelines.flush_open_timeline();
                        if !sync_paused {
                            let current = sync.state().get();
                            let network_back = retry.network_back();
                            // A start that waits for its pause comes now; what failed
                            // before still counts (see `Retry::nudged`). Run off the session
                            // loop in a single-slot cancellable task with per-step timeouts so
                            // a stalled `sync.stop()`/`start()` never blocks `Shutdown` or
                            // user commands.
                            let runs = matches!(current, State::Running);
                            if retry.nudged() || !runs {
                                if !runs {
                                    // (Not `Restarts`, as in `ResumeSync`.)
                                    keeper.outbox().tell(outbox::Input::NetworkGone);
                                }
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    if rt::timeout(SYNC_START_TIMEOUT, start_sync(&sync, &started))
                                        .await
                                        .is_err()
                                    {
                                        tracing::warn!("sync.start timed out during nudge");
                                    }
                                });
                            } else if network_back
                                || should_restart_running_sync(last_sync_response.elapsed(), stale)
                            {
                                keeper.outbox().tell(outbox::Input::Restarts);
                                retry.started();
                                last_sync_response = crate::time::Instant::now();
                                let sync = sync.clone();
                                let started = sync_started.clone();
                                sync_ops.enqueue(async move {
                                    let wait_idle = wait_sync_not_running(&sync);
                                    run_nudge_restart(
                                        stop_sync(&sync, &started),
                                        wait_idle,
                                        start_sync(&sync, &started),
                                        SYNC_STOP_TIMEOUT,
                                        SYNC_START_TIMEOUT,
                                    )
                                    .await;
                                });
                            }
                            // Who comes back expects what failed to be tried now. (Told last: it is not
                            // to go before what is said above is known.)
                            keeper.outbox().try_all();
                        }
                    }
                    // The network goes before the requests on their way fail, and in the
                    // browser one of them can hang for long. Nothing while paused: the
                    // resume starts the sync, and that fails at once without a network.
                    Some(MatrixCmd::NetworkGone) => {
                        if !sync_paused && !self.is_fenced() {
                            keeper.outbox().tell(outbox::Input::NetworkGone);
                            let went_down = !retry.down();
                            if retry.network_gone(crate::time::Instant::now()) {
                                self.emit(MatrixEvent::Sync(SyncStatus::Offline));
                            }
                            if went_down {
                                history.offline();
                            }
                        }
                    }
                    Some(MatrixCmd::Previews(wanted)) => {
                        // (Turned on while the list still waits: it is seen to with the rest.)
                        if previews.set_enabled(wanted) && !(wanted && first_room.holds()) {
                            previews.listen(client, &rooms, left);
                            let _ = previews.hydrate(&rooms, left, &ignored);
                            rooms_due.soon(crate::time::Instant::now());
                        }
                    }
                    Some(MatrixCmd::Verification(command)) => verifier.handle(command).await,
                    Some(MatrixCmd::Manage(command)) => {
                        if let manage::ManageCmd::Info { room_id } = &command {
                            bridge_fetcher.request(room_id);
                        }
                        manager.handle(command);
                    }
                    Some(MatrixCmd::Devices(command)) => devices.handle(command),
                    Some(MatrixCmd::Keywords(command)) => keywords.handle(command),
                    Some(MatrixCmd::Push(command)) => pusher.handle(command),
                    Some(MatrixCmd::Identity(command)) => identities.handle(command),
                    #[cfg(not(target_family = "wasm"))]
                    Some(MatrixCmd::Agent(command)) => agent.handle(command),
                    Some(MatrixCmd::Collect(command)) => collector.handle(command),
                    Some(MatrixCmd::SearchMessages { generation, query }) => {
                        searcher.start(generation, query);
                    }
                    Some(MatrixCmd::WaitedTold) => waited::told(client, &self.fenced).await,
                    Some(MatrixCmd::AskQueued { request, room_id }) => {
                        let (client, events) = (client.clone(), self.events.clone());
                        let which = waited::Which::go_with(&client, room_id.as_deref());
                        let listed = timelines.listed_drafts();
                        // (Asked before the send queue is: what goes over from one to the other
                        // meanwhile is found in both, not in none.)
                        let before = timelines.alone_waits(&which);
                        // (It comes each second while the question stands.)
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(waited::tell_queued(
                            events,
                            request,
                            before,
                            async move { Queued::of_session(&client, &listed, &which).await },
                        ));
                    }
                    Some(MatrixCmd::CancelSearch) => searcher.cancel(),
                    Some(MatrixCmd::SearchHistory { enabled }) => {
                        // Kept for the next session too.
                        self.options.search_history = enabled;
                        history.set_enabled(enabled);
                    }
                    Some(MatrixCmd::IgnoreUser { request, user_id }) => {
                        ignore_tracker.set(request, user_id, true);
                    }
                    Some(MatrixCmd::UnignoreUser { request, user_id }) => {
                        ignore_tracker.set(request, user_id, false);
                    }
                    Some(MatrixCmd::ReportContent {
                        room_id,
                        event_id,
                        reason,
                    }) => {
                        let client = client.clone();
                        let events = self.events.clone();
                        while session_tasks.try_join_next().is_some() {}
                        session_tasks.spawn(safety::report_content(
                            client, events, room_id, event_id, reason,
                        ));
                    }
                    Some(MatrixCmd::SearchUsers { generation, query }) => {
                        user_searcher.start(generation, query);
                    }
                    Some(MatrixCmd::CancelUserSearch) => user_searcher.cancel(),
                    Some(MatrixCmd::FetchUserProfile {
                        request,
                        user_id,
                        room_id,
                    }) => people_mgr.fetch_user_profile(request, user_id, room_id),
                    Some(MatrixCmd::SetOwnDisplayName { name }) => {
                        people_mgr.set_display_name(name);
                    }
                    Some(MatrixCmd::SetOwnAvatar { source, metadata }) => {
                        people_mgr.set_avatar(source, metadata);
                    }
                    Some(MatrixCmd::RemoveOwnAvatar) => {
                        people_mgr.remove_avatar();
                    }
                    Some(MatrixCmd::SearchDirectory {
                        generation,
                        query,
                        server,
                    }) => dir_searcher.start(generation, query, server),
                    Some(MatrixCmd::DirectoryNextPage { generation }) => {
                        dir_searcher.next_page(generation);
                    }
                    Some(MatrixCmd::CancelDirectorySearch) => dir_searcher.cancel(),
                    Some(MatrixCmd::EnsureEmotePacks { room_id }) => emote_mgr.ensure(room_id),
                    Some(MatrixCmd::SetImagePackEnabledGlobally {
                        room_id,
                        state_key,
                        enabled,
                    }) => emote_mgr.set_enabled_globally(room_id, state_key, enabled),
                    Some(MatrixCmd::MeasureStores { generation }) => {
                        if let Some(old) = measuring.take() {
                            old.abort();
                        }
                        let client = client.clone();
                        let events = self.events.clone();
                        while session_tasks.try_join_next().is_some() {}
                        measuring = Some(session_tasks.spawn(async move {
                            measure_stores(client, events, generation).await;
                        }));
                    }
                    Some(MatrixCmd::DeclineCall { room_id, event_id }) => {
                        calls.decline_call(room_id, event_id);
                    }
                    Some(MatrixCmd::OpenCallLink { room_id }) => {
                        calls.open_call_link(room_id);
                    }
                    Some(command) => match command.home() {
                        Home::Timelines => timelines.handle_in_session(command).await,
                        // For a login that has ended.
                        Home::Login => drop(command),
                        Home::Session => command.has_no_arm(),
                    },
                }
            }
        };
        if !matches!(end, SessionEnd::Shutdown) {
            // Nothing goes out any more, through the queues or past them.
            Box::pin(keeper.end()).await;
        }
        sync_ops.end().await;
        spaces_summarizer.cancel();
        // On `Abandoned` (lost `mr.worker` on freeze takeover, JS trap, or panic), stop the
        // token saver and active sync FIRST before tearing down local state (the send queues are
        // off already).
        if matches!(end, SessionEnd::Abandoned) {
            token_saver.shutdown().await;
            let _ = rt::timeout(Duration::from_secs(2), stop_sync(&sync, &sync_started)).await;
        }
        drop(power_handler);
        drop(space_child_handler);
        drop(rtc_notify_handler);
        drop(call_member_handler);
        member_follower.abort_all();
        invitation_check.abort_all();
        late_follower.abort_all();
        bridge_tasks.abort_all();
        drop(emote_handlers);
        drop(room_state_handlers);
        if matches!(end, SessionEnd::Abandoned) {
            verifier.abandon().await;
        } else {
            verifier.stop().await;
        }
        unwedge.stop();
        people_mgr.stop();
        manager.stop();
        devices.stop();
        keywords.stop();
        pusher.stop();
        identities.stop();
        #[cfg(not(target_family = "wasm"))]
        agent.stop();
        collector.stop();
        calls.stop();
        emote_mgr.stop();
        searcher.cancel();
        history.stop().await;
        user_searcher.stop();
        dir_searcher.stop();
        ignore_tracker.stop();
        session_tasks.abort_all();
        drop(measuring);
        left.stop();
        if matches!(end, SessionEnd::Shutdown) {
            // Give files sent right before quitting a moment to reach the send queue's
            // persistent store before tearing timelines down.
            timelines.finish_uploads(upload::SHUTDOWN_WAIT).await;
            // (Until here, for what was written or forwarded right before quitting.)
            Box::pin(keeper.end()).await;
        }
        // (Nothing is stored any more: this loop did it.)
        self.ended.firsts = timelines.first_drafts();
        timelines.stop().await;
        // Do not hang on exit if the server is unreachable (already stopped above on Abandoned).
        if !matches!(end, SessionEnd::Abandoned) {
            let _ = rt::timeout(Duration::from_secs(2), stop_sync(&sync, &sync_started)).await;
        }
        sync_guard.disarm();
        // It begins no save after this. One whose file is being written goes on: what is
        // next done with the session file waits for it ([`TokenWrites`]).
        token_saver.shutdown().await;
        // Once more on the way out, in case a refresh happened during the shutdown
        // (never on `Abandoned` or while fenced).
        let saving = TokenSave::of(active, &self.paths, token_writes);
        if matches!(end, SessionEnd::Shutdown)
            && !self.is_fenced()
            && let Err(err) = saving.save().await
            // Refused for a fence that came up meanwhile: nothing failed.
            && !self.is_fenced()
        {
            tracing::error!(why = %crate::logsafe::kind_any(&err), "could not save the session");
        }
        Ok(end)
    }
}

/// What a change of the session means for it: `Some` ends it. Once the client has
/// dropped its end of the changes, they are not listened to any more (`open` turns
/// false): a closed channel answers at once, every time, and the session's loop would
/// spin.
pub(super) fn on_session_change(
    change: Result<SessionChange, tokio::sync::broadcast::error::RecvError>,
    open: &mut bool,
) -> Option<SessionEnd> {
    use tokio::sync::broadcast::error::RecvError;
    match change {
        Ok(SessionChange::UnknownToken(info)) => {
            tracing::warn!(
                soft_logout = info.soft_logout,
                "the server no longer accepts this session"
            );
            Some(if info.soft_logout {
                SessionEnd::SoftLogout
            } else {
                SessionEnd::Expired
            })
        }
        // Saving is the token saver's job.
        Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_)) => None,
        Err(RecvError::Closed) => {
            *open = false;
            None
        }
    }
}

/// Emits `LoggedIn` (plus any post-login notice and initial `Connecting` status) only
/// after `SyncService::build()` and `all_rooms()` both succeeded.
fn emit_session_started(
    events: &crate::matrix::MatrixEventTx,
    user_id: String,
    post_notice: Option<String>,
) {
    let _ = events.send(MatrixEvent::LoggedIn { user_id });
    if let Some(notice) = post_notice {
        let _ = events.send(MatrixEvent::ActionFailed(notice));
    }
    let _ = events.send(MatrixEvent::Sync(SyncStatus::Connecting));
}

/// Registers a sync event handler that marks `room_id` dirty in [`manage::Manager`] on arrival.
pub(super) fn watch_room_state<Ev>(
    client: &Client,
    refresh: &std::sync::Arc<manage::Refresh>,
) -> matrix_sdk::event_handler::EventHandlerDropGuard
where
    Ev: matrix_sdk::event_handler::SyncEvent + serde::de::DeserializeOwned + Send + Sync + 'static,
{
    let refresh = refresh.clone();
    let handle = client.add_event_handler(move |_ev: Ev, room: matrix_sdk::Room| {
        let refresh = refresh.clone();
        async move {
            manage::bump_refresh(&refresh, room.room_id().as_str());
        }
    });
    client.event_handler_drop_guard(handle)
}
