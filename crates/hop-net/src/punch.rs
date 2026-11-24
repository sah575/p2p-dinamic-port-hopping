//! Aday toplama ve PROBE ile yol doğrulama — `docs/protocol-v2.md` §10.2, §10.3.
//!
//! Bu sürüm (Faz 2.7) yalnızca **host** adaylarını kullanır: yerel IPv4 (LAN) ve global
//! IPv6. STUN (sunucu-yansımalı) ve TURN (relay) adayları Faz 3'te eklenecek.
//!
//! Her taraf IPv4 ve IPv6 için birer UDP soketi açar; adayları bu soketlerin portlarıdır.
//! Taraflar karşının tüm adaylarına PROBE atar (ilk 1 sn 50 ms, sonra 200 ms arayla) ve
//! doğrulanmış PROBE'lara PROBE_ACK ile cevap verir. Beklenmeyen bir kaynaktan gelen
//! doğrulanmış PROBE'un adresi de not edilir (peer-reflexive).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use hop_core::probe::{is_global_v6, Candidate, ProbeKey, ProbeKind, PROBE_LEN};
use hop_core::schedule::PeerIndex;
use tokio::net::UdpSocket;
use tokio::time::Instant;

/// Bir adayın doğrulanmasından sonra daha öncelikli bir yol için beklenen süre (§10.3).
pub const GRACE: Duration = Duration::from_millis(200);

/// PROBE soketleri (adres ailesi başına bir tane).
pub struct ProbeSockets {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl ProbeSockets {
    /// Her iki aile için rastgele portta soket açar; açılamayan aile atlanır.
    pub async fn bind() -> std::io::Result<Self> {
        let v4 = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok();
        let v6 = bind_v6_only().ok();
        if v4.is_none() && v6.is_none() {
            return Err(std::io::Error::other("PROBE soketi açılamadı"));
        }
        Ok(Self { v4, v6 })
    }

    /// `ips` adreslerinin her biri için, ailesine uygun soketin portuyla host adayı.
    pub fn candidates(&self, ips: &[IpAddr]) -> Vec<Candidate> {
        let port = |s: &Option<UdpSocket>| {
            s.as_ref()
                .and_then(|s| s.local_addr().ok())
                .map(|a| a.port())
        };
        let mut out: Vec<Candidate> = ips
            .iter()
            .filter_map(|ip| {
                let p = match ip {
                    IpAddr::V4(_) => port(&self.v4),
                    IpAddr::V6(_) => port(&self.v6),
                }?;
                Some(Candidate::host(SocketAddr::new(*ip, p)))
            })
            .collect();
        out.sort_by_key(Candidate::priority);
        out.truncate(hop_core::probe::MAX_CANDIDATES);
        out
    }

    /// IPv4 soketi (STUN ile dış adres öğrenmek için).
    pub fn v4(&self) -> Option<&UdpSocket> {
        self.v4.as_ref()
    }

    fn for_addr(&self, addr: &SocketAddr) -> Option<&UdpSocket> {
        match addr {
            SocketAddr::V4(_) => self.v4.as_ref(),
            SocketAddr::V6(_) => self.v6.as_ref(),
        }
    }
}

fn bind_v6_only() -> std::io::Result<UdpSocket> {
    // std'de IPV6_V6ONLY ayarı yok; [::]:0'a bağlanmak çoğu sistemde yalnızca v6 dinler,
    // ama v4'ü ayrı sokette tuttuğumuz için ikisi de olsa sorun değil.
    let s = std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s)
}

/// Bu cihazın yönlendirme tablosuna göre varsayılan çıkış adresleri: yerel IPv4 ve
/// global IPv6 (varsa). UDP `connect` sadece rota seçer; **hiç paket gönderilmez**.
pub fn local_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    let probe = |bind: SocketAddr, target: SocketAddr| -> Option<IpAddr> {
        let s = std::net::UdpSocket::bind(bind).ok()?;
        s.connect(target).ok()?;
        Some(s.local_addr().ok()?.ip())
    };
    // Belgelenmiş genel adresler; yalnızca rota seçimi için.
    if let Some(IpAddr::V4(ip)) = probe(
        (Ipv4Addr::UNSPECIFIED, 0).into(),
        (Ipv4Addr::new(1, 1, 1, 1), 9).into(),
    ) {
        if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
            out.push(IpAddr::V4(ip));
        }
    }
    if let Some(IpAddr::V6(ip)) = probe(
        (Ipv6Addr::UNSPECIFIED, 0).into(),
        (
            "2001:4860:4860::8888"
                .parse::<Ipv6Addr>()
                .expect("sabit adres"),
            9,
        )
            .into(),
    ) {
        if is_global_v6(&ip) {
            out.push(IpAddr::V6(ip));
        }
    }
    out
}

/// PROBE döngüsü.
pub struct Prober<'a> {
    socks: &'a ProbeSockets,
    key: &'a ProbeKey,
    local: PeerIndex,
    remote: Vec<Candidate>,
    /// Gönderdiğimiz challenge → hedef aday.
    sent: HashMap<[u8; 8], SocketAddr>,
    /// ACK ile doğrulanan karşı adaylar (geliş sırasıyla).
    pub acked: Vec<SocketAddr>,
    /// Doğrulanmış PROBE gönderen karşı adresler (peer-reflexive dahil).
    pub heard: Vec<SocketAddr>,
    started: Instant,
    next_send: Instant,
}

impl<'a> Prober<'a> {
    pub fn new(
        socks: &'a ProbeSockets,
        key: &'a ProbeKey,
        local: PeerIndex,
        remote: Vec<Candidate>,
    ) -> Self {
        let now = Instant::now();
        Self {
            socks,
            key,
            local,
            remote,
            sent: HashMap::new(),
            acked: Vec::new(),
            heard: Vec::new(),
            started: now,
            next_send: now,
        }
    }

    /// Doğrulanmış en öncelikli karşı aday.
    pub fn best(&self) -> Option<SocketAddr> {
        self.acked
            .iter()
            .min_by_key(|a| priority_of(&self.remote, a))
            .copied()
    }

    /// `family` ailesinden PROBE'u duyulan ilk karşı adres.
    pub fn heard_in_family(&self, v6: bool) -> Option<SocketAddr> {
        self.heard.iter().find(|a| a.is_ipv6() == v6).copied()
    }

    /// Bir olay işler (PROBE gönderme zamanı ya da gelen paket). `deadline`'a kadar.
    /// Zaman dolarsa `false`.
    pub async fn step(&mut self, deadline: Instant) -> bool {
        let mut b4 = [0u8; 64];
        let mut b6 = [0u8; 64];
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return false,
            _ = tokio::time::sleep_until(self.next_send) => self.send_probes().await,
            r = recv(&self.socks.v4, &mut b4) => if let Some((n, from)) = r { self.on_packet(&b4[..n], from).await },
            r = recv(&self.socks.v6, &mut b6) => if let Some((n, from)) = r { self.on_packet(&b6[..n], from).await },
        }
        true
    }

    async fn send_probes(&mut self) {
        for c in &self.remote {
            let Some(sock) = self.socks.for_addr(&c.addr) else {
                continue;
            };
            let challenge: [u8; 8] = random();
            let pkt = self
                .key
                .seal(ProbeKind::Probe, self.local, challenge, random());
            // Ulaşılamayan aday (ör. IPv6 rotası yok) olağan; sessizce geç.
            if sock.send_to(&pkt, c.addr).await.is_ok() {
                self.sent.insert(challenge, c.addr);
            }
        }
        // Eski challenge'lar birikmesin.
        if self.sent.len() > 256 {
            self.sent.clear();
        }
        let interval = if self.started.elapsed() < Duration::from_secs(1) {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(200)
        };
        self.next_send = Instant::now() + interval;
    }

    async fn on_packet(&mut self, pkt: &[u8], from: SocketAddr) {
        let Some((kind, challenge)) = self.key.open(pkt, self.local) else {
            return; // doğrulanmayan paket sessizce atılır
        };
        match kind {
            ProbeKind::Probe => {
                if !self.heard.contains(&from) {
                    tracing::debug!(%from, "doğrulanmış PROBE");
                    self.heard.push(from);
                }
                if let Some(sock) = self.socks.for_addr(&from) {
                    // Aynı boyda cevap: amplifikasyon yok.
                    let ack = self
                        .key
                        .seal(ProbeKind::Ack, self.local, challenge, random());
                    let _ = sock.send_to(&ack, from).await;
                }
            }
            ProbeKind::Ack => {
                // Yalnızca bizim gönderdiğimiz ve o adrese giden challenge'lar sayılır.
                if self.sent.get(&challenge) == Some(&from) && !self.acked.contains(&from) {
                    tracing::debug!(%from, "yol doğrulandı");
                    self.acked.push(from);
                }
            }
        }
    }
}

fn priority_of(remote: &[Candidate], addr: &SocketAddr) -> u8 {
    remote
        .iter()
        .find(|c| c.addr == *addr)
        .map(Candidate::priority)
        .unwrap_or(3)
}

async fn recv(sock: &Option<UdpSocket>, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    match sock {
        Some(s) => match s.recv_from(buf).await {
            Ok((n, from)) if n == PROBE_LEN => Some((n, from)),
            _ => None,
        },
        None => std::future::pending().await,
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("işletim sisteminin rastgele sayı üreteci");
    b
}
