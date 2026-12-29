use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex, Weak};

use matrix_sdk::ruma::events::room::EncryptedFile;
use matrix_sdk::ruma::mxc_uri;
use matrix_sdk_base::crypto::AttachmentEncryptor;

use super::*;
use crate::locks::lock_or_recover;
use crate::matrix::media::decrypt::decrypt_media;

const LIMIT: u64 = 100_000_000;
const IDLE: Duration = Duration::from_secs(30);

/// `plain` as it lies on the server, and what its message says of it.
fn encrypt(plain: &[u8]) -> (Vec<u8>, EncryptedFile) {
    let mut input = std::io::Cursor::new(plain);
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut secret = Vec::new();
    encryptor.read_to_end(&mut secret).unwrap();
    let keys = encryptor.finish();
    let file = EncryptedFile::new(
        mxc_uri!("mxc://example.org/file").to_owned(),
        keys.encryption_info,
        keys.hashes,
    );
    (secret, file)
}

/// What decrypts it.
fn key(file: &EncryptedFile) -> Option<MediaEncryptionInfo> {
    Some(MediaEncryptionInfo::from(file.clone()))
}

fn some_bytes(length: usize) -> Vec<u8> {
    (0..length).map(|n| (n % 251) as u8).collect()
}

/// What a server's answer does next.
enum Next {
    Part(Vec<u8>),
    /// A part that takes this long to be copied.
    Slow(Vec<u8>, Duration),
    /// Nothing for this long.
    Wait(Duration),
    /// The connection is cut.
    Cut,
}

/// An answer as told, and how often it was asked for more.
struct Script {
    next: VecDeque<Next>,
    asked: Arc<Mutex<usize>>,
    /// The most that was copied at a time.
    copied: Arc<Mutex<usize>>,
}

impl Script {
    fn new(next: impl IntoIterator<Item = Next>) -> Self {
        Self {
            next: next.into_iter().collect(),
            asked: Arc::default(),
            copied: Arc::default(),
        }
    }

    /// `bytes` in parts of at most `length`.
    fn in_parts(bytes: &[u8], length: usize) -> Self {
        Self::new(bytes.chunks(length).map(|part| Next::Part(part.to_vec())))
    }
}

struct Scripted {
    bytes: Vec<u8>,
    takes: Duration,
    copied: Arc<Mutex<usize>>,
}

impl Incoming for Script {
    type Part = Scripted;

    async fn next(&mut self, deadline: Instant) -> Result<Option<Scripted>, Refused> {
        *lock_or_recover(&self.asked) += 1;
        loop {
            // Each part is waited for, as the browser's are.
            tokio::task::yield_now().await;
            let (bytes, takes) = match self.next.pop_front() {
                None => return Ok(None),
                Some(Next::Part(bytes)) => (bytes, Duration::ZERO),
                Some(Next::Slow(bytes, takes)) => (bytes, takes),
                Some(Next::Cut) => return Err(Refused::Failed),
                Some(Next::Wait(time)) => {
                    rt::timeout_at(deadline, tokio::time::sleep(time))
                        .await
                        .map_err(|_| stalled())?;
                    continue;
                }
            };
            return Ok(Some(Scripted {
                bytes,
                takes,
                copied: self.copied.clone(),
            }));
        }
    }
}

impl Part for Scripted {
    fn size(&self) -> usize {
        self.bytes.len()
    }

    fn copy(&self, from: usize, into: &mut [u8]) {
        let mut most = lock_or_recover(&self.copied);
        *most = into.len().max(*most);
        std::thread::sleep(self.takes);
        into.copy_from_slice(&self.bytes[from..from + into.len()]);
    }
}

/// What goes wrong outside the app's memory.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    /// The browser does not take this piece (the first is 0).
    Refuses(usize),
    /// The file is a byte shorter than its pieces.
    Short,
    /// It has its size, and cannot be read.
    Unreadable,
    /// Its last byte is waited for, without an end.
    Hangs,
}

/// What is outside of the app's memory.
#[derive(Default)]
struct Seen {
    /// The pieces that wait there.
    pieces: Vec<Vec<u8>>,
    /// The size of the largest there was.
    largest: usize,
    /// What was put together, held by nobody here.
    whole: Option<Weak<[u8]>>,
}

struct Page {
    fault: Fault,
    seen: Arc<Mutex<Seen>>,
}

impl Page {
    fn new(fault: Fault) -> (Self, Arc<Mutex<Seen>>) {
        let seen = Arc::<Mutex<Seen>>::default();
        let page = Self {
            fault,
            seen: seen.clone(),
        };
        (page, seen)
    }
}

/// With the last object that names them, the browser lets go of the pieces.
impl Drop for Page {
    fn drop(&mut self) {
        lock_or_recover(&self.seen).pieces.clear();
    }
}

impl Outside for Page {
    fn keep(&mut self, piece: &[u8]) -> Result<(), Refused> {
        let mut seen = lock_or_recover(&self.seen);
        if self.fault == Fault::Refuses(seen.pieces.len()) {
            return Err(Refused::Failed);
        }
        assert!(!piece.is_empty());
        seen.largest = seen.largest.max(piece.len());
        seen.pieces.push(piece.to_vec());
        Ok(())
    }

    fn whole(&mut self, _fits: Fits) -> Result<OutsideFile, Refused> {
        let mut seen = lock_or_recover(&self.seen);
        let whole: OutsideFile = seen.pieces.concat().into();
        seen.whole = Some(Arc::downgrade(&whole));
        Ok(whole)
    }

    fn size(&self, file: &OutsideFile) -> u64 {
        let less = u64::from(self.fault == Fault::Short);
        file.len() as u64 - less
    }

    async fn reads(&self, file: &OutsideFile, at: u64) -> bool {
        assert_eq!(at + 1, file.len() as u64, "not its last byte");
        match self.fault {
            Fault::Unreadable => false,
            Fault::Hangs => std::future::pending().await,
            _ => true,
        }
    }
}

/// Nothing was put together, and no piece waits any more.
fn assert_nothing_left(seen: &Mutex<Seen>, case: &str) {
    let seen = lock_or_recover(seen);
    assert!(
        seen.whole.is_none(),
        "{case}: put together before the check sum fitted"
    );
    assert!(seen.pieces.is_empty(), "{case}: pieces are left");
}

/// The rule of this module. The decrypted pieces wait outside; the check sum is over the
/// whole file, and until it fits nothing puts them together, wherever the file is wrong.
#[tokio::test]
async fn nothing_of_an_encrypted_file_is_put_together_unless_its_check_sum_fits() {
    let plain = some_bytes(3 * PIECE + 77);
    let (secret, file) = encrypt(&plain);
    let (_, other) = encrypt(&plain);

    let flipped = |at: usize| {
        let mut secret = secret.clone();
        secret[at] ^= 1;
        secret
    };
    let mut longer = secret.clone();
    longer.push(0);
    for (case, came, sent) in [
        ("a bit of the first piece", flipped(0), &file),
        ("a bit of the second piece", flipped(PIECE + 5), &file),
        ("a bit of the last piece", flipped(secret.len() - 1), &file),
        (
            "without its last byte",
            secret[..secret.len() - 1].to_vec(),
            &file,
        ),
        ("cut at a piece's end", secret[..2 * PIECE].to_vec(), &file),
        ("nothing at all", Vec::new(), &file),
        ("a byte more", longer, &file),
        ("the key and hash of another file", secret.clone(), &other),
    ] {
        let (page, seen) = Page::new(Fault::None);
        let answer = Script::in_parts(&came, 64 * 1024);
        let passed = pass(answer, page, key(sent), LIMIT, IDLE, PIECE).await;
        assert_eq!(passed.err(), Some(Refused::Failed), "{case}");
        assert_nothing_left(&seen, case);
    }

    let (page, seen) = Page::new(Fault::None);
    let answer = Script::in_parts(&secret, 64 * 1024);
    let passed = pass(answer, page, key(&file), LIMIT, IDLE, PIECE).await;
    let (file, size, _) = passed.expect("the file as it was sent").into_parts();
    assert_eq!(size, plain.len() as u64);
    assert!(*file == *plain);
    assert!(lock_or_recover(&seen).whole.is_some());
}

/// A download that is cut off, given up as too large or as stalled leaves nothing either.
#[tokio::test(start_paused = true)]
async fn a_download_that_ends_early_leaves_nothing_outside() {
    let plain = some_bytes(2 * PIECE);
    let (secret, file) = encrypt(&plain);
    let part = |at: usize| Next::Part(secret[at..at + PIECE].to_vec());
    for (case, then, limit, refused) in [
        ("cut", Next::Cut, LIMIT, Refused::Failed),
        ("stalled", Next::Wait(2 * IDLE), LIMIT, Refused::Failed),
        (
            "over the limit",
            part(PIECE),
            2 * PIECE as u64 - 1,
            Refused::TooLarge(None),
        ),
    ] {
        for key in [key(&file), None] {
            let (page, seen) = Page::new(Fault::None);
            let answer = Script::new([part(0), then.again(), part(PIECE)]);
            let asked = answer.asked.clone();
            let passed = pass(answer, page, key, limit, IDLE, PIECE).await;
            assert_eq!(passed.err().as_ref(), Some(&refused), "{case}");
            assert_nothing_left(&seen, case);
            assert_eq!(*lock_or_recover(&asked), 2, "{case}: asked for more");
        }
    }
}

impl Next {
    fn again(&self) -> Self {
        match self {
            Self::Part(bytes) => Self::Part(bytes.clone()),
            Self::Slow(bytes, takes) => Self::Slow(bytes.clone(), *takes),
            Self::Wait(time) => Self::Wait(*time),
            Self::Cut => Self::Cut,
        }
    }
}

/// Cancelled (the task is dropped) wherever it waits: before the check nothing was put
/// together, after it what was is gone too.
#[tokio::test]
async fn a_download_given_up_at_any_point_leaves_nothing_outside() {
    let plain = some_bytes(2 * PIECE + 9);
    let (secret, file) = encrypt(&plain);
    let mut points = 0;
    let mut waited_with_pieces = false;
    loop {
        // The last byte is waited for without an end: the future never ends by itself.
        let (page, seen) = Page::new(Fault::Hangs);
        let answer = Script::in_parts(&secret, PIECE / 2);
        let mut passing = Box::pin(pass(answer, page, key(&file), LIMIT, IDLE, 64));
        let mut waker = std::task::Context::from_waker(std::task::Waker::noop());
        for _ in 0..=points {
            assert!(passing.as_mut().poll(&mut waker).is_pending());
        }
        let whole = {
            let seen = lock_or_recover(&seen);
            waited_with_pieces |= !seen.pieces.is_empty() && seen.whole.is_none();
            seen.whole.clone()
        };
        drop(passing);
        assert!(
            lock_or_recover(&seen).pieces.is_empty(),
            "given up at point {points}: pieces are left"
        );
        if let Some(whole) = whole {
            assert!(
                whole.upgrade().is_none(),
                "given up at point {points}: the file is left"
            );
            // It waited with the file put together: every point before was tried.
            break;
        }
        points += 1;
        assert!(points < 100);
    }
    assert!(waited_with_pieces);
}

/// Whatever the parts are that the browser gives out (64 KB, or all 20 MB of a file at
/// once), no more than a piece is copied into the app's memory at a time.
#[tokio::test]
async fn never_more_than_a_piece_is_in_the_apps_memory() {
    let plain = some_bytes(20_000_000);
    for part in [plain.len(), 3 * PIECE + 1, 64 * 1024] {
        let (page, seen) = Page::new(Fault::None);
        let answer = Script::in_parts(&plain, part);
        let copied = answer.copied.clone();
        let passed = pass(answer, page, None, LIMIT, IDLE, 64).await;
        assert!(passed.is_ok(), "in parts of {part}");
        assert_eq!(lock_or_recover(&seen).largest, PIECE, "in parts of {part}");
        assert!(*lock_or_recover(&copied) <= PIECE, "in parts of {part}");
    }
}

/// The same bytes as [`super::super::decrypt_media`] gives, whatever the size of the file
/// and of the parts it comes in, and nothing in a short last piece of the one before.
#[tokio::test]
async fn a_file_passes_as_it_is_whatever_its_size_and_its_parts() {
    for length in [0, 1, PIECE - 1, PIECE, PIECE + 1, 2 * PIECE, 3 * PIECE + 17] {
        let plain = some_bytes(length);
        let (secret, file) = encrypt(&plain);
        let whole = decrypt_media(secret.clone(), key(&file).unwrap())
            .await
            .unwrap();
        for part in [977, 64 * 1024, PIECE, PIECE + 3, usize::MAX] {
            for (came, key) in [(&secret, key(&file)), (&plain, None)] {
                let case = format!("{length} bytes in parts of {part}");
                let mut answer = Script::in_parts(came, part.min(length + 1));
                // Empty parts are no end.
                answer.next.push_front(Next::Part(Vec::new()));
                answer.next.insert(1, Next::Part(Vec::new()));
                answer.next.push_back(Next::Part(Vec::new()));
                // An empty file cannot be read, and need not be.
                let fault = if length == 0 {
                    Fault::Unreadable
                } else {
                    Fault::None
                };
                let (page, _) = Page::new(fault);
                let passed = pass(answer, page, key, LIMIT, IDLE, PIECE).await;
                let (file, size, first) = passed
                    .unwrap_or_else(|refused| panic!("{case}: {refused:?}"))
                    .into_parts();
                assert!(*file == *whole, "{case}");
                assert_eq!(size, length as u64, "{case}");
                assert!(first == plain[..length.min(PIECE)], "{case}");
            }
        }
    }
}

#[tokio::test]
async fn only_as_many_of_the_first_bytes_are_kept_as_were_asked_for() {
    let plain = some_bytes(2 * PIECE);
    for (asked, kept) in [(64, 64), (PIECE, PIECE), (usize::MAX, PIECE)] {
        let (page, _) = Page::new(Fault::None);
        let answer = Script::in_parts(&plain, 64 * 1024);
        let passed = pass(answer, page, None, LIMIT, IDLE, asked).await;
        assert_eq!(passed.expect("a plain file").first(), &plain[..kept]);
    }
}

/// What comes is counted, not what the server says; a file of just the limit is taken.
#[tokio::test]
async fn a_download_ends_with_the_part_that_passes_the_limit() {
    let bytes = some_bytes(1000);
    for (limit, passes, asked) in [(1000, true, 11), (999, false, 10), (250, false, 3)] {
        let (page, _) = Page::new(Fault::None);
        let answer = Script::in_parts(&bytes, 100);
        let asked_for = answer.asked.clone();
        let passed = pass(answer, page, None, limit, IDLE, 64).await;
        if passes {
            assert_eq!(passed.expect("within the limit").size(), limit);
        } else {
            assert_eq!(passed.err(), Some(Refused::TooLarge(None)));
        }
        assert_eq!(*lock_or_recover(&asked_for), asked, "limit {limit}");
    }
}

/// The browser has no room for the file: it says so with a piece, or takes all of them
/// and has less, or something that cannot be read. None of it is a download.
#[tokio::test(start_paused = true)]
async fn a_file_the_browser_could_not_keep_is_refused_and_dropped() {
    let plain = some_bytes(2 * PIECE + 5);
    let (secret, file) = encrypt(&plain);
    for (case, fault, put_together) in [
        ("the first piece", Fault::Refuses(0), false),
        ("the last piece", Fault::Refuses(2), false),
        ("a byte is missing", Fault::Short, true),
        ("it cannot be read", Fault::Unreadable, true),
        ("reading does not end", Fault::Hangs, true),
    ] {
        for (came, key) in [(&secret, key(&file)), (&plain, None)] {
            let (page, seen) = Page::new(fault);
            let answer = Script::in_parts(came, 64 * 1024);
            let passed = pass(answer, page, key, LIMIT, IDLE, PIECE).await;
            assert_eq!(passed.err(), Some(Refused::Failed), "{case}");
            let seen = lock_or_recover(&seen);
            assert_eq!(seen.whole.is_some(), put_together, "{case}");
            assert!(seen.pieces.is_empty(), "{case}");
            assert!(
                seen.whole
                    .as_ref()
                    .is_none_or(|whole| whole.upgrade().is_none()),
                "{case}: the file is left"
            );
        }
    }
}

/// The time the app takes for a part (decrypting 20 MB) is not the network's idling.
#[tokio::test]
async fn the_time_a_part_takes_here_does_not_count_as_stalling() {
    let idle = Duration::from_millis(800);
    let answer = Script::new([
        Next::Slow(some_bytes(5000), Duration::from_millis(1000)),
        Next::Wait(Duration::from_millis(100)),
        Next::Part(some_bytes(5000)),
    ]);
    let (page, _) = Page::new(Fault::None);
    let passed = pass(answer, page, None, LIMIT, idle, 64).await;
    assert_eq!(passed.expect("it did not stall").size(), 10_000);
}
