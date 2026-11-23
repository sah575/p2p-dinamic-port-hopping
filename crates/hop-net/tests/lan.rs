//! Gerçek soketlerle uçtan uca LAN testi (localhost).

use std::time::Duration;

use hop_core::config::{Mode, SessionParams};
use hop_core::control::Transport;
use hop_core::handshake::LocalHello;
use hop_core::identity::Identity;
use hop_core::session::{CloseReason, Session};
use hop_net::driver::{self, Command, Event, SessionHandle};
use hop_net::lan::{self, LanError, LanListener};
use hop_net::MonoClock;
use tokio::sync::oneshot;
use tokio::time::timeout;

fn hello_with(mode: Mode) -> LocalHello {
    LocalHello {
        params: SessionParams {
            interval_ms: 2_000,
            heartbeat_ms: 500,
            start_delay_ms: 500,
            mode,
            ..SessionParams::desktop()
        },
        caps: hop_core::handshake::Capabilities {
            ipv6: false,
            tcp_direct: true,
        },
    }
}

fn hello() -> LocalHello {
    hello_with(Mode::Udp)
}

fn start(c: lan::Connected, clock: MonoClock) -> SessionHandle {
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

/// Sıradaki sohbet mesajını bekler (adım/sessizlik olaylarını atlar).
async fn next_message(h: &mut SessionHandle) -> Vec<u8> {
    timeout(Duration::from_secs(5), async {
        loop {
            match h.events.recv().await {
                Some(Event::Message(m)) => return m,
                Some(Event::Closed(r)) => panic!("oturum kapandı: {r:?}"),
                Some(_) => {}
                None => panic!("olay kanalı kapandı"),
            }
        }
    })
    .await
    .expect("mesaj zamanında gelmedi")
}

async fn status(h: &SessionHandle) -> hop_core::session::Status {
    let (tx, rx) = oneshot::channel();
    h.commands.send(Command::Status(tx)).await.unwrap();
    rx.await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_chat_across_port_hops_on_localhost() {
    chat_across_port_hops(Mode::Udp, Some(Transport::Udp)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_chat_across_port_hops_on_localhost() {
    chat_across_port_hops(Mode::Tcp, Some(Transport::Tcp)).await;
}

/// AUTO: taşıma adım adım değişebilir; mesajlar ve kapanış yine de çalışmalı.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_chat_across_port_hops_on_localhost() {
    chat_across_port_hops(Mode::Auto, None).await;
}

async fn chat_across_port_hops(mode: Mode, expected: Option<Transport>) {
    if let Some(path) = std::env::var_os("HOP_TEST_LOG") {
        let file = std::fs::File::create(path).unwrap();
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .try_init();
    }
    let clock = MonoClock::new();
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);

    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let bob_contacts = vec![alice.public().clone()];

    let bob_side = {
        let bob_id = Identity::from_secrets(
            &bob.export_secrets().sign_seed,
            &bob.export_secrets().noise_private,
            1,
        );
        tokio::spawn(async move {
            listener
                .accept(&bob_id, &bob_contacts, hello_with(mode), &clock)
                .await
        })
    };
    let a = lan::connect(addr, &alice, bob.public(), hello_with(mode), &clock)
        .await
        .unwrap();
    let b = bob_side.await.unwrap().unwrap();
    assert_eq!(b.established.remote_peer_id, alice.peer_id());

    let mut ha = start(a, clock);
    let mut hb = start(b, clock);

    ha.commands
        .send(Command::Send(b"merhaba bob".to_vec()))
        .await
        .unwrap();
    assert_eq!(next_message(&mut hb).await, b"merhaba bob");
    hb.commands
        .send(Command::Send(b"selam alice".to_vec()))
        .await
        .unwrap();
    assert_eq!(next_message(&mut ha).await, b"selam alice");

    let first = status(&ha).await;
    if let Some(t) = expected {
        assert_eq!(first.transport, t);
    }

    // İki port değişimi bekle (adım 0 epoch'ta, ~500 ms sonra başlar), sonra tekrar konuş.
    tokio::time::sleep(Duration::from_millis(5_000)).await;
    let later = status(&ha).await;
    assert!(later.step >= first.step + 2, "{first:?} → {later:?}");
    assert_ne!(later.local_port, first.local_port);

    let big = vec![b'x'; 5_000];
    ha.commands.send(Command::Send(big.clone())).await.unwrap();
    assert_eq!(next_message(&mut hb).await, big);

    let before_close = status(&hb).await;
    ha.commands.send(Command::Close).await.unwrap();
    let mut seen = Vec::new();
    let closed = timeout(Duration::from_secs(3), async {
        loop {
            match hb.events.recv().await {
                Some(Event::Closed(r)) => return Some(r),
                Some(e) => seen.push(e),
                None => return None,
            }
        }
    })
    .await;
    if !matches!(closed, Ok(Some(CloseReason::Remote))) {
        let after = status(&hb).await;
        panic!(
            "B kapanışı almadı: {closed:?}\nkapanıştan önce B: {before_close:?}\nsonra B: {after:?}\nB olayları: {seen:?}"
        );
    }
}

#[tokio::test]
async fn unknown_peer_is_rejected() {
    let clock = MonoClock::new();
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let bob_pub = bob.public().clone();

    // Bob'un kişi listesi boş.
    let bob_side = tokio::spawn(async move { listener.accept(&bob, &[], hello(), &clock).await });
    let _ = lan::connect(addr, &alice, &bob_pub, hello(), &clock).await;
    assert!(matches!(
        bob_side.await.unwrap(),
        Err(LanError::UnknownPeer(_))
    ));
}

/// Eşleştirme: iki tarafta aynı doğrulama kodu; iki onayla eşleşir ve eşleşme sonrası
/// kimliklerle normal (IK) oturum kurulabilir.
#[tokio::test]
async fn pairing_with_matching_codes_then_session() {
    let clock = MonoClock::new();
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();

    let bob_secrets = bob.export_secrets();
    let (seed, noise) = (*bob_secrets.sign_seed, *bob_secrets.noise_private);
    let bob_side = tokio::spawn(async move {
        let bob = Identity::from_secrets(&seed, &noise, 1);
        listener.accept_pairing(&bob, &clock).await
    });
    let a = lan::pair_connect(addr, &alice, &clock).await.unwrap();
    let b = bob_side.await.unwrap().unwrap();

    assert_eq!(a.sas, b.sas, "iki ekranda aynı kod görünmeli");
    assert_eq!(a.sas.to_string().len(), 6);
    assert_eq!(&a.remote, bob.public());
    assert_eq!(&b.remote, alice.public());
    assert_eq!(b.remote_peer_id, alice.peer_id());

    let alice_learned = a.remote.clone();
    let (ra, rb) = tokio::join!(a.exchange_decision(true), b.exchange_decision(true));
    assert!(ra.unwrap() && rb.unwrap());

    // Eşleştirmede öğrenilen kimlikle normal oturum.
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let bob_knows = vec![alice.public().clone()];
    let bob_side = tokio::spawn(async move {
        let bob = Identity::from_secrets(&seed, &noise, 1);
        listener.accept(&bob, &bob_knows, hello(), &clock).await
    });
    lan::connect(addr, &alice, &alice_learned, hello(), &clock)
        .await
        .unwrap();
    assert!(bob_side.await.unwrap().is_ok());
}

/// Bir taraf reddederse iki taraf da "eşleşmedi" sonucunu alır.
#[tokio::test]
async fn pairing_rejected_by_one_side() {
    let clock = MonoClock::new();
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let bob_side = tokio::spawn(async move { listener.accept_pairing(&bob, &clock).await });
    let a = lan::pair_connect(addr, &alice, &clock).await.unwrap();
    let b = bob_side.await.unwrap().unwrap();
    let (ra, rb) = tokio::join!(a.exchange_decision(true), b.exchange_decision(false));
    assert!(!ra.unwrap());
    assert!(!rb.unwrap());
}

/// Eşleştirme portuna normal oturum (IK) gelirse ya da tersi, el sıkışma başarısız olur.
#[tokio::test]
async fn pairing_and_session_handshakes_do_not_mix() {
    let clock = MonoClock::new();
    let alice = Identity::generate(1);
    let bob = Identity::generate(1);
    let listener = LanListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let bob_pub = bob.public().clone();
    let bob_side = tokio::spawn(async move { listener.accept_pairing(&bob, &clock).await });
    let _ = lan::connect(addr, &alice, &bob_pub, hello(), &clock).await;
    assert!(bob_side.await.unwrap().is_err());
}
