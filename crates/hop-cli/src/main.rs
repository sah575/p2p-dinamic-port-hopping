//! `hop` — masaüstü komut satırı istemcisi.
//!
//! ```text
//! hop init                       # kimlik üret
//! hop id                         # PeerId ve paylaşılacak kimlik metnini göster
//! hop pair [ip]                  # 6 haneli kodla eşleştir (kişi otomatik eklenir)
//! hop add <ad> <hop2:...>        # kişiyi kimlik metniyle elle ekle
//! hop contacts                   # kişileri listele
//! hop listen                     # LAN'da bağlantı bekle (TCP 55000)
//! hop connect <ad> <ip[:port]>   # LAN'da bir kişiye bağlan
//!
//! hop server set <ip:port> --pin sha256:…   # sinyal sunucusu
//! hop register <nick> [--invite KOD]        # hesap aç
//! hop find <nick> / hop request <nick>      # ara / arkadaşlık isteği
//! hop requests / hop accept <nick> / hop reject <nick>
//! hop friends                               # arkadaşlar + çevrimiçi durumu
//! hop online                                # çevrimiçi bekle, gelen bağlantıyı kabul et
//! hop connect <ad>                          # sunucu üzerinden bağlan
//! ```

mod messages;
mod remote;
mod store;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use hop_core::config::{Mode, SessionParams};
use hop_core::control::ConfigChanges;
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::{Identity, PublicIdentity};
use hop_core::schedule::PortRange;
use hop_core::session::{CloseReason, ConfigEvent, RejectReason, Session};
use hop_net::driver::{self, Command, Event, SessionHandle};
use hop_net::lan::{self, LanError, LanListener, DEFAULT_DISCOVERY_PORT};
use hop_net::MonoClock;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;

use crate::messages::{now_ms, Mailbox};
use crate::store::{decode_public, encode_public, KeyStore, Source, Store};
use hop_core::app::{AppMsg, MsgId};

#[derive(Parser)]
#[command(
    name = "hop",
    version,
    about = "P2P dinamik port hopping ile şifreli mesajlaşma"
)]
struct Cli {
    /// Kimlik ve kişilerin tutulduğu klasör (varsayılan: $HOP_HOME ya da ~/.hop)
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Yeni kimlik üretir
    Init {
        /// Var olan kimliğin üzerine yaz (eski kimlik kaybolur!)
        #[arg(long)]
        force: bool,
        /// Gizli anahtarların saklanacağı yer
        #[arg(long, value_enum, default_value_t = KeyStoreArg::Auto)]
        key_store: KeyStoreArg,
    },
    /// PeerId'yi ve karşı tarafa verilecek kimlik metnini gösterir
    Id,
    /// Gizli anahtarların nerede durduğunu gösterir ya da diğer depoya taşır
    KeyStore {
        /// Taşınacak yer (verilmezse sadece gösterir)
        #[arg(value_enum)]
        to: Option<KeyStoreTarget>,
    },
    /// Başka bir cihazla eşleşir: iki ekranda aynı 6 haneli kod görünür, ikiniz de
    /// onaylarsanız kişi kaydedilir. Bir taraf adres vermeden bekler, diğeri adres verir.
    Pair {
        /// Bekleyen cihazın IP adresi (isteğe bağlı `:port`); verilmezse beklenir
        host: Option<String>,
        /// Kişiye verilecek ad (verilmezse sorulur)
        #[arg(long)]
        name: Option<String>,
        /// Beklerken dinlenecek TCP adresi
        #[arg(long, default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_DISCOVERY_PORT)))]
        bind: SocketAddr,
    },
    /// Kişi listesine kimlik metniyle elle ekler
    Add {
        name: String,
        /// Karşı tarafın `hop id` çıktısındaki `hop2:...` metni
        identity: String,
    },
    /// Kişileri listeler (✓ = güvenlik numarası doğrulanmış)
    Contacts,
    /// Bir kişiyle güvenlik numarasını gösterir; iki ekranda aynıysa kişiyi doğrulanmış
    /// olarak işaretler. Numara telefonda ya da yüz yüze karşılaştırılmalı.
    Verify {
        name: String,
        /// Sormadan doğrulanmış işaretle (numarayı başka yoldan karşılaştırdıysan)
        #[arg(long)]
        yes: bool,
    },
    /// Kişiyi siler (anahtarı değişen bir kişiyi yeniden eklemek için)
    Remove { name: String },
    /// LAN'da gelen bağlantıyı bekler
    Listen {
        /// Dinlenecek TCP keşif adresi
        #[arg(long, default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_DISCOVERY_PORT)))]
        bind: SocketAddr,
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Bir kişiye bağlanır: adres verilirse LAN'dan, verilmezse sinyal sunucusu üzerinden
    Connect {
        /// Kişi adı
        name: String,
        /// LAN: karşı tarafın IP adresi (isteğe bağlı `:port`)
        host: Option<String>,
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Sinyal sunucusu ayarı
    Server {
        #[command(subcommand)]
        cmd: ServerCmd,
    },
    /// Sunucuda hesap açar (hesap varsa nickname'i değiştirir)
    Register {
        /// a–z, 0–9, _ ; 3–20 karakter
        nickname: String,
        /// Kapalı sunucuda davet kodu
        #[arg(long)]
        invite: Option<String>,
    },
    /// Nickname ile kişi arar; güvenlik numarasını gösterir
    Find { nickname: String },
    /// Arkadaşlık isteği gönderir
    Request { nickname: String },
    /// Bekleyen arkadaşlık isteklerini listeler
    Requests,
    /// Gelen isteği kabul eder
    Accept {
        /// nickname ya da PeerId
        who: String,
    },
    /// Gelen isteği reddeder (karşı tarafa bildirilmez)
    Reject { who: String },
    /// Arkadaş listesi ve çevrimiçi durumu
    Friends,
    /// Tanılama: bu ağın NAT türünü ölçer (doğrudan bağlantı şansı)
    Nat,
    /// Tanılama: sunucudan kısa ömürlü TURN kimlik bilgisi alır
    Turn {
        #[arg(long)]
        show_password: bool,
    },
    /// Sunucuya bağlı kalır: arkadaşlardan gelen bağlantıları kabul eder, çevrimiçi olan
    /// arkadaşlara kuyruktaki mesajları teslim eder
    Online {
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Mesaj gönderir: karşı taraf çevrimiçiyse hemen, değilse kuyruğa (⏳) alır
    Send {
        /// Kişi adı
        name: String,
        /// Mesaj
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Giden mesajlar ve durumları: ⏳ kuyrukta, ✓ gönderildi, ✓✓ teslim edildi
    Outbox,
    /// Gelen mesajlar
    Inbox {
        /// Yalnızca bu kişiden
        name: Option<String>,
    },
}

#[derive(Subcommand)]
enum ServerCmd {
    /// Sunucu adresini ve sertifika parmak izini kaydeder
    Set {
        /// `ip:port`, ör. 188.132.198.43:443
        addr: String,
        /// Sunucu yöneticisinin verdiği `sha256:…` parmak izi (`hop-server fingerprint`)
        #[arg(long)]
        pin: String,
    },
    /// Kayıtlı sunucuyu gösterir
    Show,
}

#[derive(Clone, Copy, ValueEnum)]
enum KeyStoreArg {
    /// Anahtar zinciri; kullanılamıyorsa dosya
    Auto,
    /// İşletim sisteminin anahtar zinciri (Keychain, Secret Service)
    Keyring,
    /// ~/.hop/identity dosyası (0600)
    File,
}

#[derive(Clone, Copy, ValueEnum)]
enum KeyStoreTarget {
    Keyring,
    File,
}

impl From<KeyStoreTarget> for KeyStore {
    fn from(t: KeyStoreTarget) -> Self {
        match t {
            KeyStoreTarget::Keyring => KeyStore::Keyring,
            KeyStoreTarget::File => KeyStore::File,
        }
    }
}

#[derive(clap::Args, Clone, Copy)]
pub(crate) struct SessionArgs {
    /// Port değiştirme aralığı (saniye)
    #[arg(long, default_value_t = 10)]
    interval: u32,
    /// Taşıma modu
    #[arg(long, value_enum, default_value_t = ModeArg::Auto)]
    mode: ModeArg,
    /// Oturum anahtarlarını yenileme aralığı (saniye; yenilemeyi A tarafı başlatır)
    #[arg(long, default_value_t = 1800)]
    rekey_interval: u64,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Auto,
    Udp,
    Tcp,
}

impl Default for SessionArgs {
    fn default() -> Self {
        Self {
            interval: 10,
            mode: ModeArg::Auto,
            rekey_interval: 1800,
        }
    }
}

impl SessionArgs {
    pub(crate) fn hello(self) -> Result<LocalHello> {
        let mode = match self.mode {
            ModeArg::Auto => Mode::Auto,
            ModeArg::Udp => Mode::Udp,
            ModeArg::Tcp => Mode::Tcp,
        };
        let params = SessionParams {
            interval_ms: self.interval.saturating_mul(1000),
            mode,
            ..SessionParams::desktop()
        };
        params.validate().context("geçersiz oturum parametresi")?;
        Ok(LocalHello {
            params,
            // LAN modu: doğrudan yol, TCP kullanılabilir (§11.1).
            caps: Capabilities {
                ipv6: false,
                tcp_direct: true,
            },
        })
    }
}

fn home_dir(arg: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = arg {
        return Ok(p);
    }
    if let Some(p) = std::env::var_os("HOP_HOME") {
        return Ok(PathBuf::from(p));
    }
    let home = std::env::var_os("HOME").context("HOME tanımlı değil; --home kullan")?;
    Ok(PathBuf::from(home).join(".hop"))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let store = Store::new(home_dir(cli.home)?);

    match cli.command {
        Cmd::Init { force, key_store } => {
            if store.has_identity() && !force {
                bail!(
                    "{} içinde zaten bir kimlik var (`hop id` ile bak; üzerine yazmak için --force)",
                    store.dir().display()
                );
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let id = Identity::generate(now);
            let used = match key_store {
                KeyStoreArg::File => {
                    store.save_identity(&id, KeyStore::File)?;
                    KeyStore::File
                }
                KeyStoreArg::Keyring => {
                    store.save_identity(&id, KeyStore::Keyring)?;
                    KeyStore::Keyring
                }
                KeyStoreArg::Auto => match store.save_identity(&id, KeyStore::Keyring) {
                    Ok(()) => KeyStore::Keyring,
                    Err(e) => {
                        tracing::warn!(
                            "anahtar zinciri kullanılamadı ({e:#}); gizli anahtarlar dosyaya yazılıyor"
                        );
                        store.save_identity(&id, KeyStore::File)?;
                        KeyStore::File
                    }
                },
            };
            println!("Kimlik oluşturuldu: {}", store.dir().display());
            println!("Gizli anahtarlar: {}", used.describe());
            print_id(&id);
        }
        Cmd::Id => {
            let id = store.load_identity()?;
            println!("Gizli anahtarlar: {}", store.key_store()?.describe());
            print_id(&id);
        }
        Cmd::KeyStore { to } => {
            let current = store.key_store()?;
            match to.map(KeyStore::from) {
                None => println!("Gizli anahtarlar: {}", current.describe()),
                Some(t) if t == current => {
                    println!("Gizli anahtarlar zaten burada: {}", t.describe())
                }
                Some(t) => {
                    store.move_keys(t)?;
                    println!(
                        "Gizli anahtarlar taşındı: {} → {}",
                        current.describe(),
                        t.describe()
                    );
                    if t == KeyStore::Keyring {
                        println!(
                            "Not: eski dosyanın üzerine yazıldı; SSD'lerde eski bloklar fiziksel olarak hemen silinmeyebilir."
                        );
                    }
                }
            }
        }
        Cmd::Add { name, identity } => {
            let id = decode_public(&identity)?;
            store.add_contact(&name, &id)?;
            println!("'{name}' eklendi. PeerId: {}", id.peer_id().grouped());
            println!("Bu PeerId'yi karşı tarafın ekranındakiyle karşılaştır.");
        }
        Cmd::Contacts => {
            let contacts = store.load_contacts()?;
            if contacts.is_empty() {
                println!("Kişi yok. `hop pair` ya da `hop add <ad> <hop2:...>` ile ekle.");
            }
            let mut unverified = false;
            for c in &contacts {
                unverified |= !c.verified;
                println!(
                    "{} {:<16} {:<8} {:<20} {}",
                    if c.verified { "✓" } else { "·" },
                    c.name,
                    source_text(c.source),
                    c.nickname
                        .as_deref()
                        .map(|n| format!("@{n}"))
                        .unwrap_or_default(),
                    c.peer_id().grouped()
                );
            }
            if unverified {
                println!();
                println!(
                    "· = doğrulanmamış. `hop verify <ad>` ile güvenlik numarasını karşılaştır."
                );
            }
        }
        Cmd::Verify { name, yes } => verify(&store, &name, yes).await?,
        Cmd::Remove { name } => {
            if store.remove_contact(&name)? {
                println!("'{name}' silindi.");
            } else {
                bail!("'{name}' adında kişi yok");
            }
        }
        Cmd::Pair { host, name, bind } => pair(&store, host, name, bind).await?,
        Cmd::Listen { bind, session } => listen(&store, bind, session).await?,
        Cmd::Connect {
            name,
            host: Some(host),
            session,
        } => connect(&store, &name, &host, session).await?,
        Cmd::Connect {
            name,
            host: None,
            session,
        } => {
            let contact = store
                .contact(&name)?
                .with_context(|| format!("'{name}' adında kişi yok (`hop contacts`)"))?;
            let clock = MonoClock::new();
            let (c, wan) = remote::dial(&store, &contact, session.hello()?, &clock).await?;
            let mailbox = Mailbox::new(store.dir());
            run_chat(
                c,
                contact.name,
                clock,
                session,
                &mailbox,
                ChatMode::Interactive { close_on_eof: true },
                Some(wan),
            )
            .await?;
        }
        Cmd::Server { cmd } => match cmd {
            ServerCmd::Set { addr, pin } => {
                let pin = hop_proto::tls::parse_pin(&pin)?;
                if addr.parse::<SocketAddr>().is_err() && !addr.contains(':') {
                    bail!("adres `ip:port` biçiminde olmalı");
                }
                store.set_server(&addr, &pin)?;
                println!("Sunucu kaydedildi: {addr}");
            }
            ServerCmd::Show => {
                let (addr, pin) = store.server()?;
                println!("{addr}  {}", hop_proto::tls::format_pin(&pin));
            }
        },
        Cmd::Register { nickname, invite } => {
            remote::register(&store, &nickname, invite.as_deref()).await?
        }
        Cmd::Find { nickname } => remote::find(&store, &nickname).await?,
        Cmd::Request { nickname } => remote::request(&store, &nickname).await?,
        Cmd::Requests => remote::requests(&store).await?,
        Cmd::Accept { who } => remote::respond(&store, &who, true).await?,
        Cmd::Reject { who } => remote::respond(&store, &who, false).await?,
        Cmd::Friends => remote::friends(&store).await?,
        Cmd::Turn { show_password } => remote::turn(&store, show_password).await?,
        Cmd::Nat => remote::nat(&store).await?,
        Cmd::Online { session } => remote::online(&store, session).await?,
        Cmd::Send { name, text } => remote::send(&store, &name, &text.join(" ")).await?,
        Cmd::Outbox => print_outbox(&store)?,
        Cmd::Inbox { name } => print_inbox(&store, name.as_deref())?,
    }
    Ok(())
}

fn source_text(s: Source) -> &'static str {
    match s {
        Source::Pair => "eşleşme",
        Source::Server => "sunucu",
        Source::Manual => "elle",
        Source::Unknown => "eski",
    }
}

async fn verify(store: &Store, name: &str, yes: bool) -> Result<()> {
    let me = store.load_identity()?;
    let c = store
        .contact(name)?
        .with_context(|| format!("'{name}' adında kişi yok (`hop contacts`)"))?;
    let number = hop_core::identity::safety_number(me.public(), &c.identity);
    println!("Sen:     {}", me.peer_id().grouped());
    println!("{name}: {}", c.peer_id().grouped());
    println!();
    println!("  Güvenlik numarası:  {number}");
    println!();
    println!("{name} de `hop verify` ile kendi ekranında aynı numarayı görmeli.");
    println!("Telefonda ya da yüz yüze karşılaştırın (bu sohbetin içinden değil).");
    if c.verified {
        println!("✓ Bu kişi zaten doğrulanmış.");
        return Ok(());
    }
    let ok = if yes {
        true
    } else {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        let answer = prompt(&mut lines, "Numaralar aynı mı? [e/H] ").await?;
        matches!(answer.as_deref(), Some("e" | "E" | "evet" | "y" | "yes"))
    };
    if ok {
        store.set_verified(name, true)?;
        println!("✓ '{name}' doğrulanmış olarak işaretlendi.");
    } else {
        println!("✗ İşaretlenmedi. Numaralar farklıysa araya biri girmiş olabilir; bu kişiyle");
        println!("  hassas bir şey paylaşmadan önce başka bir yoldan konuşun.");
    }
    Ok(())
}

fn print_id(id: &Identity) {
    println!("PeerId: {}", id.peer_id().grouped());
    println!();
    println!("Karşı tarafa bunu ver (`hop add <ad> <metin>`):");
    println!("{}", encode_public(id.public()));
}

fn parse_host(host: &str) -> Result<SocketAddr> {
    match host.parse::<SocketAddr>() {
        Ok(a) => Ok(a),
        Err(_) => Ok(SocketAddr::new(
            host.parse::<IpAddr>()
                .with_context(|| format!("geçersiz adres: {host}"))?,
            DEFAULT_DISCOVERY_PORT,
        )),
    }
}

/// Satır okur (stdin kapandıysa `None`).
async fn prompt(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    question: &str,
) -> Result<Option<String>> {
    use std::io::Write as _;
    print!("{question}");
    std::io::stdout().flush().ok();
    Ok(lines.next_line().await?.map(|l| l.trim().to_string()))
}

async fn pair(
    store: &Store,
    host: Option<String>,
    name: Option<String>,
    bind: SocketAddr,
) -> Result<()> {
    let identity = store.load_identity()?;
    let clock = MonoClock::new();
    let pairing = match host {
        Some(h) => {
            let addr = parse_host(&h)?;
            println!("{addr} ile eşleştirme başlatılıyor...");
            lan::pair_connect(addr, &identity, &clock)
                .await
                .with_context(|| format!("{addr} ile eşleştirme el sıkışması başarısız"))?
        }
        None => {
            let listener = LanListener::bind(bind)
                .await
                .with_context(|| format!("{bind} dinlenemedi"))?;
            println!(
                "Eşleştirme bekleniyor: {} — diğer cihazda `hop pair <bu cihazın IP'si>` çalıştırın.",
                listener.local_addr()?
            );
            listener.accept_pairing(&identity, &clock).await?
        }
    };

    let sas = pairing.sas.to_string();
    println!();
    println!(
        "Karşı cihaz : {} ({})",
        pairing.remote_peer_id.grouped(),
        pairing.peer_ip
    );
    println!("Bu cihaz    : {}", identity.peer_id().grouped());
    println!();
    println!("    Doğrulama kodu:   {} {}", &sas[..3], &sas[3..]);
    println!();
    println!("Bu kodu karşı ekrandakiyle karşılaştırın (telefonla, yüz yüze...).");
    println!("Kodlar farklıysa araya biri girmiş olabilir: ONAYLAMAYIN.");

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let answer = prompt(&mut lines, "Kodlar aynı mı? [e/H]: ").await?;
    let mut accept = matches!(
        answer.as_deref().map(str::to_lowercase).as_deref(),
        Some("e" | "evet" | "y" | "yes")
    );

    let existing = store.contact_name_for(&pairing.remote)?;
    let mut chosen = None;
    if accept && existing.is_none() {
        let mut candidate = name;
        for _ in 0..3 {
            let n = match candidate.take() {
                Some(n) => n,
                None => match prompt(&mut lines, "Bu kişiye bir ad verin: ").await? {
                    Some(n) => n,
                    None => break,
                },
            };
            match store.check_new_name(&n) {
                Ok(()) => {
                    chosen = Some(n);
                    break;
                }
                Err(e) => println!("  {e}"),
            }
        }
        if chosen.is_none() {
            println!("Geçerli bir ad girilmedi; eşleştirme iptal ediliyor.");
            accept = false;
        }
    }

    println!("Karşı tarafın kararı bekleniyor...");
    let remote = pairing.remote.clone();
    let peer_ip = pairing.peer_ip;
    let both = pairing.exchange_decision(accept).await?;
    if !both {
        println!("✗ Eşleştirme iptal edildi (en az bir taraf onaylamadı); kişi kaydedilmedi.");
        return Ok(());
    }
    let name = match (existing, chosen) {
        (Some(n), _) => {
            println!("✓ Eşleştirildi. Bu cihaz zaten '{n}' adıyla kayıtlıydı.");
            n
        }
        (None, Some(n)) => {
            // Kodlar iki ekranda karşılaştırıldı: doğrulanmış sayılır.
            store.add_contact_with(&n, &remote, Source::Pair, true, None)?;
            println!("✓ Eşleştirildi ve '{n}' olarak kaydedildi.");
            n
        }
        (None, None) => unreachable!("onay için ad zorunlu"),
    };
    println!(
        "  Bağlanmak için: bir tarafta `hop listen`, diğerinde `hop connect {name} {peer_ip}`"
    );
    Ok(())
}

async fn listen(store: &Store, bind: SocketAddr, args: SessionArgs) -> Result<()> {
    let identity = store.load_identity()?;
    let contacts = store.load_contacts()?;
    if contacts.is_empty() {
        bail!("kişi listesi boş; önce `hop add` ile karşı tarafı ekle");
    }
    let known: Vec<PublicIdentity> = contacts.iter().map(|c| c.identity.clone()).collect();
    let hello = args.hello()?;
    let clock = MonoClock::new();
    let listener = LanListener::bind(bind)
        .await
        .with_context(|| format!("{bind} dinlenemedi"))?;
    println!(
        "Bağlantı bekleniyor: {} (PeerId {})",
        listener.local_addr()?,
        identity.peer_id().grouped()
    );
    loop {
        match listener.accept(&identity, &known, hello, &clock).await {
            Ok(c) => {
                let name = contacts
                    .iter()
                    .find(|k| k.identity == c.established.remote)
                    .map(|k| k.name.clone())
                    .unwrap_or_default();
                let mailbox = Mailbox::new(store.dir());
                return run_chat(
                    c,
                    name,
                    clock,
                    args,
                    &mailbox,
                    ChatMode::Interactive { close_on_eof: true },
                    None,
                )
                .await
                .map(|_| ());
            }
            Err(LanError::UnknownPeer(id)) => {
                tracing::warn!("tanınmayan cihaz reddedildi: {id}");
            }
            Err(e) => tracing::warn!("bağlantı başarısız: {e}"),
        }
    }
}

async fn connect(store: &Store, name: &str, host: &str, args: SessionArgs) -> Result<()> {
    let identity = store.load_identity()?;
    let contact = store
        .load_contacts()?
        .into_iter()
        .find(|c| c.name == name)
        .with_context(|| format!("'{name}' adında kişi yok (`hop contacts`)"))?;
    let addr = parse_host(host)?;
    let clock = MonoClock::new();
    println!("{name} ({addr}) ile bağlantı kuruluyor...");
    let c = lan::connect(addr, &identity, &contact.identity, args.hello()?, &clock)
        .await
        .with_context(|| format!("{addr} ile el sıkışma başarısız"))?;
    let mailbox = Mailbox::new(store.dir());
    run_chat(
        c,
        contact.name,
        clock,
        args,
        &mailbox,
        ChatMode::Interactive { close_on_eof: true },
        None,
    )
    .await
    .map(|_| ())
}

/// Oturumun nasıl yürütüleceği.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatMode {
    /// Klavyeden sohbet. `close_on_eof`: stdin kapanınca oturumu kapat (`hop online`'da
    /// stdin olmadan da çalışabilmek için `false`).
    Interactive { close_on_eof: bool },
    /// Yalnızca bekleyen mesajları teslim et; makbuzlar gelince kapat.
    Deliver,
}

pub(crate) async fn run_chat(
    c: lan::Connected,
    peer_name: String,
    clock: MonoClock,
    args: SessionArgs,
    mailbox: &Mailbox,
    mode: ChatMode,
    wan: Option<remote::Wan>,
) -> Result<()> {
    let e = c.established;
    if e.params.mode == Mode::Tcp && !e.remote_caps.tcp_direct {
        bail!("TCP modu seçildi ama karşı taraf doğrudan TCP desteklemiyor");
    }
    let transport = match e.params.mode {
        Mode::Auto => "AUTO",
        Mode::Udp => "UDP",
        Mode::Tcp => "TCP",
    };
    if let ChatMode::Interactive { .. } = mode {
        println!(
            "Bağlandı: {peer_name} ({}) · {transport} · her {} sn'de port değişir · /help",
            e.remote_peer_id.grouped(),
            e.params.interval_ms / 1000
        );
    }
    let peer_id = e.remote_peer_id.to_string();
    let mut session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        c.peer_ip,
        c.epoch_ms,
        clock.now_ms(),
    );
    // K1: sunucu üzerinden kurulan oturumda TCP yalnızca doğrudan erişilen yolda (LAN,
    // global IPv6). Genel IPv4 bir NAT'ın dış adresi olabilir; AUTO orada TCP seçerse yol
    // kurulamaz (gerçek WAN denemesinde görüldü).
    let tcp_ok =
        e.remote_caps.tcp_direct && (wan.is_none() || hop_core::probe::is_direct_path(c.peer_ip));
    session.set_tcp_allowed(tcp_ok);
    session.set_rekey_interval(args.rekey_interval.saturating_mul(1000));
    let (opts, link, sig) = match wan {
        Some(w) => (w.opts, Some(w.link), Some(w.sig)),
        None => (driver::DriverOptions::default(), None, None),
    };
    let relay = opts.relay.as_ref().map(|r| r.server);
    if let (Some(server), ChatMode::Interactive { .. }) = (relay, &mode) {
        println!(
            "  doğrudan yol bulunamadı: relay üzerinden ({server}); içerik uçtan uca şifreli, \
             relay portu da her adımda değişir"
        );
    }
    if link.is_some() {
        // Sunucu üzerinden kurulan oturum: WAN acil durumu sinyal bağından (3.8).
        session.set_signal(true);
    }
    let mut handle = driver::spawn_with(session, c.peer_ip, clock, opts);
    let wan_ctl = match (link, sig) {
        (Some(l), Some(sig)) => Some(remote::WanCtl::new(
            l,
            sig,
            handle.commands.clone(),
            relay.is_some(),
        )),
        _ => None,
    };
    chat_loop(&mut handle, &peer_name, &peer_id, mailbox, mode, wan_ctl).await
}

fn print_help() {
    println!("  Komutlar:");
    println!("    /status                 anlık adım, port, RTT, ağ durumu");
    println!("    /mode auto|udp|tcp      taşıma modunu iki tarafta değiştir");
    println!("    /set port-range MIN-MAX port aralığını iki tarafta değiştir (örn. 40000-45000)");
    println!("    /quit                   çıkış");
}

/// `/mode ...` ve `/set port-range ...` komutlarını ayrıştırır.
fn parse_config_command(cmd: &str) -> std::result::Result<ConfigChanges, String> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    match parts.as_slice() {
        ["/mode", m] => {
            let mode = match m.to_ascii_lowercase().as_str() {
                "auto" => Mode::Auto,
                "udp" => Mode::Udp,
                "tcp" => Mode::Tcp,
                _ => return Err("Kullanım: /mode auto|udp|tcp".into()),
            };
            Ok(ConfigChanges {
                mode: Some(mode),
                port_range: None,
            })
        }
        ["/set", "port-range", r] => {
            let usage = "Kullanım: /set port-range MIN-MAX (1024 ≤ MIN ≤ MAX ≤ 65535)";
            let (a, b) = r.split_once('-').ok_or(usage)?;
            let (a, b) = (
                a.parse::<u16>().map_err(|_| usage)?,
                b.parse::<u16>().map_err(|_| usage)?,
            );
            let range = PortRange::new(a, b).map_err(|e| e.to_string())?;
            Ok(ConfigChanges {
                mode: None,
                port_range: Some(range),
            })
        }
        _ => Err("Bilinmeyen komut. /help yazın.".into()),
    }
}

fn changes_text(c: &ConfigChanges) -> String {
    let mut parts = Vec::new();
    if let Some(m) = c.mode {
        parts.push(format!("mod {m:?}"));
    }
    if let Some(r) = c.port_range {
        parts.push(format!("port aralığı {}-{}", r.min(), r.max()));
    }
    parts.join(", ")
}

fn reject_text(r: RejectReason) -> &'static str {
    match r {
        RejectReason::BadStep => "etkin adım uygun değil",
        RejectReason::Unsupported => "karşı taraf bu ayarı desteklemiyor",
        RejectReason::Busy => "bekleyen başka bir değişiklik var",
        RejectReason::Timeout => "kabul zamanında gelmedi",
        RejectReason::Other(_) => "bilinmeyen sebep",
    }
}

/// Olayı önce sunucu tarafına (sinyal bağı, relay'e yükselme) gösterir.
fn wan_hook(wan: &mut Option<remote::WanCtl>, ev: Option<Event>) -> Option<Event> {
    if let (Some(w), Some(e)) = (wan.as_mut(), ev.as_ref()) {
        w.on_event(e);
    }
    ev
}

/// Teslim kipinde makbuzlar en fazla bu kadar beklenir.
const DELIVER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

async fn chat_loop(
    h: &mut SessionHandle,
    peer: &str,
    peer_id: &str,
    mailbox: &Mailbox,
    mode: ChatMode,
    mut wan: Option<remote::WanCtl>,
) -> Result<()> {
    // Oturum başında bu kişi için bekleyen (makbuzu gelmemiş) mesajları gönder.
    let pending = mailbox.undelivered(peer_id)?;
    let mut awaiting: std::collections::HashSet<MsgId> = std::collections::HashSet::new();
    for m in &pending {
        let msg = AppMsg::Text {
            id: m.id,
            sent_at_ms: m.created_ms,
            text: m.text.clone(),
        };
        h.commands.send(Command::Send(msg.encode())).await.ok();
        awaiting.insert(m.id);
    }
    mailbox.mark_sent(peer_id, &pending.iter().map(|m| m.id).collect::<Vec<_>>())?;
    if !pending.is_empty() {
        println!(
            "✓ {peer}: bekleyen {} mesaj gönderildi, makbuz bekleniyor",
            pending.len()
        );
    }
    let interactive = matches!(mode, ChatMode::Interactive { .. });
    let close_on_eof = matches!(mode, ChatMode::Interactive { close_on_eof: true });
    let deliver_deadline = tokio::time::Instant::now() + DELIVER_TIMEOUT;
    // Teslim kipinde kendi makbuzlarımız bitince karşının da kuyruğunu göndermesi için kısa
    // bir süre daha açık kalınır (karşı taraf da oturum başında kendi bekleyenlerini yollar).
    let grace = std::time::Duration::from_millis(1500);
    let mut close_at = (mode == ChatMode::Deliver && awaiting.is_empty())
        .then(|| tokio::time::Instant::now() + grace);

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdin_open = interactive;
    loop {
        tokio::select! {
            _ = async { tokio::time::sleep_until(close_at.expect("koşul")).await }, if close_at.is_some() => {
                close_at = None;
                h.commands.send(Command::Close).await.ok();
            }
            _ = tokio::time::sleep_until(deliver_deadline), if mode == ChatMode::Deliver && !awaiting.is_empty() => {
                println!("… {peer}: {} mesajın makbuzu gelmedi; sonraki bağlantıda yeniden gönderilecek", awaiting.len());
                awaiting.clear();
                h.commands.send(Command::Close).await.ok();
            }
            line = lines.next_line(), if stdin_open => match line? {
                Some(l) => {
                    let l = l.trim();
                    match l {
                        "" => {}
                        "/quit" | "/q" => { h.commands.send(Command::Close).await.ok(); }
                        "/help" => print_help(),
                        cmd if cmd.starts_with('/') && cmd != "/status" => {
                            match parse_config_command(cmd) {
                                Ok(changes) => {
                                    let (tx, rx) = oneshot::channel();
                                    h.commands.send(Command::ProposeConfig(changes, tx)).await.ok();
                                    match rx.await {
                                        Ok(Ok((_, step))) => println!("  → öneri gönderildi; karşı taraf kabul ederse adım {step}'te geçerli olacak"),
                                        Ok(Err(e)) => println!("  ✗ öneri yapılamadı: {e}"),
                                        Err(_) => {}
                                    }
                                }
                                Err(msg) => println!("  {msg}"),
                            }
                        }
                        "/status" => {
                            let (tx, rx) = oneshot::channel();
                            h.commands.send(Command::Status(tx)).await.ok();
                            if let Ok(s) = rx.await {
                                println!(
                                    "  adım {} · {:?} · yerel port {} · karşı {} · RTT {} · son paket {} ms önce{}",
                                    s.step,
                                    s.transport,
                                    s.local_port.map_or("—".into(), |p| p.to_string()),
                                    s.peer_addr,
                                    s.srtt_ms.map_or("—".into(), |r| format!("{r} ms")),
                                    s.last_recv_ago_ms,
                                    if s.unacked { " · onay bekleyen var" } else { "" },
                                );
                                if let Some(off) = s.clock_offset_ms {
                                    println!(
                                        "  saat: karşıyla fark {off:+} ms{}",
                                        if s.clock_reference {
                                            " · (saat referansı bu taraf)".to_string()
                                        } else {
                                            format!(" · bu oturumda {:+} ms düzeltildi", s.clock_adjusted_ms)
                                        }
                                    );
                                }
                                println!("  anahtar yenileme: {} kez", s.key_epoch);
                                if s.emergency_level > 0 {
                                    println!("  ⚠ bu adımda acil yol kullanılıyor (seviye {})", s.emergency_level);
                                }
                                println!(
                                    "  ağ durumu: {}",
                                    match s.net_state {
                                        hop_core::auto::NetState::Stable => "stabil",
                                        hop_core::auto::NetState::Congested => "tıkanık (UDP ağırlıklı)",
                                    }
                                );
                                if let Some(p) = s.peer_stats {
                                    println!(
                                        "  karşı tarafın ölçümü (adım {}): RTT {} · kayıp ‰{} · {} parça",
                                        p.step,
                                        if p.rtt_ms == hop_core::control::RTT_UNKNOWN { "—".into() } else { format!("{} ms", p.rtt_ms) },
                                        p.loss_permille,
                                        p.samples,
                                    );
                                }
                            }
                        }
                        text => {
                            // Makbuz gelene kadar giden kutusunda ✓ olarak kalır.
                            let id = mailbox.record_sent(peer_id, text)?;
                            let msg = AppMsg::Text { id, sent_at_ms: now_ms(), text: text.to_string() };
                            h.commands.send(Command::Send(msg.encode())).await.ok();
                        }
                    }
                }
                None => {
                    stdin_open = false;
                    if close_on_eof {
                        h.commands.send(Command::Close).await.ok();
                    }
                }
            },
            ev = h.events.recv() => match wan_hook(&mut wan, ev) {
                Some(Event::Message(m)) => match AppMsg::decode(&m) {
                    Ok(AppMsg::Text { id, sent_at_ms, text }) => {
                        let new = mailbox.receive(peer_id, &id, sent_at_ms, &text)?;
                        h.commands.send(Command::Send(AppMsg::Receipt { id }.encode())).await.ok();
                        if let Some(t) = close_at.as_mut() {
                            *t = tokio::time::Instant::now() + grace;
                        }
                        if new {
                            let age_s = now_ms().saturating_sub(sent_at_ms) / 1000;
                            if age_s >= 60 {
                                println!("[{peer}] {text}  ({} önce yazıldı)", ago(age_s));
                            } else {
                                println!("[{peer}] {text}");
                            }
                        }
                    }
                    Ok(AppMsg::Receipt { id }) => {
                        let item = mailbox.mark_delivered(peer_id, &id)?;
                        if awaiting.remove(&id) {
                            if let Some(item) = item {
                                println!("✓✓ {peer} aldı: {}", snippet(&item.text));
                            }
                            if mode == ChatMode::Deliver && awaiting.is_empty() {
                                close_at = Some(tokio::time::Instant::now() + grace);
                            }
                        }
                    }
                    Ok(AppMsg::Legacy(t)) => println!("[{peer}] {t}"),
                    Err(e) => tracing::warn!("{peer}: çözülemeyen uygulama mesajı ({e})"),
                },
                Some(Event::StepStarted { step, transport, local_port, peer_port }) => tracing::info!(
                    "↻ adım {step} · {transport:?} · yerel port {} · karşı port {peer_port}",
                    local_port.map_or("—".into(), |p| p.to_string())
                ),
                Some(Event::PeerSilent(true)) => tracing::warn!("{peer} bir süredir sessiz..."),
                Some(Event::Emergency { step, level, initiated_by_us }) => tracing::warn!(
                    "⚠ acil durum: adım {step} · seviye {level} · {}",
                    match (level >= hop_core::session::WAN_RELAY_LEVEL, initiated_by_us) {
                        (true, _) => "relay'e geçildi",
                        (false, true) => "sessizlik algılandı, acil porta geçildi",
                        (false, false) => "karşı taraf acil porta geçti, uyuldu",
                    }
                ),
                Some(Event::PeerSilent(false)) => tracing::info!("{peer} tekrar ulaşılabilir"),
                Some(Event::Rekeyed { step, epoch }) => tracing::info!(
                    "🔑 oturum anahtarları yenilendi (adım {step}'ten itibaren, #{epoch})"
                ),
                Some(Event::LocalCandidates { step, candidates }) => {
                    tracing::debug!("adım {step} yerel adayları: {candidates:?}");
                }
                Some(Event::Signal(_) | Event::NeedRelay | Event::RelayFailed) => {}
                Some(Event::Config(ev)) => match ev {
                    ConfigEvent::Accepted { effective_step, .. } => println!("  ✓ {peer} öneriyi kabul etti; adım {effective_step}'te geçerli"),
                    ConfigEvent::Rejected { reason, .. } => println!("  ✗ öneri uygulanmadı: {}", reject_text(reason)),
                    ConfigEvent::PeerProposed { effective_step, changes, .. } => println!("  ⚙ {peer} ayar değişikliği önerdi ve kabul edildi: {} (adım {effective_step}'ten itibaren)", changes_text(&changes)),
                    ConfigEvent::Applied { step, changes, .. } => tracing::info!("⚙ yeni ayarlar yürürlükte (adım {step}): {}", changes_text(&changes)),
                },
                Some(Event::Closed(reason)) => {
                    let why = match reason {
                        CloseReason::Local => "oturum kapatıldı",
                        CloseReason::Remote => "karşı taraf oturumu kapattı",
                        CloseReason::IdleTimeout => "karşı taraftan uzun süre haber alınamadı",
                        CloseReason::BindFailed => "port açılamadı",
                        CloseReason::ProtocolError => "karşı taraf protokol hatası yaptı",
                        CloseReason::Expired => "oturum süresi doldu",
                    };
                    if interactive {
                        println!("Bağlantı bitti: {why}");
                    }
                    return Ok(());
                }
                None => return Ok(()),
            },
            _ = tokio::signal::ctrl_c() => {
                h.commands.send(Command::Close).await.ok();
            }
        }
    }
}

fn ago(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} dk", s / 60),
        s if s < 86_400 => format!("{} sa", s / 3600),
        s => format!("{} gün", s / 86_400),
    }
}

fn snippet(t: &str) -> String {
    let mut s: String = t.chars().take(40).collect();
    if t.chars().count() > 40 {
        s.push('…');
    }
    s
}

fn print_outbox(store: &Store) -> Result<()> {
    let mailbox = Mailbox::new(store.dir());
    let contacts = store.load_contacts()?;
    let mut any = false;
    for peer in mailbox.outbox_peers()? {
        let items = mailbox.outbox(&peer)?;
        if items.is_empty() {
            continue;
        }
        any = true;
        let name = contacts
            .iter()
            .find(|c| c.peer_id().to_string() == peer)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| peer.clone());
        println!("→ {name}");
        let now = now_ms();
        for i in items {
            println!(
                "  {:<3} {}  ({} önce)",
                i.status.mark(),
                snippet(&i.text),
                ago(now.saturating_sub(i.created_ms) / 1000)
            );
        }
    }
    if !any {
        println!("Giden kutusu boş.");
    } else {
        println!();
        println!("⏳ kuyrukta · ✓ gönderildi, makbuz bekleniyor · ✓✓ karşıya ulaştı");
    }
    Ok(())
}

fn print_inbox(store: &Store, only: Option<&str>) -> Result<()> {
    let mailbox = Mailbox::new(store.dir());
    let contacts = store.load_contacts()?;
    let only_peer = match only {
        Some(n) => Some(
            store
                .contact(n)?
                .with_context(|| format!("'{n}' adında kişi yok"))?
                .peer_id()
                .to_string(),
        ),
        None => None,
    };
    let mut any = false;
    for peer in mailbox.inbox_peers()? {
        if only_peer.as_ref().is_some_and(|p| p != &peer) {
            continue;
        }
        let name = contacts
            .iter()
            .find(|c| c.peer_id().to_string() == peer)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| peer.clone());
        let now = now_ms();
        for i in mailbox.inbox(&peer)? {
            any = true;
            println!(
                "[{name}] {}  ({} önce)",
                i.text,
                ago(now.saturating_sub(i.sent_ms) / 1000)
            );
        }
    }
    if !any {
        println!("Gelen mesaj yok.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_commands() {
        let m = parse_config_command("/mode TCP").unwrap();
        assert_eq!(m.mode, Some(Mode::Tcp));
        assert_eq!(m.port_range, None);
        let r = parse_config_command("/set port-range 40000-45000").unwrap();
        assert_eq!(r.port_range, Some(PortRange::new(40000, 45000).unwrap()));
        for bad in [
            "/mode quic",
            "/set port-range 500-600",
            "/set port-range 5000",
            "/set port-range 9000-8000",
            "/foo",
        ] {
            assert!(parse_config_command(bad).is_err(), "{bad}");
        }
    }
}
