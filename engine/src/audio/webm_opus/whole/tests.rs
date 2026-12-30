use std::time::Duration;

use super::super::ogg::{BITSTREAM_SERIAL, OGG_BOS, OGG_EOS};
use super::{remux_bounded, remux_salvage_bounded};
use crate::audio::webm_opus::tests::{
    CHROMIUM_WEBM_HEX, FFMPEG_WEBM_HEX, FIREFOX_WEBM_HEX, decode_hex, ebml_elem,
    minimal_ebml_header, parse_ogg_pages,
};
use crate::audio::webm_opus::{DEFAULT_MAX_OUTPUT, RemuxError, remux};

#[test]
fn remuxes_real_chromium_mediarecorder_webm_opus() {
    let webm = decode_hex(CHROMIUM_WEBM_HEX);
    assert_eq!(webm.len(), 261);
    let out = remux(&webm).expect("valid Chromium MediaRecorder WebM/Opus");
    assert_eq!(out.channels, 1);
    assert_eq!(out.pre_skip, 0);
    assert_eq!(out.packets, 5);
    // 5 × 60 ms = 300 ms exact (14,400 samples at 48 kHz).
    assert_eq!(out.duration, Duration::from_millis(300));
    assert!(crate::audio::record::is_ogg_opus(&out.ogg));

    let pages = parse_ogg_pages(&out.ogg);
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[0].flags, OGG_BOS);
    assert_eq!(pages[0].seq, 0);
    assert_eq!(pages[0].granule, 0);
    assert_eq!(&pages[0].body[..8], b"OpusHead");
    assert_eq!(pages[0].body.len(), 19);

    assert_eq!(pages[1].flags, 0);
    assert_eq!(pages[1].seq, 1);
    assert_eq!(pages[1].granule, 0);
    assert_eq!(&pages[1].body[..8], b"OpusTags");
    assert!(pages[1].body.windows(10).any(|w| w == b"matrix-rat"));
    // Zero browser/encoder metadata leaked from WebM.
    assert!(!out.ogg.windows(6).any(|w| w == b"Chrome"));

    assert_eq!(pages[2].flags, OGG_EOS);
    assert_eq!(pages[2].seq, 2);
    assert_eq!(pages[2].granule, 14_400);
    assert_eq!(pages[2].serial, BITSTREAM_SERIAL);
    assert_eq!(pages[2].segments, &[8, 8, 8, 8, 8]);
}

#[test]
fn remuxes_real_ffmpeg_libopus_honouring_preskip_and_discard_padding() {
    let webm = decode_hex(FFMPEG_WEBM_HEX);
    assert_eq!(webm.len(), 1041);
    let out = remux(&webm).expect("valid ffmpeg libopus WebM");
    assert_eq!(out.channels, 1);
    assert_eq!(out.pre_skip, 312);
    assert_eq!(out.packets, 8);
    // 8 × 960 = 7680 samples - 168 DiscardPadding = 7512 granule;
    // 7512 - 312 pre_skip = 7200 playable samples = 150 ms exact.
    assert_eq!(out.duration, Duration::from_millis(150));
    let pages = parse_ogg_pages(&out.ogg);
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[2].flags, OGG_EOS);
    assert_eq!(pages[2].granule, 7512);
    assert!(!out.ogg.windows(4).any(|w| w == b"Lavf"));
}

#[test]
fn synthesizes_opus_head_when_codec_private_absent_and_handles_webkit_style_lacing() {
    // Stereo track 2 without CodecPrivate (CodecDelay = 6.5 ms = 312 samples),
    // interleaved with a non-audio video track 1 that must be skipped, using Xiph,
    // fixed-size, and EBML lacing (TOC 0x78 = Hybrid FB 20 ms, 1 frame = 960 samples).
    let video_track = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[1]),
            ebml_elem(&[0x83], &[1]), // video
            ebml_elem(&[0x86], b"V_VP8"),
        ]
        .concat(),
    );
    let audio_track = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[2]),
            ebml_elem(&[0x83], &[2]),
            ebml_elem(&[0x86], b"A_OPUS"),
            ebml_elem(&[0x56, 0xAA], &[0x63, 0x2E, 0xA0]), // 6,500,000 ns
            ebml_elem(
                &[0xE1],
                &[
                    ebml_elem(&[0x9F], &[2]),
                    ebml_elem(&[0xB5], &48_000.0f32.to_be_bytes()),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );
    let tracks = ebml_elem(
        &[0x16, 0x54, 0xAE, 0x6B],
        &[video_track, audio_track].concat(),
    );

    // Ignored video block on track 1.
    let vid_block = ebml_elem(&[0xA3], &[0x81, 0x00, 0x00, 0x80, 0xDE, 0xAD]);
    // Xiph-laced block on track 2: 2 frames of 3 bytes and 4 bytes (flags = 0x82).
    let xiph_block = ebml_elem(
        &[0xA3],
        &[
            0x82, 0x00, 0x00, 0x82, 0x01, 0x03, // count-1=1, len0=3
            0x78, 1, 2, 0x78, 3, 4, 5,
        ],
    );
    // Fixed-size laced block on track 2: 2 frames of 2 bytes (flags = 0x84).
    let fixed_block = ebml_elem(&[0xA3], &[0x82, 0x00, 0x28, 0x84, 0x01, 0x78, 9, 0x78, 8]);
    // EBML-laced block on track 2: 3 frames of 2, 4 (+2), 1 bytes (flags = 0x86).
    // Signed 1-byte EBML VINT for +2 = 0x80 | (2 + 63) = 0xC1.
    let ebml_block = ebml_elem(
        &[0xA3],
        &[
            0x82, 0x00, 0x50, 0x86, 0x02, 0x82, 0xC1, // count-1=2, len0=2, delta=+2
            0x78, 1, 0x78, 2, 3, 4, 0x78,
        ],
    );
    let cluster = ebml_elem(
        &[0x1F, 0x43, 0xB6, 0x75],
        &[vid_block, xiph_block, fixed_block, ebml_block].concat(),
    );
    let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[tracks, cluster].concat());
    let file = [minimal_ebml_header(), segment].concat();

    let out = remux(&file).expect("laced stereo WebM");
    assert_eq!(out.channels, 2);
    assert_eq!(out.pre_skip, 312);
    assert_eq!(out.packets, 7); // 2 + 2 + 3
    let pages = parse_ogg_pages(&out.ogg);
    assert_eq!(pages[0].body[9], 2);
    assert_eq!(
        u16::from_le_bytes([pages[0].body[10], pages[0].body[11]]),
        312
    );
    assert_eq!(pages[2].granule, 7 * 960);
}

#[test]
fn rejects_corrupt_non_opus_truncated_and_oversized_inputs() {
    assert_eq!(remux(b"").unwrap_err(), RemuxError::Malformed);
    assert_eq!(remux(b"OggSnotwebm").unwrap_err(), RemuxError::Malformed);
    let good = decode_hex(CHROMIUM_WEBM_HEX);
    // Truncating mid-block fails cleanly without panicking.
    for cut in [1, 4, 16, 40, good.len() - 1] {
        assert!(remux(&good[..cut]).is_err(), "cut={cut}");
    }
    // Output bound enforced.
    assert_eq!(remux_bounded(&good, 100).unwrap_err(), RemuxError::TooLarge);
    // Non-Opus audio track rejected with NotOpus.
    let vorbis = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[1]),
            ebml_elem(&[0x83], &[2]),
            ebml_elem(&[0x86], b"A_VORBIS"),
        ]
        .concat(),
    );
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &vorbis);
    let seg = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &tracks);
    assert_eq!(
        remux(&[minimal_ebml_header(), seg].concat()).unwrap_err(),
        RemuxError::NotOpus
    );
    // Redacted Debug never dumps audio bytes.
    let out = remux(&good).unwrap();
    let dbg = format!("{out:?}");
    assert!(
        dbg.contains("ogg_len") && dbg.contains("duration_ms: 300"),
        "{dbg}"
    );
}

#[test]
fn remuxes_real_firefox_mediarecorder_fixture_with_exact_duration_and_no_tags() {
    let webm = decode_hex(FIREFOX_WEBM_HEX);
    assert_eq!(webm.len(), 1_312);
    let out = remux(&webm).expect("valid Firefox MediaRecorder WebM/Opus");
    assert_eq!(out.channels, 1);
    assert_eq!(out.pre_skip, 312);
    assert_eq!(out.packets, 13);
    // 13 x 20 ms (12,480 samples) - 312 pre_skip = 12,168 samples @ 48 kHz = 253.5 ms.
    assert_eq!(out.duration, Duration::from_micros(253_500));
    assert!(crate::audio::record::is_ogg_opus(&out.ogg));

    let pages = parse_ogg_pages(&out.ogg);
    assert_eq!(pages.len(), 3);
    assert_eq!(&pages[0].body[..8], b"OpusHead");
    assert_eq!(&pages[1].body[..8], b"OpusTags");
    assert!(pages[1].body.windows(10).any(|w| w == b"matrix-rat"));
    assert_eq!(pages[2].flags, OGG_EOS);
    assert_eq!(pages[2].granule, 12_480);
    // Zero Gecko / libwebm tags leaked into Ogg output.
    for tag in [
        b"LibWebM".as_slice(),
        b"QTmux",
        b"QTwrit",
        b"Firefox",
        b"Gecko",
    ] {
        assert!(
            !out.ogg.windows(tag.len()).any(|w| w == tag),
            "leaked tag {tag:?}"
        );
    }
}

#[test]
fn salvage_stops_at_last_complete_block_on_mid_block_and_mid_group_cuts() {
    // Exhaustively cut Chromium (multi-cluster) and Firefox (timeslice) fixtures at
    // every single byte boundary past the first complete packet.
    for (name, hex, expected_total) in [
        ("chromium", CHROMIUM_WEBM_HEX, 5usize),
        ("firefox", FIREFOX_WEBM_HEX, 13usize),
    ] {
        let webm = decode_hex(hex);
        let mut first_ok = None;
        let mut prev_packets = 0usize;
        for cut in 1..webm.len() {
            match remux_salvage_bounded(&webm[..cut], DEFAULT_MAX_OUTPUT) {
                Ok(out) => {
                    first_ok.get_or_insert(cut);
                    assert!(
                        out.packets >= prev_packets && out.packets <= expected_total,
                        "{name} cut={cut}: packets={} prev={prev_packets}",
                        out.packets
                    );
                    assert!(
                        crate::audio::record::is_ogg_opus(&out.ogg),
                        "{name} cut={cut}"
                    );
                    assert!(!parse_ogg_pages(&out.ogg).is_empty(), "{name} cut={cut}");
                    prev_packets = out.packets;
                }
                Err(err) => {
                    assert!(
                        first_ok.is_none(),
                        "{name} cut={cut} failed after first complete block ({first_ok:?}): {err:?}"
                    );
                }
            }
        }
        assert!(first_ok.is_some(), "{name} never salvaged any prefix");
        assert_eq!(
            prev_packets,
            expected_total - 1,
            "{name} last cut before EOF"
        );
        // Strict mode MUST reject cutting 1 byte before EOF.
        assert_eq!(
            remux(&webm[..webm.len() - 1]).unwrap_err(),
            RemuxError::Malformed,
            "{name} strict mode accepted truncated tail"
        );
    }

    // Real Firefox timeslice chunk prefixes ([688, 386, 238]) also salvage cleanly.
    let ff = decode_hex(FIREFOX_WEBM_HEX);
    let c1 = remux_salvage_bounded(&ff[..688], DEFAULT_MAX_OUTPUT).expect("ff chunk 1");
    let c12 = remux_salvage_bounded(&ff[..688 + 386], DEFAULT_MAX_OUTPUT).expect("ff chunks 1+2");
    assert!(c1.packets >= 4 && c12.packets > c1.packets && c12.packets < 13);

    // Mid-BlockGroup truncation inside an unknown-size Cluster preserves the previous
    // complete BlockGroup (including its DiscardPadding) and drops the partial second.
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
    // 20 ms mono Opus packet (TOC 0xF8 = 960 samples).
    let pkt = [0x81, 0x00, 0x00, 0x00, 0xF8, 0xFF, 0xFE];
    // DiscardPadding = 5,000,000 ns (240 samples @ 48 kHz = 5 ms) on block group 1.
    let discard_5ms: [u8; 4] = 5_000_000i32.to_be_bytes();
    let bg1 = ebml_elem(
        &[0xA0],
        &[
            ebml_elem(&[0xA1], &pkt),
            ebml_elem(&[0x75, 0xA2], &discard_5ms),
        ]
        .concat(),
    );
    let bg2 = ebml_elem(&[0xA0], &ebml_elem(&[0xA1], &pkt));
    let mut stream = minimal_ebml_header();
    stream.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    stream.extend_from_slice(&tracks);
    stream.extend_from_slice(&[
        0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    stream.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
    stream.extend_from_slice(&bg1);
    stream.extend_from_slice(&bg2);
    let cut_mid_bg2 = stream.len() - 4;
    assert_eq!(
        remux(&stream[..cut_mid_bg2]).unwrap_err(),
        RemuxError::Malformed
    );
    let salvaged_bg = remux_salvage_bounded(&stream[..cut_mid_bg2], DEFAULT_MAX_OUTPUT)
        .expect("salvaged block group 1");
    assert_eq!(salvaged_bg.packets, 1);
    // 20 ms - 5 ms DiscardPadding = 15 ms exact (720 samples @ 48 kHz).
    assert_eq!(salvaged_bg.duration, Duration::from_millis(15));

    // Corrupt invalid EBML byte (0x00) inside an unknown-size Cluster is NOT EOF
    // truncation and MUST still fail with Malformed even in salvage mode.
    let mut corrupt = decode_hex(CHROMIUM_WEBM_HEX);
    corrupt.push(0x00);
    assert_eq!(
        remux_salvage_bounded(&corrupt, DEFAULT_MAX_OUTPUT).unwrap_err(),
        RemuxError::Malformed
    );
}
