//! Yerel şifreli arşiv (Faz 5.4, `docs/FAZ5-PLAN.md` K15).
//!
//! Kullanıcının seçtiği mesajlar süreli silmeden (K12) muaf, **yalnızca bu cihazda** ve
//! şifreli saklanır; sunucuya ya da karşı tarafa hiçbir şey gitmez (karşıya "arşivledi"
//! bilgisi de gitmez). Anahtar kimlikten türetilir (`Identity::storage_key("archive")`).
//!
//! ```text
//! ~/.hop/archive   şifreli; çözülünce satır başına:
//!                  <kişi PeerId> <id> <i|o> <yazılma_ms> <arşivlenme_ms> <metin base64url>
//!                  <yanıt_id|-> <alıntı base64url|->
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use data_encoding::BASE64URL_NOPAD;
use hop_core::app::{MsgId, Reply};
use hop_core::identity::Identity;
use hop_core::sealed;
use zeroize::Zeroizing;

use crate::messages::{id_hex, now_ms, parse_id, parse_text, write_private};
use crate::node::HistMsg;

/// En çok bu kadar arşivlenmiş mesaj (dosya bir bütün olarak şifrelenir).
pub const MAX_ITEMS: usize = 10_000;

static LOCK: Mutex<()> = Mutex::new(());

/// Arşivdeki bir mesaj.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchItem {
    /// Konuşulan kişi (PeerId).
    pub peer: String,
    pub id: MsgId,
    pub incoming: bool,
    pub at_ms: u64,
    pub archived_ms: u64,
    pub text: String,
    pub reply: Option<Reply>,
}

impl ArchItem {
    pub fn from_hist(peer: &str, m: &HistMsg) -> Self {
        Self {
            peer: peer.to_string(),
            id: m.id,
            incoming: m.incoming,
            at_ms: m.at_ms,
            archived_ms: now_ms(),
            text: m.text.clone(),
            reply: m.reply.clone(),
        }
    }
}

#[derive(Clone)]
pub struct Archive {
    path: PathBuf,
    key: Arc<Zeroizing<[u8; 32]>>,
}

const AAD: &[u8] = b"hop/archive";

impl Archive {
    pub fn new(home: &Path, identity: &Identity) -> Self {
        Self {
            path: home.join("archive"),
            key: Arc::new(identity.storage_key("archive")),
        }
    }

    /// Bütün arşiv, arşivlenme sırasıyla.
    pub fn list(&self) -> Result<Vec<ArchItem>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read(&self.path)?;
        let plain = Zeroizing::new(
            sealed::open(&self.key, AAD, &raw).context("arşiv açılamadı (anahtar ya da dosya)")?,
        );
        std::str::from_utf8(&plain)?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| parse(l).context("arşiv bozuk"))
            .collect()
    }

    fn save(&self, items: &[ArchItem]) -> Result<()> {
        if items.is_empty() {
            if self.path.exists() {
                fs::remove_file(&self.path)?;
            }
            return Ok(());
        }
        let lines: Vec<String> = items
            .iter()
            .map(|i| {
                format!(
                    "{} {} {} {} {} {} {} {}",
                    i.peer,
                    id_hex(&i.id),
                    if i.incoming { "i" } else { "o" },
                    i.at_ms,
                    i.archived_ms,
                    BASE64URL_NOPAD.encode(i.text.as_bytes()),
                    i.reply.as_ref().map_or("-".into(), |r| id_hex(&r.id)),
                    i.reply
                        .as_ref()
                        .map_or("-".into(), |r| BASE64URL_NOPAD.encode(r.snippet.as_bytes())),
                )
            })
            .collect();
        let plain = Zeroizing::new(lines.join("\n").into_bytes());
        write_private(&self.path, &sealed::seal(&self.key, AAD, &plain))
    }

    /// Mesajları ekler (aynı kişi + kimlik zaten varsa atlanır). Dönüş: eklenen sayısı.
    pub fn add(&self, new: Vec<ArchItem>) -> Result<usize> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.list()?;
        let mut added = 0;
        for n in new {
            if !items.iter().any(|i| i.peer == n.peer && i.id == n.id) {
                items.push(n);
                added += 1;
            }
        }
        anyhow::ensure!(
            items.len() <= MAX_ITEMS,
            "arşiv dolu (en çok {MAX_ITEMS} mesaj); önce eskileri sil"
        );
        if added > 0 {
            self.save(&items)?;
        }
        Ok(added)
    }

    /// Bir kişinin arşivlenmiş mesaj kimlikleri (sohbette ★ göstermek için).
    pub fn ids_for(&self, peer: &str) -> Result<Vec<MsgId>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|i| i.peer == peer)
            .map(|i| i.id)
            .collect())
    }

    /// Silinen sayısı.
    pub fn remove(&self, peer: &str, ids: &[MsgId]) -> Result<usize> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.list()?;
        let before = items.len();
        items.retain(|i| !(i.peer == peer && ids.contains(&i.id)));
        let removed = before - items.len();
        if removed > 0 {
            self.save(&items)?;
        }
        Ok(removed)
    }
}

fn parse(line: &str) -> Result<ArchItem> {
    let f: Vec<&str> = line.split(' ').collect();
    anyhow::ensure!(f.len() == 8, "alan sayısı");
    Ok(ArchItem {
        peer: f[0].to_string(),
        id: parse_id(f[1])?,
        incoming: match f[2] {
            "i" => true,
            "o" => false,
            _ => anyhow::bail!("yön"),
        },
        at_ms: f[3].parse()?,
        archived_ms: f[4].parse()?,
        text: parse_text(f[5])?,
        reply: match f[6] {
            "-" => None,
            id => Some(Reply {
                id: parse_id(id)?,
                snippet: parse_text(f[7])?,
            }),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(peer: &str, b: u8, text: &str) -> ArchItem {
        ArchItem {
            peer: peer.into(),
            id: [b; 16],
            incoming: b % 2 == 0,
            at_ms: u64::from(b),
            archived_ms: 100,
            text: text.into(),
            reply: (b == 3).then(|| Reply::new([1; 16], "alıntı ünicode 👋")),
        }
    }

    #[test]
    fn add_list_remove_encrypted() {
        let d = std::env::temp_dir().join(format!("hop-archive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let id = Identity::from_secrets(&[4; 32], &[5; 32], 1);
        let a = Archive::new(&d, &id);
        assert!(a.list().unwrap().is_empty());
        assert_eq!(
            a.add(vec![
                item("ALI", 1, "gizli bir"),
                item("ALI", 3, "iki"),
                item("VELI", 2, "")
            ])
            .unwrap(),
            3
        );
        // Aynısı yeniden eklenmez.
        assert_eq!(a.add(vec![item("ALI", 1, "gizli bir")]).unwrap(), 0);
        let l = a.list().unwrap();
        assert_eq!(l.len(), 3);
        assert_eq!(l[1], item("ALI", 3, "iki"));
        assert_eq!(a.ids_for("ALI").unwrap(), vec![[1; 16], [3; 16]]);
        // Diskte şifreli; başka kimlikle açılmaz; outbox anahtarıyla da açılmaz.
        let raw = fs::read(d.join("archive")).unwrap();
        assert!(sealed::is_sealed(&raw));
        assert!(!raw.windows(5).any(|w| w == b"gizli"));
        let other = Archive::new(&d, &Identity::from_secrets(&[9; 32], &[5; 32], 1));
        assert!(other.list().is_err());
        assert!(sealed::open(&id.storage_key("outbox"), AAD, &raw).is_err());
        // Silme: yalnızca o kişinin o mesajı.
        assert_eq!(a.remove("VELI", &[[1; 16]]).unwrap(), 0);
        assert_eq!(a.remove("ALI", &[[1; 16]]).unwrap(), 1);
        assert_eq!(a.list().unwrap().len(), 2);
        a.remove("ALI", &[[3; 16]]).unwrap();
        a.remove("VELI", &[[2; 16]]).unwrap();
        assert!(!d.join("archive").exists());
        fs::remove_dir_all(d).unwrap();
    }
}
