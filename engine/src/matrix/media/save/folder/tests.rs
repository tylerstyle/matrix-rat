use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::MxcUri;
use matrix_sdk::ruma::events::room::MediaSource;

use super::{Piece, Pieces, copy_pieces, save_to_dir, stream_pieces, write_pieces};
use crate::files::Saved;
use crate::matrix::media::http::open_get;
use crate::matrix::media::tests::{serve_on, serve_with};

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
    let streamed = stream_pieces(response, 1 << 20, idle, &pieces, |_| Ok(())).await;
    drop(pieces);
    assert_eq!(streamed, Ok(3 * 8192), "given up while the disk was slow");
    assert_eq!(disk.await.unwrap(), 3 * 8192);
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
        None,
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
        async move { save_to_dir(&client, &source, dir, name, None, limit, idle).await }
    };

    let small = save(plain_file("mxc://example.org/small"), "note.txt", 1000).await;
    assert_eq!(small, Ok(Saved::Path(dir.join("note.txt"))));
    assert_eq!(std::fs::read(dir.join("note.txt")).unwrap(), b"hello");

    let secret = save(encrypted("mxc://example.org/secret"), "data.bin", 1_000_000).await;
    assert_eq!(secret, Ok(Saved::Path(dir.join("data.bin"))));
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
