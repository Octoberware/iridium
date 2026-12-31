//! Who is online in a room.
//!
//! Gossip only reports the few peers we are directly connected to, so it can't
//! say who is in a bigger room. Members announce themselves with a signed
//! `Hello` instead, repeated as a heartbeat. This tracks those heartbeats and
//! decides when our own next one is due. It does no I/O and is told the time,
//! which keeps it easy to test.

use std::collections::HashMap;
use std::time::Duration;

use iridium_protocol::EndpointId;
use tokio::time::Instant;

/// What a `Hello` told us
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hello {
    /// They weren't listed as online before
    Joined,
    Renamed,
    /// An ordinary heartbeat
    Unchanged,
    /// Sent before a goodbye we already have, so it means nothing
    Stale,
}

struct Member {
    name: String,
    last_heard: Instant,
}

struct Goodbye {
    /// By the sender's own clock, so it is only compared with their messages
    sent_at_ms: u64,
    heard: Instant,
}

pub struct Presence {
    members: HashMap<EndpointId, Member>,
    goodbyes: HashMap<EndpointId, Goodbye>,
    timeout: Duration,
    next_announcement: Instant,
}

impl Presence {
    pub fn new(timeout: Duration, now: Instant) -> Self {
        Self {
            members: HashMap::new(),
            goodbyes: HashMap::new(),
            timeout,
            next_announcement: now,
        }
    }

    pub fn hello(&mut self, id: EndpointId, name: &str, sent_at_ms: u64, now: Instant) -> Hello {
        // Gossip doesn't promise order, so a heartbeat can arrive after the
        // goodbye that followed it.
        if let Some(goodbye) = self.goodbyes.get(&id) {
            if sent_at_ms <= goodbye.sent_at_ms {
                return Hello::Stale;
            }
            self.goodbyes.remove(&id);
        }
        let member = Member {
            name: name.to_owned(),
            last_heard: now,
        };
        match self.members.insert(id, member) {
            None => Hello::Joined,
            Some(old) if old.name != name => Hello::Renamed,
            Some(_) => Hello::Unchanged,
        }
    }

    /// Any live message shows that its author is still here
    pub fn heard_from(&mut self, id: &EndpointId, now: Instant) {
        if let Some(member) = self.members.get_mut(id) {
            member.last_heard = now;
        }
    }

    /// Returns `false` if they weren't listed as online anyway
    pub fn goodbye(&mut self, id: EndpointId, sent_at_ms: u64, now: Instant) -> bool {
        let goodbye = Goodbye {
            sent_at_ms,
            heard: now,
        };
        self.goodbyes.insert(id, goodbye);
        self.members.remove(&id).is_some()
    }

    /// Someone was removed by the founder. Returns `false` if they weren't
    /// listed as online.
    pub fn remove(&mut self, id: &EndpointId) -> bool {
        self.members.remove(id).is_some()
    }

    /// Remove and return the members who have been silent for too long. Those
    /// we are connected to are online whether or not they say so.
    pub fn expire(
        &mut self,
        now: Instant,
        is_connected: impl Fn(&EndpointId) -> bool,
    ) -> Vec<EndpointId> {
        let timeout = self.timeout;
        let expired = |since: Instant| now.saturating_duration_since(since) >= timeout;

        self.goodbyes.retain(|_, goodbye| !expired(goodbye.heard));

        let mut gone = Vec::new();
        self.members.retain(|id, member| {
            if is_connected(id) {
                member.last_heard = now;
            }
            let keep = !expired(member.last_heard);
            if !keep {
                gone.push(*id);
            }
            keep
        });
        gone
    }

    pub const fn next_announcement(&self) -> Instant {
        self.next_announcement
    }

    /// Announce ourselves this long from now, replacing what was planned
    pub fn announce_in(&mut self, delay: Duration, now: Instant) {
        self.next_announcement = now.checked_add(delay).unwrap_or(now);
    }

    /// Announce ourselves at most this long from now. Many requests close
    /// together still lead to one announcement.
    pub fn announce_within(&mut self, delay: Duration, now: Instant) {
        let at = now.checked_add(delay).unwrap_or(now);
        self.next_announcement = self.next_announcement.min(at);
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(100);

    fn id() -> EndpointId {
        SecretKey::generate().public()
    }

    fn after(start: Instant, secs: u64) -> Instant {
        start.checked_add(Duration::from_secs(secs)).unwrap()
    }

    #[test]
    fn reports_joins_and_renames_once() {
        let now = Instant::now();
        let (mut presence, ada) = (Presence::new(TIMEOUT, now), id());
        assert_eq!(presence.hello(ada, "ada", 1, now), Hello::Joined);
        assert_eq!(presence.hello(ada, "ada", 2, now), Hello::Unchanged);
        assert_eq!(presence.hello(ada, "lovelace", 3, now), Hello::Renamed);
        assert_eq!(presence.hello(ada, "lovelace", 4, now), Hello::Unchanged);
    }

    #[test]
    fn silent_members_expire_once() {
        let start = Instant::now();
        let (mut presence, ada, bob) = (Presence::new(TIMEOUT, start), id(), id());
        presence.hello(ada, "ada", 1, start);
        presence.hello(bob, "bob", 1, start);
        presence.heard_from(&bob, after(start, 60));

        assert_eq!(presence.expire(after(start, 99), |_| false), []);
        assert_eq!(presence.expire(after(start, 100), |_| false), [ada]);
        assert_eq!(presence.expire(after(start, 101), |_| false), []);
        // Coming back counts as joining again
        assert_eq!(
            presence.hello(ada, "ada", 2, after(start, 102)),
            Hello::Joined
        );
    }

    #[test]
    fn connected_members_get_a_full_timeout_after_disconnecting() {
        let start = Instant::now();
        let (mut presence, ada) = (Presence::new(TIMEOUT, start), id());
        presence.hello(ada, "ada", 1, start);
        assert_eq!(presence.expire(after(start, 500), |_| true), []);
        assert_eq!(presence.expire(after(start, 599), |_| false), []);
        assert_eq!(presence.expire(after(start, 600), |_| false), [ada]);
    }

    #[test]
    fn late_hello_does_not_undo_a_goodbye() {
        let now = Instant::now();
        let (mut presence, ada) = (Presence::new(TIMEOUT, now), id());
        presence.hello(ada, "ada", 10, now);
        assert!(presence.goodbye(ada, 20, now));
        assert!(!presence.goodbye(ada, 20, now));
        assert_eq!(presence.hello(ada, "ada", 15, now), Hello::Stale);
        assert_eq!(presence.hello(ada, "ada", 30, now), Hello::Joined);
    }

    #[test]
    fn announcements_are_brought_forward_but_never_pushed_back() {
        let now = Instant::now();
        let mut presence = Presence::new(TIMEOUT, now);
        presence.announce_in(Duration::from_secs(30), now);
        presence.announce_within(Duration::from_secs(2), now);
        presence.announce_within(Duration::from_secs(9), now);
        assert_eq!(presence.next_announcement(), after(now, 2));
    }
}
