use std::fmt;

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::KeyInit;
use serde::{Deserialize, Serialize};

/// Symmetric key shared by everyone who holds the room's invite ticket.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomKey([u8; 32]);

impl RoomKey {
    pub fn generate() -> Self {
        Self(rand::random())
    }

    pub(crate) fn cipher(&self) -> XChaCha20Poly1305 {
        // Built from the fixed-size array, so the key length can't be wrong
        // (unlike `new_from_slice`, which has to check it at runtime).
        XChaCha20Poly1305::new(&self.0.into())
    }
}

impl fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomKey(..)") // never log key material
    }
}
