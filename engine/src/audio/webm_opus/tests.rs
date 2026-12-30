use super::*;

fn decode_hex(hex: &str) -> Vec<u8> {
    let bytes: Vec<u8> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert!(bytes.len().is_multiple_of(2));
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let s = std::str::from_utf8(pair).unwrap();
            u8::from_str_radix(s, 16).unwrap()
        })
        .collect()
}

/// Real 261-byte `audio/webm;codecs=opus` recording produced by headless Chromium 158
/// `MediaRecorder` (`timeslice=100ms`, 3 unknown-size clusters, 5 × 60 ms Opus packets
/// = 300 ms, mono 48 kHz, 19-byte `OpusHead`, `duration=N/A` in WebM header).
const CHROMIUM_WEBM_HEX: &str = "\
1a45dfa39f4286810142f7810142f2810442f381084282847765626d4287810442858102\
1853806701ffffffffffffff\
1549a966992ad7b1830f42404d80864368726f6d655741864368726f6d65\
1654ae6bbfaebdd7810173c587d016ff484c098b8381028686415f4f505553\
63a2934f707573486561640101000080bb0000000000e18db584473b80009f810162648120\
1f43b67501ffffffffffffffe78100a38c81000080fb03fffefffefffea38c81003c80fb03fffefffefffe\
1f43b67501ffffffffffffffe78178a38c81000080fb03fffefffefffea38c81003c80fb03fffefffefffe\
1f43b67501ffffffffffffffe781f0a38c81000080fb03fffefffefffe";

/// Real 1,041-byte `audio/webm;codecs=opus` file produced by `ffmpeg` / `libopus`
/// (0.15 s 440 Hz mono sine wave: `SeekHead`, `Void`, `Info`, `Tracks` with
/// `CodecDelay = 6.5 ms` / `pre_skip = 312`, `Tags`, `Cluster` with 7 `SimpleBlock`s
/// and 1 `BlockGroup` carrying `DiscardPadding = 3.5 ms` = 168 samples, `Cues`).
const FFMPEG_WEBM_HEX: &str = "\
1a45dfa39f4286810142f7810142f2810442f381084282847765626d4287810442858102\
1853806701000000000003e1\
114d9b74ba4dbb8b53ab841549a96653ac81a14dbb8b53ab841654ae6b53ac81d64dbb8c\
53ab841254c36753ac82014c4dbb8c53ab841c53bb6b53ac8203cb\
ec0100000000000059000000000000000000000000000000000000000000000000000000\
000000000000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000\
1549a966b02ad7b1830f42404d808c4c61766636332e312e31303257418c4c6176663633\
2e312e3130324489884063c00000000000\
1654ae6bf1ae0100000000000068d7810173c5888a528ee89ba671fc9c810022b59c8375\
6e648881008686415f4f50555356aa83632ea056bb8404c4b40083810223e3838401312d\
00e1919f8101b58840e77000000000006264811055ee810063a2934f7075734865616401\
01380180bb0000000000\
1254c367fb73739f63c08067c89945a387454e434f44455244878c4c61766636332e312e\
3130327373d663c08b63c5888a528ee89ba671fc67c8a145a387454e434f444552448794\
4c61766336332e312e313032206c69626f70757367c8a145a3884455524154494f4e4487\
9330303a30303a30302e31353830303030303000\
1f43b67541f9e78100\
a3c981000080788201b76c4724ea02466ffab6038c8134d6e85e01eb1bb15eefc97818f2\
0ab32141ccd1a69fe18a9b869d6b81ea049eeb408a2b47502809d0465300744db69f7ac3\
f400f9\
a3bf8100158078a33ff7ac9885035c260a579f8af28d3d6c854cc013ea41b661e777fb77\
14cc5875af3512c7f70b2105785be14678b2f5e27d8fb578fa6929d3cb\
a3b681002980789ba312514500ace3519b7321bcef9187fdc68624663449c8b7d860ecae\
190d7a86c8920e5f8595498285dd463ef694298b\
a3bb81003d80789ba311b41cbf5228817b3996b9647dae7017d4dedf70569539105b150f\
ced14a1212c3cf420f97502ca6f56957cdf7d35bceb5449502\
a3b681005180789ba35f759cfc4933bf71ad8f767cd900c7612842fccc59db7ae52e884e\
c08f5e1c76dd857e13703bd9301679b95dc9029d\
a3b681006580789ba3174bddb6949b04c9f1b57a66de0fd863232476f01dd50d296e4a13\
7dad499b69cf4a5cdbb0dfdb193bfd749883eaa4\
a3bb81007980789ba35f759cfc45ef5f529257cd7c2007fad7a1c801d133a084d2e61c57\
96d1ba154b0938a6026004a4c3785e4cee04da068ba2eb4945\
a0c6a1bb81008d00789c44e5ab96e7ebd90275efadb59227cc6d78f46df700506bd09dc2\
6c87a48d88a3f9a5b2965c72543cc876dc7971e1fd7dec2493ef129b811175a2833567e0\
1c53bb6b91bb8fb38100b78af78101f18201ccf08103";

struct ParsedPage<'a> {
    flags: u8,
    granule: u64,
    serial: u32,
    seq: u32,
    segments: &'a [u8],
    body: &'a [u8],
}

fn parse_ogg_pages(ogg: &[u8]) -> Vec<ParsedPage<'_>> {
    let mut pages = Vec::new();
    let mut pos = 0usize;
    while pos < ogg.len() {
        assert_eq!(&ogg[pos..pos + 4], b"OggS");
        assert_eq!(ogg[pos + 4], 0);
        let flags = ogg[pos + 5];
        let granule = u64::from_le_bytes(ogg[pos + 6..pos + 14].try_into().unwrap());
        let serial = u32::from_le_bytes(ogg[pos + 14..pos + 18].try_into().unwrap());
        let seq = u32::from_le_bytes(ogg[pos + 18..pos + 22].try_into().unwrap());
        let stored_crc = u32::from_le_bytes(ogg[pos + 22..pos + 26].try_into().unwrap());
        let nseg = usize::from(ogg[pos + 26]);
        let segments = &ogg[pos + 27..pos + 27 + nseg];
        let body_len: usize = segments.iter().map(|&b| usize::from(b)).sum();
        let body_start = pos + 27 + nseg;
        let end = body_start + body_len;
        let mut copy = ogg[pos..end].to_vec();
        copy[22..26].fill(0);
        assert_eq!(stored_crc, ogg_crc32(&copy), "CRC mismatch on page {seq}");
        pages.push(ParsedPage {
            flags,
            granule,
            serial,
            seq,
            segments,
            body: &ogg[body_start..end],
        });
        pos = end;
    }
    assert_eq!(pos, ogg.len());
    pages
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::from(id);
    let len = payload.len() as u64;
    if len < 0x7F {
        out.push(0x80 | len as u8);
    } else if len < 0x3FFF {
        out.extend_from_slice(&(0x4000u16 | len as u16).to_be_bytes());
    } else {
        out.extend_from_slice(&(0x1000_0000u32 | len as u32).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

fn minimal_ebml_header() -> Vec<u8> {
    ebml_elem(
        &[0x1A, 0x45, 0xDF, 0xA3],
        &ebml_elem(&[0x42, 0x82], b"webm"),
    )
}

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

#[test]
fn opus_toc_samples_match_rfc6716_and_reject_invalid() {
    assert_eq!(opus_packet_samples(&[0x00]), Ok(480)); // SILK NB 10 ms × 1
    assert_eq!(opus_packet_samples(&[0x0D]), Ok(1920)); // SILK NB 20 ms × 2
    assert_eq!(opus_packet_samples(&[0x18]), Ok(2880)); // SILK NB 60 ms × 1
    assert_eq!(opus_packet_samples(&[0x60]), Ok(480)); // Hybrid SWB 10 ms × 1
    assert_eq!(opus_packet_samples(&[0x78]), Ok(960)); // Hybrid FB 20 ms × 1
    assert_eq!(opus_packet_samples(&[0x80]), Ok(120)); // CELT NB 2.5 ms × 1
    assert_eq!(opus_packet_samples(&[0x88]), Ok(240)); // CELT NB 5 ms × 1
    assert_eq!(opus_packet_samples(&[0xFB, 0x03]), Ok(2880)); // CELT FB 20 ms × 3
    assert_eq!(opus_packet_samples(&[]), Err(RemuxError::InvalidPacket));
    assert_eq!(opus_packet_samples(&[0xFB]), Err(RemuxError::InvalidPacket)); // missing count
    assert_eq!(
        opus_packet_samples(&[0xFB, 0x00]),
        Err(RemuxError::InvalidPacket)
    );
    // 7 × 20 ms = 140 ms > 120 ms RFC 6716 cap.
    assert_eq!(
        opus_packet_samples(&[0xFB, 0x07]),
        Err(RemuxError::InvalidPacket)
    );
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

/// Real 1,312-byte `audio/webm;codecs=opus` recording captured headlessly from
/// Firefox 158.0.1 (`getUserMedia` fake microphone + `MediaRecorder.start(100)`,
/// 3 timeslice chunks of `[688, 386, 238]` bytes). Exercises Gecko/libwebm quirks not
/// seen in Chromium or ffmpeg: 8-byte VINT sizes on EBML/SeekHead/Info/Tracks/Audio,
/// empty 0-byte `SeekHead`, `Duration = 0.0`, `TrackNumber = 2`, 4-byte `SimpleBlock`
/// VINT sizes (`a3 100000xx`), `CodecDelay = 6.5 ms` (`pre_skip = 312`), `44100 Hz`
/// float64 `SamplingFrequency`, `CodecName = "OPUS"`, and `QTmuxingAppLibWebM-0.0.1`.
const FIREFOX_WEBM_HEX: &str = "\
1a45dfa3010000000000001f4286810142f7810142f2810442f381084282847765626d4287810242858102\
1853806701ffffffffffffff\
114d9b740100000000000000\
1549a96601000000000000492ad7b1830f42404489880000000000000000\
4d809851546d7578696e674170704c69625765624d2d302e302e31\
574199515477726974696e674170704c69625765624d2d302e302e31\
1654ae6b0100000000000060ae0100000000000057d7810273c584e44af2f0838102\
56aa8400632ea056bb8404c4b4008686415f4f505553\
63a2934f707573486561640101380144ac0000000000258688844f505553\
e1010000000000000db58840e58880000000009f8101\
1f43b67501ffffffffffffffe78106\
a31000005f820000007882b4520b9a46c71fda74eed3f458f7438c0fd9c0998382ac19e40075ab6442b29f0bd034753a2a7e495423e1046128b4f93fc33b0eebbb35fe44fa9b25543e969b5292aff8ec78c1d70f3b19fb19e31953e02d15e235692dcace\
a31000004d82001400789be5e2164f20ba396a5282862d4344320abf8c2399a43be655c840b559652c93beaafc14f67dfa1973cd48397ec5e73b0f04bd960afe000af4eea6c55de2583a4426481e18e2b389\
a31000004982002800789946efa44117f63e8b3119b5e04d5fde87de1f017b6708e17c0f23d446b6c1f7939bc575371e7edc1eaa30d07390eb8a74a03eaa1e7f1319a91d6af81024014818e70e4e\
a31000004682003c00789946efa44117f63e8b31199b5d1505cd85edaaf28fcdbdb7095312205f9e5caebd449daba461268160d3c465949241f3d6b93cb68a7b8b89c42c50518418e6fb4d\
a31000004982005000789946efa44117f63e8b310e6c348f3176089e54e4288e1f6e279e311922224e37bd426473542b5e3ef595d8b9b563817c04529898ffbbed14d1ec538858a06df098a0570d\
a31000004882006400789946efa44117f63e8b310e60d5c35d62e9245e7d484ee604c2d483c2682fb9451f7343e1a9acff6f7ad35312333736b369dafb5e1f7768951ecf6014a05c2c26b9074d\
a31000004982007800789946efa44117f63e8b3119b5399cc5a01cd3da3d24eaebeb109cac15ae9b775584ce815866dab0e43f83e7a8b2c760a77b57315096fe4e215ec548f3a3d01c913a7b69cd\
a31000004782008c00789946efa44117f63e8b310ca7be7768aa9429dd2f4a03655e65d0119335caced5f340be9be420c4b95ef7b9c85fc6996b8ec59c42ce8bd1e74f62acc30280c10e2e4d\
a3100000498200a000789946efa44117f63e8b311834b2494738aa8be8b0c48af0f25d6c72ed084b76504d09b1bc1de071272c3dd1164089c46d25372a2c30b19ec4d3a2f834cc5959663108b60c\
a3100000488200b400789946efa44117f63e8b3124a2afa59159da2fd6fcc0a0560f478f10422ab3e4dce844e2a942d50b5ea23190f867162a47a774bf509a1ec4d3a2f2a3bc8ddd663108b64d\
a3100000488200c800789946efa44117f63e8b31199b72f68973601b21e66dda8bec5dd7183bcf1bdca056dc118638f60cf1860f66aba247a2067b5221653541926f626479d4507c2618e70b4d\
a3100000458200dc00789946efa44117f63bfcaca55c1a7f9cf1908f58235b977e9f5f6dca92c4086a1b6fa235512420b1f7a2df7dcdcc82558c7e3c6f6269d178e6641f577014b9028c\
a3100000528200f000789c52f77d1ee385d4a6929d1573ca39982d31ca153ee7d6877e170face4ece93d4005f55dd44c535d20db963919ca1ff26343257ceb47b0272c52b2ed9d6e1685160107dd5490c67426c1d93b3b";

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
