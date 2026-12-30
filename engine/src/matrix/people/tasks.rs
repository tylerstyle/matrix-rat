//! [`People`]: what the app asks about people, done in tasks of this session. One of them looks at
//! the user's own profile again whenever something has changed it, and tells the app; each look at
//! somebody and each change of the own profile is one more.

use std::sync::Arc;

use matrix_sdk::{Client, SendOutsideWasm};
use tokio::sync::{Notify, watch};

use super::OwnProfileAction;
use super::own_names::OwnRoomNames;
use super::own_profile::{load_own_profile, remove_avatar, set_avatar, set_display_name};
use super::shared_checks::{MemberSyncCooldown, SharedRoomChecks};
use super::user_info::fetch_user_profile;
use crate::files::Source;
use crate::matrix::MatrixEvent;
use crate::matrix::answer::answer;
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::picture_metadata::Metadata;
use crate::rt::{self, JoinSet};

/// Watches own-profile sync updates and serializes own-profile edits / user lookups.
pub struct People {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    sync_poke: Arc<Notify>,
    own_room_names: OwnRoomNames,
    shared_cooldown: MemberSyncCooldown,
    shared_checks: SharedRoomChecks,
    sync_task: rt::JoinHandle<()>,
    tasks: JoinSet<()>,
    /// Rooms left in this session (see [`crate::matrix::left`]).
    left: LeftRooms,
}

impl People {
    pub(in crate::matrix) fn start(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        own_refresh: Arc<watch::Sender<u64>>,
        own_room_names: OwnRoomNames,
        left: LeftRooms,
        door: Door,
    ) -> Self {
        let sync_poke = Arc::new(Notify::new());
        let task_client = client.clone();
        let task_events = events.clone();
        let task_poke = sync_poke.clone();
        let task_own_room_names = own_room_names.clone();
        let task_left = left.clone();
        let sync_task = rt::spawn(async move {
            let mut panics = 0usize;
            loop {
                let step = async {
                    let profile =
                        load_own_profile(&task_client, &task_left, &task_own_room_names).await;
                    let _ = task_events.send(MatrixEvent::OwnProfile(profile));
                    own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                };
                match crate::reply_guard::run_guarded_step(
                    "people::own_profile_sync",
                    &mut panics,
                    step,
                )
                .await
                {
                    crate::reply_guard::StepOutcome::Ok => task_poke.notified().await,
                    crate::reply_guard::StepOutcome::Recovered => {}
                    crate::reply_guard::StepOutcome::Exhausted => break,
                }
            }
        });
        Self {
            client,
            events,
            sync_poke,
            own_room_names,
            shared_cooldown: MemberSyncCooldown {
                door,
                ..MemberSyncCooldown::default()
            },
            shared_checks: SharedRoomChecks::default(),
            sync_task,
            tasks: JoinSet::new(),
            left,
        }
    }

    pub fn sync_poke(&self) -> Arc<Notify> {
        self.sync_poke.clone()
    }

    pub(in crate::matrix) fn shared_checks(&self) -> SharedRoomChecks {
        self.shared_checks.clone()
    }

    pub fn fetch_user_profile(&mut self, request: u64, user_id: String, room_id: Option<String>) {
        self.reap();
        let client = self.client.clone();
        let own_room_names = self.own_room_names.clone();
        let shared_cooldown = self.shared_cooldown.clone();
        let shared_checks = self.shared_checks.clone();
        let left = self.left.clone();
        self.tasks.spawn(answer(
            "people::fetch_user_profile",
            self.events.clone(),
            move |result| MatrixEvent::UserProfile { request, result },
            Err("Could not load that profile.".to_owned()),
            async move {
                fetch_user_profile(
                    &client,
                    &left,
                    &user_id,
                    room_id.as_deref(),
                    &own_room_names,
                    &shared_cooldown,
                    &shared_checks,
                )
                .await
                .map(Box::new)
            },
        ));
    }

    pub fn set_display_name(&mut self, name: Option<String>) {
        let client = self.client.clone();
        self.change_own(
            OwnProfileAction::DisplayName,
            "Could not update your display name.",
            async move { set_display_name(&client, name).await },
        );
    }

    pub fn set_avatar(&mut self, source: Source, metadata: Metadata) {
        let client = self.client.clone();
        self.change_own(
            OwnProfileAction::Avatar,
            "Could not update your profile picture.",
            async move { set_avatar(&client, source, metadata).await },
        );
    }

    pub fn remove_avatar(&mut self) {
        let client = self.client.clone();
        self.change_own(
            OwnProfileAction::RemoveAvatar,
            "Could not remove your profile picture.",
            async move { remove_avatar(&client).await },
        );
    }

    /// Does `work`, the change `what` of the own profile, and tells what came of it (`panicked`
    /// after a panic). The profile is looked at again once it is changed.
    fn change_own(
        &mut self,
        what: OwnProfileAction,
        panicked: &str,
        work: impl Future<Output = Result<(), String>> + SendOutsideWasm + 'static,
    ) {
        self.reap();
        let poke = self.sync_poke.clone();
        self.tasks.spawn(answer(
            "people::change_own",
            self.events.clone(),
            move |result| MatrixEvent::OwnProfileResult { what, result },
            Err(panicked.to_owned()),
            async move {
                let result = work.await;
                if result.is_ok() {
                    poke.notify_one();
                }
                result
            },
        ));
    }

    pub fn stop(mut self) {
        self.sync_task.abort();
        self.tasks.abort_all();
    }

    fn reap(&mut self) {
        while self.tasks.try_join_next().is_some() {}
    }
}

impl Drop for People {
    fn drop(&mut self) {
        self.sync_task.abort();
        self.tasks.abort_all();
    }
}

#[cfg(test)]
mod tests;
