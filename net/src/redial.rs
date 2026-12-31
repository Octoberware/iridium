//! Getting back into a room we are cut off from.
//!
//! iroh-gossip 0.101 dials a peer once. If that fails, it keeps queueing
//! messages for them without ever dialing again, and `join_peers` only adds to
//! that queue. Handing it a connection we made ourselves gets it going again,
//! and also delivers what was queued. Once iroh-docs allows iroh-gossip 0.102
//! or later, which rejoins by itself, it's worth checking if this can go.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future;
use iridium_protocol::{EndpointId, RoomId};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh_gossip::api::GossipSender;
use iroh_gossip::{ALPN as GOSSIP_ALPN, Gossip};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::{MAX_REJOIN_PEERS, SharedStore, Timing, jitter, with_store};

/// How long to wait for one peer to answer
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);

/// The direct gossip connections of every room
#[derive(Clone, Default)]
pub struct Links(Arc<Mutex<HashSet<(RoomId, EndpointId)>>>);

impl Links {
    pub fn up(&self, room: RoomId, id: EndpointId) {
        self.with(|links| links.insert((room, id)));
    }

    pub fn down(&self, room: RoomId, id: EndpointId) {
        self.with(|links| links.remove(&(room, id)));
    }

    pub fn close_room(&self, room: RoomId) {
        self.with(|links| links.retain(|(r, _)| *r != room));
    }

    /// Who we are directly connected to in this room
    pub fn in_room(&self, room: RoomId) -> HashSet<EndpointId> {
        self.with(|links| {
            links
                .iter()
                .filter(|(r, _)| *r == room)
                .map(|(_, id)| *id)
                .collect()
        })
    }

    /// Whether we are connected to them through any room
    fn contains(&self, id: EndpointId) -> bool {
        self.with(|links| links.iter().any(|(_, linked)| *linked == id))
    }

    fn with<T>(&self, f: impl FnOnce(&mut HashSet<(RoomId, EndpointId)>) -> T) -> T {
        // A set of ids can't be left half-changed, so a poisoned lock is fine.
        f(&mut self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// Dials a room's known members for as long as we are alone in it
pub struct Redialer {
    pub room: RoomId,
    pub me: EndpointId,
    pub endpoint: Endpoint,
    pub gossip: Gossip,
    pub sender: GossipSender,
    pub store: SharedStore,
    pub links: Links,
    /// Members from the invite we joined with
    pub invited_by: Vec<EndpointId>,
    /// Whether we have any direct connection in this room
    pub connected: watch::Receiver<bool>,
    pub timing: Timing,
    /// Connections made here before, reused while they are open
    pub dialed: HashMap<EndpointId, Connection>,
}

impl Redialer {
    pub async fn run(mut self) {
        let mut connected = self.connected.clone();
        let mut wait = self.timing.redial_first;
        loop {
            if *connected.borrow_and_update() {
                wait = self.timing.redial_first;
                if connected.changed().await.is_err() {
                    return;
                }
                continue;
            }
            // Gossip often recovers by itself, so give it a moment first.
            match timeout(jitter(wait), connected.wait_for(|up| *up)).await {
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => return,
                Err(_) => {}
            }
            tokio::select! {
                () = self.attempt() => {}
                _ = connected.wait_for(|up| *up) => {}
            }
            wait = wait.saturating_mul(2).min(self.timing.redial_max);
        }
    }

    async fn attempt(&mut self) {
        let recent = with_store(&self.store, |s| {
            s.recent_peers(&self.room, MAX_REJOIN_PEERS)
        })
        .unwrap_or_default();
        let mut contacts: BTreeSet<EndpointId> = recent.into_iter().collect();
        contacts.extend(&self.invited_by);
        contacts.remove(&self.me);
        if contacts.is_empty() {
            return;
        }
        tracing::debug!(count = contacts.len(), "alone in the room; redialing");

        self.dialed.retain(|_, conn| conn.close_reason().is_none());
        let this = &*self;
        let dials = contacts.into_iter().map(|id| this.reach(id));
        let made = future::join_all(dials).await;
        self.dialed.extend(made.into_iter().flatten());
    }

    /// Ask one peer to let us back in, connecting to them first if needed.
    /// Returns the connection if a new one was made.
    async fn reach(&self, id: EndpointId) -> Option<(EndpointId, Connection)> {
        let made = if self.links.contains(id) || self.dialed.contains_key(&id) {
            None
        } else {
            Some((id, self.dial(id).await?))
        };
        if let Err(e) = self.sender.join_peers(vec![id]).await {
            tracing::warn!("could not rejoin through a peer: {e:#}");
        }
        made
    }

    /// Connect to one peer and give the connection to gossip
    async fn dial(&self, id: EndpointId) -> Option<Connection> {
        let dial = self.endpoint.connect(id, GOSSIP_ALPN);
        let conn = timeout(DIAL_TIMEOUT, dial)
            .await
            .inspect_err(|_| tracing::debug!(peer = %id.fmt_short(), "redial timed out"))
            .ok()?
            .inspect_err(|e| tracing::debug!(peer = %id.fmt_short(), "redial failed: {e:#}"))
            .ok()?;
        self.gossip
            .handle_connection(conn.clone())
            .await
            .inspect_err(|e| tracing::warn!("gossip did not take the connection: {e:#}"))
            .ok()?;
        Some(conn)
    }
}
