//! An https address for a server of the tests: [`fake::Server`] speaks plain http, and
//! this stands in front of it and speaks TLS with whoever comes.
//!
//! It is as much of TLS 1.2 as the app's own client needs to be answered (RFC 5246, with
//! ECDHE on P-256 and AES-128-GCM: RFC 8422 and RFC 5288), from the crates the push gateway
//! has already. It protects nothing: what it shows for a certificate and for a signature is
//! a single zero, which only the tests' clients take ([`super::http_client`]).

use std::io::{Error, Result};

use aes_gcm::Aes128Gcm;
use aes_gcm::aead::{Aead, KeyInit, Nonce, Payload};
use hkdf::Hkdf;
use p256::elliptic_curve::Generate;
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

use crate::matrix::spaces::fake;

/// The kinds of a record.
const CHANGE_CIPHER_SPEC: u8 = 20;
const HANDSHAKE: u8 = 22;
const DATA: u8 = 23;

/// The kinds of a message of the handshake.
const SERVER_HELLO: u8 = 2;
const CERTIFICATE: u8 = 11;
const SERVER_KEY: u8 = 12;
const SERVER_HELLO_DONE: u8 = 14;
const FINISHED: u8 = 20;

/// What AES-GCM adds: the part of the nonce that goes with the record, and the tag.
const NONCE: usize = 8;
const TAG: usize = 16;

pub(super) struct Front {
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Front {
    /// An https address where `server` answers.
    pub async fn of(server: &fake::Server) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let behind = server.url.trim_start_matches("http://").to_owned();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let behind = behind.clone();
                // A client that goes away in the middle is no concern of the test.
                tokio::spawn(async move { drop(serve(stream, &behind).await) });
            }
        });
        Self { url, task }
    }
}

/// One connection: what comes in goes to the server at `behind`, and its answer back. The
/// server closes after it, and so does this.
async fn serve(stream: TcpStream, behind: &str) -> Result<()> {
    let (mut from, mut to) = shake_hands(stream).await?;
    let (mut answer, mut request) = TcpStream::connect(behind).await?.into_split();
    let asking = async {
        while let Ok((DATA, data)) = from.record().await {
            request.write_all(&data).await?;
        }
        Ok(())
    };
    let answering = async {
        let mut data = [0; 4096];
        loop {
            match answer.read(&mut data).await? {
                0 => return Ok(()),
                n => to.record(DATA, &data[..n]).await?,
            }
        }
    };
    tokio::select! {
        done = asking => done,
        done = answering => done,
    }
}

/// The client's side of the connection.
struct Incoming {
    stream: OwnedReadHalf,
    keys: Option<Keys>,
}

/// The server's.
struct Outgoing {
    stream: OwnedWriteHalf,
    keys: Option<Keys>,
}

/// What one side encrypts with.
struct Keys {
    cipher: Aes128Gcm,
    salt: [u8; 4],
    /// The number of the next record.
    next: u64,
}

impl Keys {
    fn new(key: &[u8], salt: &[u8]) -> Self {
        Self {
            cipher: Aes128Gcm::new_from_slice(key).unwrap(),
            salt: salt.try_into().unwrap(),
            next: 0,
        }
    }

    /// The nonce of a record, and what is authenticated beside its `len` bytes.
    fn nonce(
        &mut self,
        explicit: [u8; NONCE],
        kind: u8,
        len: usize,
    ) -> (Nonce<Aes128Gcm>, Vec<u8>) {
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&self.salt);
        nonce[4..].copy_from_slice(&explicit);
        let beside = [&self.next.to_be_bytes()[..], &[kind, 3, 3], &be16(len)].concat();
        self.next += 1;
        (nonce.into(), beside)
    }
}

impl Incoming {
    /// The next record: its kind, and what it carries.
    async fn record(&mut self) -> Result<(u8, Vec<u8>)> {
        let mut head = [0; 5];
        self.stream.read_exact(&mut head).await?;
        let mut data = vec![0; usize::from(u16::from_be_bytes([head[3], head[4]]))];
        self.stream.read_exact(&mut data).await?;
        let Some(keys) = &mut self.keys else {
            return Ok((head[0], data));
        };
        let (explicit, sealed) = data.split_at_checked(NONCE).ok_or_else(broken)?;
        let len = sealed.len().checked_sub(TAG).ok_or_else(broken)?;
        let (nonce, aad) = keys.nonce(explicit.try_into().unwrap(), head[0], len);
        let sealed = Payload {
            msg: sealed,
            aad: &aad,
        };
        let data = keys.cipher.decrypt(&nonce, sealed).map_err(|_| broken())?;
        Ok((head[0], data))
    }

    async fn record_of(&mut self, kind: u8) -> Result<Vec<u8>> {
        match self.record().await? {
            (found, data) if found == kind => Ok(data),
            _ => Err(broken()),
        }
    }
}

impl Outgoing {
    async fn record(&mut self, kind: u8, data: &[u8]) -> Result<()> {
        let data = match &mut self.keys {
            None => data.to_vec(),
            Some(keys) => {
                let explicit = keys.next.to_be_bytes();
                let (nonce, aad) = keys.nonce(explicit, kind, data.len());
                let open = Payload {
                    msg: data,
                    aad: &aad,
                };
                let sealed = keys.cipher.encrypt(&nonce, open).map_err(|_| broken())?;
                [&explicit[..], &sealed].concat()
            }
        };
        let record = [&[kind, 3, 3][..], &be16(data.len()), &data].concat();
        self.stream.write_all(&record).await
    }
}

/// The handshake, up to where both sides send their data.
async fn shake_hands(stream: TcpStream) -> Result<(Incoming, Outgoing)> {
    let (from, to) = stream.into_split();
    let mut from = Incoming {
        stream: from,
        keys: None,
    };
    let mut to = Outgoing {
        stream: to,
        keys: None,
    };

    // Kind, length and version come before its random number.
    let hello = from.record_of(HANDSHAKE).await?;
    let client_random = hello.get(6..38).ok_or_else(broken)?.to_vec();
    let mut server_random = [0; 32];
    getrandom::fill(&mut server_random).map_err(|_| broken())?;
    let secret = SecretKey::try_generate().map_err(|_| broken())?;
    let public = secret.public_key().to_sec1_point(false);
    let public = public.as_bytes();

    let flight = [
        message(
            SERVER_HELLO,
            // No session to come back to, ECDHE_ECDSA_WITH_AES_128_GCM_SHA256, no
            // compression and no extensions.
            &[&[3, 3][..], &server_random, &[0, 0xC0, 0x2B, 0]].concat(),
        ),
        // A list of one certificate, of one byte.
        message(CERTIFICATE, &[0, 0, 4, 0, 0, 1, 0]),
        message(
            SERVER_KEY,
            // The curve by its name (secp256r1) and the key on it, "signed" with
            // ecdsa_secp256r1_sha256 in one byte.
            &[&[3, 0, 23, 65][..], public, &[4, 3, 0, 1, 0]].concat(),
        ),
        message(SERVER_HELLO_DONE, &[]),
    ]
    .concat();
    to.record(HANDSHAKE, &flight).await?;

    let client_key = from.record_of(HANDSHAKE).await?;
    let point = client_key.get(5..).ok_or_else(broken)?;
    let point = PublicKey::from_sec1_bytes(point).map_err(|_| broken())?;
    let shared = secret.diffie_hellman(&point);
    let randoms = [&client_random[..], &server_random].concat();
    let master = derive(shared.raw_secret_bytes(), "master secret", &randoms, 48);
    let randoms = [&server_random[..], &client_random].concat();
    let keys = derive(&master, "key expansion", &randoms, 40);

    from.record_of(CHANGE_CIPHER_SPEC).await?;
    from.keys = Some(Keys::new(&keys[..16], &keys[32..36]));
    let finished = from.record_of(HANDSHAKE).await?;

    to.record(CHANGE_CIPHER_SPEC, &[1]).await?;
    to.keys = Some(Keys::new(&keys[16..32], &keys[36..]));
    let said = Sha256::digest([hello, flight, client_key, finished].concat());
    let proof = derive(&master, "server finished", &said, 12);
    to.record(HANDSHAKE, &message(FINISHED, &proof)).await?;
    Ok((from, to))
}

/// A message of the handshake.
fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    [&[kind, 0][..], &be16(body.len()), body].concat()
}

fn be16(len: usize) -> [u8; 2] {
    u16::try_from(len).unwrap().to_be_bytes()
}

/// `len` bytes of TLS 1.2's pseudorandom function.
fn derive(secret: &[u8], label: &str, seed: &[u8], len: usize) -> Vec<u8> {
    // HKDF's first step is HMAC, with the salt for its key.
    let hmac = |data: &[u8]| Hkdf::<Sha256>::extract(Some(secret), data).0.to_vec();
    let seed = [label.as_bytes(), seed].concat();
    let mut round = hmac(&seed);
    let mut out = Vec::new();
    while out.len() < len {
        out.extend(hmac(&[&round[..], &seed].concat()));
        round = hmac(&round);
    }
    out.truncate(len);
    out
}

fn broken() -> Error {
    Error::other("not what a client says here")
}
