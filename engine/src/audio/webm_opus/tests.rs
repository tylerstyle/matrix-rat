use super::ogg::ogg_crc32;

pub(super) fn decode_hex(hex: &str) -> Vec<u8> {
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
pub(super) const CHROMIUM_WEBM_HEX: &str = "\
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
pub(super) const FFMPEG_WEBM_HEX: &str = "\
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

pub(super) struct ParsedPage<'a> {
    pub(super) flags: u8,
    pub(super) granule: u64,
    pub(super) serial: u32,
    pub(super) seq: u32,
    pub(super) segments: &'a [u8],
    pub(super) body: &'a [u8],
}

pub(super) fn parse_ogg_pages(ogg: &[u8]) -> Vec<ParsedPage<'_>> {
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

pub(super) fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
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

pub(super) fn minimal_ebml_header() -> Vec<u8> {
    ebml_elem(
        &[0x1A, 0x45, 0xDF, 0xA3],
        &ebml_elem(&[0x42, 0x82], b"webm"),
    )
}

/// Real 1,312-byte `audio/webm;codecs=opus` recording captured headlessly from
/// Firefox 158.0.1 (`getUserMedia` fake microphone + `MediaRecorder.start(100)`,
/// 3 timeslice chunks of `[688, 386, 238]` bytes). Exercises Gecko/libwebm quirks not
/// seen in Chromium or ffmpeg: 8-byte VINT sizes on EBML/SeekHead/Info/Tracks/Audio,
/// empty 0-byte `SeekHead`, `Duration = 0.0`, `TrackNumber = 2`, 4-byte `SimpleBlock`
/// VINT sizes (`a3 100000xx`), `CodecDelay = 6.5 ms` (`pre_skip = 312`), `44100 Hz`
/// float64 `SamplingFrequency`, `CodecName = "OPUS"`, and `QTmuxingAppLibWebM-0.0.1`.
pub(super) const FIREFOX_WEBM_HEX: &str = "\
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
