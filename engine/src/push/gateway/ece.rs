//! Web Push's message encryption: RFC 8291 on the `aes128gcm` content coding of RFC
//! 8188. The push service carries only ciphertext; the browser that subscribed is the
//! only one that can read it.
//!
//! Every message gets a key pair and a salt of its own. The key is agreed (ECDH on
//! P-256) between that fresh key and the browser's `p256dh` key, mixed with the
//! subscription's `auth` secret (HKDF-SHA-256), and the message goes out as one record
//! of AES-128-GCM with the header that names the salt and the fresh public key.

use aes_gcm::Aes128Gcm;
use aes_gcm::aead::{Aead, KeyInit, Nonce};
use hkdf::Hkdf;
use p256::elliptic_curve::Generate;
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use sha2::Sha256;
use zeroize::Zeroizing;

/// A P-256 public key, uncompressed: `0x04`, then x and y.
pub const KEY_LEN: usize = 65;
/// The subscription's authentication secret.
pub const AUTH_LEN: usize = 16;
/// The size of the one record (RFC 8188's `rs`): larger than any message here, so a
/// message is always one record.
const RECORD_SIZE: u32 = 4096;
const SALT_LEN: usize = 16;
/// Salt, record size, the key's length and the key itself.
pub const HEADER_LEN: usize = SALT_LEN + 4 + 1 + KEY_LEN;
/// AES-GCM's tag.
const TAG_LEN: usize = 16;
/// The delimiter after the message in its record: `0x02` marks the last record.
const LAST_RECORD: u8 = 2;

/// Why a message could not be encrypted. Fixed words only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The system gave no random numbers.
    Random,
    /// The message does not fit in one record.
    TooLong,
    /// A key derivation or the cipher refused (cannot happen with these lengths).
    Cipher,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Random => "no random numbers",
            Self::TooLong => "message too long",
            Self::Cipher => "cipher failed",
        })
    }
}

impl std::error::Error for Error {}

/// The body of a Web Push message (`Content-Encoding: aes128gcm`) that carries
/// `plaintext` to the browser whose `p256dh` key is `receiver` (`receiver_bytes` as it
/// came, uncompressed) and whose `auth` secret is `auth`. A fresh key pair and salt are
/// made for it.
pub fn encrypt(
    plaintext: &[u8],
    receiver: &PublicKey,
    receiver_bytes: &[u8; KEY_LEN],
    auth: &[u8; AUTH_LEN],
) -> Result<Vec<u8>, Error> {
    let sender = SecretKey::try_generate().map_err(|_| Error::Random)?;
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|_| Error::Random)?;
    encrypt_with(plaintext, receiver, receiver_bytes, auth, &sender, &salt)
}

/// [`encrypt`] with the sender's key and the salt given (RFC 8291's example uses fixed
/// ones).
fn encrypt_with(
    plaintext: &[u8],
    receiver: &PublicKey,
    receiver_bytes: &[u8; KEY_LEN],
    auth: &[u8; AUTH_LEN],
    sender: &SecretKey,
    salt: &[u8; SALT_LEN],
) -> Result<Vec<u8>, Error> {
    if plaintext.len() + 1 + TAG_LEN > RECORD_SIZE as usize {
        return Err(Error::TooLong);
    }
    let sender_public = sender.public_key().to_sec1_point(false);
    let shared = sender.diffie_hellman(receiver);
    let (key, nonce) = content_key(
        shared.raw_secret_bytes().as_slice(),
        receiver_bytes,
        sender_public.as_bytes(),
        auth,
        salt,
    )?;
    let mut record = Zeroizing::new(Vec::with_capacity(plaintext.len() + 1));
    record.extend_from_slice(plaintext);
    record.push(LAST_RECORD);
    let cipher = Aes128Gcm::new_from_slice(key.as_slice()).map_err(|_| Error::Cipher)?;
    let sealed = cipher
        .encrypt(&Nonce::<Aes128Gcm>::from(nonce), record.as_slice())
        .map_err(|_| Error::Cipher)?;
    let mut body = Vec::with_capacity(HEADER_LEN + sealed.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(KEY_LEN as u8);
    body.extend_from_slice(sender_public.as_bytes());
    body.extend_from_slice(&sealed);
    Ok(body)
}

/// The content encryption key and the nonce of RFC 8291 §3.4: the shared secret is
/// mixed with the `auth` secret and both public keys, then with the salt.
fn content_key(
    shared: &[u8],
    receiver: &[u8],
    sender: &[u8],
    auth: &[u8; AUTH_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<(Zeroizing<[u8; 16]>, [u8; 12]), Error> {
    let mut key_info = Vec::with_capacity(14 + 2 * KEY_LEN);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(receiver);
    key_info.extend_from_slice(sender);
    let mut ikm = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(auth.as_slice()), shared)
        .expand(&key_info, &mut ikm[..])
        .map_err(|_| Error::Cipher)?;
    let content = Hkdf::<Sha256>::new(Some(salt.as_slice()), &ikm[..]);
    let mut key = Zeroizing::new([0u8; 16]);
    content
        .expand(b"Content-Encoding: aes128gcm\0", &mut key[..])
        .map_err(|_| Error::Cipher)?;
    let mut nonce = [0u8; 12];
    content
        .expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|_| Error::Cipher)?;
    Ok((key, nonce))
}

/// What the browser does with a message: the plaintext, if `body` was made for the
/// key `receiver` and the secret `auth`. For the tests, which play the browser.
#[cfg(test)]
pub fn decrypt(body: &[u8], receiver: &SecretKey, auth: &[u8; AUTH_LEN]) -> Option<Vec<u8>> {
    if body.len() < HEADER_LEN + TAG_LEN || usize::from(body[20]) != KEY_LEN {
        return None;
    }
    let salt: [u8; SALT_LEN] = body[..SALT_LEN].try_into().ok()?;
    let record_size = u32::from_be_bytes(body[16..20].try_into().ok()?);
    let sender_bytes = &body[21..HEADER_LEN];
    let sealed = &body[HEADER_LEN..];
    if sealed.len() > record_size as usize {
        return None;
    }
    let sender = PublicKey::from_sec1_bytes(sender_bytes).ok()?;
    let receiver_public = receiver.public_key().to_sec1_point(false);
    let shared = receiver.diffie_hellman(&sender);
    let (key, nonce) = content_key(
        shared.raw_secret_bytes().as_slice(),
        receiver_public.as_bytes(),
        sender_bytes,
        auth,
        &salt,
    )
    .ok()?;
    let cipher = Aes128Gcm::new_from_slice(key.as_slice()).ok()?;
    let mut record = cipher
        .decrypt(&Nonce::<Aes128Gcm>::from(nonce), sealed)
        .ok()?;
    // Padding (zeros) may follow the delimiter.
    while record.last() == Some(&0) {
        record.pop();
    }
    (record.pop() == Some(LAST_RECORD)).then_some(record)
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::*;

    fn b64(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// RFC 8291, §5 and Appendix A: the published keys, salt and secret give the
    /// published message, byte for byte, and the receiver reads it back.
    #[test]
    fn the_rfc_8291_example_encrypts_to_its_published_bytes() {
        let receiver_bytes: [u8; KEY_LEN] = b64(concat!(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcx",
            "aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"
        ))
        .try_into()
        .unwrap();
        let receiver = PublicKey::from_sec1_bytes(&receiver_bytes).unwrap();
        let receiver_secret =
            SecretKey::from_slice(&b64("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94")).unwrap();
        let sender =
            SecretKey::from_slice(&b64("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let auth: [u8; AUTH_LEN] = b64("BTBZMqHH6r4Tts7J_aSIgg").try_into().unwrap();
        let salt: [u8; SALT_LEN] = b64("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let plaintext = b"When I grow up, I want to be a watermelon";
        assert_eq!(
            plaintext.as_slice(),
            b64("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24")
        );

        let body =
            encrypt_with(plaintext, &receiver, &receiver_bytes, &auth, &sender, &salt).unwrap();

        // The 86-octet header (salt, record size 4096, the sender's public key) ...
        assert_eq!(
            body[..HEADER_LEN],
            b64(concat!(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
                "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
            ))
        );
        // ... then the ciphertext,
        assert_eq!(
            body[HEADER_LEN..],
            b64(concat!(
                "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEs",
                "bI_0LpXMuGvnzQ"
            ))
        );
        // ... which is the message of §5 as a whole.
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&body),
            concat!(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
                "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT",
                "pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
            )
        );
        assert_eq!(
            decrypt(&body, &receiver_secret, &auth).as_deref(),
            Some(plaintext.as_slice())
        );
    }

    /// Two messages to the same browser share nothing but the receiver's key: each has
    /// its own salt and sender key. Only that browser, with its secret, can read them.
    #[test]
    fn each_message_gets_a_fresh_key_and_salt_and_only_its_browser_reads_it() {
        let receiver_secret = SecretKey::try_generate().unwrap();
        let receiver = receiver_secret.public_key();
        let receiver_bytes: [u8; KEY_LEN] =
            receiver.to_sec1_point(false).as_bytes().try_into().unwrap();
        let auth = [7u8; AUTH_LEN];
        let message = br#"{"room_id":"!r:example.org","unread":1}"#;

        let first = encrypt(message, &receiver, &receiver_bytes, &auth).unwrap();
        let second = encrypt(message, &receiver, &receiver_bytes, &auth).unwrap();
        assert_eq!(first.len(), HEADER_LEN + message.len() + 1 + TAG_LEN);
        assert_ne!(first[..SALT_LEN], second[..SALT_LEN], "the same salt twice");
        assert_ne!(
            first[21..HEADER_LEN],
            second[21..HEADER_LEN],
            "the same key twice"
        );
        assert_eq!(first[16..20], 4096u32.to_be_bytes());
        for body in [&first, &second] {
            assert_eq!(
                decrypt(body, &receiver_secret, &auth).as_deref(),
                Some(message.as_slice())
            );
            // Another secret, or another browser's key, reads nothing.
            assert_eq!(decrypt(body, &receiver_secret, &[8u8; AUTH_LEN]), None);
            let stranger = SecretKey::try_generate().unwrap();
            assert_eq!(decrypt(body, &stranger, &auth), None);
            // Neither does a message changed on the way.
            let mut changed = body.clone();
            let last = changed.len() - 1;
            changed[last] ^= 1;
            assert_eq!(decrypt(&changed, &receiver_secret, &auth), None);
        }

        // What does not fit in one record is refused, not split.
        let long = vec![b'x'; 4096];
        assert_eq!(
            encrypt(&long, &receiver, &receiver_bytes, &auth),
            Err(Error::TooLong)
        );
        let longest = vec![b'x'; 4096 - 1 - TAG_LEN];
        assert!(encrypt(&longest, &receiver, &receiver_bytes, &auth).is_ok());
    }
}
