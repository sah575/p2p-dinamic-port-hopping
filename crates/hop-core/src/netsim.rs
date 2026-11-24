//! Bellekte ağ ve NAT benzetimi (test altyapısı) — `docs/FAZ3-PLAN.md` §6, #49.
//!
//! Gerçek soket yok; root gerekmez, deterministiktir, milisaniyeler içinde çalışır. Sans-io
//! oturumlar ([`crate::session::Session`]) bu "dünya" üzerinden haberleştirilerek her NAT
//! türünde hangi yolun çalıştığı doğrulanır.
//!
//! **NAT modeli** (RFC 4787 terimleri):
//! - Eşleme: [`Mapping::PortPreserving`] (dış port = iç port), [`Mapping::EndpointIndependent`]
//!   (cone), [`Mapping::AddressDependent`], [`Mapping::AddressPortDependent`] (simetrik).
//! - Filtreleme: [`Filtering::EndpointIndependent`] (herkes), [`Filtering::AddressDependent`]
//!   (konuşulan IP), [`Filtering::AddressPortDependent`] (konuşulan IP:port).
//! - Eşleme ve izinler `timeout_ms` boyunca kullanılmazsa kapanır.
//! - Hairpin (NAT'ın kendi dış adresine gönderme) desteklenmez: paket düşer.
//!
//! **Dünya:** hostlar (açık ya da bir NAT arkasında) ve STUN sunucuları (Binding'e gözlenen
//! kaynak adresle cevap verir). Paketler sabit gecikmeyle iletilir.
//!
//! **Relay (Faz 3.7):** TURN'ün davranışını taklit eden basit bir sunucu ([`World::add_relay`]).
//! Tel biçimi TURN değil (o `turn` modülünde ayrıca test edilir), basit bir zarf
//! ([`relay_msg`]); davranış aynı: istemci başına (kaynak adres) bir allocation ve relay portu,
//! izinler **IP** başına, relay portuna izinsiz IP'den gelen düşer, iki relay portu
//! birbirine iletebilir.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};

use crate::stun::{attr, method, Class, Message};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapping {
    PortPreserving,
    EndpointIndependent,
    AddressDependent,
    AddressPortDependent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filtering {
    EndpointIndependent,
    AddressDependent,
    AddressPortDependent,
}

#[derive(Debug, Clone, Copy)]
pub struct NatConfig {
    pub public_ip: IpAddr,
    pub mapping: Mapping,
    pub filtering: Filtering,
    pub timeout_ms: u64,
}

impl NatConfig {
    /// Tipik ev modemi: port koruyan, adrese bağlı filtreleme.
    pub fn home(public_ip: IpAddr) -> Self {
        Self {
            public_ip,
            mapping: Mapping::PortPreserving,
            filtering: Filtering::AddressDependent,
            timeout_ms: 60_000,
        }
    }

    /// Cone: dış port iç porttan farklı ama hedeften bağımsız.
    pub fn cone(public_ip: IpAddr) -> Self {
        Self {
            mapping: Mapping::EndpointIndependent,
            filtering: Filtering::AddressPortDependent,
            ..Self::home(public_ip)
        }
    }

    /// Simetrik (çoğu CGNAT / mobil).
    pub fn symmetric(public_ip: IpAddr) -> Self {
        Self {
            mapping: Mapping::AddressPortDependent,
            filtering: Filtering::AddressPortDependent,
            ..Self::home(public_ip)
        }
    }
}

/// Eşleme anahtarındaki hedef kısmı (eşleme türüne göre).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DestKey {
    Any,
    Ip(IpAddr),
    Addr(SocketAddr),
}

struct Binding {
    port: u16,
    last_used: u64,
}

/// Tek bir NAT cihazı.
pub struct Nat {
    pub cfg: NatConfig,
    /// (iç adres, hedef anahtarı) → dış port
    out: HashMap<(SocketAddr, DestKey), Binding>,
    /// dış port → iç adres
    back: HashMap<u16, SocketAddr>,
    /// dış port → izin verilen uzak taraflar → son kullanım
    permits: HashMap<u16, HashMap<DestKey, u64>>,
    next_port: u16,
}

impl Nat {
    pub fn new(cfg: NatConfig) -> Self {
        Self {
            cfg,
            out: HashMap::new(),
            back: HashMap::new(),
            permits: HashMap::new(),
            next_port: 40_000,
        }
    }

    fn dest_key(kind: Mapping, dst: SocketAddr) -> DestKey {
        match kind {
            Mapping::PortPreserving | Mapping::EndpointIndependent => DestKey::Any,
            Mapping::AddressDependent => DestKey::Ip(dst.ip()),
            Mapping::AddressPortDependent => DestKey::Addr(dst),
        }
    }

    fn permit_key(&self, remote: SocketAddr) -> DestKey {
        match self.cfg.filtering {
            Filtering::EndpointIndependent => DestKey::Any,
            Filtering::AddressDependent => DestKey::Ip(remote.ip()),
            Filtering::AddressPortDependent => DestKey::Addr(remote),
        }
    }

    fn expire(&mut self, now: u64) {
        let t = self.cfg.timeout_ms;
        let dead: Vec<(SocketAddr, DestKey)> = self
            .out
            .iter()
            .filter(|(_, b)| now.saturating_sub(b.last_used) > t)
            .map(|(k, _)| *k)
            .collect();
        for k in dead {
            if let Some(b) = self.out.remove(&k) {
                // Aynı dış port başka bir anahtarla kullanılmıyorsa serbest bırak.
                if !self.out.values().any(|o| o.port == b.port) {
                    self.back.remove(&b.port);
                    self.permits.remove(&b.port);
                }
            }
        }
        for p in self.permits.values_mut() {
            p.retain(|_, last| now.saturating_sub(*last) <= t);
        }
    }

    fn alloc(&mut self, internal: SocketAddr) -> u16 {
        if self.cfg.mapping == Mapping::PortPreserving && !self.back.contains_key(&internal.port())
        {
            return internal.port();
        }
        loop {
            let p = self.next_port;
            self.next_port = self.next_port.checked_add(1).unwrap_or(40_000);
            if !self.back.contains_key(&p) {
                return p;
            }
        }
    }

    /// Dışarı giden paket: kaynak adresi dış adrese çevrilir; dönüş izni açılır.
    pub fn outbound(&mut self, internal: SocketAddr, dst: SocketAddr, now: u64) -> SocketAddr {
        self.expire(now);
        let key = (internal, Self::dest_key(self.cfg.mapping, dst));
        let port = match self.out.get_mut(&key) {
            Some(b) => {
                b.last_used = now;
                b.port
            }
            None => {
                // Port koruyan/cone: aynı iç adresin var olan eşlemesi yeniden kullanılır.
                let port = self.alloc(internal);
                self.out.insert(
                    key,
                    Binding {
                        port,
                        last_used: now,
                    },
                );
                self.back.insert(port, internal);
                port
            }
        };
        let pk = self.permit_key(dst);
        self.permits.entry(port).or_default().insert(pk, now);
        SocketAddr::new(self.cfg.public_ip, port)
    }

    /// İçeri gelen paket: izin varsa iç adres, yoksa `None` (paket düşer).
    pub fn inbound(&mut self, port: u16, from: SocketAddr, now: u64) -> Option<SocketAddr> {
        self.expire(now);
        let internal = *self.back.get(&port)?;
        let pk = self.permit_key(from);
        let allowed = self.permits.get(&port).is_some_and(|p| p.contains_key(&pk));
        allowed.then_some(internal)
    }
}

pub type HostId = usize;

struct Host {
    ip: IpAddr,
    nat: Option<usize>,
}

/// Bir hosta teslim edilen paket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub host: HostId,
    /// Hostun paketi aldığı yerel adres (iç IP + port).
    pub local: SocketAddr,
    /// Hostun gördüğü kaynak (NAT'tan geçmişse dış adres).
    pub from: SocketAddr,
    pub data: Vec<u8>,
}

/// Relay zarfı (yalnızca benzetimde): `op u8 ‖ …`.
pub mod relay_msg {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    pub const ALLOC: u8 = 0;
    pub const SEND: u8 = 1;
    pub const DATA: u8 = 2;
    pub const RELEASE: u8 = 3;

    fn put(v: &mut Vec<u8>, a: SocketAddr) {
        let IpAddr::V4(ip) = a.ip() else {
            panic!("benzetimde yalnızca IPv4");
        };
        v.extend_from_slice(&ip.octets());
        v.extend_from_slice(&a.port().to_be_bytes());
    }

    fn get(b: &[u8]) -> Option<SocketAddr> {
        let o: [u8; 4] = b.get(..4)?.try_into().ok()?;
        let p = u16::from_be_bytes(b.get(4..6)?.try_into().ok()?);
        Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(o)), p))
    }

    /// `op ‖ adres[6] ‖ veri`.
    pub fn encode(op: u8, addr: SocketAddr, data: &[u8]) -> Vec<u8> {
        let mut v = vec![op];
        put(&mut v, addr);
        v.extend_from_slice(data);
        v
    }

    pub fn decode(b: &[u8]) -> Option<(u8, SocketAddr, &[u8])> {
        Some((*b.first()?, get(b.get(1..)?)?, b.get(7..)?))
    }
}

/// Benzetimdeki relay sunucusu.
struct Relay {
    server: SocketAddr,
    next_port: u16,
    /// relay portu → (istemcinin görünen adresi, izinli IP'ler).
    allocs: HashMap<u16, (SocketAddr, Vec<IpAddr>)>,
}

struct InFlight {
    at: u64,
    src: SocketAddr,
    dst: SocketAddr,
    data: Vec<u8>,
}

/// Hostlar, NAT'lar ve STUN sunucularından oluşan dünya.
pub struct World {
    hosts: Vec<Host>,
    pub nats: Vec<Nat>,
    stun: Vec<SocketAddr>,
    wire: VecDeque<InFlight>,
    /// Tek yön gecikme (ms).
    pub latency: u64,
    /// Düşen paket sayısı (filtre, bilinmeyen hedef, hairpin).
    pub dropped: usize,
    relay: Option<Relay>,
}

impl World {
    pub fn new(latency: u64) -> Self {
        Self {
            hosts: Vec::new(),
            nats: Vec::new(),
            stun: Vec::new(),
            wire: VecDeque::new(),
            latency,
            dropped: 0,
            relay: None,
        }
    }

    /// Hostun NAT'ını değiştirir (ağ değişimi: yeni dış IP / tür; eski eşlemeler gider).
    pub fn change_nat(&mut self, h: HostId, cfg: NatConfig) {
        let n = self.hosts[h].nat.expect("NAT arkasında host");
        self.nats[n] = Nat::new(cfg);
    }

    /// Relay sunucusu (`server` adresinde; relay portları aynı IP'de 49160'tan).
    pub fn add_relay(&mut self, server: SocketAddr) {
        self.relay = Some(Relay {
            server,
            next_port: 49160,
            allocs: HashMap::new(),
        });
    }

    /// Açık allocation sayısı.
    pub fn relay_allocations(&self) -> usize {
        self.relay.as_ref().map_or(0, |r| r.allocs.len())
    }

    /// Relay'e giden paket: `true` ise işlendi (ya da düştü).
    fn relay_handle(&mut self, p: &InFlight, now: u64, later: &mut VecDeque<InFlight>) -> bool {
        let Some(r) = self.relay.as_mut() else {
            return false;
        };
        if p.dst.ip() != r.server.ip() {
            return false;
        }
        let at = now + self.latency;
        if p.dst == r.server {
            let Some((op, addr, data)) = relay_msg::decode(&p.data) else {
                self.dropped += 1;
                return true;
            };
            let mine = r
                .allocs
                .iter()
                .find(|(_, (c, _))| *c == p.src)
                .map(|(k, _)| *k);
            match (op, mine) {
                (relay_msg::ALLOC, _) => {
                    let port = mine.unwrap_or_else(|| {
                        let port = r.next_port;
                        r.next_port += 1;
                        r.allocs.insert(port, (p.src, Vec::new()));
                        port
                    });
                    let relayed = SocketAddr::new(r.server.ip(), port);
                    later.push_back(InFlight {
                        at,
                        src: r.server,
                        dst: p.src,
                        data: relay_msg::encode(relay_msg::ALLOC, relayed, &[]),
                    });
                }
                (relay_msg::SEND, Some(port)) => {
                    let perms = &mut r.allocs.get_mut(&port).expect("var").1;
                    if !perms.contains(&addr.ip()) {
                        perms.push(addr.ip());
                    }
                    later.push_back(InFlight {
                        at: now,
                        src: SocketAddr::new(r.server.ip(), port),
                        dst: addr,
                        data: data.to_vec(),
                    });
                }
                (relay_msg::RELEASE, Some(port)) => {
                    r.allocs.remove(&port);
                }
                _ => self.dropped += 1,
            }
            return true;
        }
        // Relay portuna gelen: izinli IP'den ise istemciye zarfla.
        match r.allocs.get(&p.dst.port()) {
            Some((client, perms)) if perms.contains(&p.src.ip()) => {
                later.push_back(InFlight {
                    at,
                    src: r.server,
                    dst: *client,
                    data: relay_msg::encode(relay_msg::DATA, p.src, &p.data),
                });
            }
            _ => self.dropped += 1,
        }
        true
    }

    /// Doğrudan genel IP'ye sahip host.
    pub fn public_host(&mut self, ip: IpAddr) -> HostId {
        self.hosts.push(Host { ip, nat: None });
        self.hosts.len() - 1
    }

    /// Yeni bir NAT arkasında host (`ip`: iç adres).
    pub fn host_behind(&mut self, ip: IpAddr, nat: NatConfig) -> HostId {
        self.nats.push(Nat::new(nat));
        self.hosts.push(Host {
            ip,
            nat: Some(self.nats.len() - 1),
        });
        self.hosts.len() - 1
    }

    #[allow(dead_code)] // oturum testleri (3.4) kullanacak
    pub fn host_ip(&self, h: HostId) -> IpAddr {
        self.hosts[h].ip
    }

    /// Hostun dışarıdan görünen IP'si.
    #[allow(dead_code)] // oturum testleri (3.4) kullanacak
    pub fn public_ip(&self, h: HostId) -> IpAddr {
        match self.hosts[h].nat {
            Some(n) => self.nats[n].cfg.public_ip,
            None => self.hosts[h].ip,
        }
    }

    /// Binding isteklerine gözlenen kaynakla cevap veren STUN sunucusu.
    pub fn add_stun(&mut self, addr: SocketAddr) {
        self.stun.push(addr);
    }

    /// `host`, yerel `port`'undan `dst`'ye gönderir.
    pub fn send(&mut self, host: HostId, port: u16, dst: SocketAddr, data: Vec<u8>, now: u64) {
        let h = &self.hosts[host];
        let internal = SocketAddr::new(h.ip, port);
        let src = match h.nat {
            Some(n) => {
                if dst.ip() == self.nats[n].cfg.public_ip {
                    self.dropped += 1; // hairpin yok
                    return;
                }
                self.nats[n].outbound(internal, dst, now)
            }
            None => internal,
        };
        self.wire.push_back(InFlight {
            at: now + self.latency,
            src,
            dst,
            data,
        });
    }

    /// `now`'a kadar varan paketleri hostlara teslim eder (STUN sunucularına gidenleri burada
    /// cevaplar).
    pub fn poll(&mut self, now: u64) -> Vec<Delivery> {
        let mut out = Vec::new();
        let mut later = VecDeque::new();
        while let Some(p) = self.wire.pop_front() {
            if p.at > now {
                later.push_back(p);
                continue;
            }
            if self.stun.contains(&p.dst) {
                if let Some(resp) = stun_reply(&p.data, p.src) {
                    later.push_back(InFlight {
                        at: now + self.latency,
                        src: p.dst,
                        dst: p.src,
                        data: resp,
                    });
                }
                continue;
            }
            if self.relay_handle(&p, now, &mut later) {
                continue;
            }
            match self.route(p.dst, p.src, now) {
                Some((host, local)) => out.push(Delivery {
                    host,
                    local,
                    from: p.src,
                    data: p.data,
                }),
                None => self.dropped += 1,
            }
        }
        self.wire = later;
        out
    }

    fn route(
        &mut self,
        dst: SocketAddr,
        src: SocketAddr,
        now: u64,
    ) -> Option<(HostId, SocketAddr)> {
        // Açık host.
        if let Some(h) = self
            .hosts
            .iter()
            .position(|h| h.nat.is_none() && h.ip == dst.ip())
        {
            return Some((h, dst));
        }
        // NAT'ın dış adresi.
        let n = self.nats.iter().position(|n| n.cfg.public_ip == dst.ip())?;
        let internal = self.nats[n].inbound(dst.port(), src, now)?;
        let h = self
            .hosts
            .iter()
            .position(|h| h.nat == Some(n) && h.ip == internal.ip())?;
        Some((h, internal))
    }

    #[allow(dead_code)] // oturum testleri (3.4) kullanacak
    pub fn in_flight(&self) -> usize {
        self.wire.len()
    }
}

fn stun_reply(data: &[u8], src: SocketAddr) -> Option<Vec<u8>> {
    let req = Message::decode(data).ok()?;
    if req.class != Class::Request || req.method != method::BINDING {
        return None;
    }
    let mut resp = Message::new(Class::Success, method::BINDING, req.txid);
    resp.add_xor_address(attr::XOR_MAPPED_ADDRESS, src);
    Some(resp.encode(None, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }
    fn sa(i: IpAddr, p: u16) -> SocketAddr {
        SocketAddr::new(i, p)
    }

    const STUN1: u16 = 3478;
    const STUN2: u16 = 3480;

    /// STUN ile bir soketin iki sunucuya göre dış adresleri.
    fn mapped(w: &mut World, h: HostId, port: u16, server_ip: IpAddr) -> Vec<SocketAddr> {
        let mut out = Vec::new();
        for (i, sp) in [STUN1, STUN2].into_iter().enumerate() {
            let t = i as u64 * 100;
            let txid = [i as u8 + 1; 12];
            let req = Message::binding_request(txid).encode(None, false);
            w.send(h, port, sa(server_ip, sp), req, t);
            // İstek sunucuya varır (cevap kuyruğa girer), sonra cevap hosta varır.
            assert!(w.poll(t + 15).is_empty());
            for d in w.poll(t + 40) {
                let m = Message::decode(&d.data).unwrap();
                out.push(m.mapped_address().unwrap());
            }
        }
        out
    }

    fn world_with_stun() -> (World, IpAddr) {
        let mut w = World::new(10);
        let srv = ip(188, 132, 198, 43);
        w.add_stun(sa(srv, STUN1));
        w.add_stun(sa(srv, STUN2));
        (w, srv)
    }

    #[test]
    fn mapping_behaviours_as_seen_by_stun() {
        let pub_ip = ip(95, 10, 172, 157);
        for (cfg, preserved, same) in [
            (NatConfig::home(pub_ip), true, true),
            (NatConfig::cone(pub_ip), false, true),
            (NatConfig::symmetric(pub_ip), false, false),
        ] {
            let (mut w, srv) = world_with_stun();
            let h = w.host_behind(ip(192, 168, 1, 5), cfg);
            let m = mapped(&mut w, h, 5000, srv);
            assert_eq!(m.len(), 2, "{:?}", cfg.mapping);
            assert!(m.iter().all(|a| a.ip() == pub_ip));
            assert_eq!(m[0].port() == 5000, preserved, "{:?}", cfg.mapping);
            assert_eq!(m[0] == m[1], same, "{:?}", cfg.mapping);
        }
        // Açık host: dış adres = yerel adres.
        let (mut w, srv) = world_with_stun();
        let h = w.public_host(ip(203, 0, 113, 9));
        assert_eq!(
            mapped(&mut w, h, 7000, srv),
            vec![sa(ip(203, 0, 113, 9), 7000); 2]
        );
    }

    #[test]
    fn address_dependent_mapping_keeps_port_for_same_ip() {
        let (mut w, srv) = world_with_stun();
        let cfg = NatConfig {
            mapping: Mapping::AddressDependent,
            ..NatConfig::home(ip(95, 10, 172, 157))
        };
        let h = w.host_behind(ip(192, 168, 1, 5), cfg);
        let m = mapped(&mut w, h, 5000, srv);
        // Aynı IP'nin iki portu: tek IP'li sunucu bunu "bağımsız"dan ayıramaz (bilinen sınır).
        assert_eq!(m[0], m[1]);
    }

    #[test]
    fn filtering_rules() {
        let pub_ip = ip(95, 10, 172, 157);
        let peer = ip(203, 0, 113, 9);
        for (filtering, same_ip_other_port, other_ip) in [
            (Filtering::EndpointIndependent, true, true),
            (Filtering::AddressDependent, true, false),
            (Filtering::AddressPortDependent, false, false),
        ] {
            let mut w = World::new(1);
            let h = w.host_behind(
                ip(192, 168, 1, 5),
                NatConfig {
                    filtering,
                    ..NatConfig::home(pub_ip)
                },
            );
            let p = w.public_host(peer);
            let other = w.public_host(ip(198, 51, 100, 7));
            // İçeriden hiç gönderilmeden dışarıdan gelen her şey düşer.
            w.send(p, 9000, sa(pub_ip, 5000), b"erken".to_vec(), 0);
            assert!(w.poll(10).is_empty(), "{filtering:?}");
            // İçeriden peer:9000'e gönderildi; eşleme ve izin açıldı.
            w.send(h, 5000, sa(peer, 9000), b"selam".to_vec(), 20);
            assert_eq!(w.poll(30)[0].from, sa(pub_ip, 5000));
            w.send(p, 9000, sa(pub_ip, 5000), b"a".to_vec(), 40);
            w.send(p, 9001, sa(pub_ip, 5000), b"b".to_vec(), 40);
            w.send(other, 9000, sa(pub_ip, 5000), b"c".to_vec(), 40);
            let got: Vec<Vec<u8>> = w.poll(50).into_iter().map(|d| d.data).collect();
            assert!(got.contains(&b"a".to_vec()), "{filtering:?}");
            assert_eq!(
                got.contains(&b"b".to_vec()),
                same_ip_other_port,
                "{filtering:?}"
            );
            assert_eq!(got.contains(&b"c".to_vec()), other_ip, "{filtering:?}");
        }
    }

    #[test]
    fn simultaneous_send_opens_both_nats() {
        // İki ev NAT'ı (port koruyan, adrese bağlı filtre): karşılıklı gönderimle delik açılır.
        let mut w = World::new(10);
        let (pa, pb) = (ip(95, 10, 172, 157), ip(78, 160, 1, 2));
        let a = w.host_behind(ip(192, 168, 1, 5), NatConfig::home(pa));
        let b = w.host_behind(ip(10, 0, 0, 7), NatConfig::home(pb));
        // A'nın ilk paketi B'nin NAT'ında düşer: vardığında B henüz A'ya göndermemiş.
        w.send(a, 5000, sa(pb, 6000), b"a1".to_vec(), 0);
        assert!(w.poll(12).is_empty());
        assert_eq!(w.dropped, 1);
        // B gönderince A'nın NAT'ı geçirir (A, B'ye zaten göndermişti).
        w.send(b, 6000, sa(pa, 5000), b"b1".to_vec(), 15);
        let first = w.poll(30);
        assert_eq!((first[0].host, first[0].data.as_slice()), (a, &b"b1"[..]));
        // Artık iki yön açık.
        w.send(a, 5000, sa(pb, 6000), b"a2".to_vec(), 35);
        let second = w.poll(50);
        assert_eq!((second[0].host, second[0].from), (b, sa(pa, 5000)));
        assert_eq!(second[0].local, sa(ip(10, 0, 0, 7), 6000));
    }

    #[test]
    fn mappings_expire_and_hairpin_drops() {
        let mut w = World::new(1);
        let pub_ip = ip(95, 10, 172, 157);
        let h = w.host_behind(
            ip(192, 168, 1, 5),
            NatConfig {
                timeout_ms: 1_000,
                ..NatConfig::cone(pub_ip)
            },
        );
        let p = w.public_host(ip(203, 0, 113, 9));
        w.send(h, 5000, sa(ip(203, 0, 113, 9), 9000), vec![1], 0);
        let ext = w.poll(5)[0].from;
        // Süre dolmadan dönüş geçer; dolunca eşleme kapanır, yeni gönderim yeni port alır.
        w.send(p, 9000, ext, vec![2], 500);
        assert_eq!(w.poll(505).len(), 1);
        w.send(p, 9000, ext, vec![3], 3_000);
        assert!(w.poll(3_005).is_empty());
        w.send(h, 5000, sa(ip(203, 0, 113, 9), 9000), vec![4], 3_010);
        assert_ne!(w.poll(3_015)[0].from, ext, "yeni eşleme");
        // Kendi dış adresine gönderme düşer.
        let before = w.dropped;
        w.send(h, 5000, ext, vec![5], 3_020);
        assert_eq!(w.dropped, before + 1);
    }
}
