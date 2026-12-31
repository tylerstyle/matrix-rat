use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::MxcUri;
use url::Url;

use super::{
    LINEAR_GROW_STEP, LINEAR_GROW_THRESHOLD, PROGRESS, Progress, Refused, Thumb, bounded_get,
    bounded_get_idle, grow_bounded, media_url,
};
use crate::files;
use crate::matrix::media::tests::{serve, serve_on};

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

/// Fault proxy, media: through a proxy in front of a real homeserver that drips,
/// cuts or stalls a file's answer, a slow download goes on past the client's timeout,
/// a cut one fails, and a stalled one ends when idle.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn chaos_media_that_drips_is_cut_or_stalls() {
    use crate::matrix::chaos::{Fault, Proxy, Rule};

    async fn log_in(url: &str, config: Option<matrix_sdk::config::RequestConfig>) -> Client {
        let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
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
    let slow = bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
    assert_eq!(slow, Ok(Some(data.clone())));
    assert!(began.elapsed() > Duration::from_secs(2));

    proxy.clear();
    proxy.add(Rule::on("/download/", Fault::Truncate { at: 1000 }).times(1));
    let cut = bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
    assert_eq!(cut, Err(Refused::Failed));

    proxy.clear();
    proxy.add(Rule::on("/download/", Fault::Stall { after_head: true }).times(1));
    let began = crate::time::Instant::now();
    let stalled = bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(1)).await;
    assert_eq!(stalled, Err(Refused::Failed));
    assert!(began.elapsed() < Duration::from_secs(5));

    // And untouched, all of it.
    proxy.clear();
    let whole = bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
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

/// What the head of `http` says of answers that break off: `reqwest` tells it where the answer
/// says how long it is, also of a compressed one, whose length is that of the bytes as they were
/// sent. One that says nothing of it is not told from a whole one.
#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_breaks_off_is_an_error_where_the_answer_says_its_length() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // "hello", packed without making it smaller: 28 bytes for 5.
    let packed: &[u8] = &[
        0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, // The head of a gzip file.
        1, 5, 0, 0xfa, 0xff, b'h', b'e', b'l', b'l', b'o', // One block, as it is.
        0x86, 0xa6, 0x10, 0x36, 5, 0, 0, 0, // The check sum and the length.
    ];
    let of_28 = "Content-Encoding: gzip\r\nContent-Length: 28\r\n";
    // The answer, and what was read of it: `None` for a failed download.
    let whole = Some("hello");
    let cases: [(&str, &[u8], Option<&str>); 8] = [
        ("Content-Length: 5\r\n", b"hello", whole),
        ("Content-Length: 9\r\n", b"hello", None),
        (
            "Transfer-Encoding: chunked\r\n",
            b"5\r\nhello\r\n0\r\n\r\n",
            whole,
        ),
        ("Transfer-Encoding: chunked\r\n", b"5\r\nhello\r\n", None),
        // Whole, though what is read has fewer bytes than the answer says.
        (of_28, packed, whole),
        (of_28, &packed[..20], None),
        ("Content-Encoding: gzip\r\n", &packed[..14], None),
        // The one that nobody can tell.
        ("", b"hel", Some("hel")),
    ];
    for (extra, body, expected) in cases {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let head = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{extra}\r\n");
        let answer = [head.as_bytes(), body].concat();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await;
            socket.write_all(&answer).await.unwrap();
            let _ = socket.shutdown().await;
        });
        let url = Url::parse(&format!("http://{address}/file")).unwrap();
        let client = Client::builder()
            .homeserver_url(&url)
            .build()
            .await
            .unwrap();
        let got = bounded_get(&client, url, false, 1024, None).await;
        let expected = match expected {
            Some(read) => Ok(Some(read.as_bytes().to_vec())),
            None => Err(Refused::Failed),
        };
        assert_eq!(got, expected, "{extra:?}, {} bytes", body.len());
    }
}
