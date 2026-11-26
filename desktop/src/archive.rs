//! Arşiv komutları (Faz 5.4): seçilen mesajlar yalnızca bu cihazda, şifreli saklanır.

use hop_app::archive::{ArchItem, Archive};
use hop_app::messages::id_hex;
use hop_app::store::Store;
use hop_core::app::MsgId;
use serde::Serialize;

use crate::ipc::ReplyDto;
use crate::{node, St};

fn errc(e: anyhow::Error) -> String {
    format!("{e:#}")
}

fn parse_ids(ids: &[String]) -> Result<Vec<MsgId>, String> {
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

async fn archive(state: &St<'_>) -> Result<Archive, String> {
    let n = node(state).await?;
    Ok(Archive::new(&state.home, &n.identity()))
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

/// Sohbetteki mesajları arşivler (hâlâ silinmemiş olmalı). Dönüş: eklenen sayısı.
#[tauri::command]
pub async fn archive_add(state: St<'_>, peer: String, ids: Vec<String>) -> Result<usize, String> {
    let want = parse_ids(&ids)?;
    let n = node(&state).await?;
    let items: Vec<ArchItem> = n
        .history(&peer)
        .await
        .iter()
        .filter(|m| want.contains(&m.id))
        .map(|m| ArchItem::from_hist(&peer, m))
        .collect();
    if items.is_empty() {
        return Err("mesaj artık yok (süresi dolmuş)".into());
    }
    archive(&state).await?.add(items).map_err(errc)
}

/// Bir kişinin arşivlenmiş mesaj kimlikleri (sohbette ★).
#[tauri::command]
pub async fn archive_ids(state: St<'_>, peer: String) -> Result<Vec<String>, String> {
    Ok(archive(&state)
        .await?
        .ids_for(&peer)
        .map_err(errc)?
        .iter()
        .map(id_hex)
        .collect())
}

/// Bütün arşiv (en yeni arşivlenen önce).
#[tauri::command]
pub async fn archive_list(state: St<'_>) -> Result<Vec<ArchDto>, String> {
    let contacts = Store::new(state.home.clone())
        .load_contacts()
        .map_err(errc)?;
    let mut out: Vec<ArchDto> = archive(&state)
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

#[tauri::command]
pub async fn archive_remove(
    state: St<'_>,
    peer: String,
    ids: Vec<String>,
) -> Result<usize, String> {
    let ids = parse_ids(&ids)?;
    archive(&state).await?.remove(&peer, &ids).map_err(errc)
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
