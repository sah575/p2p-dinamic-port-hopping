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

mod commands;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use hop_core::config::SessionParams;
use hop_service::ipc::{self, UiEvent};
use hop_service::{BuildInfo, Service, Sink};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_notification::NotificationExt;

/// Uygulama durumu: ortak hizmet katmanı (`hop-service`) + masaüstüne özgü bayrak.
pub(crate) struct AppState {
    svc: Arc<Service>,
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

/// Gelen dosyaların kaydedildiği klasör: `~/Downloads` (yoksa oluşturulur).
fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Downloads")
}

/// Olayları pencereye, bildirimleri (pencere arkadaysa) sisteme iletir.
struct TauriSink {
    app: OnceLock<AppHandle>,
}

impl Sink for TauriSink {
    fn emit(&self, ev: &UiEvent) {
        if let Some(app) = self.app.get() {
            let _ = app.emit(ipc::EVENT, ev);
        }
    }

    fn notify(&self, title: &str, body: &str, _peer: &str) {
        if let Some(app) = self.app.get() {
            notify_if_hidden(app, title, body);
        }
    }
}

/// Düğümü (bir kez) başlatır.
pub(crate) fn start_node(state: &AppState) {
    if let Some(task) = state.svc.start() {
        tauri::async_runtime::spawn(task);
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

    let context = tauri::generate_context!();
    let sink = Arc::new(TauriSink {
        app: OnceLock::new(),
    });
    let svc = Service::new(
        home_dir(),
        downloads_dir(),
        BuildInfo {
            version: context.package_info().version.to_string(),
            build: env!("HOP_BUILD").into(),
            commit: env!("HOP_COMMIT").into(),
        },
        SessionParams::desktop(),
        sink.clone(),
    );
    let state = Arc::new(AppState {
        svc,
        quitting: AtomicBool::new(false),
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
            commands::status,
            commands::contacts,
            commands::history,
            commands::send,
            commands::connect,
            commands::path_status,
            commands::pair_offer,
            commands::pair_join,
            commands::get_settings,
            commands::set_settings,
            commands::setup_status,
            commands::create_identity,
            commands::set_server,
            commands::register_account,
            commands::start,
            commands::find,
            commands::send_request,
            commands::requests,
            commands::respond,
            commands::contact_detail,
            commands::set_verified,
            commands::app_info,
            commands::set_nickname,
            commands::delete_account,
            commands::archive_add,
            commands::archive_ids,
            commands::archive_list,
            commands::archive_remove,
            commands::send_file,
            commands::pick_and_send_file,
            commands::accept_file,
            commands::reject_file,
            commands::cancel_file,
            commands::reveal_file,
            commands::send_voice,
            commands::read_voice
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
                .tooltip("hop4z")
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
                                s.svc.shutdown().await;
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

            let _ = sink.app.set(app.handle().clone());
            start_node(&state);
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
        .build(context)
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
