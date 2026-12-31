//! UI-side state for rooms and messages

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local};
use iced::widget;
use iridium_protocol::{EndpointId, MessageId, RoomId};

/// Connection status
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

/// Message author
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    Me,
    Peer(EndpointId),
    /// Joins and leaves
    Event,
    /// Hints and notices from the app itself
    System,
}

/// Text line within the current room UI
#[derive(Debug, Clone)]
pub struct Line {
    pub id: MessageId,
    pub author: Author,
    pub text: String,
    pub at: DateTime<Local>,
    /// Members this line @-mentions
    pub mentions: Vec<EndpointId>,
    /// Mentions us: drawn highlighted
    pub highlight: bool,
    /// A `/me` action: drawn as "* name text"
    pub action: bool,
}

/// A message "hub" where users connect and share messages with each other
#[derive(Debug)]
pub struct Room {
    pub id: RoomId,
    pub name: String,
    /// The other person, if this is a private conversation
    pub direct: Option<EndpointId>,
    /// The subject line; empty if there is none
    pub topic: String,
    /// Who may kick and ban, once we know
    pub founder: Option<EndpointId>,
    pub banned: HashSet<EndpointId>,
    pub lines: Vec<Line>,
    /// Display names announced by members (id -> name)
    pub members: HashMap<EndpointId, String>,
    pub known_names: HashMap<EndpointId, String>,
    /// Peers we are directly connected to in this room's gossip swarm
    pub neighbors: HashSet<EndpointId>,
    pub unread: usize,
    /// Unread messages that mention the current user
    pub highlights: usize,
    /// Unsent text in this room's composer
    pub draft: String,
    /// Members picked from the autocomplete list since the last send. They
    /// take priority over same-named members when resolving the draft
    pub picked: Vec<(EndpointId, String)>,
    /// Spoilers that were clicked open: (line index, spoiler number)
    pub revealed: HashSet<(MessageId, usize)>,
    /// So the composer can be focused after completing a mention
    pub composer: widget::Id,
    /// Most recent invite ticket the user generated, shown for manual copying
    pub invite: Option<String>,
}

impl Room {
    pub fn new(id: RoomId, name: String, direct: Option<EndpointId>) -> Self {
        // Until they say hello themselves
        let known_names = direct
            .map(|peer| (peer, name.clone()))
            .into_iter()
            .collect();
        Self {
            id,
            name,
            direct,
            topic: String::new(),
            founder: None,
            banned: HashSet::new(),
            lines: Vec::new(),
            members: HashMap::new(),
            known_names,
            neighbors: HashSet::new(),
            unread: 0,
            highlights: 0,
            draft: String::new(),
            picked: Vec::new(),
            revealed: HashSet::new(),
            composer: widget::Id::unique(),
            invite: None,
        }
    }

    pub fn push(&mut self, author: Author, text: impl Into<String>, at: DateTime<Local>) {
        self.push_line(Line {
            id: MessageId::random(),
            author,
            text: text.into(),
            at,
            mentions: Vec::new(),
            highlight: false,
            action: false,
        });
    }

    pub fn push_line(&mut self, line: Line) {
        let at = self.lines.partition_point(|l| l.at <= line.at);
        self.lines.insert(at, line);
    }

    pub fn system(&mut self, text: impl Into<String>) {
        self.push(Author::System, text, Local::now());
    }

    pub fn event(&mut self, text: impl Into<String>) {
        self.push(Author::Event, text, Local::now());
    }

    /// Name to show for a peer: their announced name, else a short key
    pub fn name_of(&self, id: &EndpointId) -> String {
        self.members
            .get(id)
            .or_else(|| self.known_names.get(id))
            .cloned()
            .unwrap_or_else(|| short_id(id))
    }

    /// What to call the room: its name, or the other person's current name
    pub fn title(&self) -> String {
        self.direct
            .map_or_else(|| self.name.clone(), |peer| self.name_of(&peer))
    }

    /// Everyone we know a name for, online or not
    pub fn everyone(&self) -> impl Iterator<Item = (EndpointId, String)> {
        self.known_names
            .keys()
            .chain(
                self.members
                    .keys()
                    .filter(|id| !self.known_names.contains_key(*id)),
            )
            .map(|id| (*id, self.name_of(id)))
    }

    /// Members sorted by display name for the member list
    pub fn sorted_members(&self) -> Vec<(EndpointId, &str)> {
        let mut members: Vec<_> = self
            .members
            .iter()
            .map(|(id, name)| (*id, name.as_str()))
            .collect();
        members.sort_by_key(|(_, name)| name.to_lowercase());
        members
    }
}

pub fn short_id(id: &EndpointId) -> String {
    id.fmt_short().to_string()
}
