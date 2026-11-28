//! `hop-server` — rendezvous / sinyal sunucusu.
//!
//! ```text
//! hop-server init   --dir /var/lib/hop      # sertifika + veritabanı, parmak izini yazdırır
//! hop-server run    --dir /var/lib/hop --listen 0.0.0.0:443 \
//!     [--turn-url turn:IP:3478?transport=udp] [--stun-listen 0.0.0.0:3480 --stun-addr IP:3478,IP:3480]
//! hop-server invite create --dir /var/lib/hop [--ttl-hours 72]
//! hop-server invite list   --dir /var/lib/hop
//! hop-server account list  --dir /var/lib/hop [--prefix t_]
//! hop-server account delete --dir /var/lib/hop <nickname|peer_id>... [--yes]
//! hop-server fingerprint   --dir /var/lib/hop
//! hop-server turn-secret   --dir /var/lib/hop      # coturn static-auth-secret
//! hop-server backup --dir /var/lib/hop --to /var/backups/hop [--keep 7]
//! ```

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use hop_proto::tls;
use hop_server::certs::ServerDir;
use hop_server::db::{format_invite, Db};
use hop_server::server::{serve, Options, Server};
use hop_server::turn::TurnConfig;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

#[derive(Parser)]
#[command(
    name = "hop-server",
    version,
    about = "hop rendezvous / sinyal sunucusu"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sertifika, anahtar ve veritabanını oluşturur
    Init {
        #[arg(long)]
        dir: PathBuf,
    },
    /// Sunucuyu çalıştırır
    Run {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value = "0.0.0.0:443")]
        listen: SocketAddr,
        /// Davet kodu olmadan kayda izin ver (açık sunucu)
        #[arg(long)]
        open_registration: bool,
        /// İstemcilere verilecek TURN adresi (tekrarlanabilir), ör.
        /// `turn:188.132.198.43:3478?transport=udp`. Verilmezse TURN kapalı.
        #[arg(long = "turn-url")]
        turn_urls: Vec<String>,
        /// TURN kimlik bilgisinin geçerlilik süresi (dakika)
        #[arg(long, default_value_t = 10)]
        turn_ttl_min: u64,
        /// İkinci portta STUN Binding cevaplayıcı (NAT tespiti), ör. `0.0.0.0:3480`
        #[arg(long)]
        stun_listen: Option<SocketAddr>,
        /// İstemcilere bildirilecek STUN adresleri (virgülle), ör.
        /// `188.132.198.43:3478,188.132.198.43:3480`
        #[arg(long = "stun-addr", value_delimiter = ',')]
        stun_addrs: Vec<SocketAddr>,
        /// Firebase hizmet hesabı anahtarı (JSON): verilirse çevrimdışı telefonlar FCM ile
        /// uyandırılır (Faz 6.6). Dosya yalnızca sunucu kullanıcısına okunur olmalı (600).
        #[arg(long)]
        fcm_credentials: Option<PathBuf>,
    },
    /// coturn `static-auth-secret` değerini yazdırır (yoksa üretir)
    TurnSecret {
        #[arg(long)]
        dir: PathBuf,
    },
    /// Davet kodları
    Invite {
        #[command(subcommand)]
        cmd: InviteCmd,
    },
    /// Hesaplar (ör. test hesaplarını temizlemek için)
    Account {
        #[command(subcommand)]
        cmd: AccountCmd,
    },
    /// İstemcilerin sabitleyeceği sertifika parmak izini yazdırır
    Fingerprint {
        #[arg(long)]
        dir: PathBuf,
    },
    /// Veritabanının tutarlı bir kopyasını alır (çalışırken güvenli); eskileri temizler
    Backup {
        #[arg(long)]
        dir: PathBuf,
        /// Yedeklerin yazılacağı klasör
        #[arg(long)]
        to: PathBuf,
        /// Saklanacak en yeni yedek sayısı
        #[arg(long, default_value_t = 7)]
        keep: usize,
    },
}

#[derive(Subcommand)]
enum InviteCmd {
    /// Tek kullanımlık davet kodu üretir
    Create {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value_t = 72)]
        ttl_hours: i64,
    },
    /// Davet kodlarını listeler
    List {
        #[arg(long)]
        dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Hesapları listeler: nickname, peer_id, açılış ve son görülme (UTC)
    List {
        #[arg(long)]
        dir: PathBuf,
        /// Yalnızca nickname'i bununla başlayanlar (ör. `t_`, `e2e_`; `_` joker değildir)
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Hesabı ve ona bağlı her şeyi siler (arkadaşlıklar, bekleyen istekler); nickname 30
    /// gün başkasına verilmez. `--yes` verilmezse yalnızca ne silineceğini gösterir.
    ///
    /// Sunucu çalışırken de güvenlidir, ama o an bağlı olan hesabın bağlantısı düşmez ve
    /// arkadaşlarına canlı bildirim gitmez (listelerini yenileyince görmezler).
    Delete {
        #[arg(long)]
        dir: PathBuf,
        /// Silinecek hesaplar: nickname (`@` olabilir) ya da peer_id
        #[arg(required = true)]
        targets: Vec<String>,
        /// Gerçekten sil
        #[arg(long)]
        yes: bool,
    },
}

/// Unix saniyesini `YYYY-MM-DD HH:MM` (UTC) olarak yazar.
fn fmt_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant, "civil_from_days".
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / 3_600,
        rem % 3_600 / 60
    )
}

/// Hedefi hesaba çevirir: önce peer_id, sonra nickname (`@` atılır, küçük harfe çevrilir).
fn resolve(db: &Db, target: &str) -> Result<Option<hop_server::db::Account>> {
    if let Some(a) = db.account(target)? {
        return Ok(Some(a));
    }
    let nick = target.trim().trim_start_matches('@').to_ascii_lowercase();
    Ok(db.find_by_nickname(&nick)?)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                // rustls'in "Illegal SNI" uyarıları (IP ile bağlanan tarayıcılar) gürültü.
                .unwrap_or_else(|_| "info,rustls=error".into()),
        )
        .with_target(false)
        .init();

    match Cli::parse().cmd {
        Cmd::Init { dir } => {
            let d = ServerDir::new(dir);
            let fp = d.init()?;
            Db::open(&d.db_path())?;
            println!("Sunucu klasörü hazır: {}", d.dir.display());
            println!("İstemcilerin sabitleyeceği parmak izi:");
            println!("{}", tls::format_pin(&fp));
        }
        Cmd::TurnSecret { dir } => {
            println!("{}", ServerDir::new(dir).turn_secret()?);
        }
        Cmd::Backup { dir, to, keep } => {
            let db = Db::open(&ServerDir::new(dir).db_path())?;
            std::fs::create_dir_all(&to)?;
            let name = format!("hop-{}.db", now());
            let path = to.join(&name);
            db.backup_to(&path)
                .with_context(|| format!("{} yazılamadı", path.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            // Eski yedekler: yalnızca bizim adlandırdıklarımız, en yeni `keep` tanesi kalır.
            let mut old: Vec<_> = std::fs::read_dir(&to)?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("hop-") && n.ends_with(".db"))
                .collect();
            old.sort();
            let removed = old.len().saturating_sub(keep.max(1));
            for n in &old[..removed] {
                std::fs::remove_file(to.join(n))?;
            }
            println!("yedek: {} ({removed} eski yedek silindi)", path.display());
        }
        Cmd::Fingerprint { dir } => {
            println!("{}", tls::format_pin(&ServerDir::new(dir).fingerprint()?));
        }
        Cmd::Invite { cmd } => match cmd {
            InviteCmd::Create { dir, ttl_hours } => {
                let db = Db::open(&ServerDir::new(dir).db_path())?;
                let code = db.create_invite(now(), ttl_hours.max(1) * 3600)?;
                println!("{}", format_invite(&code));
                eprintln!("(tek kullanımlık, {ttl_hours} saat geçerli)");
            }
            InviteCmd::List { dir } => {
                let db = Db::open(&ServerDir::new(dir).db_path())?;
                let t = now();
                for i in db.list_invites()? {
                    let state = match (&i.used_by, i.expires_at > t) {
                        (Some(p), _) => format!("kullanıldı: {p}"),
                        (None, true) => "geçerli".into(),
                        (None, false) => "süresi doldu".into(),
                    };
                    println!("{}  {state}", format_invite(&i.code));
                }
            }
        },
        Cmd::Account { cmd } => match cmd {
            AccountCmd::List { dir, prefix } => {
                let db = Db::open(&ServerDir::new(dir).db_path())?;
                let list = db.list_accounts(prefix.as_deref())?;
                for a in &list {
                    println!(
                        "{:<22} {}  açılış {}  son {}",
                        a.nickname
                            .as_deref()
                            .map(|n| format!("@{n}"))
                            .unwrap_or_else(|| "(nickname yok)".into()),
                        a.peer_id,
                        fmt_utc(a.created_at),
                        a.last_seen.map(fmt_utc).unwrap_or_else(|| "—".into()),
                    );
                }
                eprintln!("({} hesap)", list.len());
            }
            AccountCmd::Delete { dir, targets, yes } => {
                let db = Db::open(&ServerDir::new(dir).db_path())?;
                // Önce hepsi çözülür: biri bulunamazsa hiçbiri silinmez.
                let mut found = Vec::new();
                for t in &targets {
                    let a = resolve(&db, t)?
                        .with_context(|| format!("'{t}' adında ya da peer_id'li hesap yok"))?;
                    if !found
                        .iter()
                        .any(|x: &hop_server::db::Account| x.peer_id == a.peer_id)
                    {
                        found.push(a);
                    }
                }
                for a in &found {
                    let nick = a
                        .nickname
                        .as_deref()
                        .map(|n| format!("@{n}"))
                        .unwrap_or_else(|| "(nickname yok)".into());
                    if !yes {
                        let friends = db.friends(&a.peer_id)?.len();
                        let (inc, out) = db.pending_requests(&a.peer_id)?;
                        println!(
                            "silinecek: {nick} {}  ({friends} arkadaşlık, {} bekleyen istek)",
                            a.peer_id,
                            inc.len() + out.len()
                        );
                        continue;
                    }
                    match db.delete_account(&a.peer_id, now())? {
                        Some(d) => println!(
                            "silindi: {nick} {}  ({} arkadaşlık, {} bekleyen istek)",
                            d.peer_id,
                            d.friends.len(),
                            d.requests
                        ),
                        None => println!("zaten yok: {nick} {}", a.peer_id),
                    }
                }
                if yes {
                    eprintln!("(nickname'ler 30 gün başkasına verilmez)");
                } else {
                    eprintln!("Hiçbir şey silinmedi. Silmek için aynı komutu --yes ile çalıştır.");
                }
            }
        },
        Cmd::Run {
            dir,
            listen,
            open_registration,
            turn_urls,
            turn_ttl_min,
            stun_listen,
            stun_addrs,
            fcm_credentials,
        } => {
            let d = ServerDir::new(dir);
            let push = match &fcm_credentials {
                Some(p) => {
                    let json =
                        std::fs::read(p).with_context(|| format!("{} okunamadı", p.display()))?;
                    let fcm = hop_server::push::Fcm::from_service_account(&json)?;
                    tracing::info!(project = fcm.project_id(), "FCM ile uyandırma açık");
                    Some(Arc::new(fcm))
                }
                None => None,
            };
            let turn = if turn_urls.is_empty() {
                None
            } else {
                Some(TurnConfig {
                    secret: d.turn_secret()?,
                    urls: turn_urls,
                    ttl: std::time::Duration::from_secs(turn_ttl_min.max(1) * 60),
                })
            };
            let turn_enabled = turn.is_some();
            let (cert, key) = d.load_cert()?;
            let fingerprint = tls::fingerprint_pem(&cert)?;
            let server = Arc::new(Server::new(
                Db::open(&d.db_path())?,
                fingerprint,
                TlsAcceptor::from(tls::server_config(&cert, &key)?),
                Options {
                    open_registration,
                    turn,
                    stun_addrs,
                    push,
                    ..Options::default()
                },
            ));
            let listener = TcpListener::bind(listen)
                .await
                .with_context(|| format!("{listen} dinlenemedi"))?;
            tracing::info!(
                %listen,
                pin = %tls::format_pin(&fingerprint),
                open_registration,
                turn = turn_enabled,
                "hop-server çalışıyor"
            );
            if let Some(addr) = stun_listen {
                let sock = tokio::net::UdpSocket::bind(addr)
                    .await
                    .with_context(|| format!("STUN {addr} dinlenemedi"))?;
                tracing::info!(%addr, "STUN cevaplayıcı çalışıyor");
                tokio::spawn(hop_server::stun::serve(sock));
            }
            tokio::select! {
                _ = serve(listener, server) => {}
                _ = shutdown_signal() => tracing::info!("kapatılıyor"),
            }
        }
    }
    Ok(())
}

/// Ctrl+C ya da (Unix'te) systemd'nin gönderdiği SIGTERM.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
