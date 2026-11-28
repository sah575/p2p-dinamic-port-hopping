//! hop masaüstü uygulaması (Faz 4.3, `docs/FAZ4-PLAN.md` §2.3).
//!
//! Tauri 2 kabuğu: arayüz gömülü statik dosyalardır (HTTP sunucusu yok, dosya sisteminden
//! sunulmaz), çekirdekle yalnızca IPC (`invoke` + `hop://event`) üzerinden konuşur. Uygulama
//! açılınca `hop_app::node::Node` başlar (CLI'deki `hop online` gibi): arkadaşlardan gelen
//! bağlantıları kabul eder, kuyruğu teslim eder, ağ/uyku değişikliğini izler.
//!
//! - Tek örnek: ikinci açılış var olan pencereyi öne getirir (aynı kimlikle iki düğüm sunucuda
//!   birbirini düşürürdü).
//! - Pencere kapanınca uygulama tepside çevrimiçi kalır (K11); "Çık" tamamen kapatır.
//! - Pencere odakta değilken gelen mesaj sistem bildirimi olarak gösterilir.
//!
//! Klasör: `HOP_HOME` ya da `~/.hop` (CLI ile aynı; kimlik ve sunucu ayarı şimdilik CLI ile
//! yapılır, kurulum ekranı 4.5'te).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archive;
mod files;
mod ipc;
mod setup;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hop_app::chat::{ChatMode, SessionOpts};
use hop_app::node::{Node, NodeEvent, NodeOpts};
use hop_app::store::Store;
use hop_core::config::SessionParams;
use hop_core::handshake::{Capabilities, LocalHello};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::Mutex;

use ipc::{ContactDto, MsgDto, PathDto, StatusDto, UiEvent};

/// Uygulama durumu.
pub(crate) struct AppState {
    home: PathBuf,
    node: Mutex<Option<Node>>,
    status: Mutex<StatusDto>,
    settings: Mutex<setup::Settings>,
    /// Düğüm başlatıldı ya da başlatılıyor (iki kez başlamasın).
    started: AtomicBool,
    /// "Çık" seçildi: pencere kapanınca uygulama gerçekten kapanır.
    quitting: AtomicBool,
}

pub(crate) type St<'a> = State<'a, Arc<AppState>>;

fn home_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("HOP_HOME") {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".hop")
}

fn node_opts(settings: &setup::Settings) -> NodeOpts {
    NodeOpts {
        hello: LocalHello {
            params: SessionParams {
                interval_ms: settings.interval_s.saturating_mul(1000),
                mode: settings.mode(),
                ..SessionParams::desktop()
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
        msg_ttl_s: settings.msg_ttl_min.saturating_mul(60),
        accept_files_dir: None,
    }
}

pub(crate) async fn node(state: &AppState) -> Result<Node, String> {
    state
        .node
        .lock()
        .await
        .clone()
        .ok_or_else(|| "sunucuya bağlı değil".to_string())
}

// ---------------------------------------------------------------- komutlar

#[tauri::command]
async fn status(state: St<'_>) -> Result<StatusDto, String> {
    Ok(state.status.lock().await.clone())
}

#[tauri::command]
async fn contacts(state: St<'_>) -> Result<Vec<ContactDto>, String> {
    let list = Store::new(state.home.clone())
        .load_contacts()
        .map_err(|e| format!("{e:#}"))?;
    let node = state.node.lock().await.clone();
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

#[tauri::command]
async fn history(state: St<'_>, peer: String) -> Result<Vec<MsgDto>, String> {
    // Faz 5.2: geçmiş yalnızca çalışan düğümde (gelenler bellekte, gidenler şifreli).
    let n = node(&state).await?;
    Ok(ipc::history(n.history(&peer).await))
}

#[tauri::command]
async fn send(
    state: St<'_>,
    peer: String,
    text: String,
    reply: Option<ipc::ReplyIn>,
) -> Result<&'static str, String> {
    let n = node(&state).await?;
    let reply = reply.map(ipc::ReplyIn::into_reply).transpose()?;
    n.send_reply(&peer, &text, reply)
        .await
        .map(ipc::send_outcome)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn connect(state: St<'_>, peer: String) -> Result<(), String> {
    let n = node(&state).await?;
    n.connect(&peer, ChatMode::Chat)
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn path_status(state: St<'_>, peer: String) -> Result<Option<PathDto>, String> {
    let n = node(&state).await?;
    let Some(ctl) = n.session(&peer).await else {
        return Ok(None);
    };
    Ok(ctl.status().await.map(PathDto::from))
}

/// QR eşleştirme daveti (Faz 4.4): 10 dk, tek kullanımlık.
#[tauri::command]
async fn pair_offer(state: St<'_>) -> Result<ipc::PairOfferDto, String> {
    let n = node(&state).await?;
    let offer = n.pair_offer().map_err(|e| format!("{e:#}"))?;
    let svg = hop_app::pair::qr_svg(&offer.uri).map_err(|e| format!("{e:#}"))?;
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
#[tauri::command]
async fn pair_join(state: St<'_>, link: String) -> Result<String, String> {
    let n = node(&state).await?;
    n.pair_join(&link).await.map_err(|e| format!("{e:#}"))
}

// ---------------------------------------------------------------- düğüm

/// Düğümü (bir kez) başlatır.
pub(crate) fn start_node(app: AppHandle, state: Arc<AppState>) {
    if state.started.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        run_node(app, state.clone()).await;
        // Bitti (kurulum eksik, sunucuya bağlanılamadı ya da oturum durdu): yeniden
        // başlatılabilsin.
        *state.node.lock().await = None;
        state.started.store(false, Ordering::SeqCst);
    });
}

/// Düğümü başlatır ve olaylarını arayüze iletir.
async fn run_node(app: AppHandle, state: Arc<AppState>) {
    let store = Store::new(state.home.clone());
    let configured = store.has_identity() && store.server().is_ok();
    if !configured {
        let mut s = state.status.lock().await;
        s.configured = false;
        s.error = Some(format!(
            "{} içinde kimlik ya da sunucu ayarı yok (şimdilik `hop init`, `hop server set`, \
             `hop register` ile; kurulum ekranı 4.5'te)",
            state.home.display()
        ));
        let _ = app.emit(
            ipc::EVENT,
            UiEvent::Warning {
                text: s.error.clone().unwrap_or_default(),
            },
        );
        return;
    }
    let opts = node_opts(&*state.settings.lock().await);
    let (node, mut events) = match Node::start(state.home.clone(), opts).await {
        Ok(x) => x,
        Err(e) => {
            let mut s = state.status.lock().await;
            s.configured = true;
            s.error = Some(format!("{e:#}"));
            let _ = app.emit(
                ipc::EVENT,
                UiEvent::ServerLost {
                    error: format!("{e:#}"),
                },
            );
            return;
        }
    };
    *state.node.lock().await = Some(node);
    while let Some(e) = events.recv().await {
        match &e {
            NodeEvent::Online { peer_id, nickname } => {
                let mut s = state.status.lock().await;
                *s = StatusDto {
                    configured: true,
                    online: true,
                    peer_id: Some(peer_id.to_string()),
                    nickname: nickname.clone(),
                    error: None,
                };
            }
            NodeEvent::ServerLost(err) => {
                let mut s = state.status.lock().await;
                s.online = false;
                s.error = Some(err.clone());
            }
            NodeEvent::ServerBack => {
                let mut s = state.status.lock().await;
                s.online = true;
                s.error = None;
            }
            NodeEvent::Stopped(r) => {
                let mut s = state.status.lock().await;
                s.online = false;
                s.error = Some(r.clone());
            }
            _ => {}
        }
        let Some(ui) = UiEvent::from_node(&e) else {
            continue;
        };
        // Aralık bir oturumda değişti (kim değiştirdiyse): son değer ayar olarak kalır,
        // yeni oturumlar da onunla kurulur.
        if let UiEvent::Interval { interval_ms, .. } = &ui {
            let mut s = state.settings.lock().await;
            let secs = (interval_ms / 1000).clamp(setup::MIN_INTERVAL_S, setup::MAX_INTERVAL_S);
            if s.interval_s != secs {
                s.interval_s = secs;
                if let Err(err) = s.save(&state.home) {
                    tracing::warn!("ayar kaydedilemedi: {err}");
                }
            }
        }
        // Gelen dosya teklifi: pencere arkadaysa bildirim.
        if let UiEvent::FileOffered {
            name, file, kind, ..
        } = &ui
        {
            let body = if *kind == "voice" {
                "🎤 sesli mesaj".to_string()
            } else {
                format!("📎 dosya göndermek istiyor: {file}")
            };
            notify_if_hidden(&app, name, &body);
        }
        if let UiEvent::Message { name, text, .. } = &ui {
            let s = state.settings.lock().await.clone();
            if s.notifications {
                let body = if s.preview {
                    text.as_str()
                } else {
                    "yeni mesaj"
                };
                notify_if_hidden(&app, name, body);
            }
        }
        let _ = app.emit(ipc::EVENT, ui);
    }
}

/// Pencere odakta değilse sistem bildirimi.
fn notify_if_hidden(app: &AppHandle, name: &str, text: &str) {
    let focused = app
        .get_webview_window("main")
        .and_then(|w| w.is_focused().ok())
        .unwrap_or(false);
    if focused {
        return;
    }
    let body: String = text.chars().take(120).collect();
    if let Err(e) = app.notification().builder().title(name).body(body).show() {
        tracing::debug!("bildirim gösterilemedi: {e}");
    }
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_target(false)
        .init();

    let state = Arc::new(AppState {
        home: home_dir(),
        node: Mutex::new(None),
        status: Mutex::new(StatusDto {
            configured: true,
            online: false,
            peer_id: None,
            nickname: None,
            error: None,
        }),
        quitting: AtomicBool::new(false),
        settings: Mutex::new(setup::Settings::load(&home_dir())),
        started: AtomicBool::new(false),
    });

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_notification::init())
        // Dosya seçme penceresi yalnızca Rust komutundan açılır (webview izni yok).
        .plugin(tauri_plugin_dialog::init())
        // Sesli mesaj (Faz 5.7): webview yalnızca mikrofon isteyebilir; kamera, konum,
        // ekran paylaşımı vb. reddedilir. macOS ayrıca kendi iznini sorar (Info.plist).
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Deny,
        })
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            status,
            contacts,
            history,
            send,
            connect,
            path_status,
            pair_offer,
            pair_join,
            setup::get_settings,
            setup::set_settings,
            setup::setup_status,
            setup::create_identity,
            setup::set_server,
            setup::register_account,
            setup::start,
            setup::find,
            setup::send_request,
            setup::requests,
            setup::respond,
            setup::contact_detail,
            setup::set_verified,
            setup::app_info,
            setup::set_nickname,
            setup::delete_account,
            archive::archive_add,
            archive::archive_ids,
            archive::archive_list,
            archive::archive_remove,
            files::send_file,
            files::pick_and_send_file,
            files::accept_file,
            files::reject_file,
            files::cancel_file,
            files::reveal_file,
            files::send_voice,
            files::read_voice
        ])
        .setup(move |app| {
            // WebKitGTK'da getUserMedia varsayılan kapalı (sesli mesaj, Faz 5.7).
            #[cfg(target_os = "linux")]
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.with_webview(|wv| {
                    use webkit2gtk::{SettingsExt, WebViewExt};
                    if let Some(s) = wv.inner().settings() {
                        s.set_enable_media_stream(true);
                    }
                });
            }
            // Tepsi: pencere kapalıyken de çevrimiçi kalındığını gösterir.
            let show = MenuItem::with_id(app, "show", "Göster", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Çık", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("hop")
                .menu(&menu)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "show" => show_main(app),
                    "quit" => {
                        if let Some(s) = app.try_state::<Arc<AppState>>() {
                            s.quitting.store(true, Ordering::SeqCst);
                        }
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(s) = app.try_state::<Arc<AppState>>() {
                                if let Some(n) = s.node.lock().await.clone() {
                                    n.shutdown().await;
                                }
                            }
                            app.exit(0);
                        });
                    }
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            start_node(app.handle().clone(), state.clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let quitting = window
                    .app_handle()
                    .try_state::<Arc<AppState>>()
                    .is_some_and(|s| s.quitting.load(Ordering::SeqCst));
                if !quitting {
                    // K11: kapatınca tepside çevrimiçi kal.
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("uygulama başlatılamadı");

    app.run(|app, event| {
        // macOS: Dock simgesine tıklanınca pencereyi geri getir.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            show_main(app);
        }
        let _ = (app, &event);
    });
}
