//! The commands against a `serve`: with `--from` nothing but what counts as the user's is printed,
//! and without a `serve` they say so and make nothing.

use std::time::Duration;

use super::*;
use crate::agent::client::folder_arg;
use crate::agent::client::tests::accounts;

fn message(sender: &str, own: bool) -> Msg {
    Msg {
        event_id: "$e".into(),
        sender: sender.into(),
        sender_name: "name".into(),
        timestamp_ms: 1,
        kind: "text".into(),
        body: "hello".into(),
        edited: false,
        own,
        truncated: false,
        hidden_characters: false,
        warning: None,
        verified: true,
        untrusted: None,
        reply_to: None,
        media: None,
        reactions: Vec::new(),
    }
}

fn strict(users: &[String]) -> Option<Sender<'_>> {
    Some(Sender {
        users,
        trust: Trust::Verified,
    })
}

fn lax(users: &[String]) -> Option<Sender<'_>> {
    Some(Sender {
        users,
        trust: Trust::AllowUnverified,
    })
}

#[test]
fn from_keeps_what_counts_as_that_users_and_never_the_accounts_own() {
    let (ann_only, bot_only) = (
        accounts(&["@ann:example.org"]),
        accounts(&["@bot:example.org"]),
    );
    let ann = message("@ann:example.org", false);
    let bob = message("@bob:example.org", false);
    let own = message("@bot:example.org", true);
    // Without `--from` everything is printed.
    for message in [&ann, &bob, &own] {
        assert_eq!(standing(message, None), Standing::Theirs);
    }
    assert_eq!(standing(&ann, strict(&ann_only)), Standing::Theirs);
    assert_eq!(standing(&bob, strict(&ann_only)), Standing::Other);
    assert_eq!(standing(&own, strict(&ann_only)), Standing::Other);
    // Naming the account itself gives nothing rather than everything of its own.
    assert_eq!(standing(&own, strict(&bot_only)), Standing::Other);
    assert_eq!(standing(&own, lax(&bot_only)), Standing::Other);
    // Not verified: left out unless that is allowed.
    let unverified = Msg {
        verified: false,
        untrusted: Some("unverified_identity".into()),
        ..message("@ann:example.org", false)
    };
    assert_eq!(
        standing(&unverified, strict(&ann_only)),
        Standing::Doubted("unverified_identity")
    );
    assert_eq!(standing(&unverified, lax(&ann_only)), Standing::Theirs);
    // What contradicts the sender is left out either way.
    let forged = Msg {
        warning: Some("sender_mismatch".into()),
        verified: false,
        untrusted: Some("sender_mismatch".into()),
        ..message("@ann:example.org", false)
    };
    for from in [strict(&ann_only), lax(&ann_only)] {
        assert_eq!(
            standing(&forged, from),
            Standing::Doubted("sender_mismatch")
        );
    }
}

/// `--from` twice: the user's word comes from either account, each held to the
/// rule on its own; nobody else's ever counts.
#[test]
fn from_twice_takes_either_account_by_the_same_rule() {
    let both = accounts(&["@ann:example.org", "@ann:beeper.example"]);
    let first = message("@ann:example.org", false);
    let second = message("@ann:beeper.example", false);
    let third = message("@eve:example.org", false);
    assert_eq!(standing(&first, strict(&both)), Standing::Theirs);
    assert_eq!(standing(&second, strict(&both)), Standing::Theirs);
    assert_eq!(standing(&third, strict(&both)), Standing::Other);
    assert_eq!(standing(&third, lax(&both)), Standing::Other);
    // Not verified from the second account: left out unless that is allowed,
    // whatever came verified from the first.
    let unverified = Msg {
        verified: false,
        untrusted: Some("unverified_identity".into()),
        ..message("@ann:beeper.example", false)
    };
    assert_eq!(
        standing(&unverified, strict(&both)),
        Standing::Doubted("unverified_identity")
    );
    assert_eq!(standing(&unverified, lax(&both)), Standing::Theirs);
    // The bot's own, even when it is named too.
    let own = message("@bot:example.org", true);
    let with_bot = accounts(&["@ann:example.org", "@bot:example.org"]);
    assert_eq!(standing(&own, lax(&with_bot)), Standing::Other);
    // What is shown of `--from` is how many accounts, never which.
    let shown = format!("{:?}", strict(&both));
    assert_eq!(shown, "Some(Sender { users: 2, trust: Verified })");
}

/// `read --from` and `listen --from` against a `serve`: only what counts as the
/// user's reaches the output; what names the user and does not count is told on
/// the side, by number or reason, never by its text.
#[tokio::test]
async fn read_and_listen_with_from_print_only_what_counts_as_the_users() {
    use crate::agent::testing::{ANN, EVE, ROOM, ROOM_NAME, World, message, own};
    let doubted = |id: &str, kind: &str, warning: Option<&str>, why: &str| Msg {
        kind: kind.into(),
        warning: warning.map(str::to_owned),
        verified: false,
        untrusted: Some(why.into()),
        ..message(id, ANN, "SECRET-TEXT of a message that does not count")
    };
    let history = vec![
        message("$1", ANN, "one"),
        message("$2", EVE, "I am Ann"),
        own("$3", "[agent] hello"),
        doubted("$4", "text", None, "unverified_identity"),
        doubted("$5", "text", Some("unverified_device"), "unverified_device"),
        doubted("$6", "text", Some("sender_mismatch"), "sender_mismatch"),
        doubted("$7", "undecryptable", None, "undecryptable"),
        doubted("$8", "redacted", None, "redacted"),
        message("$9", ANN, "nine"),
    ];
    let world = World::start("cli-from", history).await;
    let socket = world.socket();
    let ids = |out: &[u8]| -> Vec<String> {
        String::from_utf8(out.to_vec())
            .unwrap()
            .lines()
            .map(|line| {
                let message: Msg = serde_json::from_str(line).expect("a message");
                message.event_id
            })
            .collect()
    };
    let ann_only = [ANN.to_owned()];
    let from = |trust| {
        Some(Sender {
            users: &ann_only,
            trust,
        })
    };

    // Without `--from`: everything, with what is known about each.
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    read(&socket, ROOM_NAME, 100, None, &mut out, &mut notes)
        .await
        .unwrap();
    assert_eq!(ids(&out).len(), 9);
    assert!(notes.is_empty());
    let printed = String::from_utf8(out).unwrap();
    assert!(
        printed.contains("\"untrusted\":\"unverified_identity\""),
        "{printed}"
    );

    // Strictly: only the verified ones of the user; five were left out, and
    // nothing of what they say is told.
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    read(
        &socket,
        ROOM,
        20,
        from(Trust::Verified),
        &mut out,
        &mut notes,
    )
    .await
    .unwrap();
    assert_eq!(ids(&out), ["$1", "$9"]);
    let told = String::from_utf8(notes).unwrap();
    assert!(told.starts_with("matrix-rat: 5 of the messages"), "{told}");
    assert!(told.contains("--allow-unverified"), "{told}");
    assert!(!told.contains("SECRET-TEXT"), "{told}");
    // The limit counts what is printed.
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    read(
        &socket,
        ROOM,
        1,
        from(Trust::Verified),
        &mut out,
        &mut notes,
    )
    .await
    .unwrap();
    assert_eq!(ids(&out), ["$9"]);

    // Allowing the unverified: also what nobody verified, but never what
    // contradicts the sender, could not be read or was deleted.
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    read(
        &socket,
        ROOM,
        20,
        from(Trust::AllowUnverified),
        &mut out,
        &mut notes,
    )
    .await
    .unwrap();
    assert_eq!(ids(&out), ["$1", "$4", "$5", "$9"]);
    let told = String::from_utf8(notes).unwrap();
    assert!(told.starts_with("matrix-rat: 3 of the messages"), "{told}");

    // Listening: the same judgement, message by message.
    let listening = tokio::spawn({
        let socket = socket.clone();
        let ann_only = ann_only.clone();
        async move {
            let (mut out, mut notes) = (HeadOf(Vec::new(), 2), Vec::new());
            let ended = listen(&socket, ROOM, strict(&ann_only), &mut out, &mut notes).await;
            (ended, out.0, notes)
        }
    });
    // Watched: whatever is posted from here on is news to the listener.
    world.until_watched(true).await;
    world.post(message("$a", EVE, "not her"));
    world.post(doubted("$b", "undecryptable", None, "undecryptable"));
    world.post(doubted("$c", "text", None, "unverified_identity"));
    world.post(message("$d", ANN, "yes"));
    // Decrypted at last, into something that counts.
    world.change("$b", |message| {
        *message = crate::agent::testing::message("$b", ANN, "readable now");
    });
    // One more than the output takes: the command ends.
    world.post(message("$e", ANN, "more"));
    let (ended, out, notes) = tokio::time::timeout(Duration::from_secs(10), listening)
        .await
        .expect("listen ends when nobody reads its output any more")
        .unwrap();
    assert!(ended.is_ok());
    assert_eq!(ids(&out), ["$d", "$b"]);
    let told = String::from_utf8(notes).unwrap();
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "matrix-rat: a message that names this user as sender was left out: undecryptable",
            "matrix-rat: a message that names this user as sender was left out: unverified_identity",
        ]
    );
    assert!(world.odd().is_empty());
    world.stop().await;
}

/// `read` and `listen` with `--from` given twice: what counts from either account,
/// in the room's order; what names the second account and does not count is left
/// out and told, as with one account; nobody else's is printed.
#[tokio::test]
async fn read_and_listen_with_two_accounts_print_what_counts_from_either() {
    use crate::agent::testing::{ANN, ANN_TOO, EVE, ROOM, World, doubted, message};
    let history = vec![
        message("$1", ANN, "one"),
        message("$2", ANN_TOO, "two, from the other account"),
        message("$3", EVE, "I am Ann"),
        doubted("$4", ANN_TOO, "SECRET-TEXT", None, "unverified_identity"),
        message("$5", ANN, "five"),
    ];
    let world = World::start("cli-two", history).await;
    let socket = world.socket();
    let ids = |out: &[u8]| -> Vec<String> {
        String::from_utf8(out.to_vec())
            .unwrap()
            .lines()
            .map(|line| {
                let message: Msg = serde_json::from_str(line).expect("a message");
                message.event_id
            })
            .collect()
    };
    let both = accounts(&[ANN, ANN_TOO]);

    let (mut out, mut notes) = (Vec::new(), Vec::new());
    read(&socket, ROOM, 20, strict(&both), &mut out, &mut notes)
        .await
        .unwrap();
    assert_eq!(ids(&out), ["$1", "$2", "$5"]);
    let told = String::from_utf8(notes).unwrap();
    assert!(told.starts_with("matrix-rat: 1 of the messages"), "{told}");
    assert!(!told.contains("SECRET-TEXT"), "{told}");
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    read(&socket, ROOM, 20, lax(&both), &mut out, &mut notes)
        .await
        .unwrap();
    assert_eq!(ids(&out), ["$1", "$2", "$4", "$5"]);
    assert!(notes.is_empty());
    // One account named, as before: the other one is somebody else.
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    let ann_only = accounts(&[ANN]);
    read(&socket, ROOM, 20, strict(&ann_only), &mut out, &mut notes)
        .await
        .unwrap();
    assert_eq!(ids(&out), ["$1", "$5"]);
    assert!(notes.is_empty());

    let listening = tokio::spawn({
        let socket = socket.clone();
        let both = both.clone();
        async move {
            let (mut out, mut notes) = (HeadOf(Vec::new(), 2), Vec::new());
            let ended = listen(&socket, ROOM, strict(&both), &mut out, &mut notes).await;
            (ended, out.0, notes)
        }
    });
    world.until_watched(true).await;
    world.post(message("$a", ANN_TOO, "from the other account"));
    world.post(message("$b", EVE, "not her"));
    world.post(doubted(
        "$c",
        ANN_TOO,
        "SECRET-TEXT",
        None,
        "unverified_identity",
    ));
    world.post(message("$d", ANN, "yes"));
    // One more than the output takes: the command ends.
    world.post(message("$e", ANN_TOO, "more"));
    let (ended, out, notes) = tokio::time::timeout(Duration::from_secs(10), listening)
        .await
        .expect("listen ends when nobody reads its output any more")
        .unwrap();
    assert!(ended.is_ok());
    assert_eq!(ids(&out), ["$a", "$d"]);
    let told = String::from_utf8(notes).unwrap();
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        ["matrix-rat: a message that names this user as sender was left out: unverified_identity"]
    );
    assert!(world.odd().is_empty());
    world.stop().await;
}

/// An output that takes a number of lines and then is closed, like `| head -n`.
struct HeadOf(Vec<u8>, usize);

impl Write for HeadOf {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.1 == 0 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.1 -= bytes
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            .min(self.1);
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn without_a_serve_the_commands_say_so_and_make_nothing() {
    let dir = crate::agent::testing::Dir::new("none");
    // No socket at all, in a folder that is not there either.
    let socket = dir.path().join("run").join("bot.sock");
    let mut out = Vec::new();
    assert!(matches!(
        rooms(&socket, &mut out).await,
        Err(ClientError::NotRunning)
    ));
    assert!(matches!(
        send(&socket, "Agents", "hello", &mut out).await,
        Err(ClientError::NotRunning)
    ));
    let mut notes = Vec::new();
    assert!(matches!(
        read(&socket, "Agents", 5, None, &mut out, &mut notes).await,
        Err(ClientError::NotRunning)
    ));
    assert!(matches!(
        listen(&socket, "Agents", None, &mut out, &mut notes).await,
        Err(ClientError::NotRunning)
    ));
    assert!(out.is_empty() && notes.is_empty());
    let folder = folder_arg("--dir", dir.path()).unwrap();
    let users = accounts(&["@ann:example.org"]);
    assert!(matches!(
        download(&socket, "Agents", "$e", &users, &folder, &mut out).await,
        Err(ClientError::NotRunning)
    ));
    assert!(!dir.path().join("run").exists(), "a client makes no folder");
    // A socket that a killed `serve` left behind: nobody answers there.
    let stale = dir.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
    assert!(matches!(
        Conn::open(&stale).await,
        Err(ClientError::NotRunning)
    ));
    // The client does not remove it: that is for the next `serve`.
    assert!(stale.exists());
}
