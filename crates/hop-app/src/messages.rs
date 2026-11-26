//! Giden ve gelen kutusu (#37). Mesaj içeriği **yalnızca bu cihazda** durur; sunucuya
//! uğramaz.
//!
//! ```text
//! ~/.hop/outbox/<PeerId>   <id> <yazılma_ms> <q|s|d> <teslim_ms|-> <metin base64url>
//!                           <ömür_sn> <yanıt_id|-> <alıntı base64url|->   (Faz 5.1; eski satırlar 5 alan)
//! ~/.hop/inbox/<PeerId>    <id> <gönderilme_ms> <alınma_ms> <metin base64url>
//! ```
//!
//! Durumlar: `q` ⏳ kuyrukta (karşı taraf erişilemedi), `s` ✓ karşıya gönderildi (makbuz
//! bekleniyor), `d` ✓✓ karşı tarafın cihazına ulaştı (makbuz geldi). Makbuzu gelmeyen
//! mesajlar sonraki bağlantıda yeniden gönderilir; alıcı kimliğe bakıp çift kaydetmez.
//! Teslim edilmiş giden mesajlar 7 gün sonra silinir. Dosyalar 0600, klasörler 0700.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hop_core::app::{AppMsg, MsgId, Reply};

const DELIVERED_KEEP_MS: u64 = 7 * 24 * 3600 * 1000;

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
    /// Teslimden sonra ömür (sn); 0 = süresiz.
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InItem {
    pub id: MsgId,
    pub sent_ms: u64,
    pub received_ms: u64,
    pub text: String,
}

pub struct Mailbox {
    dir: PathBuf,
}

impl Mailbox {
    /// `home`: `~/.hop`.
    pub fn new(home: &Path) -> Self {
        Self {
            dir: home.to_path_buf(),
        }
    }

    fn outbox_path(&self, peer: &str) -> PathBuf {
        self.dir.join("outbox").join(peer)
    }

    fn inbox_path(&self, peer: &str) -> PathBuf {
        self.dir.join("inbox").join(peer)
    }

    pub fn outbox(&self, peer: &str) -> Result<Vec<OutItem>> {
        read_lines(&self.outbox_path(peer))?
            .iter()
            .map(|l| parse_out(l).with_context(|| format!("giden kutusu bozuk ({peer})")))
            .collect()
    }

    fn save_outbox(&self, peer: &str, items: &[OutItem]) -> Result<()> {
        let now = now_ms();
        let lines: Vec<String> = items
            .iter()
            // Teslim edilmiş eski mesajlar temizlenir.
            .filter(|i| {
                !(i.status == Status::Delivered
                    && i.delivered_ms
                        .is_some_and(|d| now.saturating_sub(d) > DELIVERED_KEEP_MS))
            })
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
        write_private(&self.outbox_path(peer), &lines)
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
        let mut items = self.outbox(peer)?;
        let item = OutItem {
            id: new_id(),
            created_ms: now_ms(),
            status,
            delivered_ms: None,
            text: draft.text.clone(),
            ttl_s: draft.ttl_s,
            reply: draft.reply.clone(),
        };
        items.push(item.clone());
        self.save_outbox(peer, &items)?;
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
        let mut items = self.outbox(peer)?;
        let mut changed = false;
        for i in items.iter_mut() {
            if i.status == Status::Queued && ids.contains(&i.id) {
                i.status = Status::Sent;
                changed = true;
            }
        }
        if changed {
            self.save_outbox(peer, &items)?;
        }
        Ok(())
    }

    /// Makbuz geldi. Durum değiştiyse mesajı döner.
    pub fn mark_delivered(&self, peer: &str, id: &MsgId) -> Result<Option<OutItem>> {
        let mut items = self.outbox(peer)?;
        let Some(item) = items
            .iter_mut()
            .find(|i| &i.id == id && i.status != Status::Delivered)
        else {
            return Ok(None);
        };
        item.status = Status::Delivered;
        item.delivered_ms = Some(now_ms());
        let out = item.clone();
        self.save_outbox(peer, &items)?;
        Ok(Some(out))
    }

    /// Giden kutusu olan bütün kişiler (PeerId).
    pub fn outbox_peers(&self) -> Result<Vec<String>> {
        list_dir(&self.dir.join("outbox"))
    }

    pub fn inbox_peers(&self) -> Result<Vec<String>> {
        list_dir(&self.dir.join("inbox"))
    }

    pub fn inbox(&self, peer: &str) -> Result<Vec<InItem>> {
        read_lines(&self.inbox_path(peer))?
            .iter()
            .map(|l| parse_in(l).with_context(|| format!("gelen kutusu bozuk ({peer})")))
            .collect()
    }

    /// Gelen mesajı kaydeder. Daha önce alındıysa (yeniden gönderim) `false`.
    pub fn receive(&self, peer: &str, id: &MsgId, sent_ms: u64, text: &str) -> Result<bool> {
        let mut items = self.inbox(peer)?;
        if items.iter().any(|i| &i.id == id) {
            return Ok(false);
        }
        items.push(InItem {
            id: *id,
            sent_ms,
            received_ms: now_ms(),
            text: text.to_string(),
        });
        let lines: Vec<String> = items
            .iter()
            .map(|i| {
                format!(
                    "{} {} {} {}",
                    id_hex(&i.id),
                    i.sent_ms,
                    i.received_ms,
                    BASE64URL_NOPAD.encode(i.text.as_bytes())
                )
            })
            .collect();
        write_private(&self.inbox_path(peer), &lines)?;
        Ok(true)
    }
}

fn parse_id(s: &str) -> Result<MsgId> {
    HEXLOWER
        .decode(s.as_bytes())
        .ok()
        .and_then(|v| v.try_into().ok())
        .context("geçersiz mesaj kimliği")
}

fn parse_text(s: &str) -> Result<String> {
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

fn parse_in(line: &str) -> Result<InItem> {
    let f: Vec<&str> = line.split(' ').collect();
    anyhow::ensure!(f.len() == 4, "alan sayısı");
    Ok(InItem {
        id: parse_id(f[0])?,
        sent_ms: f[1].parse()?,
        received_ms: f[2].parse()?,
        text: parse_text(f[3])?,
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
fn write_private(path: &Path, lines: &[String]) -> Result<()> {
    let dir = path.parent().expect("dosyanın klasörü var");
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut text = lines.join("\n");
    text.push('\n');
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    std::io::Write::write_all(&mut opts.open(&tmp)?, text.as_bytes())?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(tag: &str) -> (Mailbox, PathBuf) {
        let d = std::env::temp_dir().join(format!("hop-mail-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        (Mailbox::new(&d), d)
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
        // İkinci makbuz bir şey değiştirmez.
        assert!(m.mark_delivered("BOB", &a).unwrap().is_none());
        assert!(m.mark_delivered("BOB", &new_id()).unwrap().is_none());
        let u = m.undelivered("BOB").unwrap();
        assert_eq!(u.iter().map(|i| i.id).collect::<Vec<_>>(), vec![b, c]);
        assert_eq!(m.outbox_peers().unwrap(), vec!["BOB".to_string()]);
        fs::remove_dir_all(d).unwrap();
    }

    /// Faz 5.1: ömür ve yanıt giden kutusunda saklanır (kuyruktan yeniden gönderilince
    /// kaybolmaz); eski 5 alanlı satırlar okunmaya devam eder.
    #[test]
    fn outbox_keeps_ttl_and_reply_and_reads_old_lines() {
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
        // Eski biçim.
        let old = format!(
            "{} 7 q - {}",
            id_hex(&quoted),
            BASE64URL_NOPAD.encode(b"eski")
        );
        write_private(&d.join("outbox/ESKI"), &[old]).unwrap();
        let o = m.outbox("ESKI").unwrap();
        assert_eq!(
            (o[0].text.as_str(), o[0].ttl_s, o[0].reply.clone()),
            ("eski", 0, None)
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn inbox_dedup() {
        let (m, d) = mailbox("in");
        let id = new_id();
        assert!(m.receive("ALI", &id, 5, "selam").unwrap());
        assert!(
            !m.receive("ALI", &id, 5, "selam").unwrap(),
            "yeniden gönderim"
        );
        assert!(m.receive("ALI", &new_id(), 6, "ikinci").unwrap());
        let inbox = m.inbox("ALI").unwrap();
        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox[0].text, "selam");
        assert_eq!(m.inbox_peers().unwrap(), vec!["ALI".to_string()]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn delivered_messages_expire_and_files_are_private() {
        let (m, d) = mailbox("prune");
        let old = OutItem {
            id: new_id(),
            created_ms: 1,
            status: Status::Delivered,
            delivered_ms: Some(1),
            text: "eski".into(),
            ttl_s: 0,
            reply: None,
        };
        let pending = OutItem {
            id: new_id(),
            created_ms: 1,
            status: Status::Queued,
            delivered_ms: None,
            text: "çok eski ama teslim edilmedi".into(),
            ttl_s: 0,
            reply: None,
        };
        m.save_outbox("X", &[old, pending.clone()]).unwrap();
        assert_eq!(m.outbox("X").unwrap(), vec![pending]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let f = fs::metadata(d.join("outbox/X"))
                .unwrap()
                .permissions()
                .mode();
            let dir = fs::metadata(d.join("outbox")).unwrap().permissions().mode();
            assert_eq!(f & 0o777, 0o600);
            assert_eq!(dir & 0o777, 0o700);
        }
        fs::remove_dir_all(d).unwrap();
    }
}
