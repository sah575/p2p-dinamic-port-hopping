//! Uygulama hizmet katmanı (Faz 6.1): arayüzün çağırdığı komutlar ve arayüze giden olaylar.
//!
//! Masaüstü (Tauri, `desktop/`) ve Android (`hop-ffi` → Kotlin) aynı katmanı kullanır; arayüze
//! özgü olan yalnızca pencere/bildirim/dosya seçici gibi platform işleridir. Sözleşme `ipc`
//! modülündeki JSON biçimleridir (anlık görüntü testleri).
//!
//! Gizli anahtarlar ve kimlik dosyaları arayüze hiç gelmez; arayüz yalnızca PeerId, ad,
//! nickname, doğrulama durumu ve mesajları görür.

pub mod archive;
pub mod files;
pub mod ipc;
pub mod setup;

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hop_app::chat::{ChatMode, SessionOpts};
use hop_app::node::{Node, NodeEvent, NodeOpts};
use hop_app::store::Store;
use hop_core::config::SessionParams;
use hop_core::handshake::{Capabilities, LocalHello};
use tokio::sync::Mutex;

use ipc::{ContactDto, MsgDto, PathDto, StatusDto, UiEvent};
pub use setup::Settings;

/// Komut hatası: arayüzde gösterilecek metin.
pub type Res<T> = Result<T, String>;

pub(crate) fn errc(e: anyhow::Error) -> String {
    format!("{e:#}")
}

/// Platformun olay ve bildirim ucu (Tauri penceresi ya da Android uygulaması).
pub trait Sink: Send + Sync + 'static {
    /// Arayüze olay (`hop://event` karşılığı).
    fn emit(&self, ev: &UiEvent);
    /// Sistem bildirimi isteği (ayarlara göre süzülmüş). Platform, arayüz öndeyse
    /// göstermeyebilir. `peer`: bildirime dokununca açılacak sohbet.
    fn notify(&self, title: &str, body: &str, peer: &str);
}

/// Sürüm bilgisi (Ayarlar → Hakkında).
#[derive(Debug, Clone)]
pub struct BuildInfo {
    pub version: String,
    pub build: String,
    pub commit: String,
}

/// Uygulama durumu: bir kimlik klasörü (`home`) ve onun düğümü.
pub struct Service {
    pub(crate) home: PathBuf,
    /// Gelen dosyaların kaydedildiği klasör.
    pub(crate) downloads: PathBuf,
    pub(crate) info: BuildInfo,
    pub(crate) sink: Arc<dyn Sink>,
    pub(crate) node: Mutex<Option<Node>>,
    pub(crate) status: Mutex<StatusDto>,
    pub(crate) settings: Mutex<Settings>,
    /// Düğüm başlatıldı ya da başlatılıyor (iki kez başlamasın).
    pub(crate) started: AtomicBool,
    /// Platformun oturum parametreleri (masaüstü / mobil).
    params: SessionParams,
}

impl Service {
    pub fn new(
        home: PathBuf,
        downloads: PathBuf,
        info: BuildInfo,
        params: SessionParams,
        sink: Arc<dyn Sink>,
    ) -> Arc<Self> {
        let settings = Settings::load(&home);
        Arc::new(Self {
            home,
            downloads,
            info,
            sink,
            node: Mutex::new(None),
            status: Mutex::new(StatusDto {
                configured: true,
                online: false,
                peer_id: None,
                nickname: None,
                error: None,
            }),
            settings: Mutex::new(settings),
            started: AtomicBool::new(false),
            params,
        })
    }

    pub fn home(&self) -> &std::path::Path {
        &self.home
    }

    /// Çalışan düğüm (çıkışta kapatmak için).
    pub async fn current_node(&self) -> Option<Node> {
        self.node.lock().await.clone()
    }

    pub(crate) async fn node(&self) -> Res<Node> {
        self.node
            .lock()
            .await
            .clone()
            .ok_or_else(|| "sunucuya bağlı değil".to_string())
    }

    fn node_opts(&self, s: &Settings) -> NodeOpts {
        NodeOpts {
            hello: LocalHello {
                params: SessionParams {
                    interval_ms: s.interval_s.saturating_mul(1000),
                    mode: s.mode(),
                    ..self.params
                },
                caps: Capabilities {
                    ipv6: false,
                    tcp_direct: true,
                },
            },
            session: SessionOpts::default(),
            accept_incoming: true,
            auto_deliver: true,
            watch_network: true,
            msg_ttl_s: s.msg_ttl_min.saturating_mul(60),
            accept_files_dir: None,
        }
    }

    /// Düğümü başlatacak görev; zaten başladıysa `None`. Çağıran kendi çalışma zamanında
    /// çalıştırır (Tauri: `async_runtime::spawn`, Android: FFI'nin tokio'su).
    pub fn start(self: &Arc<Self>) -> Option<impl Future<Output = ()> + Send + 'static> {
        if self.started.swap(true, Ordering::SeqCst) {
            return None;
        }
        let svc = self.clone();
        Some(async move {
            svc.run_node().await;
            // Bitti (kurulum eksik, sunucuya bağlanılamadı ya da oturum durdu): yeniden
            // başlatılabilsin.
            *svc.node.lock().await = None;
            svc.started.store(false, Ordering::SeqCst);
        })
    }

    /// Düğümü durdurur (uygulamadan çıkış).
    pub async fn shutdown(&self) {
        if let Some(n) = self.node.lock().await.clone() {
            n.shutdown().await;
        }
    }

    /// Düğümü başlatır ve olaylarını arayüze iletir.
    async fn run_node(&self) {
        let store = Store::new(self.home.clone());
        let configured = store.has_identity() && store.server().is_ok();
        if !configured {
            let mut s = self.status.lock().await;
            s.configured = false;
            s.error = Some(format!(
                "{} içinde kimlik ya da sunucu ayarı yok",
                self.home.display()
            ));
            self.sink.emit(&UiEvent::Warning {
                text: s.error.clone().unwrap_or_default(),
            });
            return;
        }
        let opts = self.node_opts(&*self.settings.lock().await);
        let (node, mut events) = match Node::start(self.home.clone(), opts).await {
            Ok(x) => x,
            Err(e) => {
                let mut s = self.status.lock().await;
                s.configured = true;
                s.error = Some(format!("{e:#}"));
                self.sink.emit(&UiEvent::ServerLost {
                    error: format!("{e:#}"),
                });
                return;
            }
        };
        // Push jetonu (Android, Faz 6.6): sunucu çevrimdışıyken uyandırabilsin.
        if let Some(t) = self.push_token() {
            let sig = node.signal().clone();
            tokio::spawn(async move {
                if let Err(e) = sig.set_push_token("android", Some(t)).await {
                    tracing::warn!("push jetonu bildirilemedi: {e}");
                }
            });
        }
        *self.node.lock().await = Some(node);
        while let Some(e) = events.recv().await {
            self.track_status(&e).await;
            let Some(ui) = UiEvent::from_node(&e) else {
                continue;
            };
            // Aralık bir oturumda değişti (kim değiştirdiyse): son değer ayar olarak kalır,
            // yeni oturumlar da onunla kurulur.
            if let UiEvent::Interval { interval_ms, .. } = &ui {
                let mut s = self.settings.lock().await;
                let secs = (interval_ms / 1000).clamp(setup::MIN_INTERVAL_S, setup::MAX_INTERVAL_S);
                if s.interval_s != secs {
                    s.interval_s = secs;
                    if let Err(err) = s.save(&self.home) {
                        tracing::warn!("ayar kaydedilemedi: {err}");
                    }
                }
            }
            if let Some((title, body, peer)) = self.notification(&ui).await {
                self.sink.notify(&title, &body, &peer);
            }
            self.sink.emit(&ui);
        }
    }

    async fn track_status(&self, e: &NodeEvent) {
        let mut s = self.status.lock().await;
        match e {
            NodeEvent::Online { peer_id, nickname } => {
                *s = StatusDto {
                    configured: true,
                    online: true,
                    peer_id: Some(peer_id.to_string()),
                    nickname: nickname.clone(),
                    error: None,
                };
            }
            NodeEvent::ServerLost(err) => {
                s.online = false;
                s.error = Some(err.clone());
            }
            NodeEvent::ServerBack => {
                s.online = true;
                s.error = None;
            }
            NodeEvent::Stopped(r) => {
                s.online = false;
                s.error = Some(r.clone());
            }
            _ => {}
        }
    }

    /// Olay bildirim gerektiriyor mu (ayarlara göre): (başlık, metin).
    async fn notification(&self, ui: &UiEvent) -> Option<(String, String, String)> {
        let s = self.settings.lock().await.clone();
        let body = match ui {
            // Dosya teklifi her zaman (kabul gerektirir).
            UiEvent::FileOffered {
                peer,
                name,
                file,
                kind,
                ..
            } => (
                peer.clone(),
                name.clone(),
                if *kind == "voice" {
                    "🎤 sesli mesaj".to_string()
                } else {
                    format!("📎 dosya göndermek istiyor: {file}")
                },
            ),
            UiEvent::Message {
                peer, name, text, ..
            } if s.notifications => (
                peer.clone(),
                name.clone(),
                if s.preview {
                    text.clone()
                } else {
                    "yeni mesaj".to_string()
                },
            ),
            _ => return None,
        };
        let (peer, title, text) = body;
        Some((title, text.chars().take(120).collect(), peer))
    }

    // ------------------------------------------------------------ push (6.6)

    fn push_token_path(&self) -> PathBuf {
        self.home.join("push_token")
    }

    fn push_token(&self) -> Option<String> {
        std::fs::read_to_string(self.push_token_path())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Platformun push jetonu (FCM) değişti: saklanır, düğüm çalışıyorsa sunucuya bildirilir
    /// (düğüm her açılışta da bildirir). Gizli değildir ama yalnızca bu cihazdadır.
    pub async fn set_push_token(&self, token: &str) -> Res<()> {
        let token = token.trim();
        if token.is_empty() || token.len() > hop_proto::msg::MAX_PUSH_TOKEN {
            return Err("geçersiz push jetonu".into());
        }
        std::fs::create_dir_all(&self.home).map_err(|e| e.to_string())?;
        std::fs::write(self.push_token_path(), token).map_err(|e| e.to_string())?;
        if let Some(n) = self.node.lock().await.clone() {
            n.signal()
                .set_push_token("android", Some(token.to_string()))
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ sohbet komutları

    pub async fn status(&self) -> Res<StatusDto> {
        Ok(self.status.lock().await.clone())
    }

    pub async fn contacts(&self) -> Res<Vec<ContactDto>> {
        let list = Store::new(self.home.clone())
            .load_contacts()
            .map_err(errc)?;
        let node = self.node.lock().await.clone();
        let mut out = Vec::with_capacity(list.len());
        for c in &list {
            let online = match &node {
                Some(n) => n.is_online(&c.peer_id().to_string()).await,
                None => false,
            };
            out.push(ContactDto::new(c, online));
        }
        Ok(out)
    }

    /// Faz 5.2: geçmiş yalnızca çalışan düğümde (gelenler bellekte, gidenler şifreli).
    pub async fn history(&self, peer: &str) -> Res<Vec<MsgDto>> {
        let n = self.node().await?;
        Ok(ipc::history(n.history(peer).await))
    }

    pub async fn send(
        &self,
        peer: &str,
        text: &str,
        reply: Option<ipc::ReplyIn>,
    ) -> Res<&'static str> {
        let n = self.node().await?;
        let reply = reply.map(ipc::ReplyIn::into_reply).transpose()?;
        n.send_reply(peer, text, reply)
            .await
            .map(ipc::send_outcome)
            .map_err(errc)
    }

    pub async fn connect(&self, peer: &str) -> Res<()> {
        let n = self.node().await?;
        n.connect(peer, ChatMode::Chat)
            .await
            .map(|_| ())
            .map_err(errc)
    }

    pub async fn path_status(&self, peer: &str) -> Res<Option<PathDto>> {
        let n = self.node().await?;
        let Some(ctl) = n.session(peer).await else {
            return Ok(None);
        };
        Ok(ctl.status().await.map(PathDto::from))
    }

    /// QR eşleştirme daveti (Faz 4.4): 10 dk, tek kullanımlık.
    pub async fn pair_offer(&self) -> Res<ipc::PairOfferDto> {
        let n = self.node().await?;
        let offer = n.pair_offer().map_err(errc)?;
        let svg = hop_app::pair::qr_svg(&offer.uri).map_err(errc)?;
        Ok(ipc::PairOfferDto {
            qr_data_url: format!(
                "data:image/svg+xml;base64,{}",
                data_encoding::BASE64.encode(svg.as_bytes())
            ),
            uri: offer.uri,
            expires_ms: offer.expires_ms,
        })
    }

    /// QR davet bağlantısıyla eşleşir; dönüş: kişi listesindeki ad.
    pub async fn pair_join(&self, link: &str) -> Res<String> {
        let n = self.node().await?;
        n.pair_join(link).await.map_err(errc)
    }
}
