//! Sürücüde adım başı STUN (Faz 3.4): gerçek soketler, localhost, sahte STUN sunucusu.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hop_core::config::{Mode, SessionParams};
use hop_core::control::CandidateKind;
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::Identity;
use hop_core::session::Session;
use hop_core::stun::{attr, Class, Message};
use hop_net::driver::{self, Command, DriverOptions, Event, SessionHandle};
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

/// Binding'e gözlenen kaynakla cevap veren sunucu; kaç istek geldiğini sayar.
async fn stun_server() -> (SocketAddr, Arc<AtomicUsize>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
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
    (addr, count)
}

fn start(c: Connected, clock: MonoClock, stun: SocketAddr) -> SessionHandle {
    let e = c.established;
    let session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        c.peer_ip,
        c.epoch_ms,
        clock.now_ms(),
    );
    driver::spawn_with(
        session,
        c.peer_ip,
        clock,
        DriverOptions {
            stun: Some(stun),
            ..DriverOptions::default()
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn driver_learns_reflexive_address_every_step() {
    let (stun, requests) = stun_server().await;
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
    let mut ha = start(ca.unwrap(), clock, stun);
    let mut hb = start(cb.unwrap(), clock, stun);

    // ~4 adım boyunca: her iki tarafta her adım için STUN adayı ve iki yönde mesaj.
    let mut a_steps = Vec::new();
    let mut b_got = Vec::new();
    let mut sent = 0;
    let end = tokio::time::Instant::now() + Duration::from_millis(8_500);
    let mut tick = tokio::time::interval(Duration::from_millis(1_500));
    while tokio::time::Instant::now() < end {
        tokio::select! {
            _ = tick.tick() => {
                ha.commands.send(Command::Send(format!("m{sent}").into_bytes())).await.unwrap();
                sent += 1;
            }
            Some(ev) = ha.events.recv() => {
                if let Event::LocalCandidates { step, candidates } = ev {
                    assert_eq!(candidates[0].kind, CandidateKind::ServerReflexive);
                    assert!(candidates[0].addr.ip().is_loopback());
                    a_steps.push(step);
                }
            }
            Some(ev) = hb.events.recv() => {
                match ev {
                    Event::Message(m) => b_got.push(m),
                    Event::Closed(r) => panic!("oturum kapandı: {r:?}"),
                    _ => {}
                }
            }
        }
    }
    println!(
        "A'nın aday bildirdiği adımlar: {a_steps:?}; STUN isteği: {}",
        requests.load(Ordering::SeqCst)
    );
    a_steps.dedup();
    assert!(a_steps.len() >= 4, "her adımda aday: {a_steps:?}");
    assert!(a_steps.windows(2).all(|w| w[1] == w[0] + 1), "{a_steps:?}");
    // Cevap gelince yeniden gönderme durur: yol başına bir istek (iki taraf, ~5 adım).
    let reqs = requests.load(Ordering::SeqCst);
    assert!(reqs <= 2 * (a_steps.len() + 1), "gereksiz STUN: {reqs}");
    // STUN cevapları veri paketleriyle karışmadı: mesajlar (bir kayıp payıyla) geldi.
    assert!(b_got.len() + 1 >= sent, "{} / {sent}", b_got.len());
    let _ = timeout(Duration::from_secs(1), ha.commands.send(Command::Close)).await;
}
