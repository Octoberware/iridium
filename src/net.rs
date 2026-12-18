//! The peer-to-peer worker.
//!
//! iced runs this as a long-lived `Subscription`. It first hands the UI a
//! `Sender<Command>`, then streams `Event`s back. It owns the iroh endpoint,
//! the gossip protocol and one task per joined room. Nothing here stores
//! messages: they exist only in the memory of the peers that received them.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use futures::channel::mpsc;
use futures::{SinkExt, Stream, StreamExt};
use iced::stream;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use iroh_gossip::{
    ALPN as GOSSIP_ALPN, Event as GossipEvent, Gossip, GossipReceiver, GossipSender, TopicId,
};
use tokio::sync::watch;

use crate::protocol::{self, Payload, RoomKey, Ticket};

/// Every peer must agree on this: messages larger than a receiver's limit are dropped.
const MAX_MESSAGE_SIZE: usize = 16 * 1024;
/// Leaves room for the signature, encryption and framing overhead.
pub const MAX_TEXT_BYTES: usize = 12 * 1024;
/// At most this many @-mentions per message (32 bytes each on the wire).
pub const MAX_MENTIONS: usize = 32;
/// How many extra bootstrap peers from our own ticket to pass on in invites.
const MAX_FORWARDED_PEERS: usize = 4;
/// How long to stay subscribed after saying goodbye, so the Bye gets out.
const BYE_GRACE: Duration = Duration::from_millis(500);

pub type RoomId = TopicId;

/// A UI-to-worker instruction
#[derive(Debug, Clone)]
pub enum Command {
    /// Bind the endpoint
    Start { nickname: String },
    /// Instantiate a messaging room
    CreateRoom { name: String },
    /// Join an already existing room
    JoinRoom { ticket: String },
    Send {
        room: RoomId,
        text: String,
        mentions: Vec<EndpointId>,
        /// A `/me` action rather than a plain message
        action: bool,
    },
    /// Change the user's display name and re-announce it in every room
    SetNickname(String),
    /// Produce a fresh invite ticket for a room
    Invite { room: RoomId },
    /// Leave the current room
    Leave { room: RoomId },
}

/// A worker-to-UI instruction
#[derive(Debug, Clone)]
pub enum Event {
    /// The worker is running, so keep this sender to issue commands
    Ready(mpsc::Sender<Command>),
    Started {
        id: EndpointId,
    },
    /// A messaging room has been opened
    RoomOpened {
        room: RoomId,
        name: String,
    },
    /// An invite has been generated
    Invite {
        room: RoomId,
        ticket: String,
    },
    /// A message has arrived or been created
    Message {
        room: RoomId,
        from: EndpointId,
        text: String,
        /// Members the sender @-mentioned.
        mentions: Vec<EndpointId>,
        /// A `/me` action.
        action: bool,
        sent_at: SystemTime,
    },
    /// A member announced (or re-announced) their display name
    Member {
        room: RoomId,
        id: EndpointId,
        name: String,
    },
    /// A member left the current room
    MemberLeft {
        room: RoomId,
        id: EndpointId,
    },
    /// Request to get direct gossip neighbors
    NeighborUp {
        room: RoomId,
        id: EndpointId,
    },
    NeighborDown {
        room: RoomId,
        id: EndpointId,
    },
    /// Room was closed
    RoomClosed(RoomId),
    /// An error of some sort has occurred
    Error(String),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NetOptions {
    /// If `true`, do not use relays, do not perform DNS lookup, and bind to localhost
    pub local_only: bool,
}

/// Entry point used by `Subscription::run`
pub fn worker() -> impl Stream<Item = Event> {
    worker_with(NetOptions::default())
}

pub fn worker_with(opts: NetOptions) -> impl Stream<Item = Event> {
    stream::channel(256, async move |out: mpsc::Sender<Event>| {
        run(out, opts).await;
    })
}

async fn run(mut out: mpsc::Sender<Event>, opts: NetOptions) {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<Command>(64);
    emit(&mut out, Event::Ready(cmd_tx)).await;

    let mut node: Option<Node> = None;

    while let Some(cmd) = cmd_rx.next().await {
        match (node.as_mut(), cmd) {
            (None, Command::Start { nickname }) => {
                match Node::start(nickname, opts, out.clone()).await {
                    Ok(n) => {
                        emit(
                            &mut out,
                            Event::Started {
                                id: n.endpoint.id(),
                            },
                        )
                        .await;
                        node = Some(n);
                    }
                    Err(e) => emit(&mut out, Event::Error(format!("Could not start: {e:#}"))).await,
                }
            }
            (None, _) => emit(&mut out, Event::Error("Not started yet".into())).await,
            (Some(_), Command::Start { .. }) => {}
            (Some(n), cmd) => {
                if let Err(e) = n.handle(cmd).await {
                    emit(&mut out, Event::Error(format!("{e:#}"))).await;
                }
            }
        }
    }

    // The UI dropped its sender, meaning the app is closing
    if let Some(n) = node {
        n.shutdown().await;
    }
}

async fn emit(out: &mut mpsc::Sender<Event>, event: Event) {
    let _ = out.send(event).await;
}

struct Node {
    endpoint: Endpoint,
    router: Router,
    gossip: Gossip,
    /// Address book for peers we learn about from tickets.
    lookup: MemoryLookup,
    /// Shared with every room task, so a /nick change reaches them all.
    nickname: watch::Sender<String>,
    rooms: HashMap<RoomId, RoomState>,
    out: mpsc::Sender<Event>,
}

struct RoomState {
    name: String,
    key: RoomKey,
    sender: GossipSender,
    /// Peers from the ticket we joined with; passed on in our own invites.
    bootstrap: Vec<EndpointAddr>,
    task: tokio::task::JoinHandle<()>,
}

impl Node {
    async fn start(nickname: String, opts: NetOptions, out: mpsc::Sender<Event>) -> Result<Self> {
        // A fresh identity per launch. Persist this key to keep the same id
        // across restarts (see README).
        let secret = SecretKey::generate();
        let lookup = MemoryLookup::new();

        let builder = if opts.local_only {
            Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?
        } else {
            // n0's public relays + DNS address lookup. Relays only forward
            // end-to-end encrypted QUIC traffic; they never see chat content.
            Endpoint::builder(presets::N0)
        };
        let endpoint = builder
            .secret_key(secret)
            .address_lookup(lookup.clone())
            .bind()
            .await
            .context("binding endpoint")?;

        if !opts.local_only {
            // Wait (briefly) for a home relay so our first invite is dialable from behind other people's NATs
            if tokio::time::timeout(Duration::from_secs(10), endpoint.online())
                .await
                .is_err()
            {
                tracing::warn!("no relay connection yet; invites may only work on the LAN");
            }
        }

        let gossip = Gossip::builder()
            .max_message_size(MAX_MESSAGE_SIZE)
            .spawn(endpoint.clone());
        let router = Router::builder(endpoint.clone())
            .accept(GOSSIP_ALPN, gossip.clone())
            .spawn();

        tracing::info!(id = %endpoint.id(), "endpoint started");
        Ok(Self {
            endpoint,
            router,
            gossip,
            lookup,
            nickname: watch::Sender::new(nickname),
            rooms: HashMap::new(),
            out,
        })
    }

    async fn handle(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Start { .. } => {}
            Command::CreateRoom { name } => {
                let topic = TopicId::from_bytes(rand::random());
                self.open_room(name, topic, RoomKey::generate(), vec![])
                    .await?;
            }
            Command::JoinRoom { ticket } => {
                let ticket: Ticket = ticket.parse()?;
                self.open_room(ticket.name, ticket.topic, ticket.key, ticket.peers)
                    .await?;
            }
            Command::Send {
                room,
                text,
                mut mentions,
                action,
            } => {
                if text.len() > MAX_TEXT_BYTES {
                    bail!(
                        "Message too long ({} bytes, max {MAX_TEXT_BYTES})",
                        text.len()
                    );
                }
                let state = self.room(&room)?;
                let wire =
                    protocol::messages::encode(self.endpoint.secret_key(), &state.key, &room, {
                        mentions.truncate(MAX_MENTIONS);
                        if action {
                            Payload::Action { text, mentions }
                        } else {
                            Payload::Chat { text, mentions }
                        }
                    })?;
                state.sender.broadcast(wire).await.context("broadcast")?;
            }
            Command::SetNickname(name) => {
                self.nickname.send_replace(name.clone());
                for (room, state) in &self.rooms {
                    let hello = protocol::messages::encode(
                        self.endpoint.secret_key(),
                        &state.key,
                        room,
                        Payload::Hello { name: name.clone() },
                    )?;
                    state.sender.broadcast(hello).await.context("broadcast")?;
                }
            }
            Command::Invite { room } => {
                let me = self.endpoint.id();
                let state = self.room(&room)?;
                let mut peers = vec![self.endpoint.addr()];
                peers.extend(
                    state
                        .bootstrap
                        .iter()
                        .filter(|p| p.id != me)
                        .take(MAX_FORWARDED_PEERS)
                        .cloned(),
                );
                let ticket = Ticket::new(state.name.clone(), room, state.key.clone(), peers);
                let event = Event::Invite {
                    room,
                    ticket: ticket.to_text()?,
                };
                emit(&mut self.out, event).await;
            }
            Command::Leave { room } => {
                if let Some(state) = self.rooms.remove(&room) {
                    let bye = protocol::messages::encode(
                        self.endpoint.secret_key(),
                        &state.key,
                        &room,
                        Payload::Bye,
                    );
                    // Unsubscribing tears down the topic immediately, which can
                    // drop the goodbye before it is sent; linger briefly first.
                    // If the goodbye can't be encoded, leave without it.
                    tokio::spawn(async move {
                        if let Ok(bye) = bye {
                            let _ = state.sender.broadcast(bye).await;
                        }
                        tokio::time::sleep(BYE_GRACE).await;
                        state.task.abort(); // drops the receiver; with the sender, that unsubscribes
                    });
                }
                emit(&mut self.out, Event::RoomClosed(room)).await;
            }
        }
        Ok(())
    }

    fn room(&self, room: &RoomId) -> Result<&RoomState> {
        self.rooms.get(room).context("Not in that room")
    }

    async fn open_room(
        &mut self,
        name: String,
        topic: TopicId,
        key: RoomKey,
        peers: Vec<EndpointAddr>,
    ) -> Result<()> {
        if self.rooms.contains_key(&topic) {
            bail!("You are already in \"{name}\"");
        }

        let me = self.endpoint.id();
        let peers: Vec<EndpointAddr> = peers.into_iter().filter(|p| p.id != me).collect();
        for peer in &peers {
            self.lookup.add_endpoint_info(peer.clone());
        }
        let bootstrap_ids = peers.iter().map(|p| p.id).collect();

        // `subscribe` returns immediately; joining happens in the background
        // and shows up as NeighborUp events.
        let (sender, receiver) = self.gossip.subscribe(topic, bootstrap_ids).await?.split();

        let ctx = RoomCtx {
            topic,
            key: key.clone(),
            secret: self.endpoint.secret_key().clone(),
            nickname: self.nickname.subscribe(),
            sender: sender.clone(),
            out: self.out.clone(),
        };
        let task = tokio::spawn(room_loop(ctx, receiver));

        self.rooms.insert(
            topic,
            RoomState {
                name: name.clone(),
                key,
                sender,
                bootstrap: peers,
                task,
            },
        );
        emit(&mut self.out, Event::RoomOpened { room: topic, name }).await;
        Ok(())
    }

    async fn shutdown(mut self) {
        let mut leaving = Vec::new();
        for (room, state) in self.rooms.drain() {
            let bye = protocol::messages::encode(
                self.endpoint.secret_key(),
                &state.key,
                &room,
                Payload::Bye,
            );
            if let Ok(bye) = bye {
                let _ = state.sender.broadcast(bye).await;
            }
            leaving.push(state);
        }
        if !leaving.is_empty() {
            tokio::time::sleep(BYE_GRACE).await;
        }
        for state in leaving {
            state.task.abort();
        }
        // Closes the endpoint gracefully, telling peers we're gone.
        let _ = self.router.shutdown().await;
    }
}

struct RoomCtx {
    topic: TopicId,
    key: RoomKey,
    secret: SecretKey,
    nickname: watch::Receiver<String>,
    sender: GossipSender,
    out: mpsc::Sender<Event>,
}

impl RoomCtx {
    async fn announce(&self) {
        let hello = protocol::messages::encode(
            &self.secret,
            &self.key,
            &self.topic,
            Payload::Hello {
                name: self.nickname.borrow().clone(),
            },
        );
        let sent = match hello {
            Ok(hello) => self
                .sender
                .broadcast(hello)
                .await
                .map_err(anyhow::Error::from),
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            tracing::warn!("announce failed: {e}");
        }
    }
}

/// One per room: decode gossip traffic and forward it to the UI.
async fn room_loop(mut ctx: RoomCtx, mut receiver: GossipReceiver) {
    let room = ctx.topic;
    while let Some(event) = receiver.next().await {
        let ui_event = match event {
            Ok(GossipEvent::NeighborUp(id)) => {
                // Someone new is directly connected: tell the swarm who we are,
                // so latecomers learn our name.
                ctx.announce().await;
                Event::NeighborUp { room, id }
            }
            Ok(GossipEvent::NeighborDown(id)) => Event::NeighborDown { room, id },
            Ok(GossipEvent::Received(msg)) => {
                match protocol::messages::decode(&ctx.key, &room, &msg.content) {
                    Ok(incoming) => match incoming.payload {
                        Payload::Hello { name } => Event::Member {
                            room,
                            id: incoming.from,
                            name: sanitize_name(&name),
                        },
                        Payload::Chat { text, mentions } => message_event(
                            room,
                            incoming.from,
                            text,
                            mentions,
                            false,
                            incoming.sent_at,
                        ),
                        Payload::Action { text, mentions } => message_event(
                            room,
                            incoming.from,
                            text,
                            mentions,
                            true,
                            incoming.sent_at,
                        ),
                        Payload::Bye => Event::MemberLeft {
                            room,
                            id: incoming.from,
                        },
                    },
                    Err(e) => {
                        tracing::warn!(from = %msg.delivered_from.fmt_short(), "dropping message: {e}");
                        continue;
                    }
                }
            }
            Ok(GossipEvent::Lagged) => {
                tracing::warn!("gossip receiver lagged; some events were missed");
                continue;
            }
            Ok(other) => {
                tracing::debug!("unhandled gossip event: {other:?}");
                continue;
            }
            Err(e) => Event::Error(format!("Room connection failed: {e}")),
        };
        if ctx.out.send(ui_event).await.is_err() {
            break; // UI is gone
        }
    }
}

fn message_event(
    room: RoomId,
    from: EndpointId,
    text: String,
    mut mentions: Vec<EndpointId>,
    action: bool,
    sent_at: SystemTime,
) -> Event {
    mentions.truncate(MAX_MENTIONS); // don't trust peers to be reasonable
    Event::Message {
        room,
        from,
        text,
        mentions,
        action,
        sent_at,
    }
}

/// Names come from other people: keep them short and single-line.
fn sanitize_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "anonymous".into()
    } else {
        clean.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;

    /// Events from one peer's worker. A background task keeps the worker
    /// stream polled (as iced does), so commands are processed even while
    /// the test is waiting on a different peer.
    type Events = tokio::sync::mpsc::UnboundedReceiver<Event>;

    struct Peer {
        events: Events,
        tx: mpsc::Sender<Command>,
        id: EndpointId,
    }

    /// Pull events until one matches, failing after a timeout.
    async fn wait_for<T>(
        what: &str,
        events: &mut Events,
        mut pick: impl FnMut(&Event) -> Option<T>,
    ) -> T {
        let deadline = Duration::from_secs(20);
        tokio::time::timeout(deadline, async {
            loop {
                let ev = events.recv().await.expect("worker ended");
                if let Event::Error(e) = &ev {
                    panic!("worker error: {e}");
                }
                if let Some(t) = pick(&ev) {
                    return t;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
    }

    async fn peer(nick: &str) -> Peer {
        let (ev_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut stream: Pin<Box<dyn Stream<Item = Event> + Send>> =
                Box::pin(worker_with(NetOptions { local_only: true }));
            while let Some(ev) = stream.next().await {
                if ev_tx.send(ev).is_err() {
                    break;
                }
            }
        });
        let mut tx = wait_for("ready", &mut events, |e| match e {
            Event::Ready(tx) => Some(tx.clone()),
            _ => None,
        })
        .await;
        tx.send(Command::Start {
            nickname: nick.into(),
        })
        .await
        .unwrap();
        let id = wait_for("started", &mut events, |e| match e {
            Event::Started { id } => Some(*id),
            _ => None,
        })
        .await;
        Peer { events, tx, id }
    }

    async fn invite(p: &mut Peer, room: RoomId) -> String {
        p.tx.send(Command::Invite { room }).await.unwrap();
        wait_for("invite", &mut p.events, |e| match e {
            Event::Invite { ticket, .. } => Some(ticket.clone()),
            _ => None,
        })
        .await
    }

    async fn join(p: &mut Peer, ticket: String) -> RoomId {
        p.tx.send(Command::JoinRoom { ticket }).await.unwrap();
        wait_for("room opened", &mut p.events, |e| match e {
            Event::RoomOpened { room, .. } => Some(*room),
            _ => None,
        })
        .await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn three_peers_chat_through_forwarded_invites() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "warn".into()),
            )
            .with_test_writer()
            .try_init();

        let mut alice = peer("alice").await;
        let mut bob = peer("bob").await;
        let mut carol = peer("carol").await;

        // Alice creates a room and invites Bob.
        alice
            .tx
            .send(Command::CreateRoom {
                name: "Book club".into(),
            })
            .await
            .unwrap();
        let room = wait_for("alice room opened", &mut alice.events, |e| match e {
            Event::RoomOpened { room, name } if name == "Book club" => Some(*room),
            _ => None,
        })
        .await;
        let ticket = invite(&mut alice, room).await;
        assert_eq!(join(&mut bob, ticket).await, room);

        // Bob learns Alice's name once they are connected.
        let alice_id = alice.id;
        wait_for("bob sees alice's name", &mut bob.events, |e| match e {
            Event::Member { id, name, .. } if *id == alice_id && name == "alice" => Some(()),
            _ => None,
        })
        .await;

        // Carol joins with *Bob's* invite (Alice's address is forwarded in it).
        let ticket = invite(&mut bob, room).await;
        assert_eq!(join(&mut carol, ticket).await, room);
        wait_for("carol neighbor up", &mut carol.events, |e| {
            matches!(e, Event::NeighborUp { .. }).then_some(())
        })
        .await;

        // Carol's message reaches Alice.
        carol
            .tx
            .send(Command::Send {
                room,
                text: "hello from carol @alice".into(),
                mentions: vec![alice.id],
                action: false,
            })
            .await
            .unwrap();
        let carol_id = carol.id;
        let (from, mentions) = wait_for(
            "alice gets carol's message",
            &mut alice.events,
            |e| match e {
                Event::Message {
                    from,
                    text,
                    mentions,
                    ..
                } if text == "hello from carol @alice" => Some((*from, mentions.clone())),
                _ => None,
            },
        )
        .await;
        assert_eq!(from, carol_id);
        assert_eq!(mentions, vec![alice.id]);

        // /nick: Carol renames, and Alice hears the new name.
        carol
            .tx
            .send(Command::SetNickname("caroline".into()))
            .await
            .unwrap();
        wait_for(
            "alice hears carol's new name",
            &mut alice.events,
            |e| match e {
                Event::Member { id, name, .. } if *id == carol_id && name == "caroline" => Some(()),
                _ => None,
            },
        )
        .await;

        // /me: Bob's action arrives flagged as an action.
        bob.tx
            .send(Command::Send {
                room,
                text: "waves".into(),
                mentions: vec![],
                action: true,
            })
            .await
            .unwrap();
        wait_for("alice gets bob's action", &mut alice.events, |e| match e {
            Event::Message { text, action, .. } if text == "waves" => action.then_some(()),
            _ => None,
        })
        .await;

        // Leaving is announced to the others.
        bob.tx.send(Command::Leave { room }).await.unwrap();
        let bob_id = bob.id;
        wait_for("alice sees bob leave", &mut alice.events, |e| match e {
            Event::MemberLeft { id, .. } if *id == bob_id => Some(()),
            _ => None,
        })
        .await;
    }
}
