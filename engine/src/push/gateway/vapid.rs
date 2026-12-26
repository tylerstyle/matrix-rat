//! The gateway's own key, and the token it signs with it for each message (VAPID, RFC
//! 8292).
//!
//! A browser subscribes with the gateway's public key (the server's `.well-known` names
//! it); its push service then takes messages for that subscription only with a token
//! signed by the matching private key. So the key file is the gateway's one secret:
//! whoever has it can send to every subscription made for it (though not read or write
//! what the browser shows: that needs each subscription's own secrets as well).
//!
//! The file holds the private key (a P-256 scalar) as one line of base64url, the form
//! other Web Push tools use too. It is written once, `0600`, and never overwritten.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate;
use zeroize::Zeroizing;

use crate::push::decode;

/// How long a token holds. RFC 8292 allows a day; the common tools sign for 12 hours,
/// which every push service takes. A token is signed for each message.
pub const TOKEN_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);

/// A key file is one line of 43 characters; anything much larger is not one.
const MAX_KEY_FILE: u64 = 1024;

/// The longest contact (`--subject`) taken.
const MAX_SUBJECT: usize = 256;

/// The JOSE header of every token: an ES256 JWT.
const TOKEN_HEADER: &str = r#"{"typ":"JWT","alg":"ES256"}"#;

/// The gateway's signing key, with its public key in the form the `.well-known` and the
/// `Authorization` header carry (base64url of the 65 uncompressed bytes).
pub struct VapidKey {
    signing: SigningKey,
    public: String,
}

/// Hand-written: the private key never shows, and the public key is left out too.
impl std::fmt::Debug for VapidKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VapidKey")
    }
}

impl VapidKey {
    /// A new key from the system's random numbers.
    pub fn generate() -> anyhow::Result<Self> {
        let signing =
            SigningKey::try_generate().map_err(|_| anyhow!("the system gave no random numbers"))?;
        Ok(Self::from_signing(signing))
    }

    fn from_signing(signing: SigningKey) -> Self {
        let public =
            URL_SAFE_NO_PAD.encode(signing.verifying_key().to_sec1_point(false).as_bytes());
        Self { signing, public }
    }

    /// The key in a key file's text. What is not one key of P-256 is refused.
    pub fn from_file_text(text: &str) -> anyhow::Result<Self> {
        let bytes = decode(text.trim(), 64)
            .map(Zeroizing::new)
            .ok_or_else(|| anyhow!("the key file holds no key (one line of base64url)"))?;
        if bytes.len() != 32 {
            bail!("the key file holds no key of P-256 (32 bytes)");
        }
        let signing = SigningKey::from_slice(&bytes)
            .map_err(|_| anyhow!("the key file holds no valid key of P-256"))?;
        Ok(Self::from_signing(signing))
    }

    /// The text of the key file: the private key, base64url, one line.
    pub(super) fn file_text(&self) -> Zeroizing<String> {
        let bytes = Zeroizing::new(self.signing.to_bytes());
        let mut text = Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice()));
        text.push('\n');
        text
    }

    /// The public key, base64url: for the server's `.well-known`.
    pub fn public_key(&self) -> &str {
        &self.public
    }

    /// The `Authorization` header for a message to the push service at `audience` (the
    /// origin of the subscription's endpoint): `vapid t=<token>, k=<public key>`. The
    /// token says who sends (`subject`, a `mailto:` or `https:` contact for the push
    /// service) and holds for [`TOKEN_LIFETIME`] from `now`.
    pub fn authorization(
        &self,
        audience: &str,
        subject: &str,
        now: SystemTime,
    ) -> anyhow::Result<String> {
        let expires = now
            .duration_since(UNIX_EPOCH)
            .map_err(|_| anyhow!("the clock is before 1970"))?
            .saturating_add(TOKEN_LIFETIME)
            .as_secs();
        let claims = serde_json::json!({ "aud": audience, "exp": expires, "sub": subject });
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(TOKEN_HEADER),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
        );
        let signature: Signature = self
            .signing
            .try_sign(signed.as_bytes())
            .map_err(|_| anyhow!("could not sign"))?;
        Ok(format!(
            "vapid t={signed}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            self.public
        ))
    }
}

/// `matrix-rat push-gateway keygen FILE`: makes a key, writes it to a new file that
/// only its owner can read, and returns its public key. An existing file is never
/// overwritten.
pub fn keygen(path: &Path) -> anyhow::Result<String> {
    let key = VapidKey::generate()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| {
            if err.kind() == io::ErrorKind::AlreadyExists {
                anyhow!("the file exists already; a key file is never overwritten")
            } else {
                anyhow::Error::new(err).context("could not make the key file")
            }
        })?;
    let written = file
        .write_all(key.file_text().as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(err) = written {
        // Half a key is no key, and would stand in the way of the next try.
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(anyhow::Error::new(err).context("could not write the key file"));
    }
    Ok(key.public_key().to_owned())
}

/// `matrix-rat push-gateway public-key FILE`: the public key of the key in a key file.
pub fn public_key(path: &Path) -> anyhow::Result<String> {
    Ok(read_key_file(path)?.public_key().to_owned())
}

/// The key in the key file at `path`. A file that others than its owner may read is
/// used, but said so in the log.
pub fn read_key_file(path: &Path) -> anyhow::Result<VapidKey> {
    let mut file = File::open(path).context("could not open the key file")?;
    if let Ok(meta) = file.metadata()
        && meta.permissions().mode() & 0o077 != 0
    {
        tracing::warn!("push gateway: the key file can be read by other users than its owner");
    }
    let mut bytes = Zeroizing::new(Vec::new());
    (&mut file)
        .take(MAX_KEY_FILE + 1)
        .read_to_end(&mut bytes)
        .context("could not read the key file")?;
    if bytes.len() as u64 > MAX_KEY_FILE {
        bail!("the key file is too large to be a key file");
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| anyhow!("the key file is not text"))?;
    VapidKey::from_file_text(text)
}

/// Whether `subject` can stand in a token as the contact for the push services: a
/// `mailto:` address or an `https:` URL, on one line.
pub fn check_subject(subject: &str) -> Result<(), &'static str> {
    const WHAT: &str = "--subject must be a mailto: address or an https: URL";
    if subject.is_empty()
        || subject.len() > MAX_SUBJECT
        || subject.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(WHAT);
    }
    if let Some(address) = subject.strip_prefix("mailto:") {
        let fine = address
            .split_once('@')
            .is_some_and(|(user, host)| !user.is_empty() && host.contains('.'));
        return if fine { Ok(()) } else { Err(WHAT) };
    }
    match url::Url::parse(subject) {
        Ok(url) if url.scheme() == "https" && url.host().is_some() => Ok(()),
        Ok(_) | Err(_) => Err(WHAT),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier;

    use super::*;

    /// A folder of the test's own, gone when the test ends.
    pub(crate) struct Folder(pub PathBuf);

    impl Folder {
        pub(crate) fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "mr-push-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The token is an ES256 JWT that the public key verifies, for the push service's
    /// origin, from the contact given, and it ends within the hours RFC 8292 allows.
    #[test]
    fn a_vapid_token_verifies_with_the_public_key_and_names_the_push_service() {
        let key = VapidKey::generate().unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        let header = key
            .authorization("https://fcm.googleapis.com", "mailto:push@example.org", now)
            .unwrap();
        let rest = header.strip_prefix("vapid t=").unwrap();
        let (token, public) = rest.split_once(", k=").unwrap();
        assert_eq!(public, key.public_key());

        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3, "{token}");
        let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).unwrap();
        let jose: serde_json::Value = serde_json::from_slice(&decode(parts[0])).unwrap();
        assert_eq!(jose, serde_json::json!({"typ": "JWT", "alg": "ES256"}));
        let claims: serde_json::Value = serde_json::from_slice(&decode(parts[1])).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["sub"], "mailto:push@example.org");
        let expires = claims["exp"].as_u64().unwrap();
        assert_eq!(expires, 1_765_000_000 + 12 * 60 * 60);
        assert!(expires - 1_765_000_000 <= 24 * 60 * 60);

        // The signature is r and s, 64 bytes, over the first two parts, and the public
        // key of the header verifies it.
        let signature = Signature::from_slice(&decode(parts[2])).unwrap();
        let verifying = VerifyingKey::from_sec1_bytes(&decode(public)).unwrap();
        let signed = format!("{}.{}", parts[0], parts[1]);
        verifying.verify(signed.as_bytes(), &signature).unwrap();
        // Not another key, and not changed claims.
        let other = VapidKey::generate().unwrap();
        let other = VerifyingKey::from_sec1_bytes(&decode(other.public_key())).unwrap();
        assert!(other.verify(signed.as_bytes(), &signature).is_err());
        let changed = format!(
            "{}.{}",
            parts[0],
            URL_SAFE_NO_PAD.encode(b"{\"aud\":\"x\"}")
        );
        assert!(verifying.verify(changed.as_bytes(), &signature).is_err());
        // The public key is the 65 uncompressed bytes.
        assert_eq!(decode(public).len(), 65);
        assert_eq!(decode(public)[0], 4);
        // A contact with quotes stays a string of the claims.
        let header = key
            .authorization("https://x.example", "https://example.org/\"x\"", now)
            .unwrap();
        let token = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split(", k=")
            .next()
            .unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&decode(token.split('.').nth(1).unwrap())).unwrap();
        assert_eq!(claims["sub"], "https://example.org/\"x\"");
    }

    /// `keygen` writes a file only its owner can read, prints the public key that goes
    /// with it, and never writes over a file, not even its own.
    #[test]
    fn keygen_writes_a_private_file_and_never_overwrites_one() {
        let folder = Folder::new("keygen");
        let path = folder.0.join("vapid.key");
        let public = keygen(&path).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.len(), 44, "{text:?}");
        assert!(text.ends_with('\n'));
        assert_eq!(public_key(&path).unwrap(), public);
        assert_eq!(read_key_file(&path).unwrap().public_key(), public);
        assert_eq!(URL_SAFE_NO_PAD.decode(&public).unwrap().len(), 65);

        let err = keygen(&path).unwrap_err();
        assert!(err.to_string().contains("never overwritten"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // Nor a file of something else.
        let other = folder.0.join("notes.txt");
        std::fs::write(&other, "keep me").unwrap();
        assert!(keygen(&other).is_err());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep me");
        // A second key is another key.
        let second = keygen(&folder.0.join("second.key")).unwrap();
        assert_ne!(second, public);
        // Where no file can be made, nothing is said to be made.
        assert!(keygen(&folder.0.join("missing").join("vapid.key")).is_err());
    }

    /// What is not a key of P-256 in base64url is refused, with words that hold
    /// nothing of the file.
    #[test]
    fn a_key_file_that_holds_no_key_is_refused() {
        let folder = Folder::new("badkey");
        let good = VapidKey::generate().unwrap();
        let line = good.file_text();
        // The line as written, without its newline, and with blanks around it.
        for text in [line.trim().to_owned(), format!("  {}\n\n", line.trim())] {
            assert_eq!(
                VapidKey::from_file_text(&text).unwrap().public_key(),
                good.public_key()
            );
        }
        let zero = URL_SAFE_NO_PAD.encode([0u8; 32]);
        let order = URL_SAFE_NO_PAD.encode([0xffu8; 32]);
        let short = URL_SAFE_NO_PAD.encode([1u8; 31]);
        for bad in [
            "",
            "not a key",
            "-----BEGIN EC PRIVATE KEY-----",
            zero.as_str(),
            order.as_str(),
            short.as_str(),
        ] {
            let err = VapidKey::from_file_text(bad).unwrap_err().to_string();
            assert!(err.starts_with("the key file holds no"), "{bad:?}: {err}");
        }
        let large = folder.0.join("large.key");
        std::fs::write(&large, "A".repeat(4096)).unwrap();
        assert!(read_key_file(&large).is_err());
        assert!(read_key_file(&folder.0.join("absent.key")).is_err());
    }

    #[test]
    fn the_subject_is_a_mailto_address_or_an_https_url() {
        for fine in [
            "mailto:push@example.org",
            "https://example.org",
            "https://example.org/contact",
        ] {
            assert_eq!(check_subject(fine), Ok(()), "{fine}");
        }
        let long = format!("mailto:{}@example.org", "a".repeat(300));
        for bad in [
            "",
            "push@example.org",
            "mailto:",
            "mailto:push",
            "mailto:@example.org",
            "mailto:push@localhost",
            "http://example.org",
            "https://",
            "https://exa mple.org",
            "mailto:push@example.org\nX: y",
            "ftp://example.org",
            long.as_str(),
        ] {
            assert!(check_subject(bad).is_err(), "{bad:?}");
        }
    }
}
