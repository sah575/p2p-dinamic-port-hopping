//! Kimlik ve kişi listesinin saklanması (protokol v2 §16).
//!
//! Gizli anahtarlar iki yerden birinde durur:
//! - **Anahtar zinciri** (varsayılan): macOS Keychain, Linux Secret Service (gnome-keyring,
//!   KWallet), Windows Credential Manager. `~/.hop/identity` dosyasında sadece
//!   `store=keyring` ve PeerId bulunur.
//! - **Dosya**: `~/.hop/identity` içinde, yalnızca sahibine okunabilir (0600). Anahtar zinciri
//!   kullanılamayan ortamlarda (sunucu, oturum D-Bus'ı olmayan sistem) yedek.
//!
//! Kişi listesi (`contacts`) gizli değildir; düz dosyada kalır.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hop_core::identity::{Identity, PublicIdentity};
use zeroize::Zeroizing;

/// Anahtar zincirindeki kayıtların servis adı.
const KEYRING_SERVICE: &str = "hop-p2p";

/// Gizli anahtarların nerede saklandığı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStore {
    File,
    Keyring,
}

impl KeyStore {
    pub fn describe(self) -> &'static str {
        match self {
            KeyStore::File => "dosya (0600)",
            KeyStore::Keyring => "işletim sisteminin anahtar zinciri",
        }
    }
}

/// Gizli metin saklayan arka uç (gerçekte OS anahtar zinciri; testte bellek).
pub trait SecretBackend {
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn get(&self, account: &str) -> Result<Zeroizing<String>>;
    /// Kayıt yoksa da başarılı sayılır.
    fn delete(&self, account: &str) -> Result<()>;
}

/// İşletim sisteminin anahtar zinciri (`keyring` crate'i).
///
/// Linux'taki Secret Service arka ucu (zbus) içeride kendi asenkron çalıştırıcısını
/// bloklayarak çağırır; bu, tokio çalışma zamanının içinden yapılırsa panikler. Bu yüzden
/// her çağrı, çalışma zamanı bağlamı olmayan ayrı bir iş parçacığında yapılır.
pub struct OsKeyring;

fn off_runtime<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    std::thread::spawn(f)
        .join()
        .map_err(|_| anyhow::anyhow!("anahtar zinciri iş parçacığı beklenmedik şekilde bitti"))
}

impl SecretBackend for OsKeyring {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        let (account, secret) = (account.to_owned(), Zeroizing::new(secret.to_owned()));
        off_runtime(move || -> Result<()> {
            keyring::Entry::new(KEYRING_SERVICE, &account)?
                .set_password(&secret)
                .context("anahtar zincirine yazılamadı")
        })?
    }

    fn get(&self, account: &str) -> Result<Zeroizing<String>> {
        let account = account.to_owned();
        off_runtime(move || -> Result<Zeroizing<String>> {
            let s = keyring::Entry::new(KEYRING_SERVICE, &account)?
                .get_password()
                .context("anahtar zincirinden okunamadı (kilitli mi, kayıt silinmiş mi?)")?;
            Ok(Zeroizing::new(s))
        })?
    }

    fn delete(&self, account: &str) -> Result<()> {
        let account = account.to_owned();
        off_runtime(move || -> Result<()> {
            match keyring::Entry::new(KEYRING_SERVICE, &account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(e).context("anahtar zincirinden silinemedi"),
            }
        })?
    }
}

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
    backend: Box<dyn SecretBackend>,
}

#[derive(Debug, Clone)]
pub struct Contact {
    pub name: String,
    pub identity: PublicIdentity,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_backend(dir, Box::new(OsKeyring))
    }

    pub fn with_backend(dir: PathBuf, backend: Box<dyn SecretBackend>) -> Self {
        Self { dir, backend }
    }

    /// Bu klasörün kimliği için anahtar zinciri hesap adı (birden fazla `--home` olabilir).
    fn keyring_account(&self) -> String {
        let abs = fs::canonicalize(&self.dir).unwrap_or_else(|_| self.dir.clone());
        format!("identity:{}", abs.display())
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

    fn write_identity_file(&self, body: &str) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("{} oluşturulamadı", self.dir.display()))?;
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

    /// Kimliği `store`'a kaydeder. Anahtar zincirine yazarken geri okuyup doğrular;
    /// dosyaya yazarken eski anahtar zinciri kaydını siler.
    pub fn save_identity(&self, id: &Identity, store: KeyStore) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("{} oluşturulamadı", self.dir.display()))?;
        let secrets = secret_text(id);
        match store {
            KeyStore::Keyring => {
                let account = self.keyring_account();
                self.backend.set(&account, &secrets)?;
                // Geri okuyup doğrula: dosyadaki gizli anahtarlar ancak bundan sonra silinir.
                let back = self.backend.get(&account)?;
                if parse_secrets(&back)?.public() != id.public() {
                    bail!("anahtar zincirine yazılan kimlik geri okunamadı");
                }
                let body = format!(
                    "# hop kimliği — gizli anahtarlar işletim sisteminin anahtar zincirinde\n\
                     store=keyring\ncreated_at={}\npeer_id={}\n",
                    id.public().cert.created_at,
                    id.peer_id()
                );
                self.write_identity_file(&body)?;
            }
            KeyStore::File => {
                let body = format!(
                    "# hop kimliği — GİZLİ, kimseyle paylaşma\nstore=file\n{}",
                    secrets.as_str()
                );
                self.write_identity_file(&body)?;
                // En iyi çaba: anahtar zinciri hiç yoksa (sunucu, D-Bus yok) silinecek kayıt da
                // yoktur. Taşıma sırasında silinemeyen kayıt `move_keys`'te bildirilir.
                if let Err(e) = self.backend.delete(&self.keyring_account()) {
                    tracing::debug!("anahtar zinciri kaydı silinemedi: {e:#}");
                }
            }
        }
        Ok(())
    }

    fn read_identity_file(&self) -> Result<String> {
        let path = self.identity_path();
        fs::read_to_string(&path).with_context(|| {
            format!(
                "kimlik bulunamadı ({}); önce `hop init` çalıştır",
                path.display()
            )
        })
    }

    /// Gizli anahtarların şu an nerede durduğu.
    pub fn key_store(&self) -> Result<KeyStore> {
        let text = self.read_identity_file()?;
        Ok(if text.lines().any(|l| l.trim() == "store=keyring") {
            KeyStore::Keyring
        } else {
            KeyStore::File
        })
    }

    pub fn load_identity(&self) -> Result<Identity> {
        let text = self.read_identity_file()?;
        match self.key_store()? {
            KeyStore::File => parse_secrets(&text).with_context(|| {
                format!("kimlik dosyası bozuk: {}", self.identity_path().display())
            }),
            KeyStore::Keyring => {
                let secrets = self.backend.get(&self.keyring_account())?;
                parse_secrets(&secrets).context("anahtar zincirindeki kimlik bozuk")
            }
        }
    }

    /// Gizli anahtarları diğer depoya taşır.
    pub fn move_keys(&self, to: KeyStore) -> Result<()> {
        let from = self.key_store()?;
        let id = self.load_identity()?;
        self.save_identity(&id, to)?;
        if from == KeyStore::Keyring && to == KeyStore::File {
            if let Err(e) = self.backend.delete(&self.keyring_account()) {
                tracing::warn!(
                    "anahtarlar dosyaya taşındı ama anahtar zincirindeki eski kayıt silinemedi \
                     ({e:#}); 'hop-p2p' kaydını elle silebilirsiniz"
                );
            }
        }
        Ok(())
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

/// Gizli anahtar metni (dosyada ya da anahtar zincirinde aynı biçim).
fn secret_text(id: &Identity) -> Zeroizing<String> {
    let s = id.export_secrets();
    Zeroizing::new(format!(
        "created_at={}\nsign_seed={}\nnoise_private={}\n",
        s.created_at,
        HEXLOWER.encode(s.sign_seed.as_ref()),
        HEXLOWER.encode(s.noise_private.as_ref()),
    ))
}

fn parse_secrets(text: &str) -> Result<Identity> {
    let mut created_at = None;
    let mut sign_seed = None;
    let mut noise_private = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "created_at" => created_at = Some(v.trim().parse::<u64>()?),
            "sign_seed" => sign_seed = Some(Zeroizing::new(hex32(v)?)),
            "noise_private" => noise_private = Some(Zeroizing::new(hex32(v)?)),
            _ => {}
        }
    }
    match (sign_seed, noise_private, created_at) {
        (Some(s), Some(n), Some(c)) => Ok(Identity::from_secrets(&s, &n, c)),
        _ => bail!("gizli anahtarlar eksik"),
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

    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    /// Bellekte anahtar zinciri (testler için).
    #[derive(Clone, Default)]
    struct MemKeyring(Rc<RefCell<HashMap<String, String>>>);

    impl SecretBackend for MemKeyring {
        fn set(&self, account: &str, secret: &str) -> Result<()> {
            self.0.borrow_mut().insert(account.into(), secret.into());
            Ok(())
        }
        fn get(&self, account: &str) -> Result<Zeroizing<String>> {
            self.0
                .borrow()
                .get(account)
                .cloned()
                .map(Zeroizing::new)
                .context("kayıt yok")
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.borrow_mut().remove(account);
            Ok(())
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hop-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn temp_store(name: &str) -> Store {
        Store::with_backend(temp_dir(name), Box::new(MemKeyring::default()))
    }

    #[test]
    fn keyring_storage_keeps_secrets_out_of_file() {
        let mem = MemKeyring::default();
        let store = Store::with_backend(temp_dir("kr"), Box::new(mem.clone()));
        let id = Identity::generate(7);
        store.save_identity(&id, KeyStore::Keyring).unwrap();
        assert_eq!(store.key_store().unwrap(), KeyStore::Keyring);
        let file = fs::read_to_string(store.identity_path()).unwrap();
        assert!(
            !file.contains("sign_seed") && !file.contains("noise_private"),
            "{file}"
        );
        assert!(file.contains(id.peer_id().as_str()));
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        assert_eq!(mem.0.borrow().len(), 1);

        // Dosyaya taşı: anahtar zinciri kaydı silinir, kimlik aynı kalır.
        store.move_keys(KeyStore::File).unwrap();
        assert_eq!(store.key_store().unwrap(), KeyStore::File);
        assert!(mem.0.borrow().is_empty());
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        // Geri anahtar zincirine.
        store.move_keys(KeyStore::Keyring).unwrap();
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        let file = fs::read_to_string(store.identity_path()).unwrap();
        assert!(!file.contains("sign_seed"));
        fs::remove_dir_all(store.dir()).unwrap();
    }

    /// Anahtar zinciri hiç kullanılamıyorsa (yazma ve silme hata verir) dosyaya kayıt
    /// yine de başarılı olmalı (init'teki otomatik geri düşüş).
    #[test]
    fn file_save_succeeds_without_any_keyring() {
        struct NoKeyring;
        impl SecretBackend for NoKeyring {
            fn set(&self, _: &str, _: &str) -> Result<()> {
                bail!("anahtar zinciri yok")
            }
            fn get(&self, _: &str) -> Result<Zeroizing<String>> {
                bail!("anahtar zinciri yok")
            }
            fn delete(&self, _: &str) -> Result<()> {
                bail!("anahtar zinciri yok")
            }
        }
        let store = Store::with_backend(temp_dir("nokr"), Box::new(NoKeyring));
        let id = Identity::generate(1);
        assert!(store.save_identity(&id, KeyStore::Keyring).is_err());
        store.save_identity(&id, KeyStore::File).unwrap();
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn missing_keyring_entry_is_a_clear_error() {
        let mem = MemKeyring::default();
        let store = Store::with_backend(temp_dir("kr-missing"), Box::new(mem.clone()));
        store
            .save_identity(&Identity::generate(1), KeyStore::Keyring)
            .unwrap();
        mem.0.borrow_mut().clear();
        assert!(store.load_identity().is_err());
        fs::remove_dir_all(store.dir()).unwrap();
    }

    /// v0 biçimindeki (store= satırı olmayan) kimlik dosyaları okunmaya devam eder.
    #[test]
    fn legacy_identity_file_still_loads() {
        let store = temp_store("legacy");
        let id = Identity::generate(3);
        fs::create_dir_all(store.dir()).unwrap();
        let s = id.export_secrets();
        fs::write(
            store.identity_path(),
            format!(
                "# eski\ncreated_at={}\nsign_seed={}\nnoise_private={}\n",
                s.created_at,
                HEXLOWER.encode(s.sign_seed.as_ref()),
                HEXLOWER.encode(s.noise_private.as_ref())
            ),
        )
        .unwrap();
        assert_eq!(store.key_store().unwrap(), KeyStore::File);
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn identity_roundtrip() {
        let store = temp_store("id");
        let id = Identity::generate(123);
        store.save_identity(&id, KeyStore::File).unwrap();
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
