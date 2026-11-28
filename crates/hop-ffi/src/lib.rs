//! Android bağlamaları (Faz 6.1, K20): `hop-service`'i UniFFI ile Kotlin'e açar.
//!
//! Sözleşme masaüstüyle aynıdır: komut adı + JSON argümanlar → JSON sonuç (Tauri `invoke`
//! karşılığı), olaylar `hop_service::ipc::UiEvent` JSON'u olarak [`EventListener`]'a gelir.
//! Böylece Kotlin arayüzü, Svelte arayüzünün dayandığı aynı biçimleri kullanır ve iki arayüz
//! arasında çekirdek mantığı tekrarlanmaz.
//!
//! - Düğüm bu kütüphanenin kendi tokio çalışma zamanında çalışır; Kotlin'den gelen her çağrı
//!   oraya gönderilir (`suspend fun call`).
//! - Kimlik anahtarı: Android'de [`set_secret_store`] ile Kotlin'in Keystore tabanlı deposu
//!   kaydedilir (K22); kaydedilmeden kimlik oluşturulamaz.

use std::path::PathBuf;
use std::sync::Arc;

use hop_core::config::SessionParams;
use hop_service::ipc::{ReplyIn, UiEvent};
use hop_service::{BuildInfo, Service, Settings, Sink};
use serde::Deserialize;
use serde_json::Value;
use zeroize::Zeroizing;

uniffi::setup_scaffolding!();

/// Kotlin'e giden hata: arayüzde gösterilecek metin.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum HopError {
    #[error("{msg}")]
    Failed { msg: String },
}

impl HopError {
    fn new(msg: impl Into<String>) -> Self {
        Self::Failed { msg: msg.into() }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for HopError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::new(format!("Kotlin geri çağırması başarısız: {}", e.reason))
    }
}

/// Olay ve bildirim ucu (Kotlin uygular).
#[uniffi::export(with_foreign)]
pub trait EventListener: Send + Sync {
    /// `UiEvent` JSON'u (`{"type": "message", ...}`).
    fn on_event(&self, json: String);
    /// Sistem bildirimi isteği (ayarlara göre süzülmüş). `peer`: dokununca açılacak sohbet.
    fn on_notify(&self, title: String, body: String, peer: String);
}

/// Gizli metin deposu (Kotlin uygular: Android Keystore ile şifreli dosya, K22).
#[uniffi::export(with_foreign)]
pub trait SecretStore: Send + Sync {
    fn set(&self, account: String, secret: String) -> Result<(), HopError>;
    fn get(&self, account: String) -> Result<String, HopError>;
    /// Kayıt yoksa da başarılı.
    fn delete(&self, account: String) -> Result<(), HopError>;
}

struct ForeignSecrets(Arc<dyn SecretStore>);

impl hop_app::store::SecretBackend for ForeignSecrets {
    fn set(&self, account: &str, secret: &str) -> anyhow::Result<()> {
        Ok(self.0.set(account.into(), secret.into())?)
    }
    fn get(&self, account: &str) -> anyhow::Result<Zeroizing<String>> {
        Ok(Zeroizing::new(self.0.get(account.into())?))
    }
    fn delete(&self, account: &str) -> anyhow::Result<()> {
        Ok(self.0.delete(account.into())?)
    }
}

/// Platformun gizli metin deposunu kaydeder (uygulama açılışında bir kez; sonrakiler yok
/// sayılır).
#[uniffi::export]
pub fn set_secret_store(store: Arc<dyn SecretStore>) {
    hop_app::store::set_platform_backend(Box::new(ForeignSecrets(store)));
}

/// Android'de çekirdeğin `tracing` günlüklerini logcat'e yönlendirir (bir kez).
fn init_logging() {
    #[cfg(target_os = "android")]
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = tracing_subscriber::registry()
                .with(tracing_subscriber::EnvFilter::new(
                    std::env::var("HOP_LOG").unwrap_or_else(|_| {
                        "info,hop_net::signaling=debug,hop_app::node=debug,rustls=error".into()
                    }),
                ))
                .with(paranoid_android::layer("hop-core"))
                .try_init();
        });
    }
}

struct ListenerSink(Arc<dyn EventListener>);

impl Sink for ListenerSink {
    fn emit(&self, ev: &UiEvent) {
        match serde_json::to_string(ev) {
            Ok(s) => self.0.on_event(s),
            Err(e) => tracing::warn!("olay JSON'a çevrilemedi: {e}"),
        }
    }
    fn notify(&self, title: &str, body: &str, peer: &str) {
        self.0.on_notify(title.into(), body.into(), peer.into());
    }
}

/// Bir kimlik klasörünün hizmeti ve düğümü.
#[derive(uniffi::Object)]
pub struct HopCore {
    svc: Arc<Service>,
    rt: tokio::runtime::Runtime,
}

#[uniffi::export]
impl HopCore {
    /// `home`: uygulamanın özel klasörü (`filesDir/hop`); `downloads`: gelen dosyaların
    /// kaydedileceği klasör; `version`: uygulama sürümü.
    #[uniffi::constructor]
    pub fn new(
        home: String,
        downloads: String,
        version: String,
        listener: Arc<dyn EventListener>,
    ) -> Result<Arc<Self>, HopError> {
        init_logging();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("hop")
            .enable_all()
            .build()
            .map_err(|e| HopError::new(format!("çalışma zamanı kurulamadı: {e}")))?;
        let svc = Service::new(
            PathBuf::from(home),
            PathBuf::from(downloads),
            BuildInfo {
                version,
                build: option_env!("HOP_BUILD").unwrap_or("yerel").into(),
                commit: option_env!("HOP_COMMIT").unwrap_or("bilinmiyor").into(),
            },
            SessionParams::mobile(),
            Arc::new(ListenerSink(listener)),
        );
        Ok(Arc::new(Self { svc, rt }))
    }

    /// Düğümü başlatır (kurulum tamamsa); zaten çalışıyorsa bir şey yapmaz.
    pub fn start(&self) {
        if let Some(task) = self.svc.start() {
            self.rt.spawn(task);
        }
    }

    /// Komut çalıştırır: `args` JSON nesnesi (alan adları masaüstündeki gibi, snake_case),
    /// dönüş JSON. Bilinmeyen komut ya da hatalı argüman hata döner.
    pub async fn call(&self, cmd: String, args: String) -> Result<String, HopError> {
        let svc = self.svc.clone();
        let rt = self.rt.handle().clone();
        let out = self
            .rt
            .spawn(async move { dispatch(&svc, &rt, &cmd, &args).await })
            .await
            .map_err(|e| HopError::new(format!("komut yarıda kaldı: {e}")))?;
        out.map(|v| v.to_string()).map_err(HopError::new)
    }

    /// Düğümü durdurur (uygulamadan çıkış ya da servis kapanışı).
    pub async fn shutdown(&self) {
        let svc = self.svc.clone();
        let _ = self.rt.spawn(async move { svc.shutdown().await }).await;
    }
}

fn args<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, String> {
    let raw = if raw.trim().is_empty() { "{}" } else { raw };
    serde_json::from_str(raw).map_err(|e| format!("argümanlar hatalı: {e}"))
}

fn out<T: serde::Serialize>(r: Result<T, String>) -> Result<Value, String> {
    r.and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
}

#[derive(Deserialize)]
struct Peer {
    peer: String,
}
#[derive(Deserialize)]
struct PeerId {
    peer_id: String,
}
#[derive(Deserialize)]
struct Nick {
    nickname: String,
}
#[derive(Deserialize)]
struct PeerFid {
    peer: String,
    fid: String,
}
#[derive(Deserialize)]
struct PeerIds {
    peer: String,
    ids: Vec<String>,
}

/// Komut tablosu (masaüstündeki `desktop/src/commands.rs` ile aynı adlar).
async fn dispatch(
    svc: &Arc<Service>,
    rt: &tokio::runtime::Handle,
    cmd: &str,
    raw: &str,
) -> Result<Value, String> {
    match cmd {
        "status" => out(svc.status().await),
        "contacts" => out(svc.contacts().await),
        "history" => {
            let a: Peer = args(raw)?;
            out(svc.history(&a.peer).await)
        }
        "send" => {
            #[derive(Deserialize)]
            struct A {
                peer: String,
                text: String,
                reply: Option<ReplyIn>,
            }
            let a: A = args(raw)?;
            out(svc.send(&a.peer, &a.text, a.reply).await)
        }
        "connect" => {
            let a: Peer = args(raw)?;
            out(svc.connect(&a.peer).await)
        }
        "path_status" => {
            let a: Peer = args(raw)?;
            out(svc.path_status(&a.peer).await)
        }
        "pair_offer" => out(svc.pair_offer().await),
        "pair_join" => {
            #[derive(Deserialize)]
            struct A {
                link: String,
            }
            let a: A = args(raw)?;
            out(svc.pair_join(&a.link).await)
        }
        "get_settings" => out(svc.get_settings().await),
        "set_settings" => {
            #[derive(Deserialize)]
            struct A {
                settings: Settings,
            }
            let a: A = args(raw)?;
            out(svc.set_settings(a.settings).await)
        }
        "setup_status" => out(svc.setup_status().await),
        "create_identity" => out(svc.create_identity().await),
        "set_server" => {
            #[derive(Deserialize)]
            struct A {
                addr: String,
                pin: String,
            }
            let a: A = args(raw)?;
            out(svc.set_server(&a.addr, &a.pin).await)
        }
        "register_account" => {
            #[derive(Deserialize)]
            struct A {
                nickname: String,
                invite: Option<String>,
            }
            let a: A = args(raw)?;
            let nick = svc.register_account(&a.nickname, a.invite).await?;
            start_on(svc, rt);
            out(Ok(nick))
        }
        "start" => {
            start_on(svc, rt);
            Ok(Value::Null)
        }
        "find" => {
            let a: Nick = args(raw)?;
            out(svc.find(&a.nickname).await)
        }
        "send_request" => {
            let a: Nick = args(raw)?;
            out(svc.send_request(&a.nickname).await)
        }
        "requests" => out(svc.requests().await),
        "respond" => {
            #[derive(Deserialize)]
            struct A {
                peer_id: String,
                accept: bool,
            }
            let a: A = args(raw)?;
            out(svc.respond(&a.peer_id, a.accept).await)
        }
        "contact_detail" => {
            let a: PeerId = args(raw)?;
            out(svc.contact_detail(&a.peer_id).await)
        }
        "set_verified" => {
            #[derive(Deserialize)]
            struct A {
                peer_id: String,
                verified: bool,
            }
            let a: A = args(raw)?;
            out(svc.set_verified(&a.peer_id, a.verified).await)
        }
        "set_nickname" => {
            let a: Nick = args(raw)?;
            out(svc.set_nickname(&a.nickname).await)
        }
        "delete_account" => {
            #[derive(Deserialize)]
            struct A {
                confirm: String,
            }
            let a: A = args(raw)?;
            out(svc.delete_account(&a.confirm).await)
        }
        "app_info" => out(svc.app_info().await),
        // FCM jetonu (Faz 6.6).
        "set_push_token" => {
            #[derive(Deserialize)]
            struct A {
                token: String,
            }
            let a: A = args(raw)?;
            out(svc.set_push_token(&a.token).await)
        }
        "archive_add" => {
            let a: PeerIds = args(raw)?;
            out(svc.archive_add(&a.peer, &a.ids).await)
        }
        "archive_ids" => {
            let a: Peer = args(raw)?;
            out(svc.archive_ids(&a.peer).await)
        }
        "archive_list" => out(svc.archive_list().await),
        "archive_remove" => {
            let a: PeerIds = args(raw)?;
            out(svc.archive_remove(&a.peer, &a.ids).await)
        }
        // Android'de dosya, seçicinin verdiği içerikten uygulamanın önbelleğine kopyalanıp
        // yoluyla gönderilir.
        "send_file" => {
            #[derive(Deserialize)]
            struct A {
                peer: String,
                path: String,
            }
            let a: A = args(raw)?;
            out(svc.send_file(&a.peer, PathBuf::from(a.path)).await)
        }
        "accept_file" => {
            #[derive(Deserialize)]
            struct A {
                peer: String,
                fid: String,
                name: String,
            }
            let a: A = args(raw)?;
            out(svc.accept_file(&a.peer, &a.fid, &a.name).await)
        }
        "reject_file" => {
            let a: PeerFid = args(raw)?;
            out(svc.reject_file(&a.peer, &a.fid).await)
        }
        "cancel_file" => {
            let a: PeerFid = args(raw)?;
            out(svc.cancel_file(&a.peer, &a.fid).await)
        }
        "send_voice" => {
            #[derive(Deserialize)]
            struct A {
                peer: String,
                wav_b64: String,
            }
            let a: A = args(raw)?;
            let wav = data_encoding::BASE64
                .decode(a.wav_b64.as_bytes())
                .map_err(|_| "kayıt bozuk".to_string())?;
            out(svc.send_voice(&a.peer, &wav).await)
        }
        // Oynatıcı dosyayı doğrudan okur (base64'e gerek yok).
        "voice_path" => {
            #[derive(Deserialize)]
            struct A {
                fid: String,
            }
            let a: A = args(raw)?;
            out(svc
                .voice_path(&a.fid)
                .await
                .map(|p| p.display().to_string()))
        }
        _ => Err(format!("bilinmeyen komut: {cmd}")),
    }
}

fn start_on(svc: &Arc<Service>, rt: &tokio::runtime::Handle) {
    if let Some(task) = svc.start() {
        rt.spawn(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Null;
    impl EventListener for Null {
        fn on_event(&self, _: String) {}
        fn on_notify(&self, _: String, _: String, _: String) {}
    }

    fn core() -> (Arc<HopCore>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hop-ffi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = HopCore::new(
            dir.display().to_string(),
            dir.join("in").display().to_string(),
            "1.2.3".into(),
            Arc::new(Null),
        )
        .unwrap();
        (c, dir)
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn dispatch_errors_and_json() {
        let (c, dir) = core();
        let st: Value =
            serde_json::from_str(&block(c.call("setup_status".into(), String::new())).unwrap())
                .unwrap();
        assert_eq!(st["has_identity"], json!(false));
        assert_eq!(st["running"], json!(false));
        let e = block(c.call("yok".into(), "{}".into())).unwrap_err();
        assert!(e.to_string().contains("bilinmeyen komut"), "{e}");
        let e = block(c.call("history".into(), "{\"kişi\": 1}".into())).unwrap_err();
        assert!(e.to_string().contains("argümanlar hatalı"), "{e}");
        let e = block(c.call("history".into(), "{\"peer\": \"x\"}".into())).unwrap_err();
        assert_eq!(e.to_string(), "sunucuya bağlı değil");
        let info: Value =
            serde_json::from_str(&block(c.call("app_info".into(), "{}".into())).unwrap()).unwrap();
        assert_eq!(info["version"], json!("1.2.3"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
