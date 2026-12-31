//! Who founded a room, provable without a server.
//!
//! A room's id is a hash of its founder's key and a random salt. Showing the
//! salt therefore proves who the founder is: nobody can find another key and
//! salt that hash to the same id. The salt isn't secret, because it only means
//! something in a message signed by the founder's key.
//!
//! Rooms made before this existed have a random id, which nobody can prove
//! they founded.

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use crate::RoomId;

const ROOM_ID_CONTEXT: &str = "iridium 2026-12 room id from founder v1";

/// The salt that ties a room to its founder
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FounderProof([u8; 32]);

impl FounderProof {
    /// For a new room
    #[must_use]
    pub fn generate() -> Self {
        Self(rand::random())
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The id of the room that `founder` creates with this salt
    #[must_use]
    pub fn room_id(&self, founder: &EndpointId) -> RoomId {
        let mut hasher = blake3::Hasher::new_derive_key(ROOM_ID_CONTEXT);
        hasher.update(founder.as_bytes());
        hasher.update(&self.0);
        RoomId::from_bytes(*hasher.finalize().as_bytes())
    }

    /// Whether this proves that `id` founded `room`
    #[must_use]
    pub fn proves(&self, id: &EndpointId, room: &RoomId) -> bool {
        self.room_id(id) == *room
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    #[test]
    fn proves_only_the_real_founder_of_that_room() {
        let (ada, bob) = (
            SecretKey::generate().public(),
            SecretKey::generate().public(),
        );
        let proof = FounderProof::generate();
        let room = proof.room_id(&ada);
        assert!(proof.proves(&ada, &room));
        assert!(!proof.proves(&bob, &room), "someone else's key");
        assert!(!FounderProof::generate().proves(&ada, &room), "wrong salt");
        assert!(!proof.proves(&ada, &RoomId::from_bytes(rand::random())));
    }
}
