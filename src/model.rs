//! UI-side state for rooms and messages.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local};
use iroh::EndpointId;

use crate::net::RoomId;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Idle,
    Starting,
    Online {
        id: EndpointId,
    },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    Me,
    Peer(EndpointId),
    /// Joins, leaves, hints.
    System,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub author: Author,
    pub text: String,
    pub at: DateTime<Local>,
}

#[derive(Debug)]
pub struct Room {
    pub id: RoomId,
    pub name: String,
    pub lines: Vec<Line>,
    /// Display names announced by members (id -> name).
    pub members: HashMap<EndpointId, String>,
    /// Peers we are directly connected to in this room's gossip swarm.
    pub neighbors: HashSet<EndpointId>,
    pub unread: usize,
    /// Most recent invite ticket we generated, shown for manual copying.
    pub invite: Option<String>,
}

impl Room {
    pub fn new(id: RoomId, name: String) -> Self {
        Self {
            id,
            name,
            lines: Vec::new(),
            members: HashMap::new(),
            neighbors: HashSet::new(),
            unread: 0,
            invite: None,
        }
    }

    pub fn push(&mut self, author: Author, text: impl Into<String>, at: DateTime<Local>) {
        self.lines.push(Line {
            author,
            text: text.into(),
            at,
        });
    }

    pub fn system(&mut self, text: impl Into<String>) {
        self.push(Author::System, text, Local::now());
    }

    /// Name to show for a peer: their announced name, else a short key.
    pub fn name_of(&self, id: &EndpointId) -> String {
        self.members
            .get(id)
            .cloned()
            .unwrap_or_else(|| short_id(id))
    }
}

pub fn short_id(id: &EndpointId) -> String {
    id.fmt_short().to_string()
}
