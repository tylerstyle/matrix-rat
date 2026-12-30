use super::opus_packet_samples;
use crate::audio::webm_opus::RemuxError;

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
