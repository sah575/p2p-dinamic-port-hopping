//! SQLite veritabanı (`docs/FAZ2-PLAN.md` §5).
//!
//! Mesaj ya da mesaj meta verisi **tutulmaz**. Varlık bilgisi bellekte durur.

use std::path::Path;
use std::sync::Mutex;

use data_encoding::BASE32_NOPAD;
use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

const SCHEMA_VERSION: i64 = 3;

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

/// v2 → v3: hesap silme. Silinen hesabın davet kaydı (`invites.used_by`: kod yeniden
/// kullanılamasın) ve nickname bekletmesi (`nickname_holds.peer_id`: 30 gün kimse taklit
/// edemesin, aynı kimlik geri alabilsin) hesaptan sonra da kalmalı; bu yüzden iki sütunun
/// `accounts`'a yabancı anahtarı kaldırılır (SQLite'ta tablo yeniden kurularak).
const SCHEMA_V3: &str = r#"
CREATE TABLE invites_v3 (
  code        TEXT PRIMARY KEY,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL,
  used_by     TEXT,
  used_at     INTEGER
);
INSERT INTO invites_v3 (code, created_at, expires_at, used_by, used_at)
  SELECT code, created_at, expires_at, used_by, used_at FROM invites;
DROP TABLE invites;
ALTER TABLE invites_v3 RENAME TO invites;
CREATE TABLE nickname_holds_v3 (
  nickname    TEXT PRIMARY KEY,
  peer_id     TEXT NOT NULL,
  released_at INTEGER NOT NULL
);
INSERT INTO nickname_holds_v3 (nickname, peer_id, released_at)
  SELECT nickname, peer_id, released_at FROM nickname_holds;
DROP TABLE nickname_holds;
ALTER TABLE nickname_holds_v3 RENAME TO nickname_holds;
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

/// Bir hesabın başkasına gösterilen bilgileri (istek ve arkadaş listelerinde).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerEntry {
    pub peer_id: String,
    pub identity: Vec<u8>,
    pub nickname: Option<String>,
    /// İsteğin ya da arkadaşlığın zamanı.
    pub since: i64,
}

/// Arkadaşlık isteğinin sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestOutcome {
    /// İstek kaydedildi (ya da zaten bekliyordu).
    Pending,
    /// Karşı taraf da istek göndermişti: artık arkadaşlar.
    Accepted,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FriendError {
    #[error("hesap yok")]
    NotFound,
    #[error("kendine istek gönderilemez")]
    SelfRequest,
    #[error("zaten arkadaşsınız")]
    AlreadyFriends,
    #[error("bekleyen istek sınırı doldu")]
    TooManyPending,
    #[error("böyle bir istek yok")]
    NoSuchRequest,
}

/// Bir hesabın aynı anda bekleyen en fazla giden isteği.
pub const MAX_PENDING_OUT: i64 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub code: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_by: Option<String>,
}

/// Yönetici listesi için hesap satırı (`hop-server account list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRow {
    pub peer_id: String,
    pub nickname: Option<String>,
    pub created_at: i64,
    pub last_seen: Option<i64>,
}

/// Silinen hesabın özeti ([`Db::delete_account`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedAccount {
    pub peer_id: String,
    /// Bekletmeye alınan nickname (varsa).
    pub nickname: Option<String>,
    /// Arkadaşlığı silinen hesaplar (çevrimiçi olanlara `presence` bildirilir).
    pub friends: Vec<String>,
    /// Silinen bekleyen istek sayısı (gelen + giden).
    pub requests: usize,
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
            0 => format!("{SCHEMA}{SCHEMA_V2}{SCHEMA_V3}"),
            1 => format!("{SCHEMA_V2}{SCHEMA_V3}"),
            2 => SCHEMA_V3.to_string(),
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

    /// Hesabı ve ona bağlı her şeyi tek işlemde siler: arkadaşlıklar ve bekleyen istekler
    /// (iki yönde), push jetonu. Nickname [`NICKNAME_HOLD_SECS`] boyunca bekletilir (başkası
    /// alamaz; aynı kimlik yeniden kayıt olursa geri alabilir). Davet kaydı kalır (kod
    /// yeniden kullanılamaz). Hesap yoksa `None` (yeniden denemek güvenli).
    pub fn delete_account(
        &self,
        peer_id: &str,
        now: i64,
    ) -> Result<Option<DeletedAccount>, DbError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let nickname: Option<Option<String>> = tx
            .query_row(
                "SELECT nickname FROM accounts WHERE peer_id = ?1",
                params![peer_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(nickname) = nickname else {
            return Ok(None);
        };
        let friends = {
            let mut st = tx.prepare(
                "SELECT CASE WHEN peer_a = ?1 THEN peer_b ELSE peer_a END FROM friendships \
                 WHERE peer_a = ?1 OR peer_b = ?1",
            )?;
            let rows = st.query_map(params![peer_id], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        tx.execute(
            "DELETE FROM friendships WHERE peer_a = ?1 OR peer_b = ?1",
            params![peer_id],
        )?;
        let requests = tx.execute(
            "DELETE FROM friend_requests WHERE from_peer = ?1 OR to_peer = ?1",
            params![peer_id],
        )?;
        tx.execute(
            "DELETE FROM push_tokens WHERE peer_id = ?1",
            params![peer_id],
        )?;
        if let Some(nick) = &nickname {
            tx.execute(
                "INSERT OR REPLACE INTO nickname_holds (nickname, peer_id, released_at) \
                 VALUES (?1, ?2, ?3)",
                params![nick, peer_id, now],
            )?;
        }
        tx.execute("DELETE FROM accounts WHERE peer_id = ?1", params![peer_id])?;
        tx.commit()?;
        Ok(Some(DeletedAccount {
            peer_id: peer_id.to_string(),
            nickname,
            friends,
            requests,
        }))
    }

    /// Hesaplar, nickname'e göre sıralı. `prefix` verilirse yalnızca nickname'i onunla
    /// başlayanlar (`_` joker değildir, harfiyen karşılaştırılır).
    pub fn list_accounts(&self, prefix: Option<&str>) -> Result<Vec<AccountRow>, DbError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT peer_id, nickname, created_at, last_seen FROM accounts \
             WHERE ?1 IS NULL OR substr(nickname, 1, length(?1)) = ?1 \
             ORDER BY nickname IS NULL, nickname, peer_id",
        )?;
        let rows = st.query_map(params![prefix], |r| {
            Ok(AccountRow {
                peer_id: r.get(0)?,
                nickname: r.get(1)?,
                created_at: r.get(2)?,
                last_seen: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `from` → `to` arkadaşlık isteği. Ters yönde bekleyen istek varsa ikisi arkadaş olur.
    pub fn friend_request(
        &self,
        from: &str,
        to: &str,
        now: i64,
    ) -> Result<Result<RequestOutcome, FriendError>, DbError> {
        if from == to {
            return Ok(Err(FriendError::SelfRequest));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !exists(
            &tx,
            "SELECT 1 FROM accounts WHERE peer_id = ?1",
            params![to],
        )? {
            return Ok(Err(FriendError::NotFound));
        }
        let (a, b) = pair(from, to);
        if exists(
            &tx,
            "SELECT 1 FROM friendships WHERE peer_a = ?1 AND peer_b = ?2",
            params![a, b],
        )? {
            return Ok(Err(FriendError::AlreadyFriends));
        }
        let reverse = tx.execute(
            "DELETE FROM friend_requests WHERE from_peer = ?1 AND to_peer = ?2",
            params![to, from],
        )?;
        if reverse == 1 {
            tx.execute(
                "INSERT INTO friendships (peer_a, peer_b, created_at) VALUES (?1, ?2, ?3)",
                params![a, b, now],
            )?;
            tx.commit()?;
            return Ok(Ok(RequestOutcome::Accepted));
        }
        if exists(
            &tx,
            "SELECT 1 FROM friend_requests WHERE from_peer = ?1 AND to_peer = ?2",
            params![from, to],
        )? {
            return Ok(Ok(RequestOutcome::Pending));
        }
        let pending: i64 = tx.query_row(
            "SELECT COUNT(*) FROM friend_requests WHERE from_peer = ?1",
            params![from],
            |r| r.get(0),
        )?;
        if pending >= MAX_PENDING_OUT {
            return Ok(Err(FriendError::TooManyPending));
        }
        tx.execute(
            "INSERT INTO friend_requests (from_peer, to_peer, created_at) VALUES (?1, ?2, ?3)",
            params![from, to, now],
        )?;
        tx.commit()?;
        Ok(Ok(RequestOutcome::Pending))
    }

    /// `me`'ye `from`'dan gelen isteği kabul eder ya da reddeder.
    pub fn respond(
        &self,
        me: &str,
        from: &str,
        accept: bool,
        now: i64,
    ) -> Result<Result<(), FriendError>, DbError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let removed = tx.execute(
            "DELETE FROM friend_requests WHERE from_peer = ?1 AND to_peer = ?2",
            params![from, me],
        )?;
        if removed != 1 {
            return Ok(Err(FriendError::NoSuchRequest));
        }
        if accept {
            let (a, b) = pair(me, from);
            tx.execute(
                "INSERT OR IGNORE INTO friendships (peer_a, peer_b, created_at) VALUES (?1, ?2, ?3)",
                params![a, b, now],
            )?;
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Bekleyen istekler: (gelen, giden).
    pub fn pending_requests(&self, me: &str) -> Result<(Vec<PeerEntry>, Vec<PeerEntry>), DbError> {
        let incoming = self.peer_entries(
            "SELECT a.peer_id, a.identity, a.nickname, r.created_at FROM friend_requests r \
             JOIN accounts a ON a.peer_id = r.from_peer WHERE r.to_peer = ?1 ORDER BY r.created_at",
            me,
        )?;
        let outgoing = self.peer_entries(
            "SELECT a.peer_id, a.identity, a.nickname, r.created_at FROM friend_requests r \
             JOIN accounts a ON a.peer_id = r.to_peer WHERE r.from_peer = ?1 ORDER BY r.created_at",
            me,
        )?;
        Ok((incoming, outgoing))
    }

    pub fn friends(&self, me: &str) -> Result<Vec<PeerEntry>, DbError> {
        self.peer_entries(
            "SELECT a.peer_id, a.identity, a.nickname, f.created_at FROM friendships f \
             JOIN accounts a ON a.peer_id = CASE WHEN f.peer_a = ?1 THEN f.peer_b ELSE f.peer_a END \
             WHERE f.peer_a = ?1 OR f.peer_b = ?1 ORDER BY a.nickname, a.peer_id",
            me,
        )
    }

    /// Push jetonunu kaydeder (`None`: siler). Hesap yoksa bir şey yapmaz.
    pub fn set_push_token(
        &self,
        peer_id: &str,
        platform: &str,
        token: Option<&str>,
        now: i64,
    ) -> Result<(), DbError> {
        let conn = self.conn();
        match token {
            Some(t) => {
                conn.execute(
                    "INSERT INTO push_tokens (peer_id, platform, token, updated_at) \
                     SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM accounts WHERE peer_id = ?1) \
                     ON CONFLICT(peer_id) DO UPDATE SET platform = ?2, token = ?3, updated_at = ?4",
                    params![peer_id, platform, t, now],
                )?;
            }
            None => {
                conn.execute(
                    "DELETE FROM push_tokens WHERE peer_id = ?1",
                    params![peer_id],
                )?;
            }
        }
        Ok(())
    }

    /// Hesabın push jetonu (platform, jeton).
    pub fn push_token(&self, peer_id: &str) -> Result<Option<(String, String)>, DbError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT platform, token FROM push_tokens WHERE peer_id = ?1",
                params![peer_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Geçersiz olduğu anlaşılan jetonu siler (FCM "UNREGISTERED"); yalnızca hâlâ aynıysa.
    pub fn drop_push_token(&self, peer_id: &str, token: &str) -> Result<(), DbError> {
        self.conn().execute(
            "DELETE FROM push_tokens WHERE peer_id = ?1 AND token = ?2",
            params![peer_id, token],
        )?;
        Ok(())
    }

    pub fn are_friends(&self, x: &str, y: &str) -> Result<bool, DbError> {
        let (a, b) = pair(x, y);
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM friendships WHERE peer_a = ?1 AND peer_b = ?2",
                params![a, b],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    fn peer_entries(&self, sql: &str, me: &str) -> Result<Vec<PeerEntry>, DbError> {
        let conn = self.conn();
        let mut st = conn.prepare(sql)?;
        let rows = st.query_map(params![me], |r| {
            Ok(PeerEntry {
                peer_id: r.get(0)?,
                identity: r.get(1)?,
                nickname: r.get(2)?,
                since: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Tutarlı bir kopya yazar (`VACUUM INTO`; sunucu çalışırken güvenli). Hedef var olmamalı.
    pub fn backup_to(&self, path: &Path) -> Result<(), DbError> {
        self.conn()
            .execute("VACUUM INTO ?1", params![path.to_string_lossy()])?;
        Ok(())
    }

    pub fn touch(&self, peer_id: &str, now: i64) -> Result<(), DbError> {
        self.conn().execute(
            "UPDATE accounts SET last_seen = ?2 WHERE peer_id = ?1",
            params![peer_id, now],
        )?;
        Ok(())
    }
}

/// Arkadaşlık satırı sırası: `peer_a < peer_b`.
fn pair<'a>(x: &'a str, y: &'a str) -> (&'a str, &'a str) {
    if x < y {
        (x, y)
    } else {
        (y, x)
    }
}

fn exists(
    tx: &rusqlite::Transaction<'_>,
    sql: &str,
    p: impl rusqlite::Params,
) -> Result<bool, DbError> {
    Ok(tx.query_row(sql, p, |_| Ok(())).optional()?.is_some())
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
    fn friend_requests_flow() {
        let db = Db::open_in_memory().unwrap();
        for p in ["A", "B", "C"] {
            db.register(
                p,
                p.as_bytes(),
                None,
                Some(&format!("n{p}").to_lowercase()),
                1,
            )
            .unwrap()
            .unwrap();
        }
        assert_eq!(
            db.friend_request("A", "A", 2).unwrap(),
            Err(FriendError::SelfRequest)
        );
        assert_eq!(
            db.friend_request("A", "Z", 2).unwrap(),
            Err(FriendError::NotFound)
        );
        assert_eq!(
            db.friend_request("A", "B", 2).unwrap(),
            Ok(RequestOutcome::Pending)
        );
        // Tekrar göndermek sorun değil, çift kayıt olmaz.
        assert_eq!(
            db.friend_request("A", "B", 3).unwrap(),
            Ok(RequestOutcome::Pending)
        );
        let (inc, out) = db.pending_requests("B").unwrap();
        assert_eq!(inc.len(), 1);
        assert_eq!(inc[0].peer_id, "A");
        assert_eq!(inc[0].nickname.as_deref(), Some("na"));
        assert!(out.is_empty());
        assert_eq!(db.pending_requests("A").unwrap().1[0].peer_id, "B");

        // Yalnızca isteği alan kabul edebilir.
        assert_eq!(
            db.respond("A", "B", true, 4).unwrap(),
            Err(FriendError::NoSuchRequest)
        );
        assert_eq!(db.respond("B", "A", true, 4).unwrap(), Ok(()));
        assert!(db.are_friends("A", "B").unwrap() && db.are_friends("B", "A").unwrap());
        assert_eq!(db.friends("A").unwrap()[0].peer_id, "B");
        assert_eq!(db.friends("B").unwrap()[0].peer_id, "A");
        assert_eq!(db.friends("B").unwrap()[0].since, 4);
        assert!(db.pending_requests("B").unwrap().0.is_empty());
        assert_eq!(
            db.friend_request("B", "A", 5).unwrap(),
            Err(FriendError::AlreadyFriends)
        );

        // Ret: istek silinir, arkadaşlık olmaz; yeniden istenebilir.
        db.friend_request("C", "A", 6).unwrap().unwrap();
        assert_eq!(db.respond("A", "C", false, 7).unwrap(), Ok(()));
        assert!(!db.are_friends("A", "C").unwrap());
        assert_eq!(
            db.respond("A", "C", true, 7).unwrap(),
            Err(FriendError::NoSuchRequest)
        );

        // Karşılıklı istek: ikincisi otomatik kabul.
        db.friend_request("C", "B", 8).unwrap().unwrap();
        assert_eq!(
            db.friend_request("B", "C", 9).unwrap(),
            Ok(RequestOutcome::Accepted)
        );
        assert!(db.are_friends("C", "B").unwrap());
        assert!(db.pending_requests("C").unwrap().1.is_empty());
        assert_eq!(db.friends("B").unwrap().len(), 2);
    }

    #[test]
    fn pending_request_cap() {
        let db = Db::open_in_memory().unwrap();
        db.register("A", b"a", None, None, 1).unwrap().unwrap();
        for i in 0..MAX_PENDING_OUT {
            let p = format!("P{i}");
            db.register(&p, b"x", None, None, 1).unwrap().unwrap();
            db.friend_request("A", &p, 2).unwrap().unwrap();
        }
        db.register("Q", b"x", None, None, 1).unwrap().unwrap();
        assert_eq!(
            db.friend_request("A", "Q", 3).unwrap(),
            Err(FriendError::TooManyPending)
        );
        // Gelen istek sınıra takılmaz.
        assert_eq!(
            db.friend_request("Q", "A", 3).unwrap(),
            Ok(RequestOutcome::Pending)
        );
    }

    #[test]
    fn delete_account_cascades_and_holds_nickname() {
        let db = Db::open_in_memory().unwrap();
        let code = db.create_invite(1, 3_600).unwrap();
        db.register("A", b"a", Some(&code), Some("ali"), 1)
            .unwrap()
            .unwrap();
        for (p, n) in [("B", "bob"), ("C", "cem"), ("D", "dan")] {
            db.register(p, p.as_bytes(), None, Some(n), 1)
                .unwrap()
                .unwrap();
        }
        db.friend_request("A", "B", 2).unwrap().unwrap();
        db.respond("B", "A", true, 3).unwrap().unwrap();
        db.friend_request("A", "C", 4).unwrap().unwrap(); // giden
        db.friend_request("D", "A", 5).unwrap().unwrap(); // gelen
        db.friend_request("B", "C", 6).unwrap().unwrap(); // başkalarının isteği kalmalı
                                                          // Önceki adından kalan bekletme de silinmeden kalır.
        db.set_nickname("A", "ali2", 7).unwrap().unwrap();
        db.set_nickname("A", "ali", 8).unwrap().unwrap();

        let t = 100;
        let d = db.delete_account("A", t).unwrap().unwrap();
        assert_eq!(d.nickname.as_deref(), Some("ali"));
        assert_eq!(d.friends, vec!["B".to_string()]);
        assert_eq!(d.requests, 2);
        assert!(db.account("A").unwrap().is_none());
        assert!(db.find_by_nickname("ali").unwrap().is_none());
        assert!(db.friends("B").unwrap().is_empty());
        assert!(!db.are_friends("A", "B").unwrap());
        assert!(db.pending_requests("C").unwrap().0.len() == 1, "B→C kalır");
        assert!(db.pending_requests("D").unwrap().1.is_empty());
        // Yeniden silmek: hesap yok, hata da yok.
        assert_eq!(db.delete_account("A", t + 1).unwrap(), None);
        // Silinen hesaba istek gönderilemez.
        assert_eq!(
            db.friend_request("B", "A", t).unwrap(),
            Err(FriendError::NotFound)
        );

        // Davet kaydı kalır: kod yeniden kullanılamaz.
        assert_eq!(db.list_invites().unwrap()[0].used_by.as_deref(), Some("A"));
        assert_eq!(
            db.register("X", b"x", Some(&code), None, t).unwrap(),
            Err(RegisterError::InvalidInvite)
        );

        // Nickname 30 gün başkasına verilmez.
        assert_eq!(
            db.register("E", b"e", None, Some("ali"), t + NICKNAME_HOLD_SECS - 1)
                .unwrap(),
            Err(RegisterError::NicknameTaken)
        );
        assert_eq!(
            db.set_nickname("B", "ali", t + 1).unwrap(),
            Err(SetNicknameError::NicknameTaken)
        );
        // Aynı kimlik yeniden kayıt olursa adını geri alır; arkadaşlıklar geri gelmez.
        db.register("A", b"a", None, Some("ali"), t + 10)
            .unwrap()
            .unwrap();
        assert_eq!(db.find_by_nickname("ali").unwrap().unwrap().peer_id, "A");
        assert!(db.friends("A").unwrap().is_empty());

        // Yeniden silinir; bekletme süresi dolunca başkası alabilir.
        let t2 = t + 20;
        db.delete_account("A", t2).unwrap().unwrap();
        assert_eq!(
            db.set_nickname("B", "ali", t2 + NICKNAME_HOLD_SECS - 1)
                .unwrap(),
            Err(SetNicknameError::NicknameTaken)
        );
        assert_eq!(
            db.set_nickname("B", "ali", t2 + NICKNAME_HOLD_SECS)
                .unwrap(),
            Ok(())
        );
    }

    #[test]
    fn delete_account_without_nickname_and_list() {
        let db = Db::open_in_memory().unwrap();
        db.register("P1", b"1", None, None, 5).unwrap().unwrap();
        db.register("P2", b"2", None, Some("t_bir"), 6)
            .unwrap()
            .unwrap();
        db.register("P3", b"3", None, Some("tx_iki"), 7)
            .unwrap()
            .unwrap();
        db.register("P4", b"4", None, Some("e2e_uc"), 8)
            .unwrap()
            .unwrap();
        let all = db.list_accounts(None).unwrap();
        let nicks: Vec<_> = all.iter().map(|a| a.nickname.as_deref()).collect();
        assert_eq!(
            nicks,
            vec![Some("e2e_uc"), Some("t_bir"), Some("tx_iki"), None]
        );
        assert_eq!(all[1].created_at, 6);
        assert_eq!(all[1].last_seen, Some(6));
        // `_` joker değil: "t_" yalnızca "t_bir"i bulur.
        let t: Vec<_> = db
            .list_accounts(Some("t_"))
            .unwrap()
            .into_iter()
            .map(|a| a.peer_id)
            .collect();
        assert_eq!(t, vec!["P2".to_string()]);
        let d = db.delete_account("P1", 9).unwrap().unwrap();
        assert_eq!(d.nickname, None);
        assert_eq!(db.list_accounts(None).unwrap().len(), 3);
    }

    #[test]
    fn migrates_v2_database_for_deletion() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(&format!("{SCHEMA}{SCHEMA_V2} PRAGMA user_version = 2;"))
            .unwrap();
        conn.execute_batch(
            "INSERT INTO accounts (peer_id, identity, nickname, created_at) VALUES ('A', x'00', 'ali', 1);
             INSERT INTO invites (code, created_at, expires_at, used_by, used_at) VALUES ('K', 1, 9, 'A', 2);
             INSERT INTO nickname_holds (nickname, peer_id, released_at) VALUES ('eski', 'A', 1);",
        )
        .unwrap();
        let db = Db::init(conn).unwrap();
        let v: i64 = db
            .conn()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        // Yabancı anahtar kalmadı: hesap silinir, davet ve bekletmeler durur.
        db.delete_account("A", 10).unwrap().unwrap();
        assert_eq!(db.list_invites().unwrap()[0].used_by.as_deref(), Some("A"));
        let holds: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM nickname_holds", [], |r| r.get(0))
            .unwrap();
        assert_eq!(holds, 2);
    }

    #[test]
    fn backup_is_a_consistent_copy() {
        let dir = std::env::temp_dir().join(format!("hop-db-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("hop.db")).unwrap();
        db.register("A", b"x", None, Some("ali"), 1)
            .unwrap()
            .unwrap();
        let bak = dir.join("yedek.db");
        db.backup_to(&bak).unwrap();
        // Yedekten sonraki değişiklik yedekte yok; yedek açılabilir ve şema güncel.
        db.register("B", b"y", None, None, 2).unwrap().unwrap();
        let copy = Db::open(&bak).unwrap();
        assert_eq!(copy.find_by_nickname("ali").unwrap().unwrap().peer_id, "A");
        assert!(copy.account("B").unwrap().is_none());
        // Var olan dosyanın üzerine yazmaz.
        assert!(db.backup_to(&bak).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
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
