//! Sürücüde relay modu (Faz 3.7): gerçek soketler, localhost, sahte TURN sunucusu.
//!
//! Sahte sunucu coturn gibi davranır (kimlik doğrulamasız): istemci başına allocation ve
//! relay soketi, IP başına izin, kanal, Send/Data göstergesi, ChannelData, ömür 0 ile
//! bırakma. İki oturum relay ↔ relay konuşur; relay portu her adımda değişir.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hop_core::config::{Mode, SessionParams};
use hop_core::control::CandidateKind;
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::Identity;
use hop_core::session::Session;
use hop_core::stun::{attr, method, Class, Message};
use hop_core::turn::{channel_data, parse_channel_data};
use hop_net::driver::{self, Command, DriverOptions, Event, RelayConfig, SessionHandle};
use hop_net::lan::{self, Connected, LanListener};
use hop_net::MonoClock;
use tokio::net::UdpSocket;
use tokio::time::timeout;

fn hello() -> LocalHello {
    LocalHello {
        params: SessionParams {
            interval_ms: 2_000,
            heartbeat_ms: 500,
            start_delay_ms: 500,
            mode: Mode::Udp,
            ..SessionParams::desktop()
        },
        caps: Capabilities {
            ipv6: false,
            tcp_direct: false,
        },
    }
}

#[derive(Default)]
struct Alloc {
    relay: Option<Arc<UdpSocket>>,
    user: String,
    perms: HashSet<IpAddr>,
    /// karşı → kanal
    channels: HashMap<SocketAddr, u16>,
}

#[derive(Default)]
struct Stats {
    live: usize,
    max_live: usize,
    total: usize,
    released: usize,
    rejected: usize,
}

type Allocs = Arc<Mutex<HashMap<SocketAddr, Alloc>>>;

async fn fake_turn() -> (SocketAddr, Arc<Mutex<Stats>>) {
    fake_turn_with(usize::MAX).await
}

/// `quota`: kullanıcı adı başına en çok açık allocation (coturn `user-quota`; aşılırsa 486).
/// İstekler önce 401 ile kimlik ister (kullanıcı adı ancak böyle öğrenilir).
async fn fake_turn_with(quota: usize) -> (SocketAddr, Arc<Mutex<Stats>>) {
    let sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = sock.local_addr().unwrap();
    let stats = Arc::new(Mutex::new(Stats::default()));
    let allocs: Allocs = Arc::default();
    let st = stats.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        loop {
            let (n, client) = sock.recv_from(&mut buf).await.unwrap();
            let data = &buf[..n];
            if let Some((num, payload)) = parse_channel_data(data) {
                let (relay, peer) = {
                    let a = allocs.lock().unwrap();
                    let Some(al) = a.get(&client) else { continue };
                    let Some(peer) = al
                        .channels
                        .iter()
                        .find(|(_, c)| **c == num)
                        .map(|(p, _)| *p)
                    else {
                        continue;
                    };
                    (al.relay.clone().unwrap(), peer)
                };
                let _ = relay.send_to(payload, peer).await;
                continue;
            }
            let Ok(req) = Message::decode(data) else {
                continue;
            };
            if req.class == Class::Indication && req.method == method::SEND {
                let (Some(peer), Some(d)) =
                    (req.xor_address(attr::XOR_PEER_ADDRESS), req.get(attr::DATA))
                else {
                    continue;
                };
                let relay = {
                    let a = allocs.lock().unwrap();
                    match a.get(&client) {
                        Some(al) if al.perms.contains(&peer.ip()) => al.relay.clone().unwrap(),
                        _ => continue,
                    }
                };
                let _ = relay.send_to(d, peer).await;
                continue;
            }
            let err = |code: u16, auth: bool| {
                let mut m = Message::new(Class::Error, req.method, req.txid);
                m.add(
                    attr::ERROR_CODE,
                    vec![0, 0, (code / 100) as u8, (code % 100) as u8],
                );
                if auth {
                    m.add(attr::REALM, &b"hop"[..]).add(attr::NONCE, &b"n1"[..]);
                }
                m.encode(None, false)
            };
            let Some(user) = req.text(attr::USERNAME) else {
                let _ = sock.send_to(&err(401, true), client).await;
                continue;
            };
            let mut resp = Message::new(Class::Success, req.method, req.txid);
            match req.method {
                method::ALLOCATE => {
                    let fresh = !allocs.lock().unwrap().contains_key(&client);
                    let used = allocs
                        .lock()
                        .unwrap()
                        .values()
                        .filter(|a| a.user == user)
                        .count();
                    if fresh && used >= quota {
                        st.lock().unwrap().rejected += 1;
                        let _ = sock.send_to(&err(486, false), client).await;
                        continue;
                    }
                    let exists = allocs
                        .lock()
                        .unwrap()
                        .get(&client)
                        .and_then(|a| a.relay.clone());
                    let relay = match exists {
                        Some(r) => r,
                        None => {
                            let r = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                            allocs.lock().unwrap().insert(
                                client,
                                Alloc {
                                    relay: Some(r.clone()),
                                    user: user.clone(),
                                    ..Alloc::default()
                                },
                            );
                            {
                                let mut s = st.lock().unwrap();
                                s.live += 1;
                                s.total += 1;
                                s.max_live = s.max_live.max(s.live);
                            }
                            tokio::spawn(relay_loop(
                                r.clone(),
                                client,
                                sock.clone(),
                                allocs.clone(),
                            ));
                            r
                        }
                    };
                    resp.add_xor_address(attr::XOR_RELAYED_ADDRESS, relay.local_addr().unwrap())
                        .add_xor_address(attr::XOR_MAPPED_ADDRESS, client)
                        .add(attr::LIFETIME, 600u32.to_be_bytes());
                }
                method::REFRESH => {
                    let l = req
                        .get(attr::LIFETIME)
                        .and_then(|v| <[u8; 4]>::try_from(v).ok())
                        .map(u32::from_be_bytes)
                        .unwrap_or(600);
                    if l == 0 && allocs.lock().unwrap().remove(&client).is_some() {
                        let mut s = st.lock().unwrap();
                        s.live -= 1;
                        s.released += 1;
                    }
                    resp.add(attr::LIFETIME, l.to_be_bytes());
                }
                method::CREATE_PERMISSION => {
                    let Some(peer) = req.xor_address(attr::XOR_PEER_ADDRESS) else {
                        continue;
                    };
                    if let Some(al) = allocs.lock().unwrap().get_mut(&client) {
                        al.perms.insert(peer.ip());
                    }
                }
                method::CHANNEL_BIND => {
                    let (Some(peer), Some(num)) = (
                        req.xor_address(attr::XOR_PEER_ADDRESS),
                        req.get(attr::CHANNEL_NUMBER),
                    ) else {
                        continue;
                    };
                    let num = u16::from_be_bytes([num[0], num[1]]);
                    if let Some(al) = allocs.lock().unwrap().get_mut(&client) {
                        al.perms.insert(peer.ip());
                        al.channels.insert(peer, num);
                    }
                }
                _ => continue,
            }
            let _ = sock.send_to(&resp.encode(None, true), client).await;
        }
    });
    (addr, stats)
}

/// Relay soketine karşıdan gelen → izinliyse istemciye (kanal varsa ChannelData).
async fn relay_loop(
    relay: Arc<UdpSocket>,
    client: SocketAddr,
    server: Arc<UdpSocket>,
    allocs: Allocs,
) {
    let mut buf = [0u8; 2048];
    loop {
        let Ok((n, from)) = relay.recv_from(&mut buf).await else {
            return;
        };
        let out = {
            let a = allocs.lock().unwrap();
            let Some(al) = a.get(&client) else { return }; // bırakıldı
            if !al.perms.contains(&from.ip()) {
                continue;
            }
            match al.channels.get(&from) {
                Some(num) => channel_data(*num, &buf[..n]),
                None => {
                    let mut m = Message::new(Class::Indication, method::DATA, [7; 12]);
                    m.add_xor_address(attr::XOR_PEER_ADDRESS, from)
                        .add(attr::DATA, buf[..n].to_vec());
                    m.encode(None, false)
                }
            }
        };
        let _ = server.send_to(&out, client).await;
    }
}

fn start(c: Connected, clock: MonoClock, turn: SocketAddr) -> SessionHandle {
    let e = c.established;
    let session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        turn.ip(),
        c.epoch_ms,
        clock.now_ms(),
    );
    driver::spawn_with(
        session,
        turn.ip(),
        clock,
        DriverOptions {
            relay: Some(RelayConfig {
                server: turn,
                username: "u".into(),
                password: "p".into(),
            }),
            ..DriverOptions::default()
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_mode_hops_through_turn() {
    let (turn, stats) = fake_turn().await;
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let clock = MonoClock::new();
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let contacts = vec![alice.public().clone()];
    let (ca, cb) = tokio::join!(
        lan::connect(addr, &alice, bob.public(), hello(), &clock),
        listener.accept(&bob, &contacts, hello(), &clock)
    );
    let mut ha = start(ca.unwrap(), clock, turn);
    let mut hb = start(cb.unwrap(), clock, turn);

    let mut a_relays = Vec::new();
    let (mut a_got, mut b_got) = (Vec::new(), Vec::new());
    let mut sent = 0;
    let end = tokio::time::Instant::now() + Duration::from_millis(9_000);
    let mut tick = tokio::time::interval(Duration::from_millis(1_000));
    while tokio::time::Instant::now() < end {
        tokio::select! {
            _ = tick.tick() => {
                ha.commands.send(Command::Send(format!("a{sent}").into_bytes())).await.unwrap();
                hb.commands.send(Command::Send(format!("b{sent}").into_bytes())).await.unwrap();
                sent += 1;
            }
            Some(ev) = ha.events.recv() => match ev {
                Event::LocalCandidates { step, candidates } => {
                    assert_eq!(candidates[0].kind, CandidateKind::Relay);
                    a_relays.push(candidates[0].addr);
                    // Adım 0: çalışan yol yok, sinyal bağının yerine doğrudan iletilir.
                    if step == 0 {
                        hb.commands.send(Command::PeerCandidates { step, candidates }).await.unwrap();
                    }
                }
                Event::Message(m) => a_got.push(m),
                Event::Closed(r) => panic!("A kapandı: {r:?}"),
                _ => {}
            },
            Some(ev) = hb.events.recv() => match ev {
                Event::LocalCandidates { step: 0, candidates } => {
                    ha.commands.send(Command::PeerCandidates { step: 0, candidates }).await.unwrap();
                }
                Event::Message(m) => b_got.push(m),
                Event::Closed(r) => panic!("B kapandı: {r:?}"),
                _ => {}
            },
        }
    }
    {
        let s = stats.lock().unwrap();
        println!(
            "A'nın relay adresleri: {a_relays:?}\nmesaj A→B {}/{sent}, B→A {}/{sent}; allocation toplam {}, en çok aynı anda {}, bırakılan {}",
            b_got.len(),
            a_got.len(),
            s.total,
            s.max_live,
            s.released
        );
        let distinct: HashSet<_> = a_relays.iter().collect();
        assert!(
            distinct.len() >= 4,
            "relay portu adım başı değişmeli: {a_relays:?}"
        );
        assert!(b_got.len() + 1 >= sent && a_got.len() + 1 >= sent);
        assert!(s.max_live <= 6, "taraf başına en çok 3 allocation");
        assert!(s.released + 6 >= s.total, "eski allocation'lar bırakılmalı");
    }
    let _ = timeout(Duration::from_secs(1), ha.commands.send(Command::Close)).await;
}

fn start_direct(c: Connected, clock: MonoClock) -> SessionHandle {
    let e = c.established;
    let mut session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        c.peer_ip,
        c.epoch_ms,
        clock.now_ms(),
    );
    session.set_signal(true);
    driver::spawn_with(session, c.peer_ip, clock, DriverOptions::default())
}

/// Faz 3.8: doğrudan yol oturum ortasında ölür (adım 3'ten itibaren engel, iki yönde).
/// Sessizlik sinyal bağından koordine edilir, iki taraf relay'e yükselir ve mesajlar sürer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dead_direct_path_upgrades_to_relay() {
    upgrade_case("127.0.0.1:0").await;
}

/// Gerçek ağ değişiminde (3.10) bulunan: oturum IPv6 ile kurulmuş (Wi‑Fi), yeni ağda IPv6
/// yok ve TURN sunucusu IPv4. Relay'e yükselirken IPv6 soketleri TURN'e ulaşamaz; sürücü
/// ana yolları sunucunun ailesinde yeni soketlerle değiştirmeli.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ipv6_session_upgrades_to_ipv4_relay() {
    upgrade_case("[::1]:0").await;
}

async fn upgrade_case(listen: &str) {
    // Engel doğrudan (TURN'süz) ana ve acil yollara uygulanır; relay yolları etkilenmez.
    let blocked: Vec<String> = (3..40).map(|s| s.to_string()).collect();
    // Süreç geneli: öbür test (relay_mode_hops_through_turn) yalnızca relay yolu kullanır,
    // etkilenmez.
    std::env::set_var("HOP_DEBUG_BLOCK_STEPS", blocked.join(","));
    std::env::set_var("HOP_DEBUG_BLOCK_EMERGENCY", "1");
    let (turn, stats) = fake_turn().await;
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let clock = MonoClock::new();
    let listener = LanListener::bind(listen.parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let contacts = vec![alice.public().clone()];
    let (ca, cb) = tokio::join!(
        lan::connect(addr, &alice, bob.public(), hello(), &clock),
        listener.accept(&bob, &contacts, hello(), &clock)
    );
    let mut ha = start_direct(ca.unwrap(), clock);
    let mut hb = start_direct(cb.unwrap(), clock);
    let cfg = RelayConfig {
        server: turn,
        username: "u".into(),
        password: "p".into(),
    };

    let (mut a_got, mut b_got) = (Vec::new(), Vec::new());
    let (mut need_relay, mut signals) = (0, 0);
    let mut sent = 0;
    let secs: u64 = std::env::var("HOP_TEST_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let end = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut tick = tokio::time::interval(Duration::from_millis(1_000));
    while tokio::time::Instant::now() < end {
        tokio::select! {
            _ = tick.tick() => {
                ha.commands.send(Command::Send(format!("a{sent}").into_bytes())).await.unwrap();
                hb.commands.send(Command::Send(format!("b{sent}").into_bytes())).await.unwrap();
                sent += 1;
            }
            Some(ev) = ha.events.recv() => match ev {
                // Sinyal bağı yerine doğrudan karşıya.
                Event::Signal(m) => { signals += 1; hb.commands.send(Command::Signal(m)).await.unwrap(); }
                Event::NeedRelay => { need_relay += 1; ha.commands.send(Command::EnableRelay(cfg.clone())).await.unwrap(); }
                Event::Message(m) => a_got.push(m),
                Event::Closed(r) => panic!("A kapandı: {r:?}"),
                _ => {}
            },
            Some(ev) = hb.events.recv() => match ev {
                Event::Signal(m) => { signals += 1; ha.commands.send(Command::Signal(m)).await.unwrap(); }
                Event::NeedRelay => { need_relay += 1; hb.commands.send(Command::EnableRelay(cfg.clone())).await.unwrap(); }
                Event::Message(m) => b_got.push(m),
                Event::Closed(r) => panic!("B kapandı: {r:?}"),
                _ => {}
            },
        }
    }
    {
        let s = stats.lock().unwrap();
        println!(
            "mesaj A→B {}/{sent}, B→A {}/{sent}; sinyal {signals}, relay isteği {need_relay}; allocation toplam {}, en çok {}",
            b_got.len(),
            a_got.len(),
            s.total,
            s.max_live
        );
        assert_eq!(need_relay, 2, "iki taraf da relay'e geçmeli");
        assert!(s.total >= 4, "relay'de her adımda yeni allocation");
        assert!(s.max_live <= 6);
    }
    // Kesinti sırasında gönderilenler ARQ ile sonradan gelir (son saniyedeki hariç).
    assert!(
        b_got.len() + 1 >= sent && a_got.len() + 1 >= sent,
        "{} {} / {sent}",
        b_got.len(),
        a_got.len()
    );
    let _ = timeout(Duration::from_secs(1), ha.commands.send(Command::Close)).await;
}

fn start_relay(c: Connected, clock: MonoClock, turn: SocketAddr, user: &str) -> SessionHandle {
    let e = c.established;
    let session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        turn.ip(),
        c.epoch_ms,
        clock.now_ms(),
    );
    driver::spawn_with(
        session,
        turn.ip(),
        clock,
        DriverOptions {
            relay: Some(RelayConfig {
                server: turn,
                username: user.into(),
                password: "p".into(),
            }),
            ..DriverOptions::default()
        },
    )
}

/// Gerçek WAN denemesinde (3.10) bulunan: ağ değişiminde eski ağın allocation'ları
/// bırakılamaz, coturn kotası (kullanıcı adı başına) dolar ve yeni allocation 486 alır.
/// Oturum kapanmamalı: sürücü `RelayFailed` bildirir, yeni kimlik bilgisiyle (yeni kullanıcı
/// adı = yeni kota) yeniden dener.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_quota_rejection_recovers_with_fresh_credentials() {
    // Taraf başına aynı anda 3 allocation gerekir; kota 2 → her birkaç adımda bir 486.
    let (turn, stats) = fake_turn_with(2).await;
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let clock = MonoClock::new();
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let contacts = vec![alice.public().clone()];
    let (ca, cb) = tokio::join!(
        lan::connect(addr, &alice, bob.public(), hello(), &clock),
        listener.accept(&bob, &contacts, hello(), &clock)
    );
    let mut ha = start_relay(ca.unwrap(), clock, turn, "a0");
    let mut hb = start_relay(cb.unwrap(), clock, turn, "b0");
    let (mut a_got, mut b_got, mut failed) = (Vec::new(), Vec::new(), 0);
    let (mut na, mut nb) = (0, 0);
    let mut sent = 0;
    let end = tokio::time::Instant::now() + Duration::from_secs(14);
    let mut tick = tokio::time::interval(Duration::from_millis(1_000));
    while tokio::time::Instant::now() < end {
        tokio::select! {
            _ = tick.tick() => {
                ha.commands.send(Command::Send(format!("a{sent}").into_bytes())).await.unwrap();
                hb.commands.send(Command::Send(format!("b{sent}").into_bytes())).await.unwrap();
                sent += 1;
            }
            Some(ev) = ha.events.recv() => match ev {
                Event::LocalCandidates { step: 0, candidates } => {
                    hb.commands.send(Command::PeerCandidates { step: 0, candidates }).await.unwrap();
                }
                Event::RelayFailed => {
                    failed += 1;
                    na += 1;
                    let cmd = Command::RelayCredentials { username: format!("a{na}"), password: "p".into() };
                    ha.commands.send(cmd).await.unwrap();
                }
                Event::Message(m) => a_got.push(m),
                Event::Closed(r) => panic!("A kapandı: {r:?}"),
                _ => {}
            },
            Some(ev) = hb.events.recv() => match ev {
                Event::LocalCandidates { step: 0, candidates } => {
                    ha.commands.send(Command::PeerCandidates { step: 0, candidates }).await.unwrap();
                }
                Event::RelayFailed => {
                    failed += 1;
                    nb += 1;
                    let cmd = Command::RelayCredentials { username: format!("b{nb}"), password: "p".into() };
                    hb.commands.send(cmd).await.unwrap();
                }
                Event::Message(m) => b_got.push(m),
                Event::Closed(r) => panic!("B kapandı: {r:?}"),
                _ => {}
            },
        }
    }
    let rejected = stats.lock().unwrap().rejected;
    println!(
        "mesaj A→B {}/{sent}, B→A {}/{sent}; 486 {rejected}, RelayFailed {failed}",
        b_got.len(),
        a_got.len()
    );
    assert!(rejected > 0, "kota aşımı olmalı");
    assert!(failed > 0);
    assert!(
        b_got.len() + 2 >= sent && a_got.len() + 2 >= sent,
        "{} {} / {sent}",
        b_got.len(),
        a_got.len()
    );
    let _ = timeout(Duration::from_secs(1), ha.commands.send(Command::Close)).await;
}
