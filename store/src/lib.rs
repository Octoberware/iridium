pub mod identity;

use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result};
use iridium_protocol::messages;
use iridium_protocol::{EndpointId, FounderProof, MessageId, RoomId, RoomKey};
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
    // 2: private conversations, subject lines, founders and bans
    "
    -- The other person, if this is a private conversation
    ALTER TABLE rooms ADD COLUMN peer BLOB;
    -- We wrote something while they weren't connected
    ALTER TABLE rooms ADD COLUMN undelivered INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE rooms ADD COLUMN founder BLOB;
    ALTER TABLE rooms ADD COLUMN founder_proof BLOB;
    ALTER TABLE rooms ADD COLUMN subject TEXT NOT NULL DEFAULT '';
    ALTER TABLE rooms ADD COLUMN subject_by BLOB;
    ALTER TABLE rooms ADD COLUMN subject_at INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE bans (
        room     BLOB NOT NULL REFERENCES rooms(topic) ON DELETE CASCADE,
        id       BLOB NOT NULL,
        -- 0 once unbanned, so an older ban can't come back
        banned   INTEGER NOT NULL,
        ruled_at INTEGER NOT NULL,
        PRIMARY KEY (room, id)
    );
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

/// A room's subject line, which IRC calls its topic
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// Empty if it was cleared
    pub text: String,
    pub by: EndpointId,
    pub set_at_ms: u64,
}

/// A room the user has joined with what is needed to join it again
#[derive(Debug, Clone)]
pub struct SavedRoom {
    pub topic: RoomId,
    pub name: String,
    pub key: RoomKey,
    /// Bootstrap peers from the invite the user joined with
    pub peers: Vec<EndpointAddr>,
    /// The other person, if this is a private conversation
    pub direct: Option<EndpointId>,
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
            .prepare("SELECT topic, name, key, peers, peer FROM rooms ORDER BY joined_at, rowid")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, [u8; 32]>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, Option<[u8; 32]>>(4)?,
            ))
        })?;
        let mut rooms = Vec::new();
        for row in rows {
            let (topic, name, key, peers, direct) = row?;
            let room = (|| -> Result<SavedRoom> {
                Ok(SavedRoom {
                    topic: RoomId::from_bytes(topic),
                    name: name.clone(),
                    key: postcard::from_bytes(&key)?,
                    peers: postcard::from_bytes(&peers)?,
                    direct: direct.map(|id| EndpointId::from_bytes(&id)).transpose()?,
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
            "INSERT INTO rooms (topic, name, key, peers, joined_at, peer)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (topic) DO UPDATE SET
                name = excluded.name, key = excluded.key, peers = excluded.peers",
            params![
                room.topic.as_bytes(),
                room.name,
                postcard::to_stdvec(&room.key)?,
                postcard::to_stdvec(&room.peers)?,
                sql_ms(messages::now_ms()),
                room.direct.as_ref().map(EndpointId::as_bytes),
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

    /// Whether we wrote something in a private conversation that the other
    /// person may not have received
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn undelivered(&self, room: &RoomId) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT undelivered FROM rooms WHERE topic = ?1",
                [room.as_bytes()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn set_undelivered(&self, room: &RoomId, undelivered: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE rooms SET undelivered = ?2 WHERE topic = ?1",
            params![room.as_bytes(), undelivered],
        )?;
        Ok(())
    }

    //
    // Subject line
    //

    /// The latest subject line, including one that was cleared
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn subject(&self, room: &RoomId) -> Result<Option<Subject>> {
        let row = self
            .conn
            .query_row(
                "SELECT subject, subject_by, subject_at FROM rooms
                 WHERE topic = ?1 AND subject_by IS NOT NULL",
                [room.as_bytes()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, [u8; 32]>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(text, by, at)| {
            Ok(Subject {
                text,
                by: EndpointId::from_bytes(&by)?,
                set_at_ms: u64::try_from(at).unwrap_or_default(),
            })
        })
        .transpose()
    }

    /// Set the subject line, unless we have a later one. If two were set in
    /// the same millisecond, the author's key decides, so every member picks
    /// the same one. Returns whether it was set.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn set_subject(&self, room: &RoomId, subject: &Subject) -> Result<bool> {
        let updated = self.conn.execute(
            "UPDATE rooms SET subject = ?2, subject_by = ?3, subject_at = ?4
             WHERE topic = ?1 AND (subject_by IS NULL OR subject_at < ?4
                OR (subject_at = ?4 AND subject_by < ?3))",
            params![
                room.as_bytes(),
                subject.text,
                subject.by.as_bytes(),
                sql_ms(subject.set_at_ms),
            ],
        )?;
        Ok(updated > 0)
    }

    //
    // Founder and bans
    //

    /// Who founded the room, if we have seen proof
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn founder(&self, room: &RoomId) -> Result<Option<(EndpointId, FounderProof)>> {
        let row = self
            .conn
            .query_row(
                "SELECT founder, founder_proof FROM rooms
                 WHERE topic = ?1 AND founder IS NOT NULL AND founder_proof IS NOT NULL",
                [room.as_bytes()],
                |row| Ok((row.get::<_, [u8; 32]>(0)?, row.get::<_, [u8; 32]>(1)?)),
            )
            .optional()?;
        row.map(|(id, proof)| {
            Ok((
                EndpointId::from_bytes(&id)?,
                FounderProof::from_bytes(proof),
            ))
        })
        .transpose()
    }

    /// Remember who founded the room. Returns whether that was news. The
    /// caller must have checked the proof.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn set_founder(
        &self,
        room: &RoomId,
        id: &EndpointId,
        proof: &FounderProof,
    ) -> Result<bool> {
        let updated = self.conn.execute(
            "UPDATE rooms SET founder = ?2, founder_proof = ?3
             WHERE topic = ?1 AND founder IS NULL",
            params![room.as_bytes(), id.as_bytes(), proof.as_bytes()],
        )?;
        Ok(updated > 0)
    }

    /// Ban or unban someone, unless we have a later ruling about them.
    /// Returns whether it was recorded.
    ///
    /// # Errors
    ///
    /// If the database cannot be written to
    pub fn rule(
        &self,
        room: &RoomId,
        id: &EndpointId,
        banned: bool,
        ruled_at_ms: u64,
    ) -> Result<bool> {
        let updated = self.conn.execute(
            "INSERT INTO bans (room, id, banned, ruled_at)
             SELECT topic, ?2, ?3, ?4 FROM rooms WHERE topic = ?1
             ON CONFLICT (room, id) DO UPDATE SET
                banned = excluded.banned, ruled_at = excluded.ruled_at
             WHERE excluded.ruled_at > ruled_at",
            params![room.as_bytes(), id.as_bytes(), banned, sql_ms(ruled_at_ms)],
        )?;
        Ok(updated > 0)
    }

    /// When someone was last banned or unbanned
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn ruled_at_ms(&self, room: &RoomId, id: &EndpointId) -> Result<Option<u64>> {
        let at: Option<i64> = self
            .conn
            .query_row(
                "SELECT ruled_at FROM bans WHERE room = ?1 AND id = ?2",
                params![room.as_bytes(), id.as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(at.and_then(|at| u64::try_from(at).ok()))
    }

    /// Everyone who is banned from the room now
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn bans(&self, room: &RoomId) -> Result<Vec<EndpointId>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM bans WHERE room = ?1 AND banned ORDER BY ruled_at")?;
        let rows = stmt.query_map([room.as_bytes()], |row| row.get::<_, [u8; 32]>(0))?;
        let mut bans = Vec::new();
        for row in rows {
            if let Ok(id) = EndpointId::from_bytes(&row?) {
                bans.push(id);
            }
        }
        Ok(bans)
    }

    /// # Errors
    ///
    /// If the database cannot be read
    pub fn is_banned(&self, room: &RoomId, id: &EndpointId) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM bans WHERE room = ?1 AND id = ?2 AND banned",
                params![room.as_bytes(), id.as_bytes()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    //
    // Members
    //

    /// The name of someone we share a room with. `None` if we don't, or if
    /// they are banned from every room we do share.
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn acquaintance(&self, id: &EndpointId) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT m.name FROM members m JOIN rooms r ON r.topic = m.room
                 WHERE m.id = ?1 AND m.name IS NOT NULL AND r.peer IS NULL
                    AND NOT EXISTS (
                        SELECT 1 FROM bans b WHERE b.room = m.room AND b.id = m.id AND b.banned
                    )
                 LIMIT 1",
                [id.as_bytes()],
                |row| row.get(0),
            )
            .optional()?)
    }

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

    /// Members we were most recently connected to, newest first, without
    /// anyone who is banned.
    ///
    /// # Errors
    ///
    /// If the database cannot be read
    pub fn recent_peers(&self, room: &RoomId, limit: usize) -> Result<Vec<EndpointId>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM members WHERE room = ?1 AND last_seen > 0
                AND id NOT IN (SELECT id FROM bans WHERE room = ?1 AND banned)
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

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    fn id() -> EndpointId {
        SecretKey::generate().public()
    }

    fn store_with_room(direct: Option<EndpointId>) -> (Store, RoomId) {
        let store = Store::memory().unwrap();
        let topic = FounderProof::generate().room_id(&id());
        store
            .save_room(&SavedRoom {
                topic,
                name: "test".into(),
                key: RoomKey::generate(),
                peers: vec![],
                direct,
            })
            .unwrap();
        (store, topic)
    }

    #[test]
    fn upgrades_a_database_from_before_these_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        let (topic, key) = ([7_u8; 32], RoomKey::generate());
        conn.execute(
            "INSERT INTO rooms (topic, name, key, peers, joined_at) VALUES (?1, 'old', ?2, ?3, 1)",
            params![
                topic,
                postcard::to_stdvec(&key).unwrap(),
                postcard::to_stdvec(&Vec::<EndpointAddr>::new()).unwrap(),
            ],
        )
        .unwrap();

        let store = Store::init(conn).unwrap();
        let rooms = store.rooms().unwrap();
        assert_eq!(rooms.len(), 1);
        assert_eq!((rooms[0].name.as_str(), rooms[0].direct), ("old", None));
        let room = RoomId::from_bytes(topic);
        assert_eq!(store.subject(&room).unwrap(), None);
        assert_eq!(store.founder(&room).unwrap(), None);
    }

    #[test]
    fn the_latest_subject_wins_in_any_order() {
        let (mut low, mut high) = (id(), id());
        if low.as_bytes() > high.as_bytes() {
            std::mem::swap(&mut low, &mut high);
        }
        let subject = |text: &str, by, set_at_ms| Subject {
            text: text.into(),
            by,
            set_at_ms,
        };
        let old = subject("old", high, 1);
        let (tied, winner) = (subject("tied", low, 2), subject("winner", high, 2));
        for order in [[&old, &tied, &winner], [&winner, &tied, &old]] {
            let (store, room) = store_with_room(None);
            for s in order {
                store.set_subject(&room, s).unwrap();
            }
            assert_eq!(store.subject(&room).unwrap(), Some(winner.clone()));
        }
    }

    #[test]
    fn an_old_ban_does_not_undo_an_unban() {
        let ((store, room), bob) = (store_with_room(None), id());
        assert!(store.rule(&room, &bob, true, 10).unwrap());
        assert!(store.is_banned(&room, &bob).unwrap());
        assert!(store.rule(&room, &bob, false, 20).unwrap());
        assert!(!store.rule(&room, &bob, true, 10).unwrap());
        assert!(!store.is_banned(&room, &bob).unwrap());
        assert_eq!(store.bans(&room).unwrap(), []);
    }

    #[test]
    fn banned_members_are_not_acquaintances_or_contacts() {
        let ((store, room), bob) = (store_with_room(None), id());
        assert_eq!(store.acquaintance(&bob).unwrap(), None);
        store.set_name(&room, &bob, "bob").unwrap();
        store.touch_peer(&room, &bob).unwrap();
        assert_eq!(store.acquaintance(&bob).unwrap(), Some("bob".into()));
        assert_eq!(store.recent_peers(&room, 8).unwrap(), [bob]);
        store.rule(&room, &bob, true, 10).unwrap();
        assert_eq!(store.acquaintance(&bob).unwrap(), None);
        assert_eq!(store.recent_peers(&room, 8).unwrap(), []);
    }

    #[test]
    fn a_conversation_alone_does_not_make_an_acquaintance() {
        let bob = id();
        let (store, room) = store_with_room(Some(bob));
        store.set_name(&room, &bob, "bob").unwrap();
        assert_eq!(store.rooms().unwrap()[0].direct, Some(bob));
        assert_eq!(store.acquaintance(&bob).unwrap(), None);
    }
}
