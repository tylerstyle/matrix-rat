use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use matrix_sdk::{Client, Room};

/// Out through a door that is always open.
fn way() -> super::Way {
    super::Way {
        door: Default::default(),
        number: matrix_sdk::ruma::TransactionId::new(),
    }
}

/// What it says if it fails.
async fn forward(client: &Client, from: &Room, to: &Room, id: &str) -> Result<(), String> {
    crate::matrix::moderation::forward_message(client, from, to, id, None, way())
        .await
        .map_err(|not_sent| not_sent.text)
}

/// A file forwarded between an encrypted and an unencrypted room is downloaded as long
/// as data comes, longer than the upload may take (it had a minute in all, as the
/// upload has, which cut a large file on a slow line), and one that stalls ends when
/// idle, not at its bound in all. The limits are short here: a second idle, a second
/// for the upload, twenty for the download.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_to_forward_is_downloaded_as_long_as_data_comes_and_ends_when_it_stalls() {
    use matrix_sdk::attachment::{AttachmentInfo, BaseFileInfo};
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::ruma::{UInt, room_id};
    use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PIECE: usize = 8 * 1024;
    const PIECES: usize = 10;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 8192];
                let head_end = loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&chunk[..n]);
                            if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break at + 4;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                let content_len: usize = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut body_read = req.len() - head_end;
                while body_read < content_len {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => body_read += n,
                    }
                }
                let path = head.split(' ').nth(1).unwrap_or("");
                let path = path.split('?').next().unwrap_or("");
                let json = |val: serde_json::Value| {
                    let s = val.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                        s.len()
                    )
                };
                let file_head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    PIECE * PIECES
                );
                if path.ends_with("/sync") {
                    let sync = json!({
                        "next_batch": "b1",
                        "rooms": { "join": { "!dst:localhost": {
                            "state": { "events": [] },
                            "timeline": { "events": [] }
                        } } }
                    });
                    let _ = sock.write_all(json(sync).as_bytes()).await;
                } else if path.ends_with("/versions") {
                    let _ = sock
                        .write_all(json(json!({ "versions": ["v1.11"] })).as_bytes())
                        .await;
                } else if path.ends_with("/config") {
                    let config = json!({ "m.upload.size": 500_000_000u64 });
                    let _ = sock.write_all(json(config).as_bytes()).await;
                } else if path.ends_with("/drips") {
                    // Steadily, two and a half seconds in all: longer than the upload's
                    // second, and far more than the idle rule asks for.
                    let _ = sock.write_all(file_head.as_bytes()).await;
                    for _ in 0..PIECES {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        if sock.write_all(&[b'd'; PIECE]).await.is_err() {
                            return;
                        }
                    }
                } else if path.ends_with("/stalls") {
                    // A piece, then nothing, the connection held open.
                    let _ = sock.write_all(file_head.as_bytes()).await;
                    let _ = sock.write_all(&[b's'; PIECE]).await;
                    let _ = sock.flush().await;
                    std::future::pending::<()>().await;
                } else if path.contains("/media/") && path.contains("/upload") {
                    let _ = sock
                        .write_all(
                            json(json!({ "content_uri": "mxc://localhost/uploaded" })).as_bytes(),
                        )
                        .await;
                } else if path.contains("/send/") {
                    let _ = sock
                        .write_all(json(json!({ "event_id": "$fwd:localhost" })).as_bytes())
                        .await;
                } else if path.contains("/state/m.room.encryption") || path.contains("/media/") {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let _ = sock.write_all(json(json!({})).as_bytes()).await;
                }
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: "@alice:localhost".try_into().unwrap(),
                device_id: "TEST".into(),
            },
            tokens: SessionTokens {
                access_token: "tok".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    let to_room = client.get_room(room_id!("!dst:localhost")).unwrap();
    let media = |id: &str| super::MediaForward {
        source: super::MediaSource::Plain(format!("mxc://localhost/{id}").try_into().unwrap()),
        filename: "clip.bin".to_owned(),
        body: "clip.bin".to_owned(),
        formatted: None,
        mimetype: Some("application/octet-stream".to_owned()),
        info: AttachmentInfo::File(BaseFileInfo {
            size: UInt::try_from(PIECE * PIECES).ok(),
        }),
        thumbnail_source: None,
        thumbnail_size: None,
    };
    let limits = super::ForwardLimits {
        download: Duration::from_secs(20),
        rest: Duration::from_secs(1),
        idle: Duration::from_secs(1),
    };

    let slow = super::forward_media_reupload_within(
        &client,
        &to_room,
        media("drips"),
        None,
        way(),
        limits,
    )
    .await
    .map_err(|not_sent| not_sent.text);
    assert_eq!(slow, Ok(()), "a download that goes on is not cut");

    let started = std::time::Instant::now();
    let stalled = super::forward_media_reupload_within(
        &client,
        &to_room,
        media("stalls"),
        None,
        way(),
        limits,
    )
    .await
    .map_err(|not_sent| not_sent.text);
    assert_eq!(
        stalled,
        Err("Could not forward media: downloading failed or took too long.".to_owned())
    );
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(8),
        "a stalled download ends when idle, not at its bound in all: {took:?}"
    );
}

/// Discriminates `L-1`, `downloads N2`, and `downloads N3` end-to-end on
/// `forward_media_reupload` -> `download_for_forward`:
/// - browser mode (`Some(budget)`) waits on the shared `ByteBudget`, enforces
///   `BIG_FILE`, and reports an honest `"larger than its sender declared"` error;
/// - native mode (`None`) stays unbounded (accepting declared `150 MB` and real
///   `> BIG_FILE` bytes) and uploads all received bytes.
#[tokio::test(flavor = "multi_thread")]
async fn forward_media_reupload_enforces_browser_budget_honest_errors_and_keeps_native_unbounded() {
    use std::sync::Arc;

    use matrix_sdk::attachment::{AttachmentInfo, BaseFileInfo};
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::ruma::{UInt, room_id};
    use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let small_body = Arc::new(b"hello-forward".to_vec());
    let two_mib = Arc::new(vec![0x3Cu8; 2 * 1024 * 1024]);
    let over_big = Arc::new(vec![0x7Au8; (crate::files::BIG_FILE as usize) + 2048]);
    let big_thumb = Arc::new(vec![0x5Au8; 1_300_000]);
    let uploaded_lens = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let s_small = Arc::clone(&small_body);
    let s_two = Arc::clone(&two_mib);
    let s_over = Arc::clone(&over_big);
    let s_thumb = Arc::clone(&big_thumb);
    let s_up = Arc::clone(&uploaded_lens);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let small = Arc::clone(&s_small);
            let two = Arc::clone(&s_two);
            let over = Arc::clone(&s_over);
            let thumb = Arc::clone(&s_thumb);
            let up = Arc::clone(&s_up);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 8192];
                let head_end = loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&chunk[..n]);
                            if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break at + 4;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                let content_len: usize = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut body_read = req.len() - head_end;
                while body_read < content_len {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => body_read += n,
                    }
                }
                let path = head.split(' ').nth(1).unwrap_or("");
                let path_only = path.split('?').next().unwrap_or("");
                let write_json = |val: serde_json::Value| -> Vec<u8> {
                    let s = val.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                        s.len()
                    )
                    .into_bytes()
                };
                let write_bytes = |data: &[u8]| -> Vec<u8> {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    )
                    .into_bytes()
                };
                if path_only.ends_with("/sync") {
                    let sync = json!({
                        "next_batch": "b1",
                        "rooms": {
                            "join": {
                                "!dst:localhost": {
                                    "state": { "events": [] },
                                    "timeline": { "events": [] }
                                }
                            }
                        }
                    });
                    let _ = sock.write_all(&write_json(sync)).await;
                } else if path_only.ends_with("/versions") {
                    let _ = sock
                        .write_all(&write_json(json!({ "versions": ["v1.11"] })))
                        .await;
                } else if path_only.ends_with("/config") {
                    let _ = sock
                        .write_all(&write_json(json!({ "m.upload.size": 500_000_000u64 })))
                        .await;
                } else if path_only.contains("/media/") && path_only.contains("/upload") {
                    up.lock().unwrap().push(body_read);
                    let _ = sock
                        .write_all(&write_json(
                            json!({ "content_uri": "mxc://localhost/uploaded" }),
                        ))
                        .await;
                } else if path_only.ends_with("/create") {
                    let _ = sock
                        .write_all(&write_json(
                            json!({ "content_uri": "mxc://localhost/uploaded" }),
                        ))
                        .await;
                } else if path_only.contains("/send/") {
                    let _ = sock
                        .write_all(&write_json(json!({ "event_id": "$fwd:localhost" })))
                        .await;
                } else if path_only.ends_with("/small") {
                    let _ = sock.write_all(&write_bytes(&small)).await;
                    let _ = sock.write_all(&small).await;
                } else if path_only.ends_with("/two") {
                    let _ = sock.write_all(&write_bytes(&two)).await;
                    let _ = sock.write_all(&two).await;
                } else if path_only.ends_with("/overbig") {
                    let _ = sock.write_all(&write_bytes(&over)).await;
                    let _ = sock.write_all(&over).await;
                } else if path_only.ends_with("/bigthumb") {
                    let _ = sock.write_all(&write_bytes(&thumb)).await;
                    let _ = sock.write_all(&thumb).await;
                } else if path_only.contains("/state/m.room.encryption")
                    || path_only.contains("/media/")
                {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let _ = sock.write_all(&write_json(json!({}))).await;
                }
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: "@alice:localhost".try_into().unwrap(),
                device_id: "TEST".into(),
            },
            tokens: SessionTokens {
                access_token: "tok".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    let to_room = client.get_room(room_id!("!dst:localhost")).unwrap();

    let make_media = |id: &str, declared: Option<u64>| super::MediaForward {
        source: super::MediaSource::Plain(format!("mxc://localhost/{id}").try_into().unwrap()),
        filename: "clip.bin".to_owned(),
        body: "clip.bin".to_owned(),
        formatted: None,
        mimetype: Some("application/octet-stream".to_owned()),
        info: AttachmentInfo::File(BaseFileInfo {
            size: declared.and_then(|s| UInt::try_from(s).ok()),
        }),
        thumbnail_source: None,
        thumbnail_size: None,
    };

    // 1. L-1: Browser mode waits on shared ByteBudget while held, then succeeds once released.
    let budget = crate::matrix::media::ByteBudget::new(128);
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    let c1 = client.clone();
    let r1 = to_room.clone();
    let b1 = budget.clone();
    let task = tokio::spawn(async move {
        super::forward_media_reupload(&c1, &r1, make_media("small", Some(13)), Some(&b1), way())
            .await
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !task.is_finished(),
        "forward_media_reupload bypassed shared ByteBudget"
    );
    drop(exclusive);
    task.await.unwrap().expect("queued forward must succeed");
    assert_eq!(*uploaded_lens.lock().unwrap(), vec![small_body.len()]);

    // 2. N3: Browser under-declared forward reports honest message (not "up to 20 MB").
    let liar_err = super::forward_media_reupload(
        &client,
        &to_room,
        make_media("two", Some(15_000)),
        Some(&budget),
        way(),
    )
    .await
    .unwrap_err()
    .text;
    assert!(
        liar_err.contains("larger than its sender declared") && !liar_err.contains("up to 20"),
        "unexpected under-declared forward error: {liar_err}"
    );

    // 3. Browser > BIG_FILE forward fails with the 20 MB browser limit.
    let cap_err = super::forward_media_reupload(
        &client,
        &to_room,
        make_media("overbig", None),
        Some(&budget),
        way(),
    )
    .await
    .unwrap_err()
    .text;
    assert!(
        cap_err.contains("too large") && cap_err.contains("20 MB"),
        "unexpected browser-cap forward error: {cap_err}"
    );

    // 4. N2 + R3-11: Native mode (budget = None) keeps forwards and their thumbnails
    //    unbounded, ignoring declared > 100 MB and forwarding both the > 20 MB body
    //    and a 1.3 MB sender thumbnail.
    uploaded_lens.lock().unwrap().clear();
    let mut native_media = make_media("overbig", Some(150_000_000));
    native_media.thumbnail_source =
        Some(super::MediaSource::Plain("mxc://localhost/bigthumb".into()));
    native_media.thumbnail_size = Some((
        UInt::from(320u32),
        UInt::from(240u32),
        "image/jpeg".to_owned(),
    ));
    super::forward_media_reupload(&client, &to_room, native_media, None, way())
        .await
        .expect("native forward must stay unbounded");
    let mut got = uploaded_lens.lock().unwrap().clone();
    got.sort_unstable();
    assert_eq!(got, vec![big_thumb.len(), over_big.len()]);

    // Browser mode keeps the 1 MiB thumbnail cap (drops the 1.3 MB thumbnail cleanly
    // while still forwarding the main attachment).
    uploaded_lens.lock().unwrap().clear();
    let mut browser_thumb = make_media("small", Some(13));
    browser_thumb.thumbnail_source =
        Some(super::MediaSource::Plain("mxc://localhost/bigthumb".into()));
    browser_thumb.thumbnail_size = Some((
        UInt::from(320u32),
        UInt::from(240u32),
        "image/jpeg".to_owned(),
    ));
    super::forward_media_reupload(&client, &to_room, browser_thumb, Some(&budget), way())
        .await
        .expect("browser forward with oversized thumbnail drops thumbnail and succeeds");
    assert_eq!(*uploaded_lens.lock().unwrap(), vec![small_body.len()]);
}

/// Two rooms that are not encrypted (what counts is how each event came), and a server
/// that takes messages.
async fn two_rooms() -> (crate::matrix::spaces::fake::Server, Client, Room, Room) {
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    let server = fake::Server::answering(
        json!({ "join": {
            "!from:localhost": fake::joined(false, vec![]),
            "!to:localhost": fake::joined(false, vec![]),
        } }),
        Box::new(|request| {
            if request.path.contains("/send/") {
                return Some(fake::Reply::Json(
                    json!({ "event_id": "$sent" }).to_string(),
                ));
            }
            let asked = request.path.contains("/state/m.room.encryption");
            asked.then(|| {
                let none = json!({ "errcode": "M_NOT_FOUND", "error": "none" });
                fake::Reply::Status(404, none.to_string())
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let from = client.get_room(room_id!("!from:localhost")).unwrap();
    let to = client.get_room(room_id!("!to:localhost")).unwrap();
    (server, client, from, to)
}

/// What goes out when a message that says `sent` is forwarded, for one that has an edit
/// to `clear`, which came in the clear:
/// - the message came encrypted,
/// - it did, and has an older edit to `edited` that did as well,
/// - it came in the clear.
async fn forwarded(
    sent: serde_json::Value,
    edited: serde_json::Value,
    clear: serde_json::Value,
) -> Vec<serde_json::Value> {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, message};

    let (server, client, from, to) = two_rooms().await;
    let sent = |id, came| event(&message(id, sent.clone()), came);
    let clear = |id, of| event(&edit(id, of, 3_000, clear.clone()), InTheClear);
    let kept = [
        sent("$sealed", Encrypted),
        clear("$1", "$sealed"),
        sent("$changed", Encrypted),
        event(&edit("$2", "$changed", 2_000, edited), Encrypted),
        clear("$3", "$changed"),
        sent("$open", InTheClear),
        clear("$4", "$open"),
    ];
    keep(&from, &kept).await;
    for id in ["$sealed", "$changed", "$open"] {
        forward(&client, &from, &to, id).await.unwrap();
    }
    server
        .requests()
        .iter()
        .filter(|request| request.path.contains("/send/m.room.message/"))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect()
}

/// What goes out when a message is forwarded is what the timeline shows of it: the
/// newest edit that counts, else the message as it was sent.
#[tokio::test]
async fn a_text_is_forwarded_with_only_the_edits_that_count() {
    use crate::matrix::search::testing::text;

    let out = forwarded(text("as sent"), text("as edited"), text("in the clear")).await;
    let bodies: Vec<_> = out.iter().map(|content| &content["body"]).collect();
    assert_eq!(bodies, ["as sent", "as edited", "in the clear"]);
}

#[tokio::test]
async fn a_file_is_forwarded_with_only_the_edits_that_count() {
    use serde_json::json;

    let picture = |name: &str| {
        json!({
            "msgtype": "m.image",
            "body": format!("{name}.png"),
            "url": format!("mxc://localhost/{name}"),
        })
    };
    let out = forwarded(picture("sent"), picture("edited"), picture("clear")).await;
    let files: Vec<_> = out
        .iter()
        .map(|content| (&content["body"], &content["url"]))
        .collect();
    assert_eq!(
        files,
        [
            (&json!("sent.png"), &json!("mxc://localhost/sent")),
            (&json!("edited.png"), &json!("mxc://localhost/edited")),
            (&json!("clear.png"), &json!("mxc://localhost/clear")),
        ]
    );
}

/// An encrypted file is fetched first to be sent on to a room that is not encrypted: the
/// one of the message is asked for.
#[tokio::test]
async fn the_file_fetched_to_be_forwarded_is_that_of_an_edit_only_if_it_counts() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, message};
    use serde_json::json;

    let (server, client, from, to) = two_rooms().await;
    let picture = |name: &str| {
        json!({
            "msgtype": "m.image",
            "body": format!("{name}.png"),
            "file": {
                "url": format!("mxc://localhost/{name}"),
                "v": "v2",
                "key": {
                    "alg": "A256CTR", "ext": true, "key_ops": ["encrypt", "decrypt"],
                    "kty": "oct", "k": "aWF6-32KGYaC3A_FEUCk1Bt0JA37zP0wrStgmdCaW-0",
                },
                "iv": "w+sE15fzSc0AAAAAAAAAAA",
                "hashes": { "sha256": "fdSLu/YkRx3Wyh3KQabP3rd6+SFiKg5lsJZQHtkSAYA" },
            },
        })
    };
    let kept = [
        event(&message("$sealed", picture("sent")), Encrypted),
        event(&edit("$1", "$sealed", 2_000, picture("clear")), InTheClear),
    ];
    keep(&from, &kept).await;
    // (What this server answers is not that file.)
    let forwarded = forward(&client, &from, &to, "$sealed").await;
    assert!(forwarded.is_err());
    let requests = server.requests();
    let fetched: Vec<_> = requests
        .iter()
        .filter_map(|request| request.path.rsplit_once("/download/localhost/"))
        .map(|(_, name)| name)
        .collect();
    assert_eq!(fetched, ["sent"]);
}

/// The browser's requests have no end of their own. A pin and a forward have one: the server
/// may have taken the change all the same, and only where it was still asked for the
/// message is it known that nothing went out.
#[tokio::test]
async fn a_pin_or_a_forward_without_an_answer_is_not_waited_for_for_ever() {
    use std::pin::Pin;

    use crate::matrix::search::testing::Came::InTheClear;
    use crate::matrix::search::testing::{event, keep, message, text};
    use crate::matrix::spaces::fake;
    use matrix_sdk::attachment::{AttachmentInfo, BaseFileInfo};
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    type Doing<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;

    const PINS: &str = "/state/m.room.pinned_events";
    const SENDS: &str = "/send/";
    for (command, silent, says) in [
        (
            "pin",
            PINS,
            "It is not known whether the message was pinned",
        ),
        (
            "unpin",
            PINS,
            "It is not known whether the message was unpinned",
        ),
        (
            "forward $text",
            SENDS,
            "It is not known whether the message was forwarded",
        ),
        (
            "forward $file",
            SENDS,
            "It is not known whether the message was forwarded",
        ),
        (
            "forward its bytes",
            SENDS,
            "It is not known whether it was forwarded",
        ),
        (
            "forward $elsewhere",
            "/event/",
            "Could not forward that message",
        ),
    ] {
        let pinned = fake::state("m.room.pinned_events", "", json!({ "pinned": ["$old"] }));
        let server = fake::Server::answering(
            json!({ "join": {
                "!from:localhost": fake::joined(false, vec![pinned]),
                "!to:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(move |request| {
                let path = request.path.as_str();
                if path.contains(silent) {
                    Some(fake::Reply::Never)
                } else if fake::asks_for_the_limit(request) {
                    Some(fake::Reply::Json(fake::UPLOADS.into()))
                } else if path.contains("/state/m.room.encryption") {
                    let none = r#"{"errcode":"M_NOT_FOUND","error":"none"}"#;
                    Some(fake::Reply::Status(404, none.into()))
                } else if path.contains("/upload") {
                    let uri = r#"{"content_uri":"mxc://localhost/new"}"#;
                    Some(fake::Reply::Json(uri.into()))
                } else {
                    // (Its bytes are any.)
                    let download = path.contains("/download/");
                    download.then(|| fake::Reply::Json("bytes".into()))
                }
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let from = client.get_room(room_id!("!from:localhost")).unwrap();
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        let file = json!({
            "msgtype": "m.file", "body": "a.bin", "url": "mxc://localhost/a",
        });
        let kept = [
            event(&message("$text", text("hello")), InTheClear),
            event(&message("$file", file), InTheClear),
        ];
        keep(&from, &kept).await;
        let media = super::MediaForward {
            source: super::MediaSource::Plain("mxc://localhost/a".into()),
            filename: "a.bin".to_owned(),
            body: "a.bin".to_owned(),
            formatted: None,
            mimetype: None,
            info: AttachmentInfo::File(BaseFileInfo { size: None }),
            thumbnail_source: None,
            thumbnail_size: None,
        };
        let cache = std::sync::Arc::default();
        let mut doing: Doing = match command.split_once(' ') {
            None => {
                let (id, pinned) = match command {
                    "pin" => ("$text", true),
                    _ => ("$old", false),
                };
                let pin = crate::matrix::moderation::pin(&from, id, pinned, &cache);
                Box::pin(async { pin.await.map(drop) })
            }
            Some((_, "its bytes")) => {
                let forward = super::forward_media_reupload(&client, &to, media, None, way());
                Box::pin(async { forward.await.map_err(|not_sent| not_sent.text) })
            }
            Some((_, id)) => Box::pin(forward(&client, &from, &to, id)),
        };
        let asked = async {
            while !server.requests().iter().any(|r| r.path.contains(silent)) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            said = &mut doing => panic!("{command}: {said:?} before it asked"),
            asked = tokio::time::timeout(Duration::from_secs(20), asked) => {
                asked.expect("it asks");
            }
        }
        // Nothing answers from here on: the clock goes straight to the next limit.
        tokio::time::pause();
        let said = tokio::time::timeout(Duration::from_secs(90), doing)
            .await
            .unwrap_or_else(|_| panic!("{command}: waited for ever"));
        tokio::time::resume();
        let says = format!("{says}: the server did not answer in time");
        assert_eq!(said, Err(says), "{command}");
    }
}

/// Of a big file that would be a lot.
#[tokio::test]
async fn nothing_is_fetched_for_a_forward_that_could_not_go_out() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    let rooms = json!({ "join": {
        "!from:localhost": fake::joined(false, vec![]),
        "!to:localhost": fake::joined(false, vec![]),
    } });
    let server = fake::Server::start(rooms).await;
    let client = fake::impatient_client(&server, Duration::from_secs(5)).await;
    let from = client.get_room(room_id!("!from:localhost")).unwrap();
    let to = client.get_room(room_id!("!to:localhost")).unwrap();
    let session = crate::matrix::outbox::ByHand::quick();
    session.ends();
    let way = super::Way {
        door: crate::matrix::direct::Door::of(&session),
        ..way()
    };
    let asked = server.requests().len();
    let not_sent =
        crate::matrix::moderation::forward_message(&client, &from, &to, "$away", None, way);
    let not_sent = not_sent.await.unwrap_err();
    let why = "Could not forward that message: the session has ended";
    assert_eq!(not_sent.text, why);
    assert_eq!(server.requests().len(), asked, "something was fetched");
}

/// What the server says to that is written down, so the page that has the place now would find
/// its store written to.
#[tokio::test]
async fn nobody_waits_behind_the_write_fence_to_hear_whether_a_room_is_encrypted() {
    use crate::matrix::search::testing::Came::InTheClear;
    use crate::matrix::search::testing::{event, keep, message};
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    for (id, kind, what) in [
        ("$picture", "m.room.message", "media"),
        ("$sticker", "m.sticker", "sticker"),
    ] {
        let asks = |request: &fake::Request| request.path.contains("/state/m.room.encryption");
        let rooms = json!({ "join": {
            "!from:localhost": fake::joined(false, vec![]),
            "!to:localhost": fake::joined(false, vec![]),
        } });
        let silent = Box::new(move |request: &_| asks(request).then_some(fake::Reply::Never));
        let server = fake::Server::answering(rooms, silent).await;
        let client = fake::waiting_client(&server).await;
        let from = client.get_room(room_id!("!from:localhost")).unwrap();
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        let info = json!({ "mimetype": "image/png", "size": 5, "w": 1, "h": 1 });
        let mut picture = message(
            id,
            json!({
                "msgtype": "m.image", "body": "a.png", "url": "mxc://localhost/a", "info": info,
            }),
        );
        picture["type"] = json!(kind);
        keep(&from, &[event(&picture, InTheClear)]).await;

        let fence = tokio::sync::watch::Sender::new(false);
        let way = super::Way {
            door: crate::matrix::direct::Door::behind(&fence),
            ..way()
        };
        let forward =
            crate::matrix::moderation::forward_message(&client, &from, &to, id, None, way);
        let mut forward = std::pin::pin!(forward);
        let is_asked = async {
            while !server.requests().iter().any(asks) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            ended = &mut forward => panic!("{id}: {:?}", ended.map_err(|e| e.text)),
            () = is_asked => {}
        }
        fence.send_replace(true);
        let ended = crate::wakers::now(forward).await;
        let not_sent = ended.expect("it is given up at once").unwrap_err();
        let why = format!("Could not forward that {what}: another tab is in use");
        assert_eq!(not_sent.text, why);
    }
}

/// Nor does anybody ask it while the page is paused.
#[tokio::test]
async fn the_end_of_a_pause_comes_before_the_question_whether_a_room_is_encrypted() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    let none = fake::Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":"none"}"#.into());
    let asks = |request: &fake::Request| request.path.contains("/state/m.room.encryption");
    let answer = Box::new(move |request: &_| asks(request).then(|| none.clone()));
    let rooms = json!({ "join": { "!to:localhost": fake::joined(false, vec![]) } });
    let server = fake::Server::answering(rooms, answer).await;
    let client = fake::waiting_client(&server).await;
    let to = client.get_room(room_id!("!to:localhost")).unwrap();
    let session = crate::matrix::outbox::ByHand::quick();
    session.pause();
    let way = super::Way {
        door: crate::matrix::direct::Door::of(&session),
        ..way()
    };
    let mut said = std::pin::pin!(super::encrypts(&way, &to, "forward that media"));
    let waits = tokio::time::timeout(Duration::from_millis(400), said.as_mut()).await;
    assert!(waits.is_err(), "{waits:?}");
    assert!(!server.requests().iter().any(asks));
    session.resume();
    assert_eq!(said.await, Ok(false));
}

/// A picture or a sticker goes as it is into a room that is not encrypted, and nowhere while
/// nobody says whether that one is. (Of a text the SDK asks it, and once.)
#[tokio::test]
async fn no_file_is_forwarded_to_a_room_that_nobody_can_say_is_not_encrypted() {
    use crate::matrix::search::testing::Came::InTheClear;
    use crate::matrix::search::testing::{event, keep, message, text};
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    const ASKS: &str = "/state/m.room.encryption";
    let none = fake::Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":"none"}"#.into());
    let broken = fake::Reply::Status(500, r#"{"errcode":"M_UNKNOWN","error":"no"}"#.into());
    // What the first question is answered, and what one after it is, as the SDK asks one
    // before it sends: the event would be encrypted then, and the file in it is not.
    let encrypted = fake::Reply::Json(r#"{"algorithm":"m.megolm.v1.aes-sha2"}"#.into());
    for (answer, later, says) in [
        (broken.clone(), encrypted, None),
        (fake::Reply::Never, fake::Reply::Never, None),
        (broken.clone(), broken, None),
        (none.clone(), none, Some(false)),
    ] {
        for (id, what) in [
            ("$picture", "media"),
            ("$sticker", "sticker"),
            ("$text", "message"),
        ] {
            let answered = !matches!(answer, fake::Reply::Never);
            // (The SDK's question before a text ends with FORWARD_TIMEOUT only.)
            if id == "$text" && !answered {
                continue;
            }
            let (reply, later) = (answer.clone(), later.clone());
            let first = std::sync::atomic::AtomicBool::new(true);
            let server = fake::Server::answering(
                json!({ "join": {
                    "!from:localhost": fake::joined(false, vec![]),
                    "!to:localhost": fake::joined(false, vec![]),
                } }),
                Box::new(move |request| {
                    let path = request.path.as_str();
                    if path.contains(ASKS) {
                        match first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                            true => Some(reply.clone()),
                            false => Some(later.clone()),
                        }
                    } else if path.contains("/send/") {
                        Some(fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
                    } else if path.ends_with("/members") {
                        Some(fake::Reply::Json(r#"{"chunk":[]}"#.into()))
                    } else {
                        None
                    }
                }),
            )
            .await;
            let client = match answered {
                true => fake::impatient_client(&server, Duration::from_secs(30)).await,
                false => fake::waiting_client(&server).await,
            };
            let from = client.get_room(room_id!("!from:localhost")).unwrap();
            let to = client.get_room(room_id!("!to:localhost")).unwrap();
            let info = json!({ "mimetype": "image/png", "size": 5, "w": 1, "h": 1 });
            let picture = json!({
                "msgtype": "m.image", "body": "a.png", "url": "mxc://localhost/a", "info": info,
            });
            let mut sticker = message(
                "$sticker",
                json!({ "body": "cat", "url": "mxc://localhost/cat", "info": info }),
            );
            sticker["type"] = json!("m.sticker");
            let kept = [
                event(&message("$picture", picture), InTheClear),
                event(&sticker, InTheClear),
                event(&message("$text", text("hello")), InTheClear),
            ];
            keep(&from, &kept).await;
            let asked = |what: &str| {
                let requests = server.requests();
                requests.iter().filter(|r| r.path.contains(what)).count()
            };
            let forward = forward(&client, &from, &to, id);
            let said = tokio::time::timeout(Duration::from_secs(20), forward)
                .await
                .unwrap_or_else(|_| panic!("{id}: waited for the server"));
            if says == Some(false) {
                assert_eq!(said, Ok(()), "{id}");
                assert_eq!(asked("/send/"), 1, "{id}");
            } else {
                let why = said.unwrap_err();
                assert!(
                    why.starts_with(&format!("Could not forward that {what}: ")),
                    "{why}"
                );
                if id != "$text" {
                    assert!(why.ends_with("does not say whether that room is encrypted."));
                }
                assert_eq!(asked("/send/"), 0, "{id}");
            }
            assert_eq!(
                (asked("/media/v3/upload"), asked("/download/")),
                (0, 0),
                "{id}"
            );
            assert_eq!(asked(ASKS), 1, "{id}");
        }
    }
}

/// A picture or a sticker has content, whatever its sender says of its size: one that comes without
/// a byte is not sent on as an empty one, and the user hears of it. Another file may be empty.
#[tokio::test]
async fn a_picture_that_comes_empty_is_not_sent_on_and_the_user_hears_of_it() {
    use crate::matrix::search::testing::Came::InTheClear;
    use crate::matrix::search::testing::{event, keep, message};
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    let failed = "Could not forward media: downloading failed or took too long.";
    for (kind, msgtype, size, expected) in [
        ("m.room.message", "m.image", None, Err(failed.to_owned())),
        ("m.room.message", "m.image", Some(0), Err(failed.to_owned())),
        ("m.sticker", "m.image", None, Err(failed.to_owned())),
        ("m.sticker", "m.image", Some(0), Err(failed.to_owned())),
        ("m.room.message", "m.file", None, Ok(())),
    ] {
        let server = fake::Server::answering(
            json!({ "join": {
                "!from:localhost": fake::joined(false, vec![]),
                "!to:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(|request| {
                let path = request.path.as_str();
                let reply = if path.contains("/download/") {
                    ""
                } else if fake::asks_for_the_limit(request) {
                    fake::UPLOADS
                } else if path.ends_with("/media/v3/upload") {
                    r#"{"content_uri":"mxc://localhost/uploaded"}"#
                } else if path.contains("/send/") {
                    r#"{"event_id":"$sent"}"#
                } else if path.contains("/state/m.room.encryption") {
                    // So the file is fetched, to be encrypted for that room.
                    r#"{"algorithm":"m.megolm.v1.aes-sha2"}"#
                } else if path.ends_with("/members") {
                    r#"{"chunk":[]}"#
                } else if path.ends_with("/keys/query") {
                    return Some(fake::nobody_has_a_device(request));
                } else {
                    return None;
                };
                Some(fake::Reply::Json(reply.to_owned()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let from = client.get_room(room_id!("!from:localhost")).unwrap();
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        let mut info = json!({ "mimetype": "image/png", "w": 1, "h": 1 });
        if let Some(size) = size {
            info["size"] = json!(size);
        }
        let mut sent = message(
            "$empty",
            json!({ "msgtype": msgtype, "body": "a", "url": "mxc://localhost/a", "info": info }),
        );
        sent["type"] = json!(kind);
        keep(&from, &[event(&sent, InTheClear)]).await;

        let what = format!("{kind}, {msgtype}, {size:?}");
        assert_eq!(
            forward(&client, &from, &to, "$empty").await,
            expected,
            "{what}"
        );
        let asked = |part: &str| {
            let requests = server.requests();
            requests.iter().filter(|r| r.path.contains(part)).count()
        };
        let went = usize::from(expected.is_ok());
        assert_eq!(asked("/download/"), 1, "{what}");
        assert_eq!(
            (asked("/media/v3/upload"), asked("/send/")),
            (went, went),
            "{what}"
        );
    }
}

/// The preview of a file that is fetched to be sent on can come without a byte, while the server
/// makes it, and an encrypted one can be empty and whole: the file goes without one then, not with
/// an empty one.
#[tokio::test]
async fn a_file_goes_on_without_the_preview_that_came_empty() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::attachment::{AttachmentInfo, BaseImageInfo};
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::{UInt, mxc_uri, room_id};
    use matrix_sdk_base::crypto::AttachmentEncryptor;
    use serde_json::json;
    use std::io::Read;

    let address = mxc_uri!("mxc://localhost/preview");
    let mut nothing = std::io::empty();
    let mut encryptor = AttachmentEncryptor::new(&mut nothing);
    encryptor.read_to_end(&mut Vec::new()).unwrap();
    let keys = encryptor.finish();
    let empty = EncryptedFile::new(address.to_owned(), keys.encryption_info, keys.hashes);
    let empty = super::MediaSource::Encrypted(Box::new(empty));
    let plain = super::MediaSource::Plain(address.to_owned());
    for (source, preview, goes_with_it) in [
        (&plain, "a preview", true),
        (&plain, "", false),
        (&empty, "", false),
    ] {
        let server = fake::Server::answering(
            json!({ "join": { "!to:localhost": fake::joined(false, vec![]) } }),
            Box::new(move |request| {
                let path = request.path.as_str();
                let reply = if path.ends_with("/localhost/file") {
                    "a picture"
                } else if path.ends_with("/localhost/preview") {
                    preview
                } else if fake::asks_for_the_limit(request) {
                    fake::UPLOADS
                } else if path.ends_with("/media/v3/upload") {
                    r#"{"content_uri":"mxc://localhost/uploaded"}"#
                } else if path.contains("/send/") {
                    r#"{"event_id":"$sent"}"#
                } else if path.contains("/state/m.room.encryption") {
                    let none = r#"{"errcode":"M_NOT_FOUND","error":"none"}"#;
                    return Some(fake::Reply::Status(404, none.to_owned()));
                } else {
                    return None;
                };
                Some(fake::Reply::Json(reply.to_owned()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        let media = super::MediaForward {
            source: super::MediaSource::Plain("mxc://localhost/file".into()),
            filename: "a.png".to_owned(),
            body: "a.png".to_owned(),
            formatted: None,
            mimetype: Some("image/png".to_owned()),
            info: AttachmentInfo::Image(BaseImageInfo {
                size: Some(UInt::from(9u32)),
                ..Default::default()
            }),
            thumbnail_source: Some(source.clone()),
            thumbnail_size: Some((UInt::from(4u32), UInt::from(3u32), "image/png".to_owned())),
        };
        let sent = super::forward_media_reupload(&client, &to, media, None, way()).await;
        assert!(sent.is_ok(), "{preview:?}");
        let requests = server.requests();
        let uploads = requests
            .iter()
            .filter(|r| r.path.ends_with("/media/v3/upload"));
        assert_eq!(
            uploads.count(),
            1 + usize::from(goes_with_it),
            "{preview:?}"
        );
        let message = requests.iter().find(|r| r.path.contains("/send/")).unwrap();
        let content: serde_json::Value = serde_json::from_str(&message.body).unwrap();
        let has_one = content["info"].get("thumbnail_url").is_some();
        assert_eq!(has_one, goes_with_it, "{content}");
    }
}
