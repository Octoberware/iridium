//! The peer-to-peer worker.
//!
//! The app runs this as one long-lived stream. It first hands the UI a
//! `Sender<Command>`, then streams `Event`s back. It owns the iroh endpoint,
//! the gossip and history sync protocols and one task per joined room, and
//! saves what it receives through `iridium-store`.
//!
//! Nothing here depends on a UI toolkit: `Command` and `Event` are the whole
//! interface to the app.

mod direct;
mod presence;
mod redial;

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::channel::mpsc;
use futures::future::OptionFuture;
use futures::{SinkExt, Stream, StreamExt, future, stream};
use iridium_protocol::messages::Incoming;
use iridium_protocol::{
    self as protocol, EndpointId, Envelope, FounderProof, MessageId, Payload, RoomId, RoomKey,
    Ticket,
};
use iridium_store::{SavedRoom, Store, identity};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr};
use iroh_blobs::{BlobsProtocol, Hash, api::Store as BlobStore};
use iroh_docs::api::Doc;
use iroh_docs::engine::LiveEvent;
use iroh_docs::protocol::Docs;
use iroh_docs::store::Query;
use iroh_docs::{AuthorId, Capability, ContentStatus, Entry, NamespaceSecret};
use iroh_gossip::api::{ApiError, Event as GossipEvent, GossipReceiver, GossipSender};
use iroh_gossip::{ALPN as GOSSIP_ALPN, Gossip, TopicId};
use tokio::sync::{mpsc as tokio_mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior};

use crate::direct::{Door, Knocker};
use crate::presence::{Hello, Presence};
use crate::redial::{Links, Redialer};

/// Part of this crate's interface, since `Event` carries them
pub use iridium_store::{ChatMessage, Subject};

/// Every peer must agree on this: messages larger than a receiver's limit are dropped
const MAX_MESSAGE_SIZE: usize = 16 * 1024;
/// Leaves room for the signature, encryption and framing overhead
pub const MAX_TEXT_BYTES: usize = 12 * 1024;
/// At most this many @-mentions per message (32 bytes each on the wire)
pub const MAX_MENTIONS: usize = 32;
/// Characters in a subject line, about what IRC networks allow
pub const MAX_SUBJECT_CHARS: usize = 300;
/// Characters in the reason for a kick or ban
const MAX_REASON_CHARS: usize = 200;
/// How far members' clocks may be apart. Kicks older than this are ignored, so
/// nobody can replay one later, and so are subjects from further in the future,
/// which nobody could replace.
const CLOCK_TOLERANCE: Duration = Duration::from_mins(5);
/// How many other members to list in an invite, besides ourselves
const MAX_FORWARDED_PEERS: usize = 4;
/// How many recently seen members to dial when rejoining a saved room
const MAX_REJOIN_PEERS: usize = 8;
/// How many saved messages to show when a room opens
pub const HISTORY_LIMIT: usize = 500;
/// How long to stay subscribed after saying goodbye, so the Bye gets out
const BYE_GRACE: Duration = Duration::from_millis(500);

/// History document keys
const MESSAGE_PREFIX: &str = "msg/";
const NAME_PREFIX: &str = "name/";
/// Facts about the room itself
const ROOM_PREFIX: &str = "room/";
const SUBJECT_KEY: &str = "room/subject";
const FOUNDER_KEY: &str = "room/founder";

/// A UI-to-worker instruction
#[derive(Debug, Clone)]
pub enum Command {
    /// Bind the endpoint
    Start {
        nickname: String,
    },
    /// Instantiate a messaging room
    CreateRoom {
        name: String,
    },
    /// Join an already existing room
    JoinRoom {
        ticket: String,
    },
    Send {
        room: RoomId,
        id: MessageId,
        text: String,
        mentions: Vec<EndpointId>,
        /// A `/me` action rather than a plain message
        action: bool,
    },
    /// Change the user's display name and re-announce it in every room
    SetNickname(String),
    /// Produce a fresh invite ticket for a room
    Invite {
        room: RoomId,
    },
    /// Delete a room's saved messages on current device
    Clear {
        room: RoomId,
    },
    /// Leave the current room
    Leave {
        room: RoomId,
    },
    /// Open a private conversation, and say something if there is a `text`
    Direct {
        peer: EndpointId,
        name: String,
        text: Option<String>,
    },
    /// Change the subject line. Empty clears it
    SetSubject {
        room: RoomId,
        text: String,
    },
    /// Remove a member, who can come back with an invite. Like the two below,
    /// only for the room's founder
    Kick {
        room: RoomId,
        id: EndpointId,
        reason: String,
    },
    /// Remove a member and ignore them from now on
    Ban {
        room: RoomId,
        id: EndpointId,
        reason: String,
    },
    Unban {
        room: RoomId,
        id: EndpointId,
    },
}

/// A worker-to-UI instruction
#[derive(Debug, Clone)]
pub enum Event {
    /// The worker is running, so keep this sender to issue commands
    Ready {
        commands: mpsc::Sender<Command>,
        nickname: Option<String>,
    },
    Started {
        id: EndpointId,
    },
    /// A messaging room has been opened
    RoomOpened {
        room: RoomId,
        name: String,
        /// The other person, if this is a private conversation
        direct: Option<EndpointId>,
        /// The user asked for it just now, rather than it being restored on
        /// start or opened because someone wrote to them
        requested: bool,
    },
    History {
        room: RoomId,
        messages: Vec<ChatMessage>,
        names: Vec<(EndpointId, String)>,
    },
    /// An invite has been generated
    Invite {
        room: RoomId,
        ticket: String,
    },
    /// A message has arrived or been created
    Message {
        room: RoomId,
        message: ChatMessage,
    },
    /// A member came online, or changed their display name
    Member {
        room: RoomId,
        id: EndpointId,
        name: String,
    },
    Name {
        room: RoomId,
        id: EndpointId,
        name: String,
    },
    /// A member left the current room
    MemberLeft {
        room: RoomId,
        id: EndpointId,
    },
    /// A member went silent without saying goodbye, such as after a crash
    MemberTimedOut {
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
    Subject {
        room: RoomId,
        subject: Subject,
        /// It was changed just now, rather than while we were away
        recent: bool,
    },
    /// We learned who founded the room
    Founder {
        room: RoomId,
        id: EndpointId,
    },
    Kicked {
        room: RoomId,
        id: EndpointId,
        by: EndpointId,
        reason: String,
    },
    Banned {
        room: RoomId,
        id: EndpointId,
        by: EndpointId,
        reason: String,
        recent: bool,
    },
    Unbanned {
        room: RoomId,
        id: EndpointId,
        by: EndpointId,
        recent: bool,
    },
    /// We were kicked or banned. `RoomClosed` follows
    Removed {
        room: RoomId,
        by: EndpointId,
        reason: String,
        banned: bool,
    },
    /// Room was closed
    RoomClosed(RoomId),
    /// An error of some sort has occurred
    Error(String),
}

/// How often things happen in a room. Tests shorten these.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How often to tell the room we are still here
    pub heartbeat: Duration,
    /// How long a member can be silent before they count as gone. Leaves room
    /// for a few lost heartbeats.
    pub member_timeout: Duration,
    /// How soon to introduce ourselves to someone new. Everyone picks a random
    /// moment in this window, so a big room doesn't answer all at once.
    pub introduce_within: Duration,
    /// How long to be alone in a room before dialing its members again
    pub redial_first: Duration,
    /// The wait doubles after each failed try, up to this
    pub redial_max: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(30),
            member_timeout: Duration::from_secs(100),
            introduce_within: Duration::from_millis(1500),
            redial_first: Duration::from_secs(5),
            redial_max: Duration::from_secs(60),
        }
    }
}

/// Between 80% and 120% of `duration`, so that members don't act in step
fn jitter(duration: Duration) -> Duration {
    duration.mul_f64(rand::random::<f64>().mul_add(0.4, 0.8))
}

#[derive(Debug, Clone)]
pub struct NetOptions {
    /// If `true`, do not use relays, do not perform DNS lookup, and bind to localhost
    pub local_only: bool,
    pub data_dir: Option<PathBuf>,
    pub keychain: bool,
    pub timing: Timing,
}

impl Default for NetOptions {
    fn default() -> Self {
        Self {
            local_only: false,
            data_dir: None,
            keychain: true,
            timing: Timing::default(),
        }
    }
}

#[must_use]
pub fn default_data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "Octoberware", "iridium")
        .map(|dirs| dirs.data_dir().to_path_buf())
}

/// The worker with its default options, as the app runs it
pub fn worker() -> impl Stream<Item = Event> {
    worker_with(NetOptions::default())
}

pub fn worker_with(opts: NetOptions) -> impl Stream<Item = Event> {
    // The stream drives the worker itself, so dropping it stops the worker
    let (out, events) = mpsc::channel(256);
    let worker = stream::once(run(out, opts)).filter_map(|()| future::ready(None));
    stream::select(events, worker)
}

/// Something that happened outside the command loop and needs the node
#[derive(Debug)]
enum Notice {
    /// We were kicked or banned from a room
    Removed(RoomId),
    /// Someone wrote to us privately
    Knock(EndpointId),
}

type SharedStore = Arc<Mutex<Option<Store>>>;

fn with_store<T>(store: &SharedStore, f: impl FnOnce(&Store) -> Result<T>) -> Option<T> {
    let Ok(store) = store.lock() else {
        tracing::warn!("database lock poisoned");
        return None;
    };
    match f(store.as_ref()?) {
        Ok(value) => Some(value),
        Err(e) => {
            tracing::warn!("database: {e:#}");
            None
        }
    }
}

fn open_store(data_dir: Option<&Path>) -> (Option<Store>, Option<String>) {
    let opened = data_dir.map_or_else(
        || Err(anyhow::anyhow!("no data folder found for this user")),
        |dir| {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            Store::open(&dir.join("iridium.sqlite3"))
        },
    );
    match opened {
        Ok(store) => (Some(store), None),
        Err(e) => {
            let warning = format!("Could not open saved data, so nothing will be kept: {e:#}");
            let memory = Store::memory()
                .inspect_err(|e| tracing::error!("in-memory database: {e:#}"))
                .ok();
            (memory, Some(warning))
        }
    }
}

async fn run(mut out: mpsc::Sender<Event>, opts: NetOptions) {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<Command>(64);

    let data_dir = opts.data_dir.clone().or_else(default_data_dir);
    let (store, store_warning) = open_store(data_dir.as_deref());
    let store: SharedStore = Arc::new(Mutex::new(store));
    let nickname = with_store(&store, Store::nickname).flatten();
    emit(
        &mut out,
        Event::Ready {
            commands: cmd_tx,
            nickname,
        },
    )
    .await;
    let data_dir = if store_warning.is_some() {
        None
    } else {
        data_dir
    };
    if let Some(warning) = store_warning {
        emit(&mut out, Event::Error(warning)).await;
    }

    let mut node: Option<Node> = None;
    let (notice_tx, mut notices) = tokio_mpsc::channel(64);

    loop {
        let cmd = tokio::select! {
            cmd = cmd_rx.next() => match cmd {
                Some(cmd) => cmd,
                None => break,
            },
            Some(notice) = notices.recv() => {
                if let Some(n) = node.as_mut() {
                    n.on_notice(notice).await;
                }
                continue;
            }
        };
        match (node.as_mut(), cmd) {
            (None, Command::Start { nickname }) => {
                let started = Node::start(
                    nickname,
                    &opts,
                    data_dir.as_deref(),
                    store.clone(),
                    out.clone(),
                    notice_tx.clone(),
                )
                .await;
                match started {
                    Ok(mut n) => {
                        emit(
                            &mut out,
                            Event::Started {
                                id: n.endpoint.id(),
                            },
                        )
                        .await;
                        n.restore_rooms().await;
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
    blobs: BlobStore,
    docs: Docs,
    author: AuthorId,
    /// Address book for peers we learn about from tickets.
    lookup: MemoryLookup,
    /// Shared with every room task, so a /nick change reaches them all.
    nickname: watch::Sender<String>,
    rooms: HashMap<RoomId, RoomState>,
    /// Rooms whose history is still being deleted after leaving them
    leaving: HashMap<RoomId, tokio::task::JoinHandle<()>>,
    links: Links,
    timing: Timing,
    store: SharedStore,
    out: mpsc::Sender<Event>,
    notices: tokio_mpsc::Sender<Notice>,
}

struct RoomState {
    name: String,
    key: RoomKey,
    sender: GossipSender,
    doc: Doc,
    /// Peers from the ticket we joined with; passed on in our own invites.
    bootstrap: Vec<EndpointAddr>,
    /// The other person, if this is a private conversation
    direct: Option<EndpointId>,
    /// Hands the room's task what we did ourselves, since gossip doesn't
    own: tokio_mpsc::Sender<Incoming>,
    /// Only used in private conversations; see `Knocker`
    undelivered: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl RoomState {
    /// Stop the room's task and wait until it has really stopped
    async fn stop(&mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Node {
    async fn start(
        nickname: String,
        opts: &NetOptions,
        data_dir: Option<&Path>,
        store: SharedStore,
        out: mpsc::Sender<Event>,
        notices: tokio_mpsc::Sender<Notice>,
    ) -> Result<Self> {
        with_store(&store, |s| s.set_nickname(&nickname));

        // The same identity every launch so other members recognize current user
        let secret = match data_dir {
            Some(dir) => {
                let (dir, keychain) = (dir.to_path_buf(), opts.keychain);
                let (secret, location) =
                    tokio::task::spawn_blocking(move || identity::load_or_create(&dir, keychain))
                        .await
                        .context("loading identity")??;
                tracing::info!(?location, "identity loaded");
                secret
            }
            None => SecretKey::generate(),
        };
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

        let (blobs, docs) = if let Some(dir) = data_dir {
            let blobs: BlobStore = iroh_blobs::store::fs::FsStore::load(dir.join("blobs"))
                .await
                .context("opening history content store")?
                .into();
            let docs_dir = dir.join("docs");
            std::fs::create_dir_all(&docs_dir)
                .with_context(|| format!("creating {}", docs_dir.display()))?;
            let docs = Docs::persistent(docs_dir)
                .spawn(endpoint.clone(), blobs.clone(), gossip.clone())
                .await
                .context("opening history store")?;
            (blobs, docs)
        } else {
            let blobs: BlobStore = iroh_blobs::store::mem::MemStore::new().into();
            let docs = Docs::memory()
                .spawn(endpoint.clone(), blobs.clone(), gossip.clone())
                .await?;
            (blobs, docs)
        };
        let author = docs.author_default().await?;

        let router = Router::builder(endpoint.clone())
            .accept(GOSSIP_ALPN, gossip.clone())
            .accept(iroh_blobs::ALPN, BlobsProtocol::new(&blobs, None))
            .accept(iroh_docs::ALPN, docs.clone())
            .accept(direct::ALPN, Door(notices.clone()))
            .spawn();

        tracing::info!(id = %endpoint.id(), "endpoint started");
        Ok(Self {
            endpoint,
            router,
            gossip,
            blobs,
            docs,
            author,
            lookup,
            nickname: watch::Sender::new(nickname),
            rooms: HashMap::new(),
            leaving: HashMap::new(),
            links: Links::default(),
            timing: opts.timing,
            store,
            out,
            notices,
        })
    }

    async fn restore_rooms(&mut self) {
        let saved = with_store(&self.store, Store::rooms).unwrap_or_default();
        for room in saved {
            let name = room.name.clone();
            if let Err(e) = self.open_room(room, false).await {
                let error = format!("Could not rejoin \"{name}\": {e:#}");
                emit(&mut self.out, Event::Error(error)).await;
            }
        }
    }

    async fn handle(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Start { .. } => {}
            Command::CreateRoom { name } => {
                let proof = FounderProof::generate();
                let topic = proof.room_id(&self.endpoint.id());
                let room = SavedRoom {
                    topic,
                    name,
                    key: RoomKey::generate(),
                    peers: vec![],
                    direct: None,
                };
                self.open_room(room, true).await?;
                self.post(topic, Payload::Founded { proof }, Some(FOUNDER_KEY), 0)
                    .await?;
            }
            Command::JoinRoom { ticket } => {
                let ticket: Ticket = ticket.parse()?;
                let room = SavedRoom {
                    topic: ticket.topic,
                    name: ticket.name,
                    key: ticket.key,
                    peers: ticket.peers,
                    direct: None,
                };
                self.open_room(room, true).await?;
            }
            Command::Send {
                room,
                id,
                text,
                mentions,
                action,
            } => {
                self.send(room, id, text, mentions, action).await?;
            }
            Command::SetNickname(name) => self.set_nickname(name).await?,
            Command::Invite { room } => {
                let peers = self.invite_peers(room).await?;
                let state = self.room(&room)?;
                if state.direct.is_some() {
                    bail!("Nobody else can join a private conversation");
                }
                let ticket = Ticket::new(state.name.clone(), room, state.key.clone(), peers);
                let event = Event::Invite {
                    room,
                    ticket: ticket.to_text()?,
                };
                emit(&mut self.out, event).await;
            }
            Command::Clear { room } => {
                with_store(&self.store, |s| s.clear_messages(&room, SystemTime::now()));
            }
            Command::Leave { room } => self.leave(room).await,
            Command::Direct { peer, name, text } => {
                let room = self.open_direct(peer, name, true).await?;
                if let Some(text) = text {
                    let id = MessageId::random();
                    let message = self.send(room, id, text, vec![], false).await?;
                    emit(&mut self.out, Event::Message { room, message }).await;
                }
            }
            Command::SetSubject { room, text } => self.set_subject(room, &text).await?,
            Command::Kick { room, id, reason } => self.kick(room, id, &reason).await?,
            Command::Ban { room, id, reason } => self.ban(room, id, &reason).await?,
            Command::Unban { room, id } => self.unban(room, id).await?,
        }
        Ok(())
    }

    async fn set_nickname(&self, name: String) -> Result<()> {
        with_store(&self.store, |s| s.set_nickname(&name));
        self.nickname.send_replace(name.clone());
        let me = self.endpoint.id();
        for (room, state) in &self.rooms {
            let hello = protocol::messages::encode(
                self.endpoint.secret_key(),
                &state.key,
                room,
                &Envelope::fresh(Payload::Hello { name: name.clone() }),
            )?;
            state
                .sender
                .broadcast(hello.clone())
                .await
                .context("broadcast")?;
            state
                .doc
                .set_bytes(self.author, name_key(&me), hello)
                .await
                .context("saving name to room history")?;
        }
        Ok(())
    }

    async fn on_notice(&mut self, notice: Notice) {
        match notice {
            Notice::Removed(room) => self.leave(room).await,
            Notice::Knock(id) => {
                // Strangers can't start a conversation.
                let Some(name) = with_store(&self.store, |s| s.acquaintance(&id)).flatten() else {
                    tracing::debug!(from = %id.fmt_short(), "ignoring a stranger's knock");
                    return;
                };
                if let Err(e) = self.open_direct(id, name, false).await {
                    tracing::warn!("could not open a private conversation: {e:#}");
                }
            }
        }
    }

    /// Open our conversation with `peer`, unless it is open already
    async fn open_direct(
        &mut self,
        peer: EndpointId,
        name: String,
        requested: bool,
    ) -> Result<RoomId> {
        let (topic, key) = protocol::direct::conversation(self.endpoint.secret_key(), &peer)
            .context("You can't message yourself")?;
        if !self.rooms.contains_key(&topic) {
            let room = SavedRoom {
                topic,
                name,
                key,
                peers: vec![self.addr_of(peer).await],
                direct: Some(peer),
            };
            self.open_room(room, requested).await?;
        }
        Ok(topic)
    }

    /// Tell the room something, and act on it ourselves the way every other
    /// member does. `record` is the history key to keep it under. It gets a
    /// send time later than `after_ms`, so that it wins from what it replaces
    /// even if our clock runs behind.
    async fn post(
        &self,
        room: RoomId,
        payload: Payload,
        record: Option<&str>,
        after_ms: u64,
    ) -> Result<()> {
        let state = self.room(&room)?;
        let mut envelope = Envelope::fresh(payload);
        envelope.sent_at_ms = envelope.sent_at_ms.max(after_ms.saturating_add(1));
        let wire =
            protocol::messages::encode(self.endpoint.secret_key(), &state.key, &room, &envelope)?;
        let from = self.endpoint.id();
        let _ = state.own.send(Incoming { from, envelope }).await;
        state
            .sender
            .broadcast(wire.clone())
            .await
            .context("broadcast")?;
        if let Some(key) = record {
            state
                .doc
                .set_bytes(self.author, key.to_owned(), wire)
                .await
                .context("saving to room history")?;
        }
        Ok(())
    }

    async fn set_subject(&self, room: RoomId, text: &str) -> Result<()> {
        if self.room(&room)?.direct.is_some() {
            bail!("Private conversations have no topic");
        }
        let text = clean_line(text, MAX_SUBJECT_CHARS);
        let current = with_store(&self.store, |s| s.subject(&room)).flatten();
        let after = current.map_or(0, |s| s.set_at_ms);
        self.post(room, Payload::Subject { text }, Some(SUBJECT_KEY), after)
            .await
    }

    async fn kick(&self, room: RoomId, target: EndpointId, reason: &str) -> Result<()> {
        let kick = Payload::Kick {
            proof: self.authority_over(&room, &target)?,
            target,
            reason: clean_line(reason, MAX_REASON_CHARS),
        };
        // Not kept in history: it is about this moment only.
        self.post(room, kick, None, 0).await
    }

    async fn ban(&self, room: RoomId, target: EndpointId, reason: &str) -> Result<()> {
        let ban = Payload::Ban {
            proof: self.authority_over(&room, &target)?,
            target,
            reason: clean_line(reason, MAX_REASON_CHARS),
        };
        self.post_ruling(room, &target, ban).await
    }

    async fn unban(&self, room: RoomId, target: EndpointId) -> Result<()> {
        let proof = self.authority_over(&room, &target)?;
        self.post_ruling(room, &target, Payload::Unban { proof, target })
            .await
    }

    /// Publish a ban or unban, replacing the last ruling about this member
    async fn post_ruling(&self, room: RoomId, id: &EndpointId, ruling: Payload) -> Result<()> {
        let after = with_store(&self.store, |s| s.ruled_at_ms(&room, id)).flatten();
        self.post(room, ruling, Some(&ban_key(id)), after.unwrap_or(0))
            .await
    }

    /// Proof that we may kick or ban `target`, or why we can't
    fn authority_over(&self, room: &RoomId, target: &EndpointId) -> Result<FounderProof> {
        self.room(room)?;
        let me = self.endpoint.id();
        match with_store(&self.store, |s| s.founder(room)).flatten() {
            Some((founder, _)) if founder != me => {
                bail!("Only the room's founder can kick or ban")
            }
            Some(_) if *target == me => bail!("You can't kick or ban yourself"),
            Some((_, proof)) => Ok(proof),
            None => bail!(
                "Nobody can kick or ban here: this room has no known founder. \
                 Rooms made by older versions never do."
            ),
        }
    }

    /// Someone's id with the addresses we know from being connected to them
    async fn addr_of(&self, id: EndpointId) -> EndpointAddr {
        let addrs = self.endpoint.remote_info(id).await.map(|info| {
            info.into_addrs()
                .map(|a| a.addr().clone())
                .collect::<Vec<_>>()
        });
        EndpointAddr::from_parts(id, addrs.unwrap_or_default())
    }

    /// Who an invite should tell the new member to contact: us, then the
    /// members we are connected to now, then those from our own invite.
    async fn invite_peers(&self, room: RoomId) -> Result<Vec<EndpointAddr>> {
        let state = self.room(&room)?;
        let me = self.endpoint.id();
        let banned = with_store(&self.store, |s| s.bans(&room)).unwrap_or_default();
        let mut connected = self.links.in_room(room);
        connected.retain(|id| !banned.contains(id));

        let mut others = Vec::new();
        for id in connected.iter().take(MAX_FORWARDED_PEERS) {
            others.push(self.addr_of(*id).await);
        }
        others.extend(
            state
                .bootstrap
                .iter()
                .filter(|p| p.id != me && !connected.contains(&p.id) && !banned.contains(&p.id))
                .cloned(),
        );

        let mut peers = vec![self.endpoint.addr()];
        peers.extend(
            others
                .into_iter()
                .take(MAX_FORWARDED_PEERS)
                .map(without_ip_if_relayed),
        );
        Ok(peers)
    }

    async fn send(
        &self,
        room: RoomId,
        id: MessageId,
        text: String,
        mut mentions: Vec<EndpointId>,
        action: bool,
    ) -> Result<ChatMessage> {
        if text.len() > MAX_TEXT_BYTES {
            bail!(
                "Message too long ({} bytes, max {MAX_TEXT_BYTES})",
                text.len()
            );
        }
        mentions.truncate(MAX_MENTIONS);
        let me = self.endpoint.id();
        let state = self.room(&room)?;
        let payload = if action {
            Payload::Action {
                text: text.clone(),
                mentions: mentions.clone(),
            }
        } else {
            Payload::Chat {
                text: text.clone(),
                mentions: mentions.clone(),
            }
        };
        let envelope = Envelope::new(id, payload);
        let wire =
            protocol::messages::encode(self.endpoint.secret_key(), &state.key, &room, &envelope)?;

        // Saved first, so the copy that comes back is recognised.
        let message = ChatMessage {
            id,
            from: me,
            text,
            mentions,
            action,
            sent_at: envelope.sent_at(),
        };
        with_store(&self.store, |s| s.insert_message(&room, &message));

        state
            .sender
            .broadcast(wire.clone())
            .await
            .context("broadcast")?;
        state
            .doc
            .set_bytes(self.author, message_key(&envelope), wire)
            .await
            .context("saving to room history")?;
        if state.direct.is_some() && self.links.in_room(room).is_empty() {
            with_store(&self.store, |s| s.set_undelivered(&room, true));
            state.undelivered.send_replace(true);
        }
        Ok(message)
    }

    async fn leave(&mut self, room: RoomId) {
        with_store(&self.store, |s| s.delete_room(&room));
        if let Some(mut state) = self.rooms.remove(&room) {
            // Stopped first, so no heartbeat can follow the goodbye.
            state.stop().await;
            self.links.close_room(room);
            let bye = protocol::messages::encode(
                self.endpoint.secret_key(),
                &state.key,
                &room,
                &Envelope::fresh(Payload::Bye),
            );
            let docs = self.docs.clone();
            self.leaving.retain(|_, task| !task.is_finished());
            let cleanup = tokio::spawn(async move {
                if let Ok(bye) = bye {
                    let _ = state.sender.broadcast(bye).await;
                }
                tokio::time::sleep(BYE_GRACE).await;
                let _ = state.doc.leave().await;
                let id = state.doc.id();
                let _ = state.doc.close().await;
                if let Err(e) = docs.drop_doc(id).await {
                    tracing::warn!("could not delete room history: {e:#}");
                }
            });
            self.leaving.insert(room, cleanup);
        }
        emit(&mut self.out, Event::RoomClosed(room)).await;
    }

    fn room(&self, room: &RoomId) -> Result<&RoomState> {
        self.rooms.get(room).context("Not in that room")
    }

    async fn open_room(&mut self, room: SavedRoom, requested: bool) -> Result<()> {
        let SavedRoom {
            topic,
            name,
            key,
            peers,
            direct,
        } = room;
        if self.rooms.contains_key(&topic) {
            bail!("You are already in \"{name}\"");
        }
        // Otherwise that would delete the history we are about to fetch again.
        if let Some(cleanup) = self.leaving.remove(&topic) {
            let _ = cleanup.await;
        }

        let me = self.endpoint.id();
        let peers: Vec<EndpointAddr> = peers.into_iter().filter(|p| p.id != me).collect();
        for peer in &peers {
            self.lookup.add_endpoint_info(peer.clone());
        }

        let contacts = self.contacts(topic, &peers);
        let contact_ids = contacts.iter().map(|p| p.id).collect();

        let (sender, receiver) = self.gossip.subscribe(topic, contact_ids).await?.split();

        let namespace = NamespaceSecret::from_bytes(&key.history_namespace_seed(&topic));
        let doc = self
            .docs
            .import_namespace(Capability::Write(namespace))
            .await
            .context("opening room history")?;
        let doc_events = doc.subscribe().await?;
        doc.start_sync(contacts).await?;

        with_store(&self.store, |s| {
            s.save_room(&SavedRoom {
                topic,
                name: name.clone(),
                key: key.clone(),
                peers: peers.clone(),
                direct,
            })
        });
        let opened = Event::RoomOpened {
            room: topic,
            name: name.clone(),
            direct,
            requested,
        };
        self.emit_opened(topic, opened).await;

        let (connected, is_connected) = watch::channel(false);
        let redialer = Redialer {
            room: topic,
            me,
            endpoint: self.endpoint.clone(),
            gossip: self.gossip.clone(),
            sender: sender.clone(),
            store: self.store.clone(),
            links: self.links.clone(),
            invited_by: peers.iter().map(|p| p.id).collect(),
            connected: is_connected.clone(),
            timing: self.timing,
            dialed: HashMap::new(),
        };
        let (undelivered, knocker) = self.knocker(topic, direct, is_connected);
        let (own, own_messages) = tokio_mpsc::channel(16);
        let ctx = RoomCtx {
            topic,
            direct,
            key: key.clone(),
            secret: self.endpoint.secret_key().clone(),
            me,
            nickname: self.nickname.subscribe(),
            sender: sender.clone(),
            doc: doc.clone(),
            author: self.author,
            blobs: self.blobs.clone(),
            pending: HashSet::new(),
            presence: Presence::new(self.timing.member_timeout, Instant::now()),
            links: self.links.clone(),
            connected,
            timing: self.timing,
            store: self.store.clone(),
            out: self.out.clone(),
            notices: self.notices.clone(),
        };
        let events = room_loop(ctx, receiver, doc_events, own_messages);
        let task = tokio::spawn(run_room(events, redialer, knocker));

        self.rooms.insert(
            topic,
            RoomState {
                name,
                key,
                sender,
                doc,
                bootstrap: peers,
                direct,
                own,
                undelivered,
                task,
            },
        );
        Ok(())
    }

    /// Set up knocking for a private conversation. The sender says whether
    /// there is anything to knock for.
    fn knocker(
        &self,
        room: RoomId,
        direct: Option<EndpointId>,
        connected: watch::Receiver<bool>,
    ) -> (watch::Sender<bool>, Option<Knocker>) {
        let waiting = with_store(&self.store, |s| s.undelivered(&room)).unwrap_or(false);
        let undelivered = watch::Sender::new(waiting);
        let knocker = direct.map(|peer| Knocker {
            room,
            peer,
            endpoint: self.endpoint.clone(),
            store: self.store.clone(),
            undelivered: undelivered.clone(),
            connected,
            timing: self.timing,
        });
        (undelivered, knocker)
    }

    /// Who to dial when opening a room: the peers it was saved with, then the
    /// members we were connected to most recently
    fn contacts(&self, room: RoomId, peers: &[EndpointAddr]) -> Vec<EndpointAddr> {
        let mut contacts = peers.to_vec();
        let recent = with_store(&self.store, |s| s.recent_peers(&room, MAX_REJOIN_PEERS))
            .unwrap_or_default();
        for id in recent {
            if id != self.endpoint.id() && !contacts.iter().any(|p| p.id == id) {
                contacts.push(EndpointAddr::new(id));
            }
        }
        contacts
    }

    /// Show the room, with what was saved on this device before anything arrives
    async fn emit_opened(&mut self, room: RoomId, opened: Event) {
        emit(&mut self.out, opened).await;
        self.emit_history(room).await;
        self.emit_room_facts(room).await;
    }

    async fn emit_history(&mut self, room: RoomId) {
        let messages = with_store(&self.store, |s| s.recent_messages(&room, HISTORY_LIMIT))
            .unwrap_or_default();
        let names = with_store(&self.store, |s| s.names(&room)).unwrap_or_default();
        if !messages.is_empty() || !names.is_empty() {
            let history = Event::History {
                room,
                messages,
                names,
            };
            emit(&mut self.out, history).await;
        }
    }

    /// The subject line, founder and bans we know of
    async fn emit_room_facts(&mut self, room: RoomId) {
        if let Some(subject) = with_store(&self.store, |s| s.subject(&room)).flatten() {
            let event = Event::Subject {
                room,
                subject,
                recent: false,
            };
            emit(&mut self.out, event).await;
        }
        let Some((founder, _)) = with_store(&self.store, |s| s.founder(&room)).flatten() else {
            return; // and without a founder, nobody can have been banned
        };
        emit(&mut self.out, Event::Founder { room, id: founder }).await;
        for id in with_store(&self.store, |s| s.bans(&room)).unwrap_or_default() {
            let event = Event::Banned {
                room,
                id,
                by: founder,
                reason: String::new(),
                recent: false,
            };
            emit(&mut self.out, event).await;
        }
    }

    async fn shutdown(mut self) {
        // Kept until the goodbyes are out, because dropping a room's sender
        // leaves its topic
        let mut leaving = Vec::new();
        for (room, mut state) in self.rooms.drain() {
            state.stop().await;
            let bye = protocol::messages::encode(
                self.endpoint.secret_key(),
                &state.key,
                &room,
                &Envelope::fresh(Payload::Bye),
            );
            if let Ok(bye) = bye {
                let _ = state.sender.broadcast(bye).await;
            }
            leaving.push(state);
        }
        if !leaving.is_empty() {
            tokio::time::sleep(BYE_GRACE).await;
        }
        drop(leaving);
        // Closes the endpoint gracefully, telling peers that current user has left
        let _ = self.router.shutdown().await;
        // Flushes history to disk
        let _ = self.blobs.shutdown().await;
    }
}

/// History key for a message: `msg/<sent at, hex ms>/<id>`
fn message_key(envelope: &Envelope) -> String {
    format!(
        "{MESSAGE_PREFIX}{:016x}/{}",
        envelope.sent_at_ms,
        envelope.id.to_hex()
    )
}

/// History key for a member's latest name
fn name_key(id: &EndpointId) -> String {
    format!(
        "{NAME_PREFIX}{}",
        data_encoding::HEXLOWER.encode(id.as_bytes())
    )
}

/// History key for the latest ruling about a member
fn ban_key(id: &EndpointId) -> String {
    format!(
        "{ROOM_PREFIX}ban/{}",
        data_encoding::HEXLOWER.encode(id.as_bytes())
    )
}

struct RoomCtx {
    topic: TopicId,
    /// The other person, if this is a private conversation
    direct: Option<EndpointId>,
    key: RoomKey,
    secret: SecretKey,
    me: EndpointId,
    nickname: watch::Receiver<String>,
    sender: GossipSender,
    doc: Doc,
    author: AuthorId,
    blobs: BlobStore,
    pending: HashSet<Hash>,
    presence: Presence,
    links: Links,
    /// Tells the redialer whether we have any direct connection here
    connected: watch::Sender<bool>,
    timing: Timing,
    store: SharedStore,
    out: mpsc::Sender<Event>,
    notices: tokio_mpsc::Sender<Notice>,
}

impl RoomCtx {
    fn hello(&self) -> Option<Bytes> {
        let envelope = Envelope::fresh(Payload::Hello {
            name: self.nickname.borrow().clone(),
        });
        protocol::messages::encode(&self.secret, &self.key, &self.topic, &envelope)
            .inspect_err(|e| tracing::warn!("could not encode name: {e}"))
            .ok()
    }

    /// Say hello to the whole room, and plan the next heartbeat
    async fn announce(&mut self) {
        self.presence
            .announce_in(jitter(self.timing.heartbeat), Instant::now());
        if !*self.connected.borrow() {
            return; // Nobody to hear it. The first connection triggers one.
        }
        if let Some(hello) = self.hello()
            && let Err(e) = self.sender.broadcast(hello).await
        {
            tracing::warn!("announce failed: {e}");
        }
    }

    async fn publish_name(&self) {
        if let Some(hello) = self.hello()
            && let Err(e) = self
                .doc
                .set_bytes(self.author, name_key(&self.me), hello)
                .await
        {
            tracing::warn!("could not save name to room history: {e:#}");
        }
    }

    /// Introduce ourselves soon, because someone may not know we are here
    fn announce_soon(&mut self) {
        let delay = self.timing.introduce_within.mul_f64(rand::random::<f64>());
        self.presence.announce_within(delay, Instant::now());
    }

    fn expire_members(&mut self) -> Vec<Event> {
        let room = self.topic;
        let connected = self.links.in_room(room);
        self.presence
            .expire(Instant::now(), |id| connected.contains(id))
            .into_iter()
            .map(|id| Event::MemberTimedOut { room, id })
            .collect()
    }

    async fn on_gossip(&mut self, event: Result<GossipEvent, ApiError>) -> Vec<Event> {
        let room = self.topic;
        match event {
            Ok(GossipEvent::NeighborUp(id)) => {
                self.links.up(room, id);
                if self.connected.send_replace(true) {
                    self.announce_soon();
                } else {
                    self.announce().await;
                }
                with_store(&self.store, |s| s.touch_peer(&room, &id));
                // Catch up with them (and they with us) on anything missed
                // while either side was offline.
                if let Err(e) = self.doc.start_sync(vec![EndpointAddr::new(id)]).await {
                    tracing::warn!("could not sync history with {}: {e:#}", id.fmt_short());
                }
                vec![Event::NeighborUp { room, id }]
            }
            Ok(GossipEvent::NeighborDown(id)) => {
                self.links.down(room, id);
                self.connected
                    .send_replace(!self.links.in_room(room).is_empty());
                vec![Event::NeighborDown { room, id }]
            }
            Ok(GossipEvent::Received(msg)) => {
                match protocol::messages::decode(&self.key, &room, &msg.content) {
                    Ok(incoming) => self.ingest(incoming, true),
                    Err(e) => {
                        tracing::warn!(from = %msg.delivered_from.fmt_short(), "dropping message: {e}");
                        Vec::new()
                    }
                }
            }
            Ok(GossipEvent::Lagged) => {
                tracing::warn!("gossip receiver lagged; some events were missed");
                Vec::new()
            }
            Err(e) => vec![Event::Error(format!("Room connection failed: {e}"))],
        }
    }

    async fn on_history(&mut self, event: anyhow::Result<LiveEvent>) -> Vec<Event> {
        match event {
            Ok(LiveEvent::InsertRemote {
                entry,
                content_status,
                ..
            }) => {
                if content_status == ContentStatus::Complete {
                    return self.import(&entry).await;
                }
                if is_importable(&entry) {
                    // Arrives later as ContentReady.
                    self.pending.insert(entry.content_hash());
                }
                Vec::new()
            }
            Ok(LiveEvent::ContentReady { hash }) => {
                if self.pending.remove(&hash) {
                    self.import_content(hash).await
                } else {
                    Vec::new()
                }
            }
            Ok(other) => {
                tracing::debug!("history event: {other:?}");
                Vec::new()
            }
            Err(e) => {
                tracing::warn!("history sync: {e:#}");
                Vec::new()
            }
        }
    }

    async fn backfill(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        let entries = match self.doc.get_many(Query::all()).await {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!("could not read room history: {e:#}");
                return events;
            }
        };
        tokio::pin!(entries);
        while let Some(entry) = entries.next().await {
            match entry {
                Ok(entry) => events.extend(self.import(&entry).await),
                Err(e) => tracing::warn!("room history entry: {e:#}"),
            }
        }
        events
    }

    async fn import(&mut self, entry: &Entry) -> Vec<Event> {
        if !is_importable(entry) {
            return Vec::new();
        }
        self.import_content(entry.content_hash()).await
    }

    async fn import_content(&mut self, hash: Hash) -> Vec<Event> {
        let bytes = match self.blobs.get_bytes(hash).await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::debug!("history content {hash} not available yet: {e:#}");
                return Vec::new();
            }
        };
        match protocol::messages::decode(&self.key, &self.topic, &bytes) {
            Ok(incoming) => self.ingest(incoming, false),
            Err(e) => {
                tracing::warn!("dropping history entry: {e}");
                Vec::new()
            }
        }
    }

    /// A live hello: someone is online, whether new or still here
    fn on_hello(&mut self, id: EndpointId, name: String, sent_at_ms: u64) -> Option<Event> {
        let room = self.topic;
        if id == self.me {
            return None;
        }
        match self.presence.hello(id, &name, sent_at_ms, Instant::now()) {
            Hello::Unchanged | Hello::Stale => return None,
            // If we don't know them, they may not know us.
            Hello::Joined => self.announce_soon(),
            Hello::Renamed => {}
        }
        with_store(&self.store, |s| s.set_name(&room, &id, &name));
        Some(Event::Member { room, id, name })
    }

    /// Whether to listen to this member at all
    fn is_welcome(&self, id: &EndpointId) -> bool {
        if *id == self.me {
            return true;
        }
        if let Some(peer) = self.direct {
            return *id == peer;
        }
        !with_store(&self.store, |s| s.is_banned(&self.topic, id)).unwrap_or(false)
    }

    fn ingest(&mut self, incoming: Incoming, live: bool) -> Vec<Event> {
        let room = self.topic;
        let Incoming { from, envelope } = incoming;
        if !self.is_welcome(&from) {
            tracing::debug!(from = %from.fmt_short(), "ignoring a banned member");
            return Vec::new();
        }
        let (sent_at, sent_at_ms) = (envelope.sent_at(), envelope.sent_at_ms);
        let (text, mentions, action) = match envelope.payload {
            Payload::Hello { name } => {
                let name = sanitize_name(&name);
                if live {
                    return self.on_hello(from, name, sent_at_ms).into_iter().collect();
                }
                with_store(&self.store, |s| s.set_name(&room, &from, &name));
                return vec![Event::Name {
                    room,
                    id: from,
                    name,
                }];
            }
            // A goodbye only means something while it's happening.
            Payload::Bye => {
                let left = live && self.presence.goodbye(from, sent_at_ms, Instant::now());
                return left
                    .then_some(Event::MemberLeft { room, id: from })
                    .into_iter()
                    .collect();
            }
            Payload::Chat { text, mentions } => (text, mentions, false),
            Payload::Action { text, mentions } => (text, mentions, true),
            Payload::Subject { text } => {
                return self
                    .on_subject(from, &text, sent_at_ms)
                    .into_iter()
                    .collect();
            }
            Payload::Founded { proof } => return self.check_founder(from, &proof).1,
            Payload::Kick {
                proof,
                target,
                reason,
            } => {
                let (genuine, mut events) = self.check_founder(from, &proof);
                if genuine && live {
                    events.extend(self.on_kick(from, target, &reason, sent_at_ms));
                }
                return events;
            }
            Payload::Ban {
                proof,
                target,
                reason,
            } => {
                let (genuine, mut events) = self.check_founder(from, &proof);
                if genuine {
                    events.extend(self.on_ban(from, target, &reason, sent_at_ms));
                }
                return events;
            }
            Payload::Unban { proof, target } => {
                let (genuine, mut events) = self.check_founder(from, &proof);
                if genuine
                    && with_store(&self.store, |s| s.rule(&room, &target, false, sent_at_ms))
                        .unwrap_or(false)
                {
                    events.push(Event::Unbanned {
                        room,
                        id: target,
                        by: from,
                        recent: is_recent(sent_at_ms),
                    });
                }
                return events;
            }
        };
        if live {
            self.presence.heard_from(&from, Instant::now());
        }
        let message = chat_message(envelope.id, from, text, mentions, action, sent_at);
        // If the database is unavailable, still show it.
        let new = with_store(&self.store, |s| s.insert_message(&room, &message)).unwrap_or(true);
        new.then_some(Event::Message { room, message })
            .into_iter()
            .collect()
    }

    fn on_subject(&self, by: EndpointId, text: &str, set_at_ms: u64) -> Option<Event> {
        let latest = protocol::messages::now_ms().saturating_add(tolerance_ms());
        if set_at_ms > latest {
            tracing::warn!(by = %by.fmt_short(), "ignoring a topic set in the future; check the clocks");
            return None;
        }
        let room = self.topic;
        let subject = Subject {
            text: clean_line(text, MAX_SUBJECT_CHARS),
            by,
            set_at_ms,
        };
        with_store(&self.store, |s| s.set_subject(&room, &subject))
            .unwrap_or(false)
            .then_some(Event::Subject {
                room,
                subject,
                recent: is_recent(set_at_ms),
            })
    }

    /// Whether `id` founded this room, with an event if we just found out
    fn check_founder(&self, id: EndpointId, proof: &FounderProof) -> (bool, Vec<Event>) {
        let room = self.topic;
        if !proof.proves(&id, &room) {
            tracing::warn!(from = %id.fmt_short(), "ignoring a false claim to be the founder");
            return (false, Vec::new());
        }
        let news = with_store(&self.store, |s| s.set_founder(&room, &id, proof)).unwrap_or(false);
        let events = news.then_some(Event::Founder { room, id });
        (true, events.into_iter().collect())
    }

    fn on_kick(
        &mut self,
        by: EndpointId,
        id: EndpointId,
        reason: &str,
        sent_at_ms: u64,
    ) -> Option<Event> {
        if !is_recent(sent_at_ms) {
            tracing::warn!("ignoring an old kick; check the clocks");
            return None;
        }
        let room = self.topic;
        let reason = clean_line(reason, MAX_REASON_CHARS);
        if id == self.me {
            return Some(Event::Removed {
                room,
                by,
                reason,
                banned: false,
            });
        }
        self.presence.remove(&id).then_some(Event::Kicked {
            room,
            id,
            by,
            reason,
        })
    }

    fn on_ban(
        &mut self,
        by: EndpointId,
        id: EndpointId,
        reason: &str,
        ruled_at_ms: u64,
    ) -> Option<Event> {
        let room = self.topic;
        let new =
            with_store(&self.store, |s| s.rule(&room, &id, true, ruled_at_ms)).unwrap_or(false);
        let reason = clean_line(reason, MAX_REASON_CHARS);
        if id == self.me {
            // Also when it isn't new: we may have quit before we could leave.
            let banned = with_store(&self.store, |s| s.is_banned(&room, &id)).unwrap_or(false);
            return banned.then_some(Event::Removed {
                room,
                by,
                reason,
                banned,
            });
        }
        if new {
            self.presence.remove(&id);
        }
        new.then_some(Event::Banned {
            room,
            id,
            by,
            reason,
            recent: is_recent(ruled_at_ms),
        })
    }

    /// Pass events on to the app. Returns `false` when the room is over for us.
    async fn forward(&mut self, events: Vec<Event>) -> bool {
        for event in events {
            let removed = matches!(event, Event::Removed { .. });
            if self.out.send(event).await.is_err() {
                return false;
            }
            if removed {
                let _ = self.notices.send(Notice::Removed(self.topic)).await;
                return false;
            }
        }
        true
    }
}

fn tolerance_ms() -> u64 {
    u64::try_from(CLOCK_TOLERANCE.as_millis()).unwrap_or(u64::MAX)
}

/// Whether something was sent about now, going by both our clocks
fn is_recent(sent_at_ms: u64) -> bool {
    protocol::messages::now_ms().abs_diff(sent_at_ms) <= tolerance_ms()
}

/// Drop IP addresses if there is a relay to reach them through. It keeps
/// invites short, other members' addresses out of them, and relays rarely
/// change while IP addresses do.
fn without_ip_if_relayed(mut addr: EndpointAddr) -> EndpointAddr {
    let is_relay = |a: &TransportAddr| matches!(a, TransportAddr::Relay(_));
    if addr.addrs.iter().any(is_relay) {
        addr.addrs.retain(is_relay);
    }
    addr
}

fn is_importable(entry: &Entry) -> bool {
    let key = entry.key();
    let known = [MESSAGE_PREFIX, NAME_PREFIX, ROOM_PREFIX]
        .iter()
        .any(|prefix| key.starts_with(prefix.as_bytes()));
    let size = usize::try_from(entry.content_len()).unwrap_or(usize::MAX);
    known && size > 0 && size <= MAX_MESSAGE_SIZE
}

/// Everything a room does, as one future, so stopping it stops it all
async fn run_room(events: impl Future<Output = ()>, redialer: Redialer, knocker: Option<Knocker>) {
    tokio::select! {
        () = events => {}
        () = redialer.run() => {}
        Some(()) = OptionFuture::from(knocker.map(Knocker::run)) => {}
    }
}

/// One per room: decode gossip traffic and forward it to the UI
async fn room_loop(
    mut ctx: RoomCtx,
    mut gossip: GossipReceiver,
    mut history: impl Stream<Item = anyhow::Result<LiveEvent>> + Unpin,
    mut own: tokio_mpsc::Receiver<Incoming>,
) {
    ctx.publish_name().await;
    let backlog = ctx.backfill().await;
    if !ctx.forward(backlog).await {
        return;
    }
    let mut history_open = true;
    // Often enough that nobody is listed much longer than the timeout
    let mut expiry = tokio::time::interval(
        ctx.timing
            .member_timeout
            .mul_f64(0.1)
            .max(Duration::from_millis(10)), // zero would panic
    );
    expiry.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let events = tokio::select! {
            event = gossip.next() => match event {
                Some(event) => ctx.on_gossip(event).await,
                None => break,
            },
            event = history.next(), if history_open => if let Some(event) = event {
                ctx.on_history(event).await
            } else {
                tracing::warn!("room history stream ended; catch-up paused until restart");
                history_open = false;
                Vec::new()
            },
            Some(incoming) = own.recv() => ctx.ingest(incoming, true),
            () = tokio::time::sleep_until(ctx.presence.next_announcement()) => {
                ctx.announce().await;
                Vec::new()
            }
            _ = expiry.tick() => ctx.expire_members(),
        };
        if !ctx.forward(events).await {
            return;
        }
    }
}

fn chat_message(
    id: MessageId,
    from: EndpointId,
    text: String,
    mut mentions: Vec<EndpointId>,
    action: bool,
    sent_at: SystemTime,
) -> ChatMessage {
    mentions.truncate(MAX_MENTIONS); // don't trust peers to be reasonable
    ChatMessage {
        id,
        from,
        text,
        mentions,
        action,
        sent_at,
    }
}

/// One line of at most `max` characters, whatever a peer sent
fn clean_line(text: &str, max: usize) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect();
    line.trim().to_owned()
}

fn sanitize_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "anonymous".into()
    } else {
        clean.into()
    }
}
