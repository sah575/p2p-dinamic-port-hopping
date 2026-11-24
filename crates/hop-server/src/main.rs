//! `hop-server` — rendezvous / sinyal sunucusu.
//!
//! ```text
//! hop-server init   --dir /var/lib/hop      # sertifika + veritabanı, parmak izini yazdırır
//! hop-server run    --dir /var/lib/hop --listen 0.0.0.0:443 \
//!     [--turn-url turn:IP:3478?transport=udp] [--stun-listen 0.0.0.0:3480 --stun-addr IP:3478,IP:3480]
//! hop-server invite create --dir /var/lib/hop [--ttl-hours 72]
//! hop-server invite list   --dir /var/lib/hop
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
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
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
        Cmd::Run {
            dir,
            listen,
            open_registration,
            turn_urls,
            turn_ttl_min,
            stun_listen,
            stun_addrs,
        } => {
            let d = ServerDir::new(dir);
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
