use matrix_sdk::attachment::AttachmentConfig;
use matrix_sdk::config::SyncSettings;

use super::*;
use crate::matrix::{MatrixCmd, spawn};
use crate::model::ImageSource;
use crate::paths::Paths;

/// A web server for one test: answers by the last part of the path.
/// `sent` counts the body bytes it managed to write for `/endless`.
async fn serve(sent: Arc<std::sync::atomic::AtomicU64>) -> Client {
    serve_with(sent, Vec::new()).await
}

/// Like [`serve`]; `/secret` answers with `secret`, `/tampered` with a damaged copy.
async fn serve_with(sent: Arc<std::sync::atomic::AtomicU64>, secret: Vec<u8>) -> Client {
    serve_on(sent, secret, None).await
}

/// Like [`serve_with`], for a client whose requests have `config` (its timeout).
/// `/drip` sends 40 KiB, 8 KiB every 600 ms; `/trickle` 40 bytes, one every 100 ms;
/// `/stall` sends its head and 10 bytes of 4 KiB, then nothing, with the connection
/// kept open.
async fn serve_on(
    sent: Arc<std::sync::atomic::AtomicU64>,
    secret: Vec<u8>,
    config: Option<matrix_sdk::config::RequestConfig>,
) -> Client {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let sent = sent.clone();
            let secret = secret.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("");
                let path = path.split('?').next().unwrap_or("").to_owned();
                let with_token = request.to_lowercase().contains("authorization: bearer");
                let head = |status: &str, extra: &str| {
                    format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\r\n")
                };
                if path.ends_with("/small") {
                    let _ = socket
                        .write_all(head("200 OK", "Content-Length: 5\r\n").as_bytes())
                        .await;
                    let _ = socket.write_all(b"hello").await;
                } else if path.ends_with("/secret") || path.ends_with("/tampered") {
                    let mut body = secret;
                    if path.ends_with("/tampered") {
                        body[7] ^= 1;
                    }
                    let extra = format!("Content-Length: {}\r\n", body.len());
                    let _ = socket.write_all(head("200 OK", &extra).as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                } else if path.ends_with("/old") && path.contains("/media/v3/") {
                    // Only at the address of a server without authenticated media.
                    let _ = socket
                        .write_all(head("200 OK", "Content-Length: 3\r\n").as_bytes())
                        .await;
                    let _ = socket.write_all(b"old").await;
                } else if path.ends_with("/drip") {
                    let extra = "Content-Length: 40960\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    for _ in 0..5 {
                        if socket.write_all(&[b'd'; 8192]).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(600)).await;
                    }
                } else if path.ends_with("/pause") {
                    // The first piece at once, the second after 0.2 s, the third
                    // after 1.7 s.
                    let extra = "Content-Length: 24576\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    for wait in [0, 200, 1500] {
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        if socket.write_all(&[b'p'; 8192]).await.is_err() {
                            return;
                        }
                    }
                } else if path.ends_with("/trickle") {
                    let extra = "Content-Length: 40\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    for _ in 0..40 {
                        if socket.write_all(b"t").await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                } else if path.ends_with("/stall") {
                    let extra = "Content-Length: 4096\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    let _ = socket.write_all(b"0123456789").await;
                    std::future::pending::<()>().await;
                } else if path.ends_with("/declared") {
                    // Says how large it is; the body must never be asked for.
                    let extra = "Content-Length: 999999999\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                } else if path.ends_with("/endless") {
                    // Does not say, and goes on for 256 MB if allowed to.
                    let extra = "Transfer-Encoding: chunked\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    let block = vec![b'x'; 64 * 1024];
                    for _ in 0..4096 {
                        let framed = [b"10000\r\n", block.as_slice(), b"\r\n"].concat();
                        if socket.write_all(&framed).await.is_err() {
                            return;
                        }
                        sent.fetch_add(block.len() as u64, Ordering::SeqCst);
                    }
                } else if path.ends_with("/token") {
                    let status = if with_token {
                        "200 OK"
                    } else {
                        "403 Forbidden"
                    };
                    let extra = "Content-Length: 0\r\n";
                    let _ = socket.write_all(head(status, extra).as_bytes()).await;
                } else {
                    let extra = "Content-Length: 0\r\n";
                    let _ = socket
                        .write_all(head("404 Not Found", extra).as_bytes())
                        .await;
                }
            });
        }
    });
    let mut builder = Client::builder().homeserver_url(format!("http://{address}"));
    if let Some(config) = config {
        builder = builder.request_config(config);
    }
    builder.build().await.unwrap()
}

/// A download that is slow but steady is not cut off by the client's timeout for
/// API requests (30 s in the app, 2 s here: it used to apply to the whole body), and
/// one that stalls ends after the idle limit, not after any total.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_download_goes_on_and_a_stalled_one_ends_when_idle() {
    const LIMIT: u64 = 1024 * 1024;
    let config = matrix_sdk::config::RequestConfig::new().timeout(Duration::from_secs(2));
    let client = serve_on(Arc::default(), Vec::new(), Some(config)).await;
    let url = |name: &str| client.homeserver().join(name).unwrap();

    // Over several idle times, each with progress.
    let began = crate::time::Instant::now();
    let slow = bounded_get_idle(
        &client,
        url("drip"),
        false,
        LIMIT,
        None,
        Duration::from_secs(1),
    )
    .await;
    assert_eq!(slow, Ok(Some(vec![b'd'; 40960])));
    // Longer than the client's timeout allows.
    assert!(
        began.elapsed() > Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );

    let began = crate::time::Instant::now();
    let stalled = bounded_get_idle(
        &client,
        url("stall"),
        false,
        LIMIT,
        None,
        Duration::from_millis(400),
    )
    .await;
    assert_eq!(stalled, Err(Refused::Failed));
    let took = began.elapsed();
    assert!(
        took < Duration::from_millis(1500),
        "a stalled download ends when idle, not at the client's timeout: {took:?}"
    );
}

/// A download that brings a byte now and then is given up like one that brings
/// nothing: progress is counted in [`PROGRESS`] bytes, not in pieces. Before, each
/// piece put the end off again, and a server could hold a download for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_brings_a_byte_now_and_then_is_given_up_when_idle() {
    let client = serve_on(Arc::default(), Vec::new(), None).await;
    let url = client.homeserver().join("trickle").unwrap();
    let began = crate::time::Instant::now();
    let trickled =
        bounded_get_idle(&client, url, false, 1024, None, Duration::from_millis(400)).await;
    assert_eq!(trickled, Err(Refused::Failed));
    let took = began.elapsed();
    assert!(took < Duration::from_millis(1500), "{took:?}");
}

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

/// An encrypted file is saved and played only with its check sum, and says what it
/// says today when that does not fit.
#[tokio::test(flavor = "multi_thread")]
async fn a_tampered_file_is_neither_saved_nor_played_in_the_browser() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let plain: Vec<u8> = (0..DECRYPT_CHUNK + 500).map(|n| (n % 251) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let size = secret.len() as u64;
    let client = serve_with(Arc::default(), secret).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, tx);
    let file = |name: &str| Attachment {
        key: name.to_owned(),
        name: "clip.mp4".to_owned(),
        kind: crate::model::MediaKind::Video,
        source: Box::new(MediaSource::Encrypted(Box::new(EncryptedFile::new(
            format!("mxc://example.org/{name}").into(),
            keys.encryption_info.clone(),
            keys.hashes.clone(),
        )))),
        size: Some(size),
        mime: Some("video/mp4".to_owned()),
        audio: None,
        gif_loop: false,
    };
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };

    for (name, comes) in [("secret", true), ("tampered", false)] {
        media.save(file(name), SaveTo::Download, false, None);
        let MatrixEvent::FileSaved { result, .. } = next().await else {
            panic!("not the answer to a save");
        };
        media.fetch_video(7, file(name), files::LARGE_FILE);
        let MatrixEvent::VideoFetched { result: video, .. } = next().await else {
            panic!("not the answer to a video");
        };
        if comes {
            let Ok(Saved::Bytes { data, .. }) = result else {
                panic!("expected Saved::Bytes, got {result:?}");
            };
            assert!(matches!(data, Content::Held(_)));
            assert!(data.to_vec() == plain);
            assert!(video.unwrap().to_vec() == plain);
        } else {
            assert_eq!(result, Err("the download failed".to_owned()));
            assert_eq!(video, Err(crate::video::FetchError::Failed));
        }
    }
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

/// A download is of the page's own origin, so its type goes by the app's rules and not
/// by the sender's word, however it came: a page or a drawing with a script in it is
/// bytes to save.
#[test]
fn a_file_that_says_it_is_a_page_gets_no_type_a_browser_would_run() {
    let page = b"<html><script>alert(1)</script></html>".to_vec();
    let drawing = b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>".to_vec();
    // JPEG magic and nothing behind it.
    let no_photo = [&[0xff, 0xd8, 0xff][..], &page].concat();
    for says in [
        "text/html",
        "image/svg+xml",
        "application/xhtml+xml",
        "audio/html",
        "TEXT/HTML; charset=utf-8",
    ] {
        for (name, bytes) in [
            ("invoice.html", &page),
            ("invoice.htm", &page),
            ("drawing.svg", &drawing),
            ("photo", &no_photo),
            ("photo.html", &no_photo),
            // By these names nothing is known: they read as text, and are called that,
            // or bytes if the sender calls them a sound of that kind.
            ("invoice", &page),
            ("invoice.xhtml", &page),
        ] {
            let as_text = matches!(name, "invoice" | "invoice.xhtml") && says != "audio/html";
            let expected = if as_text {
                "text/plain"
            } else {
                "application/octet-stream"
            };
            for downloaded in [
                Downloaded::Kept(bytes.clone()),
                Downloaded::Checked(Checked::of(bytes)),
            ] {
                let Ok(Saved::Bytes { mime, .. }) =
                    to_download(name, Some(says), downloaded, files::LARGE_FILE)
                else {
                    panic!("not a download");
                };
                assert_eq!(mime, expected, "{name} says {says}");
            }
        }
    }
}

/// A photo's header can lie behind hundreds of kilobytes of what the camera wrote, and
/// what looks like text at first can be anything: the type of a file that came in
/// pieces is the one its bytes give.
#[tokio::test(flavor = "multi_thread")]
async fn the_type_of_a_download_goes_by_more_than_its_first_bytes() {
    let mut photo = Vec::new();
    images::demo_picture(8, 8)
        .write_to(
            &mut std::io::Cursor::new(&mut photo),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    // Behind the start of the image: segments of 60 kB for the app that made it.
    let mut segment = vec![0xff, 0xef, 0xea, 0x60];
    segment.resize(2 + 60_000, b'x');
    let padding = segment.repeat(5);
    photo.splice(2..2, padding);
    let mut binary = vec![b'a'; 5000];
    binary.push(0);

    for (bytes, expected) in [(photo, "image/jpeg"), (binary, "application/octet-stream")] {
        assert_eq!(crate::upload::download_mime("IMG", &bytes, None), expected);
        let client = serve_with(Arc::default(), bytes.clone()).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, tx);
        let file = Attachment {
            key: "file".to_owned(),
            name: "IMG".to_owned(),
            kind: crate::model::MediaKind::File,
            source: Box::new(MediaSource::Plain("mxc://example.org/secret".into())),
            size: None,
            mime: Some("text/html".to_owned()),
            audio: None,
            gif_loop: false,
        };
        media.save(file, SaveTo::Download, false, None);
        let event = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap();
        let Some(MatrixEvent::FileSaved {
            result: Ok(Saved::Bytes { mime, data, .. }),
            ..
        }) = event
        else {
            panic!("not a download");
        };
        assert_eq!(mime, expected);
        assert!(data.to_vec() == bytes);
    }
}

/// The time the writer takes (a slow disk) is not the network's idling: a download
/// that waited on its writer for longer than the idle time goes on. Before, the end
/// was set when the bytes came, and had passed when the disk took them.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_waits_on_a_slow_disk_is_not_given_up_as_idle() {
    let client = serve_on(Arc::default(), Vec::new(), None).await;
    let url = client.homeserver().join("pause").unwrap();
    // Counted from when the second piece came (0.2 s), the end passes (1.2 s) before
    // the third comes (1.7 s); counted from when the disk took it (1.4 s), it does not
    // (2.4 s). At least half a second lies between any two of these that count.
    let idle = Duration::from_secs(1);
    let response = open_get(&client, url, false, 1 << 20, idle)
        .await
        .unwrap()
        .unwrap();
    let (pieces, mut received) = tokio::sync::mpsc::channel(1);
    let disk = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1400)).await;
        let mut written = 0;
        while let Some(piece) = received.recv().await {
            if let Piece::Bytes(bytes) = piece {
                written += bytes.len();
            }
        }
        written
    });
    let streamed = stream_pieces(response, 1 << 20, idle, &pieces).await;
    drop(pieces);
    assert_eq!(streamed, Ok(()), "given up while the disk was slow");
    assert_eq!(disk.await.unwrap(), 3 * 8192);
}

/// Empty pieces, and pieces short of [`PROGRESS`] together, leave the end where it
/// was; enough bytes, in pieces of any size, put it off by the idle time.
#[test]
fn only_real_progress_puts_off_giving_a_download_up() {
    let idle = Duration::from_secs(30);
    let mut progress = Progress::new(idle);
    let first = progress.deadline();
    let at = |seconds: u64| first + Duration::from_secs(seconds);
    for n in 0..100 {
        progress.came(0, at(n));
    }
    assert_eq!(progress.deadline(), first);
    for n in 1..PROGRESS {
        progress.came(1, at(n % 29));
    }
    assert_eq!(progress.deadline(), first);
    progress.came(1, at(10));
    assert_eq!(progress.deadline(), at(10) + idle);
    progress.came(PROGRESS as usize, at(20));
    assert_eq!(progress.deadline(), at(20) + idle);
}

/// What could not be written (a full disk) is told as such, plain or encrypted, not
/// as a download that failed; a download that ended early still is one.
#[test]
fn a_file_that_could_not_be_written_says_why() {
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    struct Full;
    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                "the disk is full",
            ))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let pieces = |bytes: Vec<u8>, end: bool| {
        let (sender, received) = tokio::sync::mpsc::channel(4);
        sender
            .try_send(Piece::Bytes(matrix_sdk::bytes::Bytes::from(bytes)))
            .unwrap();
        if end {
            sender.try_send(Piece::End).unwrap();
        }
        Pieces::new(received)
    };
    let plain = vec![7u8; 100_000];
    let written = copy_pieces(&mut pieces(plain.clone(), true), None, &mut Full, 1 << 20);
    assert_eq!(written, Err("the disk is full".to_owned()));

    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let info = encryptor.finish();
    let written = copy_pieces(&mut pieces(secret, true), Some(info), &mut Full, 1 << 20);
    assert_eq!(written, Err("the disk is full".to_owned()));

    let mut kept = Vec::new();
    let early = copy_pieces(&mut pieces(plain, false), None, &mut kept, 1 << 20);
    assert_eq!(early, Err("the download failed".to_owned()));
}

/// A save that was given up while its writer still worked keeps nothing, where the
/// writer named the file after the user had been told the save failed.
#[test]
fn a_save_given_up_while_it_is_written_keeps_nothing() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-given-up-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let (sender, received) = tokio::sync::mpsc::channel(4);
    sender
        .try_send(Piece::Bytes(matrix_sdk::bytes::Bytes::from_static(
            b"hello",
        )))
        .unwrap();
    sender.try_send(Piece::End).unwrap();
    let given_up = std::sync::atomic::AtomicBool::new(true);
    let written = write_pieces(
        Pieces::new(received),
        None,
        &dir,
        "note.txt",
        1000,
        &given_up,
    );
    assert_eq!(written, Err("the download was given up".to_owned()));
    let left = std::fs::read_dir(&dir).map_or(0, Iterator::count);
    assert_eq!(left, 0, "nothing stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder that cannot be written in is told at once, also while the server is slow
/// to send anything: the download used to wait for its next piece (or for the idle
/// time) before it noticed the writer had stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_cannot_be_written_in_is_told_at_once() {
    let client = serve_on(Arc::default(), Vec::new(), None).await;
    let base = std::env::temp_dir().join(format!(
        "matrix-rat-not-a-folder-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    // A file where a folder should be: no one may make a folder in it, not even root.
    std::fs::write(&base, b"").unwrap();
    let source = MediaSource::Plain(<&MxcUri>::from("mxc://example.org/stall").to_owned());
    let began = crate::time::Instant::now();
    let saved = save_to_dir(
        &client,
        &source,
        base.join("downloads"),
        "stall.bin".to_owned(),
        1_000_000,
        Duration::from_secs(10),
    )
    .await;
    let took = began.elapsed();
    let _ = std::fs::remove_file(&base);
    let why = saved.unwrap_err();
    assert_ne!(why, "the download failed");
    assert!(took < Duration::from_secs(2), "{took:?}");
}

/// A file saved into a folder comes piece by piece and is written as it comes:
/// one that goes on and on stops at the cap, one that stalls is given up when idle,
/// an encrypted one is decrypted on the way and kept only if its hash holds, and none
/// of those that failed leaves anything in the folder. Before, the SDK read the whole
/// file into memory, without a cap, and a stall held the save for 30 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_saved_into_a_folder_is_capped_checked_and_given_up_when_it_stalls() {
    use std::sync::atomic::{AtomicU64, Ordering};

    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    // Larger than one piece of the body.
    let plain: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let sent = Arc::new(AtomicU64::new(0));
    let client = serve_with(sent.clone(), secret).await;
    let plain_file = |name: &str| MediaSource::Plain(<&MxcUri>::from(name).to_owned());
    let encrypted = |name: &str| {
        let uri = <&MxcUri>::from(name).to_owned();
        let file = EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
        MediaSource::Encrypted(Box::new(file))
    };
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-save-dir-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let idle = Duration::from_millis(400);
    let save = |source: MediaSource, name: &str, limit: u64| {
        let client = client.clone();
        let dir = dir.clone();
        let name = name.to_owned();
        async move { save_to_dir(&client, &source, dir, name, limit, idle).await }
    };

    let small = save(plain_file("mxc://example.org/small"), "note.txt", 1000).await;
    assert_eq!(small, Ok(dir.join("note.txt")));
    assert_eq!(std::fs::read(dir.join("note.txt")).unwrap(), b"hello");

    let secret = save(encrypted("mxc://example.org/secret"), "data.bin", 1_000_000).await;
    assert_eq!(secret, Ok(dir.join("data.bin")));
    assert_eq!(std::fs::read(dir.join("data.bin")).unwrap(), plain);

    let tampered = save(
        encrypted("mxc://example.org/tampered"),
        "bad.bin",
        1_000_000,
    )
    .await;
    assert_eq!(tampered, Err("the download failed".to_owned()));

    // Goes on for 256 MB if allowed to.
    let endless = save(
        plain_file("mxc://example.org/endless"),
        "big.bin",
        1_000_000,
    )
    .await;
    let endless = endless.unwrap_err();
    assert!(endless.starts_with("big.bin is too large"), "{endless}");
    assert!(sent.load(Ordering::SeqCst) < 64 * 1024 * 1024);

    // Says it is 1 GB: refused before the body.
    let declared = save(
        plain_file("mxc://example.org/declared"),
        "huge.bin",
        1_000_000,
    )
    .await;
    let declared = declared.unwrap_err();
    assert!(
        declared.starts_with("huge.bin is too large: 1"),
        "{declared}"
    );

    let began = crate::time::Instant::now();
    let stalled = save(
        plain_file("mxc://example.org/stall"),
        "stall.bin",
        1_000_000,
    )
    .await;
    assert_eq!(stalled, Err("the download failed".to_owned()));
    assert!(began.elapsed() < Duration::from_millis(1500));

    // Nothing of those that failed stays, not even a hidden partial file.
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["data.bin", "note.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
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

/// Fault proxy, media: through a proxy in front of a real homeserver that drips,
/// cuts or stalls a file's answer, a slow download goes on past the client's timeout,
/// a cut one fails, and a stalled one ends when idle.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn chaos_media_that_drips_is_cut_or_stalls() {
    use crate::matrix::chaos::{Fault, Proxy, Rule};

    async fn log_in(url: &str, config: Option<matrix_sdk::config::RequestConfig>) -> Client {
        let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let mut builder = Client::builder().homeserver_url(url);
        if let Some(config) = config {
            builder = builder.request_config(config);
        }
        let client = builder.build().await.unwrap();
        client
            .matrix_auth()
            .login_username(&user, &password)
            .initial_device_display_name("matrix-rat chaos media test")
            .send()
            .await
            .unwrap();
        client
    }

    const LIMIT: u64 = 1024 * 1024;
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let direct = log_in(&homeserver, None).await;
    let data: Vec<u8> = (0..256 * 1024u32).map(|n| (n % 251) as u8).collect();
    let uri = direct
        .media()
        .upload(&mime::APPLICATION_OCTET_STREAM, data.clone(), None)
        .await
        .unwrap()
        .content_uri;
    let proxy = Proxy::start(&homeserver).await;
    let config = matrix_sdk::config::RequestConfig::new().timeout(Duration::from_secs(2));
    let client = log_in(&proxy.url, Some(config)).await;
    let url = || media_url(&client, &uri, None, true).unwrap();

    // 256 KiB at 64 KiB a second: four seconds, twice the client's timeout.
    proxy.add(
        Rule::on(
            "/download/",
            Fault::Drip {
                bytes_per_s: 64 * 1024,
            },
        )
        .times(1),
    );
    let began = crate::time::Instant::now();
    let slow =
        bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
    assert_eq!(slow, Ok(Some(data.clone())));
    assert!(began.elapsed() > Duration::from_secs(2));

    proxy.clear();
    proxy.add(Rule::on("/download/", Fault::Truncate { at: 1000 }).times(1));
    let cut = bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
    assert_eq!(cut, Err(Refused::Failed));

    proxy.clear();
    proxy.add(Rule::on("/download/", Fault::Stall { after_head: true }).times(1));
    let began = crate::time::Instant::now();
    let stalled =
        bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(1)).await;
    assert_eq!(stalled, Err(Refused::Failed));
    assert!(began.elapsed() < Duration::from_secs(5));

    // And untouched, all of it.
    proxy.clear();
    let whole =
        bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
    assert_eq!(whole, Ok(Some(data)));
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_stop_at_the_byte_limit() {
    use std::sync::atomic::{AtomicU64, Ordering};
    const LIMIT: u64 = 1024 * 1024;
    let sent = Arc::new(AtomicU64::new(0));
    let client = serve(sent.clone()).await;
    let url = |name: &str| client.homeserver().join(name).unwrap();

    let small = bounded_get(&client, url("small"), false, LIMIT, None).await;
    assert_eq!(small, Ok(Some(b"hello".to_vec())));
    // Exactly at the limit is fine, one byte less of a limit is not.
    assert!(
        bounded_get(&client, url("small"), false, 5, None)
            .await
            .is_ok()
    );
    let tight = bounded_get(&client, url("small"), false, 4, None).await;
    assert_eq!(tight, Err(Refused::TooLarge(Some(5))));

    // A stated size above the limit is refused before the body.
    let declared = bounded_get(&client, url("declared"), false, LIMIT, None).await;
    assert_eq!(declared, Err(Refused::TooLarge(Some(999_999_999))));

    // No stated size: given up as soon as the limit is passed. The server was
    // ready to send 256 MB; it got rid of little more than the limit plus what
    // fits into the buffers of the connection.
    let endless = bounded_get(&client, url("endless"), false, LIMIT, None).await;
    assert_eq!(endless, Err(Refused::TooLarge(None)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = sent.load(Ordering::SeqCst);
    assert!((LIMIT..32 * LIMIT).contains(&sent), "{sent}");

    // An address the server does not know: try the older one, or give up.
    assert_eq!(
        bounded_get(&client, url("x"), true, LIMIT, None).await,
        Ok(None)
    );
    let missing = bounded_get(&client, url("x"), false, LIMIT, None).await;
    assert_eq!(missing, Err(Refused::Failed));
    // Not logged in, so there is no token to send.
    let denied = bounded_get(&client, url("token"), true, LIMIT, None).await;
    assert_eq!(denied, Err(Refused::Failed));

    assert_eq!(
        Refused::TooLarge(Some(34_000_000)).reason(),
        "too large to show (34 MB)"
    );
    assert_eq!(
        Refused::TooLarge(None).reason(),
        "too large to show (over 20 MB)"
    );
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

#[tokio::test(flavor = "multi_thread")]
async fn decrypt_media_handles_empty_multichunk_and_tampered() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypt = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain);
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut ciphertext = Vec::new();
        encryptor.read_to_end(&mut ciphertext).unwrap();
        let keys = encryptor.finish();
        let file = EncryptedFile::new(
            mxc_uri!("mxc://example.org/blob").to_owned(),
            keys.encryption_info,
            keys.hashes,
        );
        (ciphertext, file)
    };

    for len in [
        0usize,
        1,
        15,
        16,
        17,
        DECRYPT_CHUNK - 1,
        DECRYPT_CHUNK,
        DECRYPT_CHUNK + 123,
        DECRYPT_CHUNK * 2 + 37,
    ] {
        let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let (ciphertext, file) = encrypt(&plain);
        let in_place = ciphertext.clone();
        let orig_ptr = in_place.as_ptr();
        let decrypted = decrypt_media(in_place, MediaEncryptionInfo::from(file.clone()))
            .await
            .unwrap_or_else(|err| panic!("round-trip failed for len={len}: {err:?}"));
        assert_eq!(decrypted, plain, "round-trip mismatch for len={len}");
        if len > 0 {
            // Zero-copy in-place decryption reuses the exact ciphertext allocation.
            assert_eq!(
                decrypted.as_ptr(),
                orig_ptr,
                "decrypt_media reallocated instead of decrypting in place for len={len}"
            );
        }
        if !ciphertext.is_empty() {
            for idx in [0, ciphertext.len() / 2, ciphertext.len() - 1] {
                let mut tampered = ciphertext.clone();
                tampered[idx] ^= 0x01;
                assert_eq!(
                    decrypt_media(tampered, MediaEncryptionInfo::from(file.clone())).await,
                    Err(Refused::Failed),
                    "tampered ciphertext accepted for len={len} at idx={idx}"
                );
            }
        }
    }
}

#[test]
fn decrypt_to_writer_streams_enforces_limit_and_verifies_hash() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypt = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain);
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut ciphertext = Vec::new();
        encryptor.read_to_end(&mut ciphertext).unwrap();
        let keys = encryptor.finish();
        let file = EncryptedFile::new(
            mxc_uri!("mxc://example.org/stream").to_owned(),
            keys.encryption_info,
            keys.hashes,
        );
        (ciphertext, file)
    };

    // Empty and multi-64KiB-chunk payloads stream cleanly.
    for len in [0usize, 17, 64 * 1024, 64 * 1024 * 2 + 99] {
        let plain: Vec<u8> = (0..len).map(|i| ((i * 7) % 251) as u8).collect();
        let (ciphertext, file) = encrypt(&plain);
        let mut out = Vec::new();
        let written = decrypt_to_writer(
            &mut std::io::Cursor::new(&ciphertext),
            &mut out,
            MediaEncryptionInfo::from(file.clone()),
            len as u64,
        )
        .unwrap();
        assert_eq!(written, len as u64);
        assert_eq!(out, plain);

        if len > 0 {
            // One byte over max_bytes is refused immediately.
            let mut truncated = Vec::new();
            assert_eq!(
                decrypt_to_writer(
                    &mut std::io::Cursor::new(&ciphertext),
                    &mut truncated,
                    MediaEncryptionInfo::from(file.clone()),
                    (len - 1) as u64,
                ),
                Err(Refused::TooLarge(None))
            );
            // Tampered payload fails SHA-256 verification at EOF.
            let mut bad = ciphertext;
            bad[len / 2] ^= 0x80;
            let mut sink = Vec::new();
            assert_eq!(
                decrypt_to_writer(
                    &mut std::io::Cursor::new(&bad),
                    &mut sink,
                    MediaEncryptionInfo::from(file),
                    len as u64,
                ),
                Err(Refused::Failed)
            );
        }
    }
}

#[test]
fn grow_bounded_caps_capacity_at_limit_and_refuses_overflow() {
    const LIMIT: u64 = 1_000_000;
    let mut buf = Vec::new();
    let chunk = [0xABu8; 64 * 1024];
    while (buf.len() as u64) + (chunk.len() as u64) <= LIMIT {
        grow_bounded(&mut buf, chunk.len(), LIMIT).unwrap();
        buf.extend_from_slice(&chunk);
        assert!(
            buf.capacity() as u64 <= LIMIT,
            "capacity {} exceeded limit {LIMIT}",
            buf.capacity()
        );
    }
    let remaining = (LIMIT as usize) - buf.len();
    grow_bounded(&mut buf, remaining, LIMIT).unwrap();
    buf.extend_from_slice(&chunk[..remaining]);
    assert_eq!(buf.len() as u64, LIMIT);
    assert_eq!(buf.capacity() as u64, LIMIT);

    // One more byte refuses cleanly without reallocating.
    assert_eq!(
        grow_bounded(&mut buf, 1, LIMIT),
        Err(Refused::TooLarge(None))
    );
    assert_eq!(buf.capacity() as u64, LIMIT);
}

#[test]
fn grow_bounded_steps_linearly_past_threshold_for_large_no_content_length_streams() {
    const LIMIT: u64 = 100_000_000;
    let mut buf = Vec::new();
    let chunk_len = 64 * 1024;
    let mut prev_cap = 0usize;
    let mut total = 0usize;
    while (total + chunk_len) as u64 <= LIMIT {
        grow_bounded(&mut buf, chunk_len, LIMIT).unwrap();
        let cap = buf.capacity();
        if cap != prev_cap {
            assert!(cap as u64 <= LIMIT);
            if prev_cap >= LINEAR_GROW_THRESHOLD {
                // Past 16 MiB, capacity steps by at most LINEAR_GROW_STEP (8 MiB),
                // never doubling (e.g. 64 MiB -> 96/128 MiB).
                assert!(
                    cap - prev_cap <= LINEAR_GROW_STEP,
                    "step from {prev_cap} to {cap} exceeded LINEAR_GROW_STEP ({LINEAR_GROW_STEP})"
                );
            }
            prev_cap = cap;
        }
        // Advance len without touching memory in a fast loop by pushing zeroed chunks.
        buf.resize(total + chunk_len, 0);
        total += chunk_len;
    }
    assert!(buf.capacity() as u64 <= LIMIT);
}

#[test]
fn budget_reservation_uses_declared_size_with_slack_and_cap_fallback() {
    let mib = ByteBudget::MIB;
    // 15 KiB voice note reserves declared + 1 MiB slack (2 MiB permits) identically as
    // both reservation and transfer ceiling.
    assert_eq!(
        budget_reservation(Some(15_000), audio::MAX_FILE),
        (15_000 + mib, 15_000 + mib)
    );
    // Exact MiB multiple gets a full 1 MiB of slack (downloads N3).
    assert_eq!(
        budget_reservation(Some(mib), audio::MAX_FILE),
        (2 * mib, 2 * mib)
    );
    // 16 MiB file gets declared / 8 = 2 MiB of slack.
    assert_eq!(
        budget_reservation(Some(16 * mib), audio::MAX_FILE),
        (18 * mib, 18 * mib)
    );
    // Declared larger than cap clamps to cap.
    assert_eq!(
        budget_reservation(Some(200_000_000), MAX_DOWNLOAD),
        (MAX_DOWNLOAD, MAX_DOWNLOAD)
    );
    // Unknown size falls back to cap.
    assert_eq!(
        budget_reservation(None, MAX_DOWNLOAD),
        (MAX_DOWNLOAD, MAX_DOWNLOAD)
    );
    assert_eq!(
        budget_reservation(None, audio::MAX_FILE),
        (audio::MAX_FILE, audio::MAX_FILE)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn small_voice_note_acquires_budget_alongside_four_max_size_pictures() {
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let mut photos = Vec::new();
    for _ in 0..4 {
        photos.push(budget.acquire(MAX_DOWNLOAD).await.unwrap());
    }
    // 80 MiB held by 4 max-size pictures; a 15 KiB voice note reserves only 2 MiB (+1 MiB
    // cache copy = 3 MiB), well below audio::MAX_FILE (96 MiB).
    let (voice_reserve, voice_limit) = budget_reservation(Some(15_000), audio::MAX_FILE);
    let voice_reserve = voice_reserve + cache_copy_allowance(true, voice_limit);
    assert_eq!(budget.permits_for(voice_reserve), 3);
    let voice = tokio::time::timeout(Duration::from_secs(1), budget.acquire(voice_reserve))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(budget.available_permits(), 128 - 80 - 3);
    drop(voice);
    drop(photos);
    assert_eq!(budget.available_permits(), 128);
}

#[tokio::test(flavor = "multi_thread")]
async fn media_fetch_save_audio_video_and_forward_share_single_byte_budget() {
    use matrix_sdk::ruma::mxc_uri;

    let png = tiny_png_bytes();
    let client = serve_with(Arc::default(), png.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());

    // Exhaust the shared budget to simulate a 200 MB desktop video in flight.
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    assert_eq!(budget.available_permits(), 0);

    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());
    let att = |key: &str| Attachment {
        key: key.to_owned(),
        name: "sample.png".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(png.len() as u64),
        mime: Some("image/png".to_owned()),
        audio: None,
        gif_loop: false,
    };

    // 1. Launch fetch (picture), save (browser download), fetch_audio (in-memory),
    //    fetch_video, and download_for_forward while the budget is exhausted.
    media.fetch(
        "pic-1".to_owned(),
        MediaRef {
            full: src.clone(),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    media.save(
        att("save-1"),
        SaveTo::Download,
        false,
        Some(files::LARGE_FILE),
    );
    media.fetch_audio(1, att("audio-1"), None);
    media.fetch_video(2, att("video-1"), files::LARGE_FILE);
    let fwd_client = client.clone();
    let fwd_src = src.clone();
    let fwd_budget = media.budget_handle();
    let png_len = png.len() as u64;
    let fwd_task = tokio::spawn(async move {
        download_for_forward(
            &fwd_client,
            &fwd_src,
            Some(png_len),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            fwd_budget.as_ref(),
        )
        .await
    });

    // None of the 5 transfers may complete while the budget is held (proving every
    // path acquires the shared budget).
    assert!(
        tokio::time::timeout(Duration::from_millis(80), rx.recv())
            .await
            .is_err(),
        "a media transfer bypassed the shared ByteBudget"
    );
    assert!(
        !fwd_task.is_finished(),
        "forward bypassed the shared ByteBudget"
    );

    // Release the budget: every queued transfer must now succeed cleanly.
    drop(exclusive);

    let mut saw_pic = false;
    let mut saw_save = false;
    let mut saw_audio = false;
    let mut saw_video = false;
    for _ in 0..4 {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            MatrixEvent::Image { key, result, .. } if key == "pic-1" => {
                assert!(result.is_ok(), "queued picture failed: {:?}", result.err());
                saw_pic = true;
            }
            MatrixEvent::FileSaved { key, result, .. } if key == "save-1" => {
                assert!(result.is_ok(), "queued save failed: {result:?}");
                saw_save = true;
            }
            MatrixEvent::AudioFetched { id: 1, result } => {
                assert!(result.is_ok(), "queued audio failed: {result:?}");
                saw_audio = true;
            }
            MatrixEvent::VideoFetched { id: 2, result } => {
                assert!(result.is_ok(), "queued video failed: {result:?}");
                saw_video = true;
            }
            other => panic!("unexpected event: {}", other.describe()),
        }
    }
    assert!(saw_pic && saw_save && saw_audio && saw_video);
    assert_eq!(fwd_task.await.unwrap().unwrap(), png);
    assert_eq!(budget.available_permits(), 128);
}

/// Discriminates `M-2`: holds 124 of 128 permits (leaving only 4 MiB free) and proves
/// every transfer path (`fetch_audio`, `fetch_video`, `save`, `download_for_forward`,
/// native `fetch`, and browser `download_for_budgeted`) actually reserves its small
/// declared reservation (2-3 MiB <= 4 MiB) rather than its full cap (20-96 MiB, which
/// would block and fail).
#[tokio::test(flavor = "multi_thread")]
async fn all_download_paths_reserve_declared_size_not_full_cap() {
    use matrix_sdk::ruma::mxc_uri;

    let png = tiny_png_bytes();
    let client = serve_with(Arc::default(), png.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());

    // Hold 124 of 128 permits, leaving only 4 MiB available.
    let _held = budget.acquire(124 * ByteBudget::MIB).await.unwrap();
    assert_eq!(budget.available_permits(), 4);

    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());
    let att = |key: &str| Attachment {
        key: key.to_owned(),
        name: "voice.ogg".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(15_000),
        mime: Some("audio/ogg".to_owned()),
        audio: None,
        gif_loop: false,
    };

    // 1. fetch_audio (would need 96 MiB if reserving audio::MAX_FILE).
    media.fetch_audio(1, att("a1"), None);
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("fetch_audio blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(
        ev,
        MatrixEvent::AudioFetched {
            id: 1,
            result: Ok(_)
        }
    ));

    // 2. fetch_video (would need 96 MiB if reserving LARGE_FILE).
    media.fetch_video(2, att("v1"), files::LARGE_FILE);
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("fetch_video blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(
        ev,
        MatrixEvent::VideoFetched {
            id: 2,
            result: Ok(_)
        }
    ));

    // 3. save (would need 96 MiB if reserving LARGE_FILE).
    media.save(att("s1"), SaveTo::Download, false, Some(files::LARGE_FILE));
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("save blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(ev, MatrixEvent::FileSaved { result: Ok(_), .. }));

    // 4. download_for_forward (would need 20 MiB if reserving BIG_FILE).
    let fwd = tokio::time::timeout(
        Duration::from_secs(2),
        download_for_forward(
            &client,
            &src,
            Some(15_000),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            media.budget_handle().as_ref(),
        ),
    )
    .await
    .expect("download_for_forward blocked — reserved cap instead of declared size")
    .unwrap();
    assert_eq!(fwd, png);

    // 5. picture full fetch (would need 20 MiB if reserving MAX_DOWNLOAD).
    media.fetch(
        "pic-full".to_owned(),
        MediaRef {
            full: src.clone(),
            thumbnail: None,
        },
        Some(15_000),
        true,
        None,
    );
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("picture full fetch blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(ev, MatrixEvent::Image { result: Ok(_), .. }));

    // 6. browser picture full fetch with explicit budget (N5: server thumb reserves 3 MiB <= 4 MiB).
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let got = tokio::time::timeout(
        Duration::from_secs(2),
        download_for_budgeted(
            &client,
            &MediaRef {
                full: src,
                thumbnail: None,
            },
            Some(15_000),
            true,
            true,
            None,
            Some(&budget),
            &mut deadline,
        ),
    )
    .await
    .expect("browser picture full fetch blocked")
    .unwrap();
    assert_eq!(got.bytes, png);
    assert!(!got.from_full);
}

#[tokio::test(flavor = "multi_thread")]
async fn declared_oversize_and_under_declared_transfers_are_enforced_against_budget() {
    use matrix_sdk::ruma::mxc_uri;

    // Serve a 2 MiB body on /secret.
    let two_mib = vec![0x5Au8; 2 * 1024 * 1024];
    let client = serve_with(Arc::default(), two_mib.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());
    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());

    // 1. While the budget is completely held, declared-oversize save/audio/video/forward
    //    reject immediately without waiting on the budget.
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    let huge = |key: &str| Attachment {
        key: key.to_owned(),
        name: "huge.bin".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(300_000_000),
        mime: None,
        audio: None,
        gif_loop: false,
    };
    media.save(
        huge("s-big"),
        SaveTo::Download,
        false,
        Some(files::LARGE_FILE),
    );
    media.fetch_audio(10, huge("a-big"), None);
    media.fetch_video(11, huge("v-big"), files::LARGE_FILE);
    assert!(matches!(
        download_for_forward(
            &client,
            &src,
            Some(files::BIG_FILE + 1),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            media.budget_handle().as_ref(),
        )
        .await,
        Err(Refused::TooLarge(Some(_)))
    ));
    for _ in 0..3 {
        let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            MatrixEvent::FileSaved { result: Err(_), .. }
            | MatrixEvent::AudioFetched { result: Err(_), .. }
            | MatrixEvent::VideoFetched {
                result: Err(crate::video::FetchError::TooLarge),
                ..
            } => {}
            other => panic!(
                "expected immediate oversize rejection, got {}",
                other.describe()
            ),
        }
    }
    drop(exclusive);

    // 2. Exact MiB declared size (1 MiB declared, 2 MiB actual) fits within the 1 MiB
    //    slack (`downloads N3`) and succeeds.
    let exact_mib_plus_slack = download_for_forward(
        &client,
        &src,
        Some(ByteBudget::MIB),
        Some(files::BIG_FILE),
        Duration::from_secs(5),
        IDLE,
        media.budget_handle().as_ref(),
    )
    .await
    .expect("1 MiB declared + 1 MiB slack must accept a 2 MiB body");
    assert_eq!(exact_mib_plus_slack.len(), two_mib.len());

    // 3. Under-declared transfer (sender claims 15 KiB -> effective limit 15 KiB + 1 MiB,
    //    but server actually sends 2 MiB) fails with an honest "larger than its sender
    //    declared" reason — never lying "up to 100 MB" / "over 100 MB" / "up to 20 MB"
    //    (`downloads N3`).
    let liar = |key: &str| Attachment {
        key: key.to_owned(),
        name: "liar.ogg".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(15_000),
        mime: Some("audio/ogg".to_owned()),
        audio: None,
        gif_loop: false,
    };
    media.save(
        liar("s-liar"),
        SaveTo::Download,
        false,
        Some(files::LARGE_FILE),
    );
    media.fetch_audio(20, liar("a-liar"), None);
    media.fetch_video(21, liar("v-liar"), files::LARGE_FILE);
    let fwd_err = download_for_forward(
        &client,
        &src,
        Some(15_000),
        Some(files::BIG_FILE),
        Duration::from_secs(5),
        IDLE,
        media.budget_handle().as_ref(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        fwd_err,
        Refused::LargerThanDeclared {
            actual: Some(two_mib.len() as u64),
            declared: 15_000,
        }
    );
    let pic_err = {
        let mut deadline = TimeoutBudget::new(TIMEOUT);
        // `browser = false, full = true` skips server thumbnailing and exercises the
        // full-picture download step with the shared browser ByteBudget attached.
        download_for_budgeted(
            &client,
            &MediaRef {
                full: src.clone(),
                thumbnail: None,
            },
            Some(15_000),
            true,
            false,
            None,
            Some(&budget),
            &mut deadline,
        )
        .await
        .unwrap_err()
    };
    assert!(
        pic_err.contains("larger than its sender declared") && !pic_err.contains("20 MB"),
        "unexpected picture err: {pic_err}"
    );

    for _ in 0..3 {
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            MatrixEvent::FileSaved {
                result: Err(msg), ..
            } => {
                assert!(
                    msg.contains("larger than its sender declared")
                        && !msg.contains("up to 100 MB")
                        && !msg.contains("up to 20 MB"),
                    "unexpected save err: {msg}"
                );
            }
            MatrixEvent::AudioFetched {
                result: Err(msg), ..
            } => {
                assert!(
                    msg.contains("larger than its sender declared")
                        && !msg.contains("over 100 MB")
                        && !msg.contains("up to 100 MB"),
                    "unexpected audio err: {msg}"
                );
            }
            MatrixEvent::VideoFetched {
                result: Err(crate::video::FetchError::LargerThanDeclared),
                ..
            } => {}
            other => panic!(
                "expected under-declared rejection, got {}",
                other.describe()
            ),
        }
    }
}

/// Discriminates `M-1` and `downloads N1` with paused Tokio time:
/// (a) holding `ByteBudget` for 90 s (`> TIMEOUT = 60 s`) still succeeds once released;
/// (b) 4 slow picture fallback steps (each taking 22 s -> 502) hit the single 60 s
///     deadline rather than taking 88+ s.
#[tokio::test(start_paused = true)]
async fn picture_budget_wait_is_outside_deadline_and_multi_step_shares_one_deadline() {
    use matrix_sdk::ruma::mxc_uri;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let png = tiny_png_bytes();
    let slow_hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_png = png.clone();
    let server_hits = Arc::clone(&slow_hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let body = server_png.clone();
            let hits = Arc::clone(&server_hits);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let text = String::from_utf8_lossy(&req);
                let path = text.split(' ').nth(1).unwrap_or("");
                if path.contains("/slow") {
                    hits.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(22)).await;
                    let _ = sock
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                }
            });
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();

    // (a) M-1 + R3-7: Hold the entire ByteBudget for 90 s (> TIMEOUT = 60 s, < BUDGET_WAIT)
    //     and run through `Media::fetch` so an outer `rt::timeout(TIMEOUT, ..)` in `fetch`
    //     would fail this test.
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(90)).await;
        drop(exclusive);
    });
    let start = tokio::time::Instant::now();
    media.fetch(
        "m1-fast".to_owned(),
        MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    let event = rx.recv().await.expect("Media::fetch must emit event");
    match event {
        MatrixEvent::Image {
            key,
            full: true,
            result,
        } => {
            assert_eq!(key, "m1-fast");
            assert!(
                result.is_ok(),
                "M-1 violated: budget wait tripped timeout: {:?}",
                result.err()
            );
        }
        other => panic!("unexpected event from Media::fetch: {other:?}"),
    }
    assert!(
        start.elapsed() >= Duration::from_secs(90),
        "expected simulated 90 s budget wait, got {:?}",
        start.elapsed()
    );

    // (b) N1: 4 native fallback steps (small direct -> sender thumb -> server thumb -> full),
    //     each sleeping 22 s before 502, must hit the single 60 s overall deadline during
    //     step 3 (total elapsed ~60 s, <= 3 hits, never reaching step 4 at 88 s).
    let slow_start = tokio::time::Instant::now();
    let slow_media = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/slow-full").to_owned()),
        thumbnail: Some((
            MediaSource::Plain(mxc_uri!("mxc://example.org/slow-thumb").to_owned()),
            Some(4096),
        )),
    };
    let slow_slot = media.slots.clone().acquire_owned().await.unwrap();
    let err = match load(&client, &slow_media, Some(1024), false, None, slow_slot).await {
        Err(err) => err,
        Ok(_) => panic!("expected multi-step slow load to hit overall deadline"),
    };
    let elapsed = slow_start.elapsed();
    assert_eq!(err, "took too long to load");
    assert!(
        elapsed >= TIMEOUT && elapsed < Duration::from_secs(70),
        "expected single ~60 s overall deadline across steps, took {elapsed:?}"
    );
    assert!(
        slow_hits.load(Ordering::Relaxed) <= 3,
        "step 4 should never start after single 60 s deadline expired (hits={})",
        slow_hits.load(Ordering::Relaxed)
    );

    // (c) R3-1: Holding the entire ByteBudget past BUDGET_WAIT (120 s) must fail the
    //     queued picture with BUSY_DOWNLOAD and free its picture slot instead of holding
    //     the slot for up to SAVE_TIMEOUT (30 min).
    let long_exclusive = budget.acquire(250_000_000).await.unwrap();
    let busy_start = tokio::time::Instant::now();
    media.fetch(
        "r3-1-busy".to_owned(),
        MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    let busy_event = tokio::time::timeout(BUDGET_WAIT + Duration::from_secs(30), rx.recv())
        .await
        .expect("budget wait was not bounded")
        .expect("Media::fetch must emit busy event after BUDGET_WAIT");
    let busy_elapsed = busy_start.elapsed();
    match busy_event {
        MatrixEvent::Image {
            key,
            full: true,
            result,
        } => {
            assert_eq!(key, "r3-1-busy");
            assert_eq!(result.err().as_deref(), Some(BUSY_DOWNLOAD));
        }
        other => panic!("unexpected busy event: {other:?}"),
    }
    assert!(
        busy_elapsed >= BUDGET_WAIT && busy_elapsed < BUDGET_WAIT + Duration::from_secs(10),
        "expected BUDGET_WAIT ({BUDGET_WAIT:?}) bound, got {busy_elapsed:?}"
    );
    assert_eq!(
        media.slots.available_permits(),
        PARALLEL,
        "picture slot must be freed after BUDGET_WAIT expires"
    );
    drop(long_exclusive);

    // Once the budget is free again, the same picture key can be retried and succeeds.
    media.fetch(
        "r3-1-busy".to_owned(),
        MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    let retry_event = rx.recv().await.expect("retry fetch must emit event");
    match retry_event {
        MatrixEvent::Image {
            key,
            full: true,
            result,
        } => {
            assert_eq!(key, "r3-1-busy");
            assert!(result.is_ok(), "retry after budget release must succeed");
        }
        other => panic!("unexpected retry event: {other:?}"),
    }
}

/// Discriminates `downloads N5` and `R3-8`: every cached thumbnail step reserves at
/// least `limit + cache_copy_allowance` (reverting server thumbnails to 1 MiB fails).
#[test]
fn cached_picture_reservations_include_transfer_and_cache_copy_allowance() {
    let cache_cap = crate::upload::MAX_VIDEO_THUMBNAIL_BYTES as u64;
    assert_eq!(cache_copy_allowance(false, THUMBNAIL_BUDGET), 0);
    assert_eq!(cache_copy_allowance(true, THUMBNAIL_BUDGET), cache_cap);
    assert_eq!(cache_copy_allowance(true, 128_000), 128_000);

    let (server_reserve, server_limit) = server_thumb_limits(true);
    assert_eq!(server_limit, THUMBNAIL_BUDGET);
    assert!(
        server_reserve >= server_limit + cache_copy_allowance(true, server_limit),
        "server thumb reserve {server_reserve} must cover transfer {server_limit} + cache copy"
    );
    assert_eq!(server_thumb_limits(false), (MAX_DOWNLOAD, MAX_DOWNLOAD));

    let (sender_undeclared_res, sender_undeclared_lim) =
        sender_thumb_limits(None, true).expect("undeclared sender thumb allowed");
    assert_eq!(sender_undeclared_lim, THUMBNAIL_BUDGET);
    assert!(
        sender_undeclared_res
            >= sender_undeclared_lim + cache_copy_allowance(true, sender_undeclared_lim)
    );

    let (sender_3m_res, sender_3m_lim) =
        sender_thumb_limits(Some(3 * ByteBudget::MIB), true).expect("3 MiB sender thumb");
    assert!(sender_3m_lim >= 3 * ByteBudget::MIB);
    assert!(sender_3m_res >= sender_3m_lim + cache_copy_allowance(true, sender_3m_lim));
}

/// Discriminates `downloads N6`: a 3 MiB browser sender thumbnail with `thumbnail_info.size`
/// declared downloads directly instead of being capped at 2 MiB and falling back to a
/// much larger full file.
#[tokio::test(flavor = "multi_thread")]
async fn browser_sender_thumbnail_uses_declared_size_up_to_max_download() {
    use matrix_sdk::ruma::mxc_uri;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let thumb_bytes = vec![0x33u8; 3 * 1024 * 1024];
    let full_hit = Arc::new(AtomicBool::new(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thumb = thumb_bytes.clone();
    let server_full_hit = Arc::clone(&full_hit);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let body = server_thumb.clone();
            let hit = Arc::clone(&server_full_hit);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let text = String::from_utf8_lossy(&req);
                let path = text.split(' ').nth(1).unwrap_or("");
                if path.contains("/thumbnail/") {
                    let _ = sock
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else if path.contains("/sender-thumb") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                } else {
                    hit.store(true, Ordering::Relaxed);
                    let _ = sock
                        .write_all(b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/huge-full").to_owned()),
        thumbnail: Some((
            MediaSource::Plain(mxc_uri!("mxc://example.org/sender-thumb").to_owned()),
            Some(thumb_bytes.len() as u64),
        )),
    };
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let got = download_for_budgeted(
        &client,
        &media,
        Some(15 * 1024 * 1024),
        false,
        true,
        None,
        Some(&budget),
        &mut deadline,
    )
    .await
    .expect("3 MiB declared sender thumbnail must succeed in browser mode");
    assert!(!got.from_full);
    assert_eq!(got.bytes.len(), thumb_bytes.len());
    assert!(
        !full_hit.load(Ordering::Relaxed),
        "must not fall back to 15 MiB full file when 3 MiB sender thumb is declared"
    );
}

/// Discriminates `L-2` / `downloads N7`: a chunked HTTP response with NO `Content-Length`
/// pre-reserves `size_hint` exactly so no doubling/regrowth occurs.
#[tokio::test(flavor = "multi_thread")]
async fn chunked_download_without_content_length_prereserves_declared_size_hint() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Non-power-of-two size so doubling from 8 KiB chunks would leave capacity 262_144
    // instead of exact 200_000 if `size_hint` pre-reservation were removed.
    const BODY_LEN: usize = 200_000;
    let payload = vec![0x42u8; BODY_LEN];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_payload = payload.clone();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut req = Vec::new();
        let mut chunk = [0u8; 1024];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            match sock.read(&mut chunk).await {
                Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        }
        let _ = sock
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await;
        for piece in server_payload.chunks(8 * 1024) {
            let hdr = format!("{:x}\r\n", piece.len());
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(piece).await;
            let _ = sock.write_all(b"\r\n").await;
        }
        let _ = sock.write_all(b"0\r\n\r\n").await;
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    let url = Url::parse(&format!("http://{addr}/chunked")).unwrap();
    let got = bounded_get(
        &client,
        url,
        false,
        files::LARGE_FILE,
        Some(BODY_LEN as u64),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(got.len(), BODY_LEN);
    assert_eq!(
        got.capacity(),
        BODY_LEN,
        "read_body must pre-reserve declared size_hint without regrowth"
    );
}

/// Discriminates `downloads N2`: native `download_for_forward` (`max_bytes = None`)
/// accepts a transfer whose declared size exceeds 100 MB and whose real body exceeds
/// `BIG_FILE` (20 MB), counting real bytes without applying the browser cap.
#[tokio::test(flavor = "multi_thread")]
async fn native_download_for_forward_is_unbounded_and_counts_real_bytes() {
    use matrix_sdk::ruma::mxc_uri;

    let over_big = vec![0x7Eu8; (files::BIG_FILE as usize) + 1024];
    let client = serve_with(Arc::default(), over_big.clone()).await;
    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());

    // Native (max_bytes = None): declared 150 MB (> LARGE_FILE) and actual > BIG_FILE succeeds.
    let got = download_for_forward(
        &client,
        &src,
        Some(150_000_000),
        None,
        Duration::from_secs(10),
        IDLE,
        None,
    )
    .await
    .expect("native cross-boundary forward must remain unbounded");
    assert_eq!(got.len(), over_big.len());

    // Browser (max_bytes = Some(BIG_FILE)): rejects actual > BIG_FILE even when undeclared.
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    assert_eq!(
        download_for_forward(
            &client,
            &src,
            None,
            Some(files::BIG_FILE),
            Duration::from_secs(10),
            IDLE,
            Some(&budget),
        )
        .await,
        Err(Refused::TooLarge(Some(over_big.len() as u64)))
    );
}

fn tiny_png_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([10, 20, 30, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn byte_budget_clamps_oversized_requests_and_serializes_large_transfers() {
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    assert_eq!(budget.permits_for(0), 1);
    assert_eq!(budget.permits_for(1), 1);
    assert_eq!(budget.permits_for(1024 * 1024), 1);
    assert_eq!(budget.permits_for(1024 * 1024 + 1), 2);
    // Desktop 250 MB video clamps to 128 MiB so it never deadlocks.
    assert_eq!(budget.permits_for(250_000_000), 128);

    let exclusive = budget.acquire(250_000_000).await.unwrap();
    // While an exclusive transfer holds the budget, a second transfer waits.
    assert!(
        tokio::time::timeout(Duration::from_millis(30), budget.acquire(1024 * 1024))
            .await
            .is_err()
    );
    drop(exclusive);

    // Once released, a 100 MB save (96 MiB) blocks a concurrent 100 MB video/audio,
    // while one inline photo (20 MiB) still fits alongside it (96 + 20 = 116 <= 128 MiB).
    let save_permit = tokio::time::timeout(Duration::from_secs(1), budget.acquire(100_000_000))
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), budget.acquire(audio::MAX_FILE))
            .await
            .is_err()
    );
    let photo_alongside =
        tokio::time::timeout(Duration::from_secs(1), budget.acquire(MAX_DOWNLOAD))
            .await
            .unwrap()
            .unwrap();
    drop(photo_alongside);
    drop(save_permit);

    // Four concurrent max-size inline photos (4 × 20 MiB = 80 MiB <= 128 MiB) run
    // in parallel without blocking each other.
    let mut concurrent = Vec::new();
    for _ in 0..4 {
        concurrent.push(
            tokio::time::timeout(Duration::from_secs(1), budget.acquire(MAX_DOWNLOAD))
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(concurrent.len(), 4);
    // A 100 MB audio download waits while all 4 max-size photos hold 80 MiB (80 + 96 > 128).
    assert!(
        tokio::time::timeout(Duration::from_millis(30), budget.acquire(audio::MAX_FILE))
            .await
            .is_err()
    );
}

#[test]
fn a_small_picture_of_the_browser_is_checked_by_its_beginning() {
    // Minimal valid 96×96 PNG header (IHDR only, truncated before IDAT — a full pixel
    // decoder would fail, proving only header validation runs for browser avatars).
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    hdr.extend_from_slice(&13u32.to_be_bytes());
    hdr.extend_from_slice(b"IHDR");
    hdr.extend_from_slice(&96u32.to_be_bytes());
    hdr.extend_from_slice(&96u32.to_be_bytes());
    hdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    hdr.extend_from_slice(&[0; 4]);

    let ok = checked_small(hdr.clone()).expect("header-only PNG accepted");
    assert_eq!(ok.mime, "image/png");
    assert_eq!(ok.original, (96, 96));
    assert_eq!(ok.bytes, hdr);

    // Non-image junk and decompression-bomb headers (e.g. 7000×7000 PNG = 49 MP,
    // `images H1`) are rejected at the header before any browser decode runs.
    assert!(checked_small(b"not an image".to_vec()).is_err());
    let mut bomb = hdr.clone();
    bomb[16..20].copy_from_slice(&7_000u32.to_be_bytes());
    bomb[20..24].copy_from_slice(&7_000u32.to_be_bytes());
    assert!(checked_small(bomb).is_err());
    let mut huge = hdr;
    huge[16..20].copy_from_slice(&20_000u32.to_be_bytes());
    huge[20..24].copy_from_slice(&20_000u32.to_be_bytes());
    assert!(checked_small(huge).is_err());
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

#[tokio::test(flavor = "multi_thread")]
async fn a_sound_is_fetched_into_a_private_file_one_at_a_time() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;
    use std::os::unix::fs::PermissionsExt;

    let plain: Vec<u8> = (0..3000u32).map(|n| (n % 7) as u8).collect();
    let mut input = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let client = serve_with(Arc::default(), secret).await;
    let attachment = |name: &str, size: Option<u64>| {
        let source = if name.ends_with("secret") {
            let uri = <&MxcUri>::from(name).to_owned();
            let file =
                EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
            MediaSource::Encrypted(Box::new(file))
        } else {
            MediaSource::Plain(<&MxcUri>::from(name).to_owned())
        };
        Attachment {
            key: name.to_owned(),
            name: "../../.bashrc".to_owned(),
            size,
            kind: crate::model::MediaKind::Voice,
            source: Box::new(source),
            audio: Some(Arc::new(crate::model::AudioMeta {
                mime: Some("audio/ogg".to_owned()),
                ..Default::default()
            })),
            mime: None,
            gif_loop: false,
        }
    };
    let root = std::env::temp_dir().join(format!("matrix-rat-sound-{}", std::process::id()));
    let dir = root.join("default-audio");

    // Decrypted, in a file of its own: owner-only, named at random, never after
    // the sender's name, and gone when dropped.
    let sound = load_audio(
        &client,
        &attachment("mxc://example.org/secret", None),
        dir.clone(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(sound.path()).unwrap(), plain);
    let mode = std::fs::metadata(sound.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(sound.path().parent(), Some(dir.as_path()));
    let name = sound
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        name.starts_with("play-") && name.ends_with(".ogg"),
        "{name}"
    );
    let path = sound.path().to_owned();
    drop(sound);
    assert!(!path.exists());
    // Too large, by the sender's word (nothing is asked) or by what arrives.
    let large = attachment("mxc://example.org/declared", Some(audio::MAX_FILE + 1));
    let refused = load_audio(&client, &large, dir.clone()).await.unwrap_err();
    assert!(refused.starts_with("too large to play here"), "{refused}");
    let missing = attachment("mxc://example.org/x", None);
    let failed = load_audio(&client, &missing, dir.clone())
        .await
        .unwrap_err();
    assert_eq!(failed, "the download failed");

    // Through the worker's way in: one at a time. A download that is replaced, or
    // given up, is not answered.
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client.clone(), events);
    media.fetch_audio(
        1,
        attachment("mxc://example.org/endless", None),
        Some(dir.clone()),
    );
    media.fetch_audio(
        2,
        attachment("mxc://example.org/secret", None),
        Some(dir.clone()),
    );
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::AudioFetched {
            id: 2,
            result: Ok(sound @ Fetched::File(_)),
        } => drop(sound),
        other => panic!("{}", other.describe()),
    }
    // Without a folder (the browser's), the decrypted bytes are the answer, and
    // nothing is written.
    media.fetch_audio(7, attachment("mxc://example.org/secret", None), None);
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::AudioFetched {
            id: 7,
            result: Ok(Fetched::Bytes(bytes)),
        } => assert_eq!(bytes, plain),
        other => panic!("{}", other.describe()),
    }
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing is written for the browser"
    );
    media.fetch_audio(
        8,
        attachment("mxc://example.org/declared", Some(audio::MAX_FILE + 1)),
        None,
    );
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::AudioFetched {
            id: 8,
            result: Err(refused),
        } => assert!(refused.starts_with("too large to play here"), "{refused}"),
        other => panic!("{}", other.describe()),
    }
    media.fetch_audio(
        3,
        attachment("mxc://example.org/endless", None),
        Some(dir.clone()),
    );
    media.cancel_audio();
    let late = tokio::time::timeout(Duration::from_millis(500), answers.recv()).await;
    assert!(late.is_err(), "a download given up is not answered");
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing is left"
    );

    // A sound to transcribe is fetched beside the one to play and beside others
    // of its kind; one is given up by its number, and then not answered.
    media.fetch_audio(
        4,
        attachment("mxc://example.org/endless", None),
        Some(dir.clone()),
    );
    media.fetch_speech(
        5,
        attachment("mxc://example.org/endless", None),
        dir.clone(),
    );
    media.fetch_speech(6, attachment("mxc://example.org/secret", None), dir.clone());
    let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match answer {
        MatrixEvent::SpeechFetched {
            id: 6,
            result: Ok(sound),
        } => {
            assert_eq!(std::fs::read(sound.path()).unwrap(), plain);
            assert_eq!(sound.path().parent(), Some(dir.as_path()));
        }
        other => panic!("{}", other.describe()),
    }
    media.cancel_speech(5);
    media.cancel_speech(99);
    media.cancel_audio();
    let late = tokio::time::timeout(Duration::from_millis(500), answers.recv()).await;
    assert!(late.is_err(), "a download given up is not answered");
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing is left"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The frames of a picture that moves come from its whole file, whatever preview there
/// is; and there is an answer to every request, as the app counts what is on its way.
#[tokio::test(flavor = "multi_thread")]
async fn frames_are_made_from_the_whole_file_and_every_request_is_answered() {
    use crate::images::testing::{kitty, kitty_that_plays};
    use crate::images::{Job, Refused};

    let gif = crate::images::demo::demo_animation(crate::model::DEMO_ANIMATION);
    let client = serve_with(Arc::default(), gif).await;
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, events);
    let file = |url: &str, preview: Option<&str>| MediaRef {
        full: MediaSource::Plain(url.into()),
        thumbnail: preview.map(|url| (MediaSource::Plain(url.into()), None)),
    };
    let plays = Job {
        id: 7,
        size: (24, 8),
        graphics: kitty_that_plays(),
    };
    let cannot = Job {
        graphics: kitty(),
        ..plays
    };
    let whole = "mxc://example.org/secret";
    let mut asked = Vec::new();
    for (key, media_ref, viewer, job, expected) in [
        // The preview would stand still (and is not there).
        (
            "gif",
            file(whole, Some("mxc://example.org/missing")),
            false,
            plays,
            Ok(24),
        ),
        ("viewer", file(whole, None), true, plays, Ok(24)),
        (
            "missing",
            file("mxc://example.org/missing", None),
            false,
            plays,
            Err(Refused::Failed),
        ),
        (
            "no picture",
            file("mxc://example.org/small", None),
            false,
            plays,
            Err(Refused::Failed),
        ),
        (
            "elsewhere",
            file(whole, None),
            false,
            cannot,
            Err(Refused::Failed),
        ),
    ] {
        media.fetch_animation(key.to_owned(), media_ref, None, viewer, job);
        asked.push((key, viewer, job, expected));
    }
    for _ in 0..asked.len() {
        let answer = tokio::time::timeout(Duration::from_secs(30), answers.recv())
            .await
            .unwrap()
            .unwrap();
        let MatrixEvent::Animation {
            key,
            viewer,
            job,
            result,
        } = answer
        else {
            panic!("{}", answer.describe());
        };
        let at = asked.iter().position(|(asked, ..)| *asked == key).unwrap();
        let (_, for_viewer, for_job, expected) = asked.remove(at);
        assert_eq!((viewer, job), (for_viewer, for_job), "{key}");
        let frames = result.map(|animation| animation.frame_count());
        assert_eq!(frames, expected, "{key}");
    }
}

/// A panic while a lock of `Media` was held (a decoder's, say) used to make every
/// later fetch panic on the poisoned lock: no picture, avatar or sound loaded again.
#[tokio::test(flavor = "multi_thread")]
async fn fetches_go_on_after_a_panic_poisoned_the_locks() {
    use matrix_sdk::ruma::mxc_uri;

    let client = serve(Arc::default()).await;
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, events);
    crate::locks::poison(&media.busy);
    crate::locks::poison(&media.fetches);
    crate::locks::poison(&media.audio);
    crate::locks::poison(&media.video);
    crate::locks::poison(&media.speech);
    let missing = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/missing").to_owned()),
        thumbnail: None,
    };
    // Twice: the first fetch must also take its key out of `busy` again, or the
    // second would never be asked.
    for _ in 0..2 {
        media.fetch("pic".to_owned(), missing.clone(), None, true, None);
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match answer {
            MatrixEvent::Image {
                full: true,
                result: Err(_),
                ..
            } => {}
            other => panic!("{}", other.describe()),
        }
    }
    media.cancel_audio();
    media.cancel_video();
    media.cancel_speech(1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_deduplicates_in_flight_picture_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::ruma::mxc_uri;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut png = Vec::new();
    images::demo_picture(4, 4)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let png = Arc::new(png);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);

    let server_requests = requests.clone();
    let server_png = png.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let requests = server_requests.clone();
            let started_tx = started_tx.clone();
            let mut release = release_rx.clone();
            let png = server_png.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                let _ = release.wait_for(|&open| open).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    png.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&png).await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, events);
    let pic = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/pic").to_owned()),
        thumbnail: None,
    };

    // First fetch for (key, full=true) reaches the server and pauses on the gate.
    media.fetch("pic".to_owned(), pic.clone(), None, true, None);
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();

    // A second fetch of the same (key, full=true) while in flight is dropped by `busy`.
    media.fetch("pic".to_owned(), pic.clone(), None, true, None);

    // The same key with `full=false` is tracked separately and starts its own request,
    // while a repeat of (key, full=false) while in flight is also dropped.
    media.fetch("pic".to_owned(), pic.clone(), None, false, None);
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    media.fetch("pic".to_owned(), pic.clone(), None, false, None);

    // Release both in-flight responses: one answer per (key, full), two HTTP requests total.
    let _ = release_tx.send(true);
    let mut got = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            MatrixEvent::Image {
                key,
                full,
                result: Ok(_),
            } => got.push((key, full)),
            other => panic!("{}", other.describe()),
        }
    }
    got.sort();
    assert_eq!(
        got,
        vec![("pic".to_owned(), false), ("pic".to_owned(), true)]
    );
    let extra = tokio::time::timeout(Duration::from_millis(200), answers.recv()).await;
    assert!(
        extra.is_err(),
        "duplicate in-flight fetch sent a second answer"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);

    // Once finished, `busy` clears so a later fetch of the same picture answers again.
    media.fetch("pic".to_owned(), pic, None, true, None);
    let event = tokio::time::timeout(Duration::from_secs(5), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match event {
        MatrixEvent::Image {
            key,
            full: true,
            result: Ok(_),
        } => assert_eq!(key, "pic"),
        other => panic!("{}", other.describe()),
    }
}

#[tokio::test]
async fn media_addresses() {
    use matrix_sdk::ruma::mxc_uri;
    let client = Client::builder()
        .homeserver_url("https://example.org/base/")
        .build()
        .await
        .unwrap();
    let uri = mxc_uri!("mxc://other.org/AbC123");
    let url = |thumbnail, authenticated| {
        media_url(&client, uri, thumbnail, authenticated)
            .unwrap()
            .to_string()
    };
    assert_eq!(
        url(None, true),
        "https://example.org/base/_matrix/client/v1/media/download/other.org/AbC123"
    );
    assert_eq!(
        url(None, false),
        "https://example.org/base/_matrix/media/v3/download/other.org/AbC123"
    );
    assert_eq!(
        url(Some(Thumb::scale((640, 480))), true),
        "https://example.org/base/_matrix/client/v1/media/thumbnail/other.org/AbC123?width=640&height=480&method=scale"
    );
    assert_eq!(
        url(Some(Thumb::crop((96, 96))), false),
        "https://example.org/base/_matrix/media/v3/thumbnail/other.org/AbC123?width=96&height=96&method=crop"
    );
    // Not an mxc address at all.
    let bad = <&MxcUri>::from("https://evil.example/x");
    assert_eq!(media_url(&client, bad, None, true), Err(Refused::Failed));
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

#[tokio::test(flavor = "multi_thread")]
async fn blocking_decode_slot_stays_held_past_outer_timeout() {
    let slots = Arc::new(Semaphore::new(1));
    let entered = Arc::new(tokio::sync::Notify::new());
    let (tx_release, rx_release) = tokio::sync::oneshot::channel::<()>();

    let permit = slots.clone().acquire_owned().await.unwrap();
    let entered_bg = entered.clone();
    let handle = spawn_blocking_holding_slot(permit, move || {
        entered_bg.notify_one();
        let _ = rx_release.blocking_recv();
        42usize
    });

    entered.notified().await;
    let timed_out = tokio::time::timeout(Duration::from_millis(20), handle).await;
    assert!(timed_out.is_err(), "outer wait should time out");
    assert_eq!(
        slots.available_permits(),
        0,
        "slot must stay held while blocking work is still running"
    );

    let _ = tx_release.send(());
    let reacquired = tokio::time::timeout(Duration::from_secs(5), slots.acquire()).await;
    assert!(
        reacquired.is_ok(),
        "slot must be released once blocking work exits"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_emote_rejects_invalid_mxc_without_network_request() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let sent = Arc::new(AtomicU64::new(0));
    let client = serve(sent.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, tx);
    media.fetch_emote("https://example.invalid/not-mxc".to_owned());
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("emote reply should arrive immediately")
        .expect("channel open");
    assert!(
        matches!(
            event,
            MatrixEvent::EmotePicture { ref url, result: Err(ref msg) }
                if url == "https://example.invalid/not-mxc" && msg == FAILED
        ),
        "expected EmotePicture Err(FAILED), got {event:?}"
    );
    assert_eq!(
        sent.load(Ordering::SeqCst),
        0,
        "invalid emote mxc must not hit the homeserver"
    );
}

#[test]
fn browser_thumbnail_policy_uses_smaller_bounds_and_prefers_thumbnails() {
    assert_eq!(pixel_limit(false, false), THUMBNAIL_PIXELS);
    assert_eq!(pixel_limit(false, true), FULL_PIXELS);
    assert_eq!(pixel_limit(true, false), BROWSER_THUMBNAIL_PIXELS);
    assert_eq!(pixel_limit(true, true), BROWSER_FULL_PIXELS);
    assert!(BROWSER_THUMBNAIL_PIXELS.0 < THUMBNAIL_PIXELS.0);
    assert!(BROWSER_FULL_PIXELS.0 < FULL_PIXELS.0);

    // Native skips server thumbnails for declared-small inline files; browser never does.
    assert!(fetch_small_file_directly(false, Some(SMALL_FILE), false));
    assert!(!fetch_small_file_directly(
        false,
        Some(SMALL_FILE + 1),
        false
    ));
    assert!(!fetch_small_file_directly(false, Some(SMALL_FILE), true));
    assert!(!fetch_small_file_directly(true, Some(1024), false));
    assert!(!fetch_small_file_directly(true, Some(SMALL_FILE), false));

    // Thumbnail plan across native/browser, inline/viewer, plain/encrypted, and
    // presence of a sender thumbnail.
    assert_eq!(
        thumbnail_plan(false, false, true, true, None),
        ThumbnailPlan::SenderThumbnail
    );
    assert_eq!(
        thumbnail_plan(false, false, false, false, None),
        ThumbnailPlan::ServerThumbnail(THUMBNAIL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(false, false, false, true, None),
        ThumbnailPlan::FullOnly
    );
    // Native viewer always fetches the whole file (even when a sender thumbnail exists).
    assert_eq!(
        thumbnail_plan(false, true, true, true, None),
        ThumbnailPlan::FullOnly
    );
    assert_eq!(
        thumbnail_plan(false, true, false, false, None),
        ThumbnailPlan::FullOnly
    );
    // Browser inline: encrypted uses sender thumbnail, unencrypted prefers bounded
    // server thumbnail (160x120 by default, or dynamic device-pixel target).
    assert_eq!(
        thumbnail_plan(true, false, true, true, None),
        ThumbnailPlan::SenderThumbnail
    );
    assert_eq!(
        thumbnail_plan(true, false, true, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_THUMBNAIL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, false, false, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_THUMBNAIL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, false, false, false, Some((1080, 648))),
        ThumbnailPlan::ServerThumbnail((1080, 648))
    );
    assert_eq!(
        thumbnail_plan(true, false, false, true, None),
        ThumbnailPlan::FullOnly
    );
    // Browser viewer: encrypted uses sender thumbnail when present, full only when absent;
    // unencrypted uses bounded server thumbnail (480x360 by default, or viewport device pixels).
    assert_eq!(
        thumbnail_plan(true, true, true, true, None),
        ThumbnailPlan::SenderThumbnail
    );
    assert_eq!(
        thumbnail_plan(true, true, false, true, None),
        ThumbnailPlan::FullOnly
    );
    assert_eq!(
        thumbnail_plan(true, true, false, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_FULL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, true, true, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_FULL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, true, true, false, Some((1170, 2048))),
        ThumbnailPlan::ServerThumbnail((1170, 2048))
    );
}

/// What is asked for a picture before its own file, in this order. Whoever answers first is
/// taken, so the order says how much a picture costs, and whom it is asked of.
#[test]
fn a_picture_is_asked_for_in_the_order_that_costs_least() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let mut plain = std::io::Cursor::new(b"x".to_vec());
    let mut encryptor = AttachmentEncryptor::new(&mut plain);
    std::io::copy(&mut encryptor, &mut std::io::sink()).unwrap();
    let keys = encryptor.finish();
    let file = |name: &str, encrypted: bool| {
        let uri = matrix_sdk::ruma::OwnedMxcUri::from(format!("mxc://example.org/{name}"));
        if !encrypted {
            return MediaSource::Plain(uri);
        }
        let (info, hashes) = (keys.encryption_info.clone(), keys.hashes.clone());
        MediaSource::Encrypted(Box::new(EncryptedFile::new(uri, info, hashes)))
    };
    let asked = |encrypted, thumbnail: Option<Option<u64>>, size, full, browser| {
        let media = MediaRef {
            full: file("full", encrypted),
            thumbnail: thumbnail.map(|size| (file("thumb", encrypted), size)),
        };
        before_the_file(&media, Some(size), full, browser, None, browser)
            .iter()
            .map(|step| match (step.from_full, step.thumbnail) {
                (true, _) => "file",
                (false, None) => "sender",
                (false, Some(_)) => "server",
            })
            .collect::<Vec<_>>()
    };
    let (own, none) = (Some(Some(10_000)), None);
    let (small, large) = (SMALL_FILE, SMALL_FILE + 1);
    let (inline, viewer) = (false, true);

    // The terminal: a small file is the picture for the viewer too.
    let terminal = |encrypted, thumb, size, full| asked(encrypted, thumb, size, full, false);
    let all = ["file", "sender", "server"];
    assert_eq!(terminal(false, own, small, inline), all);
    assert_eq!(terminal(false, own, large, inline), all[1..]);
    assert_eq!(terminal(false, none, large, inline), ["server"]);
    assert_eq!(terminal(true, own, large, inline), ["sender"]);
    assert!(terminal(true, none, large, inline).is_empty());
    assert!(terminal(false, own, small, viewer).is_empty());

    // The browser: the server's preview is of a size we ask for, the sender's of any.
    let browser = |encrypted, thumb, full| asked(encrypted, thumb, small, full, true);
    for full in [inline, viewer] {
        assert_eq!(browser(false, own, full), ["server", "sender"]);
        assert_eq!(browser(false, none, full), ["server"]);
        assert_eq!(browser(true, own, full), ["sender"]);
        assert!(browser(true, none, full).is_empty());
    }
    let too_large = Some(Some(MAX_DOWNLOAD + 1));
    assert_eq!(browser(false, too_large, inline), ["server"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_viewer_fetches_encrypted_sender_thumbnail_first_and_falls_back_when_absent() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypt = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain);
        let mut enc = AttachmentEncryptor::new(&mut input);
        let mut cipher = Vec::new();
        enc.read_to_end(&mut cipher).unwrap();
        let keys = enc.finish();
        (cipher, keys)
    };
    let (thumb_cipher, thumb_keys) = encrypt(b"THUMB-BYTES");
    let (full_cipher, full_keys) = encrypt(b"FULL-ORIGINAL-BYTES");
    let thumb_len = thumb_cipher.len() as u64;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let thumb_body = Arc::new(thumb_cipher);
    let full_body = Arc::new(full_cipher);
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let thumb_body = thumb_body.clone();
            let full_body = full_body.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let req = String::from_utf8_lossy(&req);
                let path = req.split(' ').nth(1).unwrap_or("");
                let body: &[u8] = if path.ends_with("/thumb") {
                    &thumb_body
                } else if path.ends_with("/full") {
                    &full_body
                } else {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body).await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();
    let enc_source = |url: &str, info, hashes| {
        let file = EncryptedFile::new(<&MxcUri>::from(url).to_owned(), info, hashes);
        MediaSource::Encrypted(Box::new(file))
    };
    let with_thumb = MediaRef {
        full: enc_source(
            "mxc://example.org/full",
            full_keys.encryption_info.clone(),
            full_keys.hashes.clone(),
        ),
        thumbnail: Some((
            enc_source(
                "mxc://example.org/thumb",
                thumb_keys.encryption_info.clone(),
                thumb_keys.hashes.clone(),
            ),
            Some(thumb_len),
        )),
    };
    let without_thumb = MediaRef {
        full: enc_source(
            "mxc://example.org/full",
            full_keys.encryption_info.clone(),
            full_keys.hashes.clone(),
        ),
        thumbnail: None,
    };

    // Browser viewer with sender thumbnail: uses sender thumbnail instead of full original.
    assert_eq!(
        download_for(&client, &with_thumb, Some(5_000_000), true, true, None)
            .await
            .unwrap(),
        b"THUMB-BYTES"
    );
    // Native viewer with sender thumbnail: still fetches the full original.
    assert_eq!(
        download_for(&client, &with_thumb, Some(5_000_000), true, false, None)
            .await
            .unwrap(),
        b"FULL-ORIGINAL-BYTES"
    );
    // Browser viewer without a sender thumbnail: falls back to full original.
    assert_eq!(
        download_for(&client, &without_thumb, Some(5_000_000), true, true, None)
            .await
            .unwrap(),
        b"FULL-ORIGINAL-BYTES"
    );
}

/// Uploads a PNG into an unencrypted room of the test user, then checks that the
/// worker presents it as a picture and can fetch and decode both the small version
/// and the whole file. Setup as for the other end-to-end tests:
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn uploaded_picture_is_fetched_and_decoded() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    // The upload is done by a plain SDK client: the app cannot send pictures yet.
    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat image test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let room = uploader
        .joined_rooms()
        .into_iter()
        .find(|room| !room.encryption_state().is_encrypted())
        .expect("the test user has joined an unencrypted room");
    let name = format!("rat-{}.png", std::process::id());
    let mut png = Vec::new();
    images::demo_picture(1200, 700)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let uploaded = png.clone();
    room.send_attachment(&name, &mime::IMAGE_PNG, png, AttachmentConfig::new())
        .await
        .unwrap();
    let room_id = room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-image-{}", std::process::id()));
    let downloads = root.join("downloads");
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut opened = false;
        let mut requested = false;
        let mut small = None;
        let mut whole = None;
        let mut saved = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if !opened => {
                    if rooms.iter().any(|room| room.id == room_id) {
                        opened = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.clone(),
                            generation: 1,
                        });
                    }
                }
                MatrixEvent::Timeline { messages, .. } if !requested => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.image.as_ref())
                        .find(|image| image.name == name);
                    if let Some(image) = found {
                        requested = true;
                        assert!(image.key.starts_with("mxc://"));
                        let ImageSource::Matrix(media) = &image.source else {
                            panic!("not a Matrix source");
                        };
                        // The duplicate is dropped while the first one is running;
                        // from the cache the first may be done before the second is
                        // read, and is then fetched again (checked below).
                        for full in [false, true, true] {
                            handle.send(MatrixCmd::FetchImage {
                                key: image.key.clone(),
                                media: media.clone(),
                                size: image.size,
                                full,
                                max_pixels: None,
                            });
                        }
                        handle.send(MatrixCmd::SaveFile {
                            file: image.attachment().expect("can be saved"),
                            to: SaveTo::Dir(downloads.clone()),
                            open: false,
                            max_bytes: None,
                        });
                    }
                }
                MatrixEvent::Image { full, result, .. } => {
                    let decoded = result.expect("picture could not be loaded");
                    let size = (decoded.pixels.width(), decoded.pixels.height());
                    if full {
                        // A second answer is only a fetch that came after the first
                        // had ended: it must be the same picture.
                        if let Some((original, first)) = &whole {
                            assert_eq!(
                                (original, *first),
                                (&decoded.original, size),
                                "fetched twice, differently"
                            );
                        }
                        whole = Some((decoded.original, size));
                    } else {
                        small = Some((decoded.original, size));
                    }
                }
                MatrixEvent::FileSaved { result, .. } => {
                    saved = Some(result.expect("file could not be saved"));
                }
                _ => {}
            }
            if let (Some(small), Some(whole), Some(saved)) = (small, whole, &saved) {
                return (small, whole, saved.clone());
            }
        }
    };
    let (small, whole, saved) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the picture");
    // The whole file as uploaded; the small version within the thumbnail bounds
    // and of the same shape.
    assert_eq!(whole, ((1200, 700), (1200, 700)));
    let (_, (width, height)) = small;
    assert!(width <= THUMBNAIL_PIXELS.0 && height <= THUMBNAIL_PIXELS.1);
    assert!((width * 700).abs_diff(height * 1200) <= 1200, "{small:?}");
    // The saved file is the upload, byte for byte, under its own name.
    let Saved::Path(saved) = saved else {
        panic!("expected Saved::Path, got {saved:?}");
    };
    assert_eq!(saved, downloads.join(&name));
    assert_eq!(std::fs::read(&saved).unwrap(), uploaded);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Uploads a PNG into an unencrypted room, has the worker show it and fetch its small
/// version (which the SDK caches), and then asks the doctor's question: the stores
/// have sizes and the cached media counts the picture, with a size above zero. Setup
/// as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn doctor_store_sizes_and_media_metrics_report_a_cached_picture() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat doctor test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let room = uploader
        .joined_rooms()
        .into_iter()
        .find(|room| !room.encryption_state().is_encrypted())
        .expect("the test user has joined an unencrypted room");
    let name = format!("rat-doctor-{}.png", std::process::id());
    let mut png = Vec::new();
    images::demo_picture(640, 480)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    room.send_attachment(&name, &mime::IMAGE_PNG, png, AttachmentConfig::new())
        .await
        .unwrap();
    let room_id = room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-doctor-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut opened = false;
        let mut fetched = false;
        let mut generation = 0u64;
        let mut sizes = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if !opened => {
                    if rooms.iter().any(|room| room.id == room_id) {
                        opened = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.clone(),
                            generation: 1,
                        });
                    }
                }
                MatrixEvent::Timeline { messages, .. } if !fetched => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.image.as_ref())
                        .find(|image| image.name == name);
                    if let Some(image) = found {
                        fetched = true;
                        let ImageSource::Matrix(media) = &image.source else {
                            panic!("not a Matrix source");
                        };
                        handle.send(MatrixCmd::FetchImage {
                            key: image.key.clone(),
                            media: media.clone(),
                            size: image.size,
                            full: false,
                            max_pixels: None,
                        });
                    }
                }
                MatrixEvent::Image { result, .. } if generation == 0 => {
                    result.expect("picture could not be loaded");
                    generation = 7;
                    handle.send(MatrixCmd::MeasureStores { generation });
                }
                MatrixEvent::DoctorStoreSizes {
                    generation: g,
                    sizes: found,
                } => {
                    assert_eq!(g, generation, "an answer for another request");
                    sizes = Some(found.expect("the sizes could not be read"));
                }
                MatrixEvent::DoctorMediaMetrics {
                    generation: g,
                    metrics,
                } => {
                    assert_eq!(g, generation, "an answer for another request");
                    let metrics = metrics.expect("the media could not be measured");
                    // The cache may not hold the event yet: ask again a few times.
                    if metrics.images.count == 0 && generation < 12 {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        generation += 1;
                        handle.send(MatrixCmd::MeasureStores { generation });
                        continue;
                    }
                    return (sizes.expect("sizes came before the media"), metrics);
                }
                _ => {}
            }
        }
    };
    let (sizes, metrics) = tokio::time::timeout(Duration::from_secs(90), wait)
        .await
        .expect("timed out waiting for the doctor's measurements");
    // SQLite tells all four of its sizes, each above zero once the app has synced.
    for (label, size) in [
        ("state", sizes.state),
        ("crypto", sizes.crypto),
        ("event cache", sizes.event_cache),
        ("media", sizes.media),
    ] {
        assert!(size.is_some_and(|bytes| bytes > 0), "{label}: {size:?}");
    }
    assert!(metrics.total_count >= 1, "{metrics:?}");
    assert!(metrics.total_size > 0, "{metrics:?}");
    assert!(metrics.images.count >= 1, "{metrics:?}");
    assert!(metrics.images.size > 0, "{metrics:?}");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Sends an audio file into an unencrypted room of the test user, then checks that
/// the worker presents it as audio with its type kept, and fetches it into a private
/// file of its own to be played, and (for the browser) as its bytes. Setup as for the
/// other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn uploaded_audio_is_fetched_into_a_private_file() {
    use std::os::unix::fs::PermissionsExt;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let sender = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    sender
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat audio test")
        .send()
        .await
        .unwrap();
    sender.sync_once(SyncSettings::default()).await.unwrap();
    let room = sender
        .joined_rooms()
        .into_iter()
        .find(|room| !room.encryption_state().is_encrypted())
        .expect("the test user has joined an unencrypted room");
    // Not a real sound: nothing plays it here, only its bytes are compared.
    let name = format!("../rat-{}.ogg", std::process::id());
    let sound: Vec<u8> = b"OggS"
        .iter()
        .copied()
        .chain((0..20_000u32).map(|n| (n % 251) as u8))
        .collect();
    let ogg: mime::Mime = "audio/ogg".parse().unwrap();
    room.send_attachment(&name, &ogg, sound.clone(), AttachmentConfig::new())
        .await
        .unwrap();
    let room_id = room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-audio-{}", std::process::id()));
    let dir = root.join("run").join("it-audio");
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let wait = async {
        let mut opened = false;
        let mut requested = false;
        let mut browser_ask = None;
        let mut fetched_file = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if !opened => {
                    if rooms.iter().any(|room| room.id == room_id) {
                        opened = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.clone(),
                            generation: 1,
                        });
                    }
                }
                MatrixEvent::Timeline { messages, .. } if !requested => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.file.as_ref())
                        .find(|file| {
                            file.name.ends_with(&name[3..])
                                && file.kind == crate::model::MediaKind::Audio
                        });
                    if let Some(file) = found {
                        requested = true;
                        let meta = file.audio.as_ref().expect("audio is described");
                        assert_eq!(meta.mime.as_deref(), Some("audio/ogg"));
                        // The first is given up for the second (unless it was done
                        // before the second was asked for); the second is answered.
                        for id in [1, 2] {
                            handle.send(MatrixCmd::FetchAudio {
                                id,
                                file: file.clone(),
                                dir: Some(dir.clone()),
                            });
                        }
                        // The browser's way: the bytes, after the file.
                        browser_ask = Some(file.clone());
                    }
                }
                MatrixEvent::AudioFetched {
                    id: 2,
                    result: Ok(Fetched::File(file)),
                } => {
                    fetched_file = Some(file);
                    if let Some(file) = browser_ask.take() {
                        handle.send(MatrixCmd::FetchAudio {
                            id: 3,
                            file,
                            dir: None,
                        });
                    }
                }
                MatrixEvent::AudioFetched {
                    id: 3,
                    result: Ok(Fetched::Bytes(bytes)),
                } => {
                    let file = fetched_file.take().expect("the file came first");
                    return (file, bytes);
                }
                MatrixEvent::AudioFetched { id: 2 | 3, result } => {
                    panic!("the sound could not be fetched: {result:?}");
                }
                _ => {}
            }
        }
    };
    let (fetched, bytes) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the sound");
    assert_eq!(bytes, sound);
    assert_eq!(std::fs::read(fetched.path()).unwrap(), sound);
    let mode = std::fs::metadata(fetched.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(fetched.path().parent(), Some(dir.as_path()));
    let file_name = fetched
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        file_name.starts_with("play-") && file_name.ends_with(".ogg"),
        "{file_name}"
    );
    let path = fetched.path().to_owned();
    drop(fetched);
    assert!(!path.exists());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Gives an unencrypted room of the test user a picture, then checks that the
/// room list reports it and that the worker fetches it as a small square.
/// Setup as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn room_avatar_is_reported_and_fetched() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat avatar test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let mut png = Vec::new();
    images::demo_picture(300, 200)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    // A room of its own, so the test user is certainly allowed to set the picture.
    let mut request = matrix_sdk::ruma::api::client::room::create_room::v3::Request::new();
    request.name = Some(format!("Avatar test {}", std::process::id()));
    let own_room = uploader.create_room(request).await.unwrap();
    own_room
        .upload_avatar(&mime::IMAGE_PNG, png.clone(), None)
        .await
        .expect("the picture of an own room can be set");
    let room_id = own_room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-avatar-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let wait = async {
        let mut asked = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if asked.is_none() => {
                    let avatar = rooms
                        .iter()
                        .find(|room| room.id == room_id)
                        .and_then(|room| room.avatar.clone());
                    if let Some(url) = avatar {
                        assert!(url.starts_with("mxc://"));
                        // Opening a room is what gets the worker's room machinery
                        // going in the app; the fetch itself needs no open room.
                        handle.send(MatrixCmd::FetchAvatar { url: url.clone() });
                        handle.send(MatrixCmd::FetchAvatar { url: url.clone() });
                        asked = Some(url);
                    }
                }
                MatrixEvent::Avatar { url, result } => {
                    assert_eq!(Some(&url), asked.as_ref());
                    return result.expect("avatar could not be loaded");
                }
                _ => {}
            }
        }
    };
    let avatar = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the avatar");
    // A square, whatever the shape of the upload, and no larger than kept.
    let (width, height) = (avatar.pixels.width(), avatar.pixels.height());
    assert_eq!(width, height);
    assert!(width > 0 && width <= AVATAR_PIXELS.0, "{width}");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = own_room.leave().await;
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_download_gets_a_clean_name_a_safe_type_and_keeps_the_limit() {
    let mut png = Vec::new();
    images::demo_picture(8, 8)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let limit = files::LARGE_FILE;
    let kept = |name: &str, hint: Option<&str>, bytes: Vec<u8>, limit: u64| {
        to_download(name, hint, Downloaded::Kept(bytes), limit)
    };
    let Saved::Bytes { name, mime, data } =
        kept("../../.hidden/photo", None, png.clone(), limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(name, "photo");
    assert_eq!(mime, "image/png");
    assert_eq!(data.to_vec(), png);

    let Saved::Bytes { name, mime, data } = kept(
        "../dir/voice\x1b[31m",
        Some("audio/ogg"),
        vec![0, 1, 2, 3],
        limit,
    )
    .expect("under limit") else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(name, "voice[31m");
    assert_eq!(mime, "audio/ogg");
    assert_eq!(data.to_vec(), [0, 1, 2, 3]);

    // Active document types are downgraded to application/octet-stream so a download
    // Blob never holds scriptable HTML/SVG/XML in our origin (M1).
    for (raw, body) in [
        (
            "invoice.html",
            b"<html><script>alert(1)</script></html>".as_slice(),
        ),
        ("x.svg", b"<svg onload=alert(1)/>".as_slice()),
        ("x.xml", b"<?xml version=\"1.0\"?><root/>".as_slice()),
    ] {
        let Saved::Bytes { mime, .. } =
            kept(raw, None, body.to_vec(), limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "application/octet-stream", "{raw}");
    }
    // A non-audio or wildcard hint from the sender is ignored (M1).
    let Saved::Bytes { mime, .. } =
        kept("voice", Some("text/html"), vec![0, 1, 2, 3], limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "application/octet-stream");
    let Saved::Bytes { mime, .. } =
        kept("voice", Some("audio/*"), vec![0, 1, 2, 3], limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "application/octet-stream");
    // A type that is neither audio nor active: only the audio check keeps it out.
    let Saved::Bytes { mime, .. } =
        kept("voice", Some("application/pdf"), vec![0, 1, 2, 3], limit).expect("under limit")
    else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "application/octet-stream");
    // An audio type is taken whatever its case, spaces and parameters.
    let Saved::Bytes { mime, .. } = kept(
        "voice",
        Some(" AUDIO/OGG; codecs=opus "),
        vec![0, 1, 2, 3],
        limit,
    )
    .expect("under limit") else {
        panic!("expected Saved::Bytes");
    };
    assert_eq!(mime, "audio/ogg");

    // Weak magic-byte prefixes in text files do not win over the extension (L1).
    for (raw, body) in [
        ("priorities.txt", b"P1 - fix login\n".as_slice()),
        ("bmw.txt", b"BMW service log\n".as_slice()),
    ] {
        let Saved::Bytes { mime, .. } =
            kept(raw, None, body.to_vec(), limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "text/plain", "{raw}");
    }

    let err = kept(
        "../secret/huge.bin",
        None,
        vec![0u8; files::LARGE_FILE as usize + 1],
        limit,
    )
    .expect_err("over phone browser limit");
    assert!(err.starts_with("huge.bin is too large"), "{err}");
    assert!(err.contains("100 MB"), "{err}");

    // Higher desktop limit accepts a payload larger than the phone cap.
    assert!(
        kept(
            "clip.bin",
            None,
            vec![0u8; files::LARGE_FILE as usize + 1],
            files::DESKTOP_DOWNLOAD_LIMIT,
        )
        .is_ok()
    );
    // Custom smaller limit enforces the caller's cap and names it in the error.
    let custom_err =
        kept("clip.bin", None, vec![0u8; 2_000_001], 2_000_000).expect_err("over caller limit");
    assert!(custom_err.contains("2.0 MB"), "{custom_err}");
}

/// Uploads a file with a path-bearing name and saves it with [`SaveTo::Download`],
/// checking that the worker returns its exact bytes under a cleaned name with its
/// content type and writes nothing to disk. Setup as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn uploaded_file_is_saved_into_bytes() {
    use matrix_sdk::attachment::AttachmentConfig;
    use matrix_sdk::config::SyncSettings;

    use super::super::{MatrixCmd, spawn};
    use crate::paths::Paths;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat save-bytes test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let mut request = matrix_sdk::ruma::api::client::room::create_room::v3::Request::new();
    request.name = Some(format!("Save bytes test {}", std::process::id()));
    let own_room = uploader.create_room(request).await.unwrap();
    let raw_name = format!("../secret/rat-save-{}.txt", std::process::id());
    let expected_name = format!("rat-save-{}.txt", std::process::id());
    let payload = format!("saved into bytes {}", std::process::id()).into_bytes();
    own_room
        .send_attachment(
            &raw_name,
            &mime::TEXT_PLAIN,
            payload.clone(),
            AttachmentConfig::new(),
        )
        .await
        .unwrap();
    let room_id = own_room.room_id().to_string();

    let root =
        std::env::temp_dir().join(format!("matrix-rat-save-bytes-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut opened = false;
        let mut requested = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if !opened => {
                    if rooms.iter().any(|room| room.id == room_id) {
                        opened = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.clone(),
                            generation: 1,
                        });
                    }
                }
                MatrixEvent::Timeline { messages, .. } if !requested => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.file.as_ref())
                        .find(|file| file.name.contains(&expected_name));
                    if let Some(file) = found {
                        // Prove the uncleaned path-bearing name reached the worker, so
                        // the assertion below tests worker-side cleaning rather than
                        // SDK/server stripping.
                        assert_eq!(file.name, raw_name);
                        requested = true;
                        handle.send(MatrixCmd::SaveFile {
                            file: file.clone(),
                            to: SaveTo::Download,
                            open: true,
                            max_bytes: Some(files::LARGE_FILE),
                        });
                    }
                }
                MatrixEvent::FileSaved { open, result, .. } => {
                    return (open, result.expect("file could not be saved into bytes"));
                }
                _ => {}
            }
        }
    };
    let (open, saved) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for Saved::Bytes");
    assert!(open);
    let Saved::Bytes { name, mime, data } = saved else {
        panic!("expected Saved::Bytes, got {saved:?}");
    };
    assert_eq!(name, expected_name);
    assert_eq!(mime, "text/plain");
    assert_eq!(data.to_vec(), payload);

    // Nothing named after the attachment was written under `root`.
    fn contains_name(dir: &std::path::Path, needle: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name().to_string_lossy().contains(needle) {
                return true;
            }
            if path.is_dir() && contains_name(&path, needle) {
                return true;
            }
        }
        false
    }
    assert!(
        !contains_name(&root, &expected_name),
        "SaveTo::Download wrote {expected_name} under {}",
        root.display()
    );

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = own_room.leave().await;
    let _ = std::fs::remove_dir_all(root);
}

/// Sends an encrypted picture (`m.image`, `MediaSource::Encrypted`) into an encrypted
/// room and verifies `MatrixCmd::SaveFile` decrypts and returns the exact original
/// bytes both for `SaveTo::Download` (`Saved::Bytes`) and `SaveTo::Dir` (`Saved::Path`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn encrypted_picture_is_saved_as_exact_original_bytes_and_file() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    use super::super::MatrixCmd;
    use super::super::manage::tests::{ServerWorker, test_server_and_accounts};
    use super::super::manage::{ManageCmd, ManageEvent};
    use crate::model::ImageSource;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("enc-pic-dl", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();
    let dl_dir =
        std::env::temp_dir().join(format!("matrix-rat-enc-pic-dl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dl_dir);
    std::fs::create_dir_all(&dl_dir).unwrap();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat enc-pic {tag}"),
            topic: None,
            alias: None,
            encrypted: true,
        });
        let room_id = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Manage(ManageEvent::Opened { request: 1, result }) => {
                        break result.expect("create encrypted room failed");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out creating encrypted room");
        cleanup_rooms.push(room_id.clone());

        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        let mut png = Vec::new();
        crate::images::demo_picture(96, 64)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let file_name = format!("enc-original-{tag}.png");
        alice.handle.send(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 1,
            room_id: room_id.clone(),
            files: vec![
                crate::files::Source::Bytes {
                    name: file_name.clone(),
                    mime: "image/png".to_owned(),
                    data: png.clone().into(),
                    video: None,
                    small: None,
                }
                .into(),
            ],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        });

        let attachment = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    } if rid == room_id => {
                        if let Some(info) = messages.iter().find_map(|m| {
                            m.event_id()?;
                            m.image.as_ref().filter(|img| img.name == file_name)
                        }) {
                            assert!(
                                matches!(
                                    &info.source,
                                    ImageSource::Matrix(src)
                                        if matches!(src.full, MediaSource::Encrypted(_))
                                ),
                                "expected encrypted MediaSource, got {:?}",
                                info.source
                            );
                            let att = info.attachment().expect("encrypted image attachment");
                            assert!(matches!(*att.source, MediaSource::Encrypted(_)));
                            break att;
                        }
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for encrypted picture in timeline");

        // 1. SaveTo::Download -> Saved::Bytes with exact original bytes, name, safe image MIME.
        alice.handle.send(MatrixCmd::SaveFile {
            file: attachment.clone(),
            to: SaveTo::Download,
            open: false,
            max_bytes: Some(files::LARGE_FILE),
        });
        let downloaded = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::FileSaved { open, result, .. } => {
                        assert!(!open);
                        break result.expect("SaveTo::Download failed");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for SaveTo::Download");
        let Saved::Bytes { name, mime, data } = downloaded else {
            panic!("expected Saved::Bytes, got {downloaded:?}");
        };
        assert_eq!(name, file_name);
        assert_eq!(mime, "image/png");
        assert_eq!(data.to_vec(), png);

        // 2. SaveTo::Dir -> Saved::Path with exact original bytes on disk.
        alice.handle.send(MatrixCmd::SaveFile {
            file: attachment,
            to: SaveTo::Dir(dl_dir.clone()),
            open: false,
            max_bytes: None,
        });
        let written = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match alice.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::FileSaved { open, result, .. } => {
                        assert!(!open);
                        break result.expect("SaveTo::Dir failed");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for SaveTo::Dir");
        let Saved::Path(path) = written else {
            panic!("expected Saved::Path, got {written:?}");
        };
        assert!(path.starts_with(&dl_dir), "{}", path.display());
        assert_eq!(std::fs::read(&path).unwrap(), png);
    })
    .catch_unwind()
    .await;

    let _ = std::fs::remove_dir_all(&dl_dir);
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// A4-6: A panic inside a `Media::save` task clears `Media::busy` (allowing immediate
/// retry) and still delivers `MatrixEvent::FileSaved { result: Err(_) }` so `App::saving`
/// never stays wedged.
#[tokio::test]
async fn panicked_media_save_clears_busy_and_sends_failure() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, tx);

    media.spawn_save_work("file-1".to_owned(), true, async {
        panic!("synthetic media save panic");
    });

    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for FileSaved failure")
        .expect("events closed");
    match event {
        MatrixEvent::FileSaved { key, open, result } => {
            assert_eq!(key, "file-1");
            assert!(open);
            assert!(result.is_err(), "panic must report FileSaved Err");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(
        lock_or_recover(&media.busy).is_empty(),
        "Media::busy must clear before FileSaved failure arrives"
    );
}
