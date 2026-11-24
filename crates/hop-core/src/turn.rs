//! TURN istemcisi (RFC 8656) — sans-io. `docs/protocol-v2.md` §10.5, `docs/FAZ3-PLAN.md` §3.5.
//!
//! Tek bir allocation'ı yönetir: kimlik doğrulama (uzun süreli, coturn REST kimlik bilgisi),
//! izinler, kanallar, yenileme ve kapatma. Soket yok: sunucuya gidecek paketler
//! [`TurnClient::poll_transmit`] ile alınır, sunucudan gelenler [`TurnClient::handle_packet`]'e
//! verilir; olaylar [`TurnClient::poll_event`] ile okunur.
//!
//! - **Kimlik:** ilk istek kimliksiz; 401 ile gelen REALM/NONCE ile `MESSAGE-INTEGRITY`
//!   eklenerek yeniden. 438 (eski nonce) → yeni nonce ile yeniden.
//! - **Veri:** kanal bağlıysa ChannelData (4 bayt başlık), değilse Send/Data göstergesi.
//!   ChannelData'nın ilk baytı `0x40–0x7F` (hop paketiyle aynı aralık): sürücü sunucudan gelen
//!   paketleri kaynak adrese göre bu istemciye verir.
//! - **Süreler:** allocation ömrü dolmadan (1 dk kala), izinler 4 dk'da (ömür 5 dk), kanallar
//!   9 dk'da (ömür 10 dk) yenilenir. Cevapsız istekler 500 ms'den katlanarak 4 kez denenir.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};

use crate::stun::{attr, long_term_key, method, verify_integrity, Class, Message, TxId};
use crate::wire::random_bytes;

/// UDP (REQUESTED-TRANSPORT).
const TRANSPORT_UDP: u8 = 17;
const RTO_MS: u64 = 500;
const MAX_TRIES: u32 = 4;
const PERMISSION_REFRESH_MS: u64 = 4 * 60_000;
const CHANNEL_REFRESH_MS: u64 = 9 * 60_000;
/// Allocation ömrünün bitmesine bu kadar kala yenilenir.
const ALLOC_REFRESH_MARGIN_MS: u64 = 60_000;
pub const CHANNEL_MIN: u16 = 0x4000;
pub const CHANNEL_MAX: u16 = 0x7FFF;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEvent {
    /// Allocation hazır: relay adresi (karşıya aday olarak verilir) ve sunucunun gördüğü
    /// dış adresimiz.
    Allocated {
        relayed: SocketAddr,
        mapped: Option<SocketAddr>,
    },
    PermissionCreated(IpAddr),
    ChannelBound(SocketAddr),
    /// Allocation kalıcı olarak başarısız (kimlik reddi, kota, cevapsız sunucu…).
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Req {
    Allocate,
    Refresh { lifetime: u32 },
    Permission(IpAddr),
    Channel(SocketAddr, u16),
}

struct Pending {
    req: Req,
    packet: Vec<u8>,
    sent_ms: u64,
    tries: u32,
    /// 401/438 sonrası bir kez yeniden kimlikle denendi mi.
    reauth: bool,
}

struct Channel {
    number: u16,
    bound: bool,
    refresh_at: u64,
}

pub struct TurnClient {
    server: SocketAddr,
    username: String,
    password: String,
    realm: Option<String>,
    nonce: Option<Vec<u8>>,
    key: Option<[u8; 16]>,
    relayed: Option<SocketAddr>,
    mapped: Option<SocketAddr>,
    alloc_refresh_at: Option<u64>,
    permissions: HashMap<IpAddr, u64>,
    channels: HashMap<SocketAddr, Channel>,
    next_channel: u16,
    pending: HashMap<TxId, Pending>,
    transmit: VecDeque<Vec<u8>>,
    events: VecDeque<TurnEvent>,
    failed: bool,
    released: bool,
}

impl TurnClient {
    pub fn new(server: SocketAddr, username: &str, password: &str) -> Self {
        Self {
            server,
            username: username.to_string(),
            password: password.to_string(),
            realm: None,
            nonce: None,
            key: None,
            relayed: None,
            mapped: None,
            alloc_refresh_at: None,
            permissions: HashMap::new(),
            channels: HashMap::new(),
            next_channel: CHANNEL_MIN,
            pending: HashMap::new(),
            transmit: VecDeque::new(),
            events: VecDeque::new(),
            failed: false,
            released: false,
        }
    }

    pub fn server(&self) -> SocketAddr {
        self.server
    }

    pub fn relayed(&self) -> Option<SocketAddr> {
        self.relayed
    }

    /// Yeni (süreli) kimlik bilgisi: bir sonraki istekten itibaren kullanılır.
    pub fn update_credentials(&mut self, username: &str, password: &str) {
        self.username = username.to_string();
        self.password = password.to_string();
        if let Some(realm) = &self.realm {
            self.key = Some(long_term_key(&self.username, realm, &self.password));
        }
    }

    /// Allocation ister.
    pub fn allocate(&mut self, now_ms: u64) {
        self.send_request(Req::Allocate, now_ms);
    }

    /// `peer` IP'sine izin (karşının relay/srflx adresi). Zaten varsa bir şey yapmaz.
    pub fn permit(&mut self, peer: IpAddr, now_ms: u64) {
        if self.permissions.contains_key(&peer) || self.relayed.is_none() {
            return;
        }
        self.permissions
            .insert(peer, now_ms + PERMISSION_REFRESH_MS);
        self.send_request(Req::Permission(peer), now_ms);
    }

    /// `peer` için kanal bağlar (izni de açar). Bağlanana kadar veri Send göstergesiyle gider.
    pub fn bind_channel(&mut self, peer: SocketAddr, now_ms: u64) {
        if self.channels.contains_key(&peer) || self.relayed.is_none() {
            return;
        }
        if self.next_channel > CHANNEL_MAX {
            return;
        }
        let number = self.next_channel;
        self.next_channel += 1;
        self.permit(peer.ip(), now_ms);
        self.channels.insert(
            peer,
            Channel {
                number,
                bound: false,
                refresh_at: now_ms + CHANNEL_REFRESH_MS,
            },
        );
        self.send_request(Req::Channel(peer, number), now_ms);
    }

    /// `peer`'e relay üzerinden gönderilecek paketi sunucuya yazılacak biçimde döner.
    pub fn encode_send(&self, peer: SocketAddr, data: &[u8]) -> Vec<u8> {
        if let Some(ch) = self.channels.get(&peer).filter(|c| c.bound) {
            return channel_data(ch.number, data);
        }
        let mut m = Message::new(Class::Indication, method::SEND, random_bytes());
        m.add_xor_address(attr::XOR_PEER_ADDRESS, peer)
            .add(attr::DATA, data.to_vec());
        m.encode(None, false)
    }

    /// Allocation'ı bırakır (ömür 0).
    pub fn release(&mut self, now_ms: u64) {
        if self.relayed.is_some() && !self.released {
            self.released = true;
            self.send_request(Req::Refresh { lifetime: 0 }, now_ms);
        }
    }

    /// Sunucudan gelen paket. Karşıdan relay üzerinden gelen veri ise `(karşı, veri)` döner.
    pub fn handle_packet(&mut self, data: &[u8], now_ms: u64) -> Option<(SocketAddr, Vec<u8>)> {
        if let Some((number, payload)) = parse_channel_data(data) {
            let peer = self
                .channels
                .iter()
                .find(|(_, c)| c.number == number && c.bound)
                .map(|(p, _)| *p)?;
            return Some((peer, payload.to_vec()));
        }
        let msg = Message::decode(data).ok()?;
        if msg.class == Class::Indication && msg.method == method::DATA {
            let peer = msg.xor_address(attr::XOR_PEER_ADDRESS)?;
            return Some((peer, msg.get(attr::DATA)?.to_vec()));
        }
        let pending = self.pending.remove(&msg.txid)?;
        // Cevaplar (hata dahil) kimlikliyse doğrula; 401 kimliksiz gelir.
        if msg.has_integrity {
            if let Some(key) = self.key {
                if !verify_integrity(data, &key) {
                    self.pending.insert(msg.txid, pending);
                    return None;
                }
            }
        }
        match msg.class {
            Class::Success => self.on_success(pending.req, &msg, now_ms),
            Class::Error => self.on_error(pending, &msg, now_ms),
            _ => {}
        }
        None
    }

    fn on_success(&mut self, req: Req, msg: &Message, now_ms: u64) {
        match req {
            Req::Allocate => {
                let Some(relayed) = msg.xor_address(attr::XOR_RELAYED_ADDRESS) else {
                    self.fail("allocate cevabında relay adresi yok");
                    return;
                };
                self.relayed = Some(relayed);
                self.mapped = msg.xor_address(attr::XOR_MAPPED_ADDRESS);
                self.schedule_refresh(msg, now_ms);
                self.events.push_back(TurnEvent::Allocated {
                    relayed,
                    mapped: self.mapped,
                });
            }
            Req::Refresh { lifetime: 0 } => {
                self.relayed = None;
                self.alloc_refresh_at = None;
            }
            Req::Refresh { .. } => self.schedule_refresh(msg, now_ms),
            Req::Permission(ip) => self.events.push_back(TurnEvent::PermissionCreated(ip)),
            Req::Channel(peer, _) => {
                if let Some(c) = self.channels.get_mut(&peer) {
                    if !c.bound {
                        c.bound = true;
                        self.events.push_back(TurnEvent::ChannelBound(peer));
                    }
                }
            }
        }
    }

    fn schedule_refresh(&mut self, msg: &Message, now_ms: u64) {
        let lifetime = msg
            .get(attr::LIFETIME)
            .and_then(|v| <[u8; 4]>::try_from(v).ok())
            .map(u32::from_be_bytes)
            .unwrap_or(600);
        let ms = u64::from(lifetime) * 1000;
        self.alloc_refresh_at =
            Some(now_ms + ms.saturating_sub(ALLOC_REFRESH_MARGIN_MS).max(ms / 2));
    }

    fn on_error(&mut self, pending: Pending, msg: &Message, now_ms: u64) {
        let (code, reason) = msg.error_code().unwrap_or((0, String::new()));
        // 401: kimlik istendi; 438: nonce eskidi. Bir kez yeni nonce'la yeniden dene.
        if (code == 401 || code == 438) && !pending.reauth {
            if let Some(realm) = msg.text(attr::REALM) {
                self.realm = Some(realm);
            }
            if let Some(nonce) = msg.get(attr::NONCE) {
                self.nonce = Some(nonce.to_vec());
            }
            if let Some(realm) = &self.realm {
                self.key = Some(long_term_key(&self.username, realm, &self.password));
                let tx = self.build(pending.req);
                self.queue(pending.req, tx, now_ms, true);
                return;
            }
        }
        match pending.req {
            Req::Allocate => self.fail(&format!("allocate reddedildi: {code} {reason}")),
            Req::Refresh { lifetime: 0 } => {}
            Req::Refresh { .. } => self.fail(&format!("yenileme reddedildi: {code} {reason}")),
            Req::Permission(ip) => {
                // Yasak adres (403) vb.: izin yok sayılır, sonra yeniden istenebilir.
                self.permissions.remove(&ip);
            }
            Req::Channel(peer, _) => {
                self.channels.remove(&peer);
            }
        }
    }

    fn fail(&mut self, why: &str) {
        if !self.failed {
            self.failed = true;
            self.events.push_back(TurnEvent::Failed(why.to_string()));
        }
    }

    fn build(&self, req: Req) -> (TxId, Vec<u8>) {
        let txid: TxId = random_bytes();
        let mut m = match req {
            Req::Allocate => {
                let mut m = Message::new(Class::Request, method::ALLOCATE, txid);
                m.add(attr::REQUESTED_TRANSPORT, [TRANSPORT_UDP, 0, 0, 0]);
                m
            }
            Req::Refresh { lifetime } => {
                let mut m = Message::new(Class::Request, method::REFRESH, txid);
                m.add(attr::LIFETIME, lifetime.to_be_bytes());
                m
            }
            Req::Permission(ip) => {
                let mut m = Message::new(Class::Request, method::CREATE_PERMISSION, txid);
                m.add_xor_address(attr::XOR_PEER_ADDRESS, SocketAddr::new(ip, 0));
                m
            }
            Req::Channel(peer, number) => {
                let mut m = Message::new(Class::Request, method::CHANNEL_BIND, txid);
                let mut v = number.to_be_bytes().to_vec();
                v.extend_from_slice(&[0, 0]);
                m.add(attr::CHANNEL_NUMBER, v)
                    .add_xor_address(attr::XOR_PEER_ADDRESS, peer);
                m
            }
        };
        if let (Some(realm), Some(nonce), Some(key)) = (&self.realm, &self.nonce, self.key) {
            m.add(attr::USERNAME, self.username.as_bytes())
                .add(attr::REALM, realm.as_bytes())
                .add(attr::NONCE, nonce.clone());
            return (txid, m.encode(Some(&key), true));
        }
        (txid, m.encode(None, true))
    }

    fn send_request(&mut self, req: Req, now_ms: u64) {
        let tx = self.build(req);
        self.queue(req, tx, now_ms, false);
    }

    fn queue(&mut self, req: Req, (txid, packet): (TxId, Vec<u8>), now_ms: u64, reauth: bool) {
        self.transmit.push_back(packet.clone());
        self.pending.insert(
            txid,
            Pending {
                req,
                packet,
                sent_ms: now_ms,
                tries: 1,
                reauth,
            },
        );
    }

    pub fn handle_timeout(&mut self, now_ms: u64) {
        // Yeniden gönderim.
        let mut gave_up = Vec::new();
        for (txid, p) in self.pending.iter_mut() {
            let rto = RTO_MS << (p.tries - 1);
            if now_ms >= p.sent_ms + rto {
                if p.tries >= MAX_TRIES {
                    gave_up.push(*txid);
                } else {
                    p.tries += 1;
                    p.sent_ms = now_ms;
                    self.transmit.push_back(p.packet.clone());
                }
            }
        }
        for txid in gave_up {
            if let Some(p) = self.pending.remove(&txid) {
                match p.req {
                    Req::Allocate | Req::Refresh { lifetime: 1.. } => {
                        self.fail("TURN sunucusu cevap vermiyor")
                    }
                    Req::Permission(ip) => {
                        self.permissions.remove(&ip);
                    }
                    Req::Channel(peer, _) => {
                        self.channels.remove(&peer);
                    }
                    Req::Refresh { lifetime: 0 } => {}
                }
            }
        }
        if self.failed || self.released || self.relayed.is_none() {
            return;
        }
        // Yenilemeler.
        if self.alloc_refresh_at.is_some_and(|t| now_ms >= t) {
            self.alloc_refresh_at = None;
            self.send_request(Req::Refresh { lifetime: 600 }, now_ms);
        }
        let due: Vec<IpAddr> = self
            .permissions
            .iter()
            .filter(|(_, t)| now_ms >= **t)
            .map(|(ip, _)| *ip)
            .collect();
        for ip in due {
            self.permissions.insert(ip, now_ms + PERMISSION_REFRESH_MS);
            self.send_request(Req::Permission(ip), now_ms);
        }
        let due: Vec<(SocketAddr, u16)> = self
            .channels
            .iter()
            .filter(|(_, c)| c.bound && now_ms >= c.refresh_at)
            .map(|(p, c)| (*p, c.number))
            .collect();
        for (peer, number) in due {
            if let Some(c) = self.channels.get_mut(&peer) {
                c.refresh_at = now_ms + CHANNEL_REFRESH_MS;
            }
            self.send_request(Req::Channel(peer, number), now_ms);
        }
    }

    /// Bir sonraki `handle_timeout` anı.
    pub fn poll_timeout(&self) -> Option<u64> {
        let mut t: Vec<u64> = self
            .pending
            .values()
            .map(|p| p.sent_ms + (RTO_MS << (p.tries - 1)))
            .collect();
        if !self.failed && !self.released && self.relayed.is_some() {
            t.extend(self.alloc_refresh_at);
            t.extend(self.permissions.values().copied());
            t.extend(
                self.channels
                    .values()
                    .filter(|c| c.bound)
                    .map(|c| c.refresh_at),
            );
        }
        t.into_iter().min()
    }

    /// Sunucuya gönderilecek sıradaki paket.
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.transmit.pop_front()
    }

    pub fn poll_event(&mut self) -> Option<TurnEvent> {
        self.events.pop_front()
    }
}

/// ChannelData: `kanal u16 ‖ uzunluk u16 ‖ veri` (UDP'de dolgu gerekmez).
pub fn channel_data(number: u16, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + data.len());
    v.extend_from_slice(&number.to_be_bytes());
    v.extend_from_slice(&(data.len() as u16).to_be_bytes());
    v.extend_from_slice(data);
    v
}

/// ChannelData ise `(kanal, veri)`.
pub fn parse_channel_data(data: &[u8]) -> Option<(u16, &[u8])> {
    if data.len() < 4 {
        return None;
    }
    let number = u16::from_be_bytes([data[0], data[1]]);
    if !(CHANNEL_MIN..=CHANNEL_MAX).contains(&number) {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([data[2], data[3]]));
    // UDP'de sonda dolgu olabilir (TCP'den gelmiş gibi), fazlası yok sayılır.
    if data.len() < 4 + len || data.len() > 4 + len + 3 {
        return None;
    }
    Some((number, &data[4..4 + len]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "1795000600:PEER";
    const PASS: &str = "sifre";
    const REALM: &str = "hop";

    /// coturn benzeri sahte sunucu.
    struct Fake {
        key: [u8; 16],
        nonce: Vec<u8>,
        /// Sıradaki kimlikli isteğe bir kez 438 dönülsün mü.
        stale_once: bool,
        relayed: SocketAddr,
        client: SocketAddr,
        permissions: Vec<IpAddr>,
        channels: Vec<(u16, SocketAddr)>,
        /// Karşıya relay edilen (karşı, veri).
        relayed_out: Vec<(SocketAddr, Vec<u8>)>,
        lifetime: u32,
        refreshes: Vec<u32>,
    }

    impl Fake {
        fn new(password: &str) -> Self {
            Self {
                key: long_term_key(USER, REALM, password),
                nonce: b"n1".to_vec(),
                stale_once: false,
                relayed: "188.132.198.43:49170".parse().unwrap(),
                client: "198.51.100.146:46000".parse().unwrap(),
                permissions: Vec::new(),
                channels: Vec::new(),
                relayed_out: Vec::new(),
                lifetime: 600,
                refreshes: Vec::new(),
            }
        }

        fn err(&self, req: &Message, code: u16, with_nonce: bool) -> Vec<u8> {
            let mut m = Message::new(Class::Error, req.method, req.txid);
            m.add(
                attr::ERROR_CODE,
                vec![0, 0, (code / 100) as u8, (code % 100) as u8],
            );
            if with_nonce {
                m.add(attr::REALM, REALM.as_bytes())
                    .add(attr::NONCE, self.nonce.clone());
            }
            m.encode(None, false)
        }

        fn ok(&self, req: &Message, f: impl FnOnce(&mut Message)) -> Vec<u8> {
            let mut m = Message::new(Class::Success, req.method, req.txid);
            f(&mut m);
            m.encode(Some(&self.key), true)
        }

        /// İstemciden gelen paket → cevap (varsa).
        fn handle(&mut self, data: &[u8]) -> Option<Vec<u8>> {
            if let Some((n, payload)) = parse_channel_data(data) {
                let peer = self.channels.iter().find(|(c, _)| *c == n)?.1;
                self.relayed_out.push((peer, payload.to_vec()));
                return None;
            }
            let req = Message::decode(data).ok()?;
            if req.class == Class::Indication && req.method == method::SEND {
                let peer = req.xor_address(attr::XOR_PEER_ADDRESS)?;
                if self.permissions.contains(&peer.ip()) {
                    self.relayed_out.push((peer, req.get(attr::DATA)?.to_vec()));
                }
                return None;
            }
            if !req.has_integrity {
                return Some(self.err(&req, 401, true));
            }
            if !verify_integrity(data, &self.key) {
                return Some(self.err(&req, 401, true));
            }
            if self.stale_once {
                self.stale_once = false;
                self.nonce = b"n2".to_vec();
                return Some(self.err(&req, 438, true));
            }
            if req.get(attr::NONCE) != Some(self.nonce.as_slice()) {
                return Some(self.err(&req, 438, true));
            }
            Some(match req.method {
                method::ALLOCATE => {
                    let (r, c, l) = (self.relayed, self.client, self.lifetime);
                    self.ok(&req, |m| {
                        m.add_xor_address(attr::XOR_RELAYED_ADDRESS, r)
                            .add_xor_address(attr::XOR_MAPPED_ADDRESS, c)
                            .add(attr::LIFETIME, l.to_be_bytes());
                    })
                }
                method::REFRESH => {
                    let l = u32::from_be_bytes(req.get(attr::LIFETIME)?.try_into().ok()?);
                    self.refreshes.push(l);
                    self.ok(&req, |m| {
                        m.add(attr::LIFETIME, l.to_be_bytes());
                    })
                }
                method::CREATE_PERMISSION => {
                    let ip = req.xor_address(attr::XOR_PEER_ADDRESS)?.ip();
                    if ip.is_loopback() {
                        return Some(self.err(&req, 403, false));
                    }
                    self.permissions.push(ip);
                    self.ok(&req, |_| {})
                }
                method::CHANNEL_BIND => {
                    let n =
                        u16::from_be_bytes(req.get(attr::CHANNEL_NUMBER)?[..2].try_into().ok()?);
                    let peer = req.xor_address(attr::XOR_PEER_ADDRESS)?;
                    self.channels.push((n, peer));
                    self.ok(&req, |_| {})
                }
                _ => self.err(&req, 400, false),
            })
        }
    }

    /// İstemcinin bekleyen paketlerini sunucuya, cevapları istemciye taşır.
    fn exchange(c: &mut TurnClient, s: &mut Fake, now: u64) {
        for _ in 0..10 {
            let mut any = false;
            while let Some(p) = c.poll_transmit() {
                any = true;
                if let Some(resp) = s.handle(&p) {
                    c.handle_packet(&resp, now);
                }
            }
            if !any {
                break;
            }
        }
    }

    fn events(c: &mut TurnClient) -> Vec<TurnEvent> {
        std::iter::from_fn(|| c.poll_event()).collect()
    }

    fn allocated() -> (TurnClient, Fake) {
        let mut s = Fake::new(PASS);
        let mut c = TurnClient::new("188.132.198.43:3478".parse().unwrap(), USER, PASS);
        c.allocate(0);
        exchange(&mut c, &mut s, 0);
        (c, s)
    }

    #[test]
    fn allocate_with_401_challenge() {
        let (mut c, s) = allocated();
        assert_eq!(
            events(&mut c),
            vec![TurnEvent::Allocated {
                relayed: s.relayed,
                mapped: Some(s.client)
            }]
        );
        assert_eq!(c.relayed(), Some(s.relayed));
        assert!(c.pending.is_empty(), "cevaplanmayan istek kalmamalı");
    }

    #[test]
    fn permission_channel_and_data() {
        let (mut c, mut s) = allocated();
        let peer: SocketAddr = "203.0.113.157:5000".parse().unwrap();
        events(&mut c);
        // Kanal bağlanmadan: Send göstergesi (izin önce gelir).
        c.permit(peer.ip(), 10);
        exchange(&mut c, &mut s, 10);
        let send = c.encode_send(peer, b"ilk");
        s.handle(&send);
        assert_eq!(s.relayed_out, vec![(peer, b"ilk".to_vec())]);
        // Kanal: sonra ChannelData (4 bayt başlık).
        c.bind_channel(peer, 20);
        exchange(&mut c, &mut s, 20);
        assert_eq!(
            events(&mut c),
            vec![
                TurnEvent::PermissionCreated(peer.ip()),
                TurnEvent::ChannelBound(peer)
            ]
        );
        let cd = c.encode_send(peer, b"kanal");
        assert_eq!(cd.len(), 4 + 5);
        s.handle(&cd);
        assert_eq!(s.relayed_out[1], (peer, b"kanal".to_vec()));
        // Karşıdan gelen: ChannelData ve Data göstergesi.
        let (n, _) = s.channels[0];
        assert_eq!(
            c.handle_packet(&channel_data(n, b"cevap"), 30),
            Some((peer, b"cevap".to_vec()))
        );
        let mut ind = Message::new(Class::Indication, method::DATA, [7; 12]);
        ind.add_xor_address(attr::XOR_PEER_ADDRESS, peer)
            .add(attr::DATA, &b"gosterge"[..]);
        assert_eq!(
            c.handle_packet(&ind.encode(None, false), 30),
            Some((peer, b"gosterge".to_vec()))
        );
        // Bağlı olmayan kanal numarası yok sayılır.
        assert_eq!(c.handle_packet(&channel_data(0x7000, b"x"), 30), None);
    }

    #[test]
    fn forbidden_permission_is_dropped() {
        let (mut c, mut s) = allocated();
        events(&mut c);
        c.permit("127.0.0.1".parse().unwrap(), 10);
        exchange(&mut c, &mut s, 10);
        assert!(events(&mut c).is_empty());
        assert!(c.permissions.is_empty(), "403 → izin kaydı silinir");
    }

    #[test]
    fn stale_nonce_is_retried() {
        let (mut c, mut s) = allocated();
        events(&mut c);
        s.stale_once = true;
        c.permit("203.0.113.157".parse().unwrap(), 10);
        exchange(&mut c, &mut s, 10);
        assert_eq!(
            events(&mut c),
            vec![TurnEvent::PermissionCreated(
                "203.0.113.157".parse().unwrap()
            )]
        );
        assert_eq!(c.nonce.as_deref(), Some(&b"n2"[..]));
    }

    #[test]
    fn wrong_password_fails() {
        let mut s = Fake::new("baska");
        let mut c = TurnClient::new("188.132.198.43:3478".parse().unwrap(), USER, PASS);
        c.allocate(0);
        exchange(&mut c, &mut s, 0);
        assert!(matches!(events(&mut c).as_slice(), [TurnEvent::Failed(m)] if m.contains("401")));
    }

    #[test]
    fn silent_server_retransmits_then_fails() {
        let mut c = TurnClient::new("188.132.198.43:3478".parse().unwrap(), USER, PASS);
        c.allocate(0);
        let mut sent = vec![0u64];
        assert!(c.poll_transmit().is_some());
        while let Some(now) = c.poll_timeout() {
            c.handle_timeout(now);
            while c.poll_transmit().is_some() {
                sent.push(now);
            }
            if now > 60_000 {
                break;
            }
        }
        // 0, 500, 1500, 3500 (katlanan RTO), sonra vazgeçer.
        assert_eq!(sent, vec![0, 500, 1_500, 3_500]);
        assert!(matches!(events(&mut c).as_slice(), [TurnEvent::Failed(_)]));
    }

    #[test]
    fn refresh_timers_and_release() {
        let (mut c, mut s) = allocated();
        events(&mut c);
        let peer: SocketAddr = "203.0.113.157:5000".parse().unwrap();
        c.bind_channel(peer, 0);
        exchange(&mut c, &mut s, 0);
        // İzin 4 dk'da, kanal 9 dk'da, allocation 9 dk'da (600 sn − 1 dk) yenilenir.
        let mut now = 0;
        let mut perms = 0;
        while now < 10 * 60_000 {
            now = c.poll_timeout().unwrap();
            c.handle_timeout(now);
            let before = s.permissions.len();
            exchange(&mut c, &mut s, now);
            perms += s.permissions.len() - before;
        }
        assert!(perms >= 2, "izin yenilendi: {perms}");
        assert!(s.channels.len() >= 2, "kanal yenilendi");
        assert!(s.refreshes.contains(&600), "allocation yenilendi");
        c.release(now);
        exchange(&mut c, &mut s, now);
        assert_eq!(s.refreshes.last(), Some(&0));
        assert_eq!(c.relayed(), None);
    }

    #[test]
    fn tampered_response_is_ignored() {
        let mut s = Fake::new(PASS);
        let mut c = TurnClient::new("188.132.198.43:3478".parse().unwrap(), USER, PASS);
        c.allocate(0);
        let p = c.poll_transmit().unwrap();
        let challenge = s.handle(&p).unwrap();
        c.handle_packet(&challenge, 0);
        let p = c.poll_transmit().unwrap();
        let mut resp = s.handle(&p).unwrap();
        // Relay adresinin bir baytını değiştir; FINGERPRINT'i yeniden hesaplamadan bozulur.
        resp[30] ^= 1;
        c.handle_packet(&resp, 0);
        assert!(events(&mut c).is_empty());
        assert_eq!(c.relayed(), None);
    }

    #[test]
    fn channel_data_framing() {
        let v = channel_data(0x4001, b"abc");
        assert_eq!(v, vec![0x40, 0x01, 0, 3, b'a', b'b', b'c']);
        assert_eq!(parse_channel_data(&v), Some((0x4001, &b"abc"[..])));
        let mut padded = v.clone();
        padded.push(0);
        assert_eq!(parse_channel_data(&padded), Some((0x4001, &b"abc"[..])));
        assert_eq!(parse_channel_data(&[0x40, 0x01, 0, 9, 1]), None, "kesik");
        assert_eq!(
            parse_channel_data(&[0x3F, 0xFF, 0, 0]),
            None,
            "kanal aralığı dışı"
        );
        assert_eq!(parse_channel_data(&[0x80, 0x00, 0, 0]), None);
    }
}
