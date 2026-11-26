//! Giden kutusu ve süreli mesajlar (#37, Faz 5.2 — `docs/FAZ5-PLAN.md` K12–K14).
//!
//! Mesaj içeriği **yalnızca bu cihazda** durur; sunucuya uğramaz. Faz 5'ten beri:
//!
//! - **Gelen mesajlar diske yazılmaz** (düğümün belleğinde, süresi dolunca ya da çıkışta
//!   silinir). Yeniden gönderimde çift göstermemek için yalnızca **kimlikler** saklanır
//!   (`seen/`, içerik yok, 7 gün).
//! - **Giden kutusu şifreli** (`hop_core::sealed`, anahtar kimlikten türetilir): teslim
//!   edilmemiş mesajlar teslim edilene kadar, teslim edilenler ömrü dolana kadar durur;
//!   düğüm açılırken ve kapanırken teslim edilmişler silinir.
//!
//! ```text
//! ~/.hop/outbox/<PeerId>   şifreli; çözülünce satır başına:
//!                          <id> <yazılma_ms> <q|s|d> <teslim_ms|-> <metin base64url>
//!                          <ömür_sn> <yanıt_id|-> <alıntı base64url|->
//! ~/.hop/seen/<PeerId>     <id> <silinme_ms>        (yalnızca kimlik)
//! ```
//!
//! Durumlar: `q` ⏳ kuyrukta (karşı taraf erişilemedi), `s` ✓ karşıya gönderildi (makbuz
//! bekleniyor), `d` ✓✓ karşı tarafın cihazına ulaştı (makbuz geldi). Makbuzu gelmeyen
//! mesajlar sonraki bağlantıda yeniden gönderilir. Eski şifresiz giden kutusu ilk okumada
//! şifrelenir; eski düz metin `inbox/` klasörü silinir. Dosyalar 0600, klasörler 0700.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hop_core::app::{AppMsg, MsgId, Reply};
use hop_core::identity::Identity;
use hop_core::sealed;
use zeroize::Zeroizing;

/// Görülen mesaj kimliklerinin saklanma süresi (yeniden gönderim bundan geç gelmez).
const SEEN_KEEP_MS: u64 = 7 * 24 * 3600 * 1000;

/// Giden kutusu dosyalarına aynı anda tek yazıcı (oturum görevleri + düğüm).
static OUTBOX_LOCK: Mutex<()> = Mutex::new(());

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn new_id() -> MsgId {
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).expect("işletim sisteminin rastgele sayı üreteci");
    id
}

pub fn id_hex(id: &MsgId) -> String {
    HEXLOWER.encode(id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Sent,
    Delivered,
}

impl Status {
    pub fn mark(self) -> &'static str {
        match self {
            Status::Queued => "⏳",
            Status::Sent => "✓",
            Status::Delivered => "✓✓",
        }
    }

    fn code(self) -> &'static str {
        match self {
            Status::Queued => "q",
            Status::Sent => "s",
            Status::Delivered => "d",
        }
    }
}

/// Varsayılan mesaj ömrü: teslimden sonra 5 dk (Faz 5, K12).
pub const DEFAULT_TTL_S: u32 = 300;

/// Gönderilecek mesaj: metin, ömür, yanıtladığı mesaj.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub text: String,
    /// Teslimden sonra ömür (sn); 0 = süresiz (yine de çıkışta silinir).
    pub ttl_s: u32,
    pub reply: Option<Reply>,
}

impl Draft {
    /// Varsayılan ömürlü, yanıtsız.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ttl_s: DEFAULT_TTL_S,
            reply: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutItem {
    pub id: MsgId,
    pub created_ms: u64,
    pub status: Status,
    pub delivered_ms: Option<u64>,
    pub text: String,
    pub ttl_s: u32,
    pub reply: Option<Reply>,
}

impl OutItem {
    /// Gönderilecek uygulama mesajı.
    pub fn to_msg(&self) -> AppMsg {
        AppMsg::Text {
            id: self.id,
            sent_at_ms: self.created_ms,
            ttl_s: self.ttl_s,
            reply: self.reply.clone(),
            text: self.text.clone(),
        }
    }

    /// Silineceği an (teslim edildiyse ve ömrü varsa).
    pub fn expires_ms(&self) -> Option<u64> {
        match (self.delivered_ms, self.ttl_s) {
            (Some(d), t) if t > 0 => Some(d + u64::from(t) * 1000),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Mailbox {
    dir: PathBuf,
    key: Arc<Zeroizing<[u8; 32]>>,
}

impl Mailbox {
    /// `home`: `~/.hop`. Anahtar kimlikten türetilir. Eski düz metin gelen kutusu silinir.
    pub fn new(home: &Path, identity: &Identity) -> Self {
        let legacy_inbox = home.join("inbox");
        if legacy_inbox.exists() {
            if let Err(e) = fs::remove_dir_all(&legacy_inbox) {
                tracing::warn!("eski gelen kutusu silinemedi: {e}");
            }
        }
        Self {
            dir: home.to_path_buf(),
            key: Arc::new(identity.storage_key("outbox")),
        }
    }

    fn outbox_path(&self, peer: &str) -> PathBuf {
        self.dir.join("outbox").join(peer)
    }

    fn seen_path(&self, peer: &str) -> PathBuf {
        self.dir.join("seen").join(peer)
    }

    fn aad(peer: &str) -> Vec<u8> {
        format!("hop/outbox/{peer}").into_bytes()
    }

    pub fn outbox(&self, peer: &str) -> Result<Vec<OutItem>> {
        let path = self.outbox_path(peer);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read(&path)?;
        let (text, legacy) = if sealed::is_sealed(&raw) {
            let plain = sealed::open(&self.key, &Self::aad(peer), &raw)
                .with_context(|| format!("giden kutusu açılamadı ({peer})"))?;
            (String::from_utf8(plain)?, false)
        } else {
            (String::from_utf8(raw)?, true)
        };
        let items = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| parse_out(l).with_context(|| format!("giden kutusu bozuk ({peer})")))
            .collect::<Result<Vec<_>>>()?;
        if legacy {
            // Faz 5 öncesi düz metin: şifreli olarak yeniden yaz.
            self.save_outbox(peer, &items)?;
        }
        Ok(items)
    }

    fn save_outbox(&self, peer: &str, items: &[OutItem]) -> Result<()> {
        let path = self.outbox_path(peer);
        if items.is_empty() {
            if path.exists() {
                fs::remove_file(&path)?;
            }
            return Ok(());
        }
        let lines: Vec<String> = items
            .iter()
            .map(|i| {
                format!(
                    "{} {} {} {} {} {} {} {}",
                    id_hex(&i.id),
                    i.created_ms,
                    i.status.code(),
                    i.delivered_ms.map_or("-".into(), |d| d.to_string()),
                    BASE64URL_NOPAD.encode(i.text.as_bytes()),
                    i.ttl_s,
                    i.reply.as_ref().map_or("-".into(), |r| id_hex(&r.id)),
                    i.reply
                        .as_ref()
                        .map_or("-".into(), |r| BASE64URL_NOPAD.encode(r.snippet.as_bytes())),
                )
            })
            .collect();
        let plain = Zeroizing::new(lines.join("\n").into_bytes());
        write_private(&path, &sealed::seal(&self.key, &Self::aad(peer), &plain))
    }

    /// Giden kutusunu kilit altında değiştirir.
    fn update<T>(&self, peer: &str, f: impl FnOnce(&mut Vec<OutItem>) -> T) -> Result<T> {
        let _g = OUTBOX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.outbox(peer)?;
        let before = items.clone();
        let out = f(&mut items);
        if items != before {
            self.save_outbox(peer, &items)?;
        }
        Ok(out)
    }

    /// Kuyruğa ⏳ olarak ekler.
    pub fn enqueue(&self, peer: &str, draft: &Draft) -> Result<MsgId> {
        Ok(self.add(peer, draft, Status::Queued)?.id)
    }

    /// Canlı sohbette gönderilen mesaj: makbuz gelene kadar ✓ olarak tutulur (oturum
    /// koparsa sonraki bağlantıda yeniden gönderilir).
    pub fn record_sent(&self, peer: &str, draft: &Draft) -> Result<OutItem> {
        self.add(peer, draft, Status::Sent)
    }

    fn add(&self, peer: &str, draft: &Draft, status: Status) -> Result<OutItem> {
        let item = OutItem {
            id: new_id(),
            created_ms: now_ms(),
            status,
            delivered_ms: None,
            text: draft.text.clone(),
            ttl_s: draft.ttl_s,
            reply: draft.reply.clone(),
        };
        let it = item.clone();
        self.update(peer, move |items| items.push(it))?;
        Ok(item)
    }

    /// Makbuzu gelmemiş mesajlar (⏳ ve ✓), yazılma sırasıyla.
    pub fn undelivered(&self, peer: &str) -> Result<Vec<OutItem>> {
        Ok(self
            .outbox(peer)?
            .into_iter()
            .filter(|i| i.status != Status::Delivered)
            .collect())
    }

    pub fn mark_sent(&self, peer: &str, ids: &[MsgId]) -> Result<()> {
        self.update(peer, |items| {
            for i in items.iter_mut() {
                if i.status == Status::Queued && ids.contains(&i.id) {
                    i.status = Status::Sent;
                }
            }
        })
    }

    /// Makbuz geldi. Durum değiştiyse mesajı döner.
    pub fn mark_delivered(&self, peer: &str, id: &MsgId) -> Result<Option<OutItem>> {
        self.update(peer, |items| {
            let item = items
                .iter_mut()
                .find(|i| &i.id == id && i.status != Status::Delivered)?;
            item.status = Status::Delivered;
            item.delivered_ms = Some(now_ms());
            Some(item.clone())
        })
    }

    /// Ömrü dolan teslim edilmiş mesajları siler; silinenlerin kimlikleri.
    pub fn purge_expired(&self, peer: &str, now: u64) -> Result<Vec<MsgId>> {
        self.update(peer, |items| {
            let gone: Vec<MsgId> = items
                .iter()
                .filter(|i| i.expires_ms().is_some_and(|e| e <= now))
                .map(|i| i.id)
                .collect();
            items.retain(|i| !gone.contains(&i.id));
            gone
        })
    }

    /// Teslim edilmiş bütün mesajları siler (düğüm açılırken/kapanırken: önceki
    /// çalışmanın sohbetleri kalmaz). Teslim edilmemişler durur.
    pub fn purge_delivered(&self) -> Result<()> {
        for peer in self.outbox_peers()? {
            self.update(&peer, |items| {
                items.retain(|i| i.status != Status::Delivered)
            })?;
        }
        Ok(())
    }

    /// Giden kutusu olan bütün kişiler (PeerId).
    pub fn outbox_peers(&self) -> Result<Vec<String>> {
        list_dir(&self.dir.join("outbox"))
    }

    /// Gelen mesaj kimliğini kaydeder. Daha önce görüldüyse (yeniden gönderim) `false`.
    /// İçerik saklanmaz.
    pub fn mark_seen(&self, peer: &str, id: &MsgId) -> Result<bool> {
        let _g = OUTBOX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.seen_path(peer);
        let now = now_ms();
        let hex = id_hex(id);
        let mut lines: Vec<String> = read_lines(&path)?
            .into_iter()
            .filter(|l| {
                l.split_once(' ')
                    .and_then(|(_, t)| t.parse::<u64>().ok())
                    .is_some_and(|t| t > now)
            })
            .collect();
        if lines
            .iter()
            .any(|l| l.split(' ').next() == Some(hex.as_str()))
        {
            return Ok(false);
        }
        lines.push(format!("{hex} {}", now + SEEN_KEEP_MS));
        let mut text = lines.join("\n");
        text.push('\n');
        write_private(&path, text.as_bytes())?;
        Ok(true)
    }
}

pub(crate) fn parse_id(s: &str) -> Result<MsgId> {
    HEXLOWER
        .decode(s.as_bytes())
        .ok()
        .and_then(|v| v.try_into().ok())
        .context("geçersiz mesaj kimliği")
}

pub(crate) fn parse_text(s: &str) -> Result<String> {
    Ok(String::from_utf8(BASE64URL_NOPAD.decode(s.as_bytes())?)?)
}

fn parse_out(line: &str) -> Result<OutItem> {
    let f: Vec<&str> = line.split(' ').collect();
    // 5 alan: Faz 5 öncesi (süresiz, yanıtsız); 8 alan: + ömür, yanıt kimliği, alıntı.
    anyhow::ensure!(f.len() == 5 || f.len() == 8, "alan sayısı");
    let (ttl_s, reply) = if f.len() == 8 {
        let reply = match (f[6], f[7]) {
            ("-", _) => None,
            (id, snip) => Some(Reply {
                id: parse_id(id)?,
                snippet: parse_text(snip)?,
            }),
        };
        (f[5].parse()?, reply)
    } else {
        (0, None)
    };
    Ok(OutItem {
        ttl_s,
        reply,
        id: parse_id(f[0])?,
        created_ms: f[1].parse()?,
        status: match f[2] {
            "q" => Status::Queued,
            "s" => Status::Sent,
            "d" => Status::Delivered,
            _ => anyhow::bail!("durum"),
        },
        delivered_ms: match f[3] {
            "-" => None,
            d => Some(d.parse()?),
        },
        text: parse_text(f[4])?,
    })
}

fn read_lines(path: &Path) -> Result<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(fs::read_to_string(path)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect())
}

fn list_dir(dir: &Path) -> Result<Vec<String>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out: Vec<String> = fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".tmp"))
        .collect();
    out.sort();
    Ok(out)
}

/// Atomik yazma (geçici dosya + yeniden adlandırma), 0600; klasör 0700.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().expect("dosyanın klasörü var");
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    std::io::Write::write_all(&mut opts.open(&tmp)?, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident() -> Identity {
        Identity::from_secrets(&[7; 32], &[8; 32], 1)
    }

    fn mailbox(tag: &str) -> (Mailbox, PathBuf) {
        let d = std::env::temp_dir().join(format!("hop-mail-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        (Mailbox::new(&d, &ident()), d)
    }

    #[test]
    fn outbox_lifecycle() {
        let (m, d) = mailbox("out");
        let a = m.enqueue("BOB", &Draft::new("ilk mesaj")).unwrap();
        let b = m
            .enqueue("BOB", &Draft::new("ikinci, boşluk ve ünicode 👋"))
            .unwrap();
        let c = m.record_sent("BOB", &Draft::new("canlı")).unwrap().id;
        let u = m.undelivered("BOB").unwrap();
        assert_eq!(u.len(), 3);
        assert_eq!(u[1].text, "ikinci, boşluk ve ünicode 👋");
        assert_eq!(u[0].status, Status::Queued);
        assert_eq!(u[2].status, Status::Sent);

        m.mark_sent("BOB", &[a, b]).unwrap();
        assert!(m
            .outbox("BOB")
            .unwrap()
            .iter()
            .all(|i| i.status == Status::Sent));
        let done = m.mark_delivered("BOB", &a).unwrap().unwrap();
        assert_eq!(done.text, "ilk mesaj");
        let exp = done.expires_ms().unwrap();
        assert_eq!(
            exp,
            done.delivered_ms.unwrap() + u64::from(DEFAULT_TTL_S) * 1000
        );
        // İkinci makbuz bir şey değiştirmez.
        assert!(m.mark_delivered("BOB", &a).unwrap().is_none());
        assert!(m.mark_delivered("BOB", &new_id()).unwrap().is_none());
        let u = m.undelivered("BOB").unwrap();
        assert_eq!(u.iter().map(|i| i.id).collect::<Vec<_>>(), vec![b, c]);
        assert_eq!(m.outbox_peers().unwrap(), vec!["BOB".to_string()]);

        // Süresi dolmadan silinmez; dolunca yalnızca o silinir.
        assert!(m.purge_expired("BOB", exp - 1).unwrap().is_empty());
        assert_eq!(m.purge_expired("BOB", exp).unwrap(), vec![a]);
        assert_eq!(m.outbox("BOB").unwrap().len(), 2);
        fs::remove_dir_all(d).unwrap();
    }

    /// K13: giden kutusu diskte şifreli; içerik düz metin olarak görünmez; başka kimlikle
    /// açılamaz; teslim edilenler `purge_delivered` ile gider, bekleyenler kalır.
    #[test]
    fn outbox_is_encrypted_and_purged_on_exit() {
        let (m, d) = mailbox("enc");
        let a = m.enqueue("ALI", &Draft::new("çok gizli")).unwrap();
        m.record_sent("ALI", &Draft::new("bu da gizli")).unwrap();
        let raw = fs::read(d.join("outbox/ALI")).unwrap();
        assert!(sealed::is_sealed(&raw));
        assert!(!raw.windows(4).any(|w| w == b"gizl"));
        assert!(!String::from_utf8_lossy(&raw)
            .contains(&BASE64URL_NOPAD.encode("çok gizli".as_bytes())));
        let other = Mailbox::new(&d, &Identity::from_secrets(&[1; 32], &[8; 32], 1));
        assert!(other.outbox("ALI").is_err());

        m.mark_delivered("ALI", &a).unwrap();
        m.purge_delivered().unwrap();
        let left = m.outbox("ALI").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].text, "bu da gizli");
        // Hepsi gidince dosya da silinir.
        let id = left[0].id;
        m.mark_delivered("ALI", &id).unwrap();
        m.purge_delivered().unwrap();
        assert!(!d.join("outbox/ALI").exists());
        fs::remove_dir_all(d).unwrap();
    }

    /// Faz 5 öncesi düz metin giden kutusu okunur ve şifreli yeniden yazılır; eski düz
    /// metin gelen kutusu silinir (K14).
    #[test]
    fn legacy_plaintext_is_migrated_and_inbox_removed() {
        let d = std::env::temp_dir().join(format!("hop-mail-legacy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let id = new_id();
        let old = format!(
            "{} 7 q - {}\n",
            id_hex(&id),
            BASE64URL_NOPAD.encode(b"eski")
        );
        write_private(&d.join("outbox/ESKI"), old.as_bytes()).unwrap();
        write_private(&d.join("inbox/ESKI"), b"x 1 2 Z2l6bGk\n").unwrap();
        let m = Mailbox::new(&d, &ident());
        assert!(!d.join("inbox").exists());
        let o = m.outbox("ESKI").unwrap();
        assert_eq!((o[0].id, o[0].text.as_str(), o[0].ttl_s), (id, "eski", 0));
        assert!(sealed::is_sealed(&fs::read(d.join("outbox/ESKI")).unwrap()));
        assert_eq!(m.outbox("ESKI").unwrap(), o);
        fs::remove_dir_all(d).unwrap();
    }

    /// Faz 5.1: ömür ve yanıt giden kutusunda saklanır (kuyruktan yeniden gönderilince
    /// kaybolmaz).
    #[test]
    fn outbox_keeps_ttl_and_reply() {
        let (m, d) = mailbox("v2");
        let quoted = new_id();
        let draft = Draft {
            text: "evet".into(),
            ttl_s: 120,
            reply: Some(Reply::new(quoted, "yarın gel mi?")),
        };
        let id = m.enqueue("ALI", &draft).unwrap();
        let empty_quote = Draft {
            text: "boş alıntı".into(),
            ttl_s: 0,
            reply: Some(Reply::new(quoted, "")),
        };
        m.enqueue("ALI", &empty_quote).unwrap();
        let u = m.undelivered("ALI").unwrap();
        assert_eq!((u[0].id, u[0].ttl_s), (id, 120));
        assert_eq!(u[0].reply, draft.reply);
        assert_eq!(u[1].reply, empty_quote.reply);
        match u[0].to_msg() {
            AppMsg::Text {
                ttl_s, reply, text, ..
            } => {
                assert_eq!(
                    (ttl_s, reply, text.as_str()),
                    (120, draft.reply.clone(), "evet")
                )
            }
            other => panic!("{other:?}"),
        }
        // Süresiz mesajın silinme anı yok.
        let id0 = u[1].id;
        assert_eq!(
            m.mark_delivered("ALI", &id0).unwrap().unwrap().expires_ms(),
            None
        );
        fs::remove_dir_all(d).unwrap();
    }

    /// Gelen mesajın yalnızca kimliği tutulur (çift göstermemek için); içerik yok.
    #[test]
    fn seen_ids_dedup_without_content() {
        let (m, d) = mailbox("seen");
        let id = new_id();
        assert!(m.mark_seen("ALI", &id).unwrap());
        assert!(!m.mark_seen("ALI", &id).unwrap(), "yeniden gönderim");
        assert!(m.mark_seen("ALI", &new_id()).unwrap());
        assert!(m.mark_seen("VELI", &id).unwrap(), "kişi başına");
        let f = fs::read_to_string(d.join("seen/ALI")).unwrap();
        assert_eq!(f.lines().count(), 2);
        assert!(f.lines().all(|l| l.split(' ').count() == 2));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(d.join("seen/ALI"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(d).unwrap();
    }
}
