//! Private conversations between two members.
//!
//! A conversation is a room like any other, except that nobody has to send an
//! invite: each side works out the same room id and key from their own secret
//! key and the other's public key (X25519). No third person can, including
//! the other members of a room the two share.
//!
//! Identity keys are Ed25519, so they are converted to X25519 first, the same
//! way libsodium does it. The keys never change, so a stolen identity key
//! also opens that person's past conversations.

use iroh::{EndpointId, SecretKey};

use crate::{RoomId, RoomKey};

const ID_CONTEXT: &str = "iridium 2026-12 direct conversation id v1";
const KEY_CONTEXT: &str = "iridium 2026-12 direct conversation key v1";

/// The room id and key of the conversation between us and `peer`. `None` if
/// `peer` isn't a usable key, or is our own.
#[must_use]
pub fn conversation(me: &SecretKey, peer: &EndpointId) -> Option<(RoomId, RoomKey)> {
    let mine = me.public();
    if mine == *peer {
        return None;
    }
    let shared = peer
        .as_verifying_key()
        .to_montgomery()
        .mul_clamped(me.as_signing_key().to_scalar_bytes())
        .to_bytes();
    // A few degenerate public keys give everyone the same "secret".
    if shared == [0; 32] {
        return None;
    }

    let (first, second) = if mine.as_bytes() < peer.as_bytes() {
        (&mine, peer)
    } else {
        (peer, &mine)
    };
    let derive = |context: &str| {
        let mut hasher = blake3::Hasher::new_derive_key(context);
        hasher.update(&shared);
        hasher.update(first.as_bytes());
        hasher.update(second.as_bytes());
        *hasher.finalize().as_bytes()
    };
    Some((
        RoomId::from_bytes(derive(ID_CONTEXT)),
        RoomKey::from_bytes(derive(KEY_CONTEXT)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_derive_the_same_conversation() {
        let (ada, bob) = (SecretKey::generate(), SecretKey::generate());
        let ours = conversation(&ada, &bob.public());
        assert!(ours.is_some());
        assert_eq!(ours, conversation(&bob, &ada.public()));
    }

    #[test]
    fn a_third_member_gets_something_else() {
        let (ada, bob, eve) = (
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
        );
        let ours = conversation(&ada, &bob.public());
        assert_ne!(ours, conversation(&eve, &bob.public()));
        assert_ne!(ours, conversation(&eve, &ada.public()));
    }

    #[test]
    fn refuses_ourselves_and_degenerate_keys() {
        let ada = SecretKey::generate();
        assert_eq!(conversation(&ada, &ada.public()), None);
        // The identity element: a valid encoding of a point of order 1
        let mut identity = [0; 32];
        identity[0] = 1;
        if let Ok(weak) = EndpointId::from_bytes(&identity) {
            assert_eq!(conversation(&ada, &weak), None);
        }
    }
}
