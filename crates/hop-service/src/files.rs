//! Dosya aktarımı ve sesli mesaj komutları (Faz 5.6, 5.7). Dosya seçme penceresi ve
//! "klasörde göster" platforma özgüdür (masaüstü / Android); burada yalnızca yol alır.

use std::path::{Path, PathBuf};

use hop_app::files::{safe_name, unique_path};
use hop_core::app::{FileId, FileKind};

use crate::{errc, Res, Service};

pub fn parse_fid(s: &str) -> Res<FileId> {
    data_encoding::HEXLOWER
        .decode(s.as_bytes())
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| "geçersiz aktarım kimliği".to_string())
}

/// Yalnızca gelen dosyalar klasöründeki bir dosya gösterilir (arayüzden gelen yola
/// güvenilmez).
pub fn revealable(path: &Path, dir: &Path) -> bool {
    match (path.canonicalize(), dir.canonicalize()) {
        (Ok(p), Ok(d)) => p.starts_with(&d) && p.is_file(),
        _ => false,
    }
}

impl Service {
    /// Gelen dosyaların kaydedildiği klasör.
    pub fn downloads_dir(&self) -> &Path {
        &self.downloads
    }

    /// Dosya gönderir (sürükle-bırak, seçici ya da Android'de geçici kopya). Dönüş: aktarım
    /// kimliği (hex).
    pub async fn send_file(&self, peer: &str, path: PathBuf) -> Res<String> {
        let n = self.node().await?;
        n.send_file(peer, path, FileKind::File)
            .await
            .map(|f| hop_app::messages::id_hex(&f))
            .map_err(errc)
    }

    /// Gelen dosyayı gelen dosyalar klasörüne kaydetmek üzere kabul eder. Dönüş:
    /// kaydedilecek yol.
    pub async fn accept_file(&self, peer: &str, fid: &str, name: &str) -> Res<String> {
        let fid = parse_fid(fid)?;
        let dir = &self.downloads;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let dest = unique_path(dir, &safe_name(name));
        let n = self.node().await?;
        n.accept_file(peer, fid, dest.clone()).await.map_err(errc)?;
        Ok(dest.display().to_string())
    }

    pub async fn reject_file(&self, peer: &str, fid: &str) -> Res<()> {
        let fid = parse_fid(fid)?;
        self.node()
            .await?
            .reject_file(peer, fid)
            .await
            .map_err(errc)
    }

    pub async fn cancel_file(&self, peer: &str, fid: &str) -> Res<()> {
        let fid = parse_fid(fid)?;
        self.node()
            .await?
            .cancel_file(peer, fid)
            .await
            .map_err(errc)
    }

    /// Sesli mesaj gönderir (Faz 5.7): 16 kHz tek kanal WAV.
    pub async fn send_voice(&self, peer: &str, wav: &[u8]) -> Res<String> {
        if !wav.starts_with(b"RIFF") {
            return Err("WAV değil".into());
        }
        let n = self.node().await?;
        n.send_voice(peer, wav)
            .await
            .map(|f| hop_app::messages::id_hex(&f))
            .map_err(errc)
    }

    /// Sesli mesajın dosya yolu (oynatmak için); süresi dolduysa hata.
    pub async fn voice_path(&self, fid: &str) -> Res<PathBuf> {
        let fid = parse_fid(fid)?;
        self.node()
            .await?
            .voice_path(fid)
            .await
            .ok_or_else(|| "sesli mesajın süresi dolmuş".to_string())
    }

    /// Sesli mesajın içeriği (masaüstü arayüzü base64 ister).
    pub async fn read_voice(&self, fid: &str) -> Res<Vec<u8>> {
        let path = self.voice_path(fid).await?;
        std::fs::read(&path).map_err(|e| e.to_string())
    }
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
