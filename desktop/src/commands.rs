//! Tauri komutları: `hop_service::Service` üzerine ince sarmalayıcılar (Faz 6.1).
//!
//! Komut ve parametre adları arayüzün `invoke` çağrılarıyla aynı kalmalı. Platforma özgü olan
//! yalnızca dosya seçme penceresi ve "klasörde göster".

use std::path::PathBuf;

use hop_service::archive::ArchDto;
use hop_service::files::revealable;
use hop_service::ipc::{self, ContactDto, MsgDto, PathDto, StatusDto};
use hop_service::setup::{
    AppInfoDto, DetailDto, FoundDto, IdentityDto, PendingDto, RequestDto, SetupDto,
};
use hop_service::{Res, Settings};
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use crate::{start_node, St};

// ---------------------------------------------------------------- sohbet

#[tauri::command]
pub async fn status(state: St<'_>) -> Res<StatusDto> {
    state.svc.status().await
}

#[tauri::command]
pub async fn contacts(state: St<'_>) -> Res<Vec<ContactDto>> {
    state.svc.contacts().await
}

#[tauri::command]
pub async fn history(state: St<'_>, peer: String) -> Res<Vec<MsgDto>> {
    state.svc.history(&peer).await
}

#[tauri::command]
pub async fn send(
    state: St<'_>,
    peer: String,
    text: String,
    reply: Option<ipc::ReplyIn>,
) -> Res<&'static str> {
    state.svc.send(&peer, &text, reply).await
}

#[tauri::command]
pub async fn connect(state: St<'_>, peer: String) -> Res<()> {
    state.svc.connect(&peer).await
}

#[tauri::command]
pub async fn path_status(state: St<'_>, peer: String) -> Res<Option<PathDto>> {
    state.svc.path_status(&peer).await
}

#[tauri::command]
pub async fn pair_offer(state: St<'_>) -> Res<ipc::PairOfferDto> {
    state.svc.pair_offer().await
}

#[tauri::command]
pub async fn pair_join(state: St<'_>, link: String) -> Res<String> {
    state.svc.pair_join(&link).await
}

// ---------------------------------------------------------------- kurulum, ayarlar

#[tauri::command]
pub async fn get_settings(state: St<'_>) -> Res<Settings> {
    state.svc.get_settings().await
}

#[tauri::command]
pub async fn set_settings(state: St<'_>, settings: Settings) -> Res<usize> {
    state.svc.set_settings(settings).await
}

#[tauri::command]
pub async fn setup_status(state: St<'_>) -> Res<SetupDto> {
    state.svc.setup_status().await
}

#[tauri::command]
pub async fn create_identity(state: St<'_>) -> Res<IdentityDto> {
    state.svc.create_identity().await
}

#[tauri::command]
pub async fn set_server(state: St<'_>, addr: String, pin: String) -> Res<()> {
    state.svc.set_server(&addr, &pin).await
}

/// Hesap açar (davet kodu kapalı sunucuda gerekir) ve düğümü başlatır.
#[tauri::command]
pub async fn register_account(
    state: St<'_>,
    nickname: String,
    invite: Option<String>,
) -> Res<Option<String>> {
    let nick = state.svc.register_account(&nickname, invite).await?;
    start_node(&state);
    Ok(nick)
}

/// Kurulum tamam (hesap zaten açıktı): düğümü başlat.
#[tauri::command]
pub async fn start(state: St<'_>) -> Res<()> {
    start_node(&state);
    Ok(())
}

#[tauri::command]
pub async fn find(state: St<'_>, nickname: String) -> Res<Option<FoundDto>> {
    state.svc.find(&nickname).await
}

#[tauri::command]
pub async fn send_request(state: St<'_>, nickname: String) -> Res<RequestDto> {
    state.svc.send_request(&nickname).await
}

#[tauri::command]
pub async fn requests(state: St<'_>) -> Res<Vec<PendingDto>> {
    state.svc.requests().await
}

#[tauri::command]
pub async fn respond(state: St<'_>, peer_id: String, accept: bool) -> Res<Option<String>> {
    state.svc.respond(&peer_id, accept).await
}

#[tauri::command]
pub async fn contact_detail(state: St<'_>, peer_id: String) -> Res<DetailDto> {
    state.svc.contact_detail(&peer_id).await
}

#[tauri::command]
pub async fn set_verified(state: St<'_>, peer_id: String, verified: bool) -> Res<()> {
    state.svc.set_verified(&peer_id, verified).await
}

#[tauri::command]
pub async fn set_nickname(state: St<'_>, nickname: String) -> Res<String> {
    state.svc.set_nickname(&nickname).await
}

#[tauri::command]
pub async fn delete_account(state: St<'_>, confirm: String) -> Res<Vec<String>> {
    state.svc.delete_account(&confirm).await
}

#[tauri::command]
pub async fn app_info(state: St<'_>) -> Res<AppInfoDto> {
    state.svc.app_info().await
}

// ---------------------------------------------------------------- arşiv

#[tauri::command]
pub async fn archive_add(state: St<'_>, peer: String, ids: Vec<String>) -> Res<usize> {
    state.svc.archive_add(&peer, &ids).await
}

#[tauri::command]
pub async fn archive_ids(state: St<'_>, peer: String) -> Res<Vec<String>> {
    state.svc.archive_ids(&peer).await
}

#[tauri::command]
pub async fn archive_list(state: St<'_>) -> Res<Vec<ArchDto>> {
    state.svc.archive_list().await
}

#[tauri::command]
pub async fn archive_remove(state: St<'_>, peer: String, ids: Vec<String>) -> Res<usize> {
    state.svc.archive_remove(&peer, &ids).await
}

// ---------------------------------------------------------------- dosyalar

/// Sürükle-bırakla gelen yol.
#[tauri::command]
pub async fn send_file(state: St<'_>, peer: String, path: String) -> Res<String> {
    state.svc.send_file(&peer, PathBuf::from(path)).await
}

/// Dosya seçme penceresi açar ve seçileni gönderir; vazgeçilirse `None`. Pencere yalnızca
/// Rust tarafında açılır: webview'a dosya sistemi izni verilmez.
#[tauri::command]
pub async fn pick_and_send_file(
    app: AppHandle,
    state: St<'_>,
    peer: String,
) -> Res<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Gönderilecek dosya")
        .pick_file(move |f| {
            let _ = tx.send(f);
        });
    let Some(picked) = rx.await.map_err(|_| "pencere kapandı".to_string())? else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| e.to_string())?;
    state.svc.send_file(&peer, path).await.map(Some)
}

/// Gelen dosyayı İndirilenler'e kaydetmek üzere kabul eder. Dönüş: kaydedilecek yol.
#[tauri::command]
pub async fn accept_file(state: St<'_>, peer: String, fid: String, name: String) -> Res<String> {
    state.svc.accept_file(&peer, &fid, &name).await
}

#[tauri::command]
pub async fn reject_file(state: St<'_>, peer: String, fid: String) -> Res<()> {
    state.svc.reject_file(&peer, &fid).await
}

#[tauri::command]
pub async fn cancel_file(state: St<'_>, peer: String, fid: String) -> Res<()> {
    state.svc.cancel_file(&peer, &fid).await
}

/// Kaydedilen dosyayı dosya yöneticisinde gösterir (yalnızca İndirilenler içindekiler).
#[tauri::command]
pub async fn reveal_file(state: St<'_>, path: String) -> Res<()> {
    let p = PathBuf::from(&path);
    if !revealable(&p, state.svc.downloads_dir()) {
        return Err("bu dosya gösterilemez".into());
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-R").arg(&p).spawn();
    #[cfg(not(target_os = "macos"))]
    let r = std::process::Command::new("xdg-open")
        .arg(p.parent().unwrap_or(std::path::Path::new(".")))
        .spawn();
    r.map(|_| ()).map_err(|e| e.to_string())
}

/// Sesli mesaj gönderir (Faz 5.7): arayüzde kaydedilen WAV, base64.
#[tauri::command]
pub async fn send_voice(state: St<'_>, peer: String, wav_b64: String) -> Res<String> {
    let wav = data_encoding::BASE64
        .decode(wav_b64.as_bytes())
        .map_err(|_| "kayıt bozuk".to_string())?;
    state.svc.send_voice(&peer, &wav).await
}

/// Sesli mesajı oynatmak için (base64 WAV); süresi dolduysa hata.
#[tauri::command]
pub async fn read_voice(state: St<'_>, fid: String) -> Res<String> {
    let data = state.svc.read_voice(&fid).await?;
    Ok(data_encoding::BASE64.encode(&data))
}
