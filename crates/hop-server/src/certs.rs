//! Sunucu klasörü: kendinden imzalı TLS sertifikası, özel anahtar ve veritabanı.
//!
//! ```text
//! <dizin>/cert.pem   sertifika (istemciler parmak izini sabitler)
//! <dizin>/key.pem    özel anahtar (0600)
//! <dizin>/hop.db     SQLite veritabanı
//! <dizin>/turn.secret coturn `static-auth-secret` (0600, ilk TURN kullanımında üretilir)
//! ```

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use hop_proto::tls;

pub struct ServerDir {
    pub dir: PathBuf,
}

impl ServerDir {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn cert_path(&self) -> PathBuf {
        self.dir.join("cert.pem")
    }

    pub fn key_path(&self) -> PathBuf {
        self.dir.join("key.pem")
    }

    pub fn db_path(&self) -> PathBuf {
        self.dir.join("hop.db")
    }

    pub fn turn_secret_path(&self) -> PathBuf {
        self.dir.join("turn.secret")
    }

    /// coturn ile paylaşılan sır; yoksa üretir (32 rastgele bayt, hex).
    pub fn turn_secret(&self) -> Result<String> {
        let path = self.turn_secret_path();
        if !path.exists() {
            let mut raw = [0u8; 32];
            getrandom::fill(&mut raw).expect("işletim sisteminin rastgele sayı üreteci");
            let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            write_private(&path, hex.as_bytes())?;
        }
        let secret = fs::read_to_string(&path)
            .with_context(|| format!("{} okunamadı", path.display()))?
            .trim()
            .to_string();
        if secret.len() < 16 {
            bail!("{} çok kısa (en az 16 karakter)", path.display());
        }
        Ok(secret)
    }

    /// Yeni sertifika ve anahtar üretir. Varsa üzerine yazmaz (istemcilerin sabitlediği
    /// parmak izi değişmesin).
    pub fn init(&self) -> Result<[u8; 32]> {
        if self.cert_path().exists() || self.key_path().exists() {
            bail!(
                "{} içinde zaten sertifika var; parmak izi değişirse istemciler bağlanamaz",
                self.dir.display()
            );
        }
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("{} oluşturulamadı", self.dir.display()))?;
        let ck = rcgen::generate_simple_self_signed(vec![tls::SERVER_NAME.to_string()])?;
        write_private(&self.key_path(), ck.key_pair.serialize_pem().as_bytes())?;
        fs::write(self.cert_path(), ck.cert.pem())?;
        Ok(tls::fingerprint(ck.cert.der()))
    }

    pub fn load_cert(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let cert = fs::read(self.cert_path()).with_context(|| {
            format!(
                "{} okunamadı; önce `hop-server init` çalıştırın",
                self.cert_path().display()
            )
        })?;
        let key = fs::read(self.key_path())
            .with_context(|| format!("{} okunamadı", self.key_path().display()))?;
        Ok((cert, key))
    }

    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        let (cert, _) = self.load_cert()?;
        Ok(tls::fingerprint_pem(&cert)?)
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(data)?;
    Ok(())
}
