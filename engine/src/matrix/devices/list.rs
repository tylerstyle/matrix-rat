//! The list of sessions, with the key backup as the server has it: fetched while its popup is open,
//! and sent again whenever something in it may have changed. Whose keys this device lacks is asked
//! for once ([`Keyless`]).

use std::collections::HashSet;
use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::Client;
use matrix_sdk::encryption::backups::UploadState;
use matrix_sdk::ruma::OwnedDeviceId;
use matrix_sdk::ruma::api::client::backup::get_latest_backup_info;
use matrix_sdk::ruma::api::error::ErrorKind;
use tokio::sync::Notify;

use super::{BackupUpload, DevicesEvent, ServerBackup, Session, SessionList, SessionTrust};
use crate::matrix::dehydrated::{Catcher, Catching};
use crate::matrix::direct::{Blocked, Door, Unsaid};
use crate::matrix::reason::explain;
use crate::matrix::sync_back::Returns;
use crate::matrix::{MatrixEvent, requests};
use crate::rt;
use crate::time::Instant;

/// While the popup is open the list is also fetched this often: nothing tells when a
/// session was last seen, and a session that was removed elsewhere is only noticed
/// at once when the SDK reports it by itself (see [`watch`]).
const POLL: Duration = Duration::from_secs(30);

/// Sends the list of sessions and the state of the backup, now and whenever they may
/// have changed, until it is aborted. Everything it sends carries `id`.
///
/// What makes it look again: news about this account's devices from the SDK; a
/// change of the backup's state; a request from this module after it changed
/// something; the sync, which is back after the server could not be asked for some of
/// it; and the clock ([`POLL`]). The SDK's device stream has no entry for a device that
/// was removed: a removal shows there, if at all, as an update that names no device
/// (`DeviceChanges::deleted` is not passed on), so such an update makes it look too. A
/// removal that arrives together with other people's device news is not recognisable
/// and waits for the clock.
#[allow(clippy::too_many_arguments)]
pub(super) async fn watch(
    client: Client,
    door: Door,
    catcher: Option<Catcher>,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    mut returns: Returns,
    id: u64,
    budget: Duration,
) {
    let Some(user_id) = client.user_id().map(ToOwned::to_owned) else {
        return;
    };
    let encryption = client.encryption();
    let backups = encryption.backups();
    let mut devices = encryption.devices_stream().await.ok().map(Box::pin);
    let mut backup_states = Box::pin(backups.state_stream());
    let mut uploads = Box::pin(backups.wait_for_steady_state().subscribe_to_progress());
    let mut keyless = Keyless::default();
    let mut last_list = None;
    let mut last_backup = None;
    let mut last_catching = None;
    let mut server = ServerBackup::Unknown;
    let mut upload = BackupUpload::Unknown;
    let mut fetch = true;
    loop {
        if fetch {
            returns.asks_now();
            // Each look within its budget: one that is never answered would leave the
            // popup at "loading" for good (in the browser nothing else ends it).
            let now = rt::timeout(budget, list(&client, &door, &mut keyless, budget))
                .await
                .unwrap_or_else(|_| {
                    Err(format!(
                        "Could not load the sessions: {}",
                        requests::TOO_SLOW
                    ))
                });
            if last_list.as_ref() != Some(&now) {
                let _ = events.send(MatrixEvent::Devices(DevicesEvent::List {
                    watch: id,
                    list: now.clone(),
                }));
                last_list = Some(now);
            }
            server = rt::timeout(budget, server_backup(&client))
                .await
                .unwrap_or_default();
            if let Some(catcher) = &catcher {
                let now = rt::timeout(budget, catcher.state())
                    .await
                    .unwrap_or_default();
                if last_catching != Some(now) {
                    let _ = events.send(MatrixEvent::Devices(DevicesEvent::Catching {
                        watch: id,
                        state: now,
                    }));
                    last_catching = Some(now);
                }
            }
        }
        let now = (server.clone(), upload);
        if last_backup.as_ref() != Some(&now) {
            let _ = events.send(MatrixEvent::Devices(DevicesEvent::Backup {
                watch: id,
                server: server.clone(),
                upload,
            }));
            last_backup = Some(now);
        }
        let lacks_something = matches!(last_list, Some(Err(_)))
            || server == ServerBackup::Unknown
            || matches!(last_catching, Some(Catching::Unknown | Catching::Unreached));
        let poll = rt::sleep(POLL);
        tokio::pin!(poll);
        fetch = loop {
            tokio::select! {
                Some(updates) = async {
                    match devices.as_mut() {
                        Some(stream) => stream.next().await,
                        None => pending().await,
                    }
                } => {
                    let ours = updates.new.contains_key(&user_id)
                        || updates.changed.contains_key(&user_id);
                    let maybe_removal = updates.new.is_empty() && updates.changed.is_empty();
                    if ours || maybe_removal {
                        break true;
                    }
                }
                Some(_) = backup_states.next() => break true,
                Some(state) = uploads.next() => {
                    let now = match state {
                        Ok(UploadState::Idle | UploadState::Done) => BackupUpload::Idle,
                        Ok(UploadState::Uploading(counts)) => BackupUpload::Uploading {
                            done: counts.backed_up,
                            total: counts.total,
                        },
                        Ok(UploadState::Error) => BackupUpload::Failed,
                        // Reports were missed; the next one tells.
                        Err(_) => upload,
                    };
                    if now != upload {
                        // Finished uploads change the server's count; the steps on
                        // the way there are only shown.
                        let finished = now == BackupUpload::Idle;
                        upload = now;
                        break finished;
                    }
                }
                () = refresh.notified() => break true,
                () = returns.next(), if lacks_something => break true,
                // (It may be down already: the page was frozen, and has gone on.)
                () = door.while_fenced(), if keyless.is_cut_short => break true,
                () = &mut poll => break true,
            }
        };
        if fetch {
            // Changes tend to come in groups.
            rt::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// The sessions of which the store has no keys, from one look at them to the next.
#[derive(Default)]
pub(in crate::matrix) struct Keyless {
    /// Their keys were asked for. Each is asked about once, so that a session that simply
    /// has no keys (a bot, a bridge, an old web login) costs one request, not one per look.
    pub(in crate::matrix) asked: HashSet<OwnedDeviceId>,
    /// The write fence cut the question of the last look short: that one was not asked.
    is_cut_short: bool,
}

/// The account's sessions as the server lists them, each with what the crypto store
/// knows about its keys. It is asked for those of which the store has none, unless they are
/// among the `keyless` that were asked about before.
///
/// The caller waits for `budget`. The list is there also where nobody answers for the keys in time.
pub(in crate::matrix) async fn list(
    client: &Client,
    door: &Door,
    keyless: &mut Keyless,
    budget: Duration,
) -> Result<SessionList, String> {
    let began = Instant::now();
    keyless.is_cut_short = false;
    let (Some(user_id), Some(own)) = (client.user_id(), client.device_id()) else {
        return Err("Not logged in".to_owned());
    };
    let response = client
        .devices()
        .await
        .map_err(|err| format!("Could not load the sessions: {}", explain(&err)))?;
    let encryption = client.encryption();
    let mut known = encryption.get_user_devices(user_id).await.ok();
    let without: Vec<OwnedDeviceId> = response
        .devices
        .iter()
        .filter(|device| {
            known
                .as_ref()
                .is_none_or(|known| known.get(&device.device_id).is_none())
        })
        .map(|device| device.device_id.clone())
        .collect();
    if without.iter().any(|device| !keyless.asked.contains(device)) {
        // The store hears of a new device with a later sync; ask for the keys now, so
        // that a session is not shown as having none while they are on their way.
        let asks = || {
            // (The other half of what is left is for the stores.)
            let limit = budget.saturating_sub(began.elapsed()) / 2;
            door.ask_for_identity(client, user_id, limit)
        };
        let told = door.unless_fenced(asks).await;
        let told = told.unwrap_or_else(|blocked| Err(Unsaid::Blocked(blocked)));
        if let Err(unsaid) = &told {
            tracing::debug!(why = %unsaid.why(), "could not fetch our own keys");
        }
        keyless.is_cut_short = matches!(told, Err(Unsaid::Blocked(Blocked::Fenced)));
        if !matches!(told, Err(Unsaid::Blocked(_))) {
            keyless.asked.extend(without);
        }
        known = encryption.get_user_devices(user_id).await.ok();
    }
    let vouched = matches!(
        encryption.get_user_identity(user_id).await,
        Ok(Some(identity)) if identity.is_verified()
    );
    let mut sessions: Vec<Session> = response
        .devices
        .into_iter()
        .filter_map(|device| {
            let keys = known
                .as_ref()
                .and_then(|known| known.get(&device.device_id));
            // Not a login: a place where messages wait for a device to come.
            if keys.as_ref().is_some_and(|keys| keys.is_dehydrated()) {
                return None;
            }
            let trust = match &keys {
                Some(keys) if keys.is_cross_signed_by_owner() => SessionTrust::Verified,
                Some(_) => SessionTrust::Unverified,
                None => SessionTrust::NoKeys,
            };
            Some(Session {
                current: device.device_id == own,
                device_id: device.device_id.to_string(),
                name: device.display_name.filter(|name| !name.trim().is_empty()),
                last_seen: device.last_seen_ts.map(|at| u64::from(at.get())),
                last_ip: device.last_seen_ip.filter(|ip| !ip.trim().is_empty()),
                trust,
            })
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.current
            .cmp(&a.current)
            .then(b.last_seen.cmp(&a.last_seen))
            .then(a.device_id.cmp(&b.device_id))
    });
    Ok(SessionList { sessions, vouched })
}

async fn server_backup(client: &Client) -> ServerBackup {
    match client
        .send(get_latest_backup_info::v3::Request::new())
        .await
    {
        Ok(info) => ServerBackup::Present {
            keys: info.count.into(),
            version: info.version,
        },
        Err(err) if matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound)) => {
            ServerBackup::Missing
        }
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not ask for the key backup");
            ServerBackup::Unknown
        }
    }
}
