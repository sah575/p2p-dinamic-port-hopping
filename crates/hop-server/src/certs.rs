//! Sunucu klasörü: kendinden imzalı TLS sertifikası, özel anahtar ve veritabanı.
//!
//! ```text
//! <dizin>/cert.pem   sertifika (istemciler parmak izini sabitler)
//! <dizin>/key.pem    özel anahtar (0600)
//! <dizin>/hop.db     SQLite veritabanı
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
