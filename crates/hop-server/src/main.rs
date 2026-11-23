//! `hop-server` — rendezvous / sinyal sunucusu.
//!
//! ```text
//! hop-server init   --dir /var/lib/hop      # sertifika + veritabanı, parmak izini yazdırır
//! hop-server run    --dir /var/lib/hop --listen 0.0.0.0:443
//! hop-server invite create --dir /var/lib/hop [--ttl-hours 72]
//! hop-server invite list   --dir /var/lib/hop
//! hop-server fingerprint   --dir /var/lib/hop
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
        } => {
            let d = ServerDir::new(dir);
            let (cert, key) = d.load_cert()?;
            let fingerprint = tls::fingerprint_pem(&cert)?;
            let server = Arc::new(Server {
                db: Db::open(&d.db_path())?,
                fingerprint,
                tls: TlsAcceptor::from(tls::server_config(&cert, &key)?),
                opts: Options {
                    open_registration,
                    ..Options::default()
                },
            });
            let listener = TcpListener::bind(listen)
                .await
                .with_context(|| format!("{listen} dinlenemedi"))?;
            tracing::info!(
                %listen,
                pin = %tls::format_pin(&fingerprint),
                open_registration,
                "hop-server çalışıyor"
            );
            tokio::select! {
                _ = serve(listener, server) => {}
                _ = tokio::signal::ctrl_c() => tracing::info!("kapatılıyor"),
            }
        }
    }
    Ok(())
}
