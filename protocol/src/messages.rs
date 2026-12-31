use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use chacha20poly1305::XNonce;
use chacha20poly1305::aead::{Aead, Payload as AeadPayload};
use iroh::{PublicKey, SecretKey, Signature};
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};

use crate::founder::FounderProof;
use crate::room_keys::RoomKey;

const NONCE_LEN: usize = 24;

/// What members say to each other. Add variants here as features grow
/// (edits, reactions, history sync...); old clients will fail to decode
/// unknown variants and simply ignore them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Payload {
    /// Announces (or re-announces) current user's display name
    Hello { name: String },
    Chat {
        text: String,
        /// Members this message @-mentions, by key. Keys, not names, because
        /// display names aren't unique
        mentions: Vec<PublicKey>,
    },
    /// Polite goodbye when leaving a room.
    Bye,
    /// `/me waves`: shown as "* name waves". Added after the variants above
    /// so plain chat stays readable by builds that predate it
    Action {
        text: String,
        mentions: Vec<PublicKey>,
    },
    /// `/topic`: sets the room's subject line. Empty clears it. "Topic" already
    /// means something else to gossip
    Subject { text: String },
    /// Tells members who founded the room. This and the variants below only
    /// count if the proof matches the sender
    Founded { proof: FounderProof },
    /// Removes a member once; they can come back with an invite
    Kick {
        proof: FounderProof,
        target: PublicKey,
        reason: String,
    },
    /// Removes a member and ignores them until they are unbanned
    Ban {
        proof: FounderProof,
        target: PublicKey,
        reason: String,
    },
    Unban {
        proof: FounderProof,
        target: PublicKey,
    },
}

/// Unique id of one message, chosen at random by its sender. Edits,
/// reactions, replies, history sync and spoiler state all refer to it
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MessageId([u8; 16]);

impl MessageId {
    #[must_use]
    pub fn random() -> Self {
        Self(rand::random())
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Lowercase hex, 32 characters
    #[must_use]
    pub fn to_hex(self) -> String {
        data_encoding::HEXLOWER.encode(&self.0)
    }
}

impl fmt::Debug for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MessageId({})", self.to_hex())
    }
}

/// What gets signed: the payload plus its id and send time.
///
/// The `id` field sits where earlier builds had a random `nonce` of the same
/// size, so the wire format is unchanged and older peers still interoperate.
/// It also keeps two identical messages ("ok", "ok") from being collapsed
/// into one by gossip, which de-duplicates by content hash
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub payload: Payload,
    pub sent_at_ms: u64,
    pub id: MessageId,
}

impl Envelope {
    /// A new message with the given id, stamped with the current time
    #[must_use]
    pub fn new(id: MessageId, payload: Payload) -> Self {
        Self {
            payload,
            sent_at_ms: now_ms(),
            id,
        }
    }

    /// A new message with a fresh random id
    #[must_use]
    pub fn fresh(payload: Payload) -> Self {
        Self::new(MessageId::random(), payload)
    }

    #[must_use]
    pub fn sent_at(&self) -> SystemTime {
        system_time(self.sent_at_ms)
    }
}

/// Milliseconds since the Unix epoch, or 0 if the clock is before it
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

/// A timestamp too far in the future to represent falls back to the epoch
#[must_use]
pub fn system_time(ms: u64) -> SystemTime {
    UNIX_EPOCH
        .checked_add(Duration::from_millis(ms))
        .unwrap_or(UNIX_EPOCH)
}

#[derive(Serialize, Deserialize)]
struct Signed {
    from: PublicKey,
    data: Vec<u8>,
    signature: Vec<u8>,
}

/// A message that decrypted and verified correctly
#[derive(Debug, Clone)]
pub struct Incoming {
    pub from: PublicKey,
    pub envelope: Envelope,
}

#[derive(Debug)]
pub enum DecodeError {
    TooShort,
    /// Wrong key, wrong room, or tampered with.
    Decrypt,
    Format(postcard::Error),
    BadSignature,
}

/// Why a message couldn't be turned into bytes. Neither should happen for
/// in-memory data, but they are reported rather than panicking.
#[derive(Debug)]
pub enum EncodeError {
    Serialize(postcard::Error),
    Encrypt,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialize(e) => write!(f, "could not serialize message: {e}"),
            Self::Encrypt => write!(f, "could not encrypt message"),
        }
    }
}

impl std::error::Error for EncodeError {}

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

/// Sign a message then encrypt it
///
/// # Errors
///
/// If the message cannot be serialized or encrypted
pub fn encode(
    secret: &SecretKey,
    key: &RoomKey,
    topic: &TopicId,
    envelope: &Envelope,
) -> Result<Bytes, EncodeError> {
    let data = postcard::to_stdvec(envelope).map_err(EncodeError::Serialize)?;
    let signature = secret.sign(&data).to_bytes().to_vec();
    let signed = Signed {
        from: secret.public(),
        data,
        signature,
    };
    let plaintext = postcard::to_stdvec(&signed).map_err(EncodeError::Serialize)?;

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
        .map_err(|_| EncodeError::Encrypt)?;

    let mut out = Vec::with_capacity(NONCE_LEN.saturating_add(ciphertext.len()));
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out.into())
}

/// Decrypt a message and check the signature
///
/// # Errors
///
/// If the bytes are malformed, were encrypted for another room (or with another key),
/// or carry an invalid signature
pub fn decode(key: &RoomKey, topic: &TopicId, bytes: &[u8]) -> Result<Incoming, DecodeError> {
    let (nonce, ciphertext) = bytes
        .split_first_chunk::<NONCE_LEN>()
        .ok_or(DecodeError::TooShort)?;
    let plaintext = key
        .cipher()
        .decrypt(
            &XNonce::from(*nonce),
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
        envelope,
    })
}

#[cfg(test)]
mod tests {
    use crate::{messages::Payload, room_keys::RoomKey, tickets::Ticket};
    use iroh::{EndpointAddr, SecretKey};
    use iroh_gossip::TopicId;

    use super::*;

    fn topic() -> TopicId {
        TopicId::from_bytes(rand::random())
    }

    #[test]
    fn roundtrip() {
        let me = SecretKey::generate();
        let key = RoomKey::generate();
        let t = topic();
        let mentioned = SecretKey::generate().public();
        let chat = Payload::Chat {
            text: "hi @ana".into(),
            mentions: vec![mentioned],
        };
        let envelope = Envelope::fresh(chat.clone());
        let wire = encode(&me, &key, &t, &envelope).unwrap();
        let msg = decode(&key, &t, &wire).unwrap();
        assert_eq!(msg.from, me.public());
        assert_eq!(msg.envelope, envelope);
        assert_eq!(msg.envelope.payload, chat);
    }

    /// postcard numbers variants by position, so moving one would break every
    /// build and all history that came before
    #[test]
    fn payload_numbering_is_stable() {
        let proof = FounderProof::from_bytes([0; 32]);
        let target = SecretKey::generate().public();
        let (text, reason) = (String::new, String::new);
        let payloads = [
            Payload::Hello { name: text() },
            Payload::Chat {
                text: text(),
                mentions: vec![],
            },
            Payload::Bye,
            Payload::Action {
                text: text(),
                mentions: vec![],
            },
            Payload::Subject { text: text() },
            Payload::Founded { proof },
            Payload::Kick {
                proof,
                target,
                reason: reason(),
            },
            Payload::Ban {
                proof,
                target,
                reason: reason(),
            },
            Payload::Unban { proof, target },
        ];
        for (number, payload) in (0_u8..).zip(payloads) {
            let bytes = postcard::to_stdvec(&payload).unwrap();
            assert_eq!(bytes[0], number, "{payload:?}");
        }
    }

    #[test]
    fn identical_messages_differ_on_the_wire() {
        let me = SecretKey::generate();
        let (key, t) = (RoomKey::generate(), topic());
        let ok = || {
            Envelope::fresh(Payload::Chat {
                text: "ok".into(),
                mentions: vec![],
            })
        };
        let (a, b) = (ok(), ok());
        assert_ne!(a.id, b.id, "every message gets its own id");
        let a = encode(&me, &key, &t, &a).unwrap();
        let b = encode(&me, &key, &t, &b).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_key_or_room_is_rejected() {
        let me = SecretKey::generate();
        let (key, t) = (RoomKey::generate(), topic());
        let wire = encode(&me, &key, &t, &Envelope::fresh(Payload::Bye)).unwrap();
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
        let mut wire = encode(&me, &key, &t, &Envelope::fresh(Payload::Bye))
            .unwrap()
            .to_vec();
        let last = wire.len() - 1;
        wire[last] ^= 1;
        assert!(decode(&key, &t, &wire).is_err());
    }

    #[test]
    fn ticket_roundtrip() {
        let peer = EndpointAddr::new(SecretKey::generate().public());
        let ticket = Ticket::new("Book club".into(), topic(), RoomKey::generate(), vec![peer]);
        let text = format!(" {}\n", ticket.to_text().unwrap());
        let parsed: Ticket = text.parse().unwrap();
        assert_eq!(parsed.name, "Book club");
        assert_eq!(parsed.topic, ticket.topic);
        assert_eq!(parsed.key, ticket.key);
        assert_eq!(parsed.peers.len(), 1);
        assert!("nope".parse::<Ticket>().is_err());
    }
}
