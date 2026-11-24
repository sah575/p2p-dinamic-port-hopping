//! Sunucu üzerinden oturum kurma: gerçek hop-server + sinyal istemcileri + PROBE + oturum.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use hop_core::config::{Mode, SessionParams};
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::Identity;
use hop_core::session::Session;
use hop_net::driver::{self, Command, Event as DriverEvent, SessionHandle};
use hop_net::lan::Connected;
use hop_net::rendezvous::{Incoming, Rendezvous, WanError, WanOptions};
use hop_net::signaling::{Event, SignalClient, SignalConfig};
use hop_net::MonoClock;
use hop_proto::tls;
use hop_server::db::Db;
use hop_server::server::{serve, Options, Server};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

const T: Duration = Duration::from_secs(10);

async fn start_server() -> (String, [u8; 32]) {
    start_server_with(Options {
        open_registration: true,
        ..Options::default()
    })
    .await
}

async fn start_server_with(opts: Options) -> (String, [u8; 32]) {
    let ck = rcgen::generate_simple_self_signed(vec![tls::SERVER_NAME.to_string()]).unwrap();
    let pin = tls::fingerprint(ck.cert.der());
    let server = Arc::new(Server::new(
        Db::open_in_memory().unwrap(),
        pin,
        TlsAcceptor::from(
            tls::server_config(
                ck.cert.pem().as_bytes(),
                ck.key_pair.serialize_pem().as_bytes(),
            )
            .unwrap(),
        ),
        opts,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(serve(listener, server));
    (addr, pin)
}

struct Peer {
    id: Arc<Identity>,
    sig: SignalClient,
    rv: Rendezvous,
    incoming: UnboundedReceiver<Incoming>,
}

/// Bağlanır, kaydolur ve sinyal olaylarını rendezvous'a yönlendiren görevi başlatır.
async fn peer(addr: &str, pin: [u8; 32], ips: Vec<IpAddr>) -> Peer {
    peer_with_stun(addr, pin, ips, None).await
}

async fn peer_with_stun(
    addr: &str,
    pin: [u8; 32],
    ips: Vec<IpAddr>,
    stun: Option<std::net::SocketAddr>,
) -> Peer {
    peer_opts(
        addr,
        pin,
        WanOptions {
            candidate_ips: Some(ips),
            probe_timeout: Duration::from_millis(1500),
            stun,
            ..WanOptions::default()
        },
    )
    .await
}

async fn peer_opts(addr: &str, pin: [u8; 32], opts: WanOptions) -> Peer {
    let id = Arc::new(Identity::generate(1));
    let (sig, ev) = SignalClient::start(SignalConfig::new(addr, pin), id.clone());
    sig.wait_connected(T).await.unwrap();
    sig.register(None, None).await.unwrap();
    let (rv, incoming) = Rendezvous::new(sig.clone(), id.clone(), opts);
    pump(rv.clone(), ev);
    Peer {
        id,
        sig,
        rv,
        incoming,
    }
}

fn pump(rv: Rendezvous, mut ev: UnboundedReceiver<Event>) {
    tokio::spawn(async move {
        while let Some(e) = ev.recv().await {
            if let Event::SignalIn { from, blob } = e {
                rv.handle_signal(&from, &blob);
            }
        }
    });
}

async fn befriend(a: &Peer, b: &Peer) {
    a.sig
        .friend_request(&b.id.peer_id().to_string())
        .await
        .unwrap();
    b.sig
        .respond(&a.id.peer_id().to_string(), true)
        .await
        .unwrap()
        .unwrap();
}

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
            ipv6: true,
            tcp_direct: true,
        },
    }
}

fn start(c: Connected, clock: MonoClock) -> SessionHandle {
    let e = c.established;
    let mut session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        c.peer_ip,
        c.epoch_ms,
        clock.now_ms(),
    );
    session.set_tcp_allowed(e.remote_caps.tcp_direct);
    driver::spawn(session, c.peer_ip, clock)
}

async fn next_message(h: &mut SessionHandle) -> Vec<u8> {
    timeout(T, async {
        loop {
            match h.events.recv().await {
                Some(DriverEvent::Message(m)) => return m,
                Some(DriverEvent::Closed(r)) => panic!("oturum kapandı: {r:?}"),
                Some(_) => {}
                None => panic!("olay kanalı kapandı"),
            }
        }
    })
    .await
    .expect("mesaj zamanında gelmedi")
}

async fn send(h: &SessionHandle, text: &[u8]) {
    h.commands.send(Command::Send(text.to_vec())).await.unwrap();
}

/// İki tarafı bağlar: (başlatan sonucu, kabul eden sonucu).
async fn dial(
    a: &Peer,
    b: &mut Peer,
    contacts_of_b: Vec<hop_core::identity::PublicIdentity>,
    clock: MonoClock,
) -> (Result<Connected, WanError>, Result<Connected, WanError>) {
    let rv_b = b.rv.clone();
    let inc = &mut b.incoming;
    let accept = async {
        let i = timeout(T, inc.recv()).await.unwrap().unwrap();
        rv_b.accept(i, &contacts_of_b, hello(), &clock)
            .await
            .map(|(c, _)| c)
    };
    let connect = async {
        a.rv.connect(b.id.public(), hello(), &clock)
            .await
            .map(|(c, _)| c)
    };
    tokio::join!(connect, accept)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_through_server_then_port_hopping() {
    let (addr, pin) = start_server().await;
    let lo: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
    let a = peer(&addr, pin, lo.clone()).await;
    let mut b = peer(&addr, pin, lo).await;
    befriend(&a, &b).await;
    let clock = MonoClock::new();

    let contacts = vec![a.id.public().clone()];
    let (ca, cb) = dial(&a, &mut b, contacts, clock).await;
    let (ca, cb) = (ca.unwrap(), cb.unwrap());
    assert_eq!(ca.peer_ip, "127.0.0.1".parse::<IpAddr>().unwrap());
    assert_eq!(cb.peer_ip, ca.peer_ip);
    assert_eq!(ca.established.remote_peer_id, b.id.peer_id());
    assert_eq!(cb.established.remote_peer_id, a.id.peer_id());
    // İki tarafın adım 0 zamanı yakın olmalı (aynı saat, yerel sunucu).
    assert!(
        ca.epoch_ms.abs_diff(cb.epoch_ms) < 100,
        "{} vs {}",
        ca.epoch_ms,
        cb.epoch_ms
    );

    let mut ha = start(ca, clock);
    let mut hb = start(cb, clock);
    send(&ha, b"merhaba sunucu ustunden").await;
    assert_eq!(next_message(&mut hb).await, b"merhaba sunucu ustunden");
    send(&hb, b"cevap").await;
    assert_eq!(next_message(&mut ha).await, b"cevap");
    // Birkaç port değişiminden sonra da çalışır.
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    send(&ha, b"hoplardan sonra").await;
    assert_eq!(next_message(&mut hb).await, b"hoplardan sonra");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_families_agree() {
    let (addr, pin) = start_server().await;
    let ips: Vec<IpAddr> = vec!["::1".parse().unwrap(), "127.0.0.1".parse().unwrap()];
    let a = peer(&addr, pin, ips.clone()).await;
    let mut b = peer(&addr, pin, ips).await;
    befriend(&a, &b).await;
    let clock = MonoClock::new();
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], clock).await;
    let (ca, cb) = (ca.unwrap(), cb.unwrap());
    assert_eq!(
        ca.peer_ip.is_ipv6(),
        cb.peer_ip.is_ipv6(),
        "{} / {}",
        ca.peer_ip,
        cb.peer_ip
    );
    assert!(ca.peer_ip.is_loopback() && cb.peer_ip.is_loopback());

    let ha = start(ca, clock);
    let mut hb = start(cb, clock);
    send(&ha, b"x").await;
    assert_eq!(next_message(&mut hb).await, b"x");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_contact_is_refused() {
    let (addr, pin) = start_server().await;
    let lo: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
    let a = peer(&addr, pin, lo.clone()).await;
    let mut b = peer(&addr, pin, lo).await;
    befriend(&a, &b).await;
    // B'nin kişi listesi boş: arkadaş olsalar bile yerel listede yoksa kabul edilmez.
    let (ca, cb) = dial(&a, &mut b, vec![], MonoClock::new()).await;
    assert!(matches!(cb, Err(WanError::UnknownPeer(_))), "{cb:?}");
    assert!(matches!(ca, Err(WanError::Aborted(_))), "{ca:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_candidates_give_no_path() {
    let (addr, pin) = start_server().await;
    // Belgelenmiş, yönlendirilmeyen adres (TEST-NET-1): PROBE'lar karşıya ulaşmaz.
    let a = peer(&addr, pin, vec!["192.0.2.1".parse().unwrap()]).await;
    let mut b = peer(&addr, pin, vec!["192.0.2.2".parse().unwrap()]).await;
    befriend(&a, &b).await;
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], MonoClock::new()).await;
    assert!(matches!(ca, Err(WanError::NoPath)), "{ca:?}");
    assert!(matches!(cb, Err(WanError::Aborted(_))), "{cb:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_cannot_even_signal() {
    let (addr, pin) = start_server().await;
    let lo: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
    let a = peer(&addr, pin, lo.clone()).await;
    let b = peer(&addr, pin, lo).await;
    // Arkadaş değiller: sunucu sinyali iletmez.
    let r =
        a.rv.connect(b.id.public(), hello(), &MonoClock::new())
            .await;
    match r {
        Err(WanError::Signal(e)) => {
            assert_eq!(e.code(), Some(hop_proto::msg::ErrorCode::NotFriends))
        }
        other => panic!("{other:?}"),
    }
}

/// İki makine arasında elle çalıştırılır. Sunucu açık kayıtlı olmalı.
/// Kimlikler sabit tohumdan üretilir, iki taraf birbirini bilir.
///
/// ```text
/// (Linux)  HOP_SERVER=… HOP_PIN=… HOP_ROLE=accept cargo test -p hop-net --test rendezvous two_machines -- --ignored --nocapture
/// (Mac)    HOP_SERVER=… HOP_PIN=… HOP_ROLE=dial   cargo test -p hop-net --test rendezvous two_machines -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn two_machines() {
    let addr = std::env::var("HOP_SERVER").expect("HOP_SERVER");
    let pin = tls::parse_pin(&std::env::var("HOP_PIN").expect("HOP_PIN")).unwrap();
    let dial_side = std::env::var("HOP_ROLE").expect("HOP_ROLE") == "dial";
    let alice = Arc::new(Identity::from_secrets(&[1; 32], &[11; 32], 1));
    let bob = Arc::new(Identity::from_secrets(&[2; 32], &[22; 32], 1));
    let (me, other) = if dial_side {
        (alice, bob)
    } else {
        (bob, alice)
    };

    let (sig, ev) = SignalClient::start(SignalConfig::new(addr, pin), me.clone());
    sig.wait_connected(T).await.unwrap();
    let _ = sig.register(None, None).await; // ikinci çalıştırmada zaten kayıtlı
                                            // Karşı taraf kayıt olana kadar istek tekrarlanır; karşılıklı istek arkadaşlık kurar.
    timeout(Duration::from_secs(120), async {
        loop {
            use hop_net::signaling::RequestResult;
            match sig.friend_request(&other.peer_id().to_string()).await {
                Ok(RequestResult::Added(_)) => break,
                Err(e) if e.code() == Some(hop_proto::msg::ErrorCode::AlreadyFriends) => break,
                _ => {}
            }
            if !sig.friends().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("arkadaşlık kurulamadı");
    println!("arkadaşlık tamam");
    let (rv, mut incoming) = Rendezvous::new(sig.clone(), me.clone(), WanOptions::default());
    pump(rv.clone(), ev);
    let clock = MonoClock::new();
    println!(
        "ben {}, adaylar {:?}",
        me.peer_id(),
        hop_net::punch::local_ips()
    );

    if dial_side {
        // Karşı taraf çevrimiçi ve arkadaş olana kadar bekle.
        timeout(Duration::from_secs(60), async {
            loop {
                let f = sig.friends().await.unwrap();
                if f.iter().any(|f| f.online) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        })
        .await
        .expect("karşı taraf çevrimiçi olmadı");
        let t = std::time::Instant::now();
        let (c, _link) = rv.connect(other.public(), hello(), &clock).await.unwrap();
        println!("oturum kuruldu {:?}, karşı IP {}", t.elapsed(), c.peer_ip);
        let mut h = start(c, clock);
        for (i, wait) in [(1, 0u64), (2, 4_500), (3, 4_500)] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let t = std::time::Instant::now();
            send(&h, format!("ping {i}").as_bytes()).await;
            let r = next_message(&mut h).await;
            println!("{} ({:?})", String::from_utf8_lossy(&r), t.elapsed());
            assert_eq!(r, format!("pong ping {i}").as_bytes());
        }
        println!("3 mesaj, port değişimleri boyunca: tamam");
    } else {
        let inc = timeout(Duration::from_secs(120), incoming.recv())
            .await
            .expect("bağlantı isteği gelmedi")
            .unwrap();
        let (c, _link) = rv
            .accept(inc, &[other.public().clone()], hello(), &clock)
            .await
            .unwrap();
        println!("oturum kabul edildi, karşı IP {}", c.peer_ip);
        let mut h = start(c, clock);
        for _ in 0..3 {
            let m = next_message(&mut h).await;
            let mut reply = b"pong ".to_vec();
            reply.extend_from_slice(&m);
            send(&h, &reply).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        println!("3 mesaja cevap verildi");
    }
}

/// Faz 3.5: PROBE soketinin dış adresi aday olur (STUN) ve oturum boyunca açık kalan sinyal
/// bağı kontrol mesajlarını şifreli taşır.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srflx_candidates_and_signal_link() {
    use hop_core::control::{Candidate, CandidateKind, ControlMsg};
    use hop_core::stun::{attr, Class, Message};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Gözlenen kaynakla cevap veren STUN sunucusu.
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let stun = sock.local_addr().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let c = asked.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let (n, from) = sock.recv_from(&mut buf).await.unwrap();
            let Ok(req) = Message::decode(&buf[..n]) else {
                continue;
            };
            c.fetch_add(1, Ordering::SeqCst);
            let mut resp = Message::new(Class::Success, req.method, req.txid);
            resp.add_xor_address(attr::XOR_MAPPED_ADDRESS, from);
            sock.send_to(&resp.encode(None, true), from).await.unwrap();
        }
    });

    let (addr, pin) = start_server().await;
    let lo: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
    let a = peer_with_stun(&addr, pin, lo.clone(), Some(stun)).await;
    let mut b = peer_with_stun(&addr, pin, lo, Some(stun)).await;
    befriend(&a, &b).await;
    let clock = MonoClock::new();
    let rv_b = b.rv.clone();
    let known = vec![a.id.public().clone()];
    let accept = async {
        let inc = timeout(T, b.incoming.recv()).await.unwrap().unwrap();
        rv_b.accept(inc, &known, hello(), &clock).await
    };
    let (ra, rb) = tokio::join!(a.rv.connect(b.id.public(), hello(), &clock), accept);
    let ((ca, mut la), (cb, mut lb)) = (ra.unwrap(), rb.unwrap());
    assert_eq!(ca.peer_ip, cb.peer_ip);
    assert!(
        asked.load(Ordering::SeqCst) >= 2,
        "iki taraf da STUN'a sormalı"
    );

    // Bağ: A'dan B'ye ve geri, sunucu üzerinden (içerik şifreli).
    let msg = ControlMsg::Candidates {
        step: 0,
        candidates: vec![Candidate {
            kind: CandidateKind::ServerReflexive,
            addr: "203.0.113.5:4000".parse().unwrap(),
        }],
    };
    la.send(&msg).await.unwrap();
    assert_eq!(timeout(T, lb.recv()).await.unwrap().unwrap(), msg);
    lb.send(&msg).await.unwrap();
    assert_eq!(timeout(T, la.recv()).await.unwrap().unwrap(), msg);
}

fn relay_opts(ip: &str, relay: bool) -> WanOptions {
    WanOptions {
        candidate_ips: Some(vec![ip.parse().unwrap()]),
        probe_timeout: Duration::from_millis(1500),
        relay,
        ..WanOptions::default()
    }
}

async fn turn_server() -> (String, [u8; 32]) {
    start_server_with(Options {
        open_registration: true,
        turn: Some(hop_server::turn::TurnConfig {
            secret: "gizli".into(),
            urls: vec!["turn:203.0.113.9:3478?transport=udp".into()],
            ttl: Duration::from_secs(600),
        }),
        ..Options::default()
    })
    .await
}

/// Faz 3.7: doğrudan yol yoksa iki taraf da relay moduna geçer; her biri sunucudan kendi
/// TURN kimlik bilgisini alır.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_direct_path_falls_back_to_relay() {
    let (addr, pin) = turn_server().await;
    let a = peer_opts(&addr, pin, relay_opts("192.0.2.1", true)).await;
    let mut b = peer_opts(&addr, pin, relay_opts("192.0.2.2", true)).await;
    befriend(&a, &b).await;
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], MonoClock::new()).await;
    let (ca, cb) = (ca.unwrap(), cb.unwrap());
    let (ra, rb) = (ca.relay.expect("A relay"), cb.relay.expect("B relay"));
    let server: std::net::SocketAddr = "203.0.113.9:3478".parse().unwrap();
    assert_eq!((ra.server, rb.server), (server, server));
    assert_eq!((ca.peer_ip, cb.peer_ip), (server.ip(), server.ip()));
    // Kimlik bilgisi tarafa özel: kullanıcı adı `bitiş:peer_id`.
    assert!(ra.username.ends_with(&a.id.peer_id().to_string()));
    assert!(rb.username.ends_with(&b.id.peer_id().to_string()));
}

/// Doğrudan yol varken relay açık olsa da kullanılmaz.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_path_preferred_over_relay() {
    let (addr, pin) = turn_server().await;
    let a = peer_opts(&addr, pin, relay_opts("127.0.0.1", true)).await;
    let mut b = peer_opts(&addr, pin, relay_opts("127.0.0.1", true)).await;
    befriend(&a, &b).await;
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], MonoClock::new()).await;
    let (ca, cb) = (ca.unwrap(), cb.unwrap());
    assert!(ca.relay.is_none() && cb.relay.is_none());
    assert!(ca.peer_ip.is_loopback());
}

/// Karşıda relay kapalıysa kurulum açık bir hatayla biter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_refused_when_peer_disables_it() {
    let (addr, pin) = turn_server().await;
    let a = peer_opts(&addr, pin, relay_opts("192.0.2.1", true)).await;
    let mut b = peer_opts(&addr, pin, relay_opts("192.0.2.2", false)).await;
    befriend(&a, &b).await;
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], MonoClock::new()).await;
    // Karşının aday listesinde relay işareti yok: başlatan relay'e geçmeden açıkça vazgeçer.
    assert!(matches!(ca, Err(WanError::NoRelay(_))), "{ca:?}");
    assert!(matches!(cb, Err(WanError::Aborted(_))), "{cb:?}");
}

/// Sunucuda TURN yoksa: doğrudan yol bulunamadı hatası, relay sebebiyle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_unavailable_on_server() {
    let (addr, pin) = start_server().await;
    let a = peer_opts(&addr, pin, relay_opts("192.0.2.1", true)).await;
    let mut b = peer_opts(&addr, pin, relay_opts("192.0.2.2", true)).await;
    befriend(&a, &b).await;
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], MonoClock::new()).await;
    assert!(matches!(ca, Err(WanError::NoRelay(_))), "{ca:?}");
    assert!(matches!(cb, Err(WanError::Aborted(_))), "{cb:?}");
}

/// Tanılama seçeneği: doğrudan yol olsa da relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn force_relay_skips_direct_path() {
    let (addr, pin) = turn_server().await;
    let mut o = relay_opts("127.0.0.1", true);
    o.force_relay = true;
    let a = peer_opts(&addr, pin, o).await;
    let mut b = peer_opts(&addr, pin, relay_opts("127.0.0.1", true)).await;
    befriend(&a, &b).await;
    let t0 = std::time::Instant::now();
    let (ca, cb) = dial(&a, &mut b, vec![a.id.public().clone()], MonoClock::new()).await;
    assert!(ca.unwrap().relay.is_some() && cb.unwrap().relay.is_some());
    assert!(t0.elapsed() < Duration::from_secs(1), "PROBE beklenmemeli");
}
