//! Kimlik ve kişi listesinin saklanması (protokol v2 §16).
//!
//! Gizli anahtarlar iki yerden birinde durur:
//! - **Anahtar zinciri** (varsayılan): macOS Keychain, Linux Secret Service (gnome-keyring,
//!   KWallet), Windows Credential Manager. `~/.hop/identity` dosyasında sadece
//!   `store=keyring` ve PeerId bulunur.
//! - **Dosya**: `~/.hop/identity` içinde, yalnızca sahibine okunabilir (0600). Anahtar zinciri
//!   kullanılamayan ortamlarda (sunucu, oturum D-Bus'ı olmayan sistem) yedek.
//!
//! Kişi listesi (`contacts`) gizli değildir; düz dosyada kalır. Satır biçimi:
//!
//! ```text
//! <ad> hop2:<kimlik> source=pair|server|manual verified=0|1 [nickname=<nick>]
//! ```
//!
//! Alanları olmayan eski satırlar (`<ad> hop2:…`) kaynağı bilinmeyen, doğrulanmamış kişi
//! olarak okunur.
//!
//! **Anahtar güveni** (`docs/FAZ2-PLAN.md` §4): kişinin kimliği ilk görüldüğünde kaydedilir
//! (TOFU). Sunucu sonradan aynı nickname için **farklı bir kimlik** gösterirse
//! [`KeyChanged`] döner ve bağlantı kurulmaz; kullanıcı ancak kişiyi silip yeniden ekleyerek
//! yeni anahtarı kabul edebilir. Kimlik `peer_id`'ye (imza anahtarına) bağlı olduğundan
//! sunucu var olan bir `peer_id` için sahte kimlik üretemez; yapabileceği tek şey bir
//! nickname'i başka bir hesaba yönlendirmektir — tespit edilen de budur.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hop_core::identity::{Identity, PeerId, PublicIdentity};
use zeroize::Zeroizing;

/// Anahtar zincirindeki kayıtların servis adı.
#[cfg(not(target_os = "android"))]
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
            #[cfg(not(target_os = "android"))]
            KeyStore::Keyring => "işletim sisteminin anahtar zinciri",
            #[cfg(target_os = "android")]
            KeyStore::Keyring => "Android Keystore (donanımda, dışa verilemez)",
        }
    }
}

/// Gizli metin saklayan arka uç (gerçekte OS anahtar zinciri; testte bellek).
pub trait SecretBackend: Send + Sync {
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

#[cfg(not(target_os = "android"))]
fn off_runtime<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    std::thread::spawn(f)
        .join()
        .map_err(|_| anyhow::anyhow!("anahtar zinciri iş parçacığı beklenmedik şekilde bitti"))
}

#[cfg(not(target_os = "android"))]
impl SecretBackend for OsKeyring {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        if let Some(p) = PLATFORM.get() {
            return p.set(account, secret);
        }
        let (account, secret) = (account.to_owned(), Zeroizing::new(secret.to_owned()));
        off_runtime(move || -> Result<()> {
            keyring::Entry::new(KEYRING_SERVICE, &account)?
                .set_password(&secret)
                .context("anahtar zincirine yazılamadı")
        })?
    }

    fn get(&self, account: &str) -> Result<Zeroizing<String>> {
        if let Some(p) = PLATFORM.get() {
            return p.get(account);
        }
        let account = account.to_owned();
        off_runtime(move || -> Result<Zeroizing<String>> {
            let s = keyring::Entry::new(KEYRING_SERVICE, &account)?
                .get_password()
                .context("anahtar zincirinden okunamadı (kilitli mi, kayıt silinmiş mi?)")?;
            Ok(Zeroizing::new(s))
        })?
    }

    fn delete(&self, account: &str) -> Result<()> {
        if let Some(p) = PLATFORM.get() {
            return p.delete(account);
        }
        let account = account.to_owned();
        off_runtime(move || -> Result<()> {
            match keyring::Entry::new(KEYRING_SERVICE, &account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(e).context("anahtar zincirinden silinemedi"),
            }
        })?
    }
}

/// Platformun verdiği "anahtar zinciri" (Faz 6, K22). Android'de tek yol budur: Kotlin tarafı
/// gizli metni uygulamanın özel klasöründe, Android Keystore'daki dışa verilemeyen AES
/// anahtarıyla şifreli saklar. Uygulama açılışta [`set_platform_backend`] ile bir kez kaydeder.
/// Masaüstünde kaydedilirse (FFI testleri) OS anahtar zincirinin yerine geçer.
static PLATFORM: std::sync::OnceLock<Box<dyn SecretBackend>> = std::sync::OnceLock::new();

/// Platformun anahtar deposunu kaydeder (ikinci çağrı yok sayılır).
pub fn set_platform_backend(backend: Box<dyn SecretBackend>) {
    let _ = PLATFORM.set(backend);
}

#[cfg(target_os = "android")]
fn platform() -> Result<&'static dyn SecretBackend> {
    PLATFORM
        .get()
        .map(|b| b.as_ref())
        .context("Android anahtar deposu kaydedilmemiş (set_platform_backend)")
}

#[cfg(target_os = "android")]
impl SecretBackend for OsKeyring {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        platform()?.set(account, secret)
    }

    fn get(&self, account: &str) -> Result<Zeroizing<String>> {
        platform()?.get(account)
    }

    fn delete(&self, account: &str) -> Result<()> {
        platform()?.delete(account)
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

/// Kişinin nereden geldiği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `hop pair` (yüz yüze, 6 haneli kod karşılaştırıldı)
    Pair,
    /// Sinyal sunucusu (nickname araması / arkadaşlık)
    Server,
    /// `hop add` ile elle
    Manual,
    /// QR ile eşleştirme (Faz 4.4; anahtar QR'dan alındı, doğrulanmış)
    Qr,
    /// Eski biçimdeki satır
    Unknown,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pair => "pair",
            Self::Server => "server",
            Self::Manual => "manual",
            Self::Qr => "qr",
            Self::Unknown => "unknown",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "pair" => Self::Pair,
            "server" => Self::Server,
            "manual" => Self::Manual,
            "qr" => Self::Qr,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub name: String,
    pub identity: PublicIdentity,
    pub source: Source,
    /// Güvenlik numarası (ya da eşleştirme kodu) karşılaştırıldı mı?
    pub verified: bool,
    pub nickname: Option<String>,
}

impl Contact {
    pub fn peer_id(&self) -> PeerId {
        self.identity.peer_id()
    }
}

/// Sunucunun gösterdiği kimlik, bu nickname için kaydedilmiş kimlikten farklı.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "⚠ '{name}' kişisinin güvenlik anahtarı değişti! Kayıtlı: {pinned}, sunucunun gösterdiği: \
     {presented}. Bu, karşı tarafın yeni cihaz kurması da olabilir, araya giren biri de. \
     Kişiye başka bir yoldan (telefon, yüz yüze) sor; emin olursan `hop remove {name}` ile \
     silip yeniden ekle ve `hop verify` ile güvenlik numarasını karşılaştır."
)]
pub struct KeyChanged {
    pub name: String,
    pub pinned: String,
    pub presented: String,
}

/// Sunucudan gelen bir kimliğin kişi listesine göre durumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// Kayıtlı kişi, kimlik aynı.
    Known(Contact),
    /// Bilinmeyen kişi.
    Unknown,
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

    fn server_path(&self) -> PathBuf {
        self.dir.join("server")
    }

    /// Sinyal sunucusu: (adres, sertifika parmak izi).
    pub fn server(&self) -> Result<(String, [u8; 32])> {
        let path = self.server_path();
        let text = fs::read_to_string(&path).with_context(|| {
            "sunucu ayarlı değil; `hop server set <ip:port> --pin sha256:…` çalıştır".to_string()
        })?;
        let mut addr = None;
        let mut pin = None;
        for line in text.lines() {
            match line.trim().split_once('=') {
                Some(("addr", v)) => addr = Some(v.to_string()),
                Some(("pin", v)) => pin = Some(hop_proto::tls::parse_pin(v)?),
                _ => {}
            }
        }
        Ok((
            addr.with_context(|| format!("{}: addr yok", path.display()))?,
            pin.with_context(|| format!("{}: pin yok", path.display()))?,
        ))
    }

    pub fn set_server(&self, addr: &str, pin: &[u8; 32]) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(
            self.server_path(),
            format!("addr={addr}\npin={}\n", hop_proto::tls::format_pin(pin)),
        )?;
        Ok(())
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
            let ctx = || format!("{}:{}: bozuk satır", path.display(), i + 1);
            let mut parts = line.split_whitespace();
            let name = parts.next().with_context(ctx)?;
            let id = parts.next().with_context(ctx)?;
            let mut c = Contact {
                name: name.to_string(),
                identity: decode_public(id).with_context(ctx)?,
                source: Source::Unknown,
                verified: false,
                nickname: None,
            };
            for kv in parts {
                match kv.split_once('=') {
                    Some(("source", v)) => c.source = Source::parse(v),
                    Some(("verified", v)) => c.verified = v == "1",
                    Some(("nickname", v)) if !v.is_empty() => c.nickname = Some(v.to_string()),
                    _ => {} // ileriye uyumluluk: bilinmeyen alan yok sayılır
                }
            }
            out.push(c);
        }
        Ok(out)
    }

    /// Listenin tamamını atomik olarak yazar (geçici dosya + yeniden adlandırma).
    fn save_contacts(&self, contacts: &[Contact]) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let mut text = String::from("# hop kişi listesi (ad kimlik alanlar)\n");
        for c in contacts {
            text.push_str(&format!(
                "{} {} source={} verified={}",
                c.name,
                encode_public(&c.identity),
                c.source.as_str(),
                u8::from(c.verified)
            ));
            if let Some(n) = &c.nickname {
                text.push_str(&format!(" nickname={n}"));
            }
            text.push('\n');
        }
        let tmp = self.dir.join("contacts.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.contacts_path())?;
        Ok(())
    }

    pub fn contact(&self, name: &str) -> Result<Option<Contact>> {
        Ok(self.load_contacts()?.into_iter().find(|c| c.name == name))
    }

    /// Bu kimlik kişi listesinde varsa adını döndürür.
    pub fn contact_name_for(&self, identity: &PublicIdentity) -> Result<Option<String>> {
        let pid = identity.peer_id();
        Ok(self
            .load_contacts()?
            .into_iter()
            .find(|c| c.peer_id() == pid)
            .map(|c| c.name))
    }

    /// Yeni bir kişi adı geçerli ve boş mu?
    pub fn check_new_name(&self, name: &str) -> Result<()> {
        if name.is_empty() || name.chars().any(char::is_whitespace) || name.contains('=') {
            bail!("kişi adı boş olamaz, boşluk ve '=' içeremez");
        }
        if self.load_contacts()?.iter().any(|c| c.name == name) {
            bail!("'{name}' adında bir kişi zaten var");
        }
        Ok(())
    }

    /// Elle eklenen (doğrulanmamış) kişi.
    pub fn add_contact(&self, name: &str, identity: &PublicIdentity) -> Result<()> {
        self.add_contact_with(name, identity, Source::Manual, false, None)
    }

    pub fn add_contact_with(
        &self,
        name: &str,
        identity: &PublicIdentity,
        source: Source,
        verified: bool,
        nickname: Option<&str>,
    ) -> Result<()> {
        self.check_new_name(name)?;
        if let Some(existing) = self.contact_name_for(identity)? {
            bail!("bu kimlik zaten '{existing}' adıyla kayıtlı");
        }
        let mut list = self.load_contacts()?;
        list.push(Contact {
            name: name.to_string(),
            identity: identity.clone(),
            source,
            verified,
            nickname: nickname.map(Into::into),
        });
        self.save_contacts(&list)
    }

    /// Kişiyi siler; yoksa `false`.
    pub fn remove_contact(&self, name: &str) -> Result<bool> {
        let mut list = self.load_contacts()?;
        let before = list.len();
        list.retain(|c| c.name != name);
        if list.len() == before {
            return Ok(false);
        }
        self.save_contacts(&list)?;
        Ok(true)
    }

    pub fn set_verified(&self, name: &str, verified: bool) -> Result<()> {
        let mut list = self.load_contacts()?;
        let c = list
            .iter_mut()
            .find(|c| c.name == name)
            .with_context(|| format!("'{name}' adında kişi yok"))?;
        c.verified = verified;
        self.save_contacts(&list)
    }

    /// Sunucunun bir nickname için gösterdiği kimliği kişi listesiyle karşılaştırır
    /// (yazmaz). Kimlik doğrulanmış olmalı (`signaling::verify_peer`).
    pub fn check_server_identity(
        &self,
        nickname: Option<&str>,
        identity: &PublicIdentity,
    ) -> Result<std::result::Result<Trust, KeyChanged>> {
        let pid = identity.peer_id();
        let list = self.load_contacts()?;
        if let Some(c) = list.iter().find(|c| c.peer_id() == pid) {
            return Ok(Ok(Trust::Known(c.clone())));
        }
        if let Some(c) =
            nickname.and_then(|n| list.iter().find(|c| c.nickname.as_deref() == Some(n)))
        {
            return Ok(Err(KeyChanged {
                name: c.name.clone(),
                pinned: c.peer_id().grouped(),
                presented: pid.grouped(),
            }));
        }
        Ok(Ok(Trust::Unknown))
    }

    /// Sunucudan gelen kimliği ilk kullanımda sabitler (TOFU). Kayıtlıysa onu döndürür
    /// (nickname değiştiyse ya da cihaz sertifikası yenilendiyse günceller, doğrulama
    /// durumu korunur); nickname başka bir kimliğe kayıtlıysa [`KeyChanged`].
    pub fn pin_server_identity(
        &self,
        name: &str,
        nickname: Option<&str>,
        identity: &PublicIdentity,
    ) -> Result<std::result::Result<Contact, KeyChanged>> {
        match self.check_server_identity(nickname, identity)? {
            Err(changed) => Ok(Err(changed)),
            Ok(Trust::Known(c)) => {
                let mut list = self.load_contacts()?;
                let entry = list
                    .iter_mut()
                    .find(|x| x.name == c.name)
                    .expect("az önce bulundu");
                // Aynı imza anahtarı, yeni cihaz sertifikası: yalnızca sahibi imzalayabilir.
                entry.identity = identity.clone();
                if let Some(n) = nickname {
                    entry.nickname = Some(n.to_string());
                }
                let updated = entry.clone();
                if updated != c {
                    self.save_contacts(&list)?;
                }
                Ok(Ok(updated))
            }
            Ok(Trust::Unknown) => {
                self.add_contact_with(name, identity, Source::Server, false, nickname)?;
                Ok(Ok(self.contact(name)?.expect("az önce eklendi")))
            }
        }
    }

    /// Klasörde şu an var olan profil verileri ([`PROFILE_ENTRIES`]; silinecekler).
    pub fn profile_entries(&self) -> Vec<&'static str> {
        PROFILE_ENTRIES
            .iter()
            .copied()
            .filter(|n| fs::symlink_metadata(self.dir.join(n)).is_ok())
            .collect()
    }

    /// Bu cihazdaki profili siler (hesap silindikten sonra): anahtar zincirindeki gizli
    /// anahtarlar ve yalnızca [`PROFILE_ENTRIES`]'teki bilinen dosya/klasörler. Klasörün
    /// kendisine ve başka dosyalara (sunucu ayarı `server`, masaüstü ayarları
    /// `desktop.json`, kullanıcının koyduğu her şey) dokunulmaz; sembolik bağlantılar
    /// izlenmez, yalnızca bağlantının kendisi silinir. Dönüş: silinenler.
    pub fn wipe_profile(&self) -> Result<Vec<&'static str>> {
        // Önce anahtar zinciri: silinemezse hiçbir dosyaya dokunulmaz (yeniden denenebilir).
        match self.key_store() {
            Ok(KeyStore::Keyring) => self
                .backend
                .delete(&self.keyring_account())
                .context("anahtar zincirindeki gizli anahtarlar silinemedi")?,
            // Dosyada ya da kimlik yok: varsa artık kayıt da silinsin (en iyi çaba).
            _ => {
                if let Err(e) = self.backend.delete(&self.keyring_account()) {
                    tracing::debug!("anahtar zinciri kaydı silinemedi: {e:#}");
                }
            }
        }
        let mut removed = Vec::new();
        for name in PROFILE_ENTRIES {
            let path = self.dir.join(name);
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("{}", path.display())),
            };
            if meta.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            }
            .with_context(|| format!("{} silinemedi", path.display()))?;
            removed.push(*name);
        }
        Ok(removed)
    }
}

/// Profil klasöründe hesaba ait dosya ve klasörler ([`Store::wipe_profile`]): kimlik, kişi
/// listesi, şifreli giden kutusu ve okundu bilgileri, arşiv, QR eşleştirme kodları, sesli
/// mesajlar ve eski sürümün gelen kutusu.
pub const PROFILE_ENTRIES: &[&str] = &[
    "identity",
    "contacts",
    "contacts.tmp",
    "outbox",
    "seen",
    "archive",
    "pair_offers",
    "voice",
    "inbox",
];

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

    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;

    /// Bellekte anahtar zinciri (testler için).
    #[derive(Clone, Default)]
    struct MemKeyring(Arc<Mutex<HashMap<String, String>>>);

    impl SecretBackend for MemKeyring {
        fn set(&self, account: &str, secret: &str) -> Result<()> {
            self.0.lock().unwrap().insert(account.into(), secret.into());
            Ok(())
        }
        fn get(&self, account: &str) -> Result<Zeroizing<String>> {
            self.0
                .lock()
                .unwrap()
                .get(account)
                .cloned()
                .map(Zeroizing::new)
                .context("kayıt yok")
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.lock().unwrap().remove(account);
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
        assert_eq!(mem.0.lock().unwrap().len(), 1);

        // Dosyaya taşı: anahtar zinciri kaydı silinir, kimlik aynı kalır.
        store.move_keys(KeyStore::File).unwrap();
        assert_eq!(store.key_store().unwrap(), KeyStore::File);
        assert!(mem.0.lock().unwrap().is_empty());
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        // Geri anahtar zincirine.
        store.move_keys(KeyStore::Keyring).unwrap();
        assert_eq!(store.load_identity().unwrap().public(), id.public());
        let file = fs::read_to_string(store.identity_path()).unwrap();
        assert!(!file.contains("sign_seed"));
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn wipe_profile_removes_only_known_entries() {
        let mem = MemKeyring::default();
        let store = Store::with_backend(temp_dir("wipe"), Box::new(mem.clone()));
        let id = Identity::generate(1);
        store.save_identity(&id, KeyStore::Keyring).unwrap();
        store
            .add_contact("ali", Identity::generate(2).public())
            .unwrap();
        store.set_server("1.2.3.4:443", &[7; 32]).unwrap();
        let d = store.dir().to_path_buf();
        for sub in ["outbox", "seen"] {
            fs::create_dir_all(d.join(sub)).unwrap();
            fs::write(d.join(sub).join("PEER"), b"x").unwrap();
        }
        fs::write(d.join("archive"), b"x").unwrap();
        fs::write(d.join("desktop.json"), b"{}").unwrap();
        fs::write(d.join("notlarim.txt"), b"kullanicinin dosyasi").unwrap();
        // Sembolik bağlantı izlenmez: hedefteki dosya kalır.
        let outside = temp_dir("wipe-disari");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("onemli.wav"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, d.join("voice")).unwrap();

        let mut existing = store.profile_entries();
        existing.sort_unstable();
        let mut expected = vec!["archive", "contacts", "identity", "outbox", "seen"];
        #[cfg(unix)]
        expected.push("voice");
        expected.sort_unstable();
        assert_eq!(existing, expected);

        let mut removed = store.wipe_profile().unwrap();
        removed.sort_unstable();
        assert_eq!(removed, expected);
        assert!(
            mem.0.lock().unwrap().is_empty(),
            "anahtar zinciri kaydı silinmeli"
        );
        assert!(!store.has_identity());
        assert!(store.profile_entries().is_empty());
        // Sunucu ayarı, masaüstü ayarları, kullanıcının dosyası ve klasörün kendisi kalır.
        assert!(store.server().is_ok());
        assert!(d.join("desktop.json").exists() && d.join("notlarim.txt").exists());
        assert!(outside.join("onemli.wav").exists());
        // İkinci kez: silinecek bir şey yok, hata da yok.
        assert!(store.wipe_profile().unwrap().is_empty());
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&outside).unwrap();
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
        mem.0.lock().unwrap().clear();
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
    fn legacy_contact_lines_still_load() {
        let store = temp_store("legacy-contacts");
        let a = Identity::generate(1);
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(
            store.contacts_path(),
            format!("# eski\nali {}\n", encode_public(a.public())),
        )
        .unwrap();
        let c = store.contact("ali").unwrap().unwrap();
        assert_eq!(c.source, Source::Unknown);
        assert!(!c.verified);
        // Yeniden yazılınca yeni biçime geçer, bilgi kaybolmaz.
        store.set_verified("ali", true).unwrap();
        let text = fs::read_to_string(store.contacts_path()).unwrap();
        assert!(text.contains("verified=1"), "{text}");
        assert!(store.contact("ali").unwrap().unwrap().verified);
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn contact_fields_roundtrip_and_remove() {
        let store = temp_store("fields");
        let a = Identity::generate(1);
        let b = Identity::generate(1);
        store
            .add_contact_with("ali", a.public(), Source::Pair, true, None)
            .unwrap();
        store
            .add_contact_with("bob", b.public(), Source::Server, false, Some("bobby"))
            .unwrap();
        let list = store.load_contacts().unwrap();
        assert_eq!(list[0].source, Source::Pair);
        assert!(list[0].verified);
        assert_eq!(list[1].nickname.as_deref(), Some("bobby"));
        assert!(!list[1].verified);
        assert!(store.check_new_name("a=b").is_err());
        assert!(store.remove_contact("ali").unwrap());
        assert!(!store.remove_contact("ali").unwrap());
        assert_eq!(store.load_contacts().unwrap().len(), 1);
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn tofu_pins_and_detects_key_change() {
        let store = temp_store("tofu");
        let bob = Identity::generate(1);
        let mallory = Identity::generate(1);

        // İlk görüş: kaydedilir, doğrulanmamış.
        assert_eq!(
            store
                .check_server_identity(Some("bob"), bob.public())
                .unwrap(),
            Ok(Trust::Unknown)
        );
        let c = store
            .pin_server_identity("bob", Some("bob"), bob.public())
            .unwrap()
            .unwrap();
        assert_eq!(c.source, Source::Server);
        assert!(!c.verified);
        store.set_verified("bob", true).unwrap();

        // Aynı kimlik: tanınır, doğrulama korunur.
        let again = store
            .pin_server_identity("baska_ad", Some("bob"), bob.public())
            .unwrap()
            .unwrap();
        assert_eq!(again.name, "bob");
        assert!(again.verified);

        // Sunucu aynı nickname için başka kimlik gösterir: reddedilir, liste değişmez.
        let changed = store
            .pin_server_identity("bob2", Some("bob"), mallory.public())
            .unwrap()
            .unwrap_err();
        assert_eq!(changed.name, "bob");
        assert_eq!(changed.presented, mallory.peer_id().grouped());
        assert!(changed.to_string().contains("değişti"));
        assert_eq!(store.load_contacts().unwrap().len(), 1);
        assert!(store
            .check_server_identity(Some("bob"), mallory.public())
            .unwrap()
            .is_err());

        // Bob nickname değiştirdi: aynı kimlik, yeni nickname güncellenir.
        let renamed = store
            .pin_server_identity("x", Some("robert"), bob.public())
            .unwrap()
            .unwrap();
        assert_eq!(renamed.nickname.as_deref(), Some("robert"));
        assert!(renamed.verified);

        // Kullanıcı açıkça silerse yeni kimlik kabul edilebilir (doğrulanmamış olarak).
        store.remove_contact("bob").unwrap();
        let fresh = store
            .pin_server_identity("bob", Some("bob"), mallory.public())
            .unwrap()
            .unwrap();
        assert!(!fresh.verified);
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn rotated_device_cert_keeps_trust() {
        let store = temp_store("rotate");
        let old = Identity::from_secrets(&[9; 32], &[1; 32], 1);
        let new = Identity::from_secrets(&[9; 32], &[2; 32], 2);
        assert_eq!(old.peer_id(), new.peer_id());
        store
            .pin_server_identity("bob", Some("bob"), old.public())
            .unwrap()
            .unwrap();
        store.set_verified("bob", true).unwrap();
        let c = store
            .pin_server_identity("bob", Some("bob"), new.public())
            .unwrap()
            .unwrap();
        assert_eq!(&c.identity, new.public());
        assert!(c.verified);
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
