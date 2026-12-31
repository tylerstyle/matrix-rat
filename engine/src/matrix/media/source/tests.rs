use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
use matrix_sdk::ruma::MxcUri;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk_base::media::store::IgnoreMediaRetentionPolicy;

use super::{
    NATIVE_CACHE_MAX_BYTES, VERIFIED_MEDIA_CACHE_SERVER, Wanted, cacheable, drawn, fetch_encrypted,
    get, get_outside, get_with_cache, get_within, name_in_store, verified_media_cache_request,
};
use crate::files::{Content, Saved};
use crate::images;
use crate::matrix::media::http::Thumb;
use crate::matrix::media::save::save_to_dir;
use crate::matrix::media::tests::{Files, serve, serve_with};
use crate::matrix::media::{IDLE, Refused};
use crate::upload::tests::Scratch;

/// The browser's downloads and its player get a file as every other download does:
/// from the server's new address or the old one, never more than the limit, whatever
/// the server says, and given up when it stalls. It lies outside the app's memory.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_for_the_browser_comes_from_the_server_with_its_limits() {
    use std::sync::atomic::AtomicU64;

    const LIMIT: u64 = 1024 * 1024;
    let sent = Arc::new(AtomicU64::new(0));
    let client = serve(sent.clone()).await;
    let get = async |name: &str, limit: u64| {
        let source = MediaSource::Plain(format!("mxc://example.org/{name}").into());
        get_outside(
            &client,
            &source,
            None,
            limit,
            Duration::from_millis(400),
            64,
        )
        .await
        .map(Content::from)
    };

    let small = get("small", 5).await.unwrap();
    assert!(matches!(small, Content::Held(_)));
    assert_eq!(small.to_vec(), b"hello");
    assert_eq!(get("small", 4).await, Err(Refused::TooLarge(Some(5))));
    // A server that knows the old address only.
    assert_eq!(get("old", LIMIT).await.unwrap().to_vec(), b"old");
    assert_eq!(get("neither", LIMIT).await, Err(Refused::Failed));

    assert_eq!(
        get("declared", LIMIT).await,
        Err(Refused::TooLarge(Some(999_999_999)))
    );
    assert_eq!(get("endless", LIMIT).await, Err(Refused::TooLarge(None)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = sent.load(Ordering::SeqCst);
    assert!((LIMIT..32 * LIMIT).contains(&sent), "{sent}");

    // Nothing, or a byte now and then.
    assert_eq!(get("stall", LIMIT).await, Err(Refused::Failed));
    assert_eq!(get("trickle", LIMIT).await, Err(Refused::Failed));
}

/// What the SDK's store has (the echo of a file being sent, a small file) is handed
/// out as its bytes; the server is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_from_the_store_is_handed_out_as_its_bytes() {
    let client = serve(Arc::default()).await;
    for address in [
        "mxc://send-queue.localhost/echo",
        // The server does not know it.
        "mxc://example.org/kept",
    ] {
        let source = MediaSource::Plain(address.into());
        let request = MediaRequestParameters {
            source: source.clone(),
            format: MediaFormat::File,
        };
        let get = async |limit: u64| {
            get_outside(&client, &source, None, limit, IDLE, 64)
                .await
                .map(Content::from)
        };
        assert_eq!(get(100).await, Err(Refused::Failed), "{address}");
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(&request, b"kept".to_vec(), IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();
        assert_eq!(get(100).await, Ok(Content::Bytes(b"kept".to_vec())));
        assert_eq!(get(3).await, Err(Refused::TooLarge(Some(4))), "{address}");
    }
}

/// The agent channel's fetch: what comes is decrypted and has to be what the message
/// said, and what does not end is not read to its end, whatever size it was said to
/// have. The SDK's cache is not filled, and not asked: it could hold another file
/// under the same address.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_for_an_agent_is_capped_checked_and_never_from_the_cache() {
    use std::sync::atomic::{AtomicU64, Ordering};

    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let plain = b"a file of the user's".to_vec();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let sent = Arc::new(AtomicU64::new(0));
    let client = serve_with(sent.clone(), secret).await;
    let file = |name: &str| {
        let uri = <&MxcUri>::from(name).to_owned();
        EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone())
    };
    let limit = crate::agent::proto::MAX_FILE as u64;
    let fetch = async |name: &str| fetch_encrypted(&client, &file(name), limit).await;

    assert_eq!(fetch("mxc://example.org/secret").await, Ok(plain));
    let cached = MediaRequestParameters {
        source: MediaSource::Encrypted(Box::new(file("mxc://example.org/secret"))),
        format: MediaFormat::File,
    };
    let store = client.media_store().lock().await.unwrap();
    let cached = store.get_media_content(&cached).await.unwrap();
    drop(store);
    assert!(cached.is_none());
    assert_eq!(
        fetch("mxc://example.org/tampered").await,
        Err(Refused::Failed)
    );
    assert!(matches!(
        fetch("mxc://example.org/declared").await,
        Err(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. })
    ));
    // Goes on for 256 MB if allowed to.
    assert!(matches!(
        fetch("mxc://example.org/endless").await,
        Err(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. })
    ));
    assert!(sent.load(Ordering::SeqCst) < 64 * 1024 * 1024);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_are_fetched_decrypted_checked_and_cached() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let plain: Vec<u8> = (0..5000u32).map(|n| (n % 251) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    assert_ne!(secret, plain);
    let client = serve_with(Arc::default(), secret).await;
    let encrypted = |name: &str| {
        let uri = <&MxcUri>::from(name).to_owned();
        let file = EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
        MediaSource::Encrypted(Box::new(file))
    };

    // Decrypted on the way; over the limit it is refused all the same.
    let source = encrypted("mxc://example.org/secret");
    assert_eq!(
        get(&client, &source, None, 100).await,
        Err(Refused::TooLarge(Some(5000)))
    );
    assert_eq!(get(&client, &source, None, 10_000).await, Ok(plain.clone()));
    // A file that does not match its hash is not shown, and not kept.
    let bad = encrypted("mxc://example.org/tampered");
    assert_eq!(get(&client, &bad, None, 10_000).await, Err(Refused::Failed));
    let kept = |source: &MediaSource| {
        let request = MediaRequestParameters {
            source: source.clone(),
            format: MediaFormat::File,
        };
        let client = client.clone();
        async move {
            let store = client.media_store().lock().await.unwrap();
            store.get_media_content(&request).await.unwrap()
        }
    };
    // Remote encrypted sources are decrypted and verified on every fetch rather than
    // cached in the URI-keyed media store.
    assert_eq!(kept(&source).await, None);
    assert_eq!(kept(&bad).await, None);

    // Unencrypted: the file and its thumbnail, each under its own cache entry;
    // what was refused for its size never reaches the cache.
    let small = MediaSource::Plain(mxc_uri!("mxc://example.org/small").to_owned());
    assert_eq!(
        get(&client, &small, Some(Thumb::scale((640, 480))), 100).await,
        Ok(b"hello".to_vec())
    );
    assert_eq!(kept(&small).await, None);
    assert_eq!(get(&client, &small, None, 100).await, Ok(b"hello".to_vec()));
    assert_eq!(kept(&small).await, Some(b"hello".to_vec()));
    let endless = MediaSource::Plain(mxc_uri!("mxc://example.org/endless").to_owned());
    assert_eq!(
        get(&client, &endless, None, 100_000).await,
        Err(Refused::TooLarge(None))
    );
    assert_eq!(kept(&endless).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn get_with_cache_false_skips_store_and_reads_existing_entry() {
    use matrix_sdk::ruma::mxc_uri;

    let client = serve(Arc::default()).await;
    let small = MediaSource::Plain(mxc_uri!("mxc://example.org/small").to_owned());
    let request = MediaRequestParameters {
        source: small.clone(),
        format: MediaFormat::File,
    };

    // Fetching with `cache = false` returns the payload without populating media_store.
    assert_eq!(
        get_with_cache(&client, &small, None, 100, false).await,
        Ok(b"hello".to_vec())
    );
    {
        let store = client.media_store().lock().await.unwrap();
        assert_eq!(store.get_media_content(&request).await.unwrap(), None);
    }

    // Pre-populated store entries (e.g. send-queue local echoes) are still read first.
    let cached = MediaSource::Plain(mxc_uri!("mxc://send-queue.localhost/echo").to_owned());
    let cached_req = MediaRequestParameters {
        source: cached.clone(),
        format: MediaFormat::File,
    };
    {
        let store = client.media_store().lock().await.unwrap();
        store
            .add_media_content(
                &cached_req,
                b"local-video".to_vec(),
                IgnoreMediaRetentionPolicy::No,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        get_with_cache(&client, &cached, None, 100, false).await,
        Ok(b"local-video".to_vec())
    );
    assert_eq!(
        get_with_cache(&client, &cached, None, 4, false).await,
        Err(Refused::TooLarge(Some(11)))
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn native_cacheable_caps_at_media_store_limit() {
    let sdk_default = matrix_sdk_base::media::store::MediaRetentionPolicy::default()
        .max_file_size
        .expect("SDK default media retention policy caps single files");
    assert_eq!(NATIVE_CACHE_MAX_BYTES as u64, sdk_default);
    assert!(cacheable(0));
    assert!(cacheable(NATIVE_CACHE_MAX_BYTES));
    assert!(!cacheable(NATIVE_CACHE_MAX_BYTES + 1));
}

#[tokio::test]
async fn local_send_queue_uri_reads_file_cache_and_never_fetches_over_http() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::ruma::mxc_uri;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();
    let cached_source =
        MediaSource::Plain(mxc_uri!("mxc://send-queue.localhost/local-txn-1").to_owned());
    let expected = b"\xff\xd8\xff\xe0poster-bytes".to_vec();
    client
        .media_store()
        .lock()
        .await
        .unwrap()
        .add_media_content(
            &MediaRequestParameters {
                source: cached_source.clone(),
                format: MediaFormat::File,
            },
            expected.clone(),
            IgnoreMediaRetentionPolicy::Yes,
        )
        .await
        .unwrap();

    // Browser thumbnail fetches ask for `Some(Thumb::scale(..))`; local send-queue
    // media must still read the `MediaFormat::File` cache entry without hitting HTTP.
    let got = get(
        &client,
        &cached_source,
        Some(Thumb::scale((160, 120))),
        1024,
    )
    .await
    .unwrap();
    assert_eq!(got, expected);

    // Size cap still applies to cached local media.
    let too_big = get(&client, &cached_source, Some(Thumb::scale((160, 120))), 4).await;
    assert_eq!(too_big, Err(Refused::TooLarge(Some(expected.len() as u64))));

    // Uncached send-queue URIs fail cleanly without ever contacting the homeserver.
    let missing_source =
        MediaSource::Plain(mxc_uri!("mxc://send-queue.localhost/missing-txn").to_owned());
    let missing = get(
        &client,
        &missing_source,
        Some(Thumb::scale((160, 120))),
        1024,
    )
    .await;
    assert_eq!(missing, Err(Refused::Failed));

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "local send-queue URIs must never trigger HTTP requests"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn encrypted_media_ignores_plain_store_entry_in_get_and_save() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let plain: Vec<u8> = (0..1200u32).map(|n| (n % 251) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let client = serve_with(Arc::default(), secret).await;

    let uri = mxc_uri!("mxc://example.org/secret").to_owned();
    let plain_source = MediaSource::Plain(uri.clone());
    let plain_req = MediaRequestParameters {
        source: plain_source.clone(),
        format: MediaFormat::File,
    };
    let decoy = b"other-message-plain-bytes".to_vec();
    client
        .media_store()
        .lock()
        .await
        .unwrap()
        .add_media_content(&plain_req, decoy.clone(), IgnoreMediaRetentionPolicy::Yes)
        .await
        .unwrap();

    let encrypted = MediaSource::Encrypted(Box::new(EncryptedFile::new(
        uri,
        keys.encryption_info.clone(),
        keys.hashes.clone(),
    )));
    let got = get_within(
        &client,
        &encrypted,
        None,
        10_000,
        Wanted::Picture(None),
        true,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(got, Ok(plain.clone()));

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-enc-cache-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let saved = save_to_dir(
        &client,
        &encrypted,
        dir.clone(),
        "secret.bin".to_owned(),
        None,
        10_000,
        Duration::from_secs(5),
    )
    .await;
    let Ok(Saved::Path(saved)) = saved else {
        panic!("not saved");
    };
    assert_eq!(std::fs::read(&saved).unwrap(), plain);

    // The existing plain entry was neither returned nor overwritten.
    let still_cached = client
        .media_store()
        .lock()
        .await
        .unwrap()
        .get_media_content(&plain_req)
        .await
        .unwrap();
    assert_eq!(still_cached, Some(decoy));

    // A tampered remote response still fails even when a plain entry shares the URI.
    let tampered_uri = mxc_uri!("mxc://example.org/tampered").to_owned();
    let tampered_plain_req = MediaRequestParameters {
        source: MediaSource::Plain(tampered_uri.clone()),
        format: MediaFormat::File,
    };
    client
        .media_store()
        .lock()
        .await
        .unwrap()
        .add_media_content(
            &tampered_plain_req,
            b"decoy".to_vec(),
            IgnoreMediaRetentionPolicy::Yes,
        )
        .await
        .unwrap();
    let tampered = MediaSource::Encrypted(Box::new(EncryptedFile::new(
        tampered_uri,
        keys.encryption_info,
        keys.hashes,
    )));
    assert_eq!(
        get_within(
            &client,
            &tampered,
            None,
            10_000,
            Wanted::Picture(None),
            true,
            Duration::from_secs(5),
        )
        .await,
        Err(Refused::Failed)
    );
    assert!(
        save_to_dir(
            &client,
            &tampered,
            dir.clone(),
            "tampered.bin".to_owned(),
            None,
            10_000,
            Duration::from_secs(5),
        )
        .await
        .is_err()
    );
    assert!(!dir.join("tampered.bin").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_encrypted_media_cache_keys_and_reserved_uri() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::ruma::events::room::{
        EncryptedFile, EncryptedFileHashAlgorithm, EncryptedFileHashes, EncryptedFileInfo,
        V2EncryptedFileInfo,
    };
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let plain: Vec<u8> = (0..1500u32).map(|n| (n % 239) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut ciphertext = Vec::new();
    encryptor.read_to_end(&mut ciphertext).unwrap();
    let keys = encryptor.finish();

    let hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits_bg = hits.clone();
    let body_bg = ciphertext.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut socket, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let body = body_bg.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();

    let uri = mxc_uri!("mxc://example.org/verified-photo").to_owned();
    let enc_file = EncryptedFile::new(
        uri.clone(),
        keys.encryption_info.clone(),
        keys.hashes.clone(),
    );
    let encrypted = MediaSource::Encrypted(Box::new(enc_file.clone()));
    let verified_req = verified_media_cache_request(&enc_file).expect("v2 encrypted key");

    // `cache = false` fetches and verifies without populating the verified store entry.
    let got_uncached = get_within(
        &client,
        &encrypted,
        None,
        10_000,
        Wanted::Picture(None),
        false,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(got_uncached, Ok(plain.clone()));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .get_media_content(&verified_req)
            .await
            .unwrap(),
        None
    );

    // Fetching with `cache = true` populates the verified store entry once.
    let got = get_within(
        &client,
        &encrypted,
        None,
        10_000,
        Wanted::Picture(None),
        true,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(got, Ok(plain.clone()));
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // Second `get_within` and `save_to_dir` hit the verified store with zero HTTP requests.
    let got_again = get_within(
        &client,
        &encrypted,
        None,
        10_000,
        Wanted::Picture(None),
        true,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(got_again, Ok(plain.clone()));

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-verified-cache-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let saved = save_to_dir(
        &client,
        &encrypted,
        dir.clone(),
        "photo.bin".to_owned(),
        None,
        10_000,
        Duration::from_secs(5),
    )
    .await;
    let Ok(Saved::Path(saved)) = saved else {
        panic!("not saved");
    };
    assert_eq!(std::fs::read(&saved).unwrap(), plain);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "second get and save_to_dir must hit the verified media cache without HTTP"
    );

    // Same URI with a different ciphertext hash, key, or IV must miss the verified cache.
    let EncryptedFileInfo::V2(v2) = &keys.encryption_info else {
        panic!("expected V2 encrypted file info");
    };
    let mut alt_hash_bytes: [u8; 32] = keys
        .hashes
        .get(&EncryptedFileHashAlgorithm::Sha256)
        .unwrap()
        .as_bytes()
        .try_into()
        .unwrap();
    alt_hash_bytes[0] ^= 0xFF;
    let diff_hash = EncryptedFile::new(
        uri.clone(),
        keys.encryption_info.clone(),
        EncryptedFileHashes::with_sha256(alt_hash_bytes),
    );

    let orig_k: [u8; 32] = v2.k.as_bytes().try_into().unwrap();
    let orig_iv: [u8; 16] = v2.iv.as_bytes().try_into().unwrap();
    let mut alt_k = orig_k;
    alt_k[0] ^= 0xFF;
    let diff_key = EncryptedFile::new(
        uri.clone(),
        EncryptedFileInfo::V2(V2EncryptedFileInfo::encode(alt_k, orig_iv)),
        keys.hashes.clone(),
    );

    let mut alt_iv = orig_iv;
    alt_iv[0] ^= 0xFF;
    let diff_iv = EncryptedFile::new(
        uri.clone(),
        EncryptedFileInfo::V2(V2EncryptedFileInfo::encode(orig_k, alt_iv)),
        keys.hashes.clone(),
    );

    assert_ne!(
        verified_media_cache_request(&diff_hash).unwrap().uri(),
        verified_req.uri()
    );
    assert_ne!(
        verified_media_cache_request(&diff_key).unwrap().uri(),
        verified_req.uri()
    );
    assert_ne!(
        verified_media_cache_request(&diff_iv).unwrap().uri(),
        verified_req.uri()
    );

    // Changing hash misses the cache, downloads from server, fails verification, and stores nothing.
    let before_diff_hash_hits = hits.load(Ordering::SeqCst);
    let diff_hash_req = verified_media_cache_request(&diff_hash).unwrap();
    assert_eq!(
        get_within(
            &client,
            &MediaSource::Encrypted(Box::new(diff_hash)),
            None,
            10_000,
            Wanted::Picture(None),
            true,
            Duration::from_secs(5),
        )
        .await,
        Err(Refused::Failed)
    );
    assert!(hits.load(Ordering::SeqCst) > before_diff_hash_hits);
    assert_eq!(
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .get_media_content(&diff_hash_req)
            .await
            .unwrap(),
        None
    );

    // Changing key or IV misses the cache (re-fetches and decrypts to different bytes,
    // never returning the original cached plaintext).
    let before_diff_key_hits = hits.load(Ordering::SeqCst);
    let got_diff_key = get_within(
        &client,
        &MediaSource::Encrypted(Box::new(diff_key)),
        None,
        10_000,
        Wanted::Picture(None),
        true,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(hits.load(Ordering::SeqCst) > before_diff_key_hits);
    assert_ne!(got_diff_key, plain);

    let before_diff_iv_hits = hits.load(Ordering::SeqCst);
    let got_diff_iv = get_within(
        &client,
        &MediaSource::Encrypted(Box::new(diff_iv)),
        None,
        10_000,
        Wanted::Picture(None),
        true,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(hits.load(Ordering::SeqCst) > before_diff_iv_hits);
    assert_ne!(got_diff_iv, plain);

    // A plain (or encrypted) message naming the reserved verified-media server name is
    // refused before any store lookup or HTTP call, even when that exact key is cached.
    let before_reserved_hits = hits.load(Ordering::SeqCst);
    let reserved_plain = verified_req.source.clone();
    assert_eq!(
        get_within(
            &client,
            &reserved_plain,
            None,
            10_000,
            Wanted::Picture(None),
            true,
            Duration::from_secs(5),
        )
        .await,
        Err(Refused::Failed)
    );
    assert!(
        save_to_dir(
            &client,
            &reserved_plain,
            dir.clone(),
            "reserved.bin".to_owned(),
            None,
            10_000,
            Duration::from_secs(5),
        )
        .await
        .is_err()
    );
    let upper_reserved = MediaSource::Plain(matrix_sdk::ruma::OwnedMxcUri::from(
        verified_req
            .uri()
            .as_str()
            .replace(VERIFIED_MEDIA_CACHE_SERVER, "VERIFIED-MEDIA.INVALID"),
    ));
    let upper_req = MediaRequestParameters {
        source: upper_reserved.clone(),
        format: MediaFormat::File,
    };
    assert_eq!(
        get_within(
            &client,
            &upper_reserved,
            None,
            10_000,
            Wanted::Picture(None),
            true,
            Duration::from_secs(5),
        )
        .await,
        Err(Refused::Failed)
    );
    assert_eq!(
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .get_media_content(&upper_req)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        before_reserved_hits,
        "reserved verified-media URIs must never trigger HTTP requests"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn encrypted_local_send_queue_echo_reads_from_store_in_get_and_save() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();

    let local_bytes = b"local-encrypted-echo-bytes".to_vec();
    let mut input = std::io::Cursor::new(local_bytes.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut sink = Vec::new();
    encryptor.read_to_end(&mut sink).unwrap();
    let keys = encryptor.finish();
    let encrypted_echo = MediaSource::Encrypted(Box::new(EncryptedFile::new(
        mxc_uri!("mxc://send-queue.localhost/enc-echo-1").to_owned(),
        keys.encryption_info,
        keys.hashes,
    )));
    client
        .media_store()
        .lock()
        .await
        .unwrap()
        .add_media_content(
            &MediaRequestParameters {
                source: encrypted_echo.clone(),
                format: MediaFormat::File,
            },
            local_bytes.clone(),
            IgnoreMediaRetentionPolicy::Yes,
        )
        .await
        .unwrap();

    assert_eq!(
        get_within(
            &client,
            &encrypted_echo,
            None,
            1024,
            Wanted::Picture(None),
            true,
            Duration::from_secs(5),
        )
        .await,
        Ok(local_bytes.clone())
    );
    assert_eq!(
        get_within(
            &client,
            &encrypted_echo,
            Some(Thumb::scale((160, 120))),
            1024,
            Wanted::Picture(None),
            true,
            Duration::from_secs(5),
        )
        .await,
        Ok(local_bytes.clone())
    );

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-enc-echo-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let saved = save_to_dir(
        &client,
        &encrypted_echo,
        dir.clone(),
        "echo.bin".to_owned(),
        None,
        1024,
        Duration::from_secs(5),
    )
    .await;
    let Ok(Saved::Path(saved)) = saved else {
        panic!("not saved");
    };
    assert_eq!(std::fs::read(&saved).unwrap(), local_bytes);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "local send-queue URIs must never trigger HTTP requests"
    );
}

fn unencrypted(address: &str) -> MediaSource {
    MediaSource::Plain(address.into())
}

/// What the SDK's store has of `source` or its thumbnail.
async fn kept(client: &Client, source: &MediaSource, thumbnail: Option<Thumb>) -> Option<Vec<u8>> {
    let request = name_in_store(source, thumbnail).unwrap();
    let store = client.media_store().lock().await.unwrap();
    store.get_media_content(&request).await.unwrap()
}

async fn keep(client: &Client, source: &MediaSource, thumbnail: Option<Thumb>, bytes: &[u8]) {
    let request = name_in_store(source, thumbnail).unwrap();
    let store = client.media_store().lock().await.unwrap();
    let policy = IgnoreMediaRetentionPolicy::Yes;
    let added = store.add_media_content(&request, bytes.to_vec(), policy);
    added.await.unwrap();
}

/// The two ways to a picture: a preview that the server makes, and the file itself; each with the
/// name [`Files`] has for it.
fn preview_and_file() -> [(Option<Thumb>, &'static str); 2] {
    [
        (Some(Thumb::scale((160, 120))), "thumbnail/pic"),
        (None, "download/pic"),
    ]
}

/// A server can answer with success and without a byte, for a preview that it is only making. That
/// was shown as "the file is damaged", and kept: the picture stayed so for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_comes_empty_is_a_failed_download_and_is_not_kept() {
    use crate::matrix::media::budget::{BROWSER_INFLIGHT_BUDGET_MIB, ByteBudget};
    use crate::matrix::media::download_for_forward;

    let files = Files::default();
    let client = files.serve().await;
    let source = unencrypted("mxc://example.org/pic");
    for (thumbnail, name) in preview_and_file() {
        files.put(name, b"");
        let got = get(&client, &source, thumbnail, 100).await;
        assert_eq!(got, Err(Refused::Failed), "{name}");
        // Once: the server knows the address, so it is not asked at the older one.
        assert_eq!(files.asked(), [name]);
        assert_eq!(kept(&client, &source, thumbnail).await, None, "{name}");

        files.put(name, b"picture");
        for asked in [vec![name], vec![]] {
            let got = get(&client, &source, thumbnail, 100).await;
            assert_eq!(got, Ok(b"picture".to_vec()), "{name}");
            assert_eq!(files.asked(), asked);
        }
    }

    // To be sent on, in the terminal and in the browser, whatever its sender says of its size.
    let source = unencrypted("mxc://example.org/other");
    files.put("download/other", b"");
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let most = Duration::from_secs(10);
    for declared in [Some(5), Some(0), None] {
        for (cap, budget) in [(None, None), (Some(100), Some(&budget))] {
            let wanted = Wanted::Picture(declared);
            let got = download_for_forward(&client, &source, wanted, cap, most, IDLE, budget).await;
            assert_eq!(got, Err(Refused::Failed), "{declared:?}, {cap:?}");
        }
    }
}

/// An empty file in the store came from such an answer: it says nothing of the one on the server,
/// and the next good answer takes its place. One that is still to be sent is nowhere but there.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_file_in_the_store_counts_as_none_and_is_replaced() {
    let files = Files::default();
    let client = files.serve().await;
    let source = unencrypted("mxc://example.org/pic");
    files.put("thumbnail/pic", b"picture");
    files.put("download/pic", b"picture");
    for (thumbnail, name) in preview_and_file() {
        keep(&client, &source, thumbnail, b"").await;
        let got = get(&client, &source, thumbnail, 100).await;
        assert_eq!(got, Ok(b"picture".to_vec()), "{name}");
        assert_eq!(files.asked(), [name]);
        let now = kept(&client, &source, thumbnail).await;
        assert_eq!(now, Some(b"picture".to_vec()), "{name}");
    }

    // The ways that read the store and put nothing into it.
    keep(&client, &source, None, b"").await;
    let outside = get_outside(&client, &source, None, 100, IDLE, 64).await;
    assert_eq!(Content::from(outside.unwrap()).to_vec(), b"picture");
    let dir = Scratch::new("in-place-of-an-empty-one");
    let (to, name) = (dir.0.clone(), "a.png".to_owned());
    let saved = save_to_dir(&client, &source, to, name, None, 100, IDLE).await;
    assert_eq!(saved, Ok(Saved::Path(dir.0.join("a.png"))));
    assert_eq!(std::fs::read(dir.0.join("a.png")).unwrap(), b"picture");
    assert_eq!(files.asked(), ["download/pic", "download/pic"]);

    let echo = unencrypted("mxc://send-queue.localhost/echo");
    keep(&client, &echo, None, b"").await;
    let wanted = Wanted::File(Some(0));
    let got = get_within(&client, &echo, None, 100, wanted, true, IDLE).await;
    assert_eq!(got, Ok(Vec::new()));
    assert!(files.asked().is_empty());
}

/// Whether a file that came without a byte came whole goes by what its sender says: he says that
/// it has some, that it has none, or nothing. By every way that a file takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_empty_failed_only_if_its_sender_says_that_it_has_content() {
    use crate::matrix::media::budget::{BROWSER_INFLIGHT_BUDGET_MIB, ByteBudget};
    use crate::matrix::media::download_for_forward;

    let files = Files::default();
    files.put("download/file", b"");
    let client = files.serve().await;
    let source = unencrypted("mxc://example.org/file");
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    for (declared, whole) in [(Some(5), false), (Some(0), true), (None, true)] {
        let expected = if whole {
            Ok(Vec::new())
        } else {
            Err(Refused::Failed)
        };
        let wanted = Wanted::File(declared);
        let got = get_within(&client, &source, None, 100, wanted, true, IDLE).await;
        assert_eq!(got, expected, "into memory, {declared:?}");

        let outside = get_outside(&client, &source, declared, 100, IDLE, 64).await;
        let outside = outside.map(|got| Content::from(got).to_vec());
        assert_eq!(outside, expected, "out of memory, {declared:?}");

        let dir = Scratch::new("came-empty");
        let (to, name) = (dir.0.clone(), "a.txt".to_owned());
        let saved = save_to_dir(&client, &source, to, name, declared, 100, IDLE).await;
        let file = dir.0.join("a.txt");
        if whole {
            assert_eq!(std::fs::read(&file).unwrap(), b"", "{declared:?}");
            assert_eq!(saved, Ok(Saved::Empty(file)), "{declared:?}");
        } else {
            assert_eq!(saved, Err("the download failed".to_owned()));
            let left = std::fs::read_dir(&dir.0).unwrap().count();
            assert_eq!(left, 0, "something was left in the folder");
        }

        // To be sent on, in the terminal and in the browser.
        let most = Duration::from_secs(10);
        for (cap, budget) in [(None, None), (Some(100), Some(&budget))] {
            let got = download_for_forward(
                &client,
                &source,
                Wanted::File(declared),
                cap,
                most,
                IDLE,
                budget,
            )
            .await;
            assert_eq!(got, expected, "to be sent on, {declared:?}, {cap:?}");
        }
        assert_eq!(kept(&client, &source, None).await, None, "{declared:?}");
        assert_eq!(files.asked(), ["download/file"; 5], "{declared:?}");
    }
}

/// Of an encrypted file the check sum says whether all of it came, whatever its sender says of its
/// size: one without content is whole, and an answer without any is not another file.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_encrypted_file_is_whole_if_its_check_sum_fits() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let files = Files::default();
    files.put("download/secret", b"");
    let client = files.serve().await;
    let encrypted = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain.to_vec());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        encryptor.read_to_end(&mut Vec::new()).unwrap();
        let keys = encryptor.finish();
        let uri = <&MxcUri>::from("mxc://example.org/secret").to_owned();
        let file = EncryptedFile::new(uri, keys.encryption_info, keys.hashes);
        MediaSource::Encrypted(Box::new(file))
    };
    for (plain, expected) in [
        (b"".as_slice(), Ok(Vec::new())),
        (b"hello".as_slice(), Err(Refused::Failed)),
    ] {
        let source = encrypted(plain);
        let wanted = Wanted::File(Some(5));
        let got = get_within(&client, &source, None, 100, wanted, false, IDLE).await;
        assert_eq!(got, expected, "{} bytes", plain.len());
        let outside = get_outside(&client, &source, Some(5), 100, IDLE, 64).await;
        let outside = outside.map(|got| Content::from(got).to_vec());
        assert_eq!(outside, expected, "{} bytes", plain.len());
    }
}

/// The store does not keep a picture that is damaged, since the server's may be whole. It keeps
/// what is no picture to us but came as it is, what is known to be as it was sent, and what is
/// still to be sent and nowhere else.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_damaged_picture_goes_from_the_store() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let client = Files::default().serve().await;
    let remote = unencrypted("mxc://example.org/pic");
    let to_send = unencrypted("mxc://send-queue.localhost/pic");
    let mut input = std::io::Cursor::new(b"half a picture".to_vec());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    encryptor.read_to_end(&mut Vec::new()).unwrap();
    let keys = encryptor.finish();
    let uri = <&MxcUri>::from("mxc://example.org/secret").to_owned();
    let checked = EncryptedFile::new(uri, keys.encryption_info, keys.hashes);
    let checked = MediaSource::Encrypted(Box::new(checked));

    let damaged = || Err(images::DAMAGED.to_owned());
    let unknown = || Err("not a picture this app can read".to_owned());
    let failed = || Err("could not be loaded".to_owned());
    for (source, made, stays) in [
        (&remote, damaged(), false),
        (&remote, unknown(), true),
        (&remote, failed(), true),
        (&remote, Ok(()), true),
        (&checked, damaged(), true),
        (&to_send, damaged(), true),
    ] {
        for (thumbnail, name) in preview_and_file() {
            keep(&client, source, thumbnail, b"half a picture").await;
            let told = drawn(&client, source, thumbnail, made.clone()).await;
            assert_eq!(told, made, "what was made of it is handed on");
            let is_kept = kept(&client, source, thumbnail).await.is_some();
            assert_eq!(is_kept, stays, "{name}: {made:?}");
        }
    }
    // Only the preview is damaged: the file itself is another one.
    let preview = Some(Thumb::scale((160, 120)));
    keep(&client, &remote, preview, b"half a picture").await;
    keep(&client, &remote, None, b"a picture").await;
    let _ = drawn(&client, &remote, preview, damaged()).await;
    assert_eq!(kept(&client, &remote, preview).await, None);
    assert_eq!(kept(&client, &remote, None).await.unwrap(), b"a picture");
}
