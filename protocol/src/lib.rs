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

pub mod direct;
pub mod founder;
pub mod messages;
pub mod room_keys;
pub mod tickets;

pub use founder::FounderProof;
pub use messages::{Envelope, MessageId, Payload};
pub use room_keys::RoomKey;
pub use tickets::Ticket;

/// Identifies a member: the public half of their identity key
pub use iroh::EndpointId;

/// Identifies a room: the gossip topic its members share
pub type RoomId = iroh_gossip::TopicId;
