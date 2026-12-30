use std::time::Duration;

use super::OGG_EOS;
use crate::audio::webm_opus::remux;
use crate::audio::webm_opus::tests::{ebml_elem, minimal_ebml_header, parse_ogg_pages};

#[test]
fn splits_long_streams_into_one_second_pages_and_handles_exact_255_and_large_packets() {
    let audio_track = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[1]),
            ebml_elem(&[0x83], &[2]),
            ebml_elem(&[0x86], b"A_OPUS"),
        ]
        .concat(),
    );
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &audio_track);
    // 60 packets × 20 ms = 1.2 s -> splits across 2 audio pages (50 + 10 packets).
    let mut cluster_body = Vec::new();
    for i in 0..60usize {
        let mut pkt = vec![0x78u8; if i == 0 { 255 } else { 4 }];
        pkt[0] = 0x78;
        let mut blk = vec![0x81, 0x00, 0x00, 0x80];
        blk.extend_from_slice(&pkt);
        cluster_body.extend_from_slice(&ebml_elem(&[0xA3], &blk));
    }
    let cluster = ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);
    let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[tracks, cluster].concat());
    let file = [minimal_ebml_header(), segment].concat();

    let out = remux(&file).expect("multi-page WebM");
    assert_eq!(out.duration, Duration::from_millis(1200));
    let pages = parse_ogg_pages(&out.ogg);
    assert_eq!(pages.len(), 4); // OpusHead, OpusTags, 50-pkt audio, 10-pkt EOS audio
    assert_eq!(pages[2].granule, 48_000);
    assert_eq!(pages[2].segments[0..2], [255, 0]); // exact multiple of 255 terminates with 0
    assert_eq!(pages[3].flags, OGG_EOS);
    assert_eq!(pages[3].granule, 57_600);
}
