//! Wire format: invite tickets and encrypted, signed chat messages.
//!
//! Every gossip message is:
//!
//! ```text
//! nonce (24 bytes) || XChaCha20-Poly1305( room_key, aad = topic id,
//!     postcard(Signed { from, data = postcard(Envelope), signature }) )
//! ```
//!
//! * Encryption with the shared room key hides content *and* sender identity
//!   from anyone who isn't in the room (relays, gossip peers of other rooms).
//! * The ed25519 signature proves which member wrote it, so one member can't
//!   impersonate another.
//! * The topic id is bound as associated data, so a message can't be replayed
//!   into a different room that happens to share a key.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use chacha20poly1305::aead::{Aead, KeyInit, Payload as AeadPayload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use iroh::{EndpointAddr, PublicKey, SecretKey, Signature};
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};

const NONCE_LEN: usize = 24;
const TICKET_PREFIX: &str = "chat";
const TICKET_VERSION: u8 = 1;

// ---------------------------------------------------------------------------
// Room key
// ---------------------------------------------------------------------------

/// Symmetric key shared by everyone who holds the room's invite ticket.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomKey([u8; 32]);

impl RoomKey {
    pub fn generate() -> Self {
        Self(rand::random())
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new_from_slice(&self.0).expect("key is 32 bytes")
    }
}

impl fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomKey(..)") // never log key material
    }
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// What members say to each other. Add variants here as features grow
/// (edits, reactions, history sync…); old clients will fail to decode
/// unknown variants and simply ignore them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Payload {
    /// Announces (or re-announces) our display name.
    Hello {
        name: String,
    },
    Chat {
        text: String,
    },
    /// Polite goodbye when leaving a room.
    Bye,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    payload: Payload,
    sent_at_ms: u64,
    /// Gossip de-duplicates by content hash; the nonce keeps two identical
    /// messages ("ok", "ok") from being collapsed into one.
    nonce: [u8; 16],
}

#[derive(Serialize, Deserialize)]
struct Signed {
    from: PublicKey,
    data: Vec<u8>,
    signature: Vec<u8>,
}

/// A message that decrypted and verified correctly.
#[derive(Debug, Clone)]
pub struct Incoming {
    pub from: PublicKey,
    pub payload: Payload,
    pub sent_at: SystemTime,
}

#[derive(Debug)]
pub enum DecodeError {
    TooShort,
    /// Wrong key, wrong room, or tampered with.
    Decrypt,
    Format(postcard::Error),
    BadSignature,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "message too short"),
            Self::Decrypt => write!(f, "could not decrypt (wrong key or tampered)"),
            Self::Format(e) => write!(f, "malformed message: {e}"),
            Self::BadSignature => write!(f, "invalid signature"),
        }
    }
}

impl std::error::Error for DecodeError {}

pub fn encode(secret: &SecretKey, key: &RoomKey, topic: &TopicId, payload: Payload) -> Bytes {
    let envelope = Envelope {
        payload,
        sent_at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or_default(),
        nonce: rand::random(),
    };
    let data = postcard::to_stdvec(&envelope).expect("serialize envelope");
    let signature = secret.sign(&data).to_bytes().to_vec();
    let signed = Signed {
        from: secret.public(),
        data,
        signature,
    };
    let plaintext = postcard::to_stdvec(&signed).expect("serialize signed message");

    let nonce_bytes: [u8; NONCE_LEN] = rand::random();
    let ciphertext = key
        .cipher()
        .encrypt(
            &XNonce::from(nonce_bytes),
            AeadPayload {
                msg: &plaintext,
                aad: topic.as_bytes(),
            },
        )
        .expect("encryption cannot fail for in-memory buffers");

    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    out.into()
}

pub fn decode(key: &RoomKey, topic: &TopicId, bytes: &[u8]) -> Result<Incoming, DecodeError> {
    if bytes.len() < NONCE_LEN {
        return Err(DecodeError::TooShort);
    }
    let (nonce, ciphertext) = bytes.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().expect("split at NONCE_LEN");
    let plaintext = key
        .cipher()
        .decrypt(
            &XNonce::from(nonce),
            AeadPayload {
                msg: ciphertext,
                aad: topic.as_bytes(),
            },
        )
        .map_err(|_| DecodeError::Decrypt)?;

    let signed: Signed = postcard::from_bytes(&plaintext).map_err(DecodeError::Format)?;
    let signature: [u8; 64] = signed
        .signature
        .as_slice()
        .try_into()
        .map_err(|_| DecodeError::BadSignature)?;
    signed
        .from
        .verify(&signed.data, &Signature::from_bytes(&signature))
        .map_err(|_| DecodeError::BadSignature)?;

    let envelope: Envelope = postcard::from_bytes(&signed.data).map_err(DecodeError::Format)?;
    Ok(Incoming {
        from: signed.from,
        payload: envelope.payload,
        sent_at: UNIX_EPOCH + Duration::from_millis(envelope.sent_at_ms),
    })
}

// ---------------------------------------------------------------------------
// Tickets
// ---------------------------------------------------------------------------

/// Everything needed to join a room. It contains the room key, so anyone
/// holding a ticket can read the room: share it only over a trusted channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ticket {
    version: u8,
    pub name: String,
    pub topic: TopicId,
    pub key: RoomKey,
    /// Peers to contact first. Any one of them being online is enough.
    pub peers: Vec<EndpointAddr>,
}

impl Ticket {
    pub fn new(name: String, topic: TopicId, key: RoomKey, peers: Vec<EndpointAddr>) -> Self {
        Self {
            version: TICKET_VERSION,
            name,
            topic,
            key,
            peers,
        }
    }
}

impl fmt::Display for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = postcard::to_stdvec(self).expect("serialize ticket");
        let mut text = data_encoding::BASE32_NOPAD.encode(&bytes);
        text.make_ascii_lowercase();
        write!(f, "{TICKET_PREFIX}{text}")
    }
}

#[derive(Debug)]
pub struct TicketError(String);

impl fmt::Display for TicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid invite ticket: {}", self.0)
    }
}

impl std::error::Error for TicketError {}

impl FromStr for Ticket {
    type Err = TicketError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Tolerate whitespace/newlines picked up while copy-pasting.
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        let body = s
            .strip_prefix(TICKET_PREFIX)
            .ok_or_else(|| TicketError(format!("should start with \"{TICKET_PREFIX}\"")))?;
        let bytes = data_encoding::BASE32_NOPAD
            .decode(body.to_ascii_uppercase().as_bytes())
            .map_err(|e| TicketError(e.to_string()))?;
        let ticket: Ticket =
            postcard::from_bytes(&bytes).map_err(|e| TicketError(e.to_string()))?;
        if ticket.version != TICKET_VERSION {
            return Err(TicketError(format!(
                "unsupported version {}",
                ticket.version
            )));
        }
        Ok(ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topic() -> TopicId {
        TopicId::from_bytes(rand::random())
    }

    #[test]
    fn roundtrip() {
        let me = SecretKey::generate();
        let key = RoomKey::generate();
        let t = topic();
        let wire = encode(&me, &key, &t, Payload::Chat { text: "hi".into() });
        let msg = decode(&key, &t, &wire).unwrap();
        assert_eq!(msg.from, me.public());
        assert_eq!(msg.payload, Payload::Chat { text: "hi".into() });
    }

    #[test]
    fn identical_messages_differ_on_the_wire() {
        let me = SecretKey::generate();
        let (key, t) = (RoomKey::generate(), topic());
        let a = encode(&me, &key, &t, Payload::Chat { text: "ok".into() });
        let b = encode(&me, &key, &t, Payload::Chat { text: "ok".into() });
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_key_or_room_is_rejected() {
        let me = SecretKey::generate();
        let (key, t) = (RoomKey::generate(), topic());
        let wire = encode(&me, &key, &t, Payload::Bye);
        assert!(matches!(
            decode(&RoomKey::generate(), &t, &wire),
            Err(DecodeError::Decrypt)
        ));
        assert!(matches!(
            decode(&key, &topic(), &wire),
            Err(DecodeError::Decrypt)
        ));
    }

    #[test]
    fn tampering_is_rejected() {
        let me = SecretKey::generate();
        let (key, t) = (RoomKey::generate(), topic());
        let mut wire = encode(&me, &key, &t, Payload::Bye).to_vec();
        let last = wire.len() - 1;
        wire[last] ^= 1;
        assert!(decode(&key, &t, &wire).is_err());
    }

    #[test]
    fn ticket_roundtrip() {
        let peer = EndpointAddr::new(SecretKey::generate().public());
        let ticket = Ticket::new("Book club".into(), topic(), RoomKey::generate(), vec![peer]);
        let text = format!(" {ticket}\n");
        let parsed: Ticket = text.parse().unwrap();
        assert_eq!(parsed.name, "Book club");
        assert_eq!(parsed.topic, ticket.topic);
        assert_eq!(parsed.key, ticket.key);
        assert_eq!(parsed.peers.len(), 1);
        assert!("nope".parse::<Ticket>().is_err());
    }
}
