use std::io::Read;

use matrix_sdk::encryption::MediaEncryptionInfo;

use super::{DECRYPT_CHUNK, decrypt_media, decrypt_to_writer};
use crate::matrix::media::Refused;

#[tokio::test(flavor = "multi_thread")]
async fn decrypt_media_handles_empty_multichunk_and_tampered() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypt = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain);
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut ciphertext = Vec::new();
        encryptor.read_to_end(&mut ciphertext).unwrap();
        let keys = encryptor.finish();
        let file = EncryptedFile::new(
            mxc_uri!("mxc://example.org/blob").to_owned(),
            keys.encryption_info,
            keys.hashes,
        );
        (ciphertext, file)
    };

    for len in [
        0usize,
        1,
        15,
        16,
        17,
        DECRYPT_CHUNK - 1,
        DECRYPT_CHUNK,
        DECRYPT_CHUNK + 123,
        DECRYPT_CHUNK * 2 + 37,
    ] {
        let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let (ciphertext, file) = encrypt(&plain);
        let in_place = ciphertext.clone();
        let orig_ptr = in_place.as_ptr();
        let decrypted = decrypt_media(in_place, MediaEncryptionInfo::from(file.clone()))
            .await
            .unwrap_or_else(|err| panic!("round-trip failed for len={len}: {err:?}"));
        assert_eq!(decrypted, plain, "round-trip mismatch for len={len}");
        if len > 0 {
            // Zero-copy in-place decryption reuses the exact ciphertext allocation.
            assert_eq!(
                decrypted.as_ptr(),
                orig_ptr,
                "decrypt_media reallocated instead of decrypting in place for len={len}"
            );
        }
        if !ciphertext.is_empty() {
            for idx in [0, ciphertext.len() / 2, ciphertext.len() - 1] {
                let mut tampered = ciphertext.clone();
                tampered[idx] ^= 0x01;
                assert_eq!(
                    decrypt_media(tampered, MediaEncryptionInfo::from(file.clone())).await,
                    Err(Refused::Failed),
                    "tampered ciphertext accepted for len={len} at idx={idx}"
                );
            }
        }
    }
}

#[test]
fn decrypt_to_writer_streams_enforces_limit_and_verifies_hash() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::ruma::mxc_uri;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypt = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain);
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut ciphertext = Vec::new();
        encryptor.read_to_end(&mut ciphertext).unwrap();
        let keys = encryptor.finish();
        let file = EncryptedFile::new(
            mxc_uri!("mxc://example.org/stream").to_owned(),
            keys.encryption_info,
            keys.hashes,
        );
        (ciphertext, file)
    };

    // Empty and multi-64KiB-chunk payloads stream cleanly.
    for len in [0usize, 17, 64 * 1024, 64 * 1024 * 2 + 99] {
        let plain: Vec<u8> = (0..len).map(|i| ((i * 7) % 251) as u8).collect();
        let (ciphertext, file) = encrypt(&plain);
        let mut out = Vec::new();
        let written = decrypt_to_writer(
            &mut std::io::Cursor::new(&ciphertext),
            &mut out,
            MediaEncryptionInfo::from(file.clone()),
            len as u64,
        )
        .unwrap();
        assert_eq!(written, len as u64);
        assert_eq!(out, plain);

        if len > 0 {
            // One byte over max_bytes is refused immediately.
            let mut truncated = Vec::new();
            assert_eq!(
                decrypt_to_writer(
                    &mut std::io::Cursor::new(&ciphertext),
                    &mut truncated,
                    MediaEncryptionInfo::from(file.clone()),
                    (len - 1) as u64,
                ),
                Err(Refused::TooLarge(None))
            );
            // Tampered payload fails SHA-256 verification at EOF.
            let mut bad = ciphertext;
            bad[len / 2] ^= 0x80;
            let mut sink = Vec::new();
            assert_eq!(
                decrypt_to_writer(
                    &mut std::io::Cursor::new(&bad),
                    &mut sink,
                    MediaEncryptionInfo::from(file),
                    len as u64,
                ),
                Err(Refused::Failed)
            );
        }
    }
}
