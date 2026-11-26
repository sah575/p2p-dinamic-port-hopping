//! Dosya aktarımı komutları (Faz 5.6). Dosya seçme penceresi Rust tarafında açılır:
//! webview'a dosya sistemi ya da pencere izni verilmez.

use std::path::{Path, PathBuf};

use hop_app::files::{safe_name, unique_path};
use hop_core::app::{FileId, FileKind};
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use crate::{node, St};

fn errc(e: anyhow::Error) -> String {
    format!("{e:#}")
}

pub fn parse_fid(s: &str) -> Result<FileId, String> {
    data_encoding::HEXLOWER
        .decode(s.as_bytes())
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| "geçersiz aktarım kimliği".to_string())
}

/// Gelen dosyaların kaydedildiği klasör: `~/Downloads` (yoksa oluşturulur).
pub fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Downloads")
}

async fn send_path(state: &St<'_>, peer: &str, path: PathBuf) -> Result<String, String> {
    let n = node(state).await?;
    n.send_file(peer, path, FileKind::File)
        .await
        .map(|f| hop_app::messages::id_hex(&f))
        .map_err(errc)
}

/// Sürükle-bırakla gelen yol.
#[tauri::command]
pub async fn send_file(state: St<'_>, peer: String, path: String) -> Result<String, String> {
    send_path(&state, &peer, PathBuf::from(path)).await
}

/// Dosya seçme penceresi açar ve seçileni gönderir; vazgeçilirse `None`.
#[tauri::command]
pub async fn pick_and_send_file(
    app: AppHandle,
    state: St<'_>,
    peer: String,
) -> Result<Option<String>, String> {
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
    send_path(&state, &peer, path).await.map(Some)
}

/// Gelen dosyayı İndirilenler'e kaydetmek üzere kabul eder. Dönüş: kaydedilecek yol.
#[tauri::command]
pub async fn accept_file(
    state: St<'_>,
    peer: String,
    fid: String,
    name: String,
) -> Result<String, String> {
    let fid = parse_fid(&fid)?;
    let dir = downloads_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dest = unique_path(&dir, &safe_name(&name));
    let n = node(&state).await?;
    n.accept_file(&peer, fid, dest.clone())
        .await
        .map_err(errc)?;
    Ok(dest.display().to_string())
}

#[tauri::command]
pub async fn reject_file(state: St<'_>, peer: String, fid: String) -> Result<(), String> {
    let fid = parse_fid(&fid)?;
    node(&state)
        .await?
        .reject_file(&peer, fid)
        .await
        .map_err(errc)
}

#[tauri::command]
pub async fn cancel_file(state: St<'_>, peer: String, fid: String) -> Result<(), String> {
    let fid = parse_fid(&fid)?;
    node(&state)
        .await?
        .cancel_file(&peer, fid)
        .await
        .map_err(errc)
}

/// Yalnızca İndirilenler içindeki bir dosya gösterilir (arayüzden gelen yola güvenilmez).
pub fn revealable(path: &Path, dir: &Path) -> bool {
    match (path.canonicalize(), dir.canonicalize()) {
        (Ok(p), Ok(d)) => p.starts_with(&d) && p.is_file(),
        _ => false,
    }
}

/// Kaydedilen dosyayı dosya yöneticisinde gösterir.
#[tauri::command]
pub async fn reveal_file(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !revealable(&p, &downloads_dir()) {
        return Err("bu dosya gösterilemez".into());
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-R").arg(&p).spawn();
    #[cfg(not(target_os = "macos"))]
    let r = std::process::Command::new("xdg-open")
        .arg(p.parent().unwrap_or(Path::new(".")))
        .spawn();
    r.map(|_| ()).map_err(|e| e.to_string())
}

/// Sesli mesaj gönderir (Faz 5.7): arayüzde kaydedilen WAV, base64.
#[tauri::command]
pub async fn send_voice(state: St<'_>, peer: String, wav_b64: String) -> Result<String, String> {
    let wav = data_encoding::BASE64
        .decode(wav_b64.as_bytes())
        .map_err(|_| "kayıt bozuk".to_string())?;
    if !wav.starts_with(b"RIFF") {
        return Err("WAV değil".into());
    }
    let n = node(&state).await?;
    n.send_voice(&peer, &wav)
        .await
        .map(|f| hop_app::messages::id_hex(&f))
        .map_err(errc)
}

/// Sesli mesajı oynatmak için (base64 WAV); süresi dolduysa hata.
#[tauri::command]
pub async fn read_voice(state: St<'_>, fid: String) -> Result<String, String> {
    let fid = parse_fid(&fid)?;
    let path = node(&state)
        .await?
        .voice_path(fid)
        .await
        .ok_or("sesli mesajın süresi dolmuş")?;
    let data = std::fs::read(&path).map_err(|e| e.to_string())?;
    Ok(data_encoding::BASE64.encode(&data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fid_and_reveal_rules() {
        assert_eq!(parse_fid(&"0f".repeat(16)).unwrap(), [0x0f; 16]);
        assert!(parse_fid("zz").is_err());
        let d = std::env::temp_dir().join(format!("hop-reveal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("in")).unwrap();
        std::fs::write(d.join("in/a.txt"), b"x").unwrap();
        std::fs::write(d.join("dis.txt"), b"x").unwrap();
        assert!(revealable(&d.join("in/a.txt"), &d.join("in")));
        assert!(
            !revealable(&d.join("in/../dis.txt"), &d.join("in")),
            "dışarı kaçış"
        );
        assert!(!revealable(&d.join("in/yok.txt"), &d.join("in")));
        assert!(!revealable(&d.join("in"), &d.join("in")), "klasör");
        std::fs::remove_dir_all(d).unwrap();
    }
}
