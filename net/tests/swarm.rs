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
use iridium_protocol::{EndpointId, Envelope, Payload, RoomId, RoomKey, Ticket, messages};
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use iroh_gossip::api::GossipTopic;
use iroh_gossip::{ALPN, Gossip, TopicId};
use tokio::time::{sleep, timeout};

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
    _data: tempfile::TempDir,
}

impl Client {
    async fn start(name: &str, timing: Timing) -> Self {
        let data = tempfile::tempdir().unwrap();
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
            _data: data,
        };
        client.id = client
            .wait_for(|e| match e {
                Event::Started { id } => Some(id),
                _ => None,
            })
            .await;
        client
    }

    async fn send(&mut self, command: Command) {
        self.commands.send(command).await.unwrap();
    }

    async fn wait_for<T>(&mut self, mut pick: impl FnMut(Event) -> Option<T>) -> T {
        timeout(PATIENCE, async {
            loop {
                let event = self.events.next().await.expect("the worker stopped");
                if let Some(found) = pick(event) {
                    return found;
                }
            }
        })
        .await
        .expect("nothing matched in time")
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
        // The port may take a moment to come free after an earlier peer
        let endpoint = timeout(PATIENCE, async {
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
        .expect("the port never came free");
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
        let hello = Envelope::fresh(Payload::Hello { name });
        let hello = messages::encode(&self.secret, key, &topic, &hello).unwrap();
        room.broadcast(hello).await.unwrap();
    }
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
