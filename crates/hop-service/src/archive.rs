//! Arşiv komutları (Faz 5.4): seçilen mesajlar yalnızca bu cihazda, şifreli saklanır.

use hop_app::archive::{ArchItem, Archive};
use hop_app::messages::id_hex;
use hop_app::store::Store;
use hop_core::app::MsgId;
use serde::Serialize;

use crate::ipc::ReplyDto;
use crate::{errc, Res, Service};

fn parse_ids(ids: &[String]) -> Res<Vec<MsgId>> {
    ids.iter()
        .map(|s| {
            data_encoding::HEXLOWER
                .decode(s.as_bytes())
                .ok()
                .and_then(|v| v.try_into().ok())
                .ok_or_else(|| "geçersiz mesaj kimliği".to_string())
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArchDto {
    pub peer: String,
    /// Kişi listesindeki ad (kişi silindiyse PeerId).
    pub name: String,
    pub id: String,
    pub dir: &'static str,
    pub text: String,
    pub at_ms: u64,
    pub archived_ms: u64,
    pub reply: Option<ReplyDto>,
}

pub fn to_dto(i: &ArchItem, name: String) -> ArchDto {
    ArchDto {
        peer: i.peer.clone(),
        name,
        id: id_hex(&i.id),
        dir: if i.incoming { "in" } else { "out" },
        text: i.text.clone(),
        at_ms: i.at_ms,
        archived_ms: i.archived_ms,
        reply: i.reply.as_ref().map(ReplyDto::from),
    }
}

impl Service {
    async fn archive(&self) -> Res<Archive> {
        let n = self.node().await?;
        Ok(Archive::new(&self.home, &n.identity()))
    }

    /// Sohbetteki mesajları arşivler (hâlâ silinmemiş olmalı). Dönüş: eklenen sayısı.
    pub async fn archive_add(&self, peer: &str, ids: &[String]) -> Res<usize> {
        let want = parse_ids(ids)?;
        let n = self.node().await?;
        let items: Vec<ArchItem> = n
            .history(peer)
            .await
            .iter()
            .filter(|m| want.contains(&m.id))
            .map(|m| ArchItem::from_hist(peer, m))
            .collect();
        if items.is_empty() {
            return Err("mesaj artık yok (süresi dolmuş)".into());
        }
        self.archive().await?.add(items).map_err(errc)
    }

    /// Bir kişinin arşivlenmiş mesaj kimlikleri (sohbette ★).
    pub async fn archive_ids(&self, peer: &str) -> Res<Vec<String>> {
        Ok(self
            .archive()
            .await?
            .ids_for(peer)
            .map_err(errc)?
            .iter()
            .map(id_hex)
            .collect())
    }

    /// Bütün arşiv (en yeni arşivlenen önce).
    pub async fn archive_list(&self) -> Res<Vec<ArchDto>> {
        let contacts = Store::new(self.home.clone())
            .load_contacts()
            .map_err(errc)?;
        let mut out: Vec<ArchDto> = self
            .archive()
            .await?
            .list()
            .map_err(errc)?
            .iter()
            .map(|i| {
                let name = contacts
                    .iter()
                    .find(|c| c.peer_id().to_string() == i.peer)
                    .map_or_else(|| i.peer.clone(), |c| c.name.clone());
                to_dto(i, name)
            })
            .collect();
        out.reverse();
        Ok(out)
    }

    pub async fn archive_remove(&self, peer: &str, ids: &[String]) -> Res<usize> {
        let ids = parse_ids(ids)?;
        self.archive().await?.remove(peer, &ids).map_err(errc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dto_and_ids() {
        let i = ArchItem {
            peer: "P".into(),
            id: [0xab; 16],
            incoming: true,
            at_ms: 5,
            archived_ms: 9,
            text: "t".into(),
            reply: None,
        };
        assert_eq!(
            serde_json::to_value(to_dto(&i, "ali".into())).unwrap(),
            json!({"peer": "P", "name": "ali", "id": "ab".repeat(16), "dir": "in", "text": "t",
                   "at_ms": 5, "archived_ms": 9, "reply": null})
        );
        assert_eq!(parse_ids(&["ab".repeat(16)]).unwrap(), vec![[0xab; 16]]);
        assert!(parse_ids(&["xyz".into()]).is_err());
    }
}
