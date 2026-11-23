//! Oturum sürücüsü: `hop_core::session::Session`'ı tokio üzerinde çalıştırır.
//!
//! Her adımın kendi yolu vardır:
//! - **UDP:** bir UDP soketi + onu dinleyen okuma görevi.
//! - **TCP:** dinleyen ya da bağlanan bir görev; bağlantı kurulunca aynı görev akıştan
//!   paketleri ayıklar (`u16 uzunluk ‖ paket`, §8.1) ve gönderilecekleri yazar.
//!
//! Ana döngü gelen paketleri, yol olaylarını, uygulama komutlarını ve zamanlayıcıyı
//! bekler; oturumun ürettiği çıktıları (yol aç/kapat, gönder, teslim et) uygular.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use hop_core::control::Transport;
use hop_core::packet::{tcp_frame, TcpDeframer};
use hop_core::session::{CloseReason, Output, PathKind, Session, Status, CHANNEL_CHAT};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::MonoClock;

/// TCP bağlanma denemeleri arasındaki bekleme.
const TCP_RETRY: Duration = Duration::from_millis(200);
/// Tek bir TCP bağlanma denemesinin süresi.
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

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
        transport: Transport,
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

enum Path {
    Udp {
        sock: Arc<UdpSocket>,
        task: JoinHandle<()>,
    },
    Tcp {
        out: mpsc::Sender<Vec<u8>>,
        task: JoinHandle<()>,
    },
}

/// Kapatılan bir TCP yolunun kuyruğundakileri yazması için tanınan süre.
const TCP_DRAIN: Duration = Duration::from_secs(1);

impl Path {
    /// Yolu kapatır. TCP'de yazma kanalı kapatılır; görev kuyruktaki paketleri (ör. CLOSE)
    /// yazıp kendiliğinden biter, bitmezse `TCP_DRAIN` sonra sonlandırılır.
    fn close(self) {
        match self {
            Path::Udp { task, .. } => task.abort(),
            Path::Tcp { out, task } => {
                drop(out);
                tokio::spawn(async move {
                    tokio::time::sleep(TCP_DRAIN).await;
                    task.abort();
                });
            }
        }
    }
}

/// Yol görevlerinden ana döngüye.
enum PathEvent {
    /// Yol gönderime hazır (yerel port).
    Ready(u16),
    /// Hiçbir yerel adaya bağlanılamadı.
    BindFailed,
    /// Kurulmuş yol koptu (TCP bağlantısı kapandı).
    Lost,
}

type Incoming = (u64, SocketAddr, Vec<u8>);

#[derive(Clone)]
struct Channels {
    packets: mpsc::Sender<Incoming>,
    path_events: mpsc::Sender<(u64, PathEvent)>,
}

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
    let (pev_tx, mut pev_rx) = mpsc::channel::<(u64, PathEvent)>(64);
    let chans = Channels {
        packets: pkt_tx,
        path_events: pev_tx,
    };
    let mut paths: HashMap<u64, Path> = HashMap::new();
    let mut commands_open = true;

    loop {
        // Oturumun ürettiği işleri uygula.
        let mut closed = false;
        while let Some(out) = session.poll_output() {
            match out {
                Output::Bind {
                    step,
                    candidates,
                    path,
                } => match path {
                    PathKind::Udp => match bind_udp(unspecified, &candidates).await {
                        Some(sock) => {
                            let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                            let sock = Arc::new(sock);
                            let task =
                                tokio::spawn(udp_read_loop(step, sock.clone(), chans.clone()));
                            paths.insert(step, Path::Udp { sock, task });
                            session.on_bound(step, port);
                            tracing::debug!(step, port, "UDP soketi açıldı");
                        }
                        None => {
                            tracing::warn!(step, ?candidates, "hiçbir aday porta bağlanılamadı");
                            session.on_bind_failed(step);
                        }
                    },
                    PathKind::TcpListen | PathKind::TcpConnect { .. } => {
                        let (out_tx, out_rx) = mpsc::channel(256);
                        let task = tokio::spawn(tcp_path(
                            step,
                            unspecified,
                            candidates,
                            path,
                            peer_ip,
                            chans.clone(),
                            out_rx,
                        ));
                        paths.insert(step, Path::Tcp { out: out_tx, task });
                    }
                },
                Output::CloseSocket { step } => {
                    if let Some(p) = paths.remove(&step) {
                        p.close();
                        tracing::debug!(step, "yol kapatıldı");
                    }
                }
                Output::Transmit { step, to, packet } => match paths.get(&step) {
                    Some(Path::Udp { sock, .. }) => {
                        if let Err(e) = sock.send_to(&packet, to).await {
                            tracing::debug!(step, %to, "gönderim hatası: {e}");
                        }
                    }
                    Some(Path::Tcp { out, .. }) => {
                        // Kuyruk doluysa paket düşer; ARQ yeniden gönderir.
                        let r = out.try_send(packet);
                        tracing::trace!(step, ok = r.is_ok(), "TCP gönder");
                    }
                    None => tracing::trace!(step, "gönderim: yol yok"),
                },
                Output::Message { channel, data } => {
                    if channel == CHANNEL_CHAT {
                        let _ = events.send(Event::Message(data)).await;
                    }
                }
                Output::StepStarted {
                    step,
                    transport,
                    local_port,
                    peer_port,
                } => {
                    let _ = events
                        .send(Event::StepStarted {
                            step,
                            transport,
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
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(3600));

        tokio::select! {
            Some((step, from, packet)) = pkt_rx.recv() => {
                session.handle_packet(step, from, &packet, clock.now_ms());
            }
            Some((step, ev)) = pev_rx.recv() => match ev {
                PathEvent::Ready(port) => {
                    tracing::debug!(step, port, "TCP yolu hazır");
                    session.on_bound(step, port);
                    // Bekleyen veriyi hemen gönder.
                    session.handle_timeout(clock.now_ms());
                }
                PathEvent::BindFailed => {
                    tracing::warn!(step, "TCP için hiçbir aday porta bağlanılamadı");
                    session.on_bind_failed(step);
                }
                PathEvent::Lost => {
                    tracing::debug!(step, "TCP yolu koptu");
                    session.on_path_lost(step);
                    session.handle_timeout(clock.now_ms());
                }
            },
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

    for (_, p) in paths.drain() {
        p.close();
    }
}

// ---------------------------------------------------------------- UDP

async fn bind_udp(ip: IpAddr, candidates: &[u16]) -> Option<UdpSocket> {
    for &port in candidates {
        match UdpSocket::bind(SocketAddr::new(ip, port)).await {
            Ok(s) => return Some(s),
            Err(e) => tracing::debug!(port, "UDP bind başarısız: {e}"),
        }
    }
    None
}

async fn udp_read_loop(step: u64, sock: Arc<UdpSocket>, chans: Channels) {
    let mut buf = vec![0u8; 2048];
    loop {
        match sock.recv_from(&mut buf).await {
            Ok((n, from)) => {
                if chans
                    .packets
                    .send((step, from, buf[..n].to_vec()))
                    .await
                    .is_err()
                {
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

// ---------------------------------------------------------------- TCP

fn tcp_socket(addr: SocketAddr) -> std::io::Result<TcpSocket> {
    let s = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    // Önceki bağlantıların TIME_WAIT durumu aynı portu yeniden kullanmayı engellemesin.
    s.set_reuseaddr(true)?;
    s.bind(addr)?;
    Ok(s)
}

/// Bir adımın TCP yolunu kurar ve kapatılana kadar işletir.
async fn tcp_path(
    step: u64,
    ip: IpAddr,
    candidates: [u16; 4],
    kind: PathKind,
    peer_ip: IpAddr,
    chans: Channels,
    out: mpsc::Receiver<Vec<u8>>,
) {
    let established = match kind {
        PathKind::TcpListen => tcp_listen(step, ip, &candidates, peer_ip, &chans).await,
        PathKind::TcpConnect { peers } => tcp_connect(step, ip, &candidates, &peers, &chans).await,
        PathKind::Udp => None,
    };
    let Some((stream, local_port)) = established else {
        return;
    };
    let _ = stream.set_nodelay(true);
    if chans
        .path_events
        .send((step, PathEvent::Ready(local_port)))
        .await
        .is_err()
    {
        return;
    }
    let closed_by_us = tcp_stream_loop(step, stream, chans.clone(), out).await;
    if !closed_by_us {
        let _ = chans.path_events.send((step, PathEvent::Lost)).await;
    }
}

async fn tcp_listen(
    step: u64,
    ip: IpAddr,
    candidates: &[u16],
    peer_ip: IpAddr,
    chans: &Channels,
) -> Option<(TcpStream, u16)> {
    let mut bound = None;
    for &port in candidates {
        match tcp_socket(SocketAddr::new(ip, port)).and_then(|s| s.listen(4)) {
            Ok(l) => {
                bound = Some((l, port));
                break;
            }
            Err(e) => tracing::debug!(port, "TCP dinleme başarısız: {e}"),
        }
    }
    let Some((listener, port)) = bound else {
        let _ = chans.path_events.send((step, PathEvent::BindFailed)).await;
        return None;
    };
    tracing::debug!(step, port, "TCP dinleniyor");
    loop {
        match listener.accept().await {
            // Sadece karşı tarafın IP'sinden gelen bağlantı; diğerleri hemen kapatılır.
            // (Gelen paketler ayrıca AEAD ile doğrulanır.)
            Ok((stream, from)) if from.ip() == peer_ip => return Some((stream, port)),
            Ok((_, from)) => tracing::debug!(step, %from, "yabancı TCP bağlantısı reddedildi"),
            Err(e) => tracing::debug!(step, "accept hatası: {e}"),
        }
    }
}

async fn tcp_connect(
    step: u64,
    ip: IpAddr,
    candidates: &[u16],
    peers: &[SocketAddr],
    chans: &Channels,
) -> Option<(TcpStream, u16)> {
    let mut attempt = 0usize;
    loop {
        let peer = peers[attempt % peers.len()];
        attempt += 1;
        let mut any_bound = false;
        for &port in candidates {
            let socket = match tcp_socket(SocketAddr::new(ip, port)) {
                Ok(s) => s,
                Err(e) => {
                    tracing::debug!(port, "TCP bind başarısız: {e}");
                    continue;
                }
            };
            any_bound = true;
            match tokio::time::timeout(TCP_CONNECT_TIMEOUT, socket.connect(peer)).await {
                Ok(Ok(stream)) => {
                    tracing::debug!(step, port, %peer, "TCP bağlandı");
                    return Some((stream, port));
                }
                Ok(Err(e)) => tracing::trace!(step, %peer, "bağlanamadı: {e}"),
                Err(_) => tracing::trace!(step, %peer, "bağlanma zaman aşımı"),
            }
            break;
        }
        if !any_bound {
            let _ = chans.path_events.send((step, PathEvent::BindFailed)).await;
            return None;
        }
        tokio::time::sleep(TCP_RETRY).await;
    }
}

/// Akışı işletir. Dönüş: yolu biz mi kapattık (`true`) yoksa bağlantı mı koptu (`false`).
async fn tcp_stream_loop(
    step: u64,
    stream: TcpStream,
    chans: Channels,
    mut out: mpsc::Receiver<Vec<u8>>,
) -> bool {
    let peer = match stream.peer_addr() {
        Ok(p) => p,
        Err(_) => return false,
    };
    let (mut rd, mut wr) = stream.into_split();
    let mut deframer = TcpDeframer::default();
    let mut buf = vec![0u8; 4096];
    // Yazma yönü kapatıldı mı (yol kapatılıyor)?
    let mut writing_done = false;
    loop {
        tokio::select! {
            r = rd.read(&mut buf) => match r {
                Ok(0) | Err(_) => {
                    tracing::debug!(step, "TCP bağlantısı kapandı");
                    return writing_done;
                }
                Ok(n) => {
                    deframer.push(&buf[..n]);
                    loop {
                        match deframer.next_packet() {
                            Ok(Some(p)) => {
                                if chans.packets.send((step, peer, p)).await.is_err() {
                                    return true;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                tracing::warn!(step, "TCP akışı bozuk, kapatılıyor: {e}");
                                return writing_done;
                            }
                        }
                    }
                }
            },
            p = out.recv(), if !writing_done => match p {
                Some(packet) => {
                    if let Err(e) = wr.write_all(&tcp_frame(&packet)).await {
                        tracing::debug!(step, "TCP yazma hatası: {e}");
                        return false;
                    }
                }
                None => {
                    // Düzgün kapanış: önce FIN gönder, karşı taraf kapatana kadar okumaya
                    // devam et. Okunmamış veri varken soketi bırakmak RST'ye yol açar ve
                    // karşı tarafın henüz okumadığı son paketleri (ör. CLOSE) yok edebilir.
                    let _ = wr.shutdown().await;
                    writing_done = true;
                }
            },
        }
    }
}
