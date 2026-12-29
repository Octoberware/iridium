pub mod identity;

use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result};
use iridium_protocol::messages;
use iridium_protocol::{EndpointId, MessageId, RoomId, RoomKey};
use iroh::EndpointAddr;
use rusqlite::{Connection, OptionalExtension, params};

const MIGRATIONS: &[&str] = &[
    // 1: initial schema
    "
    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE rooms (
        topic          BLOB PRIMARY KEY,
        name           TEXT NOT NULL,
        key            BLOB NOT NULL,
        -- postcard Vec<EndpointAddr>: peers from the invite we joined with
        peers          BLOB NOT NULL,
        joined_at      INTEGER NOT NULL,
        -- /clear: hide messages sent at or before this time (ms)
        cleared_before INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE members (
        room      BLOB NOT NULL REFERENCES rooms(topic) ON DELETE CASCADE,
        id        BLOB NOT NULL,
        name      TEXT,
        last_seen INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (room, id)
    );
    CREATE TABLE messages (
        room     BLOB NOT NULL REFERENCES rooms(topic) ON DELETE CASCADE,
        id       BLOB NOT NULL,
        author   BLOB NOT NULL,
        sent_at  INTEGER NOT NULL,
        action   INTEGER NOT NULL,
        text     TEXT NOT NULL,
        -- postcard Vec<EndpointId>
        mentions BLOB NOT NULL,
        PRIMARY KEY (room, id)
    );
    CREATE INDEX messages_by_time ON messages (room, sent_at);
    ",
];

const NICKNAME: &str = "nickname";

/// A chat message or `/me` action, as stored and as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: MessageId,
    pub from: EndpointId,
    pub text: String,
    /// Members the sender @-mentioned
    pub mentions: Vec<EndpointId>,
    /// A `/me` action
    pub action: bool,
    pub sent_at: SystemTime,
}

/// A room the user has joined with what is needed to join it again
#[derive(Debug, Clone)]
pub struct SavedRoom {
    pub topic: RoomId,
    pub name: String,
    pub key: RoomKey,
    /// Bootstrap peers from the invite the user joined with
    pub peers: Vec<EndpointAddr>,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed) the database at `path`
    ///
    /// # Errors
    ///
    /// If the database cannot be opened or migrated
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        // WAL keeps writes from the network worker from blocking reads
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    /// A throwaway database, used when the real one cannot be opened
    ///
    /// # Errors
    ///
    /// If `SQLite` cannot create the database
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        for (next, sql) in (1_i64..).zip(MIGRATIONS) {
            if next <= version {
                continue;
            }
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(sql)
                .with_context(|| format!("migrating database to version {next}"))?;
            tx.pragma_update(None, "user_version", next)?;
            tx.commit()?;
        }
        Ok(())
    }

    //
    // Profile
    //

    /// The display name the user last chose
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn nickname(&self) -> Result<Option<String>> {
        self.setting(NICKNAME)
    }

    /// Remember the display name the user chose
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn set_nickname(&self, name: &str) -> Result<()> {
        self.set_setting(NICKNAME, name)
    }

    fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    //
    // Rooms
    //

    /// Rooms to rejoin on start, in the order they were joined.
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn rooms(&self) -> Result<Vec<SavedRoom>> {
        let mut stmt = self
            .conn
            .prepare("SELECT topic, name, key, peers FROM rooms ORDER BY joined_at, rowid")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, [u8; 32]>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        let mut rooms = Vec::new();
        for row in rows {
            let (topic, name, key, peers) = row?;
            let room = (|| -> Result<SavedRoom> {
                Ok(SavedRoom {
                    topic: RoomId::from_bytes(topic),
                    name: name.clone(),
                    key: postcard::from_bytes(&key)?,
                    peers: postcard::from_bytes(&peers)?,
                })
            })();
            match room {
                Ok(room) => rooms.push(room),
                Err(e) => tracing::warn!("skipping unreadable saved room {name:?}: {e:#}"),
            }
        }
        Ok(rooms)
    }

    /// Remember a room, or update it if it is already saved
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn save_room(&self, room: &SavedRoom) -> Result<()> {
        self.conn.execute(
            "INSERT INTO rooms (topic, name, key, peers, joined_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (topic) DO UPDATE SET
                name = excluded.name, key = excluded.key, peers = excluded.peers",
            params![
                room.topic.as_bytes(),
                room.name,
                postcard::to_stdvec(&room.key)?,
                postcard::to_stdvec(&room.peers)?,
                sql_ms(messages::now_ms()),
            ],
        )?;
        Ok(())
    }

    /// Forget a room, with its members and messages.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn delete_room(&self, room: &RoomId) -> Result<()> {
        self.conn
            .execute("DELETE FROM rooms WHERE topic = ?1", [room.as_bytes()])?;
        Ok(())
    }

    //
    // Members
    //

    /// Remember a member's display name.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn set_name(&self, room: &RoomId, id: &EndpointId, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO members (room, id, name) VALUES (?1, ?2, ?3)
             ON CONFLICT (room, id) DO UPDATE SET name = excluded.name",
            params![room.as_bytes(), id.as_bytes(), name],
        )?;
        Ok(())
    }

    /// Note that we were directly connected to a member just now, so they
    /// can be tried first when rejoining.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn touch_peer(&self, room: &RoomId, id: &EndpointId) -> Result<()> {
        self.conn.execute(
            "INSERT INTO members (room, id, last_seen) VALUES (?1, ?2, ?3)
             ON CONFLICT (room, id) DO UPDATE SET last_seen = excluded.last_seen",
            params![room.as_bytes(), id.as_bytes(), sql_ms(messages::now_ms())],
        )?;
        Ok(())
    }

    /// Every display name we know for the room's members.
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn names(&self, room: &RoomId) -> Result<Vec<(EndpointId, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name FROM members WHERE room = ?1 AND name IS NOT NULL ORDER BY name",
        )?;
        let rows = stmt.query_map([room.as_bytes()], |row| {
            Ok((row.get::<_, [u8; 32]>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut names = Vec::new();
        for row in rows {
            let (id, name) = row?;
            if let Ok(id) = EndpointId::from_bytes(&id) {
                names.push((id, name));
            }
        }
        Ok(names)
    }

    /// Members we were most recently connected to, newest first.
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn recent_peers(&self, room: &RoomId, limit: usize) -> Result<Vec<EndpointId>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM members WHERE room = ?1 AND last_seen > 0
             ORDER BY last_seen DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![room.as_bytes(), sql_count(limit)], |row| {
            row.get::<_, [u8; 32]>(0)
        })?;
        let mut peers = Vec::new();
        for row in rows {
            if let Ok(id) = EndpointId::from_bytes(&row?) {
                peers.push(id);
            }
        }
        Ok(peers)
    }

    // ---- messages ------------------------------------------------------

    /// Add a message. Returns `false` if it was already stored, or if it is
    /// from before the room was last cleared, or the room isn't saved.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn insert_message(&self, room: &RoomId, message: &ChatMessage) -> Result<bool> {
        let sent_at = sql_ms(to_ms(message.sent_at));
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO messages (room, id, author, sent_at, action, text, mentions)
             SELECT topic, ?2, ?3, ?4, ?5, ?6, ?7 FROM rooms
             WHERE topic = ?1 AND cleared_before < ?4",
            params![
                room.as_bytes(),
                message.id.as_bytes(),
                message.from.as_bytes(),
                sent_at,
                message.action,
                message.text,
                postcard::to_stdvec(&message.mentions)?,
            ],
        )?;
        Ok(inserted > 0)
    }

    /// The latest `limit` messages, oldest first.
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn recent_messages(&self, room: &RoomId, limit: usize) -> Result<Vec<ChatMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, author, sent_at, action, text, mentions FROM (
                SELECT rowid, * FROM messages WHERE room = ?1
                ORDER BY sent_at DESC, rowid DESC LIMIT ?2
             ) ORDER BY sent_at, rowid",
        )?;
        let rows = stmt.query_map(params![room.as_bytes(), sql_count(limit)], |row| {
            Ok((
                row.get::<_, [u8; 16]>(0)?,
                row.get::<_, [u8; 32]>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Vec<u8>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, author, sent_at, action, text, mentions) = row?;
            let Ok(from) = EndpointId::from_bytes(&author) else {
                continue;
            };
            out.push(ChatMessage {
                id: MessageId::from_bytes(id),
                from,
                text,
                mentions: postcard::from_bytes(&mentions).unwrap_or_default(),
                action,
                sent_at: messages::system_time(u64::try_from(sent_at).unwrap_or_default()),
            });
        }
        Ok(out)
    }

    /// `/clear`: delete the room's messages on this device, and ignore any
    /// copies sent at or before `before` that history sync brings back
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn clear_messages(&self, room: &RoomId, before: SystemTime) -> Result<()> {
        let before = sql_ms(to_ms(before));
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE rooms SET cleared_before = MAX(cleared_before, ?2) WHERE topic = ?1",
            params![room.as_bytes(), before],
        )?;
        tx.execute(
            "DELETE FROM messages WHERE room = ?1 AND sent_at <= ?2",
            params![room.as_bytes(), before],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn to_ms(time: SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

/// `SQLite` integers are signed; times past the year 292 million saturate
fn sql_ms(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

fn sql_count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}
