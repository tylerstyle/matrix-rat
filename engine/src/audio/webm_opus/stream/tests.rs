use super::WebmOpusStream;
use crate::audio::webm_opus::tests::{
    CHROMIUM_WEBM_HEX, FFMPEG_WEBM_HEX, FIREFOX_WEBM_HEX, decode_hex, ebml_elem,
    minimal_ebml_header,
};
use crate::audio::webm_opus::{
    DEFAULT_MAX_OUTPUT, RemuxError, remux_bounded, remux_salvage_bounded,
};

#[test]
fn streaming_remux_matches_slice_remux_byte_for_byte_across_chunk_splits() {
    let fixtures = [
        ("chromium", decode_hex(CHROMIUM_WEBM_HEX)),
        ("ffmpeg", decode_hex(FFMPEG_WEBM_HEX)),
        ("firefox", decode_hex(FIREFOX_WEBM_HEX)),
    ];

    for (name, webm) in &fixtures {
        let expected = remux_bounded(webm, DEFAULT_MAX_OUTPUT).expect(name);
        for chunk_size in [1usize, 3, 7, 19, 64, 256, webm.len()] {
            let mut stream =
                WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, webm.len());
            for chunk in webm.chunks(chunk_size) {
                stream.push(chunk).expect(name);
            }
            let got = stream.finish(false).expect(name);
            assert_eq!(got.ogg, expected.ogg, "{name} chunk_size={chunk_size}");
            assert_eq!(got.duration, expected.duration);
            assert_eq!(got.channels, expected.channels);
            assert_eq!(got.pre_skip, expected.pre_skip);
            assert_eq!(got.packets, expected.packets);
        }

        // Truncated tail rejected strictly, salvaged identically to `remux_salvage_bounded`.
        let truncated = &webm[..webm.len() - 5];
        let expected_salvage = remux_salvage_bounded(truncated, DEFAULT_MAX_OUTPUT).expect(name);
        let mut strict =
            WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, truncated.len());
        for chunk in truncated.chunks(13) {
            strict.push(chunk).expect(name);
        }
        assert_eq!(strict.finish(false).unwrap_err(), RemuxError::Malformed);

        let mut salvage =
            WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, truncated.len());
        for chunk in truncated.chunks(13) {
            salvage.push(chunk).expect(name);
        }
        let got_salvage = salvage.finish(true).expect(name);
        assert_eq!(got_salvage.ogg, expected_salvage.ogg);
        assert_eq!(got_salvage.duration, expected_salvage.duration);
        assert_eq!(got_salvage.packets, expected_salvage.packets);
    }

    // Corrupt 0x00 trailing byte fails immediately even in salvage mode.
    let mut corrupt = decode_hex(CHROMIUM_WEBM_HEX);
    corrupt.push(0x00);
    let mut s = WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, corrupt.len());
    assert_eq!(s.push(&corrupt).unwrap_err(), RemuxError::Malformed);

    // Input cap enforced during streaming push without buffering past `max_input`.
    let webm = decode_hex(CHROMIUM_WEBM_HEX);
    let mut capped = WebmOpusStream::new(64, DEFAULT_MAX_OUTPUT, 64);
    let mut err = None;
    for chunk in webm.chunks(16) {
        if let Err(e) = capped.push(chunk) {
            err = Some(e);
            break;
        }
    }
    assert_eq!(err, Some(RemuxError::TooLarge));
}

#[test]
fn streaming_remux_keeps_scratch_buffer_tiny_on_multi_megabyte_recording() {
    // Build a ~2.5 MiB streaming WebM/Opus recording (2,500 clusters × ~1 KiB each)
    // and stream it in 8 KiB chunks (matching MediaRecorder's 1 s chunks at 64 kbps).
    // The rolling EBML scratch buffer must stay O(one chunk) instead of holding the full
    // recording alongside the Ogg output (A1-6).
    let opus_head = [
        b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0,
    ];
    let track = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[1]),
            ebml_elem(&[0x83], &[2]),
            ebml_elem(&[0x86], b"A_OPUS"),
            ebml_elem(&[0x63, 0xA2], &opus_head),
        ]
        .concat(),
    );
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track);
    // 20 ms mono Opus packet (~160 bytes = 64 kbps).
    let mut pkt = vec![0x81, 0x00, 0x00, 0x00, 0xF8];
    pkt.extend(std::iter::repeat_n(0xABu8, 155));
    let simple_block = ebml_elem(&[0xA3], &pkt);

    let mut cluster = vec![
        0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ];
    cluster.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
    for _ in 0..8 {
        cluster.extend_from_slice(&simple_block);
    }

    let total_clusters = 1_800usize; // ~2.4 MiB total
    let estimated_total = 256 + cluster.len() * total_clusters;
    let mut stream = WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, estimated_total);

    let mut header = minimal_ebml_header();
    header.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    header.extend_from_slice(&tracks);
    stream.push(&header).unwrap();

    // Feed in 8 KiB chunks (without ever allocating the full 2.4 MiB WebM buffer!).
    let mut staging = Vec::with_capacity(16 * 1024);
    for _ in 0..total_clusters {
        staging.extend_from_slice(&cluster);
        while staging.len() >= 8 * 1024 {
            let piece: Vec<u8> = staging.drain(..8 * 1024).collect();
            stream.push(&piece).unwrap();
        }
    }
    if !staging.is_empty() {
        stream.push(&staging).unwrap();
    }
    let peak_buf = stream.peak_buf_bytes();
    let out = stream.finish(false).expect("stream finished");
    assert_eq!(out.packets, total_clusters * 8);
    assert!(out.ogg.len() > 2 * 1024 * 1024);
    assert!(
        peak_buf <= 16 * 1024,
        "streaming remuxer scratch buffer grew to {peak_buf} bytes (expected <= 16 KiB for >2 MiB recording)"
    );
}

/// Exhaustive every-cut salvage sweep (`images N5` / remuxer review): cuts every real
/// recording fixture at every single byte offset `0..=len` and verifies `WebmOpusStream`
/// salvage matches `remux_salvage_bounded` identically (both Ok/Err and byte-for-byte
/// Ogg output) across multiple chunk sizes.
#[test]
fn streaming_salvage_matches_slice_salvage_at_every_cut_of_all_fixtures() {
    let fixtures = [
        ("chromium", decode_hex(CHROMIUM_WEBM_HEX)),
        ("ffmpeg", decode_hex(FFMPEG_WEBM_HEX)),
        ("firefox", decode_hex(FIREFOX_WEBM_HEX)),
    ];
    for (name, webm) in &fixtures {
        for cut in 0..=webm.len() {
            let prefix = &webm[..cut];
            let expected = remux_salvage_bounded(prefix, DEFAULT_MAX_OUTPUT);
            for chunk_size in [1usize, 17, prefix.len().max(1)] {
                let mut stream =
                    WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, prefix.len());
                let mut push_err = None;
                for chunk in prefix.chunks(chunk_size) {
                    if let Err(err) = stream.push(chunk) {
                        push_err = Some(err);
                        break;
                    }
                }
                assert!(
                    stream.peak_buf_bytes() <= prefix.len(),
                    "{name} cut={cut} peak_buf {} > {}",
                    stream.peak_buf_bytes(),
                    prefix.len()
                );
                let got = match push_err {
                    Some(err) => Err(err),
                    None => stream.finish(true),
                };
                match (&expected, &got) {
                    (Ok(exp), Ok(actual)) => {
                        assert_eq!(
                            actual.ogg, exp.ogg,
                            "{name} cut={cut} chunk={chunk_size} ogg mismatch"
                        );
                        assert_eq!(actual.duration, exp.duration);
                        assert_eq!(actual.packets, exp.packets);
                    }
                    (Err(_), Err(_)) => {}
                    _ => panic!(
                        "{name} cut={cut} chunk={chunk_size}: expected {expected:?}, got {got:?}"
                    ),
                }
            }
        }
    }
}

/// Regression test for parent-boundary validation in salvage mode: a truncated
/// known-size `Cluster` or `Segment` whose child element declares a length extending
/// past the parent's declared end is malformed EBML (not EOF truncation), so both
/// `remux_salvage_bounded` and `WebmOpusStream::finish(true)` must reject it with
/// `RemuxError::Malformed`.
#[test]
fn salvage_rejects_child_declaring_size_past_known_parent_end() {
    let opus_head = [
        b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0,
    ];
    let track = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[1]),
            ebml_elem(&[0x83], &[2]),
            ebml_elem(&[0x86], b"A_OPUS"),
            ebml_elem(&[0x63, 0xA2], &opus_head),
        ]
        .concat(),
    );
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track);
    let valid_block = ebml_elem(&[0xA3], &[0x81, 0x00, 0x00, 0x00, 0xF8, 0x11, 0x22]);

    // Case 1: known-size Cluster (declared 40 bytes) cut short after a valid packet and
    // a trailing unknown child element (0xBA) declaring 100 bytes (> remaining Cluster).
    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
    cluster_body.extend_from_slice(&valid_block);
    // Element 0xBA with 1-byte VINT size 100 (0x80 | 100 = 0xE4), truncated to 4 bytes.
    cluster_body.extend_from_slice(&[0xBA, 0xE4, 0x00, 0x01, 0x02, 0x03]);
    let mut overrun_cluster = minimal_ebml_header();
    // Known-size Segment declaring 120 bytes (cut short at EOF).
    overrun_cluster.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | 120]);
    overrun_cluster.extend_from_slice(&tracks);
    // Known-size Cluster declaring 40 bytes (cut short at EOF).
    overrun_cluster.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x80 | 40]);
    overrun_cluster.extend_from_slice(&cluster_body);

    assert_eq!(
        remux_salvage_bounded(&overrun_cluster, DEFAULT_MAX_OUTPUT).err(),
        Some(RemuxError::Malformed)
    );
    let mut stream = WebmOpusStream::new(
        DEFAULT_MAX_OUTPUT,
        DEFAULT_MAX_OUTPUT,
        overrun_cluster.len(),
    );
    let stream_res = stream
        .push(&overrun_cluster)
        .and_then(|()| stream.finish(true));
    assert_eq!(stream_res.err(), Some(RemuxError::Malformed));

    // Case 2: known-size Segment (declared `tracks.len() + 30` bytes) cut short after a
    // known-size Cluster claiming 100 bytes (> remaining Segment) containing a valid packet.
    let seg_declared = (tracks.len() + 30) as u8;
    let mut overrun_seg = minimal_ebml_header();
    overrun_seg.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | seg_declared]);
    overrun_seg.extend_from_slice(&tracks);
    overrun_seg.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x80 | 100]);
    overrun_seg.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
    overrun_seg.extend_from_slice(&valid_block);

    assert_eq!(
        remux_salvage_bounded(&overrun_seg, DEFAULT_MAX_OUTPUT).err(),
        Some(RemuxError::Malformed)
    );
    let mut stream = WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, overrun_seg.len());
    let stream_res = stream.push(&overrun_seg).and_then(|()| stream.finish(true));
    assert_eq!(stream_res.err(), Some(RemuxError::Malformed));
}
