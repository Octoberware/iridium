//! Letting someone know we wrote to them privately.
//!
//! Both sides can work out a private conversation's room by themselves, but
//! the other one has no reason to open it until something was said. So we
//! "knock": connect to them once with our own ALPN. The connection carries no
//! data, because it already proves who we are, and that is all they need. If
//! we share a room with them they open the conversation, connect to us, and
//! history sync brings them what we wrote.

use std::time::Duration;

use iridium_protocol::{EndpointId, RoomId};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

use crate::{Notice, SharedStore, Timing, jitter, with_store};

pub const ALPN: &[u8] = b"iridium/knock/1";

/// How long to wait for the other side to answer
const KNOCK_TIMEOUT: Duration = Duration::from_secs(15);

/// Receives knocks and passes on who they are from
#[derive(Debug, Clone)]
pub struct Door(pub mpsc::Sender<Notice>);

impl ProtocolHandler for Door {
    fn accept(
        &self,
        connection: Connection,
    ) -> impl Future<Output = Result<(), AcceptError>> + Send {
        // Dropping one when we are swamped is fine; they will knock again.
        let _ = self.0.try_send(Notice::Knock(connection.remote_id()));
        connection.close(0_u8.into(), b"");
        std::future::ready(Ok(()))
    }
}

/// Knocks for as long as the other person may be missing something we wrote
pub struct Knocker {
    pub room: RoomId,
    pub peer: EndpointId,
    pub endpoint: Endpoint,
    pub store: SharedStore,
    /// Set when we write something while they aren't connected
    pub undelivered: watch::Sender<bool>,
    /// Whether they are connected to us in this conversation
    pub connected: watch::Receiver<bool>,
    pub timing: Timing,
}

impl Knocker {
    pub async fn run(mut self) {
        let mut undelivered = self.undelivered.subscribe();
        let mut wait = self.timing.redial_first;
        loop {
            if undelivered.wait_for(|waiting| *waiting).await.is_err() {
                return;
            }
            if *self.connected.borrow() {
                // Connecting also starts a history sync, so they have it now.
                with_store(&self.store, |s| s.set_undelivered(&self.room, false));
                self.undelivered.send_replace(false);
                wait = self.timing.redial_first;
                continue;
            }
            self.knock().await;
            match timeout(jitter(wait), self.connected.wait_for(|up| *up)).await {
                Ok(Ok(_)) => {}
                Ok(Err(_)) => return,
                Err(_) => wait = wait.saturating_mul(2).min(self.timing.redial_max),
            }
        }
    }

    async fn knock(&self) {
        let peer = self.peer.fmt_short();
        let knock = async {
            let connection = self.endpoint.connect(self.peer, ALPN).await?;
            // They close it once they have seen who we are.
            connection.closed().await;
            anyhow::Ok(())
        };
        match timeout(KNOCK_TIMEOUT, knock).await {
            Ok(Ok(())) => tracing::debug!(%peer, "knocked"),
            Ok(Err(e)) => tracing::debug!(%peer, "could not knock: {e:#}"),
            Err(_) => tracing::debug!(%peer, "knock timed out"),
        }
    }
}
