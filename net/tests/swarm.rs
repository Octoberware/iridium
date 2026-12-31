//! Several workers talking to each other over localhost.

// clippy.toml allows these in test functions, but not in their helpers
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{SinkExt, StreamExt};
use iridium_net::{Command, Event, NetOptions, Timing, worker_with};
use iridium_protocol::{
    EndpointId, Envelope, FounderProof, MessageId, Payload, RoomId, RoomKey, Ticket, messages,
};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use iroh_gossip::api::GossipTopic;
use iroh_gossip::{ALPN, Gossip, TopicId};
use tokio::time::{sleep, timeout};

const KNOCK_ALPN: &[u8] = b"iridium/knock/1";
const PATIENCE: Duration = Duration::from_secs(20);

const TIMING: Timing = Timing {
    heartbeat: Duration::from_millis(500),
    member_timeout: Duration::from_secs(3),
    introduce_within: Duration::from_millis(200),
    redial_first: Duration::from_millis(300),
    redial_max: Duration::from_secs(1),
};

/// The app's side of one worker
struct Client {
    commands: mpsc::Sender<Command>,
    events: BoxStream<'static, Event>,
    id: EndpointId,
    data: tempfile::TempDir,
}

impl Client {
    async fn start(name: &str, timing: Timing) -> Self {
        Self::start_in(tempfile::tempdir().unwrap(), name, timing).await
    }

    /// Start with what an earlier client left behind
    async fn start_in(data: tempfile::TempDir, name: &str, timing: Timing) -> Self {
        let options = NetOptions {
            local_only: true,
            data_dir: Some(data.path().to_owned()),
            keychain: false,
            timing,
        };
        let mut worker = worker_with(options).boxed();
        let Some(Event::Ready { mut commands, .. }) = worker.next().await else {
            panic!("the worker should start with Ready");
        };
        // Keep the worker running even while the test isn't reading from it.
        let (mut tx, events) = mpsc::channel(10_000);
        tokio::spawn(async move {
            while let Some(event) = worker.next().await {
                let _ = tx.send(event).await;
            }
        });
        let nickname = name.to_owned();
        commands.send(Command::Start { nickname }).await.unwrap();
        let mut client = Self {
            commands,
            events: events.boxed(),
            id: SecretKey::generate().public(),
            data,
        };
        client.id = client
            .wait_for(|e| match e {
                Event::Started { id } => Some(id),
                _ => None,
            })
            .await;
        client
    }

    /// Quit the app, keeping its data
    async fn quit(self) -> tempfile::TempDir {
        let Self {
            commands,
            mut events,
            data,
            ..
        } = self;
        drop(commands);
        timeout(PATIENCE, async { while events.next().await.is_some() {} })
            .await
            .expect("the worker didn't stop");
        data
    }

    async fn send(&mut self, command: Command) {
        self.commands.send(command).await.unwrap();
    }

    async fn wait_for<T>(&mut self, mut pick: impl FnMut(Event) -> Option<T>) -> T {
        let mut skipped = Vec::new();
        let found = timeout(PATIENCE, async {
            loop {
                let event = self.events.next().await.expect("the worker stopped");
                skipped.push(format!("{event:?}"));
                if let Some(found) = pick(event) {
                    return found;
                }
            }
        })
        .await;
        found.unwrap_or_else(|_| panic!("nothing matched in time, only {skipped:#?}"))
    }

    async fn create_room(&mut self) -> RoomId {
        let name = "test".to_owned();
        self.send(Command::CreateRoom { name }).await;
        self.opened().await
    }

    async fn join(&mut self, ticket: &str) -> RoomId {
        let ticket = ticket.to_owned();
        self.send(Command::JoinRoom { ticket }).await;
        self.opened().await
    }

    async fn opened(&mut self) -> RoomId {
        self.wait_for(|e| match e {
            Event::RoomOpened { room, .. } => Some(room),
            _ => None,
        })
        .await
    }

    async fn invite(&mut self, room: RoomId) -> String {
        self.send(Command::Invite { room }).await;
        self.wait_for(|e| match e {
            Event::Invite { ticket, .. } => Some(ticket),
            _ => None,
        })
        .await
    }

    async fn say(&mut self, room: RoomId, text: &str) {
        self.send(Command::Send {
            room,
            id: MessageId::random(),
            text: text.to_owned(),
            mentions: vec![],
            action: false,
        })
        .await;
    }

    async fn direct(&mut self, peer: EndpointId, text: &str) {
        self.send(Command::Direct {
            peer,
            name: "them".to_owned(),
            text: Some(text.to_owned()),
        })
        .await;
    }

    /// Wait for a message with this text, and return its room
    async fn wait_for_text(&mut self, text: &str) -> RoomId {
        self.wait_for(|e| match e {
            Event::Message { room, message } if message.text == text => Some(room),
            _ => None,
        })
        .await
    }

    async fn wait_for_subject(&mut self, text: &str) {
        self.wait_for(|e| {
            matches!(e, Event::Subject { subject, .. } if subject.text == text).then_some(())
        })
        .await;
    }

    async fn wait_for_error(&mut self) -> String {
        self.wait_for(|e| match e {
            Event::Error(e) => Some(e),
            _ => None,
        })
        .await
    }

    /// Wait until we are thrown out, and return whether it was a ban
    async fn wait_for_removal(&mut self) -> bool {
        let banned = self
            .wait_for(|e| match e {
                Event::Removed { banned, .. } => Some(banned),
                _ => None,
            })
            .await;
        self.wait_for(|e| matches!(e, Event::RoomClosed(_)).then_some(()))
            .await;
        banned
    }

    /// Check that nothing matching arrives for a while
    async fn expect_none(&mut self, mut unwanted: impl FnMut(&Event) -> bool) {
        let seen = timeout(Duration::from_secs(3), async {
            loop {
                let event = self.events.next().await.expect("the worker stopped");
                if unwanted(&event) {
                    return event;
                }
            }
        })
        .await;
        assert!(seen.is_err(), "unexpected {seen:?}");
    }

    /// Wait for all of these except ourselves, in any order
    async fn wait_for_members(&mut self, who: impl IntoIterator<Item = EndpointId>) {
        let mut missing: HashSet<EndpointId> = who.into_iter().collect();
        missing.remove(&self.id);
        self.wait_for(|e| {
            if let Event::Member { id, .. } = e {
                missing.remove(&id);
            }
            missing.is_empty().then_some(())
        })
        .await;
    }

    async fn wait_for_member(&mut self, who: EndpointId) {
        self.wait_for(|e| matches!(e, Event::Member { id, .. } if id == who).then_some(()))
            .await;
    }
}

/// A bare gossip peer, for doing things a real client wouldn't
struct RawPeer {
    secret: SecretKey,
    port: u16,
    router: Router,
    gossip: Gossip,
}

impl RawPeer {
    async fn start(secret: SecretKey, port: u16, accept_gossip: bool) -> Self {
        let endpoint = bind(secret.clone(), port).await;
        let gossip = Gossip::builder()
            .max_message_size(16 * 1024)
            .spawn(endpoint.clone());
        let mut router = Router::builder(endpoint);
        if accept_gossip {
            router = router.accept(ALPN, gossip.clone());
        }
        Self {
            secret,
            port,
            router: router.spawn(),
            gossip,
        }
    }

    fn ticket(&self, topic: TopicId, key: &RoomKey) -> String {
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port);
        let me = EndpointAddr::new(self.secret.public()).with_ip_addr(addr.into());
        Ticket::new("test".into(), topic, key.clone(), vec![me])
            .to_text()
            .unwrap()
    }

    async fn say_hello(&self, room: &mut GossipTopic, topic: TopicId, key: &RoomKey) {
        let name = "raw".to_owned();
        self.post(room, topic, key, Payload::Hello { name }).await;
    }

    async fn post(&self, room: &mut GossipTopic, topic: TopicId, key: &RoomKey, payload: Payload) {
        let wire = Envelope::fresh(payload);
        let wire = messages::encode(&self.secret, key, &topic, &wire).unwrap();
        room.broadcast(wire).await.unwrap();
    }

    /// Join a real client's room with its invite
    async fn join(&self, ticket: &Ticket) -> GossipTopic {
        let lookup = MemoryLookup::new();
        for peer in &ticket.peers {
            lookup.add_endpoint_info(peer.clone());
        }
        self.router.endpoint().address_lookup().unwrap().add(lookup);
        let peers = ticket.peers.iter().map(|p| p.id).collect();
        let mut room = self.gossip.subscribe(ticket.topic, peers).await.unwrap();
        timeout(PATIENCE, room.joined()).await.unwrap().unwrap();
        room
    }
}

async fn bind(secret: SecretKey, port: u16) -> Endpoint {
    // The port may take a moment to come free after an earlier peer
    timeout(PATIENCE, async {
        loop {
            let endpoint = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
                .unwrap()
                .secret_key(secret.clone())
                .bind()
                .await;
            if let Ok(endpoint) = endpoint {
                return endpoint;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the port never came free")
}

fn free_port() -> u16 {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn rejoins_when_the_only_contact_comes_back() {
    let (secret, port) = (SecretKey::generate(), free_port());
    let (topic, key) = (TopicId::from_bytes(rand::random()), RoomKey::generate());

    // Refuses gossip, so the first dial fails right away
    let peer = RawPeer::start(secret.clone(), port, false).await;
    let mut bob = Client::start("bob", TIMING).await;
    bob.join(&peer.ticket(topic, &key)).await;
    sleep(Duration::from_secs(2)).await;
    peer.router.shutdown().await.unwrap();
    drop(peer);

    // Knows nothing about bob, so bob has to be the one who connects
    let peer = RawPeer::start(secret, port, true).await;
    let _room = peer.gossip.subscribe(topic, vec![]).await.unwrap();
    bob.wait_for(|e| matches!(e, Event::NeighborUp { .. }).then_some(()))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn member_who_vanishes_times_out() {
    let (secret, port) = (SecretKey::generate(), free_port());
    let (topic, key) = (TopicId::from_bytes(rand::random()), RoomKey::generate());
    let peer = RawPeer::start(secret, port, true).await;
    let mut room = peer.gossip.subscribe(topic, vec![]).await.unwrap();

    let mut bob = Client::start("bob", TIMING).await;
    bob.join(&peer.ticket(topic, &key)).await;
    room.joined().await.unwrap();
    peer.say_hello(&mut room, topic, &key).await;
    let id = peer.secret.public();
    bob.wait_for_member(id).await;

    // Silent for longer than the timeout, but still connected
    let early = timeout(Duration::from_secs(5), async {
        bob.wait_for(|e| matches!(e, Event::MemberTimedOut { .. }).then_some(()))
            .await;
    });
    assert!(early.await.is_err(), "a connected member timed out");

    peer.router.shutdown().await.unwrap();
    let gone = bob
        .wait_for(|e| match e {
            Event::MemberTimedOut { id, .. } => Some(id),
            Event::MemberLeft { .. } => panic!("they never said goodbye"),
            _ => None,
        })
        .await;
    assert_eq!(gone, id);
}

#[tokio::test(flavor = "multi_thread")]
async fn newcomer_sees_everyone_in_a_room_bigger_than_the_neighborhood() {
    // Gossip connects each member to about 5 others
    const SETTLED: usize = 11;
    // Too slow a heartbeat to help: this is about the introductions
    let timing = Timing {
        heartbeat: Duration::from_mins(10),
        member_timeout: Duration::from_mins(30),
        ..TIMING
    };
    let mut clients = vec![Client::start("0", timing).await];
    let room = clients[0].create_room().await;
    let ticket = clients[0].invite(room).await;
    for i in 1..SETTLED {
        let mut client = Client::start(&i.to_string(), timing).await;
        client.join(&ticket).await;
        clients.push(client);
    }
    // Let the introductions among these end before the newcomer arrives
    sleep(Duration::from_secs(3)).await;

    let mut newcomer = Client::start("new", timing).await;
    newcomer.join(&ticket).await;
    let mut missing: HashSet<EndpointId> = clients.iter().map(|c| c.id).collect();
    newcomer
        .wait_for(|e| {
            if let Event::Member { id, .. } = e {
                missing.remove(&id);
            }
            missing.is_empty().then_some(())
        })
        .await;
    for client in &mut clients {
        client.wait_for_member(newcomer.id).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_works_after_its_creator_leaves() {
    let mut ada = Client::start("ada", TIMING).await;
    let mut bob = Client::start("bob", TIMING).await;
    let room = ada.create_room().await;
    let ticket = ada.invite(room).await;
    bob.join(&ticket).await;
    ada.wait_for_member(bob.id).await;

    let ticket = ada.invite(room).await;
    let contacts: Vec<EndpointId> = ticket
        .parse::<Ticket>()
        .unwrap()
        .peers
        .iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(contacts, [ada.id, bob.id]);

    ada.send(Command::Leave { room }).await;
    let left = ada.id;
    bob.wait_for(|e| matches!(e, Event::MemberLeft { id, .. } if id == left).then_some(()))
        .await;

    let mut cy = Client::start("cy", TIMING).await;
    cy.join(&ticket).await;
    cy.wait_for_member(bob.id).await;
}

/// Ada founds a room, and the others join it
async fn room_of_three() -> (Client, Client, Client, RoomId, String) {
    let mut ada = Client::start("ada", TIMING).await;
    let mut bob = Client::start("bob", TIMING).await;
    let mut cy = Client::start("cy", TIMING).await;
    let room = ada.create_room().await;
    let ticket = ada.invite(room).await;
    bob.join(&ticket).await;
    cy.join(&ticket).await;
    let ids = [ada.id, bob.id, cy.id];
    for client in [&mut ada, &mut bob, &mut cy] {
        client.wait_for_members(ids).await;
    }
    (ada, bob, cy, room, ticket)
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_agrees_on_the_subject() {
    let mut ada = Client::start("ada", TIMING).await;
    let mut bob = Client::start("bob", TIMING).await;
    let room = ada.create_room().await;
    let ticket = ada.invite(room).await;
    bob.join(&ticket).await;
    ada.wait_for_member(bob.id).await;

    let set = |text: &str| Command::SetSubject {
        room,
        text: text.to_owned(),
    };
    ada.send(set("first")).await;
    ada.wait_for_subject("first").await;
    bob.wait_for_subject("first").await;
    // Anyone can change it, and control characters can't break the layout
    bob.send(set("second\nline")).await;
    ada.wait_for_subject("second line").await;

    // Someone who joins later learns it from history, and it survives a restart
    let mut cy = Client::start("cy", TIMING).await;
    cy.join(&ticket).await;
    cy.wait_for_subject("second line").await;
    let mut ada = Client::start_in(ada.quit().await, "ada", TIMING).await;
    ada.wait_for_subject("second line").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kicked_member_leaves_and_can_return() {
    let (mut ada, mut bob, mut cy, room, ticket) = room_of_three().await;
    let id = bob.id;
    ada.send(Command::Kick {
        room,
        id,
        reason: "spam".to_owned(),
    })
    .await;
    assert!(!bob.wait_for_removal().await);
    for member in [&mut ada, &mut cy] {
        let reason = member
            .wait_for(|e| match e {
                Event::Kicked {
                    id: kicked, reason, ..
                } if kicked == id => Some(reason),
                _ => None,
            })
            .await;
        assert_eq!(reason, "spam");
    }

    bob.join(&ticket).await;
    cy.wait_for_member(id).await;
    bob.expect_none(|e| matches!(e, Event::Removed { .. }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_founder_can_kick_or_ban() {
    let (_ada, mut bob, mut cy, room, ticket) = room_of_three().await;
    bob.wait_for(|e| matches!(e, Event::Founder { .. }).then_some(()))
        .await;
    bob.send(Command::Ban {
        room,
        id: cy.id,
        reason: String::new(),
    })
    .await;
    assert!(bob.wait_for_error().await.contains("founder"));

    // A modified client that skips that check
    let ticket: Ticket = ticket.parse().unwrap();
    let raw = RawPeer::start(SecretKey::generate(), 0, true).await;
    let mut gossip = raw.join(&ticket).await;
    let (proof, target, reason) = (FounderProof::generate(), cy.id, String::new());
    let ban = Payload::Ban {
        proof,
        target,
        reason,
    };
    raw.post(&mut gossip, room, &ticket.key, ban).await;
    cy.expect_none(|e| matches!(e, Event::Removed { .. } | Event::Banned { .. }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn banned_member_is_kept_out_until_unbanned() {
    let (mut ada, mut bob, mut cy, room, ticket) = room_of_three().await;
    let id = bob.id;
    ada.send(Command::Ban {
        room,
        id,
        reason: String::new(),
    })
    .await;
    assert!(bob.wait_for_removal().await);
    cy.wait_for(|e| matches!(e, Event::Banned { id: banned, .. } if banned == id).then_some(()))
        .await;

    // The old invite still opens the room, but the ban is in its history
    bob.join(&ticket).await;
    assert!(bob.wait_for_removal().await);

    // Members remember it after a restart
    let mut cy = Client::start_in(cy.quit().await, "cy", TIMING).await;
    cy.wait_for(|e| matches!(e, Event::Banned { id: banned, .. } if banned == id).then_some(()))
        .await;

    ada.send(Command::Unban { room, id }).await;
    cy.wait_for(|e| matches!(e, Event::Unbanned { .. }).then_some(()))
        .await;
    bob.join(&ticket).await;
    cy.wait_for_member(id).await;
    bob.say(room, "back again").await;
    cy.wait_for_text("back again").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_ignore_a_banned_client_that_refuses_to_leave() {
    let mut ada = Client::start("ada", TIMING).await;
    let room = ada.create_room().await;
    let ticket: Ticket = ada.invite(room).await.parse().unwrap();
    let raw = RawPeer::start(SecretKey::generate(), 0, true).await;
    let mut gossip = raw.join(&ticket).await;
    raw.say_hello(&mut gossip, room, &ticket.key).await;
    let id = raw.secret.public();
    ada.wait_for_member(id).await;

    let chat = |text: &str| Payload::Chat {
        text: text.to_owned(),
        mentions: vec![],
    };
    raw.post(&mut gossip, room, &ticket.key, chat("before"))
        .await;
    ada.wait_for_text("before").await;
    ada.send(Command::Ban {
        room,
        id,
        reason: String::new(),
    })
    .await;
    ada.wait_for(|e| matches!(e, Event::Banned { .. }).then_some(()))
        .await;
    raw.say_hello(&mut gossip, room, &ticket.key).await;
    raw.post(&mut gossip, room, &ticket.key, chat("after"))
        .await;
    ada.expect_none(|e| matches!(e, Event::Member { .. } | Event::Message { .. }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_messages_reach_only_the_other_person() {
    let (mut ada, mut bob, mut cy, room, _) = room_of_three().await;
    ada.direct(bob.id, "psst").await;
    let private = ada.wait_for_text("psst").await;
    assert_ne!(private, room);
    let (from, requested) = bob
        .wait_for(|e| match e {
            Event::RoomOpened {
                direct, requested, ..
            } => Some((direct, requested)),
            _ => None,
        })
        .await;
    assert_eq!((from, requested), (Some(ada.id), false));
    assert_eq!(bob.wait_for_text("psst").await, private);
    bob.say(private, "what").await;
    ada.wait_for_text("what").await;
    cy.expect_none(|e| matches!(e, Event::RoomOpened { .. } | Event::Message { .. }))
        .await;

    // There is no invite to a private conversation
    ada.send(Command::Invite { room: private }).await;
    ada.wait_for_error().await;

    // Closing it stays closed until there is something new
    bob.send(Command::Leave { room: private }).await;
    bob.wait_for(|e| matches!(e, Event::RoomClosed(_)).then_some(()))
        .await;
    bob.expect_none(|e| matches!(e, Event::RoomOpened { .. }))
        .await;
    ada.say(private, "still there?").await;
    bob.wait_for_text("still there?").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_message_waits_for_someone_offline() {
    let (mut ada, bob, _cy, _, _) = room_of_three().await;
    let id = bob.id;
    let bobs_data = bob.quit().await;
    ada.wait_for(|e| matches!(e, Event::MemberLeft { id: left, .. } if left == id).then_some(()))
        .await;
    ada.direct(id, "read this later").await;
    ada.wait_for_text("read this later").await;
    let mut bob = Client::start_in(bobs_data, "bob", TIMING).await;
    bob.wait_for_text("read this later").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_cannot_start_a_conversation() {
    let mut ada = Client::start("ada", TIMING).await;
    let room = ada.create_room().await;
    let ticket: Ticket = ada.invite(room).await.parse().unwrap();
    let stranger = RawPeer::start(SecretKey::generate(), 0, true).await;
    let connection = stranger
        .router
        .endpoint()
        .connect(ticket.peers[0].clone(), KNOCK_ALPN)
        .await
        .unwrap();
    connection.closed().await;
    ada.expect_none(|e| matches!(e, Event::RoomOpened { .. }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sender_remembers_undelivered_messages_after_a_restart() {
    let mut ada = Client::start("ada", TIMING).await;
    let room = ada.create_room().await;
    let ticket: Ticket = ada.invite(room).await.parse().unwrap();
    let (secret, port) = (SecretKey::generate(), free_port());
    let raw = RawPeer::start(secret.clone(), port, true).await;
    let mut gossip = raw.join(&ticket).await;
    raw.say_hello(&mut gossip, room, &ticket.key).await;
    let id = secret.public();
    ada.wait_for_member(id).await;
    raw.router.shutdown().await.unwrap();
    drop((raw, gossip));

    ada.direct(id, "hello?").await;
    ada.wait_for_text("hello?").await;
    let ada = Client::start_in(ada.quit().await, "ada", TIMING).await;

    // Back at the same address, listening for nothing but knocks
    let endpoint = bind(secret, port).await;
    endpoint.set_alpns(vec![KNOCK_ALPN.to_vec()]);
    let knocked = timeout(PATIENCE, async {
        loop {
            let incoming = endpoint.accept().await.expect("the endpoint closed");
            if let Ok(connection) = incoming.await {
                return connection.remote_id();
            }
        }
    })
    .await
    .expect("nobody knocked");
    assert_eq!(knocked, ada.id);
}
