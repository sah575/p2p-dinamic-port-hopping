//! SQLite veritabanı (`docs/FAZ2-PLAN.md` §5).
//!
//! Mesaj ya da mesaj meta verisi **tutulmaz**. Varlık bilgisi bellekte durur.

use std::path::Path;
use std::sync::Mutex;

use data_encoding::BASE32_NOPAD;
use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

const SCHEMA_VERSION: i64 = 2;

/// Bırakılan nickname bu süre boyunca başkasına verilmez (eski sahibi geri alabilir).
pub const NICKNAME_HOLD_SECS: i64 = 30 * 24 * 3600;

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

/// v1 → v2: bırakılan nickname'ler.
const SCHEMA_V2: &str = r#"
CREATE TABLE nickname_holds (
  nickname    TEXT PRIMARY KEY,
  peer_id     TEXT NOT NULL REFERENCES accounts(peer_id),
  released_at INTEGER NOT NULL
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
    #[error("nickname alınmış")]
    NicknameTaken,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SetNicknameError {
    #[error("hesap yok")]
    NotRegistered,
    #[error("nickname alınmış")]
    NicknameTaken,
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
        let migration = match version {
            0 => format!("{SCHEMA}{SCHEMA_V2}"),
            1 => SCHEMA_V2.to_string(),
            SCHEMA_VERSION => String::new(),
            v => return Err(DbError::TooNew(v)),
        };
        if !migration.is_empty() {
            conn.execute_batch(&format!(
                "BEGIN; {migration} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
            ))?;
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

    /// Nickname ile hesap (yoksa `None`). `nickname` normalleştirilmiş olmalı.
    pub fn find_by_nickname(&self, nickname: &str) -> Result<Option<Account>, DbError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT peer_id, identity, nickname, created_at FROM accounts WHERE nickname = ?1",
                params![nickname],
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
    /// tüketilir; `None` sadece açık kayıt modunda kullanılmalı. `nickname` verilmişse
    /// (normalleştirilmiş) aynı işlemde atanır; alınmışsa hesap açılmaz, kod harcanmaz.
    pub fn register(
        &self,
        peer_id: &str,
        identity: &[u8],
        invite: Option<&str>,
        nickname: Option<&str>,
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
        if let Some(nick) = nickname {
            if !assign_nickname(&tx, peer_id, nick, now)? {
                return Ok(Err(RegisterError::NicknameTaken));
            }
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Nickname atar ya da değiştirir (`nickname` normalleştirilmiş olmalı). Eski nickname
    /// [`NICKNAME_HOLD_SECS`] boyunca başkasına verilmez.
    pub fn set_nickname(
        &self,
        peer_id: &str,
        nickname: &str,
        now: i64,
    ) -> Result<Result<(), SetNicknameError>, DbError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let current: Option<Option<String>> = tx
            .query_row(
                "SELECT nickname FROM accounts WHERE peer_id = ?1",
                params![peer_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(Err(SetNicknameError::NotRegistered));
        };
        if current.as_deref() == Some(nickname) {
            return Ok(Ok(()));
        }
        if !assign_nickname(&tx, peer_id, nickname, now)? {
            return Ok(Err(SetNicknameError::NicknameTaken));
        }
        if let Some(old) = current {
            tx.execute(
                "INSERT OR REPLACE INTO nickname_holds (nickname, peer_id, released_at) \
                 VALUES (?1, ?2, ?3)",
                params![old, peer_id, now],
            )?;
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

/// `peer_id`'ye `nickname`'i atar; başkasında ya da başkası adına bekletiliyorsa `false`.
fn assign_nickname(
    tx: &rusqlite::Transaction<'_>,
    peer_id: &str,
    nickname: &str,
    now: i64,
) -> Result<bool, DbError> {
    tx.execute(
        "DELETE FROM nickname_holds WHERE released_at <= ?1",
        params![now - NICKNAME_HOLD_SECS],
    )?;
    let held_by_other = tx
        .query_row(
            "SELECT 1 FROM nickname_holds WHERE nickname = ?1 AND peer_id != ?2",
            params![nickname, peer_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if held_by_other {
        return Ok(false);
    }
    match tx.execute(
        "UPDATE accounts SET nickname = ?2 WHERE peer_id = ?1",
        params![peer_id, nickname],
    ) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    }
    // Kendi bekletilen adını geri aldıysa bekletme kalkar.
    tx.execute(
        "DELETE FROM nickname_holds WHERE nickname = ?1",
        params![nickname],
    )?;
    Ok(true)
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
            db.register("A", b"id-a", Some(&pretty.to_lowercase()), None, 1_100)
                .unwrap(),
            Ok(())
        );
        assert_eq!(db.account("A").unwrap().unwrap().identity, b"id-a");
        // Aynı kod ikinci kez kullanılamaz; başarısız kayıt hesap bırakmaz.
        assert_eq!(
            db.register("B", b"id-b", Some(&code), None, 1_200).unwrap(),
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
            db.register("A", b"x", Some(&code), None, 1_060).unwrap(),
            Err(RegisterError::InvalidInvite)
        );
        assert_eq!(
            db.register("A", b"x", Some("YOKBOYLEBIRKOD00"), None, 1_000)
                .unwrap(),
            Err(RegisterError::InvalidInvite)
        );
        assert!(db.account("A").unwrap().is_none());
    }

    #[test]
    fn open_registration_and_duplicates() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.register("A", b"x", None, None, 1).unwrap(), Ok(()));
        assert_eq!(
            db.register("A", b"x", None, None, 2).unwrap(),
            Err(RegisterError::AlreadyRegistered)
        );
    }

    #[test]
    fn nicknames_unique_changeable_and_held() {
        let db = Db::open_in_memory().unwrap();
        db.register("A", b"a", None, Some("ali"), 1)
            .unwrap()
            .unwrap();
        db.register("B", b"b", None, None, 1).unwrap().unwrap();
        assert_eq!(db.find_by_nickname("ali").unwrap().unwrap().peer_id, "A");
        assert!(db.find_by_nickname("veli").unwrap().is_none());

        // Alınmış nickname: ne kayıtta ne sonradan.
        assert_eq!(
            db.register("C", b"c", None, Some("ali"), 2).unwrap(),
            Err(RegisterError::NicknameTaken)
        );
        assert!(
            db.account("C").unwrap().is_none(),
            "başarısız kayıt hesap bırakmaz"
        );
        assert_eq!(
            db.set_nickname("B", "ali", 2).unwrap(),
            Err(SetNicknameError::NicknameTaken)
        );
        assert_eq!(
            db.set_nickname("X", "xyz", 2).unwrap(),
            Err(SetNicknameError::NotRegistered)
        );
        // Aynı ada tekrar atama sorun değil.
        assert_eq!(db.set_nickname("A", "ali", 3).unwrap(), Ok(()));

        // A "veli"ye geçer: "ali" 30 gün B'ye verilmez, A geri alabilir.
        let t = 100;
        db.set_nickname("A", "veli", t).unwrap().unwrap();
        assert!(db.find_by_nickname("ali").unwrap().is_none());
        assert_eq!(
            db.set_nickname("B", "ali", t + NICKNAME_HOLD_SECS - 1)
                .unwrap(),
            Err(SetNicknameError::NicknameTaken)
        );
        assert_eq!(db.set_nickname("A", "ali", t + 10).unwrap(), Ok(()));
        // Şimdi "veli" bekletiliyor; süre dolunca B alabilir.
        assert_eq!(
            db.set_nickname("B", "veli", t + 10 + NICKNAME_HOLD_SECS - 1)
                .unwrap(),
            Err(SetNicknameError::NicknameTaken)
        );
        assert_eq!(
            db.set_nickname("B", "veli", t + 10 + NICKNAME_HOLD_SECS)
                .unwrap(),
            Ok(())
        );
        assert_eq!(db.find_by_nickname("veli").unwrap().unwrap().peer_id, "B");
        assert_eq!(
            db.account("A").unwrap().unwrap().nickname.as_deref(),
            Some("ali")
        );
    }

    #[test]
    fn migrates_v1_database() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!("{SCHEMA} PRAGMA user_version = 1;"))
            .unwrap();
        conn.execute(
            "INSERT INTO accounts (peer_id, identity, nickname, created_at) VALUES ('A', x'00', 'ali', 1)",
            [],
        )
        .unwrap();
        let db = Db::init(conn).unwrap();
        db.set_nickname("A", "veli", 5).unwrap().unwrap();
        let v: i64 = db
            .conn()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }

    #[test]
    fn reopen_keeps_data_and_schema() {
        let dir = std::env::temp_dir().join(format!("hop-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hop.db");
        {
            let db = Db::open(&path).unwrap();
            db.register("A", b"x", None, None, 1).unwrap().unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert!(db.account("A").unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
