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
    NATIVE_CACHE_MAX_BYTES, VERIFIED_MEDIA_CACHE_SERVER, cacheable, fetch_encrypted, get,
    get_outside, get_with_cache, get_within, verified_media_cache_request,
};
use crate::files::Content;
use crate::matrix::media::http::Thumb;
use crate::matrix::media::save::save_to_dir;
use crate::matrix::media::tests::{serve, serve_with};
use crate::matrix::media::{IDLE, Refused};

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
        get_outside(&client, &source, limit, Duration::from_millis(400), 64)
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
            get_outside(&client, &source, limit, IDLE, 64)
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
        None,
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
        10_000,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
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
            None,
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
        None,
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
        None,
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
        None,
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
        10_000,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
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
            None,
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
        None,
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
        None,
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
            None,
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
            None,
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
            None,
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
            None,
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
        1024,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), local_bytes);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "local send-queue URIs must never trigger HTTP requests"
    );
}
