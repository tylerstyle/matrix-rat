//! What the app asks for in a room, one arm for each command ([`Timelines::handle_in_session`]):
//! open and close, load more, mark as read, look something up, fetch a picture or a file. An arm
//! finds the room and its timeline and starts the work in the background, so that no command
//! waits for another.
//!
//! What is sent goes on in [`super::sending`], reactions and deletions in
//! [`super::message_actions`]. Which commands come here, and who has the others, is listed in
//! [`crate::matrix::home`].

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use matrix_sdk::ruma::EventId;
use matrix_sdk::{Room, RoomMemberships};
use matrix_sdk_ui::timeline::Timeline;

use super::building::{build_timeline, room_timeline};
use super::forward_changes::deliver_after_forward_flush;
use super::jump_to_date::{
    DATE_LOOKUP_TIMEOUT, event_by_timestamp_messages_fallback, is_timestamp_unsupported_http,
    run_guarded_date_lookup,
};
use super::message_content::{poll_start_block, sticker_content};
use super::older_messages::{forward_answer, thread_needs_page};
use super::unread::{mark_room_read, note_read, receipt_type};
use super::{
    ActiveStream, OpenedTimeline, PAGE, PAGE_BUDGET, PendingOpenRoom, StreamKind, Timelines,
    is_joined, polls, run_guarded_open_room,
};
use crate::logsafe;
use crate::matrix::direct::{DirectSend, Door, Try};
use crate::matrix::paging::{self, Paging};
use crate::matrix::{BigUploadCmd, MatrixCmd, MatrixEvent, SdkResult, drafts, threads};
use crate::rt;
use crate::time::Instant;

impl Timelines {
    /// Test convenience wrapper around [`Self::handle_in_session`] that also settles any
    /// off-loop cache-miss `OpenRoom`/`OpenThread` task via `next_opened` + `on_opened`.
    #[cfg(test)]
    pub(in crate::matrix) async fn handle(&mut self, command: MatrixCmd) {
        self.handle_in_session(command).await;
        self.settle_open().await;
    }

    /// What the session loop has no arm for itself ([`super::home::Home::Timelines`]).
    pub async fn handle_in_session(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "says so of whatever has no arm here"
        )]
        match command {
            // Polls and stickers have a function of their own, on the heap: the SDK calls
            // in them are large, and everything in this function adds to the stack it
            // needs (twice, where a command is handled inside another).
            command @ (MatrixCmd::SendSticker { .. }
            | MatrixCmd::SendPoll { .. }
            | MatrixCmd::EditPoll { .. }
            | MatrixCmd::VotePoll { .. }
            | MatrixCmd::EndPoll { .. }) => {
                Box::pin(self.handle_poll_or_sticker(command)).await;
            }
            // The same for reactions, deletions and what failed to send: the timeline
            // lookups in them add up.
            command @ (MatrixCmd::ToggleReaction { .. }
            | MatrixCmd::Redact { .. }
            | MatrixCmd::Retry { .. }
            | MatrixCmd::Discard { .. }) => {
                Box::pin(self.handle_change(command)).await;
            }
            // And for files, through the send queue or in slices: the big uploads' wait
            // for a timeline, inline here, was what took a command in a thread past the
            // worker thread's stack (see `the_futures_of_handling_a_command_stay_small`).
            command @ (MatrixCmd::SendFiles { .. }
            | MatrixCmd::TakeFileOut { .. }
            | MatrixCmd::BigUpload(_)) => {
                Box::pin(self.handle_files(command)).await;
            }
            MatrixCmd::OpenRoom {
                room_id,
                generation,
            } => {
                self.close();
                let room = match self.room(&room_id) {
                    Ok(room) => room,
                    Err(err) => return self.fail("Could not open the room", err),
                };
                // An invitation has no readable timeline yet.
                if room.state() != matrix_sdk::RoomState::Joined {
                    return;
                }
                self.tell_draft(&room, &room_id);
                let thread = self.thread.clone();
                let key = threads::key(&room_id, thread.as_deref());
                if let Some(timeline) = self.cached(&key) {
                    let need_page = match &thread {
                        Some(root) => thread_needs_page(&timeline.items().await, root),
                        None => false,
                    };
                    self.start_live_forwarder(
                        room, timeline, room_id, thread, generation, need_page,
                    );
                    return;
                }
                // Cache miss: build the SDK timeline off the worker command loop so
                // SQLite contention on one room cannot stall `Shutdown`/`Send`/room
                // switches (`A4-8`). If a standalone build was already running for this
                // key, abort it and carry its queued actions into `room_opener` (`M3`).
                if let Some(build) = self.pending_builds.get_mut(&key)
                    && let Some(task) = build.standalone_task.take()
                {
                    task.abort();
                }
                self.pending_open_room = Some(PendingOpenRoom {
                    room_id: room_id.clone(),
                    thread: thread.clone(),
                    generation,
                    paginate: false,
                });
                let open_tx = self.open_tx.clone();
                let late_members = self.late_members.clone();
                let fail_key = key.clone();
                self.room_opener = Some(rt::spawn(run_guarded_open_room(
                    open_tx,
                    generation,
                    fail_key,
                    move |open_tx, fail_key| async move {
                        match build_timeline(&room, thread.as_deref(), &late_members).await {
                            Ok(timeline) => {
                                let need_page = match &thread {
                                    Some(root) => thread_needs_page(&timeline.items().await, root),
                                    None => false,
                                };
                                let _ = open_tx.send(OpenedTimeline::Live {
                                    room_id,
                                    thread,
                                    generation,
                                    timeline,
                                    need_page,
                                });
                            }
                            Err(error) => {
                                let _ = open_tx.send(OpenedTimeline::LiveFailed {
                                    generation,
                                    key: fail_key,
                                    error,
                                });
                            }
                        }
                    },
                )));
            }
            // No room is shown any more: nothing is forwarded, loaded or looked up
            // for one. The timelines stay cached for the next time they are opened.
            MatrixCmd::CloseRoom => self.close(),
            MatrixCmd::OpenEvent {
                room_id,
                event_id,
                thread_root,
                generation,
            } => {
                self.open_event(room_id, event_id, thread_root, generation)
                    .await;
            }
            MatrixCmd::ListThreads {
                room_id,
                from,
                mine,
                generation,
            } => self.list_threads(room_id, from, mine, generation),
            MatrixCmd::CancelOpenEvent { generation } => {
                if self.pending_open_event_gen == Some(generation) {
                    self.cancel_open_event();
                } else if let Some(saved) = self
                    .before_jump
                    .take_if(|saved| saved.jump_generation == generation)
                {
                    self.restore(saved.previous).await;
                }
            }
            MatrixCmd::Paginate {
                room_id,
                generation,
            } => {
                // Asking to page the jump's generation means the UI adopted it; drop any
                // stashed pre-jump view right away.
                if self
                    .before_jump
                    .as_ref()
                    .is_some_and(|saved| saved.jump_generation == generation)
                {
                    self.before_jump = None;
                }
                // If this room's cache-miss timeline build is still running off-loop,
                // remember to start the page as soon as `OpenedTimeline::Live` arrives.
                if let Some(pending) = self.pending_open_room.as_mut()
                    && pending.room_id == room_id
                    && pending.thread == self.thread
                    && pending.generation == generation
                {
                    pending.paginate = true;
                    return;
                }
                // Asked for a view that is not the one shown (the UI had not yet heard
                // that it changed): nothing is loaded for it, and it is answered at
                // once, as done, so that nothing asks again. Paged, it would take the
                // place of the shown view's own request, which would then never be
                // answered and leave the UI waiting for older messages for good.
                let shown = self.active.as_ref().is_some_and(|active| {
                    active.room_id == room_id
                        && active.thread == self.thread
                        && active.generation == generation
                });
                if !shown
                    || !self
                        .room(&room_id)
                        .is_ok_and(|room| is_joined(&room, &self.left))
                {
                    let _ = self.events.send(MatrixEvent::Paginated {
                        generation,
                        reached_start: true,
                    });
                    return;
                }
                // One request at a time per open room: the one running answers this
                // one too, until it has answered (see `Paging`). (One of another
                // generation is replaced: see `spawn_paginate`.)
                if self
                    .paginator
                    .as_ref()
                    .is_some_and(|(running, paging)| *running == generation && paging.loading())
                {
                    return;
                }
                match self.active_timeline(&room_id).await {
                    Ok((timeline, detached_start)) => {
                        self.spawn_paginate(timeline, detached_start, generation);
                    }
                    Err(err) => {
                        self.fail("Could not load older messages", err);
                        // The UI waits for an answer to every request; report failure
                        // without claiming the room's start was reached.
                        let _ = self.events.send(MatrixEvent::PaginateFailed {
                            generation,
                            newer: false,
                        });
                    }
                }
            }
            MatrixCmd::PaginateForwards {
                room_id,
                generation,
            } => {
                if self
                    .before_jump
                    .as_ref()
                    .is_some_and(|saved| saved.jump_generation == generation)
                {
                    self.before_jump = None;
                }
                let Some(ActiveStream {
                    room_id: active_room,
                    thread,
                    generation: active_gen,
                    kind:
                        StreamKind::Detached {
                            timeline,
                            reached_end,
                            ..
                        },
                }) = &self.active
                else {
                    let _ = self.events.send(MatrixEvent::PaginatedForwards {
                        generation,
                        reached_end: true,
                    });
                    return;
                };
                if *active_room != room_id
                    || *thread != self.thread
                    || *active_gen != generation
                    || !is_joined(timeline.room(), &self.left)
                {
                    let _ = self.events.send(MatrixEvent::PaginatedForwards {
                        generation,
                        reached_end: true,
                    });
                    return;
                }
                // Only for the view shown (above: one for another is answered at once, as
                // for older messages), the one running answers this one too, until it has
                // answered (see `Paging`).
                if self.forward_paginator.as_ref().is_some_and(Paging::loading) {
                    return;
                }
                let timeline = timeline.clone();
                let reached_end_flag = reached_end.clone();
                let left = self.left.clone();
                let events = self.events.clone();
                let ctl = self.forward_ctl.clone();
                self.forward_paginator = Some(Paging::spawn_with(
                    async move {
                        let page = if is_joined(timeline.room(), &left) {
                            paging::within(PAGE_BUDGET, paging::forwards(&timeline, PAGE)).await
                        } else {
                            Ok(true)
                        };
                        let (answer, reached_end) = forward_answer(generation, page);
                        if let Some(reached_end) = reached_end {
                            reached_end_flag.store(reached_end, Ordering::Release);
                        }
                        answer
                    },
                    move |answer| deliver_after_forward_flush(&ctl, &events, answer, None),
                ));
            }
            MatrixCmd::Send {
                send,
                room_id,
                message,
                reply_to,
            } => {
                self.send_text(send, &room_id, message, reply_to);
            }
            MatrixCmd::Edit {
                send,
                room_id,
                item,
                message,
            } => {
                self.edit_text(send, &room_id, item, message);
            }
            MatrixCmd::Pin {
                room_id,
                event_id,
                pinned,
            } => {
                let room = match self.room(&room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        return self.fail("Could not update pinned message", err);
                    }
                };
                let events = self.events.clone();
                let cache = self.pinned_cache.clone();
                self.spawn_action(async move {
                    match crate::matrix::moderation::pin(&room, &event_id, pinned, &cache).await {
                        Ok(ids) => {
                            let _ = events.send(MatrixEvent::PinnedEvents { room_id, ids });
                        }
                        Err(err) => {
                            let _ = events.send(MatrixEvent::ActionFailed(err));
                        }
                    }
                });
            }
            MatrixCmd::FetchPinned { room_id } => {
                let room = match self.room(&room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::PinnedList {
                            room_id,
                            items: Vec::new(),
                            error: Some(err.to_string()),
                        });
                        return;
                    }
                };
                let events = self.events.clone();
                let cache = self.pinned_cache.clone();
                let ignored = self.ignored.borrow().clone();
                let events_fail = events.clone();
                let room_id_fail = room_id.clone();
                self.spawn_lookup(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "rooms::fetch_pinned",
                        async move {
                            let (items, error) =
                                crate::matrix::moderation::fetch_pinned(&room, &cache, &ignored)
                                    .await;
                            let _ = events.send(MatrixEvent::PinnedList {
                                room_id,
                                items,
                                error,
                            });
                        },
                        move || {
                            let _ = events_fail.send(MatrixEvent::PinnedList {
                                room_id: room_id_fail,
                                items: Vec::new(),
                                error: Some("Could not load pinned messages.".to_owned()),
                            });
                        },
                    )
                    .await;
                });
            }
            MatrixCmd::Saved(crate::matrix::SavedCmd::Fetch { request, items }) => {
                use crate::matrix::saved::Place;
                let wanted = items
                    .into_iter()
                    .take(crate::matrix::saved::MAX_FETCH)
                    .map(|(room_id, event_id)| {
                        // A room the account has left is known still, but not for
                        // reading. One that is not known at all may yet come.
                        let place = match self.room(&room_id) {
                            Ok(room) =>
                            {
                                #[expect(
                                    clippy::wildcard_enum_match_arm,
                                    reason = "foreign matrix_sdk::RoomState"
                                )]
                                match room.state() {
                                    matrix_sdk::RoomState::Joined => Place::Joined(room),
                                    matrix_sdk::RoomState::Left | matrix_sdk::RoomState::Banned => {
                                        Place::Left
                                    }
                                    _ => Place::Unknown,
                                }
                            }
                            Err(_) => Place::Unknown,
                        };
                        (room_id, event_id, place)
                    })
                    .collect();
                let fetch = crate::matrix::saved::fetch(
                    request,
                    wanted,
                    self.pinned_cache.clone(),
                    self.saved_limit.clone(),
                    self.events.clone(),
                );
                self.spawn_lookup(fetch);
            }
            MatrixCmd::Forward {
                from_room_id,
                event_id,
                to_room_id,
                number,
            } => {
                let from_room = match self.room(&from_room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::ForwardResult {
                            to_room_id,
                            to_room_name: String::new(),
                            result: Err(format!("Could not forward that message: {err}")),
                        });
                        return;
                    }
                };
                let to_room = match self.room(&to_room_id) {
                    Ok(room) => room,
                    Err(err) => {
                        let _ = self.events.send(MatrixEvent::ForwardResult {
                            to_room_id,
                            to_room_name: String::new(),
                            result: Err(format!("Could not forward that message: {err}")),
                        });
                        return;
                    }
                };
                let client = self.client.clone();
                let events = self.events.clone();
                let budget = self.media.budget_handle();
                let send = DirectSend::Forward {
                    from_room_id,
                    event_id: event_id.clone(),
                    to_room_id: to_room_id.clone(),
                };
                let this_try = Try::new(send, number);
                let way = this_try.way(&self.door);
                let (events_fail, try_fail) = (events.clone(), this_try.clone());
                let to_room_id_fail = to_room_id.clone();
                self.spawn_action(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "rooms::forward_message",
                        async move {
                            let raw_name = crate::matrix::names::room_name(&to_room).await;
                            let to_room_name = crate::text::sanitize_line(&raw_name);
                            let result = crate::matrix::moderation::forward_message(
                                &client,
                                &from_room,
                                &to_room,
                                &event_id,
                                budget.as_ref(),
                                way,
                            )
                            .await;
                            let result = this_try.ended(result, &events);
                            let _ = events.send(MatrixEvent::ForwardResult {
                                to_room_id,
                                to_room_name,
                                result,
                            });
                        },
                        move || {
                            let failed = Err("Could not forward that message.".into());
                            let result = try_fail.ended(failed, &events_fail);
                            let _ = events_fail.send(MatrixEvent::ForwardResult {
                                to_room_id: to_room_id_fail,
                                to_room_name: String::new(),
                                result,
                            });
                        },
                    )
                    .await;
                });
            }
            MatrixCmd::RetryDecryption { room_id, event_id } => {
                let events = self.events.clone();
                let timeline = self.active_timeline(&room_id).await;
                match timeline {
                    Ok((timeline, _)) => {
                        let events_fail = events.clone();
                        let room_fail = room_id.clone();
                        let event_fail = event_id.clone();
                        self.spawn_lookup(async move {
                            crate::reply_guard::run_or_reply_on_panic(
                                "rooms::retry_decryption",
                                async move {
                                    let result = decrypt_again(&timeline, &event_id).await;
                                    if let Err(err) = &result {
                                        tracing::warn!(
                                            why = %logsafe::kind_any(err),
                                            "could not retry decryption"
                                        );
                                    }
                                    let _ = events.send(MatrixEvent::DecryptionRetried {
                                        room_id,
                                        event_id,
                                        result: result.map_err(|err| format!("{err:#}")),
                                    });
                                },
                                move || {
                                    let _ = events_fail.send(MatrixEvent::DecryptionRetried {
                                        room_id: room_fail,
                                        event_id: event_fail,
                                        result: Err("Could not retry decryption.".to_owned()),
                                    });
                                },
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        let _ = events.send(MatrixEvent::DecryptionRetried {
                            room_id,
                            event_id,
                            result: Err(format!("{err:#}")),
                        });
                    }
                }
            }
            MatrixCmd::FetchSource {
                request,
                room_id,
                item,
            } => {
                let events = self.events.clone();
                let room = self.room(&room_id).ok();
                let ignored = self.ignored.clone();
                match self.active_timeline(&room_id).await {
                    Ok((timeline, _)) => {
                        let events_fail = events.clone();
                        self.spawn_lookup(async move {
                            crate::reply_guard::run_or_reply_on_panic(
                                "rooms::fetch_source",
                                async move {
                                    let result = crate::matrix::source::fetch(
                                        &timeline,
                                        room.as_ref(),
                                        &ignored,
                                        &item,
                                    )
                                    .await
                                    .map(Box::new);
                                    let _ = events.send(MatrixEvent::Source { request, result });
                                },
                                move || {
                                    let _ = events_fail.send(MatrixEvent::Source {
                                        request,
                                        result: Err("Could not load message source.".to_owned()),
                                    });
                                },
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        let _ = events.send(MatrixEvent::Source {
                            request,
                            result: Err(format!("{err:#}")),
                        });
                    }
                }
            }
            MatrixCmd::FetchEditHistory {
                request,
                room_id,
                item,
            } => {
                if let Some(task) = self.edit_history.take() {
                    task.abort();
                }
                let events = self.events.clone();
                let room = self.room(&room_id).ok();
                match self.active_timeline(&room_id).await {
                    Ok((timeline, _)) => {
                        self.edit_history = Some(rt::spawn(run_guarded_edit_history(
                            request,
                            events,
                            move || async move {
                                crate::matrix::source::fetch_edit_history(
                                    &timeline,
                                    room.as_ref(),
                                    &item,
                                )
                                .await
                            },
                        )));
                    }
                    Err(_) => {
                        let _ = events.send(MatrixEvent::EditHistory {
                            request,
                            result: Err("This room is not open".to_owned()),
                        });
                    }
                }
            }
            MatrixCmd::EventByTimestamp {
                request,
                room_id,
                ts_ms,
            } => {
                let events = self.events.clone();
                let room = self.room(&room_id).ok();
                let Some(room) = room.filter(|r| r.state() == matrix_sdk::RoomState::Joined) else {
                    let _ = events.send(MatrixEvent::DateEvent {
                        request,
                        room_id,
                        result: Err(crate::matrix::DateJumpError::Failed),
                    });
                    return;
                };
                let Some(ts) = matrix_sdk::ruma::UInt::new(ts_ms) else {
                    let _ = events.send(MatrixEvent::DateEvent {
                        request,
                        room_id,
                        result: Err(crate::matrix::DateJumpError::Failed),
                    });
                    return;
                };
                let client = self.client.clone();
                let rid = room.room_id().to_owned();
                let req =
                    matrix_sdk::ruma::api::client::room::get_event_by_timestamp::v1::Request::since(
                        rid,
                        matrix_sdk::ruma::MilliSecondsSinceUnixEpoch(ts),
                    );
                self.spawn_lookup(run_guarded_date_lookup(
                    request,
                    room_id,
                    events,
                    move || async move {
                        use matrix_sdk::ruma::api::error::ErrorKind;
                        let deadline = Instant::now() + DATE_LOOKUP_TIMEOUT;
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        match rt::timeout(remaining, client.send(req)).await {
                            Ok(Ok(resp)) => Ok(resp.event_id.to_string()),
                            Ok(Err(err)) if is_timestamp_unsupported_http(&err) => {
                                event_by_timestamp_messages_fallback(&room, ts_ms, deadline).await
                            }
                            Ok(Err(err))
                                if matches!(
                                    err.client_api_error_kind(),
                                    Some(ErrorKind::NotFound)
                                ) =>
                            {
                                Err(crate::matrix::DateJumpError::NotFound)
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    why = %logsafe::kind(&err),
                                    "could not look up event by timestamp"
                                );
                                Err(crate::matrix::DateJumpError::Failed)
                            }
                            Err(_) => {
                                tracing::warn!(
                                    why = %logsafe::TIMED_OUT,
                                    "could not look up event by timestamp"
                                );
                                Err(crate::matrix::DateJumpError::Failed)
                            }
                        }
                    },
                ));
            }
            MatrixCmd::Typing { room_id, typing } => {
                if let Ok(room) = self.room(&room_id) {
                    self.spawn_lookup(async move {
                        if let Err(err) = room.typing_notice(typing).await {
                            tracing::debug!(why = %logsafe::kind(&err), "could not send typing notice");
                        }
                    });
                }
            }
            MatrixCmd::MarkRead { room_id, public } => {
                let receipt = receipt_type(public);
                let thread = self
                    .thread
                    .as_deref()
                    .map(|root| threads::key(&room_id, Some(root)));
                if self
                    .room(&room_id)
                    .is_ok_and(|room| is_joined(&room, &self.left))
                    && let Ok(timeline) = self.timeline(&room_id).await
                {
                    // A thread that was read is remembered here as well (see
                    // `ReadMarks`): what its newest reply is now, in the order of the
                    // requests, and only once the receipt went through.
                    let mark = match thread {
                        Some(key) => Some((
                            key,
                            self.read_marks.ticket(),
                            threads::newest_reply(&timeline).await,
                        )),
                        None => None,
                    };
                    let marks = self.read_marks.clone();
                    let flags = self.unread_flags.clone();
                    let left = self.left.clone();
                    let read_here = self.read_here.clone();
                    let root = self.thread.clone();
                    self.spawn_action(async move {
                        if !is_joined(timeline.room(), &left) {
                            return;
                        }
                        let Some((key, ticket, newest)) = mark else {
                            // The room itself: the read marker follows the receipt.
                            let read =
                                mark_room_read(&timeline, receipt, &flags, &left, &read_here);
                            if let Err(err) = read.await {
                                tracing::debug!(why = %logsafe::kind_any(&err), "could not mark the room as read");
                            }
                            return;
                        };
                        note_read(&timeline, root.as_deref(), &read_here).await;
                        match timeline.mark_as_read(receipt).await {
                            // Also when nothing had to be sent: it was read already.
                            Ok(_) => {
                                if !newest.is_empty() {
                                    marks.set(key, ticket, newest);
                                }
                            }
                            Err(err) => {
                                tracing::debug!(why = %logsafe::kind(&err), "could not send read receipt")
                            }
                        }
                    });
                }
            }
            MatrixCmd::SetUnread { room_id, unread } => match self.room(&room_id) {
                Ok(room) => {
                    if is_joined(&room, &self.left) {
                        self.unread_flags.set(room, unread);
                    }
                }
                Err(err) => self.fail("Could not mark the room", err),
            },
            MatrixCmd::MarkRoomsRead { room_ids, public } => {
                let receipt = receipt_type(public);
                // Timelines that are open anyway are used; the others are opened for
                // the moment only, so they do not push the recently used ones out.
                let rooms: Vec<(Room, Option<Arc<Timeline>>)> = room_ids
                    .iter()
                    .filter_map(|room_id| {
                        let room = self.room(room_id).ok()?;
                        let open = self
                            .cache
                            .iter()
                            .find(|cached| cached.key == *room_id)
                            .map(|cached| cached.timeline.clone());
                        Some((room, open))
                    })
                    .collect();
                let flags = self.unread_flags.clone();
                let left = self.left.clone();
                let read_here = self.read_here.clone();
                self.spawn("Could not mark everything as read", async move {
                    let mut failed = 0;
                    for (room, open) in rooms {
                        if !is_joined(&room, &left) {
                            continue;
                        }
                        let done = async {
                            #[cfg_attr(
                                target_family = "wasm",
                                expect(
                                    clippy::arc_with_non_send_sync,
                                    reason = "the browser runs on one thread; the SDK's timeline holds JS handles that are not Send, while natively the Arc is shared between tasks"
                                )
                            )]
                            let timeline = match open {
                                Some(timeline) => timeline,
                                None => Arc::new(room_timeline(&room).await?),
                            };
                            mark_room_read(&timeline, receipt.clone(), &flags, &left, &read_here)
                                .await
                        };
                        if let Err(err) = done.await {
                            tracing::debug!(why = %logsafe::kind_any(&err), "could not mark a room as read");
                            failed += 1;
                        }
                    }
                    if failed > 0 {
                        bail!("{failed} rooms could not be marked");
                    }
                    Ok(())
                });
            }
            // Accepting an invitation.
            MatrixCmd::Join { room_id } => match self.room(&room_id) {
                Ok(room) => {
                    let left = self.left.clone();
                    let direct = self.direct_chats.clone();
                    let events = self.events.clone();
                    self.spawn("Could not join", async move {
                        let join = crate::matrix::invite::join(&room, &direct);
                        let joined = rt::timeout(crate::matrix::manage::TASK_BUDGET, join);
                        let late = match joined.await {
                            Ok(Err(not)) => {
                                let told = not.first("join").could_not();
                                let _ = events.send(MatrixEvent::ActionFailed(told));
                                return Ok(());
                            }
                            Ok(Ok(Err(err))) if logsafe::kind(&err).timed_out() => true,
                            Ok(Ok(joined)) => {
                                joined.sdk()?;
                                false
                            }
                            Err(_) => true,
                        };
                        if late && room.state() != matrix_sdk::RoomState::Joined {
                            let told = crate::matrix::requests::unsure("you joined the room");
                            let _ = events.send(MatrixEvent::ActionFailed(told));
                            return Ok(());
                        }
                        // In it: no longer a room that was left. Only now: until the join
                        // went through, one left here stays as gone as it was.
                        left.clear(room.room_id());
                        Ok(())
                    });
                }
                Err(err) => self.fail("Could not join", err),
            },
            MatrixCmd::FetchAvatar { url } => self.media.fetch_avatar(url),
            MatrixCmd::FetchEmotePicture { url } => self.media.fetch_emote(url),
            MatrixCmd::FetchAnimation {
                key,
                media,
                size,
                viewer,
                job,
            } => self.media.fetch_animation(key, *media, size, viewer, job),
            MatrixCmd::FetchBrowserAnim {
                key,
                media,
                size,
                max_bytes,
            } => self.media.fetch_browser_anim(key, *media, size, max_bytes),
            MatrixCmd::LinkPreview { url } => self.previews.fetch(url),
            MatrixCmd::FetchImage {
                key,
                media,
                size,
                full,
                max_pixels,
            } => self.media.fetch(key, *media, size, full, max_pixels),
            MatrixCmd::SaveFile {
                file,
                to,
                open,
                max_bytes,
            } => self.media.save(file, to, open, max_bytes),
            MatrixCmd::FetchAudio { id, file, dir } => self.media.fetch_audio(id, file, dir),
            MatrixCmd::CancelAudio => self.media.cancel_audio(),
            MatrixCmd::FetchVideo {
                id,
                file,
                max_bytes,
            } => self.media.fetch_video(id, file, max_bytes),
            MatrixCmd::CancelVideo => self.media.cancel_video(),
            MatrixCmd::FetchSpeech { id, file, dir } => self.media.fetch_speech(id, file, dir),
            MatrixCmd::CancelSpeech { id } => self.media.cancel_speech(id),
            MatrixCmd::OpenThread {
                room_id,
                root,
                generation,
            } => {
                let open = MatrixCmd::OpenRoom {
                    room_id,
                    generation,
                };
                self.thread = Some(root);
                Box::pin(self.handle_in_session(open)).await;
                self.thread = None;
            }
            MatrixCmd::InThread { root, command } => {
                self.thread = Some(root);
                Box::pin(self.handle_in_session(*command)).await;
                self.thread = None;
            }
            MatrixCmd::FetchMembers { room_id } => {
                let Ok(room) = self.room(&room_id) else {
                    return;
                };
                if room.state() != matrix_sdk::RoomState::Joined {
                    return;
                }
                while self.member_fetches.try_join_next().is_some() {}
                let (events, door) = (self.events.clone(), self.door.clone());
                self.member_fetches.spawn(async move {
                    if let Some(event) = load_room_members(room, room_id, &door).await {
                        let _ = events.send(event);
                    }
                });
            }
            MatrixCmd::SaveDraft {
                room_id,
                text,
                below_stored,
                tell,
            } => {
                // Awaited here, not in a task of its own: drafts reach the store in
                // the order they were written, and the one the UI sends right before
                // `Shutdown` is on disk before the session loop gets to see that.
                // A failure is told: the UI still has the text, and tries again.
                let saved = match self.room(&room_id) {
                    Ok(room) => {
                        let thread = self.thread.as_deref();
                        let drafts = &mut self.stored_drafts;
                        Box::pin(drafts.save(&room, thread, text, below_stored)).await
                    }
                    Err(err) => Err(err),
                };
                // What it went below, if the UI does not know that yet: it could not be
                // read as the room was opened, or its answer is still on the way.
                if let Some(text) = self.stored_drafts.to_tell(&room_id, self.thread.as_deref()) {
                    let _ = self.events.send(MatrixEvent::Draft {
                        room_id: room_id.clone(),
                        thread: self.thread.clone(),
                        text,
                    });
                }
                let thread = self.thread.clone();
                match saved {
                    Ok(()) if tell => {
                        let _ = self
                            .events
                            .send(MatrixEvent::DraftSaved { room_id, thread });
                    }
                    Ok(()) => {}
                    Err(err) => {
                        tracing::warn!(why = %logsafe::kind_any(&err), "could not save the draft");
                        let _ = self
                            .events
                            .send(MatrixEvent::DraftNotSaved { room_id, thread });
                    }
                }
            }
            MatrixCmd::ForgetDrafts { room_id, threads } => {
                // Told again, should the room come back.
                self.stored_drafts.forget_room(&room_id);
                // The list can lose a room for a moment; its drafts stay then.
                let still_in = self.room(&room_id).is_ok_and(|room| {
                    matches!(
                        room.state(),
                        matrix_sdk::RoomState::Joined
                            | matrix_sdk::RoomState::Invited
                            | matrix_sdk::RoomState::Knocked
                    )
                });
                if !still_in
                    && let Err(err) =
                        drafts::forget(&self.client, &self.stored_drafts.listed, &room_id, &threads)
                            .await
                {
                    tracing::warn!(why = %logsafe::kind_any(&err), "could not remove the drafts of a room");
                }
            }
            command => command.has_no_arm(),
        }
    }

    /// Asks for a page of the room's threads in the background, in place of a request
    /// that may still be running (its answer would be dropped as stale anyway).
    fn list_threads(&mut self, room_id: String, from: Option<String>, mine: bool, generation: u64) {
        if let Some(task) = self.thread_lister.take() {
            task.abort();
        }
        let events = self.events.clone();
        let room = match self.room(&room_id) {
            Ok(room) if room.state() == matrix_sdk::RoomState::Joined => room,
            _ => {
                let _ = events.send(MatrixEvent::ThreadsFailed {
                    room_id,
                    generation,
                });
                return;
            }
        };
        let read = self.read_marks.clone();
        let ignored = self.ignored.borrow().clone();
        self.thread_lister = Some(rt::spawn(run_guarded_list_threads(
            room_id,
            generation,
            events,
            move || async move { threads::list(&room, from, mine, &read, &ignored).await },
        )));
    }

    /// Files, through the send queue or (the browser's big ones) in slices; called from
    /// `handle_in_session` on the heap (see there).
    async fn handle_files(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from handle_in_session for files"
        )]
        match command {
            MatrixCmd::SendFiles {
                send,
                room_id,
                files,
                caption,
                reply_to,
                metadata,
                noted,
            } => {
                // Files that waited their turn: their notes go as they go on, or are
                // refused.
                let noted = (!noted.is_empty()).then(|| self.big_uploads.sent_notes(noted));
                let sent = crate::matrix::upload::Sent {
                    send,
                    files,
                    metadata,
                    caption,
                    thread: self.thread.clone(),
                    reply_to,
                    noted,
                };
                self.send_files(&room_id, sent).await;
            }
            MatrixCmd::TakeFileOut { send, at } => {
                self.uploads.take_out(send, at, &self.lanes).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Start {
                upload,
                attempt,
                room_id,
                file,
                caption,
                reply_to,
                metadata,
            }) => match self.timeline(&room_id).await {
                Ok(timeline) => {
                    let start = crate::matrix::big_upload::Started {
                        upload,
                        attempt,
                        file,
                        caption,
                        thread: self.thread.clone(),
                        reply_to,
                        metadata,
                    };
                    let lanes = self.lanes.clone();
                    let door = self.door.clone();
                    self.big_uploads.start(start, timeline, lanes, door).await;
                }
                Err(err) => {
                    tracing::warn!(why = %logsafe::kind_any(&err), "no timeline for a big upload");
                    self.big_uploads.refuse(
                        upload,
                        attempt,
                        "the room's messages could not be opened",
                    );
                }
            },
            MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }) => {
                self.big_uploads.cancel(upload, &self.lanes).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Waiting { room_id, files }) => {
                self.big_uploads.note_waiting(&room_id, files).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }) => {
                self.big_uploads.forget_waiting(&uploads).await;
            }
            MatrixCmd::BigUpload(BigUploadCmd::Told) => self.big_uploads.told().await,
            MatrixCmd::BigUpload(BigUploadCmd::Keep { uploads }) => {
                self.big_uploads.keep(&uploads).await;
            }
            command => command.has_no_arm(),
        }
    }

    async fn handle_poll_or_sticker(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from handle_in_session for poll and sticker commands"
        )]
        match command {
            MatrixCmd::SendSticker {
                room_id,
                name,
                url,
                dimensions,
                size,
                mime,
            } => {
                let sticker = sticker_content(&name, url, dimensions, size, mime);
                self.send_sticker(&room_id, sticker);
            }
            MatrixCmd::SendPoll {
                room_id,
                question,
                answers,
                disclosed,
                max_selections,
            } => {
                let poll = poll_start_block(&question, &answers, disclosed, max_selections);
                self.start_poll(&room_id, poll);
            }
            MatrixCmd::EditPoll {
                room_id,
                item,
                question,
                answers,
                disclosed,
                max_selections,
            } => {
                let new = poll_start_block(&question, &answers, disclosed, max_selections);
                self.edit_poll(&room_id, item, new);
            }
            MatrixCmd::VotePoll {
                room_id,
                poll_event_id,
                answers,
            } => {
                self.vote(&room_id, &poll_event_id, answers);
            }
            MatrixCmd::EndPoll {
                room_id,
                poll_event_id,
                number,
            } => {
                let before = self.all_queued_so_far(&room_id);
                let ended = self.ended_polls.clone();
                let send = DirectSend::PollEnd {
                    room_id: room_id.clone(),
                    poll_event_id: poll_event_id.clone(),
                };
                let this_try = Try::new(send, number);
                let way = this_try.way(&self.door);
                let events = self.events.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not end poll",
                    move |timeline| async move {
                        let poll_id = EventId::parse(&poll_event_id)
                            .map_err(|_| anyhow!("invalid poll event id"))?;
                        let end = polls::end(&timeline, &poll_id, before, way).await;
                        match this_try.ended(end, &events) {
                            Ok(()) => ended.add(poll_event_id),
                            // (Not as an error of this, which would be "could not" for all.)
                            Err(text) => {
                                let _ = events.send(MatrixEvent::ActionFailed(text));
                            }
                        }
                        Ok(())
                    },
                )
                .await;
            }
            command => command.has_no_arm(),
        }
    }
}

/// Tries once more to read a message that could not be decrypted: fetches its key
/// from the key backup (if this device can use the backup) and has the SDK decrypt
/// again.
///
/// The SDK asks the user's other devices for a missing key by itself, once per
/// session; matrix-sdk 0.21.0 offers no way to ask them again.
async fn decrypt_again(timeline: &Timeline, event_id: &str) -> Result<crate::matrix::Retried> {
    use matrix_sdk_ui::timeline::EncryptedMessage;

    use crate::matrix::Retried;
    let event_id = EventId::parse(event_id).map_err(|_| anyhow!("invalid event id"))?;
    let Some(found) = timeline.item_by_event_id(&event_id).await else {
        return Err(anyhow!("this message is no longer loaded"));
    };
    let session_id = match found.content().as_unable_to_decrypt() {
        // Readable by now.
        None => return Ok(Retried::Decrypted),
        Some(EncryptedMessage::MegolmV1AesSha2 { session_id, .. }) => session_id.clone(),
        Some(_) => return Err(anyhow!("this kind of encryption is not supported")),
    };
    let room = timeline.room();
    let backups = room.client().encryption().backups();
    // `Ok(false)`: this device has no access to a backup. An error is usual too: the
    // backup does not have this key.
    if let Err(err) = backups.download_room_key(room.room_id(), &session_id).await {
        tracing::debug!(why = %logsafe::kind(&err), "no key from the backup");
    }
    timeline.retry_decryption([session_id]).await;
    // The answer shows in the timeline; it takes a moment.
    for _ in 0..15 {
        rt::sleep(std::time::Duration::from_millis(200)).await;
        match timeline.item_by_event_id(&event_id).await {
            Some(now) if now.content().as_unable_to_decrypt().is_some() => {}
            Some(_) => return Ok(Retried::Decrypted),
            // Decrypted into something that is not a message of its own, or dropped
            // from what the timeline holds: not ours to call a success.
            None => return Ok(Retried::Gone),
        }
    }
    Ok(Retried::StillLocked)
}

const MAX_COMPLETION_MEMBERS: usize = 50_000;

/// How long the server gets for that. The list of a big room can take it more than half a minute, and
/// the SDK tries three times, for a minute each.
const COMPLETION_MEMBERS_WITHIN: Duration = Duration::from_secs(200);

/// Who is in the open `room`, for the completion of names. The app asks once each time a room is
/// opened, so what the write fence cuts short is asked again here.
async fn load_room_members(room: Room, room_id: String, door: &Door) -> Option<MatrixEvent> {
    let loaded = door.load_members_whenever(&room, COMPLETION_MEMBERS_WITHIN);
    if let Err(unsaid) = loaded.await {
        tracing::warn!(why = %unsaid.why(), "could not load room members");
        return None;
    }
    let raw_members = match room.members_no_sync(RoomMemberships::JOIN).await {
        Ok(members) => members,
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not load room members");
            return None;
        }
    };
    let own = room.own_user_id().to_owned();
    let can_mention_room = room
        .power_levels()
        .await
        .is_ok_and(|pls| pls.user_can_trigger_room_notification(&own));
    let mut members: Vec<crate::complete::Member> = raw_members
        .into_iter()
        .take(MAX_COMPLETION_MEMBERS)
        .map(|member| {
            let user_id = crate::text::sanitize_line(member.user_id().as_str());
            let name = crate::text::sanitize_line(member.name());
            crate::complete::Member {
                display_name: if name.is_empty() {
                    user_id.clone()
                } else {
                    name
                },
                user_id,
            }
        })
        .collect();
    // In the order of their names: the app finds who goes by a name in them without
    // sorting them itself (a big room's thousands, on the thread that draws).
    members.sort_unstable_by(|a, b| a.display_name.cmp(&b.display_name));
    Some(MatrixEvent::RoomMembers {
        room_id,
        members,
        can_mention_room,
    })
}

/// Panic-guarded wrapper for `FetchEditHistory`.
pub(super) async fn run_guarded_edit_history<F, Fut>(
    request: u64,
    events: crate::matrix::MatrixEventTx,
    work: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<crate::matrix::EditHistory, String>>,
{
    let events_fail = events.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::edit_history",
        async move {
            let result = work().await;
            let _ = events.send(MatrixEvent::EditHistory { request, result });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::EditHistory {
                request,
                result: Err("Could not load edit history.".to_owned()),
            });
        },
    )
    .await;
}

/// Panic-guarded wrapper for `ListThreads`.
pub(super) async fn run_guarded_list_threads<F, Fut>(
    room_id: String,
    generation: u64,
    events: crate::matrix::MatrixEventTx,
    work: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<(Vec<crate::model::ThreadInfo>, Option<String>)>>,
{
    let events_fail = events.clone();
    let room_fail = room_id.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::list_threads",
        async move {
            let event = match work().await {
                Some((threads, next)) => MatrixEvent::Threads(threads::ThreadPage {
                    room_id,
                    generation,
                    threads,
                    next,
                }),
                None => MatrixEvent::ThreadsFailed {
                    room_id,
                    generation,
                },
            };
            let _ = events.send(event);
        },
        move || {
            let _ = events_fail.send(MatrixEvent::ThreadsFailed {
                room_id: room_fail,
                generation,
            });
        },
    )
    .await;
}

#[cfg(test)]
mod tests;
