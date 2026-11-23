//! Oturum durum makinesi — `docs/protocol-v2.md` §7, §10 (LAN alt kümesi).
//!
//! I/O yapmaz (quinn-proto tarzı "sans-io"). Ağ katmanı:
//! 1. Soket olaylarını `handle_packet`, zamanı `handle_timeout` ile verir,
//! 2. `poll_output` ile çıkan işleri (soket aç/kapat, paket gönder, mesaj teslim) uygular,
//! 3. Bir sonraki uyanma anını `poll_timeout` ile öğrenir.
//!
//! Her adımın kendi UDP soketi vardır. Adım `n+1`'in soketi `start(n+1) − L` anında açılır
//! (make-before-break), gönderim `start(n+1)`'de yeni sokete geçer, eski soket `G` süre
//! daha dinlenip kapatılır.
//!
//! Taşıma adım başına seçilir (§11): UDP'de adım soketi bir UDP soketidir; TCP'de adımın
//! lideri (`leader(n)`) hesaplanan portunda dinler, diğer taraf kendi hesaplanan portundan
//! ona bağlanır. TCP yalnızca doğrudan yolda (LAN) kullanılır.
//!
//! AUTO modunda (§11) adım `n+1`'in taşımasını adımın lideri `start(n+1) − L` anında
//! ölçümlere göre seçer ve `HOP_ANNOUNCE` ile duyurur; takipçi kararı uygular ve geri
//! yansıtır. Lider UDP seçtiyse hemen, TCP seçtiyse yansıtmayı görünce bağlar. Süre
//! aşımında (takipçi `start − L/2`, lider `start − L/4`) iki taraf da UDP'ye düşer.
//! Adım 0 ve atlanan adımlar (zaman kalmadığında) AUTO'da UDP'dir.
//!
//! Bu sürümün kapsamı (LAN): NAT yok, STUN/aday toplama/acil durum yok.
//! Karşı tarafın o adımdaki gerçek adresi doğrulanmış paketlerin kaynağından öğrenilir
//! (peer-reflexive, §10.2); bu sayede bind yedeği (`attempt` 1..3) de çalışır.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};

use crate::arq::{ArqError, ArqReceiver, ArqSender};
use crate::auto::{self, LinkMonitor, NetState};
use crate::config::Mode;
use crate::config::{SessionParams, GRACE_MS};
use crate::control::{ControlError, ControlMsg, PathStats, Transport};
use crate::frame::{Frame, ACK_LEN};
use crate::keys::{KeyChain, SessionSecret, StepKeys};
use crate::packet::{Opener, Sealer, MAX_PLAINTEXT_LEN};
use crate::schedule::{leader, port, proto_roll, PeerIndex};

/// Sohbet mesajları için kanal (§8.2).
pub const CHANNEL_CHAT: u8 = 1;
/// Kontrol mesajları için kanal.
pub const CHANNEL_CONTROL: u8 = 0;

/// Bu kadar heartbeat süresi boyunca paket gelmezse karşı taraf "sessiz" sayılır.
const SILENT_AFTER_HEARTBEATS: u64 = 3;
/// Gönderilmeyi bekleyen PING/PONG/PROBE_ACK sınırı.
const MAX_PENDING_CONTROL: usize = 32;
/// Bu süre boyunca paket gelmezse oturum kapanır.
const MIN_IDLE_TIMEOUT_MS: u64 = 30_000;

/// Oturumun kapanma sebebi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// Yerel kullanıcı kapattı.
    Local,
    /// Karşı taraf CLOSE gönderdi.
    Remote,
    /// Uzun süre hiç doğrulanmış paket gelmedi.
    IdleTimeout,
    /// Bir adım için hiçbir aday porta bağlanılamadı.
    BindFailed,
    /// Karşı taraf protokolü ihlal etti.
    ProtocolError,
    /// Oturumun adım sınırı doldu; yeniden el sıkışma gerekli.
    Expired,
}

/// Ağ katmanının yapması gereken işler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// `step` için bir yol aç: yerel adayları sırayla dene. Yol gönderime hazır olunca
    /// (UDP: bind, TCP: bağlantı kuruldu) `on_bound` ile bildir.
    Bind {
        step: u64,
        candidates: [u16; 4],
        path: PathKind,
    },
    /// `step`'in soketini kapat.
    CloseSocket { step: u64 },
    /// Paketi `step`'in yolundan gönder (`to` sadece UDP'de anlamlıdır).
    Transmit {
        step: u64,
        to: SocketAddr,
        packet: Vec<u8>,
    },
    /// Uygulamaya teslim edilecek mesaj.
    Message { channel: u8, data: Vec<u8> },
    /// Gönderim yeni adıma geçti.
    StepStarted {
        step: u64,
        transport: Transport,
        local_port: Option<u16>,
        peer_port: u16,
    },
    /// Karşı taraftan bir süredir paket gelmiyor (`true`) ya da tekrar geliyor (`false`).
    PeerSilent(bool),
    /// Oturum bitti; başka çıktı gelmeyecek.
    Closed(CloseReason),
    /// Oturumun kendisinin işlemediği bir kontrol mesajı (§8.2 kanal 0).
    /// Şimdilik sadece gözlem için; ilgili özellikler (#14–#17) bunları işleyecek.
    Control(ControlMsg),
}

/// Bir adımın yolunun türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// UDP soketi; karşıya `Transmit::to` adresine gönderilir.
    Udp,
    /// TCP: bu adımın lideriyiz, yerel adaylardan birinde dinle; sadece karşı IP'den
    /// gelen ilk bağlantıyı kabul et.
    TcpListen,
    /// TCP: yerel adaydan, karşının adaylarına (sırayla, tekrar tekrar) bağlan.
    TcpConnect { peers: [SocketAddr; 4] },
}

/// Kontrol mesajı gönderme hatası.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendControlError {
    #[error(transparent)]
    Encode(#[from] ControlError),
    #[error(transparent)]
    Arq(#[from] ArqError),
}

/// Anlık durum (arayüz / `/status` için).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub step: u64,
    pub transport: Transport,
    pub local_port: Option<u16>,
    pub peer_addr: SocketAddr,
    pub srtt_ms: Option<u64>,
    pub clock_offset_ms: Option<i64>,
    pub last_recv_ago_ms: u64,
    pub unacked: bool,
    /// Karşı tarafın son bildirdiği adım ölçümü (PATH_STATS).
    pub peer_stats: Option<PathStats>,
    /// İki tarafın ölçümlerine göre ağ durumu (AUTO kararının girdisi).
    pub net_state: NetState,
}

struct StepState {
    step: u64,
    transport: Transport,
    sealer: Sealer,
    opener: Opener,
    local_port: Option<u16>,
    peer_addr: SocketAddr,
}

impl StepState {
    fn new(
        keys: &StepKeys,
        local: PeerIndex,
        params: &SessionParams,
        peer_ip: IpAddr,
        transport: Transport,
    ) -> Self {
        let peer_port = port(keys.ports(), params.port_range, local.other(), 0);
        Self {
            step: keys.step(),
            transport,
            sealer: Sealer::new(keys, local),
            opener: Opener::new(keys, local),
            local_port: None,
            peer_addr: SocketAddr::new(peer_ip, peer_port),
        }
    }
}

/// AUTO modunda bir sonraki adımın taşıma müzakeresi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Negotiation {
    /// Lider TCP önerdi; takipçinin yansıtmasını bekliyor.
    LeaderWaiting { proposed: Transport, deadline: u64 },
    /// Takipçi liderin duyurusunu bekliyor.
    FollowerWaiting { deadline: u64 },
}

impl Negotiation {
    fn deadline(&self) -> u64 {
        match self {
            Negotiation::LeaderWaiting { deadline, .. }
            | Negotiation::FollowerWaiting { deadline } => *deadline,
        }
    }
}

pub struct Session {
    local: PeerIndex,
    params: SessionParams,
    peer_ip: IpAddr,
    /// Adım 0'ın başladığı an (yerel monotonik ms).
    epoch_ms: u64,
    chain: KeyChain,
    current: StepState,
    next: Option<StepState>,
    previous: Option<(StepState, u64)>,
    arq_tx: ArqSender,
    arq_rx: ArqReceiver,
    pending_control: Vec<Frame>,
    next_ping_id: u32,
    clock_offset_ms: Option<i64>,
    peer_stats: Option<PathStats>,
    monitor: LinkMonitor,
    /// `next` adımı için devam eden AUTO müzakeresi; `None` ⇒ karar verildi.
    negotiation: Option<Negotiation>,
    /// İki taraf da doğrudan TCP kullanabiliyor mu (AUTO'da TCP seçilebilir mi)?
    tcp_allowed: bool,
    last_sent_ms: u64,
    last_recv_ms: u64,
    silent: bool,
    closed: bool,
    outputs: VecDeque<Output>,
}

impl Session {
    /// El sıkışmadan sonra oturumu kurar. Adım 0'ın soketi hemen istenir.
    pub fn new(
        secret: &SessionSecret,
        local: PeerIndex,
        params: SessionParams,
        peer_ip: IpAddr,
        epoch_ms: u64,
        now_ms: u64,
    ) -> Self {
        let chain = KeyChain::new(secret);
        let mut s = Self {
            local,
            params,
            peer_ip,
            epoch_ms,
            current: StepState::new(
                &chain.keys(),
                local,
                &params,
                peer_ip,
                match params.mode {
                    Mode::Tcp => Transport::Tcp,
                    // AUTO: adım 0 için müzakere zamanı yok.
                    Mode::Udp | Mode::Auto => Transport::Udp,
                },
            ),
            chain,
            next: None,
            previous: None,
            arq_tx: ArqSender::new(),
            arq_rx: ArqReceiver::new(),
            pending_control: Vec::new(),
            next_ping_id: 0,
            clock_offset_ms: None,
            peer_stats: None,
            monitor: LinkMonitor::default(),
            negotiation: None,
            tcp_allowed: false,
            last_sent_ms: now_ms,
            last_recv_ms: now_ms,
            silent: false,
            closed: false,
            outputs: VecDeque::new(),
        };
        let t0 = s.current.transport;
        s.request_bind(0, t0);
        s
    }

    /// İki tarafın da doğrudan TCP kullanabildiğini bildirir (el sıkışmadaki
    /// `tcp_direct` yetenekleri). Sadece AUTO modunu etkiler.
    pub fn set_tcp_allowed(&mut self, allowed: bool) {
        self.tcp_allowed = allowed;
    }

    fn start_of(&self, step: u64) -> u64 {
        self.epoch_ms + step * u64::from(self.params.interval_ms)
    }

    /// `now`'da hangi adımda olunmalı (epoch'tan önce 0).
    fn step_at(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.epoch_ms) / u64::from(self.params.interval_ms)
    }

    fn idle_timeout_ms(&self) -> u64 {
        (u64::from(self.params.heartbeat_ms) * 10).max(MIN_IDLE_TIMEOUT_MS)
    }

    fn candidates(&self, keys: &StepKeys) -> [u16; 4] {
        [0u8, 1, 2, 3].map(|j| port(keys.ports(), self.params.port_range, self.local, j))
    }

    fn request_bind(&mut self, step: u64, transport: Transport) {
        debug_assert_eq!(self.chain.step(), step);
        let keys = self.chain.keys();
        let candidates = self.candidates(&keys);
        let path = match transport {
            Transport::Udp => PathKind::Udp,
            Transport::Tcp if leader(keys.ports()) == self.local => PathKind::TcpListen,
            Transport::Tcp => PathKind::TcpConnect {
                peers: [0u8, 1, 2, 3].map(|j| {
                    SocketAddr::new(
                        self.peer_ip,
                        port(keys.ports(), self.params.port_range, self.local.other(), j),
                    )
                }),
            },
        };
        self.outputs.push_back(Output::Bind {
            step,
            candidates,
            path,
        });
    }

    fn state_mut(&mut self, step: u64) -> Option<&mut StepState> {
        if self.current.step == step {
            return Some(&mut self.current);
        }
        if let Some(n) = self.next.as_mut().filter(|n| n.step == step) {
            return Some(n);
        }
        self.previous
            .as_mut()
            .map(|(p, _)| p)
            .filter(|p| p.step == step)
    }

    // ---------- Girdiler ----------

    /// Ağ katmanı `step` için `port`'a bağlandı.
    pub fn on_bound(&mut self, step: u64, port: u16) {
        if let Some(s) = self.state_mut(step) {
            s.local_port = Some(port);
        }
    }

    /// Ağ katmanı `step` için hiçbir adaya bağlanamadı.
    pub fn on_bind_failed(&mut self, _step: u64) {
        self.close_with(CloseReason::BindFailed);
    }

    /// Uygulamadan gelen mesajı güvenilir kanala koyar ve gönderir.
    /// Kontrol kanalına (0) bir mesaj koyar ve gönderir.
    pub fn send_control(&mut self, msg: &ControlMsg, now_ms: u64) -> Result<(), SendControlError> {
        let bytes = msg.encode()?;
        self.arq_tx.send_message(CHANNEL_CONTROL, &bytes)?;
        self.flush(now_ms);
        Ok(())
    }

    pub fn send_message(&mut self, channel: u8, data: &[u8], now_ms: u64) -> Result<(), ArqError> {
        self.arq_tx.send_message(channel, data)?;
        self.flush(now_ms);
        Ok(())
    }

    /// Oturumu kapatır ve karşı tarafa CLOSE gönderir.
    /// Oturumu kapatır ve karşı tarafa CLOSE gönderir.
    ///
    /// CLOSE güvenilir kanalda değildir (tek paket); kapanmakta olan bir yola denk gelip
    /// kaybolmasın diye hazır olan **her** yoldan (mevcut, önceki, sonraki) ayrı ayrı
    /// gönderilir. Hiçbiri ulaşmazsa karşı taraf boşta kalma süresiyle kapanır.
    pub fn close(&mut self, now_ms: u64) {
        if self.closed {
            return;
        }
        self.flush(now_ms);
        let mut states: Vec<&mut StepState> = vec![&mut self.current];
        states.extend(self.next.as_mut());
        states.extend(self.previous.as_mut().map(|(p, _)| p));
        for st in states {
            if st.local_port.is_none() {
                continue;
            }
            if let Ok(packet) = st.sealer.seal(&[Frame::Close { reason: 0 }]) {
                self.outputs.push_back(Output::Transmit {
                    step: st.step,
                    to: st.peer_addr,
                    packet,
                });
            }
        }
        self.close_with(CloseReason::Local);
    }

    /// Ağ katmanı `step`'in yolunun koptuğunu bildirdi (ör. TCP bağlantısı kapandı).
    /// O yol artık gönderim için kullanılmaz; varsa diğer hazır yola geçilir.
    pub fn on_path_lost(&mut self, step: u64) {
        if let Some(s) = self.state_mut(step) {
            s.local_port = None;
        }
    }

    /// `step`'in soketine `from`'dan gelen paket.
    pub fn handle_packet(&mut self, step: u64, from: SocketAddr, packet: &[u8], now_ms: u64) {
        if self.closed {
            return;
        }
        let Some(state) = self.state_mut(step) else {
            return;
        };
        let Ok(opened) = state.opener.open(packet) else {
            // §8.3: sessizce at.
            return;
        };
        // Peer-reflexive: karşı tarafın bu adımdaki gerçek adresi.
        if state.peer_addr != from {
            state.peer_addr = from;
        }
        self.last_recv_ms = now_ms;
        if self.silent {
            self.silent = false;
            self.outputs.push_back(Output::PeerSilent(false));
        }

        for frame in opened.frames {
            match frame {
                Frame::Msg {
                    channel,
                    seq,
                    frag_idx,
                    frag_cnt,
                    data,
                } => {
                    if self
                        .arq_rx
                        .on_msg(channel, seq, frag_idx, frag_cnt, data, now_ms)
                        .is_err()
                    {
                        self.close_with(CloseReason::ProtocolError);
                        return;
                    }
                }
                Frame::Ack {
                    cumulative,
                    largest,
                    delay_ms,
                    bitmap,
                } => self
                    .arq_tx
                    .on_ack(cumulative, largest, delay_ms, bitmap, now_ms),
                Frame::Ping { .. } if self.pending_control.len() >= MAX_PENDING_CONTROL => {}
                Frame::Ping { id, t_send } => self.pending_control.push(Frame::Pong {
                    id,
                    t_echo: t_send,
                    t_recv: now_ms,
                    t_send: 0, // gönderirken doldurulur
                }),
                Frame::Pong {
                    t_echo,
                    t_recv,
                    t_send,
                    ..
                } => {
                    self.monitor.on_pong_received();
                    let a = t_recv as i128 - t_echo as i128;
                    let b = t_send as i128 - now_ms as i128;
                    self.clock_offset_ms = Some(((a + b) / 2) as i64);
                }
                Frame::Probe(c) => self.pending_control.push(Frame::ProbeAck(c)),
                Frame::Close { .. } => {
                    self.close_with(CloseReason::Remote);
                    return;
                }
                Frame::ProbeAck(_) | Frame::Datagram(_) | Frame::Padding(_) => {}
            }
        }
        for (channel, data) in self.arq_rx.take_delivered() {
            if channel != CHANNEL_CONTROL {
                self.outputs.push_back(Output::Message { channel, data });
                continue;
            }
            match ControlMsg::decode(&data) {
                Ok(ControlMsg::PathStats(stats)) => {
                    self.peer_stats = Some(stats);
                    self.monitor.on_peer_stats(stats);
                }
                Ok(ControlMsg::HopAnnounce { step, proto, .. }) => {
                    self.on_hop_announce(step, proto);
                }
                Ok(other) => self.outputs.push_back(Output::Control(other)),
                // İleriye uyumluluk: bilinmeyen kontrol mesajı yok sayılır.
                Err(ControlError::UnknownType(_)) => {}
                Err(_) => {
                    self.close_with(CloseReason::ProtocolError);
                    return;
                }
            }
        }
        self.flush(now_ms);
    }

    /// Zamanlayıcı tetiklendi (ya da herhangi bir anda çağrılabilir).
    pub fn handle_timeout(&mut self, now_ms: u64) {
        if self.closed {
            return;
        }
        // Eski adımın tolerans süresi doldu mu?
        if let Some((prev, close_at)) = &self.previous {
            if now_ms >= *close_at {
                let step = prev.step;
                self.previous = None;
                self.outputs.push_back(Output::CloseSocket { step });
            }
        }

        // AUTO müzakeresinin süresi doldu mu? (§11.1: iki taraf da UDP'ye düşer)
        if self.negotiation.is_some_and(|n| now_ms >= n.deadline()) {
            self.decide_next(Transport::Udp);
        }

        let target = self.step_at(now_ms);
        if target > self.current.step {
            // Normalde target = current + 1; uyku/askı sonrası birden fazla adım atlanabilir.
            if self.next.as_ref().map(|n| n.step) != Some(target) && !self.prepare(target, now_ms) {
                return;
            }
            if self.negotiation.is_some() {
                // Karar sınıra kadar çıkmadı (olmamalı; süreler sınırdan önce dolar).
                self.decide_next(Transport::Udp);
            }
            self.switch(now_ms);
        } else if self.next.is_none()
            && now_ms + u64::from(self.params.lead_ms()) >= self.start_of(self.current.step + 1)
            && !self.prepare(self.current.step + 1, now_ms)
        {
            return;
        }

        // Canlılık.
        let quiet = now_ms.saturating_sub(self.last_recv_ms);
        if quiet >= self.idle_timeout_ms() {
            self.close_with(CloseReason::IdleTimeout);
            return;
        }
        if !self.silent && quiet >= SILENT_AFTER_HEARTBEATS * u64::from(self.params.heartbeat_ms) {
            self.silent = true;
            self.outputs.push_back(Output::PeerSilent(true));
        }
        // Heartbeat sadece yol hazırken ve kuyrukta bekleyen bir PING yokken.
        if self.can_send()
            && !self
                .pending_control
                .iter()
                .any(|f| matches!(f, Frame::Ping { .. }))
            && now_ms.saturating_sub(self.last_sent_ms) >= u64::from(self.params.heartbeat_ms)
        {
            self.pending_control.push(Frame::Ping {
                id: self.next_ping_id,
                t_send: now_ms,
            });
            self.monitor.on_ping_sent();
            self.next_ping_id = self.next_ping_id.wrapping_add(1);
        }
        self.flush(now_ms);
    }

    /// Bir sonraki adımı hazırlar: anahtarlar, taşıma kararı (AUTO'da müzakere) ve
    /// karar verilince yol isteği. Başarısızsa oturum kapanır.
    fn prepare(&mut self, step: u64, now_ms: u64) -> bool {
        if let Some(n) = self.next.take() {
            // Atlanan bir adım için hazırlanmıştı (yol henüz istenmediyse kapatma zararsız).
            self.outputs.push_back(Output::CloseSocket { step: n.step });
        }
        self.negotiation = None;
        if self.chain.advance_to(step).is_err() {
            self.close_with(CloseReason::Expired);
            return false;
        }
        let keys = self.chain.keys();
        self.next = Some(StepState::new(
            &keys,
            self.local,
            &self.params,
            self.peer_ip,
            Transport::Udp,
        ));
        match self.params.mode {
            Mode::Udp => self.decide_next(Transport::Udp),
            Mode::Tcp => self.decide_next(Transport::Tcp),
            Mode::Auto => {
                let start = self.start_of(step);
                let lead = u64::from(self.params.lead_ms());
                let follower_deadline = start.saturating_sub(lead / 2);
                if now_ms >= follower_deadline {
                    // Müzakere için zaman yok (adım 0, uyku sonrası atlama).
                    self.decide_next(Transport::Udp);
                } else if leader(keys.ports()) == self.local {
                    let state = self.monitor.state(self.arq_tx.rtt().srtt_ms());
                    let proposed = auto::decide(proto_roll(keys.ports()), state, self.tcp_allowed);
                    self.send_announce(step, proposed);
                    if proposed == Transport::Udp {
                        // UDP'de uyuşmazlık riski yok: takipçi ya UDP'yi alır ya da süre
                        // aşımında zaten UDP'ye düşer.
                        self.decide_next(Transport::Udp);
                    } else {
                        self.negotiation = Some(Negotiation::LeaderWaiting {
                            proposed,
                            deadline: start.saturating_sub(lead / 4),
                        });
                    }
                } else {
                    self.negotiation = Some(Negotiation::FollowerWaiting {
                        deadline: follower_deadline,
                    });
                }
            }
        }
        true
    }

    /// `next` adımının taşımasını kesinleştirir ve yolunu ister.
    fn decide_next(&mut self, transport: Transport) {
        self.negotiation = None;
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.transport = transport;
        let step = next.step;
        self.request_bind(step, transport);
    }

    fn send_announce(&mut self, step: u64, proto: Transport) {
        let msg = ControlMsg::HopAnnounce {
            step,
            candidates: Vec::new(),
            proto,
            config_id: 0,
        };
        if let Ok(bytes) = msg.encode() {
            // Gönderilemezse süre aşımında UDP'ye düşülür.
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
    }

    /// Karşıdan gelen HOP_ANNOUNCE (§11.1).
    fn on_hop_announce(&mut self, step: u64, proto: Transport) {
        if self.next.as_ref().map(|n| n.step) != Some(step) {
            return; // eski ya da beklenmeyen adım
        }
        match self.negotiation {
            Some(Negotiation::FollowerWaiting { .. }) => {
                let chosen = if proto == Transport::Tcp && !self.tcp_allowed {
                    Transport::Udp
                } else {
                    proto
                };
                self.send_announce(step, chosen);
                self.decide_next(chosen);
            }
            Some(Negotiation::LeaderWaiting { proposed, .. }) => {
                let chosen = if proto == proposed {
                    proposed
                } else {
                    Transport::Udp
                };
                self.decide_next(chosen);
            }
            None => {}
        }
    }

    fn switch(&mut self, now_ms: u64) {
        let Some(next) = self.next.take() else {
            return;
        };
        if let Some((old, _)) = self.previous.take() {
            self.outputs
                .push_back(Output::CloseSocket { step: old.step });
        }
        let new_start = self.start_of(next.step);
        let old = std::mem::replace(&mut self.current, next);
        self.previous = Some((old, new_start.max(now_ms) + u64::from(GRACE_MS)));
        // Onaylanmamış her şey yeni yoldan hemen gitsin (§9).
        self.arq_tx.on_path_change();
        // Biten adımın ölçümünü karşı tarafa bildir (§11.2).
        let finished = self.previous.as_ref().map_or(0, |(p, _)| p.step);
        let srtt = self.arq_tx.rtt().srtt_ms();
        let stats = self
            .monitor
            .finish_step(finished, self.arq_tx.take_stats(), srtt);
        if let Ok(bytes) = ControlMsg::PathStats(stats).encode() {
            // Kuyruk doluysa bu adımın ölçümü atlanır; kritik değil.
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
        self.outputs.push_back(Output::StepStarted {
            step: self.current.step,
            transport: self.current.transport,
            local_port: self.current.local_port,
            peer_port: self.current.peer_addr.port(),
        });
    }

    fn close_with(&mut self, reason: CloseReason) {
        if self.closed {
            return;
        }
        self.closed = true;
        let mut steps = vec![self.current.step];
        steps.extend(self.next.as_ref().map(|n| n.step));
        steps.extend(self.previous.as_ref().map(|(p, _)| p.step));
        for step in steps {
            self.outputs.push_back(Output::CloseSocket { step });
        }
        self.outputs.push_back(Output::Closed(reason));
    }

    /// Bekleyen ACK/kontrol/veri frame'lerini paketleyip mevcut adımın soketinden gönderir.
    /// Gönderim için kullanılacak yol: mevcut adımınki hazırsa o; değilse ("geç hop",
    /// §10.2) tolerans süresi içindeki önceki adımınki. `None`: hiçbir yol hazır değil.
    fn send_state(&mut self) -> Option<&mut StepState> {
        if self.current.local_port.is_some() {
            return Some(&mut self.current);
        }
        self.previous
            .as_mut()
            .map(|(p, _)| p)
            .filter(|p| p.local_port.is_some())
    }

    fn can_send(&self) -> bool {
        self.current.local_port.is_some()
            || self
                .previous
                .as_ref()
                .is_some_and(|(p, _)| p.local_port.is_some())
    }

    fn flush(&mut self, now_ms: u64) {
        if !self.can_send() {
            // Hiçbir yol hazır değil; hazır olunca sürücü handle_timeout çağırır.
            return;
        }
        loop {
            let mut frames = Vec::new();
            let mut budget = MAX_PLAINTEXT_LEN;
            if let Some(ack) = self.arq_rx.poll_ack(now_ms) {
                budget -= ACK_LEN;
                frames.push(ack);
            }
            // Sığmayan kontrol frame'leri bir sonraki pakete kalır.
            while self
                .pending_control
                .last()
                .is_some_and(|f| f.encoded_len() <= budget)
            {
                let Some(f) = self.pending_control.pop() else {
                    break;
                };
                let f = match f {
                    Frame::Pong {
                        id, t_echo, t_recv, ..
                    } => Frame::Pong {
                        id,
                        t_echo,
                        t_recv,
                        t_send: now_ms,
                    },
                    other => other,
                };
                budget -= f.encoded_len();
                frames.push(f);
            }
            let data = self.arq_tx.poll_frames(now_ms, budget);
            let more = !data.is_empty();
            frames.extend(data);
            if frames.is_empty() {
                break;
            }
            let Some(path) = self.send_state() else {
                return;
            };
            let (step, to) = (path.step, path.peer_addr);
            match path.sealer.seal(&frames) {
                Ok(packet) => {
                    self.outputs
                        .push_back(Output::Transmit { step, to, packet });
                    self.last_sent_ms = now_ms;
                }
                Err(_) => {
                    self.close_with(CloseReason::Expired);
                    return;
                }
            }
            if !more {
                break;
            }
        }
    }

    // ---------- Çıktılar ----------

    pub fn poll_output(&mut self) -> Option<Output> {
        self.outputs.pop_front()
    }

    /// Bir sonraki `handle_timeout` çağrısının yapılması gereken an.
    pub fn poll_timeout(&self) -> Option<u64> {
        if self.closed {
            return None;
        }
        let next_start = self.start_of(self.current.step + 1);
        let mut t = vec![
            if self.next.is_some() {
                next_start
            } else {
                next_start.saturating_sub(u64::from(self.params.lead_ms()))
            },
            self.last_recv_ms + self.idle_timeout_ms(),
        ];
        // Gönderimle ilgili zamanlayıcılar yalnızca yol hazırken anlamlı; aksi halde
        // geçmişte kalan bir an sürücüyü boş döngüye sokar (yol hazır olunca sürücü
        // zaten handle_timeout çağırır).
        let ready = self.can_send();
        if ready {
            t.push(self.last_sent_ms + u64::from(self.params.heartbeat_ms));
            t.extend(self.arq_tx.next_timeout());
        }
        if !self.silent {
            t.push(
                self.last_recv_ms + SILENT_AFTER_HEARTBEATS * u64::from(self.params.heartbeat_ms),
            );
        }
        t.extend(self.previous.as_ref().map(|(_, at)| *at));
        t.extend(self.negotiation.map(|n| n.deadline()));
        if self.arq_tx.has_pending() && ready {
            t.push(0);
        }
        t.into_iter().min()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn status(&self, now_ms: u64) -> Status {
        Status {
            step: self.current.step,
            transport: self.current.transport,
            local_port: self.current.local_port,
            peer_addr: self.current.peer_addr,
            srtt_ms: self.arq_tx.rtt().srtt_ms(),
            clock_offset_ms: self.clock_offset_ms,
            last_recv_ago_ms: now_ms.saturating_sub(self.last_recv_ms),
            unacked: !self.arq_tx.is_idle(),
            peer_stats: self.peer_stats,
            net_state: self.monitor.state(self.arq_tx.rtt().srtt_ms()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SessionParams;
    use std::net::Ipv4Addr;

    const A_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    const B_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

    fn params() -> SessionParams {
        SessionParams {
            interval_ms: 2_000,
            heartbeat_ms: 500,
            start_delay_ms: 500,
            mode: Mode::Udp,
            ..SessionParams::desktop()
        }
    }

    /// İki oturumu bellek içi bir "ağ" ile birbirine bağlayan simülasyon.
    struct Net {
        a: Session,
        b: Session,
        now: u64,
        /// (varış anı, alıcı A mı, adım, kaynak, paket)
        wire: Vec<(u64, bool, u64, SocketAddr, Vec<u8>)>,
        /// Her tarafın açık soketleri: (adım, port)
        a_socks: Vec<(u64, u16)>,
        b_socks: Vec<(u64, u16)>,
        a_msgs: Vec<Vec<u8>>,
        b_msgs: Vec<Vec<u8>>,
        a_steps: Vec<u64>,
        closed: Vec<(bool, CloseReason)>,
        controls: Vec<(bool, ControlMsg)>,
        drop_all: bool,
        /// Tek yön gecikme (ms).
        delay: u64,
        /// (A mı, adım, taşıma)
        transports: Vec<(bool, u64, Transport)>,
    }

    impl Net {
        fn new() -> Self {
            Self::with(params(), false, 5)
        }

        fn with(p: SessionParams, tcp_allowed: bool, delay: u64) -> Self {
            let secret = SessionSecret::from_bytes([42; 32]);
            let mut a = Session::new(&secret, PeerIndex::A, p, B_IP, 500, 0);
            let mut b = Session::new(&secret, PeerIndex::B, p, A_IP, 500, 0);
            a.set_tcp_allowed(tcp_allowed);
            b.set_tcp_allowed(tcp_allowed);
            let mut n = Self {
                a,
                b,
                now: 0,
                wire: Vec::new(),
                a_socks: Vec::new(),
                b_socks: Vec::new(),
                a_msgs: Vec::new(),
                b_msgs: Vec::new(),
                a_steps: Vec::new(),
                closed: Vec::new(),
                controls: Vec::new(),
                drop_all: false,
                delay,
                transports: Vec::new(),
            };
            n.pump();
            n
        }

        fn pump(&mut self) {
            for is_a in [true, false] {
                loop {
                    let s = if is_a { &mut self.a } else { &mut self.b };
                    let Some(out) = s.poll_output() else { break };
                    let socks = if is_a {
                        &mut self.a_socks
                    } else {
                        &mut self.b_socks
                    };
                    match out {
                        Output::Bind {
                            step, candidates, ..
                        } => {
                            socks.push((step, candidates[0]));
                            let s = if is_a { &mut self.a } else { &mut self.b };
                            s.on_bound(step, candidates[0]);
                        }
                        Output::CloseSocket { step } => socks.retain(|(st, _)| *st != step),
                        Output::Transmit { step, to, packet } => {
                            let from_ip = if is_a { A_IP } else { B_IP };
                            let from_port = socks.iter().find(|(s, _)| *s == step).unwrap().1;
                            if !self.drop_all {
                                // Alıcı, hedef portu dinleyen soketin adımına teslim eder.
                                self.wire.push((
                                    self.now + self.delay,
                                    !is_a,
                                    u64::from(to.port()),
                                    SocketAddr::new(from_ip, from_port),
                                    packet,
                                ));
                            }
                        }
                        Output::Message { data, .. } => {
                            if is_a {
                                self.a_msgs.push(data)
                            } else {
                                self.b_msgs.push(data)
                            }
                        }
                        Output::StepStarted {
                            step, transport, ..
                        } => {
                            self.transports.push((is_a, step, transport));
                            if is_a {
                                self.a_steps.push(step)
                            }
                        }
                        Output::PeerSilent(_) => {}
                        Output::Closed(r) => self.closed.push((is_a, r)),
                        Output::Control(m) => self.controls.push((is_a, m)),
                    }
                }
            }
        }

        fn run_until(&mut self, end: u64) {
            while self.now < end {
                self.now += 5;
                let now = self.now;
                let (due, rest): (Vec<_>, Vec<_>) =
                    self.wire.drain(..).partition(|(t, ..)| *t <= now);
                self.wire = rest;
                for (_, to_a, port, from, packet) in due {
                    let socks = if to_a { &self.a_socks } else { &self.b_socks };
                    // Port'u dinleyen soket yoksa paket kaybolur.
                    if let Some((step, _)) = socks.iter().find(|(_, p)| u64::from(*p) == port) {
                        let s = if to_a { &mut self.a } else { &mut self.b };
                        s.handle_packet(*step, from, &packet, now);
                    }
                }
                for s in [&mut self.a, &mut self.b] {
                    if s.poll_timeout().is_some_and(|t| t <= now) {
                        s.handle_timeout(now);
                    }
                }
                self.pump();
            }
        }
    }

    #[test]
    fn messages_flow_across_hops() {
        let mut n = Net::new();
        n.run_until(600);
        n.a.send_message(CHANNEL_CHAT, b"merhaba", n.now).unwrap();
        n.pump();
        n.run_until(1_000);
        assert_eq!(n.b_msgs, vec![b"merhaba".to_vec()]);

        // Birkaç hop sonra iki yönde de çalışıyor.
        n.run_until(7_000);
        assert!(n.a_steps.len() >= 3, "adımlar: {:?}", n.a_steps);
        n.b.send_message(CHANNEL_CHAT, b"selam", n.now).unwrap();
        n.pump();
        n.run_until(7_500);
        assert_eq!(n.a_msgs, vec![b"selam".to_vec()]);
        assert!(n.closed.is_empty());
        // Aynı anda en fazla üç soket açık: önceki (G süresince), mevcut, sonraki (L önceden).
        assert!(n.a_socks.len() <= 3, "{:?}", n.a_socks);
    }

    #[test]
    fn message_sent_right_before_hop_survives() {
        let mut n = Net::new();
        // Adım 1, 2500 ms'de başlıyor; tam sınırdan hemen önce gönder.
        n.run_until(2_495);
        n.a.send_message(CHANNEL_CHAT, b"sinirda", n.now).unwrap();
        n.pump();
        n.run_until(3_500);
        assert_eq!(n.b_msgs, vec![b"sinirda".to_vec()]);
    }

    #[test]
    fn ports_change_every_step() {
        let mut n = Net::new();
        let mut seen = Vec::new();
        for end in [1_000, 3_000, 5_000, 7_000] {
            n.run_until(end);
            seen.push(n.a.status(n.now).local_port.unwrap());
        }
        seen.dedup();
        assert!(seen.len() >= 3, "portlar: {seen:?}");
    }

    #[test]
    fn silence_and_idle_timeout() {
        let mut n = Net::new();
        n.run_until(1_000);
        n.drop_all = true;
        n.run_until(1_000 + 3 * 500 + 100);
        n.run_until(1_000 + MIN_IDLE_TIMEOUT_MS + 100);
        assert!(n.closed.contains(&(true, CloseReason::IdleTimeout)));
    }

    #[test]
    fn close_reaches_peer() {
        let mut n = Net::new();
        n.run_until(1_000);
        n.a.close(n.now);
        n.pump();
        n.run_until(1_100);
        assert!(n.closed.contains(&(true, CloseReason::Local)));
        assert!(n.closed.contains(&(false, CloseReason::Remote)));
    }

    #[test]
    fn path_stats_exchanged_every_step() {
        let mut n = Net::new();
        n.run_until(1_000);
        n.a.send_message(CHANNEL_CHAT, b"olcum icin", n.now)
            .unwrap();
        n.pump();
        n.run_until(5_000);
        let a =
            n.a.status(n.now)
                .peer_stats
                .expect("A, B'nin ölçümünü almadı");
        let b =
            n.b.status(n.now)
                .peer_stats
                .expect("B, A'nın ölçümünü almadı");
        // 5000 ms'de adım 2; son biten adım 1.
        assert_eq!((a.step, b.step), (1, 1));
        assert_eq!(a.loss_permille, 0);
        // Mesajlar sohbet kanalına sızmadı.
        assert!(n.a_msgs.is_empty());
        assert_eq!(n.b_msgs, vec![b"olcum icin".to_vec()]);
    }

    #[test]
    fn other_control_messages_surface_as_output() {
        let mut n = Net::new();
        n.run_until(600);
        let msg = ControlMsg::ConfigAccept {
            config_id: 1,
            accepted: true,
            reason: 0,
        };
        n.a.send_control(&msg, n.now).unwrap();
        n.pump();
        n.run_until(800);
        assert_eq!(n.controls, vec![(false, msg)]);
    }

    #[test]
    fn unknown_control_type_ignored_but_malformed_closes() {
        let mut n = Net::new();
        n.run_until(600);
        n.a.send_message(CHANNEL_CONTROL, &[0x7f, 1, 2, 3], n.now)
            .unwrap();
        n.pump();
        n.run_until(800);
        assert!(n.closed.is_empty());

        // Bilinen tip ama bozuk (kesik PATH_STATS) → protokol hatası.
        n.a.send_message(CHANNEL_CONTROL, &[0x02, 0, 0], n.now)
            .unwrap();
        n.pump();
        n.run_until(1_000);
        assert!(n.closed.contains(&(false, CloseReason::ProtocolError)));
    }

    /// TCP modunda her adımda tam olarak bir taraf dinler, diğeri onun portlarına bağlanır.
    #[test]
    fn tcp_roles_follow_step_leader() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let tcp = SessionParams {
            mode: Mode::Tcp,
            ..params()
        };
        let mut a = Session::new(&secret, PeerIndex::A, tcp, B_IP, 500, 0);
        let mut b = Session::new(&secret, PeerIndex::B, tcp, A_IP, 500, 0);
        let mut binds: Vec<(bool, u64, [u16; 4], PathKind)> = Vec::new();
        for now in (0..12_000).step_by(50) {
            for (is_a, s) in [(true, &mut a), (false, &mut b)] {
                s.handle_timeout(now);
                while let Some(o) = s.poll_output() {
                    if let Output::Bind {
                        step,
                        candidates,
                        path,
                    } = o
                    {
                        s.on_bound(step, candidates[0]);
                        binds.push((is_a, step, candidates, path));
                    }
                }
            }
        }
        let mut leaders = Vec::new();
        for step in 0..5u64 {
            let a_bind = binds.iter().find(|x| x.0 && x.1 == step).unwrap();
            let b_bind = binds.iter().find(|x| !x.0 && x.1 == step).unwrap();
            let (listener, dialer) = match (a_bind.3, b_bind.3) {
                (PathKind::TcpListen, PathKind::TcpConnect { .. }) => (a_bind, b_bind),
                (PathKind::TcpConnect { .. }, PathKind::TcpListen) => (b_bind, a_bind),
                other => panic!("adım {step}: beklenmeyen roller {other:?}"),
            };
            let PathKind::TcpConnect { peers } = dialer.3 else {
                unreachable!()
            };
            // Bağlanan, dinleyenin aday portlarını ve IP'sini hedefliyor.
            let listener_ip = if listener.0 { A_IP } else { B_IP };
            for (peer, cand) in peers.iter().zip(listener.2) {
                assert_eq!(*peer, SocketAddr::new(listener_ip, cand));
            }
            leaders.push(listener.0);
        }
        // Lider PRF'ten geldiği için dinleyen taraf sabit değil, adımdan adıma değişiyor.
        assert!(
            leaders.contains(&true) && leaders.contains(&false),
            "{leaders:?}"
        );
        assert_eq!(a.status(0).transport, Transport::Tcp);
    }

    /// Yol uzun süre hazır olmazsa (ör. TCP bağlantısı gecikir) zamanlayıcı geçmişte
    /// kalıp boş döngüye girmemeli, kuyruk şişmemeli; yol hazır olunca normal gönderim.
    #[test]
    fn unready_path_does_not_spin_or_queue_pings() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        let mut step0 = None;
        while let Some(o) = a.poll_output() {
            if let Output::Bind {
                step, candidates, ..
            } = o
            {
                step0 = Some((step, candidates[0]));
            }
        }
        a.send_message(CHANNEL_CHAT, b"bekleyen", 0).unwrap();
        // 1,5 sn boyunca sık sık uyandır; yol hiç hazır olmasın.
        for now in (0..1_500).step_by(10) {
            a.handle_timeout(now);
            let next = a.poll_timeout().unwrap();
            assert!(next > now, "boş döngü: now={now}, timeout={next}");
            while a.poll_output().is_some() {}
        }
        assert!(
            a.pending_control.len() <= 1,
            "{:?}",
            a.pending_control.len()
        );

        // Yol hazır: bekleyen mesaj ve tek bir heartbeat gider.
        let (step, port) = step0.unwrap();
        a.on_bound(step, port);
        a.handle_timeout(1_500);
        let sent = std::iter::from_fn(|| a.poll_output())
            .filter(|o| matches!(o, Output::Transmit { .. }))
            .count();
        assert!(sent >= 1);
        assert!(a.pending_control.is_empty());
    }

    /// Yeni adımın yolu sınırda hazır değilse gönderim önceki yoldan sürer (geç hop).
    #[test]
    fn late_hop_keeps_sending_on_previous_path() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        let mut bound_steps = Vec::new();
        let mut drain = |a: &mut Session, bind: bool| {
            let mut tx_steps = Vec::new();
            while let Some(o) = a.poll_output() {
                match o {
                    Output::Bind {
                        step, candidates, ..
                    } if bind => {
                        a.on_bound(step, candidates[0]);
                        bound_steps.push(step);
                    }
                    Output::Transmit { step, .. } => tx_steps.push(step),
                    _ => {}
                }
            }
            tx_steps
        };
        // Adım 0 hazır.
        drain(&mut a, true);
        // Adım 1'in yolu hazırlanıyor ama hiç hazır olmuyor.
        a.handle_timeout(1_000);
        drain(&mut a, false);
        a.handle_timeout(2_600); // adım 1 başladı (500 + 2000)
        drain(&mut a, false);
        a.send_message(CHANNEL_CHAT, b"gec hop", 2_610).unwrap();
        let tx = drain(&mut a, false);
        assert_eq!(a.status(2_610).step, 1);
        assert_eq!(tx, vec![0], "önceki adımın yolundan gönderilmeli");
        // Kapanış da önceki yoldan gider.
        a.close(2_620);
        assert!(drain(&mut a, false).contains(&0));
        assert_eq!(bound_steps, vec![0]);
    }

    #[test]
    fn close_is_sent_on_every_ready_path() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        let mut tx = Vec::new();
        for now in [0, 1_000, 2_600, 2_650] {
            a.handle_timeout(now);
            while let Some(o) = a.poll_output() {
                if let Output::Bind {
                    step, candidates, ..
                } = o
                {
                    a.on_bound(step, candidates[0]);
                }
            }
        }
        // Adım 1 başladı; adım 0 (önceki) ve adım 2 (sonraki) de hazır.
        a.close(2_700);
        while let Some(o) = a.poll_output() {
            if let Output::Transmit { step, .. } = o {
                tx.push(step);
            }
        }
        tx.sort_unstable();
        tx.dedup();
        assert_eq!(tx, vec![0, 1, 2]);
    }

    #[test]
    fn lost_path_falls_back_to_previous() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        for now in [0, 1_000, 2_600] {
            a.handle_timeout(now);
            while let Some(o) = a.poll_output() {
                if let Output::Bind {
                    step, candidates, ..
                } = o
                {
                    a.on_bound(step, candidates[0]);
                }
            }
        }
        assert_eq!(a.status(2_600).step, 1);
        a.on_path_lost(1);
        a.send_message(CHANNEL_CHAT, b"yedek yol", 2_610).unwrap();
        let steps: Vec<u64> = std::iter::from_fn(|| a.poll_output())
            .filter_map(|o| match o {
                Output::Transmit { step, .. } => Some(step),
                _ => None,
            })
            .collect();
        assert_eq!(steps, vec![0]);
    }

    fn auto_params() -> SessionParams {
        SessionParams {
            mode: Mode::Auto,
            ..params()
        }
    }

    fn side(n: &Net, a: bool) -> Vec<(u64, Transport)> {
        n.transports
            .iter()
            .filter(|t| t.0 == a)
            .map(|t| (t.1, t.2))
            .collect()
    }

    /// AUTO: her adımda iki taraf aynı taşımayı kullanır; hem TCP hem UDP adımları olur.
    #[test]
    fn auto_both_sides_agree_every_step() {
        let mut n = Net::with(auto_params(), true, 5);
        for i in 0..14u64 {
            n.run_until(1_000 + i * 2_000);
            n.a.send_message(CHANNEL_CHAT, format!("m{i}").as_bytes(), n.now)
                .unwrap();
            n.pump();
        }
        n.run_until(30_000);
        let (a, b) = (side(&n, true), side(&n, false));
        assert!(a.len() >= 12, "{a:?}");
        assert_eq!(a, b, "taraflar farklı taşıma seçti");
        assert!(a.iter().any(|(_, t)| *t == Transport::Tcp), "{a:?}");
        assert!(a.iter().any(|(_, t)| *t == Transport::Udp), "{a:?}");
        assert_eq!(n.b_msgs.len(), 14);
        assert!(n.closed.is_empty());
    }

    /// İletişim yokken müzakere süre aşımına uğrar: iki taraf da UDP'ye düşer.
    #[test]
    fn auto_timeout_falls_back_to_udp_on_both_sides() {
        let mut n = Net::with(auto_params(), true, 5);
        // Adım 1'in müzakeresi 500 ms'de başlar; ondan önce bağlantıyı kes.
        n.run_until(300);
        n.drop_all = true;
        n.run_until(12_000);
        let (a, b) = (side(&n, true), side(&n, false));
        assert!(a.len() >= 4);
        assert_eq!(a, b);
        assert!(a.iter().all(|(_, t)| *t == Transport::Udp), "{a:?}");
    }

    #[test]
    fn auto_without_tcp_support_is_always_udp() {
        let mut n = Net::with(auto_params(), false, 5);
        n.run_until(20_000);
        let a = side(&n, true);
        assert!(a.len() >= 8);
        assert!(a.iter().all(|(_, t)| *t == Transport::Udp), "{a:?}");
        assert_eq!(a, side(&n, false));
    }

    /// Yüksek gecikme (RTT ~300 ms) tıkanıklık sayılır; kararlar yine de iki tarafta aynı.
    #[test]
    fn auto_detects_congestion_from_rtt() {
        let mut n = Net::with(auto_params(), true, 150);
        for i in 0..8u64 {
            n.run_until(1_000 + i * 2_000);
            n.a.send_message(CHANNEL_CHAT, b"x", n.now).unwrap();
            n.b.send_message(CHANNEL_CHAT, b"y", n.now).unwrap();
            n.pump();
        }
        n.run_until(18_000);
        assert_eq!(n.a.status(n.now).net_state, NetState::Congested);
        assert_eq!(n.b.status(n.now).net_state, NetState::Congested);
        assert_eq!(side(&n, true), side(&n, false));
    }

    #[test]
    fn forged_packet_ignored() {
        let mut n = Net::new();
        n.run_until(1_000);
        let before = n.b.status(n.now);
        let step = before.step;
        n.b.handle_packet(step, "10.9.9.9:1234".parse().unwrap(), &[0x40; 64], n.now);
        // Sahte paket karşı adresi değiştirmedi, oturum açık.
        assert_eq!(n.b.status(n.now).peer_addr, before.peer_addr);
        assert!(!n.b.is_closed());
    }
}
