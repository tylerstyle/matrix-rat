//! The user's own profile: loading it, and changing its name and its picture. A picture is read and
//! checked here first ([`prepare_avatar_upload`]), and its metadata taken out unless the user wants
//! it kept. The picture of a room goes the same way.

use std::collections::BTreeMap;
use std::time::Duration;

use matrix_sdk::{Client, RoomState};

use super::own_names::OwnRoomNames;
use super::{OwnProfile, PROFILE_TIMEOUT, clean_name, extract_profile};
use crate::files::Source;
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::changed;
use crate::matrix::{requests, safety};
use crate::picture_metadata::{self, Metadata};
use crate::{rt, upload};

pub(in crate::matrix) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Reads the live global account profile and current synced per-room display names.
pub(super) async fn load_own_profile(
    client: &Client,
    left: &LeftRooms,
    own_room_names: &OwnRoomNames,
) -> OwnProfile {
    let mut display_name = None;
    let mut avatar = None;
    match rt::timeout(PROFILE_TIMEOUT, client.account().fetch_user_profile()).await {
        Ok(Ok(profile)) => {
            (display_name, avatar) = extract_profile(&profile);
        }
        Ok(Err(_)) => tracing::debug!("could not fetch own profile"),
        Err(_) => tracing::debug!("timed out fetching own profile"),
    }

    if display_name.is_none()
        && avatar.is_none()
        && let Ok(cached_name) = client.account().get_display_name().await
    {
        display_name = clean_name(cached_name.as_deref());
        if let Ok(Some(cached_avatar)) = client.account().get_avatar_url().await {
            avatar = safety::safe_mxc(&cached_avatar);
        }
    }

    let mut room_names = BTreeMap::new();
    if let Some(own) = client.user_id() {
        for room in client.rooms() {
            // Not a room left here, which can look joined while it is not (see
            // `crate::matrix::left`).
            if room.state() != RoomState::Joined || left.gone(&room) {
                continue;
            }
            let rid = room.room_id().to_string();
            if let Some(cached) = own_room_names.get(&rid) {
                room_names.insert(rid, cached);
            } else if let Ok(Some(member)) = room.get_member_no_sync(own).await {
                room_names.insert(rid, clean_name(member.display_name()));
            }
        }
    }

    OwnProfile {
        display_name,
        avatar,
        room_names,
    }
}

pub(super) async fn set_display_name(client: &Client, name: Option<String>) -> Result<(), String> {
    let cleaned = clean_name(name.as_deref());
    changed(
        requests::STEP,
        "update your display name",
        "your display name was changed",
        client.account().set_display_name(cleaned.as_deref()),
    )
    .await
}

/// Reads and validates an image, a local file or bytes in memory, for either an account
/// or room avatar upload.
pub(in crate::matrix) async fn prepare_avatar_upload(
    client: &Client,
    source: Source,
    metadata: Metadata,
) -> Result<(mime::Mime, Vec<u8>), String> {
    let limit = rt::timeout(
        Duration::from_secs(5),
        client.load_or_fetch_max_upload_size(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(Into::into);
    let owned_path = match source {
        Source::Path(path) => path,
        // Checked by `App` before it was sent, and again here as a path is: the
        // header only (the small version a file to send gets would go unused).
        Source::Bytes { name, data, .. } => {
            let name = upload::bytes_name(&name);
            let mime = upload::avatar_type(&name, &data, limit)?
                .parse()
                .map_err(|_| format!("{name} has an unsupported image type"))?;
            let bytes = data.to_vec();
            let bytes = match metadata {
                Metadata::Keep => bytes,
                Metadata::Remove => cleaned_avatar(name, bytes).await?,
            };
            return Ok((mime, bytes));
        }
        Source::Picked(file) => return Err(upload::too_large_for_a_picture(&file)),
    };
    #[cfg(not(target_family = "wasm"))]
    let prepared = crate::user_fs::run_user_path_read_progress(
        owned_path.clone(),
        crate::user_fs::ReadBounds::for_avatar(),
        move |progress| {
            upload::prepare_with_progress(
                &owned_path,
                metadata,
                limit,
                || progress.opened(),
                |n| progress.bytes(n),
                || progress.decoding(),
            )
        },
    )
    .await
    .map_err(|err| err.picture_message().to_owned())?
    .map_err(upload::NotReady::told)?;
    // The browser has the page's thread only: the work is done in place.
    #[cfg(target_family = "wasm")]
    let prepared = upload::prepare(&owned_path, metadata, limit).map_err(upload::NotReady::told)?;
    if prepared.picture.is_none() {
        return Err(format!("{} is not a readable image", prepared.name));
    }
    let mime: mime::Mime = prepared
        .mime
        .parse()
        .map_err(|_| format!("{} has an unsupported image type", prepared.name))?;
    if mime.type_() != mime::IMAGE {
        return Err(format!("{} is not a supported image", prepared.name));
    }
    Ok((mime, prepared.bytes))
}

/// The picture `bytes`, called `name`, without its metadata; or why it cannot be sent, as a
/// sentence for the user. Natively on a thread that may take its time; the browser has the
/// page's only.
async fn cleaned_avatar(name: String, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    #[cfg(not(target_family = "wasm"))]
    let (name, cleaned) = tokio::task::spawn_blocking(move || {
        let cleaned = picture_metadata::clean(&name, None, bytes);
        (name, cleaned)
    })
    .await
    .map_err(|err| {
        tracing::warn!(why = %crate::logsafe::kind(&err), "preparing an avatar failed");
        "Could not read the picture".to_owned()
    })?;
    #[cfg(target_family = "wasm")]
    let cleaned = picture_metadata::clean(&name, None, bytes);
    cleaned.map_err(|picture_metadata::CannotClean| upload::NotReady::Metadata(name).told())
}

pub(super) async fn set_avatar(
    client: &Client,
    source: Source,
    metadata: Metadata,
) -> Result<(), String> {
    let (mime, bytes) = prepare_avatar_upload(client, source, metadata).await?;
    // (The SDK makes it the account's picture, too.)
    changed(
        UPLOAD_TIMEOUT,
        "update your avatar",
        "your avatar was changed",
        client.account().upload_avatar(&mime, bytes),
    )
    .await
}

pub(super) async fn remove_avatar(client: &Client) -> Result<(), String> {
    changed(
        requests::STEP,
        "remove your avatar",
        "your avatar was removed",
        client.account().set_avatar_url(None),
    )
    .await
}

#[cfg(test)]
mod tests;
