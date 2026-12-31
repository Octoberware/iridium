use std::fmt;

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::KeyInit;
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};

const HISTORY_NAMESPACE_CONTEXT: &str = "iridium 2026-12 room history namesapce v1";

/// Symmetric key shared by everyone who holds the room's invite ticket.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomKey([u8; 32]);

impl RoomKey {
    #[must_use]
    pub fn generate() -> Self {
        Self(rand::random())
    }

    pub(crate) const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn cipher(&self) -> XChaCha20Poly1305 {
        // Built from the fixed-size array, so the key length can't be wrong
        // (unlike `new_from_slice`, which has to check it at runtime).
        XChaCha20Poly1305::new(&self.0.into())
    }

    #[must_use]
    pub fn history_namespace_seed(&self, topic: &TopicId) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new_derive_key(HISTORY_NAMESPACE_CONTEXT);
        hasher.update(&self.0);
        hasher.update(topic.as_bytes());
        *hasher.finalize().as_bytes()
    }
}

impl fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomKey(..)") // never log key material
    }
}
