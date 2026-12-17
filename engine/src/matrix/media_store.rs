//! The browser's media store: the SDK's own (IndexedDB, encrypted with the stores'
//! cipher) for small content, and nothing at rest for large content.
//!
//! The SDK's IndexedDB store writes what it keeps as a JSON array of numbers, encrypts
//! that and writes it in base64: about 21 times a file's size at once in the page's wasm
//! memory, and some 13 times for each read. Wasm memory never shrinks, and a failed
//! allocation ends the page: a 50 MB video took an iPhone's page down.
//!
//! So content over [`SMALL`] never goes through that encoding. A file waiting for its
//! upload (the send queue keeps it with [`IgnoreMediaRetentionPolicy::Yes`] until the
//! upload is done) is held once, as it is, in memory, under the key the SDK keeps it by,
//! until the SDK lets it go (the policy back to `No`) or removes it. A large file read
//! for showing is not cached. A reload loses a held file: its upload then fails as one
//! whose content is gone, and the message says so (`upload::failure_reason`). Pictures'
//! small versions, avatars and posters stay as they were, kept and encrypted.
//!
//! The terminal keeps the SDK's SQLite store: it writes a file's bytes as they are.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
#[cfg(any(target_family = "wasm", test))]
use std::time::Duration;

use matrix_sdk::async_trait;
use matrix_sdk::ruma::{MxcUri, OwnedMxcUri};
use matrix_sdk_base::cross_process_lock::CrossProcessLockGeneration;
use matrix_sdk_base::media::store::{
    IgnoreMediaRetentionPolicy, MediaRetentionPolicy, MediaStore, MediaStoreError,
};
use matrix_sdk_base::media::{MediaFormat, MediaRequestParameters, UniqueKey};

/// The largest content that goes into the SDK's store: as large as a video's poster may
/// be ([`crate::upload::MAX_VIDEO_THUMBNAIL_BYTES`]), so the small versions of pictures
/// and videos stay across a reload. Writing this much takes some 21 MiB at once.
pub(crate) const SMALL: usize = crate::upload::MAX_VIDEO_THUMBNAIL_BYTES;

/// What the SDK's store reports for one address (its stored, encoded size, of all the
/// versions of it it keeps) above which the content of it was not written by this
/// store: what this one writes stays under about 6 times [`SMALL`]. 1.4.3 kept files of
/// any size there, at almost 5 times their size; reading one back took some 13 times.
const STORED_TOO_LARGE: u64 = 16 * SMALL as u64;

/// Maximum total stored (encrypted + base64-encoded) size kept in the browser's IndexedDB
/// media store (~50 MiB stored ≈ ~10 MiB raw thumbnails/avatars/posters), preventing
/// unbounded origin-storage growth across long browser sessions.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const BROWSER_MEDIA_CACHE_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum stored size of one entry in the browser's IndexedDB media store (8 MiB,
/// comfortably accommodating any `<= SMALL` 1 MiB thumbnail/poster after ~5–6× encoding
/// overhead while letting `clean()` purge oversized legacy 1.4.3 entries).
#[cfg(any(target_family = "wasm", test))]
pub(crate) const BROWSER_MEDIA_MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Unaccessed media entries expire after 14 days in the browser store.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const BROWSER_MEDIA_EXPIRY: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Automatic IndexedDB media cleanup interval.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const BROWSER_MEDIA_CLEANUP_FREQUENCY: Duration = Duration::from_secs(60 * 60);

/// Bounded retention policy for the browser's IndexedDB media store.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn browser_media_retention_policy() -> MediaRetentionPolicy {
    MediaRetentionPolicy::empty()
        .with_max_cache_size(Some(BROWSER_MEDIA_CACHE_BYTES))
        .with_max_file_size(Some(BROWSER_MEDIA_MAX_FILE_BYTES))
        .with_last_access_expiry(Some(BROWSER_MEDIA_EXPIRY))
        .with_cleanup_frequency(Some(BROWSER_MEDIA_CLEANUP_FREQUENCY))
}

/// Applies [`browser_media_retention_policy`] to `client`'s media store and schedules a
/// non-blocking startup cleanup so stale or oversized legacy entries are pruned without
/// delaying initial render.
#[cfg(any(target_family = "wasm", test))]
pub(crate) async fn configure_browser_retention(client: &matrix_sdk::Client) {
    if let Ok(store) = client.media_store().lock().await {
        if let Err(err) = store
            .set_media_retention_policy(browser_media_retention_policy())
            .await
        {
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not set browser media retention policy"
            );
            return;
        }
    } else {
        return;
    }
    let client = client.clone();
    crate::rt::spawn(async move {
        if let Ok(store) = client.media_store().lock().await
            && let Err(err) = store.clean().await
        {
            tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "browser startup media cleanup failed"
            );
        }
    });
}

/// The SDK's media store in front of which this one stands (see the module).
pub(crate) struct LeanMediaStore<S> {
    inner: S,
    /// The files waiting for their upload, at most one per key.
    held: Mutex<Vec<HeldFile>>,
}

struct HeldFile {
    /// The SDK's key of it ([`UniqueKey`]).
    key: String,
    request: MediaRequestParameters,
    bytes: Held,
}

/// Hand-written: how many files are held, and nothing of them.
impl<S> std::fmt::Debug for LeanMediaStore<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeanMediaStore")
            .field("held", &self.held().len())
            .finish_non_exhaustive()
    }
}

impl<S> LeanMediaStore<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            held: Mutex::new(Vec::new()),
        }
    }

    /// Never held across an `await`.
    fn held(&self) -> MutexGuard<'_, Vec<HeldFile>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of the held file of `key`, if one is held.
    fn copy_of(&self, key: &str) -> Option<Vec<u8>> {
        self.held()
            .iter()
            .find(|held| held.key == key)
            .map(|held| held.bytes.to_vec())
    }

    /// Lets the held file of `key` go, if one is held.
    fn let_go(&self, key: &str) {
        self.held().retain(|held| held.key != key);
    }
}

impl<S: MediaStore> LeanMediaStore<S> {
    /// Whether what the SDK's store keeps for `request`'s address is larger than this
    /// store ever writes. Unknown counts as no.
    async fn stored_too_large(&self, request: &MediaRequestParameters) -> bool {
        let uri = request.uri().to_owned();
        self.inner
            .media_sizes(std::slice::from_ref(&uri))
            .await
            .ok()
            .and_then(|sizes| sizes.get(&uri).copied())
            .is_some_and(|size| size > STORED_TOO_LARGE)
    }
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl<S: MediaStore> MediaStore for LeanMediaStore<S> {
    type Error = MediaStoreError;

    async fn try_take_leased_lock(
        &self,
        lease_duration_ms: u32,
        key: &str,
        holder: &str,
    ) -> Result<Option<CrossProcessLockGeneration>, Self::Error> {
        self.inner
            .try_take_leased_lock(lease_duration_ms, key, holder)
            .await
            .map_err(Into::into)
    }

    async fn add_media_content(
        &self,
        request: &MediaRequestParameters,
        content: Vec<u8>,
        ignore_policy: IgnoreMediaRetentionPolicy,
    ) -> Result<(), Self::Error> {
        let key = request.unique_key();
        // The newest content of a key is the one that counts: what was held of it goes,
        // and so does an older small copy in the SDK's store, which would come back once
        // this is let go (keys are written once in practice: a send's own, or the
        // server's for good).
        self.let_go(&key);
        if content.len() <= SMALL {
            return self
                .inner
                .add_media_content(request, content, ignore_policy)
                .await
                .map_err(Into::into);
        }
        self.inner
            .remove_media_content(request)
            .await
            .map_err(Into::into)?;
        // A file waiting for its upload. Anything else this large is not cached.
        if ignore_policy.is_yes() {
            let bytes = Held::new(content);
            self.held().push(HeldFile {
                key,
                request: request.clone(),
                bytes,
            });
        }
        Ok(())
    }

    async fn replace_media_key(
        &self,
        from: &MediaRequestParameters,
        to: &MediaRequestParameters,
    ) -> Result<(), Self::Error> {
        let (from_key, to_key) = (from.unique_key(), to.unique_key());
        if from_key != to_key {
            let mut held = self.held();
            // What `to` had goes, wherever `from` is: a file held under `to` would hide
            // `from`'s content renamed in the SDK's store.
            held.retain(|held| held.key != to_key);
            for file in held.iter_mut().filter(|held| held.key == from_key) {
                file.key.clone_from(&to_key);
                file.request = to.clone();
            }
        }
        self.inner
            .replace_media_key(from, to)
            .await
            .map_err(Into::into)
    }

    async fn get_media_content(
        &self,
        request: &MediaRequestParameters,
    ) -> Result<Option<Vec<u8>>, Self::Error> {
        let held = self.copy_of(&request.unique_key());
        if held.is_some() {
            return Ok(held);
        }
        // Small versions are asked for in their own format, and never came near this.
        if matches!(request.format, MediaFormat::File) && self.stored_too_large(request).await {
            // Kept by 1.4.3: reading it back could take the page down (at the start too,
            // for a file it was sending). A download fetches it again, an upload fails as
            // one whose content is gone.
            tracing::info!("a large file an earlier version kept is dropped from the media cache");
            self.inner
                .remove_media_content(request)
                .await
                .map_err(Into::into)?;
            return Ok(None);
        }
        self.inner
            .get_media_content(request)
            .await
            .map_err(Into::into)
    }

    async fn remove_media_content(
        &self,
        request: &MediaRequestParameters,
    ) -> Result<(), Self::Error> {
        self.let_go(&request.unique_key());
        self.inner
            .remove_media_content(request)
            .await
            .map_err(Into::into)
    }

    async fn remove_media_content_for_uri(&self, uri: &MxcUri) -> Result<(), Self::Error> {
        self.held().retain(|held| held.request.uri() != uri);
        self.inner
            .remove_media_content_for_uri(uri)
            .await
            .map_err(Into::into)
    }

    async fn set_media_retention_policy(
        &self,
        policy: MediaRetentionPolicy,
    ) -> Result<(), Self::Error> {
        self.inner
            .set_media_retention_policy(policy)
            .await
            .map_err(Into::into)
    }

    fn media_retention_policy(&self) -> MediaRetentionPolicy {
        self.inner.media_retention_policy()
    }

    async fn set_ignore_media_retention_policy(
        &self,
        request: &MediaRequestParameters,
        ignore_policy: IgnoreMediaRetentionPolicy,
    ) -> Result<(), Self::Error> {
        // Its upload is done: a file this large is not cached.
        if !ignore_policy.is_yes() {
            self.let_go(&request.unique_key());
        }
        self.inner
            .set_ignore_media_retention_policy(request, ignore_policy)
            .await
            .map_err(Into::into)
    }

    async fn clean(&self) -> Result<(), Self::Error> {
        self.inner.clean().await.map_err(Into::into)
    }

    async fn close(&self) -> Result<(), Self::Error> {
        self.inner.close().await.map_err(Into::into)
    }

    async fn reopen(&self) -> Result<(), Self::Error> {
        self.inner.reopen().await.map_err(Into::into)
    }

    async fn optimize(&self) -> Result<(), Self::Error> {
        self.inner.optimize().await.map_err(Into::into)
    }

    async fn get_size(&self) -> Result<Option<usize>, Self::Error> {
        self.inner.get_size().await.map_err(Into::into)
    }

    async fn media_sizes(
        &self,
        uris: &[OwnedMxcUri],
    ) -> Result<BTreeMap<OwnedMxcUri, u64>, Self::Error> {
        let mut sizes = self.inner.media_sizes(uris).await.map_err(Into::into)?;
        for held in self.held().iter() {
            let held_uri = held.request.uri().as_str();
            if let Some(uri) = uris.iter().find(|uri| uri.as_str() == held_uri) {
                *sizes.entry(uri.clone()).or_default() += held.bytes.len() as u64;
            }
        }
        Ok(sizes)
    }
}

/// A file's bytes, held once. In the browser outside wasm's memory, in a JS array:
/// that memory never shrinks, and a file held there would leave the page larger for
/// good (the upload's own copies come on top of it).
#[cfg(target_family = "wasm")]
struct Held(js_sys::Uint8Array);

#[cfg(target_family = "wasm")]
impl Held {
    fn new(bytes: Vec<u8>) -> Self {
        Self(js_sys::Uint8Array::from(bytes.as_slice()))
    }

    fn len(&self) -> usize {
        self.0.length() as usize
    }

    fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

#[cfg(not(target_family = "wasm"))]
struct Held(Vec<u8>);

#[cfg(not(target_family = "wasm"))]
impl Held {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn to_vec(&self) -> Vec<u8> {
        self.0.clone()
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::{UInt, mxc_uri};
    use matrix_sdk_base::media::MediaThumbnailSettings;
    use matrix_sdk_base::media::store::MemoryMediaStore;

    use super::*;

    fn file(uri: &MxcUri) -> MediaRequestParameters {
        MediaRequestParameters {
            source: MediaSource::Plain(uri.to_owned()),
            format: MediaFormat::File,
        }
    }

    fn thumbnail(uri: &MxcUri) -> MediaRequestParameters {
        MediaRequestParameters {
            source: MediaSource::Plain(uri.to_owned()),
            format: MediaFormat::Thumbnail(MediaThumbnailSettings::new(
                UInt::from(320u32),
                UInt::from(240u32),
            )),
        }
    }

    fn large() -> Vec<u8> {
        vec![7; SMALL + 1]
    }

    #[tokio::test]
    async fn small_content_goes_to_the_sdks_store_large_never() {
        let store = LeanMediaStore::new(MemoryMediaStore::new());
        let avatar = file(mxc_uri!("mxc://localhost/avatar"));
        let video = file(mxc_uri!("mxc://localhost/video"));
        store
            .add_media_content(&avatar, vec![1; SMALL], IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        store
            .add_media_content(&video, large(), IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        assert_eq!(
            store.inner.get_media_content(&avatar).await.unwrap(),
            Some(vec![1; SMALL])
        );
        // A large download is not cached, here nor there.
        assert_eq!(store.get_media_content(&video).await.unwrap(), None);
        assert_eq!(store.inner.get_media_content(&video).await.unwrap(), None);
        assert!(store.held().is_empty());
    }

    #[tokio::test]
    async fn a_file_waiting_for_its_upload_is_held_until_the_sdk_lets_it_go() {
        let store = LeanMediaStore::new(MemoryMediaStore::new());
        let local = file(mxc_uri!("mxc://send-queue.localhost/txn1"));
        let remote = file(mxc_uri!("mxc://localhost/uploaded"));
        store
            .add_media_content(&local, large(), IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        // Held, as it is, and never in the SDK's store.
        assert_eq!(store.inner.get_media_content(&local).await.unwrap(), None);
        assert_eq!(
            store.get_media_content(&local).await.unwrap(),
            Some(large())
        );
        assert_eq!(
            store.get_media_content(&local).await.unwrap(),
            Some(large())
        );
        let sizes = store.media_sizes(&[local.uri().to_owned()]).await.unwrap();
        assert_eq!(sizes.get(local.uri()), Some(&(SMALL as u64 + 1)));
        // As the send queue does once the upload is done: let go, then renamed.
        store
            .set_ignore_media_retention_policy(&local, IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        store.replace_media_key(&local, &remote).await.unwrap();
        assert_eq!(store.get_media_content(&local).await.unwrap(), None);
        assert_eq!(store.get_media_content(&remote).await.unwrap(), None);
        assert!(store.held().is_empty());
    }

    #[tokio::test]
    async fn a_held_file_follows_its_new_key_and_goes_when_removed() {
        let store = LeanMediaStore::new(MemoryMediaStore::new());
        let local = file(mxc_uri!("mxc://send-queue.localhost/txn2"));
        let remote = file(mxc_uri!("mxc://localhost/preallocated"));
        let other = file(mxc_uri!("mxc://send-queue.localhost/txn3"));
        for request in [&local, &other] {
            store
                .add_media_content(request, large(), IgnoreMediaRetentionPolicy::Yes)
                .await
                .unwrap();
        }
        store.replace_media_key(&local, &remote).await.unwrap();
        assert_eq!(store.get_media_content(&local).await.unwrap(), None);
        assert_eq!(
            store.get_media_content(&remote).await.unwrap(),
            Some(large())
        );
        // The same key both ways changes nothing.
        store.replace_media_key(&remote, &remote).await.unwrap();
        assert_eq!(
            store.get_media_content(&remote).await.unwrap(),
            Some(large())
        );
        store.remove_media_content(&remote).await.unwrap();
        assert_eq!(store.get_media_content(&remote).await.unwrap(), None);
        // An aborted send removes all of its address.
        store
            .remove_media_content_for_uri(other.uri())
            .await
            .unwrap();
        assert!(store.held().is_empty());
    }

    #[tokio::test]
    async fn newer_content_of_a_key_replaces_a_held_file() {
        let store = LeanMediaStore::new(MemoryMediaStore::new());
        let local = file(mxc_uri!("mxc://send-queue.localhost/txn4"));
        store
            .add_media_content(&local, large(), IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        store
            .add_media_content(&local, vec![2; 10], IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        assert!(store.held().is_empty());
        assert_eq!(
            store.get_media_content(&local).await.unwrap(),
            Some(vec![2; 10])
        );
        // And the other way: a small copy does not come back from under a larger one
        // once that is let go.
        store
            .add_media_content(&local, large(), IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        assert_eq!(store.inner.get_media_content(&local).await.unwrap(), None);
        store
            .set_ignore_media_retention_policy(&local, IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        assert_eq!(store.get_media_content(&local).await.unwrap(), None);
        // Nor from under one not kept at all.
        store
            .add_media_content(&local, vec![2; 10], IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        store
            .add_media_content(&local, large(), IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        assert_eq!(store.get_media_content(&local).await.unwrap(), None);
    }

    /// A small file renamed onto a key a held file has: the renamed one is what the key
    /// gives, not the held one.
    #[tokio::test]
    async fn a_rename_onto_a_held_key_is_not_hidden_by_it() {
        let store = LeanMediaStore::new(MemoryMediaStore::new());
        let small = file(mxc_uri!("mxc://send-queue.localhost/txn6"));
        let taken = file(mxc_uri!("mxc://localhost/taken"));
        store
            .add_media_content(&small, vec![4; 10], IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        store
            .add_media_content(&taken, large(), IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        store.replace_media_key(&small, &taken).await.unwrap();
        assert!(store.held().is_empty());
        assert_eq!(
            store.get_media_content(&taken).await.unwrap(),
            Some(vec![4; 10])
        );
    }

    #[tokio::test]
    async fn a_large_file_an_earlier_version_kept_is_dropped_unread() {
        let store = LeanMediaStore::new(MemoryMediaStore::new());
        // What 1.4.3 left: a file being sent, kept at its full (encoded) size.
        let left = file(mxc_uri!("mxc://send-queue.localhost/txn5"));
        store
            .inner
            .add_media_content(
                &left,
                vec![3; STORED_TOO_LARGE as usize + 1],
                IgnoreMediaRetentionPolicy::Yes,
            )
            .await
            .unwrap();
        assert_eq!(store.get_media_content(&left).await.unwrap(), None);
        assert_eq!(store.inner.get_media_content(&left).await.unwrap(), None);
        // Small versions are read as they are, whatever else the address has.
        let small = mxc_uri!("mxc://localhost/picture");
        store
            .inner
            .add_media_content(
                &file(small),
                vec![4; STORED_TOO_LARGE as usize + 1],
                IgnoreMediaRetentionPolicy::No,
            )
            .await
            .unwrap();
        store
            .add_media_content(
                &thumbnail(small),
                vec![5; 100],
                IgnoreMediaRetentionPolicy::No,
            )
            .await
            .unwrap();
        assert_eq!(
            store.get_media_content(&thumbnail(small)).await.unwrap(),
            Some(vec![5; 100])
        );
        // What this store writes is read back.
        let kept = file(mxc_uri!("mxc://localhost/kept"));
        store
            .add_media_content(&kept, vec![6; SMALL], IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();
        assert_eq!(
            store.get_media_content(&kept).await.unwrap(),
            Some(vec![6; SMALL])
        );
    }

    #[tokio::test]
    async fn browser_retention_policy_is_bounded_and_cleans_legacy_entries() {
        let policy = browser_media_retention_policy();
        assert_eq!(policy.max_cache_size, Some(BROWSER_MEDIA_CACHE_BYTES));
        assert_eq!(policy.max_file_size, Some(BROWSER_MEDIA_MAX_FILE_BYTES));
        assert_eq!(policy.last_access_expiry, Some(BROWSER_MEDIA_EXPIRY));
        assert_eq!(
            policy.cleanup_frequency,
            Some(BROWSER_MEDIA_CLEANUP_FREQUENCY)
        );
        // Stored max_file_size accommodates `SMALL` (1 MiB) after ~6× IndexedDB encoding.
        assert!(BROWSER_MEDIA_MAX_FILE_BYTES >= 6 * SMALL as u64);

        let store = LeanMediaStore::new(MemoryMediaStore::new());
        // Seed an oversized legacy entry directly in the inner store before applying policy.
        let legacy = file(mxc_uri!("mxc://localhost/legacy-oversized"));
        store
            .inner
            .add_media_content(
                &legacy,
                vec![9; (BROWSER_MEDIA_MAX_FILE_BYTES as usize) + 1],
                IgnoreMediaRetentionPolicy::No,
            )
            .await
            .unwrap();
        let kept = file(mxc_uri!("mxc://localhost/thumb"));
        store
            .add_media_content(&kept, vec![1; 4096], IgnoreMediaRetentionPolicy::No)
            .await
            .unwrap();

        store.set_media_retention_policy(policy).await.unwrap();
        assert_eq!(store.media_retention_policy(), policy);
        store.clean().await.unwrap();

        // Cleanup purges the oversized legacy entry while keeping the bounded thumbnail.
        assert_eq!(store.inner.get_media_content(&legacy).await.unwrap(), None);
        assert_eq!(
            store.get_media_content(&kept).await.unwrap(),
            Some(vec![1; 4096])
        );

        // `configure_browser_retention` wires the policy onto a live Client and runs
        // startup cleanup without blocking.
        let config = matrix_sdk::config::StoreConfig::new(
            matrix_sdk_base::cross_process_lock::CrossProcessLockConfig::SingleProcess,
        )
        .media_store(LeanMediaStore::new(MemoryMediaStore::new()));
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .store_config(config)
            .build()
            .await
            .unwrap();
        configure_browser_retention(&client).await;
        let applied = client
            .media_store()
            .lock()
            .await
            .unwrap()
            .media_retention_policy();
        assert_eq!(applied, policy);
    }
}
