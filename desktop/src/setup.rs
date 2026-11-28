//! Kurulum, arkadaşlık ve ayar komutları (Faz 4.5).
//!
//! Kurulum: kimlik oluştur → sunucu (varsayılan: proje sunucusu, K10) → davetle hesap aç;
//! sonra düğüm başlar. Arkadaşlık işlemleri `hop_app::account` üzerinden (CLI ile aynı
//! mantık: sunucudan gelen kimlik doğrulanır ve kişi listesiyle karşılaştırılır).

use std::path::Path;
use std::time::Duration;

use hop_app::account;
use hop_app::store::{KeyStore, Source, Store};
use hop_core::config::Mode;
use hop_net::signaling::ConnState;
use hop_proto::msg::ErrorCode;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::{node, St};

/// Varsayılan sunucu (K10): proje sunucusu ve sertifika parmak izi.
pub const DEFAULT_SERVER: &str = "188.132.198.43:443";
pub const DEFAULT_PIN: &str =
    "sha256:9dc9d5aab87ec68cb89415f7f242579db42a88b750cf28b2fd9d0276d5e4918d";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn errc(e: anyhow::Error) -> String {
    format!("{e:#}")
}

// ---------------------------------------------------------------- ayarlar

/// Masaüstü ayarları: `<klasör>/desktop.json`. Oturum ayarları yeni oturumlarda geçerli.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    /// `"auto"`, `"udp"`, `"tcp"`.
    pub mode: String,
    /// Port değiştirme aralığı (sn, 5–60).
    pub interval_s: u32,
    /// Mesajların teslimden sonraki ömrü (dk; Faz 5.2, K12).
    pub msg_ttl_min: u32,
    /// Pencere odakta değilken gelen mesaja bildirim.
    pub notifications: bool,
    /// Bildirimde mesaj içeriği gösterilsin mi (kilit ekranı gizliliği).
    pub preview: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: "auto".into(),
            interval_s: 10,
            msg_ttl_min: 5,
            notifications: true,
            preview: true,
        }
    }
}

impl Settings {
    pub fn load(home: &Path) -> Self {
        std::fs::read(home.join("desktop.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, home: &Path) -> Result<(), String> {
        std::fs::create_dir_all(home).map_err(err)?;
        let body = serde_json::to_vec_pretty(self).map_err(err)?;
        std::fs::write(home.join("desktop.json"), body).map_err(err)
    }

    pub fn mode(&self) -> Mode {
        match self.mode.as_str() {
            "udp" => Mode::Udp,
            "tcp" => Mode::Tcp,
            _ => Mode::Auto,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if !matches!(self.mode.as_str(), "auto" | "udp" | "tcp") {
            return Err("mod auto, udp ya da tcp olmalı".into());
        }
        if !(1..=60).contains(&self.msg_ttl_min) {
            return Err("mesaj ömrü 1–60 dk olmalı".into());
        }
        if !(MIN_INTERVAL_S..=MAX_INTERVAL_S).contains(&self.interval_s) {
            return Err("port değiştirme aralığı 5–60 sn olmalı".into());
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn get_settings(state: St<'_>) -> Result<Settings, String> {
    Ok(state.settings.lock().await.clone())
}

/// Ayarlardaki port değiştirme aralığı sınırları (sn).
pub const MIN_INTERVAL_S: u32 = 5;
pub const MAX_INTERVAL_S: u32 = 60;

/// Ayarları kaydeder. Aralık değiştiyse açık oturumlara da önerilir (son değiştiren
/// kazanır); taşıma tercihi yeni oturumlarda geçerli. Dönüş: aralık önerisi giden oturum
/// sayısı.
#[tauri::command]
pub async fn set_settings(state: St<'_>, settings: Settings) -> Result<usize, String> {
    settings.validate()?;
    settings.save(&state.home)?;
    let old = std::mem::replace(&mut *state.settings.lock().await, settings.clone());
    let mut sent = 0;
    if let Some(n) = state.node.lock().await.clone() {
        if old.mode() != settings.mode() {
            n.set_mode(settings.mode()).await;
        }
        if old.msg_ttl_min != settings.msg_ttl_min {
            n.set_msg_ttl(settings.msg_ttl_min * 60).await;
        }
        if old.interval_s != settings.interval_s {
            sent = n.set_interval(settings.interval_s * 1000).await;
        }
    }
    Ok(sent)
}

// ---------------------------------------------------------------- kurulum

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SetupDto {
    pub has_identity: bool,
    pub has_server: bool,
    pub server: Option<String>,
    /// Hesap açık mı (`None`: bilinmiyor, sunucuya ulaşılamadı).
    pub registered: Option<bool>,
    pub nickname: Option<String>,
    pub default_server: &'static str,
    pub default_pin: &'static str,
    /// Düğüm çalışıyor (kurulum tamam).
    pub running: bool,
}

#[tauri::command]
pub async fn setup_status(state: St<'_>) -> Result<SetupDto, String> {
    let store = Store::new(state.home.clone());
    let has_identity = store.has_identity();
    let server = store.server().ok().map(|(a, _)| a);
    let running = state.node.lock().await.is_some();
    let mut dto = SetupDto {
        has_identity,
        has_server: server.is_some(),
        server,
        registered: None,
        nickname: None,
        default_server: DEFAULT_SERVER,
        default_pin: DEFAULT_PIN,
        running,
    };
    if running {
        let s = state.status.lock().await;
        dto.registered = Some(true);
        dto.nickname = s.nickname.clone();
        return Ok(dto);
    }
    if state.started.load(std::sync::atomic::Ordering::SeqCst) {
        // Düğüm başlıyor (ör. "Hesap aç"tan hemen sonra): sunucuyu yoklamayız; aynı kimlikle
        // ikinci bağlantı, sunucuda başlamakta olan düğümün bağlantısını düşürürdü. Düğüm
        // çevrimiçi olunca arayüz `online` olayıyla ana ekrana geçer.
        dto.registered = Some(true);
        return Ok(dto);
    }
    if has_identity && dto.has_server {
        // Hesap açık mı? Sunucuya kısa bir bağlantı.
        if let Ok(Ok(r)) =
            tokio::time::timeout(Duration::from_secs(8), hop_app::wan::connect(&store)).await
        {
            if let ConnState::Connected {
                registered,
                nickname,
                ..
            } = r.sig.state()
            {
                dto.registered = Some(registered);
                dto.nickname = nickname;
            }
            r.close().await;
        }
    }
    Ok(dto)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IdentityDto {
    pub peer_id: String,
    pub key_store: &'static str,
}

#[tauri::command]
pub async fn create_identity(state: St<'_>) -> Result<IdentityDto, String> {
    let store = Store::new(state.home.clone());
    let (peer_id, ks) = account::create_identity(&store).map_err(errc)?;
    Ok(IdentityDto {
        peer_id: peer_id.to_string(),
        key_store: ks.describe(),
    })
}

#[tauri::command]
pub async fn set_server(state: St<'_>, addr: String, pin: String) -> Result<(), String> {
    let pin = hop_proto::tls::parse_pin(pin.trim()).map_err(err)?;
    let addr = addr.trim().to_string();
    if !addr.contains(':') {
        return Err("adres `ip:port` biçiminde olmalı".into());
    }
    Store::new(state.home.clone())
        .set_server(&addr, &pin)
        .map_err(errc)
}

/// Hesap açar (davet kodu kapalı sunucuda gerekir) ve düğümü başlatır.
#[tauri::command]
pub async fn register_account(
    app: AppHandle,
    state: St<'_>,
    nickname: String,
    invite: Option<String>,
) -> Result<Option<String>, String> {
    let store = Store::new(state.home.clone());
    let invite = invite.filter(|s| !s.trim().is_empty());
    let nick = account::register(&store, nickname.trim(), invite.as_deref().map(str::trim))
        .await
        .map_err(errc)?;
    crate::start_node(app, state.inner().clone());
    Ok(nick)
}

/// Kurulum tamam (hesap zaten açıktı): düğümü başlat.
#[tauri::command]
pub async fn start(app: AppHandle, state: St<'_>) -> Result<(), String> {
    crate::start_node(app, state.inner().clone());
    Ok(())
}

// ---------------------------------------------------------------- arkadaşlar

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FoundDto {
    pub peer_id: String,
    pub nickname: String,
    pub safety_number: String,
    pub contact: Option<String>,
    pub verified: bool,
    /// Sunucuda arkadaş.
    pub friend: bool,
}

#[tauri::command]
pub async fn find(state: St<'_>, nickname: String) -> Result<Option<FoundDto>, String> {
    let n = node(&state).await?;
    let store = Store::new(state.home.clone());
    let f = account::find(
        n.signal(),
        &store,
        &n.identity(),
        nickname.trim().trim_start_matches('@'),
    )
    .await
    .map_err(errc)?;
    Ok(f.map(|f| FoundDto {
        peer_id: f.peer_id,
        nickname: f.nickname,
        safety_number: f.safety_number,
        contact: f.contact,
        verified: f.verified,
        friend: f.friend,
    }))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RequestDto {
    pub name: String,
    /// Karşı da istemişti: arkadaş olundu.
    pub added: bool,
}

#[tauri::command]
pub async fn send_request(state: St<'_>, nickname: String) -> Result<RequestDto, String> {
    let n = node(&state).await?;
    let store = Store::new(state.home.clone());
    let (name, added) =
        account::request(n.signal(), &store, nickname.trim().trim_start_matches('@'))
            .await
            .map_err(errc)?;
    if let Some(online) = added {
        if let Some(c) = store.contact(&name).map_err(errc)? {
            n.friend_added(&c.peer_id().to_string(), online).await;
        }
    }
    Ok(RequestDto {
        name,
        added: added.is_some(),
    })
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PendingDto {
    pub peer_id: String,
    pub nickname: Option<String>,
    pub incoming: bool,
    pub warning: Option<String>,
}

#[tauri::command]
pub async fn requests(state: St<'_>) -> Result<Vec<PendingDto>, String> {
    let n = node(&state).await?;
    let store = Store::new(state.home.clone());
    let list = account::requests(n.signal(), &store).await.map_err(errc)?;
    Ok(list
        .into_iter()
        .map(|p| PendingDto {
            peer_id: p.peer_id,
            nickname: p.nickname,
            incoming: p.incoming,
            warning: p.warning,
        })
        .collect())
}

#[tauri::command]
pub async fn respond(
    state: St<'_>,
    peer_id: String,
    accept: bool,
) -> Result<Option<String>, String> {
    let n = node(&state).await?;
    let store = Store::new(state.home.clone());
    let r = account::respond(n.signal(), &store, &peer_id, accept)
        .await
        .map_err(errc)?;
    // Sunucu yeni arkadaş için ayrı varlık bildirimi göndermez; düğüme biz söyleriz.
    if let Some((_, online)) = &r {
        n.friend_added(&peer_id, *online).await;
    }
    Ok(r.map(|(name, _)| name))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DetailDto {
    pub name: String,
    pub peer_id: String,
    pub nickname: Option<String>,
    pub verified: bool,
    /// `"qr"`, `"server"`, `"pair"`, `"manual"`, `"unknown"`.
    pub source: &'static str,
    pub safety_number: String,
}

fn source_name(s: Source) -> &'static str {
    match s {
        Source::Qr => "qr",
        Source::Server => "server",
        Source::Pair => "pair",
        Source::Manual => "manual",
        Source::Unknown => "unknown",
    }
}

#[tauri::command]
pub async fn contact_detail(state: St<'_>, peer_id: String) -> Result<DetailDto, String> {
    let n = node(&state).await?;
    let store = Store::new(state.home.clone());
    let d = account::detail(&store, n.identity().public(), &peer_id).map_err(errc)?;
    Ok(DetailDto {
        peer_id: d.contact.peer_id().to_string(),
        name: d.contact.name,
        nickname: d.contact.nickname,
        verified: d.contact.verified,
        source: source_name(d.contact.source),
        safety_number: d.safety_number,
    })
}

#[tauri::command]
pub async fn set_verified(state: St<'_>, peer_id: String, verified: bool) -> Result<(), String> {
    account::set_verified(&Store::new(state.home.clone()), &peer_id, verified).map_err(errc)
}

/// Kullanıcı adını değiştirir (sunucuda benzersiz; bırakılan ad 30 gün eski sahibine
/// ayrılır). Dönüş: kaydedilen (küçük harfli) ad.
#[tauri::command]
pub async fn set_nickname(state: St<'_>, nickname: String) -> Result<String, String> {
    let norm = hop_proto::nickname::normalize(nickname.trim().trim_start_matches('@'))
        .map_err(|e| e.to_string().replace("nickname", "kullanıcı adı"))?;
    let n = node(&state).await?;
    let saved = n
        .signal()
        .set_nickname(&norm)
        .await
        .map_err(|e| match e.code() {
            Some(ErrorCode::NicknameTaken) => {
                format!("@{norm} alınmış (ya da son 30 gün içinde bırakıldı); başka bir ad dene")
            }
            Some(ErrorCode::InvalidNickname) => "bu kullanıcı adı kullanılamaz".to_string(),
            _ => e.to_string(),
        })?;
    state.status.lock().await.nickname = Some(saved.clone());
    Ok(saved)
}

/// Hesap silmede onay için yazılması gereken ad: kullanıcı adı, yoksa peer id.
pub(crate) fn delete_target(s: &crate::ipc::StatusDto) -> Option<String> {
    s.nickname.clone().or_else(|| s.peer_id.clone())
}

/// Hesabı siler (Ayarlar → "Hesabı sil"; kullanıcı adı yazılarak onaylanır). Sıra: sunucu
/// (arkadaşlıklar, istekler; ad 30 gün kimseye verilmez) → düğüm durur → bu cihazdaki
/// profil (kimlik, kişiler, mesaj verileri; sunucu ve masaüstü ayarları kalır). Sunucuda
/// silinemezse yerelde hiçbir şeye dokunulmaz. Sonra arayüz kurulum ekranına döner.
/// Dönüş: bu cihazda silinenler.
#[tauri::command]
pub async fn delete_account(state: St<'_>, confirm: String) -> Result<Vec<String>, String> {
    let n = node(&state).await?;
    let expected = delete_target(&*state.status.lock().await).unwrap_or_default();
    if !account::delete_confirmed(&confirm, &expected) {
        return Err(format!(
            "onaylamak için kullanıcı adını aynen yaz: {}",
            if expected.is_empty() { "?" } else { &expected }
        ));
    }
    n.signal()
        .delete_account()
        .await
        .map_err(|e| format!("hesap sunucuda silinemedi ({e}); bu cihazda hiçbir şey silinmedi"))?;
    tracing::info!("hesap sunucuda silindi; düğüm durduruluyor");
    n.shutdown().await;
    // Düğüm görevi bitene kadar bekle: çıkışta giden kutusuna yazabilir.
    for _ in 0..100 {
        if !state.started.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let removed = Store::new(state.home.clone())
        .wipe_profile()
        .map_err(|e| format!("hesap silindi ama bu cihazdaki veriler silinemedi: {e:#}"))?;
    *state.status.lock().await = crate::ipc::StatusDto {
        configured: false,
        online: false,
        peer_id: None,
        nickname: None,
        error: None,
    };
    Ok(removed.into_iter().map(String::from).collect())
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AppInfoDto {
    /// Uygulama sürümü (CI'da her derlemede artar: 0.1.N).
    pub version: String,
    /// CI çalıştırma numarası ya da "yerel".
    pub build: &'static str,
    /// Kısa commit.
    pub commit: &'static str,
    pub peer_id: Option<String>,
    pub nickname: Option<String>,
    pub server: Option<String>,
    pub key_store: Option<&'static str>,
    pub home: String,
}

#[tauri::command]
pub async fn app_info(app: AppHandle, state: St<'_>) -> Result<AppInfoDto, String> {
    let store = Store::new(state.home.clone());
    let s = state.status.lock().await.clone();
    Ok(AppInfoDto {
        version: app.package_info().version.to_string(),
        build: env!("HOP_BUILD"),
        commit: env!("HOP_COMMIT"),
        peer_id: s.peer_id,
        nickname: s.nickname,
        server: store.server().ok().map(|(a, _)| a),
        key_store: store.key_store().ok().map(KeyStore::describe),
        home: state.home.display().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::StatusDto;

    fn status(peer_id: Option<&str>, nickname: Option<&str>) -> StatusDto {
        StatusDto {
            configured: true,
            online: true,
            peer_id: peer_id.map(Into::into),
            nickname: nickname.map(Into::into),
            error: None,
        }
    }

    #[test]
    fn delete_confirmation_target() {
        // Kullanıcı adı varsa o yazılmalı; yoksa peer id; hiçbiri yoksa onay verilemez.
        let s = status(Some("PEER"), Some("ali"));
        let t = delete_target(&s).unwrap();
        assert_eq!(t, "ali");
        assert!(account::delete_confirmed("@ALI", &t));
        assert!(!account::delete_confirmed("PEER", &t));
        assert_eq!(
            delete_target(&status(Some("PEER"), None)).as_deref(),
            Some("PEER")
        );
        let none = delete_target(&status(None, None)).unwrap_or_default();
        assert!(!account::delete_confirmed("", &none));
    }
}
