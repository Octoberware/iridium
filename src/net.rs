//! The peer-to-peer worker.
//!
//! iced runs this as a long-lived `Subscription`. It first hands the UI a
//! `Sender<Command>`, then streams `Event`s back. It owns the iroh endpoint,
//! the gossip protocol and one task per joined room. Nothing here stores
//! messages: they exist only in the memory of the peers that received them.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::channel::mpsc;
use futures::{SinkExt, Stream, StreamExt};
use iced::stream;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use iroh_blobs::{BlobsProtocol, Hash, api::Store as BlobStore};
use iroh_docs::api::Doc;
use iroh_docs::engine::LiveEvent;
use iroh_docs::protocol::Docs;
use iroh_docs::store::Query;
use iroh_docs::{AuthorId, Capability, ContentStatus, Entry, NamespaceSecret};
use iroh_gossip::api::{ApiError, Event as GossipEvent, GossipReceiver, GossipSender};
use iroh_gossip::{ALPN as GOSSIP_ALPN, Gossip, TopicId};
use tokio::sync::watch;

use crate::identity;
use crate::protocol::messages::Incoming;
use crate::protocol::{self, Envelope, MessageId, Payload, RoomKey, Ticket};
use crate::store::{ChatMessage, SavedRoom, Store};

/// Every peer must agree on this: messages larger than a receiver's limit are dropped
const MAX_MESSAGE_SIZE: usize = 16 * 1024;
/// Leaves room for the signature, encryption and framing overhead
pub const MAX_TEXT_BYTES: usize = 12 * 1024;
/// At most this many @-mentions per message (32 bytes each on the wire)
pub const MAX_MENTIONS: usize = 32;
/// How many extra bootstrap peers from our own ticket to pass on in invites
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
        id: MessageId,
        text: String,
        mentions: Vec<EndpointId>,
        /// A `/me` action rather than a plain message
        action: bool,
    },
    /// Change the user's display name and re-announce it in every room
    SetNickname(String),
    /// Produce a fresh invite ticket for a room
    Invite { room: RoomId },
    /// Delete a room's saved messages on current device
    Clear { room: RoomId },
    /// Leave the current room
    Leave { room: RoomId },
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
        restored: bool,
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
    /// A member announced (or re-announced) their display name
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

#[derive(Debug, Clone)]
pub struct NetOptions {
    /// If `true`, do not use relays, do not perform DNS lookup, and bind to localhost
    pub local_only: bool,
    pub data_dir: Option<PathBuf>,
    pub keychain: bool,
}

impl Default for NetOptions {
    fn default() -> Self {
        Self {
            local_only: false,
            data_dir: None,
            keychain: true,
        }
    }
}

pub fn default_data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "Octoberware", "iridium")
        .map(|dirs| dirs.data_dir().to_path_buf())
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

    while let Some(cmd) = cmd_rx.next().await {
        match (node.as_mut(), cmd) {
            (None, Command::Start { nickname }) => {
                let started = Node::start(
                    nickname,
                    &opts,
                    data_dir.as_deref(),
                    store.clone(),
                    out.clone(),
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
    store: SharedStore,
    out: mpsc::Sender<Event>,
}

struct RoomState {
    name: String,
    key: RoomKey,
    sender: GossipSender,
    doc: Doc,
    /// Peers from the ticket we joined with; passed on in our own invites.
    bootstrap: Vec<EndpointAddr>,
    task: tokio::task::JoinHandle<()>,
}

impl Node {
    async fn start(
        nickname: String,
        opts: &NetOptions,
        data_dir: Option<&Path>,
        store: SharedStore,
        out: mpsc::Sender<Event>,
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
            store,
            out,
        })
    }

    async fn restore_rooms(&mut self) {
        let saved = with_store(&self.store, Store::rooms).unwrap_or_default();
        for room in saved {
            let name = room.name.clone();
            if let Err(e) = self.open_room(room, true).await {
                let error = format!("Could not rejoin \"{name}\": {e:#}");
                emit(&mut self.out, Event::Error(error)).await;
            }
        }
    }

    async fn handle(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Start { .. } => {}
            Command::CreateRoom { name } => {
                let room = SavedRoom {
                    topic: TopicId::from_bytes(rand::random()),
                    name,
                    key: RoomKey::generate(),
                    peers: vec![],
                };
                self.open_room(room, false).await?;
            }
            Command::JoinRoom { ticket } => {
                let ticket: Ticket = ticket.parse()?;
                let room = SavedRoom {
                    topic: ticket.topic,
                    name: ticket.name,
                    key: ticket.key,
                    peers: ticket.peers,
                };
                self.open_room(room, false).await?;
            }
            Command::Send {
                room,
                id,
                text,
                mentions,
                action,
            } => self.send(room, id, text, mentions, action).await?,
            Command::SetNickname(name) => {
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
            Command::Clear { room } => {
                with_store(&self.store, |s| s.clear_messages(&room, SystemTime::now()));
            }
            Command::Leave { room } => self.leave(room).await,
        }
        Ok(())
    }

    async fn send(
        &self,
        room: RoomId,
        id: MessageId,
        text: String,
        mut mentions: Vec<EndpointId>,
        action: bool,
    ) -> Result<()> {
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
        Ok(())
    }

    async fn leave(&mut self, room: RoomId) {
        with_store(&self.store, |s| s.delete_room(&room));
        if let Some(state) = self.rooms.remove(&room) {
            let bye = protocol::messages::encode(
                self.endpoint.secret_key(),
                &state.key,
                &room,
                &Envelope::fresh(Payload::Bye),
            );
            let docs = self.docs.clone();
            tokio::spawn(async move {
                if let Ok(bye) = bye {
                    let _ = state.sender.broadcast(bye).await;
                }
                tokio::time::sleep(BYE_GRACE).await;
                state.task.abort();
                let _ = state.doc.leave().await;
                let id = state.doc.id();
                let _ = state.doc.close().await;
                if let Err(e) = docs.drop_doc(id).await {
                    tracing::warn!("could not delete room history: {e:#}");
                }
            });
        }
        emit(&mut self.out, Event::RoomClosed(room)).await;
    }

    fn room(&self, room: &RoomId) -> Result<&RoomState> {
        self.rooms.get(room).context("Not in that room")
    }

    async fn open_room(&mut self, room: SavedRoom, restored: bool) -> Result<()> {
        let SavedRoom {
            topic,
            name,
            key,
            peers,
        } = room;
        if self.rooms.contains_key(&topic) {
            bail!("You are already in \"{name}\"");
        }

        let me = self.endpoint.id();
        let peers: Vec<EndpointAddr> = peers.into_iter().filter(|p| p.id != me).collect();
        for peer in &peers {
            self.lookup.add_endpoint_info(peer.clone());
        }

        let mut contacts = peers.clone();
        let recent = with_store(&self.store, |s| s.recent_peers(&topic, MAX_REJOIN_PEERS))
            .unwrap_or_default();
        for id in recent {
            if id != me && !contacts.iter().any(|p| p.id == id) {
                contacts.push(EndpointAddr::new(id));
            }
        }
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
            })
        });
        emit(
            &mut self.out,
            Event::RoomOpened {
                room: topic,
                name: name.clone(),
                restored,
            },
        )
        .await;
        let messages = with_store(&self.store, |s| s.recent_messages(&topic, HISTORY_LIMIT))
            .unwrap_or_default();
        let names = with_store(&self.store, |s| s.names(&topic)).unwrap_or_default();
        if !messages.is_empty() || !names.is_empty() {
            let history = Event::History {
                room: topic,
                messages,
                names,
            };
            emit(&mut self.out, history).await;
        }

        let ctx = RoomCtx {
            topic,
            key: key.clone(),
            secret: self.endpoint.secret_key().clone(),
            me,
            nickname: self.nickname.subscribe(),
            sender: sender.clone(),
            doc: doc.clone(),
            author: self.author,
            blobs: self.blobs.clone(),
            pending: HashSet::new(),
            store: self.store.clone(),
            out: self.out.clone(),
        };
        let task = tokio::spawn(room_loop(ctx, receiver, doc_events));

        self.rooms.insert(
            topic,
            RoomState {
                name,
                key,
                sender,
                doc,
                bootstrap: peers,
                task,
            },
        );
        Ok(())
    }

    async fn shutdown(mut self) {
        let mut leaving = Vec::new();
        for (room, state) in self.rooms.drain() {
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
        for state in leaving {
            state.task.abort();
        }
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

struct RoomCtx {
    topic: TopicId,
    key: RoomKey,
    secret: SecretKey,
    me: EndpointId,
    nickname: watch::Receiver<String>,
    sender: GossipSender,
    doc: Doc,
    author: AuthorId,
    blobs: BlobStore,
    pending: HashSet<Hash>,
    store: SharedStore,
    out: mpsc::Sender<Event>,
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

    async fn announce(&self) {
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

    async fn on_gossip(&self, event: Result<GossipEvent, ApiError>) -> Option<Event> {
        let room = self.topic;
        match event {
            Ok(GossipEvent::NeighborUp(id)) => {
                self.announce().await;
                with_store(&self.store, |s| s.touch_peer(&room, &id));
                // Catch up with them (and they with us) on anything missed
                // while either side was offline.
                if let Err(e) = self.doc.start_sync(vec![EndpointAddr::new(id)]).await {
                    tracing::warn!("could not sync history with {}: {e:#}", id.fmt_short());
                }
                Some(Event::NeighborUp { room, id })
            }
            Ok(GossipEvent::NeighborDown(id)) => Some(Event::NeighborDown { room, id }),
            Ok(GossipEvent::Received(msg)) => {
                match protocol::messages::decode(&self.key, &room, &msg.content) {
                    Ok(incoming) => self.ingest(incoming, true),
                    Err(e) => {
                        tracing::warn!(from = %msg.delivered_from.fmt_short(), "dropping message: {e}");
                        None
                    }
                }
            }
            Ok(GossipEvent::Lagged) => {
                tracing::warn!("gossip receiver lagged; some events were missed");
                None
            }
            Err(e) => Some(Event::Error(format!("Room connection failed: {e}"))),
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
                    return self.import(&entry).await.into_iter().collect();
                }
                if is_importable(&entry) {
                    // Arrives later as ContentReady.
                    self.pending.insert(entry.content_hash());
                }
                Vec::new()
            }
            Ok(LiveEvent::ContentReady { hash }) => {
                if self.pending.remove(&hash) {
                    self.import_content(hash).await.into_iter().collect()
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

    async fn backfill(&self) -> Vec<Event> {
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

    async fn import(&self, entry: &Entry) -> Option<Event> {
        if !is_importable(entry) {
            return None;
        }
        self.import_content(entry.content_hash()).await
    }

    async fn import_content(&self, hash: Hash) -> Option<Event> {
        let bytes = match self.blobs.get_bytes(hash).await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::debug!("history content {hash} not available yet: {e:#}");
                return None;
            }
        };
        match protocol::messages::decode(&self.key, &self.topic, &bytes) {
            Ok(incoming) => self.ingest(incoming, false),
            Err(e) => {
                tracing::warn!("dropping history entry: {e}");
                None
            }
        }
    }

    fn ingest(&self, incoming: Incoming, live: bool) -> Option<Event> {
        let room = self.topic;
        let Incoming { from, envelope } = incoming;
        let sent_at = envelope.sent_at();
        let (text, mentions, action) = match envelope.payload {
            Payload::Hello { name } => {
                let name = sanitize_name(&name);
                with_store(&self.store, |s| s.set_name(&room, &from, &name));
                return Some(if live {
                    Event::Member {
                        room,
                        id: from,
                        name,
                    }
                } else {
                    Event::Name {
                        room,
                        id: from,
                        name,
                    }
                });
            }
            // A goodbye only means something while it's happening.
            Payload::Bye => return live.then_some(Event::MemberLeft { room, id: from }),
            Payload::Chat { text, mentions } => (text, mentions, false),
            Payload::Action { text, mentions } => (text, mentions, true),
        };
        let message = chat_message(envelope.id, from, text, mentions, action, sent_at);
        // If the database is unavailable, still show it.
        let new = with_store(&self.store, |s| s.insert_message(&room, &message)).unwrap_or(true);
        new.then_some(Event::Message { room, message })
    }
}

fn is_importable(entry: &Entry) -> bool {
    let key = entry.key();
    let known =
        key.starts_with(MESSAGE_PREFIX.as_bytes()) || key.starts_with(NAME_PREFIX.as_bytes());
    let size = usize::try_from(entry.content_len()).unwrap_or(usize::MAX);
    known && size > 0 && size <= MAX_MESSAGE_SIZE
}

/// One per room: decode gossip traffic and forward it to the UI
async fn room_loop(
    mut ctx: RoomCtx,
    mut gossip: GossipReceiver,
    mut history: impl Stream<Item = anyhow::Result<LiveEvent>> + Unpin,
) {
    ctx.publish_name().await;
    for event in ctx.backfill().await {
        if ctx.out.send(event).await.is_err() {
            return;
        }
    }
    let mut history_open = true;
    loop {
        let events = tokio::select! {
            event = gossip.next() => match event {
                Some(event) => ctx.on_gossip(event).await.into_iter().collect(),
                None => break,
            },
            event = history.next(), if history_open => if let Some(event) = event {
                ctx.on_history(event).await
            } else {
                tracing::warn!("room history stream ended; catch-up paused until restart");
                history_open = false;
                Vec::new()
            },
        };
        for event in events {
            if ctx.out.send(event).await.is_err() {
                return;
            }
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

    async fn peer(nick: &str, dir: &Path) -> Peer {
        let (ev_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let opts = NetOptions {
            local_only: true,
            data_dir: Some(dir.to_path_buf()),
            keychain: false,
        };
        tokio::spawn(async move {
            let mut stream: Pin<Box<dyn Stream<Item = Event> + Send>> = Box::pin(worker_with(opts));
            while let Some(ev) = stream.next().await {
                if ev_tx.send(ev).is_err() {
                    break;
                }
            }
        });
        let (mut tx, nickname) = wait_for("ready", &mut events, |e| match e {
            Event::Ready { commands, nickname } => Some((commands.clone(), nickname.clone())),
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
        Peer {
            events,
            tx,
            id,
            nickname,
            dir: dir.to_path_buf(),
        }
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
}
