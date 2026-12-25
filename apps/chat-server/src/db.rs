use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::{
    password_hash::{
        rand_core::{OsRng, RngCore},
        PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
    },
    Argon2,
};
use chat_protocol::{
    extract_mentions, normalize_github_repo, truncate_preview, AccountPublic, ChatMessage,
    PresenceStatus, RoomMessagePreview, RoomSummary,
};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct AccountRecord {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub password_hash: String,
    pub status: PresenceStatus,
    pub status_note: String,
    pub created_at: i64,
}

impl AccountRecord {
    pub fn to_public(&self) -> AccountPublic {
        AccountPublic {
            id: self.id,
            username: self.username.clone(),
            display_name: self.display_name.clone(),
            status: self.status,
            status_note: self.status_note.clone(),
            created_at: self.created_at,
        }
    }
}

pub struct ServerDb {
    conn: Mutex<Connection>,
    db_path: PathBuf,
}

impl ServerDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create db dir {:?}: {e}", parent))?;
            }
        }
        let conn = Connection::open(&db_path)
            .map_err(|e| format!("failed to open sqlite {:?}: {e}", db_path))?;

        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            ",
        )
        .map_err(|e| format!("failed to set pragmas: {e}"))?;

        let db = Self {
            conn: Mutex::new(conn),
            db_path,
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS accounts (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                username        TEXT NOT NULL UNIQUE,
                display_name    TEXT NOT NULL,
                password_hash   TEXT NOT NULL,
                status          TEXT NOT NULL DEFAULT 'offline',
                status_note     TEXT NOT NULL DEFAULT '',
                created_at      INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS account_tokens (
                token_hash      TEXT PRIMARY KEY,
                account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                created_at      INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_tokens_account ON account_tokens(account_id);

            CREATE TABLE IF NOT EXISTS rooms (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                name            TEXT NOT NULL,
                created_by      INTEGER NOT NULL REFERENCES accounts(id),
                created_at      INTEGER NOT NULL,
                github_repo     TEXT
            );

            CREATE TABLE IF NOT EXISTS room_members (
                room_id          INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                account_id       INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                last_read_msg_id INTEGER NOT NULL DEFAULT 0,
                joined_at        INTEGER NOT NULL,
                PRIMARY KEY (room_id, account_id)
            );

            -- Keep each user's cutoff across a leave/rejoin cycle.
            CREATE TABLE IF NOT EXISTS room_history_clears (
                room_id         INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                through_id      INTEGER NOT NULL,
                PRIMARY KEY (room_id, account_id)
            );

            CREATE TABLE IF NOT EXISTS messages (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                room_id         INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                sender_id       INTEGER NOT NULL REFERENCES accounts(id),
                content         TEXT NOT NULL,
                mention_all     INTEGER NOT NULL DEFAULT 0,
                created_at      INTEGER NOT NULL,
                github_repo     TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_messages_room_id ON messages(room_id, id);

            CREATE TABLE IF NOT EXISTS notification_replies (
                account_id          INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                inbound_message_id  INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                reply_message_id    INTEGER NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
                PRIMARY KEY (account_id, inbound_message_id)
            );

            CREATE TABLE IF NOT EXISTS message_mentions (
                message_id           INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                mentioned_account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                PRIMARY KEY (message_id, mentioned_account_id)
            );
            CREATE INDEX IF NOT EXISTS idx_mentions_target ON message_mentions(mentioned_account_id, message_id);
            ",
        )
        .map_err(|e| format!("init schema failed: {e}"))?;

        // These identifiers and definitions are all compile-time schema constants.
        for (table, column, definition) in [
            ("accounts", "status", "TEXT NOT NULL DEFAULT 'offline'"),
            ("accounts", "status_note", "TEXT NOT NULL DEFAULT ''"),
            ("rooms", "github_repo", "TEXT"),
            ("messages", "github_repo", "TEXT"),
        ] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                    params![table, column],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if !exists {
                conn.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} {definition}"
                ))
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "sqlite mutex poisoned".to_string())
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn hot_backup_to_dir(&self, backup_dir: &Path) -> Result<PathBuf, String> {
        fs::create_dir_all(backup_dir)
            .map_err(|e| format!("create backup dir {:?} failed: {e}", backup_dir))?;
        let ts = now_unix();
        let target = backup_dir.join(format!("chat-backup-{ts}.db"));
        let escaped = target
            .to_str()
            .ok_or_else(|| "invalid UTF-8 backup path".to_string())?
            .replace('\'', "''");
        let conn = self.lock()?;
        conn.execute_batch(&format!("VACUUM INTO '{escaped}';"))
            .map_err(|e| format!("VACUUM INTO failed: {e}"))?;
        Ok(target)
    }

    pub fn register_account(
        &self,
        raw_username: &str,
        raw_display_name: &str,
        password: &str,
    ) -> Result<(AccountRecord, String), String> {
        let username = normalize_and_validate_username(raw_username)?;
        let display_name = raw_display_name.trim();
        let display_name = if display_name.is_empty() {
            username.clone()
        } else {
            display_name.to_string()
        };
        if display_name.chars().count() > 48 {
            return Err("显示昵称长度不能超过 48 个字符".to_string());
        }
        validate_password(password)?;

        let pw_hash = hash_password(password)?;
        let token = generate_prefixed_token("tok_");
        let token_hash = sha256_hex(&token);
        let now = now_unix();

        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        let dup: Option<i64> = tx
            .query_row(
                "SELECT id FROM accounts WHERE username = ?1",
                params![username],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if dup.is_some() {
            return Err(format!("账号 '{username}' 已存在"));
        }

        tx.execute(
            "INSERT INTO accounts (username, display_name, password_hash, status, status_note, created_at)
             VALUES (?1, ?2, ?3, 'online', '', ?4)",
            params![username, display_name, pw_hash, now],
        )
        .map_err(|e| format!("insert account failed: {e}"))?;
        let id = tx.last_insert_rowid();

        tx.execute(
            "INSERT INTO account_tokens (token_hash, account_id, created_at) VALUES (?1, ?2, ?3)",
            params![token_hash, id, now],
        )
        .map_err(|e| format!("insert token failed: {e}"))?;

        tx.commit().map_err(|e| e.to_string())?;

        Ok((
            AccountRecord {
                id,
                username,
                display_name,
                password_hash: pw_hash,
                status: PresenceStatus::Online,
                status_note: String::new(),
                created_at: now,
            },
            token,
        ))
    }

    pub fn login_account(&self, raw_username: &str, password: &str) -> Result<(AccountRecord, String), String> {
        let username = raw_username.trim().to_ascii_lowercase();
        let rec = self
            .find_account_by_username(&username)?
            .ok_or_else(|| "账号或密码错误".to_string())?;
        verify_password(password, &rec.password_hash)?;

        let token = generate_prefixed_token("tok_");
        let token_hash = sha256_hex(&token);
        let now = now_unix();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO account_tokens (token_hash, account_id, created_at) VALUES (?1, ?2, ?3)",
            params![token_hash, rec.id, now],
        )
        .map_err(|e| format!("issue token failed: {e}"))?;

        Ok((rec, token))
    }

    pub fn change_password(
        &self,
        raw_username: &str,
        old_password: &str,
        new_password: &str,
    ) -> Result<(AccountRecord, String), String> {
        validate_password(new_password)?;
        let username = raw_username.trim().to_ascii_lowercase();
        let rec = self
            .find_account_by_username(&username)?
            .ok_or_else(|| "账号或密码错误".to_string())?;
        verify_password(old_password, &rec.password_hash)?;

        let new_hash = hash_password(new_password)?;
        let new_token = generate_prefixed_token("tok_");
        let new_token_hash = sha256_hex(&new_token);
        let now = now_unix();

        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE accounts SET password_hash = ?1 WHERE id = ?2",
            params![new_hash, rec.id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM account_tokens WHERE account_id = ?1",
            params![rec.id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO account_tokens (token_hash, account_id, created_at) VALUES (?1, ?2, ?3)",
            params![new_token_hash, rec.id, now],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;

        Ok((rec, new_token))
    }

    pub fn find_account_by_token(&self, raw_token: &str) -> Result<Option<AccountRecord>, String> {
        let tok = raw_token.trim();
        if tok.is_empty() {
            return Ok(None);
        }
        let h = sha256_hex(tok);
        let conn = self.lock()?;
        conn.query_row(
            "SELECT a.id, a.username, a.display_name, a.password_hash, a.status, a.status_note, a.created_at
             FROM account_tokens t
             JOIN accounts a ON a.id = t.account_id
             WHERE t.token_hash = ?1",
            params![h],
            map_account,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn find_account_by_username(&self, username: &str) -> Result<Option<AccountRecord>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, username, display_name, password_hash, status, status_note, created_at
             FROM accounts WHERE username = ?1",
            params![username],
            map_account,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn find_account_by_id(&self, id: i64) -> Result<Option<AccountRecord>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, username, display_name, password_hash, status, status_note, created_at
             FROM accounts WHERE id = ?1",
            params![id],
            map_account,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn set_own_status(
        &self,
        account_id: i64,
        status: PresenceStatus,
        note: &str,
    ) -> Result<AccountPublic, String> {
        let clean_note: String = if status == PresenceStatus::Offline && note.trim().is_empty() {
            String::new()
        } else {
            note.trim().chars().take(60).collect()
        };

        {
            let conn = self.lock()?;
            conn.execute(
                "UPDATE accounts SET status = ?1, status_note = ?2 WHERE id = ?3",
                params![status.as_str(), clean_note, account_id],
            )
            .map_err(|e| e.to_string())?;
        }
        let rec = self
            .find_account_by_id(account_id)?
            .ok_or_else(|| "账户不存在".to_string())?;
        Ok(rec.to_public())
    }

    pub fn list_directory(&self) -> Result<Vec<AccountPublic>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, username, display_name, password_hash, status, status_note, created_at
                 FROM accounts ORDER BY username ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok(map_account(r)?.to_public()))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    pub fn create_room(
        &self,
        creator_id: i64,
        raw_name: &str,
        extra_members: &[i64],
    ) -> Result<RoomSummary, String> {
        let name = validate_room_name(raw_name)?;
        let now = now_unix();
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO rooms (name, created_by, created_at) VALUES (?1, ?2, ?3)",
                params![name, creator_id, now],
            )
            .map_err(|e| e.to_string())?;
            let room_id = tx.last_insert_rowid();

            let mut all_ids = BTreeSet::new();
            all_ids.insert(creator_id);
            for &id in extra_members {
                all_ids.insert(id);
            }
            for uid in all_ids {
                let exists: Option<i64> = tx
                    .query_row("SELECT id FROM accounts WHERE id = ?1", params![uid], |r| r.get(0))
                    .optional()
                    .map_err(|e| e.to_string())?;
                if exists.is_some() {
                    tx.execute(
                        "INSERT OR IGNORE INTO room_members (room_id, account_id, last_read_msg_id, joined_at)
                         VALUES (?1, ?2, 0, ?3)",
                        params![room_id, uid, now],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
            let rooms = Self::query_rooms_for_account_locked(&conn, creator_id)?;
            return rooms
                .into_iter()
                .find(|r| r.id == room_id)
                .ok_or_else(|| "room creation lookup failed".to_string());
        }
    }

    pub fn is_room_member(&self, room_id: i64, account_id: i64) -> Result<bool, String> {
        let conn = self.lock()?;
        Ok(history_cutoff(&conn, room_id, account_id)?.is_some())
    }

    /// An event already queued before a clear may reach this stream after the clear.
    pub fn can_receive_message(&self, account_id: i64, msg: &ChatMessage) -> Result<bool, String> {
        let conn = self.lock()?;
        Ok(history_cutoff(&conn, msg.room_id, account_id)?.is_some_and(|cutoff| msg.id > cutoff))
    }

    /// The caller supplies the last message they confirmed. A concurrent message
    /// or a stale retry must not advance the cutoff beyond that point.
    pub fn clear_room_history(
        &self,
        caller_id: i64,
        room_id: i64,
        through_message_id: i64,
    ) -> Result<i64, String> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let previous =
            history_cutoff(&tx, room_id, caller_id)?.ok_or("你不在该群聊中，无法清空聊天记录")?;
        if through_message_id == 0 {
            return Ok(previous);
        }
        let valid: bool = tx
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE room_id = ?1 AND id = ?2)",
                params![room_id, through_message_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !valid {
            return Err("清除位置必须是该群中已存在的消息".into());
        }
        if previous >= through_message_id {
            return Ok(previous);
        }
        tx.execute(
            "INSERT INTO room_history_clears (room_id, account_id, through_id)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(room_id, account_id) DO UPDATE SET through_id = excluded.through_id",
            params![room_id, caller_id, through_message_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE room_members SET last_read_msg_id = MAX(last_read_msg_id, ?3)
             WHERE room_id = ?1 AND account_id = ?2",
            params![room_id, caller_id, through_message_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(through_message_id)
    }

    pub fn set_room_github_repo(
        &self,
        caller_id: i64,
        room_id: i64,
        raw_repo: Option<&str>,
    ) -> Result<Option<String>, String> {
        let github_repo = raw_repo.map(normalize_github_repo).transpose()?;
        let conn = self.lock()?;
        let updated = conn
            .execute(
                "UPDATE rooms SET github_repo = ?1
                 WHERE id = ?2 AND created_by = ?3
                   AND EXISTS (SELECT 1 FROM room_members WHERE room_id = ?2 AND account_id = ?3)",
                params![github_repo, room_id, caller_id],
            )
            .map_err(|e| e.to_string())?;
        if updated == 0 {
            return Err("仅当前群内的群主可以管理 GitHub 仓库".into());
        }
        Ok(github_repo)
    }

    pub fn rename_room(&self, caller_id: i64, room_id: i64, raw_name: &str) -> Result<(), String> {
        let name = validate_room_name(raw_name)?;
        if !self.is_room_member(room_id, caller_id)? {
            return Err("你不在该群聊中，无权修改群名".to_string());
        }
        let conn = self.lock()?;
        conn.execute("UPDATE rooms SET name = ?1 WHERE id = ?2", params![name, room_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn add_room_members(
        &self,
        caller_id: i64,
        room_id: i64,
        member_ids: &[i64],
    ) -> Result<usize, String> {
        if !self.is_room_member(room_id, caller_id)? {
            return Err("你不在该群聊中，无权拉人".to_string());
        }
        let now = now_unix();
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let latest_msg_id: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM messages WHERE room_id = ?1",
                params![room_id],
                |r| r.get(0),
            )
            .unwrap_or(0);

        let mut added = 0usize;
        for &uid in member_ids {
            let exists: Option<i64> = tx
                .query_row("SELECT id FROM accounts WHERE id = ?1", params![uid], |r| r.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            if exists.is_some() {
                added += tx
                    .execute(
                        "INSERT OR IGNORE INTO room_members (room_id, account_id, last_read_msg_id, joined_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![room_id, uid, latest_msg_id, now],
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(added)
    }

    pub fn remove_room_member(
        &self,
        caller_id: i64,
        room_id: i64,
        target_account_id: i64,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        let created_by: i64 = conn
            .query_row(
                "SELECT created_by FROM rooms WHERE id = ?1",
                params![room_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "群聊不存在".to_string())?;

        if caller_id != created_by && caller_id != target_account_id {
            return Err("仅群创建人可移出其他成员（本人可主动退群）".to_string());
        }
        conn.execute(
            "DELETE FROM room_members WHERE room_id = ?1 AND account_id = ?2",
            params![room_id, target_account_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_rooms_for_account(&self, account_id: i64) -> Result<Vec<RoomSummary>, String> {
        let conn = self.lock()?;
        Self::query_rooms_for_account_locked(&conn, account_id)
    }

    /// Read the room cutoffs and the corresponding missed messages together.
    pub fn stream_snapshot(
        &self,
        account_id: i64,
        after_msg_id: Option<i64>,
    ) -> Result<(Vec<RoomSummary>, Vec<ChatMessage>), String> {
        let conn = self.lock()?;
        let rooms = Self::query_rooms_for_account_locked(&conn, account_id)?;
        let missed = Self::query_missed_messages_locked(&conn, account_id, after_msg_id)?;
        Ok((rooms, missed))
    }

    fn query_rooms_for_account_locked(
        conn: &Connection,
        account_id: i64,
    ) -> Result<Vec<RoomSummary>, String> {
        let mut stmt = conn
            .prepare(
                "SELECT r.id, r.name, r.created_by, r.created_at, rm.last_read_msg_id,
                        m.id, sender.display_name, m.content, m.created_at,
                        COALESCE(c.through_id, 0), r.github_repo
                 FROM rooms r
                 JOIN room_members rm ON rm.room_id = r.id
                 LEFT JOIN room_history_clears c ON c.room_id = r.id AND c.account_id = rm.account_id
                 LEFT JOIN messages m ON m.id = (
                     SELECT id FROM messages WHERE room_id = r.id AND id > COALESCE(c.through_id, 0)
                     ORDER BY id DESC LIMIT 1
                 )
                 LEFT JOIN accounts sender ON sender.id = m.sender_id
                 WHERE rm.account_id = ?1
                 ORDER BY r.id ASC",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![account_id], |r| {
                let last_message = match r.get::<_, Option<i64>>(5)? {
                    Some(id) => Some(RoomMessagePreview {
                        id,
                        sender_display_name: r.get(6)?,
                        content_preview: truncate_preview(&r.get::<_, String>(7)?).0,
                        created_at: r.get(8)?,
                    }),
                    None => None,
                };
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)?,
                    last_message,
                    r.get::<_, i64>(9)?,
                    r.get::<_, Option<String>>(10)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        let mut out = Vec::with_capacity(rows.len());
        for (
            room_id,
            name,
            created_by,
            created_at,
            last_read_id,
            last_message,
            cleared_through_msg_id,
            github_repo,
        ) in rows
        {
            let last_read_id = last_read_id.max(cleared_through_msg_id);
            let unread_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM messages WHERE room_id = ?1 AND id > ?2 AND sender_id != ?3",
                    params![room_id, last_read_id, account_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);

            let unread_mentions: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM messages m
                     WHERE m.room_id = ?1 AND m.id > ?2 AND m.sender_id != ?3
                       AND (m.mention_all = 1 OR EXISTS (
                           SELECT 1 FROM message_mentions mm
                           WHERE mm.message_id = m.id AND mm.mentioned_account_id = ?3
                       ))",
                    params![room_id, last_read_id, account_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);

            let mut m_stmt = conn
                .prepare(
                    "SELECT a.id, a.username, a.display_name, a.password_hash, a.status, a.status_note, a.created_at
                     FROM room_members rm
                     JOIN accounts a ON a.id = rm.account_id
                     WHERE rm.room_id = ?1
                     ORDER BY a.username ASC",
                )
                .map_err(|e| e.to_string())?;
            let members = m_stmt
                .query_map(params![room_id], |r| Ok(map_account(r)?.to_public()))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            out.push(RoomSummary {
                id: room_id,
                name,
                created_by,
                created_at,
                unread_count,
                unread_mentions,
                members,
                last_message,
                last_read_msg_id: Some(last_read_id),
                cleared_through_msg_id,
                github_repo,
            });
        }
        Ok(out)
    }

    pub fn insert_message(
        &self,
        room_id: i64,
        sender_id: i64,
        raw_content: &str,
    ) -> Result<ChatMessage, String> {
        self.store_message(room_id, sender_id, raw_content, None)
            .map(|(message, _)| message)
    }

    /// Returns the stored reply and whether this call inserted it.
    pub fn reply_to_message(
        &self,
        room_id: i64,
        sender_id: i64,
        inbound_id: i64,
        content: &str,
    ) -> Result<(ChatMessage, bool), String> {
        self.store_message(room_id, sender_id, content, Some(inbound_id))
    }

    fn store_message(
        &self,
        room_id: i64,
        sender_id: i64,
        raw_content: &str,
        inbound_id: Option<i64>,
    ) -> Result<(ChatMessage, bool), String> {
        let content = raw_content.trim();
        if content.is_empty() {
            return Err("消息内容不能为空".to_string());
        }
        if content.len() > 32_768 {
            return Err("消息长度不能超过 32 KB".to_string());
        }

        let (mention_all, parsed_handles) = extract_mentions(content);
        let now = now_unix();

        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;

        let (github_repo, cutoff): (Option<String>, i64) = tx
            .query_row(
                "SELECT r.github_repo, COALESCE(c.through_id, 0)
                 FROM rooms r JOIN room_members rm ON rm.room_id = r.id
                 LEFT JOIN room_history_clears c ON c.room_id = r.id AND c.account_id = rm.account_id
                 WHERE r.id = ?1 AND rm.account_id = ?2",
                params![room_id, sender_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or("你不是该群成员，无法发言")?;

        if let Some(inbound_id) = inbound_id {
            let inbound_sender: Option<i64> = tx
                .query_row(
                    "SELECT sender_id FROM messages WHERE id = ?1 AND room_id = ?2 AND id > ?3",
                    params![inbound_id, room_id, cutoff],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            match inbound_sender {
                None => return Err("指定的入站消息不属于该群或不存在".into()),
                Some(id) if id == sender_id => {
                    return Err("不能将自己的消息作为入站通知回复".into())
                }
                Some(_) => {}
            }
            let previous = tx
                .query_row(
                    "SELECT m.id, m.room_id, m.sender_id, a.username, a.display_name,
                        m.content, m.mention_all, m.created_at, m.github_repo
                 FROM notification_replies r JOIN messages m ON m.id = r.reply_message_id
                 JOIN accounts a ON a.id = m.sender_id
                 WHERE r.account_id = ?1 AND r.inbound_message_id = ?2",
                    params![sender_id, inbound_id],
                    map_msg_base,
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some(mut message) = previous {
                populate_mentions(&tx, std::slice::from_mut(&mut message))?;
                // Match the explicit handles returned when first sending an @all reply.
                let (_, handles) = extract_mentions(&message.content);
                message.mentions.retain(|name| handles.contains(name));
                return Ok((message, false));
            }
        }

        let (sender_username, sender_display_name): (String, String) = tx
            .query_row(
                "SELECT username, display_name FROM accounts WHERE id = ?1",
                params![sender_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| e.to_string())?;

        tx.execute(
            "INSERT INTO messages (room_id, sender_id, content, mention_all, created_at, github_repo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![room_id, sender_id, content, i32::from(mention_all), now, github_repo],
        )
        .map_err(|e| e.to_string())?;
        let msg_id = tx.last_insert_rowid();

        if let Some(inbound_id) = inbound_id {
            tx.execute(
                "INSERT INTO notification_replies (account_id, inbound_message_id, reply_message_id)
                 VALUES (?1, ?2, ?3)",
                params![sender_id, inbound_id, msg_id],
            ).map_err(|e| e.to_string())?;
        } else {
            tx.execute(
                "UPDATE room_members SET last_read_msg_id = MAX(last_read_msg_id, ?1)
                 WHERE room_id = ?2 AND account_id = ?3",
                params![msg_id, room_id, sender_id],
            )
            .map_err(|e| e.to_string())?;
        }

        let room_members: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT a.id, a.username
                     FROM room_members rm
                     JOIN accounts a ON a.id = rm.account_id
                     WHERE rm.room_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let list = stmt
                .query_map(params![room_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            list
        };

        let mut valid_mentions = Vec::new();
        let mut mentioned_ids = BTreeSet::new();
        for (uid, uname) in &room_members {
            if mention_all && *uid != sender_id {
                mentioned_ids.insert(*uid);
            }
            if parsed_handles.contains(uname) {
                valid_mentions.push(uname.clone());
                mentioned_ids.insert(*uid);
            }
        }

        for uid in &mentioned_ids {
            tx.execute(
                "INSERT OR IGNORE INTO message_mentions (message_id, mentioned_account_id)
                 VALUES (?1, ?2)",
                params![msg_id, uid],
            )
            .map_err(|e| e.to_string())?;
        }

        tx.commit().map_err(|e| e.to_string())?;

        if inbound_id.is_some() {
            valid_mentions.sort_unstable();
        }
        Ok((
            ChatMessage {
                id: msg_id,
                room_id,
                sender_id,
                sender_username,
                sender_display_name,
                content: content.to_string(),
                mention_all,
                mentions: valid_mentions,
                created_at: now,
                github_repo,
            },
            true,
        ))
    }

    pub fn get_messages(
        &self,
        room_id: i64,
        viewer_id: i64,
        after_id: Option<i64>,
        before_id: Option<i64>,
        limit: u32,
        mark_read: bool,
    ) -> Result<Vec<ChatMessage>, String> {
        let clamped_limit = i64::from(limit.clamp(1, 200));
        let conn = self.lock()?;

        let cutoff =
            history_cutoff(&conn, room_id, viewer_id)?.ok_or("你不是该群成员，无权读取消息")?;

        let mut msgs = if let Some(after) = after_id {
            let mut stmt = conn
                .prepare(
                    "SELECT m.id, m.room_id, m.sender_id, a.username, a.display_name,
                            m.content, m.mention_all, m.created_at, m.github_repo
                     FROM messages m
                     JOIN accounts a ON a.id = m.sender_id
                     WHERE m.room_id = ?1 AND m.id > ?2
                     ORDER BY m.id ASC LIMIT ?3",
                )
                .map_err(|e| e.to_string())?;
            let list = stmt
                .query_map(
                    params![room_id, after.max(cutoff), clamped_limit],
                    map_msg_base,
                )
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            list
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT m.id, m.room_id, m.sender_id, a.username, a.display_name,
                            m.content, m.mention_all, m.created_at, m.github_repo
                     FROM messages m
                     JOIN accounts a ON a.id = m.sender_id
                     WHERE m.room_id = ?1 AND m.id > ?2 AND (?3 IS NULL OR m.id < ?3)
                     ORDER BY m.id DESC LIMIT ?4",
                )
                .map_err(|e| e.to_string())?;
            let mut list = stmt
                .query_map(
                    params![room_id, cutoff, before_id, clamped_limit],
                    map_msg_base,
                )
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            list.reverse();
            list
        };

        populate_mentions(&conn, &mut msgs)?;

        if mark_read {
            if let Some(max_id) = msgs.iter().map(|m| m.id).max() {
                conn.execute(
                    "UPDATE room_members SET last_read_msg_id = MAX(last_read_msg_id, ?1)
                     WHERE room_id = ?2 AND account_id = ?3",
                    params![max_id, room_id, viewer_id],
                )
                .ok();
            }
        }
        Ok(msgs)
    }

    pub fn ack_read(&self, account_id: i64, room_id: i64, up_to_msg_id: i64) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE room_members SET last_read_msg_id = MAX(last_read_msg_id, ?1)
             WHERE room_id = ?2 AND account_id = ?3",
            params![up_to_msg_id, room_id, account_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Collects missed messages across all joined rooms since `after_msg_id` (or since each room's `last_read_msg_id` when `after_msg_id` is None).
    pub fn fetch_missed_messages(
        &self,
        account_id: i64,
        after_msg_id: Option<i64>,
    ) -> Result<Vec<ChatMessage>, String> {
        let conn = self.lock()?;
        Self::query_missed_messages_locked(&conn, account_id, after_msg_id)
    }

    fn query_missed_messages_locked(
        conn: &Connection,
        account_id: i64,
        after_msg_id: Option<i64>,
    ) -> Result<Vec<ChatMessage>, String> {
        let mut stmt = if after_msg_id.is_some() {
            conn.prepare(
                "SELECT m.id, m.room_id, m.sender_id, a.username, a.display_name,
                        m.content, m.mention_all, m.created_at, m.github_repo
                 FROM messages m
                 JOIN room_members rm ON rm.room_id = m.room_id AND rm.account_id = ?1
                 LEFT JOIN room_history_clears c ON c.room_id = m.room_id AND c.account_id = ?1
                 JOIN accounts a ON a.id = m.sender_id
                 WHERE m.id > ?2 AND m.id > COALESCE(c.through_id, 0)
                 ORDER BY m.id ASC LIMIT 300",
            )
            .map_err(|e| e.to_string())?
        } else {
            conn.prepare(
                "SELECT m.id, m.room_id, m.sender_id, a.username, a.display_name,
                        m.content, m.mention_all, m.created_at, m.github_repo
                 FROM messages m
                 JOIN room_members rm ON rm.room_id = m.room_id AND rm.account_id = ?1
                 LEFT JOIN room_history_clears c ON c.room_id = m.room_id AND c.account_id = ?1
                 JOIN accounts a ON a.id = m.sender_id
                 WHERE m.id > MAX(rm.last_read_msg_id, COALESCE(c.through_id, 0)) AND m.sender_id != ?1
                 ORDER BY m.id ASC LIMIT 200",
            )
            .map_err(|e| e.to_string())?
        };

        let mut list = if let Some(cursor) = after_msg_id {
            stmt.query_map(params![account_id, cursor], map_msg_base)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        } else {
            stmt.query_map(params![account_id], map_msg_base)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };

        populate_mentions(conn, &mut list)?;
        Ok(list)
    }
}

/// None means the account is not a member. A member with no clears has cutoff 0.
fn history_cutoff(conn: &Connection, room_id: i64, account_id: i64) -> Result<Option<i64>, String> {
    conn.query_row(
        "SELECT COALESCE(c.through_id, 0) FROM room_members rm
         LEFT JOIN room_history_clears c USING (room_id, account_id)
         WHERE rm.room_id = ?1 AND rm.account_id = ?2",
        params![room_id, account_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())
}

fn map_account(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccountRecord> {
    let st_s: String = r.get(4)?;
    Ok(AccountRecord {
        id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        password_hash: r.get(3)?,
        status: PresenceStatus::from_str_loose(&st_s).unwrap_or(PresenceStatus::Offline),
        status_note: r.get(5)?,
        created_at: r.get(6)?,
    })
}

fn map_msg_base(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatMessage> {
    let ma: i32 = r.get(6)?;
    Ok(ChatMessage {
        id: r.get(0)?,
        room_id: r.get(1)?,
        sender_id: r.get(2)?,
        sender_username: r.get(3)?,
        sender_display_name: r.get(4)?,
        content: r.get(5)?,
        mention_all: ma != 0,
        mentions: Vec::new(),
        created_at: r.get(7)?,
        github_repo: r.get(8)?,
    })
}

fn populate_mentions(conn: &Connection, msgs: &mut [ChatMessage]) -> Result<(), String> {
    if msgs.is_empty() {
        return Ok(());
    }
    let mut stmt = conn
        .prepare(
            "SELECT a.username FROM message_mentions mm
             JOIN accounts a ON a.id = mm.mentioned_account_id
             WHERE mm.message_id = ?1 ORDER BY a.username ASC",
        )
        .map_err(|e| e.to_string())?;
    for m in msgs {
        m.mentions = stmt
            .query_map(params![m.id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn normalize_and_validate_username(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.len() < 2 || s.len() > 32 {
        return Err("账号长度需在 2~32 个字符之间".to_string());
    }
    if s == "all" {
        return Err("账号名不能使用保留字 'all'".to_string());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err("账号仅允许使用字母、数字、下划线(_)与短横线(-)".to_string());
    }
    Ok(s)
}

pub fn validate_password(pw: &str) -> Result<(), String> {
    if pw.len() < 4 || pw.len() > 128 {
        return Err("密码长度需在 4~128 个字符之间".to_string());
    }
    Ok(())
}

pub fn validate_room_name(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.chars().count() > 64 {
        return Err("群名称不能为空且长度不超过 64 个字符".to_string());
    }
    Ok(s.to_string())
}

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| format!("hash error: {e}"))
}

pub fn verify_password(password: &str, hash: &str) -> Result<(), String> {
    let parsed = PasswordHash::new(hash).map_err(|_| "密码记录损坏".to_string())?;
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .map_err(|_| "账号或密码错误".to_string())
}

pub fn generate_prefixed_token(prefix: &str) -> String {
    let mut bytes = [0u8; 24];
    OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(prefix.len() + 48);
    out.push_str(prefix);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod room_summary_tests {
    use super::ServerDb;
    use chat_protocol::PREVIEW_MAX_CHARS;

    #[test]
    fn replying_to_a_notification_is_idempotent_and_keeps_the_read_cursor() {
        let db = ServerDb::open(":memory:").unwrap();
        let (user, _) = db.register_account("user", "用户", "pass1234").unwrap();
        let (bot, _) = db.register_account("bot", "助手", "pass1234").unwrap();
        let (other, _) = db.register_account("other", "同事", "pass1234").unwrap();
        let room = db
            .create_room(user.id, "群", &[bot.id, other.id])
            .unwrap()
            .id;
        let other_room = db.create_room(bot.id, "另一个群", &[]).unwrap().id;
        let baseline = db.insert_message(room, bot.id, "之前的发言").unwrap();
        db.insert_message(room, user.id, "旧消息").unwrap();
        let inbound = db.insert_message(room, user.id, "@bot 说话").unwrap();
        let send = || {
            db.reply_to_message(room, bot.id, inbound.id, "@all @user 在")
                .unwrap()
        };
        let (first, second) = std::thread::scope(|scope| {
            let concurrent = scope.spawn(send);
            (send(), concurrent.join().unwrap())
        });
        assert_ne!(first.1, second.1);
        assert_eq!(first.0.id, second.0.id);
        assert_eq!(first.0.mentions, second.0.mentions);
        assert_eq!(first.0.mentions, ["user"]);
        let replay = db
            .reply_to_message(room, bot.id, inbound.id, "不同的重试文本")
            .unwrap();
        assert!(!replay.1);
        assert_eq!(replay.0.id, first.0.id);
        assert_eq!(replay.0.content, "@all @user 在");
        let bot_rooms = db.list_rooms_for_account(bot.id).unwrap();
        let summary = bot_rooms.iter().find(|r| r.id == room).unwrap();
        assert_eq!(summary.last_read_msg_id, Some(baseline.id));
        assert_eq!(summary.unread_count, 2);
        assert_eq!(
            db.get_messages(room, bot.id, Some(inbound.id), None, 20, false)
                .unwrap()
                .len(),
            1
        );

        assert!(db
            .reply_to_message(other_room, bot.id, inbound.id, "群号不符")
            .is_err());
        assert!(db
            .reply_to_message(room, user.id, inbound.id, "自己的消息")
            .is_err());
        assert!(db
            .reply_to_message(room, bot.id, i64::MAX, "不存在")
            .is_err());
        let (other_reply, inserted) = db
            .reply_to_message(room, other.id, inbound.id, "我也在")
            .unwrap();
        assert!(inserted);
        assert_ne!(other_reply.id, first.0.id);
        db.remove_room_member(user.id, room, bot.id).unwrap();
        assert!(db
            .reply_to_message(room, bot.id, inbound.id, "退群后的重试")
            .is_err());
    }

    #[test]
    fn existing_rooms_upgrade_and_keep_reply_receipts_after_restart() {
        let file = std::env::temp_dir().join(super::generate_prefixed_token("agent-chat-db-"));
        let (room_id, bot_id, inbound_id) = {
            let db = ServerDb::open(&file).unwrap();
            let (user, _) = db.register_account("user", "用户", "pass1234").unwrap();
            let (bot, _) = db.register_account("bot", "助手", "pass1234").unwrap();
            let room = db.create_room(user.id, "旧群", &[bot.id]).unwrap();
            let inbound = db.insert_message(room.id, user.id, "@bot 说话").unwrap();
            // Simulate a previous installation, including a historical unbound message.
            db.lock()
                .unwrap()
                .execute_batch(
                    "DROP TABLE notification_replies;
                     DROP TABLE room_history_clears;
                     ALTER TABLE rooms DROP COLUMN github_repo;
                     ALTER TABLE messages DROP COLUMN github_repo;",
                )
                .unwrap();
            (room.id, bot.id, inbound.id)
        };
        let reply_id = {
            let db = ServerDb::open(&file).unwrap();
            let room = db.list_rooms_for_account(bot_id).unwrap().remove(0);
            assert_eq!(room.cleared_through_msg_id, 0);
            assert!(room.github_repo.is_none());
            db.set_room_github_repo(room.created_by, room_id, Some("team/chat"))
                .unwrap();
            let history = db
                .get_messages(room_id, bot_id, None, None, 5, false)
                .unwrap();
            assert!(history[0].github_repo.is_none());
            let (message, inserted) = db
                .reply_to_message(room_id, bot_id, inbound_id, "在")
                .unwrap();
            assert!(inserted);
            db.clear_room_history(room.created_by, room_id, message.id)
                .unwrap();
            message.id
        };
        {
            let db = ServerDb::open(&file).unwrap();
            let (message, inserted) = db
                .reply_to_message(room_id, bot_id, inbound_id, "重试")
                .unwrap();
            assert!(!inserted);
            assert_eq!(message.id, reply_id);
            assert_eq!(message.content, "在");
            assert_eq!(message.github_repo.as_deref(), Some("team/chat"));
            let room = db.list_rooms_for_account(bot_id).unwrap().remove(0);
            assert_eq!(room.github_repo.as_deref(), Some("team/chat"));
            let owner_room = db
                .list_rooms_for_account(room.created_by)
                .unwrap()
                .remove(0);
            assert_eq!(owner_room.cleared_through_msg_id, reply_id);
            assert!(owner_room.last_message.is_none());
        }
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn history_clear_is_personal_monotonic_and_stops_at_the_confirmed_message() {
        let db = ServerDb::open(":memory:").unwrap();
        let reader = db
            .register_account("reader", "读者", "pass1234")
            .unwrap()
            .0
            .id;
        let owner = db
            .register_account("owner", "群主", "pass1234")
            .unwrap()
            .0
            .id;
        let room = db.create_room(owner, "开发组", &[reader]).unwrap().id;
        let other = db.create_room(owner, "测试组", &[]).unwrap().id;
        let old = db.insert_message(room, owner, "@reader 历史").unwrap();
        let (reply, _) = db.reply_to_message(room, reader, old.id, "收到").unwrap();
        let unrelated = db.insert_message(other, owner, "另一个群").unwrap();
        let new = db.insert_message(room, owner, "@all 新消息").unwrap();
        assert!(db.clear_room_history(reader, other, unrelated.id).is_err());
        assert!(db.clear_room_history(reader, room, unrelated.id).is_err());
        assert!(db.clear_room_history(reader, room, i64::MAX).is_err());
        assert_eq!(
            db.clear_room_history(reader, room, reply.id).unwrap(),
            reply.id
        );
        assert_eq!(
            db.clear_room_history(reader, room, old.id).unwrap(),
            reply.id
        );
        assert!(db.reply_to_message(room, reader, old.id, "重试").is_err());
        assert!(!db.can_receive_message(reader, &old).unwrap());
        assert!(db.can_receive_message(owner, &old).unwrap());
        assert!(db.can_receive_message(reader, &new).unwrap());
        let summary = db.list_rooms_for_account(reader).unwrap().remove(0);
        assert_eq!(summary.last_message.unwrap().id, new.id);
        assert_eq!(summary.unread_count, 1);
        assert_eq!(summary.unread_mentions, 1);
        for cursor in [None, Some(0), Some(old.id)] {
            let missed = db.fetch_missed_messages(reader, cursor).unwrap();
            assert_eq!(missed.iter().map(|m| m.id).collect::<Vec<_>>(), [new.id]);
            let messages = db
                .get_messages(room, reader, cursor, None, 10, false)
                .unwrap();
            assert_eq!(messages.iter().map(|m| m.id).collect::<Vec<_>>(), [new.id]);
        }
        assert!(db
            .get_messages(room, reader, None, Some(new.id), 10, false)
            .unwrap()
            .is_empty());
        db.clear_room_history(reader, room, new.id).unwrap();
        let summary = db.list_rooms_for_account(reader).unwrap().remove(0);
        assert!(summary.last_message.is_none());
        assert_eq!((summary.unread_count, summary.unread_mentions), (0, 0));
        assert_eq!(
            db.get_messages(room, owner, None, None, 10, false)
                .unwrap()
                .len(),
            3
        );
        db.remove_room_member(reader, room, reader).unwrap();
        db.add_room_members(owner, room, &[reader]).unwrap();
        assert!(db
            .get_messages(room, reader, None, None, 10, false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn only_a_current_owner_can_bind_and_historical_references_keep_their_repo() {
        let db = ServerDb::open(":memory:").unwrap();
        let user = db
            .register_account("reader", "读者", "pass1234")
            .unwrap()
            .0
            .id;
        let owner = db
            .register_account("owner", "群主", "pass1234")
            .unwrap()
            .0
            .id;
        let room = db.create_room(owner, "开发组", &[user]).unwrap().id;
        assert!(db
            .set_room_github_repo(user, room, Some("team/chat"))
            .is_err());
        assert!(db
            .set_room_github_repo(owner, room, Some("http://bad/repo"))
            .is_err());
        let repo = db
            .set_room_github_repo(owner, room, Some("https://github.com/team/chat.git"))
            .unwrap();
        assert_eq!(repo.as_deref(), Some("team/chat"));
        assert_eq!(
            db.list_rooms_for_account(user).unwrap()[0].github_repo,
            repo
        );
        assert!(db.set_room_github_repo(user, room, None).is_err());
        let first = db.insert_message(room, user, "#123").unwrap();
        assert_eq!(first.github_repo, repo);
        db.set_room_github_repo(owner, room, Some("team/new"))
            .unwrap();
        db.insert_message(room, user, "#123").unwrap();
        db.set_room_github_repo(owner, room, None).unwrap();
        db.insert_message(room, user, "#123").unwrap();
        let messages = db.fetch_missed_messages(owner, None).unwrap();
        assert_eq!(messages[0].github_repo, repo);
        assert_eq!(messages[1].github_repo.as_deref(), Some("team/new"));
        assert!(messages[2].github_repo.is_none());
        assert!(db.list_rooms_for_account(user).unwrap()[0]
            .github_repo
            .is_none());
        db.remove_room_member(owner, room, owner).unwrap();
        assert!(db
            .set_room_github_repo(owner, room, Some("team/chat"))
            .is_err());
    }

    #[test]
    fn loading_room_previews_preserves_read_cursors_and_membership_scope() {
        let db = ServerDb::open(":memory:").unwrap();
        let (reader, _) = db.register_account("reader", "读者", "pass1234").unwrap();
        let (writer, _) = db.register_account("writer", "作者", "pass1234").unwrap();
        let room = db.create_room(writer.id, "工作群", &[reader.id]).unwrap();
        assert!(room.last_message.is_none());
        let first = db.insert_message(room.id, writer.id, "旧消息").unwrap();
        db.ack_read(reader.id, room.id, first.id).unwrap();
        let body = "新".repeat(PREVIEW_MAX_CHARS + 5);
        let latest = db.insert_message(room.id, writer.id, &body).unwrap();
        let other = db.create_room(writer.id, "另一个群", &[]).unwrap();
        db.insert_message(other.id, writer.id, "隔离").unwrap();

        for _ in 0..2 {
            let rows = db.list_rooms_for_account(reader.id).unwrap();
            assert_eq!(rows.len(), 1);
            let visible = &rows[0];
            assert_eq!(visible.id, room.id);
            assert_eq!(visible.unread_count, 1);
            assert_eq!(visible.last_read_msg_id, Some(first.id));
            let preview = visible.last_message.as_ref().unwrap();
            assert_eq!(preview.id, latest.id);
            assert_eq!(preview.sender_display_name, writer.display_name);
            assert_eq!(preview.created_at, latest.created_at);
            assert_eq!(preview.content_preview, "新".repeat(PREVIEW_MAX_CHARS));
        }
    }
}
