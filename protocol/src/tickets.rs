use std::fmt;
use std::str::FromStr;

use iroh::EndpointAddr;
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};

use super::room_keys::RoomKey;

const TICKET_PREFIX: &str = "chat";
const TICKET_VERSION: u8 = 1;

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
    #[must_use]
    pub const fn new(name: String, topic: TopicId, key: RoomKey, peers: Vec<EndpointAddr>) -> Self {
        Self {
            version: TICKET_VERSION,
            name,
            topic,
            key,
            peers,
        }
    }
}

impl Ticket {
    /// The ticket as text people can paste: `chat` + lowercase base32.
    ///
    /// This is a method rather than a `Display` impl because serializing can
    /// (in theory) fail, and `Display` has no way to report that: an error
    /// there makes `to_string()` panic.
    ///
    /// # Errors
    ///
    /// If the ticket cannot be serialized
    pub fn to_text(&self) -> Result<String, TicketError> {
        let bytes = postcard::to_stdvec(self).map_err(|e| TicketError(e.to_string()))?;
        let mut text = data_encoding::BASE32_NOPAD.encode(&bytes);
        text.make_ascii_lowercase();
        Ok(format!("{TICKET_PREFIX}{text}"))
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
        let ticket: Self = postcard::from_bytes(&bytes).map_err(|e| TicketError(e.to_string()))?;
        if ticket.version != TICKET_VERSION {
            return Err(TicketError(format!(
                "unsupported version {}",
                ticket.version
            )));
        }
        Ok(ticket)
    }
}
