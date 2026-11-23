//! Oturum sürücüsü: `hop_core::session::Session`'ı tokio üzerinde çalıştırır.
//!
//! Her adımın kendi UDP soketi ve o soketi dinleyen küçük bir görevi vardır. Ana döngü
//! gelen paketleri, uygulama komutlarını ve zamanlayıcıyı bekler; oturumun ürettiği
//! çıktıları (soket aç/kapat, gönder, teslim et) uygular.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use hop_core::session::{CloseReason, Output, Session, Status, CHANNEL_CHAT};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::MonoClock;

/// Uygulamadan sürücüye.
#[derive(Debug)]
pub enum Command {
    Send(Vec<u8>),
    Status(oneshot::Sender<Status>),
    Close,
}

/// Sürücüden uygulamaya.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Message(Vec<u8>),
    StepStarted {
        step: u64,
        local_port: Option<u16>,
        peer_port: u16,
    },
    PeerSilent(bool),
    Closed(CloseReason),
}

/// Çalışan bir oturumun tutamağı.
pub struct SessionHandle {
    pub commands: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
    pub task: JoinHandle<()>,
}

/// Oturumu arka planda çalıştırır.
pub fn spawn(session: Session, peer_ip: IpAddr, clock: MonoClock) -> SessionHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (ev_tx, ev_rx) = mpsc::channel(256);
    let task = tokio::spawn(run(session, peer_ip, clock, cmd_rx, ev_tx));
    SessionHandle {
        commands: cmd_tx,
        events: ev_rx,
        task,
    }
}

struct Socket {
    sock: Arc<UdpSocket>,
    reader: JoinHandle<()>,
}

type Incoming = (u64, SocketAddr, Vec<u8>);

async fn run(
    mut session: Session,
    peer_ip: IpAddr,
    clock: MonoClock,
    mut commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
) {
    let unspecified = match peer_ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let (pkt_tx, mut pkt_rx) = mpsc::channel::<Incoming>(1024);
    let mut sockets: HashMap<u64, Socket> = HashMap::new();
    let mut commands_open = true;

    loop {
        // Oturumun ürettiği işleri uygula.
        let mut closed = false;
        while let Some(out) = session.poll_output() {
            match out {
                Output::Bind { step, candidates } => {
                    match bind_first(unspecified, &candidates).await {
                        Some(sock) => {
                            let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                            let sock = Arc::new(sock);
                            let reader =
                                tokio::spawn(read_loop(step, sock.clone(), pkt_tx.clone()));
                            sockets.insert(step, Socket { sock, reader });
                            session.on_bound(step, port);
                            tracing::debug!(step, port, "soket açıldı");
                        }
                        None => {
                            tracing::warn!(step, ?candidates, "hiçbir aday porta bağlanılamadı");
                            session.on_bind_failed(step);
                        }
                    }
                }
                Output::CloseSocket { step } => {
                    if let Some(s) = sockets.remove(&step) {
                        s.reader.abort();
                        tracing::debug!(step, "soket kapatıldı");
                    }
                }
                Output::Transmit { step, to, packet } => {
                    if let Some(s) = sockets.get(&step) {
                        if let Err(e) = s.sock.send_to(&packet, to).await {
                            tracing::debug!(step, %to, "gönderim hatası: {e}");
                        }
                    }
                }
                Output::Message { channel, data } => {
                    if channel == CHANNEL_CHAT {
                        let _ = events.send(Event::Message(data)).await;
                    }
                }
                Output::StepStarted {
                    step,
                    local_port,
                    peer_port,
                } => {
                    let _ = events
                        .send(Event::StepStarted {
                            step,
                            local_port,
                            peer_port,
                        })
                        .await;
                }
                Output::PeerSilent(s) => {
                    let _ = events.send(Event::PeerSilent(s)).await;
                }
                Output::Control(msg) => {
                    tracing::debug!(?msg, "kontrol mesajı (henüz işlenmiyor)");
                }
                Output::Closed(reason) => {
                    let _ = events.send(Event::Closed(reason)).await;
                    closed = true;
                }
            }
        }
        if closed {
            break;
        }

        let deadline = session
            .poll_timeout()
            .map(|t| clock.instant_at(t))
            .unwrap_or_else(|| tokio::time::Instant::now() + std::time::Duration::from_secs(3600));

        tokio::select! {
            Some((step, from, packet)) = pkt_rx.recv() => {
                session.handle_packet(step, from, &packet, clock.now_ms());
            }
            cmd = commands.recv(), if commands_open => match cmd {
                Some(Command::Send(data)) => {
                    if let Err(e) = session.send_message(CHANNEL_CHAT, &data, clock.now_ms()) {
                        tracing::warn!("mesaj gönderilemedi: {e}");
                    }
                }
                Some(Command::Status(reply)) => {
                    let _ = reply.send(session.status(clock.now_ms()));
                }
                Some(Command::Close) => session.close(clock.now_ms()),
                None => {
                    commands_open = false;
                    session.close(clock.now_ms());
                }
            },
            _ = tokio::time::sleep_until(deadline) => {
                session.handle_timeout(clock.now_ms());
            }
        }
    }

    for (_, s) in sockets.drain() {
        s.reader.abort();
    }
}

async fn bind_first(ip: IpAddr, candidates: &[u16]) -> Option<UdpSocket> {
    for &port in candidates {
        match UdpSocket::bind(SocketAddr::new(ip, port)).await {
            Ok(s) => return Some(s),
            Err(e) => tracing::debug!(port, "bind başarısız: {e}"),
        }
    }
    None
}

async fn read_loop(step: u64, sock: Arc<UdpSocket>, tx: mpsc::Sender<Incoming>) {
    let mut buf = vec![0u8; 2048];
    loop {
        match sock.recv_from(&mut buf).await {
            Ok((n, from)) => {
                if tx.send((step, from, buf[..n].to_vec())).await.is_err() {
                    return;
                }
            }
            Err(e) => {
                // Örn. ICMP port unreachable (karşı soket henüz açılmadı); devam et.
                tracing::trace!(step, "alma hatası: {e}");
            }
        }
    }
}
