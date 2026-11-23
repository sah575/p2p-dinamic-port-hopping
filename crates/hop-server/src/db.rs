//! SQLite veritabanı (`docs/FAZ2-PLAN.md` §5).
//!
//! Mesaj ya da mesaj meta verisi **tutulmaz**. Varlık bilgisi bellekte durur.

use std::path::Path;
use std::sync::Mutex;

use data_encoding::BASE32_NOPAD;
use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE accounts (
  peer_id     TEXT PRIMARY KEY,
  identity    BLOB NOT NULL,
  nickname    TEXT UNIQUE,
  created_at  INTEGER NOT NULL,
  last_seen   INTEGER
);
CREATE TABLE invites (
  code        TEXT PRIMARY KEY,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL,
  used_by     TEXT REFERENCES accounts(peer_id),
  used_at     INTEGER
);
CREATE TABLE friend_requests (
  from_peer   TEXT NOT NULL REFERENCES accounts(peer_id),
  to_peer     TEXT NOT NULL REFERENCES accounts(peer_id),
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (from_peer, to_peer)
);
CREATE TABLE friendships (
  peer_a      TEXT NOT NULL REFERENCES accounts(peer_id),
  peer_b      TEXT NOT NULL REFERENCES accounts(peer_id),
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (peer_a, peer_b),
  CHECK (peer_a < peer_b)
);
CREATE TABLE push_tokens (
  peer_id     TEXT PRIMARY KEY REFERENCES accounts(peer_id),
  platform    TEXT NOT NULL,
  token       TEXT NOT NULL,
  updated_at  INTEGER NOT NULL
);
"#;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("veritabanı hatası: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("veritabanı şema sürümü {0} bu sunucudan yeni")]
    TooNew(i64),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RegisterError {
    #[error("hesap zaten var")]
    AlreadyRegistered,
    #[error("davet kodu geçersiz, kullanılmış ya da süresi dolmuş")]
    InvalidInvite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub peer_id: String,
    pub identity: Vec<u8>,
    pub nickname: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub code: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_by: Option<String>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

/// Davet kodunu karşılaştırma için normalleştirir: büyük harf, `-` ve boşluk yok.
pub fn normalize_invite(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// Kullanıcıya gösterim: `ABCD-EFGH-IJKL-MNOP`.
pub fn format_invite(code: &str) -> String {
    code.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, DbError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => {
                conn.execute_batch(&format!(
                    "BEGIN; {SCHEMA} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
                ))?;
            }
            SCHEMA_VERSION => {}
            v => return Err(DbError::TooNew(v)),
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        // Zehirlenmiş kilit: önceki panik veritabanı durumunu bozmaz (işlemler atomik).
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tek kullanımlık, `ttl_secs` süreli davet kodu üretir.
    pub fn create_invite(&self, now: i64, ttl_secs: i64) -> Result<String, DbError> {
        let mut raw = [0u8; 10];
        getrandom::fill(&mut raw).expect("işletim sisteminin rastgele sayı üreteci");
        let code = BASE32_NOPAD.encode(&raw); // 16 karakter, ~80 bit
        self.conn().execute(
            "INSERT INTO invites (code, created_at, expires_at) VALUES (?1, ?2, ?3)",
            params![code, now, now + ttl_secs],
        )?;
        Ok(code)
    }

    pub fn list_invites(&self) -> Result<Vec<Invite>, DbError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT code, created_at, expires_at, used_by FROM invites ORDER BY created_at",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Invite {
                code: r.get(0)?,
                created_at: r.get(1)?,
                expires_at: r.get(2)?,
                used_by: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn account(&self, peer_id: &str) -> Result<Option<Account>, DbError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT peer_id, identity, nickname, created_at FROM accounts WHERE peer_id = ?1",
                params![peer_id],
                |r| {
                    Ok(Account {
                        peer_id: r.get(0)?,
                        identity: r.get(1)?,
                        nickname: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Hesap açar. `invite` verilmişse (kapalı sunucu) tek kullanımlık kod atomik olarak
    /// tüketilir; `None` sadece açık kayıt modunda kullanılmalı.
    pub fn register(
        &self,
        peer_id: &str,
        identity: &[u8],
        invite: Option<&str>,
        now: i64,
    ) -> Result<Result<(), RegisterError>, DbError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM accounts WHERE peer_id = ?1",
                params![peer_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if exists {
            return Ok(Err(RegisterError::AlreadyRegistered));
        }
        tx.execute(
            "INSERT INTO accounts (peer_id, identity, created_at, last_seen) VALUES (?1, ?2, ?3, ?3)",
            params![peer_id, identity, now],
        )?;
        if let Some(code) = invite {
            let used = tx.execute(
                "UPDATE invites SET used_by = ?1, used_at = ?2 \
                 WHERE code = ?3 AND used_by IS NULL AND expires_at > ?2",
                params![peer_id, now, normalize_invite(code)],
            )?;
            if used != 1 {
                // İşlem geri alınır: hesap da açılmaz.
                return Ok(Err(RegisterError::InvalidInvite));
            }
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    pub fn touch(&self, peer_id: &str, now: i64) -> Result<(), DbError> {
        self.conn().execute(
            "UPDATE accounts SET last_seen = ?2 WHERE peer_id = ?1",
            params![peer_id, now],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_lifecycle() {
        let db = Db::open_in_memory().unwrap();
        let code = db.create_invite(1_000, 3_600).unwrap();
        assert_eq!(code.len(), 16);
        let pretty = format_invite(&code);
        assert_eq!(pretty.matches('-').count(), 3);

        // Gösterim biçimi ve küçük harf de kabul edilir.
        assert_eq!(
            db.register("A", b"id-a", Some(&pretty.to_lowercase()), 1_100)
                .unwrap(),
            Ok(())
        );
        assert_eq!(db.account("A").unwrap().unwrap().identity, b"id-a");
        // Aynı kod ikinci kez kullanılamaz; başarısız kayıt hesap bırakmaz.
        assert_eq!(
            db.register("B", b"id-b", Some(&code), 1_200).unwrap(),
            Err(RegisterError::InvalidInvite)
        );
        assert!(db.account("B").unwrap().is_none());
        assert_eq!(db.list_invites().unwrap()[0].used_by.as_deref(), Some("A"));
    }

    #[test]
    fn expired_and_unknown_invites() {
        let db = Db::open_in_memory().unwrap();
        let code = db.create_invite(1_000, 60).unwrap();
        assert_eq!(
            db.register("A", b"x", Some(&code), 1_060).unwrap(),
            Err(RegisterError::InvalidInvite)
        );
        assert_eq!(
            db.register("A", b"x", Some("YOKBOYLEBIRKOD00"), 1_000)
                .unwrap(),
            Err(RegisterError::InvalidInvite)
        );
        assert!(db.account("A").unwrap().is_none());
    }

    #[test]
    fn open_registration_and_duplicates() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.register("A", b"x", None, 1).unwrap(), Ok(()));
        assert_eq!(
            db.register("A", b"x", None, 2).unwrap(),
            Err(RegisterError::AlreadyRegistered)
        );
    }

    #[test]
    fn reopen_keeps_data_and_schema() {
        let dir = std::env::temp_dir().join(format!("hop-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hop.db");
        {
            let db = Db::open(&path).unwrap();
            db.register("A", b"x", None, 1).unwrap().unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert!(db.account("A").unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
