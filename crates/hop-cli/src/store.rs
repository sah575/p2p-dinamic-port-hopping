//! Kimlik ve kişi listesinin diskte saklanması.
//!
//! Masaüstü v0: `~/.hop/` altında düz dosyalar. Gizli anahtar dosyası yalnızca sahibine
//! okunabilir (0600). İleride OS anahtar zincirine taşınacak (protokol v2 §16).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hop_core::identity::{Identity, PublicIdentity};

const ID_PREFIX: &str = "hop2:";

/// Paylaşılabilir kimlik metni: `hop2:<base64url(PublicIdentity)>`.
pub fn encode_public(id: &PublicIdentity) -> String {
    format!("{ID_PREFIX}{}", BASE64URL_NOPAD.encode(&id.encode()))
}

pub fn decode_public(s: &str) -> Result<PublicIdentity> {
    let body = s
        .trim()
        .strip_prefix(ID_PREFIX)
        .context("kimlik metni 'hop2:' ile başlamalı")?;
    let bytes = BASE64URL_NOPAD
        .decode(body.as_bytes())
        .context("kimlik metni bozuk (base64)")?;
    let id = PublicIdentity::decode(&bytes).context("kimlik metni bozuk")?;
    id.verify().context("kimlik sertifikası geçersiz")?;
    Ok(id)
}

pub struct Store {
    dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Contact {
    pub name: String,
    pub identity: PublicIdentity,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn identity_path(&self) -> PathBuf {
        self.dir.join("identity")
    }

    fn contacts_path(&self) -> PathBuf {
        self.dir.join("contacts")
    }

    pub fn has_identity(&self) -> bool {
        self.identity_path().exists()
    }

    pub fn save_identity(&self, id: &Identity) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("{} oluşturulamadı", self.dir.display()))?;
        let s = id.export_secrets();
        let body = format!(
            "# hop kimliği — GİZLİ, kimseyle paylaşma\ncreated_at={}\nsign_seed={}\nnoise_private={}\n",
            s.created_at,
            HEXLOWER.encode(s.sign_seed.as_ref()),
            HEXLOWER.encode(s.noise_private.as_ref()),
        );
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(self.identity_path())?;
        f.write_all(body.as_bytes())?;
        Ok(())
    }

    pub fn load_identity(&self) -> Result<Identity> {
        let path = self.identity_path();
        let text = fs::read_to_string(&path).with_context(|| {
            format!(
                "kimlik bulunamadı ({}); önce `hop init` çalıştır",
                path.display()
            )
        })?;
        let mut created_at = None;
        let mut sign_seed = None;
        let mut noise_private = None;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "created_at" => created_at = Some(v.trim().parse::<u64>()?),
                "sign_seed" => sign_seed = Some(hex32(v)?),
                "noise_private" => noise_private = Some(hex32(v)?),
                _ => {}
            }
        }
        match (sign_seed, noise_private, created_at) {
            (Some(s), Some(n), Some(c)) => Ok(Identity::from_secrets(&s, &n, c)),
            _ => bail!("kimlik dosyası eksik veya bozuk: {}", path.display()),
        }
    }

    pub fn load_contacts(&self) -> Result<Vec<Contact>> {
        let path = self.contacts_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for (i, line) in fs::read_to_string(&path)?.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, id) = line
                .split_once(char::is_whitespace)
                .with_context(|| format!("{}:{}: bozuk satır", path.display(), i + 1))?;
            out.push(Contact {
                name: name.to_string(),
                identity: decode_public(id)
                    .with_context(|| format!("{}:{}", path.display(), i + 1))?,
            });
        }
        Ok(out)
    }

    /// Bu kimlik kişi listesinde varsa adını döndürür.
    pub fn contact_name_for(&self, identity: &PublicIdentity) -> Result<Option<String>> {
        Ok(self
            .load_contacts()?
            .into_iter()
            .find(|c| &c.identity == identity)
            .map(|c| c.name))
    }

    /// Yeni bir kişi adı geçerli ve boş mu?
    pub fn check_new_name(&self, name: &str) -> Result<()> {
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            bail!("kişi adı boş olamaz ve boşluk içeremez");
        }
        if self.load_contacts()?.iter().any(|c| c.name == name) {
            bail!("'{name}' adında bir kişi zaten var");
        }
        Ok(())
    }

    pub fn add_contact(&self, name: &str, identity: &PublicIdentity) -> Result<()> {
        self.check_new_name(name)?;
        if let Some(existing) = self.contact_name_for(identity)? {
            bail!("bu kimlik zaten '{existing}' adıyla kayıtlı");
        }
        fs::create_dir_all(&self.dir)?;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.contacts_path())?;
        writeln!(f, "{name} {}", encode_public(identity))?;
        Ok(())
    }
}

fn hex32(s: &str) -> Result<[u8; 32]> {
    let bytes = HEXLOWER
        .decode(s.trim().as_bytes())
        .context("geçersiz hex")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("anahtar 32 bayt olmalı"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("hop-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(dir)
    }

    #[test]
    fn identity_roundtrip() {
        let store = temp_store("id");
        let id = Identity::generate(123);
        store.save_identity(&id).unwrap();
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.identity_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn contacts() {
        let store = temp_store("contacts");
        let a = Identity::generate(1);
        let b = Identity::generate(1);
        store.add_contact("ali", a.public()).unwrap();
        store.add_contact("ayse", b.public()).unwrap();
        assert!(store.add_contact("ali", b.public()).is_err());
        assert!(store.add_contact("baska", a.public()).is_err());
        assert!(store.add_contact("iki kelime", a.public()).is_err());
        let list = store.load_contacts().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(&list[1].identity, b.public());
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn name_checks_and_lookup() {
        let store = temp_store("names");
        let a = Identity::generate(1);
        let b = Identity::generate(1);
        store.add_contact("ali", a.public()).unwrap();
        assert_eq!(
            store.contact_name_for(a.public()).unwrap(),
            Some("ali".into())
        );
        assert_eq!(store.contact_name_for(b.public()).unwrap(), None);
        assert!(store.check_new_name("ali").is_err());
        assert!(store.check_new_name("").is_err());
        assert!(store.check_new_name("iki kelime").is_err());
        store.check_new_name("veli").unwrap();
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn public_id_text() {
        let id = Identity::generate(1);
        let text = encode_public(id.public());
        assert!(text.starts_with("hop2:"));
        assert_eq!(&decode_public(&text).unwrap(), id.public());
        assert!(decode_public("hop2:bozuk").is_err());
        assert!(decode_public(&text[5..]).is_err());
    }
}
