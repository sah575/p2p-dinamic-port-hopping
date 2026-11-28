//! Oturum sürücüsü: `hop_core::session::Session`'ı tokio üzerinde çalıştırır.
//!
//! Her adımın kendi yolu vardır:
//! - **UDP:** bir UDP soketi + onu dinleyen okuma görevi.
//! - **TCP:** dinleyen ya da bağlanan bir görev; bağlantı kurulunca aynı görev akıştan
//!   paketleri ayıklar (`u16 uzunluk ‖ paket`, §8.1) ve gönderilecekleri yazar.
//!
//! Ana döngü gelen paketleri, yol olaylarını, uygulama komutlarını ve zamanlayıcıyı
//! bekler; oturumun ürettiği çıktıları (yol aç/kapat, gönder, teslim et) uygular.
//!
//! **Relay modu (Faz 3.7, §10.5):** [`DriverOptions::relay`] verilirse her adımın ana UDP
//! soketi TURN sunucusundan kendi allocation'ını alır; yol, relay adresi gelince hazır olur
//! ve bu adres oturuma yerel aday olarak verilir (karşıya `CANDIDATES` ile gider). Böylece
//! relay portu da her adımda değişir. Gönderilen paketler sunucuya ChannelData (kanal
//! bağlanana kadar Send göstergesi) olarak gider; sunucudan gelenler açılıp oturuma karşının
//! relay adresiyle verilir. Adım kapanınca allocation bırakılır (ömür 0).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use hop_core::control::{Candidate, ConfigChanges, ControlMsg, Transport};
use hop_core::packet::{tcp_frame, TcpDeframer};
use hop_core::session::{
    CloseReason, ConfigEvent, Output, PathId, PathKind, ProposeError, Session, Slot, Status,
    CHANNEL_CHAT,
};
use hop_core::stun::{attr, Message as StunMessage, TxId};
use hop_core::turn::{TurnClient, TurnEvent};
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
    /// Çalışırken config değişikliği öner; cevap: (kimlik, etkin adım).
    ProposeConfig(
        ConfigChanges,
        oneshot::Sender<Result<(u32, u64), ProposeError>>,
    ),
    /// Karşının bir adım için adayları (ör. sinyal bağından, adım 0).
    PeerCandidates {
        step: u64,
        candidates: Vec<Candidate>,
    },
    /// Relay modunda yenilenmiş TURN kimlik bilgisi (süresi dolmadan, ör. 10 dk'da bir).
    RelayCredentials {
        username: String,
        password: String,
    },
    /// Sinyal bağından gelen kontrol mesajı (`CANDIDATES`, `EMERGENCY`; Faz 3.8).
    Signal(ControlMsg),
    /// İşletim sistemi ağın değiştiğini bildirdi (Faz 4.2): `Session::network_changed`.
    NetworkChanged,
    /// Oturum ortasında relay'e geç ([`Event::NeedRelay`] cevabı): açık ana yollar bu
    /// TURN sunucusundan allocation alır, sonraki adımlar relay modunda kurulur.
    EnableRelay(RelayConfig),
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
    /// Bu adımda acil durum seviyesine geçildi.
    Emergency {
        step: u64,
        level: u8,
        initiated_by_us: bool,
    },
    Config(ConfigEvent),
    /// Oturum anahtarları yenilendi.
    Rekeyed {
        step: u64,
        epoch: u32,
    },
    /// Bir adımın yerel adayları öğrenildi (STUN). Oturum bunları mevcut yoldan zaten
    /// gönderir; uygulama gerekirse sinyal kanalından da iletebilir.
    LocalCandidates {
        step: u64,
        candidates: Vec<Candidate>,
    },
    /// Sinyal bağından gönderilmeli (WAN acil durumu; Faz 3.8).
    Signal(ControlMsg),
    /// Doğrudan yol kurtarılamadı: uygulama TURN kimlik bilgisini alıp
    /// [`Command::EnableRelay`] göndermeli.
    NeedRelay,
    /// Bir relay allocation'ı reddedildi (kota, eskimiş kimlik…): uygulama sunucudan yeni
    /// kimlik bilgisi alıp [`Command::RelayCredentials`] göndermeli; sürücü yeniden dener.
    RelayFailed,
    Closed(CloseReason),
}

/// Sürücü seçenekleri.
#[derive(Debug, Clone, Default)]
pub struct DriverOptions {
    /// Verilirse her yeni ana UDP yolunun soketinden bu sunucuya STUN sorulur ve dış adres
    /// oturuma aday olarak verilir (Faz 3.4). Port koruyan NAT'ta ya da NAT yokken `None`
    /// (K3: adım başı STUN gereksiz).
    pub stun: Option<SocketAddr>,
    /// Relay modu: doğrudan yol yok, her adımın ana yolu bu TURN sunucusu üzerinden (3.7).
    pub relay: Option<RelayConfig>,
    /// Adım başı STUN kapalıyken de acil durumda dış adresi yeniden öğrenmek için STUN
    /// sunucusu (ağ değişimi; Faz 3.8). `stun` verilmişse o kullanılır.
    pub stun_server: Option<SocketAddr>,
}

/// TURN sunucusu ve kısa ömürlü kimlik bilgisi.
#[derive(Clone)]
pub struct RelayConfig {
    pub server: SocketAddr,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Şifre loglara düşmesin.
        f.debug_struct("RelayConfig")
            .field("server", &self.server)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// Hata ayıklama: `HOP_DEBUG_BLOCK_STEPS=3,4` → bu adımların **ana** yoluna gelen
/// paketler düşürülür (güvenlik duvarı engeli benzetimi; acil durum testi için).
fn debug_blocked_steps() -> Vec<u64> {
    std::env::var("HOP_DEBUG_BLOCK_STEPS")
        .ok()
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .unwrap_or_default()
}

/// Çalışan bir oturumun tutamağı.
pub struct SessionHandle {
    pub commands: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
    pub task: JoinHandle<()>,
}

/// Oturumu arka planda çalıştırır.
pub fn spawn(session: Session, peer_ip: IpAddr, clock: MonoClock) -> SessionHandle {
    spawn_with(session, peer_ip, clock, DriverOptions::default())
}

/// Seçeneklerle çalıştırır.
pub fn spawn_with(
    session: Session,
    peer_ip: IpAddr,
    clock: MonoClock,
    opts: DriverOptions,
) -> SessionHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (ev_tx, ev_rx) = mpsc::channel(256);
    let task = tokio::spawn(run(session, peer_ip, clock, opts, cmd_rx, ev_tx));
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

type Incoming = (PathId, SocketAddr, Vec<u8>);

#[derive(Clone)]
struct Channels {
    packets: mpsc::Sender<Incoming>,
    path_events: mpsc::Sender<(PathId, PathEvent)>,
}

async fn run(
    mut session: Session,
    peer_ip: IpAddr,
    clock: MonoClock,
    opts: DriverOptions,
    mut commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
) {
    let unspecified = match peer_ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let (pkt_tx, mut pkt_rx) = mpsc::channel::<Incoming>(1024);
    let (pev_tx, mut pev_rx) = mpsc::channel::<(PathId, PathEvent)>(64);
    let chans = Channels {
        packets: pkt_tx,
        path_events: pev_tx,
    };
    let mut paths: HashMap<PathId, Path> = HashMap::new();
    // Relay modu: ana yol başına bir TURN istemcisi.
    let mut relay = opts.relay.clone();
    let mut turns: HashMap<PathId, TurnClient> = HashMap::new();
    // Allocation'ı başarısız olan relay yolları: yeni kimlik bilgisiyle yeniden denenir.
    let mut relay_failed: Vec<PathId> = Vec::new();
    let mut relay_failed_told = 0usize;
    if relay.is_some() {
        session.set_relay(true);
    }
    // Cevabı beklenen STUN istekleri: işlem kimliği → (yol, yeniden gönderme görevi).
    let mut stun_wait: HashMap<TxId, (PathId, JoinHandle<()>)> = HashMap::new();
    let mut commands_open = true;
    let blocked_steps = debug_blocked_steps();
    // `HOP_DEBUG_BLOCK_EMERGENCY=1`: engel LAN acil yollarını da kapsar (yalnızca relay
    // kurtarabilir; Faz 3.8 testi). Relay yolları hiç engellenmez.
    let block_emergency = std::env::var("HOP_DEBUG_BLOCK_EMERGENCY").is_ok_and(|v| v == "1");
    if !blocked_steps.is_empty() {
        tracing::warn!(
            ?blocked_steps,
            "HATA AYIKLAMA: bu adımların ana yolu engelleniyor"
        );
    }

    loop {
        relay_failed.retain(|p| paths.contains_key(p) && !turns.contains_key(p));
        if relay_failed.len() > relay_failed_told {
            let _ = events.send(Event::RelayFailed).await;
        }
        relay_failed_told = relay_failed.len();
        // Oturumun ürettiği işleri uygula.
        let mut closed = false;
        while let Some(out) = session.poll_output() {
            match out {
                Output::Bind {
                    path,
                    candidates,
                    kind,
                } => match kind {
                    // Relay modunda ana soket TURN sunucusunun ailesinde (oturum IPv6 ile
                    // kurulmuş olabilir; sunucu IPv4).
                    PathKind::Udp => match bind_udp(
                        match (&relay, path.slot) {
                            (Some(r), Slot::Main) => unspecified_for(r.server),
                            _ => unspecified,
                        },
                        &candidates,
                    )
                    .await
                    {
                        Some(sock) => {
                            let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                            let sock = Arc::new(sock);
                            let task =
                                tokio::spawn(udp_read_loop(path, sock.clone(), chans.clone()));
                            if let (Some(r), Slot::Main) = (&relay, path.slot) {
                                // Yol, relay adresi gelince hazır olur (pump_turn).
                                let mut t = TurnClient::new(r.server, &r.username, &r.password);
                                t.allocate(clock.now_ms());
                                turns.insert(path, t);
                                paths.insert(path, Path::Udp { sock, task });
                                tracing::debug!(?path, port, "UDP soketi açıldı, relay isteniyor");
                                if pump_turn(path, &mut turns, &paths, &mut session, clock.now_ms())
                                    .await
                                {
                                    relay_failed.push(path);
                                }
                                continue;
                            }
                            if let (Some(stun), Slot::Main) = (opts.stun, path.slot) {
                                let txid = random_txid();
                                if stun_wait.len() > 64 {
                                    // Cevapsız kalan eski istekler birikmesin.
                                    stun_wait.retain(|_, (p, _)| p.step + 4 >= path.step);
                                }
                                let retx = tokio::spawn(stun_request(sock.clone(), stun, txid));
                                stun_wait.insert(txid, (path, retx));
                            }
                            paths.insert(path, Path::Udp { sock, task });
                            session.on_bound(path, port);
                            tracing::debug!(?path, port, "UDP soketi açıldı");
                        }
                        None => {
                            if path.slot == Slot::Main {
                                tracing::warn!(
                                    ?path,
                                    ?candidates,
                                    "hiçbir aday porta bağlanılamadı"
                                );
                            } else {
                                tracing::debug!(?path, ?candidates, "acil port açılamadı");
                            }
                            session.on_bind_failed(path);
                        }
                    },
                    PathKind::TcpListen | PathKind::TcpConnect { .. } => {
                        let (out_tx, out_rx) = mpsc::channel(256);
                        let task = tokio::spawn(tcp_path(
                            path,
                            unspecified,
                            candidates,
                            kind,
                            peer_ip,
                            chans.clone(),
                            out_rx,
                        ));
                        paths.insert(path, Path::Tcp { out: out_tx, task });
                    }
                },
                Output::CloseSocket { step } => {
                    let ids: Vec<PathId> =
                        paths.keys().filter(|p| p.step == step).copied().collect();
                    for id in ids {
                        if let Some(mut t) = turns.remove(&id) {
                            // Allocation'ı bırak (kotayı hemen boşaltır); cevap beklenmez.
                            t.release(clock.now_ms());
                            if let Some(Path::Udp { sock, .. }) = paths.get(&id) {
                                while let Some(p) = t.poll_transmit() {
                                    let _ = sock.send_to(&p, t.server()).await;
                                }
                            }
                        }
                        if let Some(p) = paths.remove(&id) {
                            p.close();
                            tracing::debug!(path = ?id, "yol kapatıldı");
                        }
                    }
                }
                Output::Transmit { path, to, packet } => match paths.get(&path) {
                    Some(Path::Udp { sock, .. }) if turns.contains_key(&path) => {
                        let t = turns.get_mut(&path).expect("var");
                        if t.relayed().is_none() {
                            continue;
                        }
                        // İlk gönderimde karşı için izin + kanal; kanal bağlanana kadar Send
                        // göstergesi. İstekler veriden önce gider (izin önce kurulsun).
                        t.bind_channel(to, clock.now_ms());
                        let data = t.encode_send(to, &packet);
                        while let Some(p) = t.poll_transmit() {
                            let _ = sock.send_to(&p, t.server()).await;
                        }
                        if let Err(e) = sock.send_to(&data, t.server()).await {
                            tracing::debug!(?path, "relay gönderim hatası: {e}");
                        }
                    }
                    Some(Path::Udp { sock, .. }) => {
                        if let Err(e) = sock.send_to(&packet, to).await {
                            tracing::debug!(?path, %to, "gönderim hatası: {e}");
                        }
                    }
                    Some(Path::Tcp { out, .. }) => {
                        // Kuyruk doluysa paket düşer; ARQ yeniden gönderir.
                        let r = out.try_send(packet);
                        tracing::trace!(?path, ok = r.is_ok(), "TCP gönder");
                    }
                    None => tracing::trace!(?path, "gönderim: yol yok"),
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
                    // Karşının biten adımdaki gönderim ölçümü (kayıp ‰, RTT): hız sorunlarını
                    // gerçek ağda görmek için.
                    if let Some(ps) = session.status(clock.now_ms()).peer_stats {
                        tracing::debug!(
                            step,
                            peer_step = ps.step,
                            rtt_ms = ps.rtt_ms,
                            loss_permille = ps.loss_permille,
                            samples = ps.samples,
                            "karşının adım ölçümü"
                        );
                    }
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
                Output::Emergency {
                    step,
                    level,
                    initiated_by_us,
                } => {
                    let _ = events
                        .send(Event::Emergency {
                            step,
                            level,
                            initiated_by_us,
                        })
                        .await;
                }
                Output::Rekeyed { step, epoch } => {
                    let _ = events.send(Event::Rekeyed { step, epoch }).await;
                }
                Output::Config(ev) => {
                    let _ = events.send(Event::Config(ev)).await;
                }
                Output::Control(msg) => {
                    tracing::debug!(?msg, "kontrol mesajı (henüz işlenmiyor)");
                }
                Output::Signal(msg) => {
                    let _ = events.send(Event::Signal(msg)).await;
                }
                Output::NeedRelay => {
                    tracing::info!("doğrudan yol kurtarılamadı, relay isteniyor");
                    let _ = events.send(Event::NeedRelay).await;
                }
                Output::RefreshCandidates { path } => {
                    let server = opts.stun.or(opts.stun_server);
                    if let (Some(server), Some(Path::Udp { sock, .. })) = (server, paths.get(&path))
                    {
                        if !turns.contains_key(&path) {
                            let txid = random_txid();
                            let retx = tokio::spawn(stun_request(sock.clone(), server, txid));
                            stun_wait.insert(txid, (path, retx));
                            tracing::debug!(?path, "dış adres yeniden soruluyor");
                        }
                    }
                }
                Output::LocalCandidates { step, candidates } => {
                    tracing::debug!(step, ?candidates, "yerel aday");
                    let _ = events
                        .send(Event::LocalCandidates { step, candidates })
                        .await;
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
            .into_iter()
            .chain(turns.values().filter_map(TurnClient::poll_timeout))
            .min()
            .map(|t| clock.instant_at(t))
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(3600));

        tokio::select! {
            Some((path, from, packet)) = pkt_rx.recv() => {
                if let Some(t) = turns.get_mut(&path) {
                    // Relay yolu: yalnızca TURN sunucusundan gelen işlenir.
                    if from != t.server() {
                        tracing::trace!(?path, %from, "relay yolunda yabancı paket düşürüldü");
                        continue;
                    }
                    let now = clock.now_ms();
                    if let Some((peer, data)) = t.handle_packet(&packet, now) {
                        session.handle_packet(path, peer, &data, now);
                    }
                    if pump_turn(path, &mut turns, &paths, &mut session, now).await {
                        relay_failed.push(path);
                    }
                    continue;
                }
                // STUN cevabı: kaynak adresle ayrılır (ChannelData hop paketiyle aynı bayt
                // aralığında olduğu için içerikle değil; FAZ3-PLAN §3.1).
                if opts.stun == Some(from) || opts.stun_server == Some(from) {
                    if let Ok(m) = StunMessage::decode(&packet) {
                        if let Some((p, retx)) = stun_wait.remove(&m.txid) {
                            // Cevap geldi: kalan yeniden göndermeler iptal.
                            retx.abort();
                            if let Some(mapped) = m.mapped_address() {
                                tracing::debug!(path = ?p, %mapped, "dış adres (STUN)");
                                session.on_reflexive(p, mapped, clock.now_ms());
                            }
                        }
                    }
                } else if (path.slot == Slot::Main || block_emergency)
                    && blocked_steps.contains(&path.step)
                {
                    tracing::trace!(?path, "HATA AYIKLAMA: engellenen paket düşürüldü");
                } else {
                    session.handle_packet(path, from, &packet, clock.now_ms());
                }
            }
            Some((path, ev)) = pev_rx.recv() => match ev {
                PathEvent::Ready(port) => {
                    tracing::debug!(?path, port, "TCP yolu hazır");
                    session.on_bound(path, port);
                    // Bekleyen veriyi hemen gönder.
                    session.handle_timeout(clock.now_ms());
                }
                PathEvent::BindFailed => {
                    tracing::warn!(?path, "TCP için hiçbir aday porta bağlanılamadı");
                    session.on_bind_failed(path);
                }
                PathEvent::Lost => {
                    tracing::debug!(?path, "TCP yolu koptu");
                    session.on_path_lost(path);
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
                Some(Command::ProposeConfig(changes, reply)) => {
                    let _ = reply.send(session.propose_config(changes, clock.now_ms()));
                }
                Some(Command::PeerCandidates { step, candidates }) => {
                    session.add_peer_candidates(step, &candidates, clock.now_ms());
                }
                Some(Command::Signal(msg)) => {
                    session.handle_signal(msg, clock.now_ms());
                }
                Some(Command::NetworkChanged) => {
                    tracing::debug!("ağ değişti: yol sınanıyor");
                    session.network_changed(clock.now_ms());
                }
                Some(Command::EnableRelay(cfg)) => {
                    if relay.is_none() {
                        tracing::info!(server = %cfg.server, "relay'e geçiliyor");
                        let now = clock.now_ms();
                        session.upgrade_to_relay(now);
                        let mains: Vec<PathId> = paths
                            .keys()
                            .filter(|p| p.slot == Slot::Main && !turns.contains_key(p))
                            .copied()
                            .collect();
                        let family = unspecified_for(cfg.server);
                        for path in mains {
                            // TCP yolu ya da başka aileden UDP soketi (ör. IPv6 oturumu, ağ
                            // IPv4'e döndü): TURN'e ulaşamaz, yerine yeni UDP soketi.
                            let fits = matches!(
                                paths.get(&path),
                                Some(Path::Udp { sock, .. })
                                    if sock.local_addr().is_ok_and(|a| a.is_ipv4() == family.is_ipv4())
                            );
                            if !fits {
                                let Some(sock) = bind_udp(family, &[0]).await else {
                                    tracing::warn!(?path, "relay için soket açılamadı");
                                    continue;
                                };
                                let sock = Arc::new(sock);
                                let task =
                                    tokio::spawn(udp_read_loop(path, sock.clone(), chans.clone()));
                                if let Some(old) = paths.insert(path, Path::Udp { sock, task }) {
                                    old.close();
                                }
                                tracing::debug!(?path, "relay için yeni soket (aile/taşıma değişti)");
                            }
                            let mut t = TurnClient::new(cfg.server, &cfg.username, &cfg.password);
                            t.allocate(now);
                            turns.insert(path, t);
                            if pump_turn(path, &mut turns, &paths, &mut session, now).await {
                        relay_failed.push(path);
                    }
                        }
                        relay = Some(cfg);
                    }
                }
                Some(Command::RelayCredentials { username, password }) => {
                    for t in turns.values_mut() {
                        t.update_credentials(&username, &password);
                    }
                    if let Some(r) = relay.as_mut() {
                        r.username = username;
                        r.password = password;
                        // Başarısız allocation'ları yeni kimlikle (yeni kota) yeniden dene.
                        let now = clock.now_ms();
                        for path in std::mem::take(&mut relay_failed) {
                            if !paths.contains_key(&path) {
                                continue;
                            }
                            tracing::debug!(?path, "relay yeniden isteniyor (yeni kimlik)");
                            let mut t = TurnClient::new(r.server, &r.username, &r.password);
                            t.allocate(now);
                            turns.insert(path, t);
                            if pump_turn(path, &mut turns, &paths, &mut session, now).await {
                                relay_failed.push(path);
                            }
                        }
                        relay_failed_told = relay_failed.len();
                    }
                }
                Some(Command::Close) => session.close(clock.now_ms()),
                None => {
                    commands_open = false;
                    session.close(clock.now_ms());
                }
            },
            _ = tokio::time::sleep_until(deadline) => {
                let now = clock.now_ms();
                let due: Vec<PathId> = turns
                    .iter()
                    .filter(|(_, t)| t.poll_timeout().is_some_and(|x| x <= now))
                    .map(|(p, _)| *p)
                    .collect();
                for path in due {
                    if let Some(t) = turns.get_mut(&path) {
                        t.handle_timeout(now);
                    }
                    if pump_turn(path, &mut turns, &paths, &mut session, now).await {
                        relay_failed.push(path);
                    }
                }
                session.handle_timeout(now);
            }
        }
    }

    for (id, mut t) in turns.drain() {
        t.release(clock.now_ms());
        if let Some(Path::Udp { sock, .. }) = paths.get(&id) {
            while let Some(p) = t.poll_transmit() {
                let _ = sock.send_to(&p, t.server()).await;
            }
        }
    }
    for (_, p) in paths.drain() {
        p.close();
    }
}

/// Bir relay yolunun TURN istemcisini işletir: sunucuya gidecekleri yazar, olayları oturuma
/// iletir (relay adresi geldi → yol hazır + yerel aday). Allocation kalıcı olarak
/// başarısızsa `true` döner.
async fn pump_turn(
    path: PathId,
    turns: &mut HashMap<PathId, TurnClient>,
    paths: &HashMap<PathId, Path>,
    session: &mut Session,
    now: u64,
) -> bool {
    let (Some(t), Some(Path::Udp { sock, .. })) = (turns.get_mut(&path), paths.get(&path)) else {
        return false;
    };
    while let Some(p) = t.poll_transmit() {
        if let Err(e) = sock.send_to(&p, t.server()).await {
            tracing::debug!(?path, "TURN gönderim hatası: {e}");
        }
    }
    let mut failed = false;
    while let Some(ev) = t.poll_event() {
        match ev {
            TurnEvent::Allocated { relayed, mapped } => {
                tracing::debug!(?path, %relayed, ?mapped, "relay adresi alındı");
                let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                session.on_bound(path, port);
                session.on_local_candidate(
                    path,
                    Candidate {
                        kind: hop_core::control::CandidateKind::Relay,
                        addr: relayed,
                    },
                    now,
                );
            }
            TurnEvent::Failed(why) => {
                tracing::warn!(?path, "relay alınamadı: {why}");
                failed = true;
            }
            TurnEvent::PermissionCreated(_) | TurnEvent::ChannelBound(_) => {}
        }
    }
    if failed {
        // Oturum kapatılmaz: yol hazır olmaz, uygulama yeni kimlik bilgisi verince yeniden
        // denenir (ör. ağ değişiminde eski ağın bırakılamayan allocation'ları kotayı
        // doldurur: 486; yeni kullanıcı adı yeni kota demektir).
        turns.remove(&path);
    }
    failed
}

// ---------------------------------------------------------------- UDP

/// `addr`'ın ailesinden "her adres" (0.0.0.0 ya da ::).
fn unspecified_for(addr: SocketAddr) -> IpAddr {
    match addr {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    }
}

async fn bind_udp(ip: IpAddr, candidates: &[u16]) -> Option<UdpSocket> {
    for &port in candidates {
        match UdpSocket::bind(SocketAddr::new(ip, port)).await {
            Ok(s) => return Some(s),
            Err(e) => tracing::debug!(port, "UDP bind başarısız: {e}"),
        }
    }
    None
}

async fn udp_read_loop(step: PathId, sock: Arc<UdpSocket>, chans: Channels) {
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
                tracing::trace!(?step, "alma hatası: {e}");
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
    step: PathId,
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
    step: PathId,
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
    tracing::debug!(?step, port, "TCP dinleniyor");
    loop {
        match listener.accept().await {
            // Sadece karşı tarafın IP'sinden gelen bağlantı; diğerleri hemen kapatılır.
            // (Gelen paketler ayrıca AEAD ile doğrulanır.)
            Ok((stream, from)) if from.ip() == peer_ip => return Some((stream, port)),
            Ok((_, from)) => tracing::debug!(?step, %from, "yabancı TCP bağlantısı reddedildi"),
            Err(e) => tracing::debug!(?step, "accept hatası: {e}"),
        }
    }
}

async fn tcp_connect(
    step: PathId,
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
                    tracing::debug!(?step, port, %peer, "TCP bağlandı");
                    return Some((stream, port));
                }
                Ok(Err(e)) => tracing::trace!(?step, %peer, "bağlanamadı: {e}"),
                Err(_) => tracing::trace!(?step, %peer, "bağlanma zaman aşımı"),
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
    step: PathId,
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
                    tracing::debug!(?step, "TCP bağlantısı kapandı");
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
                                tracing::warn!(?step, "TCP akışı bozuk, kapatılıyor: {e}");
                                return writing_done;
                            }
                        }
                    }
                }
            },
            p = out.recv(), if !writing_done => match p {
                Some(packet) => {
                    if let Err(e) = wr.write_all(&tcp_frame(&packet)).await {
                        tracing::debug!(?step, "TCP yazma hatası: {e}");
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

fn random_txid() -> TxId {
    let mut t = [0u8; 12];
    getrandom::fill(&mut t).expect("işletim sisteminin rastgele sayı üreteci");
    t
}

/// Yeni yolun soketinden STUN Binding isteği; kayba karşı aynı istek üç kez (0, 300, 800 ms).
/// Cevap okuma döngüsünden gelir (kaynak = STUN sunucusu).
async fn stun_request(sock: Arc<UdpSocket>, server: SocketAddr, txid: TxId) {
    let mut req = StunMessage::binding_request(txid);
    req.add(attr::SOFTWARE, &b"hop"[..]);
    let packet = req.encode(None, true);
    for wait in [0u64, 300, 500] {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        if sock.send_to(&packet, server).await.is_err() {
            return;
        }
    }
}
