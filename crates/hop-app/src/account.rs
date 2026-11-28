//! Hesap ve arkadaşlık işlemleri, arayüzden bağımsız (Faz 4.5; CLI'deki `hop init / register
//! / find / request / requests / accept / verify` ile aynı mantık, ekrana yazmak yerine veri
//! döner).
//!
//! Sunucudan gelen her kimlik doğrulanır ve kişi listesiyle karşılaştırılır (TOFU): kayıtlı
//! bir kişi için sunucu başka bir anahtar gösterirse işlem durur ([`crate::store::KeyChanged`]).

use anyhow::{Context, Result};
use hop_core::identity::{safety_number, Identity, PeerId, PublicIdentity};
use hop_net::signaling::{RequestResult, SignalClient};
use hop_proto::msg::{PeerInfo, B64};

use crate::store::{Contact, KeyStore, Store};
use crate::wan;

/// Yeni kimlik; gizli anahtar önce işletim sisteminin anahtar zincirine, olmazsa 0600
/// dosyaya. Dönüş: kullanılan depo.
pub fn create_identity(store: &Store) -> Result<(PeerId, KeyStore)> {
    anyhow::ensure!(!store.has_identity(), "bu klasörde zaten bir kimlik var");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let id = Identity::generate(now);
    let used = match store.save_identity(&id, KeyStore::Keyring) {
        Ok(()) => KeyStore::Keyring,
        Err(e) => {
            tracing::warn!(
                "anahtar zinciri kullanılamadı ({e:#}); gizli anahtarlar dosyaya yazılıyor"
            );
            store.save_identity(&id, KeyStore::File)?;
            KeyStore::File
        }
    };
    Ok((id.peer_id(), used))
}

/// Davet kodu (kapalı sunucu) ve nickname ile hesap açar. Dönüş: kayıtlı nickname.
pub async fn register(
    store: &Store,
    nickname: &str,
    invite: Option<&str>,
) -> Result<Option<String>> {
    let r = wan::connect(store).await?;
    let res = r.sig.register(invite, Some(nickname)).await;
    r.close().await;
    Ok(res?)
}

/// Hesap silme sırası (CLI `hop account delete`, masaüstü "Hesabı sil"): önce
/// `SignalClient::delete_account` (sunucu), sonra çalışan düğüm durdurulur, en son
/// [`Store::wipe_profile`] (bu cihaz). Sunucuda silinemezse yerelde hiçbir şeye dokunulmaz:
/// kimlik kaybolup hesap sunucuda sahipsiz kalmasın.
///
/// Hesap silme onayı: yazılan ad (`@` ve boşluklar atılır, büyük/küçük harf fark etmez)
/// beklenenle aynı mı. Boş beklenen hiçbir zaman onaylanmaz.
pub fn delete_confirmed(typed: &str, expected: &str) -> bool {
    let norm = |s: &str| s.trim().trim_start_matches('@').to_lowercase();
    let e = norm(expected);
    !e.is_empty() && norm(typed) == e
}

/// Nickname araması sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub peer_id: String,
    pub nickname: String,
    /// Bizimle bu kişi arasındaki güvenlik numarası (25 hane).
    pub safety_number: String,
    /// Kişi listesindeki adı (varsa).
    pub contact: Option<String>,
    /// Sunucuda arkadaşımız (çevrimiçi bilgisi ve bağlantı yalnızca arkadaşlar arasında).
    pub friend: bool,
    pub verified: bool,
}

pub async fn find(
    sig: &SignalClient,
    store: &Store,
    me: &Identity,
    nickname: &str,
) -> Result<Option<Found>> {
    let Some(f) = sig.lookup(nickname).await? else {
        return Ok(None);
    };
    // Anahtar değiştiyse hata (sunucuya güvenilmez).
    let trust = store.check_server_identity(Some(&f.nickname), &f.identity)?;
    if let Err(changed) = trust {
        return Err(changed.into());
    }
    let contact = store
        .load_contacts()?
        .into_iter()
        .find(|c| c.identity == f.identity);
    // Kişi listesinde olmak sunucuda arkadaş olmak değildir (ör. LAN eşleştirmesi):
    // sunucu arkadaşı değilse istek gönderilebilmeli.
    let friend = sig
        .friends()
        .await?
        .iter()
        .any(|x| x.info.peer_id == f.peer_id);
    Ok(Some(Found {
        friend,
        peer_id: f.peer_id,
        nickname: f.nickname,
        safety_number: safety_number(me.public(), &f.identity),
        verified: contact.as_ref().is_some_and(|c| c.verified),
        contact: contact.map(|c| c.name),
    }))
}

/// Arkadaşlık isteği. Dönüş: kişi listesindeki ad ve karşı da istemişse (arkadaş olundu)
/// onun çevrimiçi durumu — `Node::friend_added` ile düğüme bildirilmeli.
pub async fn request(
    sig: &SignalClient,
    store: &Store,
    nickname: &str,
) -> Result<(String, Option<bool>)> {
    let f = sig
        .lookup(nickname)
        .await?
        .with_context(|| format!("@{nickname} bulunamadı"))?;
    let info = PeerInfo {
        peer_id: f.peer_id.clone(),
        nickname: Some(f.nickname.clone()),
        identity: B64(f.identity.encode()),
        since: 0,
    };
    // Önce TOFU: anahtar değiştiyse istek bile gönderilmez.
    wan::check(store, &info)?;
    let res = sig.friend_request(&f.peer_id).await?;
    let c = wan::pin(store, &info)?;
    let added = match res {
        RequestResult::Added(f) => Some(f.online),
        _ => None,
    };
    Ok((c.name, added))
}

/// Bekleyen bir istek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub peer_id: String,
    pub nickname: Option<String>,
    /// Bize gelen (değilse bizim gönderdiğimiz).
    pub incoming: bool,
    /// Anahtar değişikliği vb. uyarısı.
    pub warning: Option<String>,
}

pub async fn requests(sig: &SignalClient, store: &Store) -> Result<Vec<Pending>> {
    let (incoming, outgoing) = sig.requests().await?;
    let mut out = Vec::new();
    for (list, inc) in [(incoming, true), (outgoing, false)] {
        for i in list {
            let warning = wan::check(store, &i).err().map(|e| format!("{e:#}"));
            out.push(Pending {
                peer_id: i.peer_id,
                nickname: i.nickname,
                incoming: inc,
                warning,
            });
        }
    }
    Ok(out)
}

/// Gelen isteği kabul ya da reddeder. Kabulde kişi sabitlenir; dönüş: kişi listesindeki ad
/// ve karşının çevrimiçi durumu — `Node::friend_added` ile düğüme bildirilmeli.
pub async fn respond(
    sig: &SignalClient,
    store: &Store,
    peer_id: &str,
    accept: bool,
) -> Result<Option<(String, bool)>> {
    let (incoming, _) = sig.requests().await?;
    let info = incoming
        .iter()
        .find(|i| i.peer_id == peer_id)
        .context("bu kişiden bekleyen istek yok")?;
    if !accept {
        sig.respond(&info.peer_id, false).await?;
        return Ok(None);
    }
    wan::check(store, info)?;
    let friend = sig
        .respond(&info.peer_id, true)
        .await?
        .context("sunucu arkadaşı döndürmedi")?;
    Ok(Some((wan::pin(store, &friend.info)?.name, friend.online)))
}

/// Kişi ayrıntısı (güvenlik numarasıyla).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub contact: Contact,
    pub safety_number: String,
}

pub fn detail(store: &Store, me: &PublicIdentity, peer_id: &str) -> Result<Detail> {
    let contact = store
        .load_contacts()?
        .into_iter()
        .find(|c| c.peer_id().to_string() == peer_id)
        .context("kişi listesinde yok")?;
    Ok(Detail {
        safety_number: safety_number(me, &contact.identity),
        contact,
    })
}

/// Güvenlik numarası karşılaştırıldı: kişiyi doğrulanmış (ya da değil) işaretle.
pub fn set_verified(store: &Store, peer_id: &str, verified: bool) -> Result<()> {
    let c = store
        .load_contacts()?
        .into_iter()
        .find(|c| c.peer_id().to_string() == peer_id)
        .context("kişi listesinde yok")?;
    store.set_verified(&c.name, verified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_confirmation_rules() {
        assert!(delete_confirmed("ali", "ali"));
        assert!(delete_confirmed("  @Ali ", "ali"));
        assert!(delete_confirmed("ali", "@ali"));
        assert!(!delete_confirmed("al", "ali"));
        assert!(!delete_confirmed("ali2", "ali"));
        assert!(!delete_confirmed("", ""));
        assert!(!delete_confirmed("@", ""));
    }
}
