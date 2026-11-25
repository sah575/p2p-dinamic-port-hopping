//! Çok oturumlu düğüm (Faz 4.1): gerçek hop-server (bellekte), localhost, üç kullanıcı.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hop_app::chat::{ChatMode, SessionEvent, SessionOpts};
use hop_app::messages::Mailbox;
use hop_app::node::{Node, NodeEvent, NodeOpts, SendOutcome};
use hop_app::store::{KeyStore, Store};
use hop_app::wan;
use hop_core::config::{Mode, SessionParams};
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::Identity;
use hop_proto::tls;
use hop_server::db::Db;
use hop_server::server::{serve, Options, Server};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_rustls::TlsAcceptor;

const T: Duration = Duration::from_secs(20);

async fn start_server() -> (String, [u8; 32]) {
    // Adaylar yalnızca localhost (testte yönlendirme tablosu kullanılmaz).
    std::env::set_var("HOP_CANDIDATES", "127.0.0.1");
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
        Options {
            open_registration: true,
            ..Options::default()
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(serve(listener, server));
    (addr, pin)
}

/// Kimlik + sunucu + hesap.
async fn user(tag: &str, nick: &str, addr: &str, pin: [u8; 32]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hop-app-{tag}-{nick}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(dir.clone());
    store
        .save_identity(&Identity::generate(1), KeyStore::File)
        .unwrap();
    store.set_server(addr, &pin).unwrap();
    let r = wan::connect(&store).await.unwrap();
    r.sig.register(None, Some(nick)).await.unwrap();
    r.close().await;
    dir
}

async fn befriend(a: &Path, b: &Path) {
    let (sa, sb) = (Store::new(a.to_path_buf()), Store::new(b.to_path_buf()));
    let ra = wan::connect(&sa).await.unwrap();
    let rb = wan::connect(&sb).await.unwrap();
    let ida = ra.identity.peer_id().to_string();
    let idb = rb.identity.peer_id().to_string();
    ra.sig.friend_request(&idb).await.unwrap();
    rb.sig.respond(&ida, true).await.unwrap().unwrap();
    for (s, r) in [(&sa, &ra), (&sb, &rb)] {
        for f in r.sig.friends().await.unwrap() {
            wan::pin(s, &f.info).unwrap();
        }
    }
    ra.close().await;
    rb.close().await;
}

fn opts() -> NodeOpts {
    NodeOpts {
        hello: LocalHello {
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
        },
        session: SessionOpts::default(),
        accept_incoming: true,
        auto_deliver: true,
    }
}

fn peer_of(dir: &Path) -> String {
    Store::new(dir.to_path_buf())
        .load_identity()
        .unwrap()
        .peer_id()
        .to_string()
}

/// `f` bir değer döndürene kadar olayları okur.
async fn wait<T>(
    ev: &mut UnboundedReceiver<NodeEvent>,
    what: &str,
    mut f: impl FnMut(&NodeEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(T, async {
        loop {
            let e = ev.recv().await.expect("düğüm bitti");
            if let Some(v) = f(&e) {
                return v;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("zamanında gelmedi: {what}"))
}

fn message_from(e: &NodeEvent, from: &str) -> Option<String> {
    match e {
        NodeEvent::Session {
            peer,
            event: SessionEvent::Message { text, .. },
            ..
        } if peer == from => Some(text.clone()),
        _ => None,
    }
}

/// Bir düğüm aynı anda iki kişiyle sohbet eder; mesajlar doğru kişiye gider, makbuz gelir.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_node_two_sessions_at_once() {
    let (addr, pin) = start_server().await;
    let a = user("multi", "anna", &addr, pin).await;
    let b = user("multi", "berk", &addr, pin).await;
    let c = user("multi", "cem", &addr, pin).await;
    befriend(&a, &b).await;
    befriend(&a, &c).await;
    let (pa, pb, pc) = (peer_of(&a), peer_of(&b), peer_of(&c));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    let (nc, mut ec) = Node::start(c.clone(), opts()).await.unwrap();

    let to_b = na.connect(&pb, ChatMode::Chat).await.unwrap();
    let to_c = na.connect(&pc, ChatMode::Chat).await.unwrap();
    to_b.send("berk'e").await.unwrap();
    to_c.send("cem'e").await.unwrap();
    assert_eq!(
        wait(&mut eb, "B mesajı", |e| message_from(e, &pa)).await,
        "berk'e"
    );
    assert_eq!(
        wait(&mut ec, "C mesajı", |e| message_from(e, &pa)).await,
        "cem'e"
    );
    // Cevaplar açık oturumlardan (yeni oturum kurulmaz).
    assert!(matches!(
        nb.send(&pa, "anna'ya berk'ten").await.unwrap(),
        SendOutcome::Sent(_)
    ));
    assert!(matches!(
        nc.send(&pa, "anna'ya cem'den").await.unwrap(),
        SendOutcome::Sent(_)
    ));
    let mut got = Vec::new();
    wait(&mut ea, "A'ya iki cevap", |e| {
        if let Some(t) = message_from(e, &pb).or_else(|| message_from(e, &pc)) {
            got.push(t);
        }
        (got.len() == 2).then_some(())
    })
    .await;
    got.sort();
    assert_eq!(got, vec!["anna'ya berk'ten", "anna'ya cem'den"]);
    // Makbuzlar giden kutusunda.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mb = Mailbox::new(&a);
    assert!(mb.undelivered(&pb).unwrap().is_empty());
    assert!(mb.undelivered(&pc).unwrap().is_empty());
    for n in [&na, &nb, &nc] {
        n.shutdown().await;
    }
}

/// İki taraf aynı anda birbirine bağlanır: tek oturum kurulur, iki taraf da kullanabilir.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_connect_yields_one_session() {
    let (addr, pin) = start_server().await;
    let a = user("simul", "ayse", &addr, pin).await;
    let b = user("simul", "bora", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    let (ra, rb) = tokio::join!(
        na.connect(&pb, ChatMode::Chat),
        nb.connect(&pa, ChatMode::Chat)
    );
    let (sa, sb) = (ra.unwrap(), rb.unwrap());
    sa.send("a→b").await.unwrap();
    sb.send("b→a").await.unwrap();
    assert_eq!(wait(&mut eb, "B", |e| message_from(e, &pa)).await, "a→b");
    assert_eq!(wait(&mut ea, "A", |e| message_from(e, &pb)).await, "b→a");
    // Her iki tarafta da bu kişiyle tek oturum açıldı.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ups = |ev: &mut UnboundedReceiver<NodeEvent>| {
        let mut n = 0;
        while let Ok(e) = ev.try_recv() {
            if matches!(e, NodeEvent::SessionUp { .. }) {
                n += 1;
            }
        }
        n
    };
    assert_eq!(ups(&mut ea) + ups(&mut eb), 0, "fazladan oturum açılmamalı");
    na.shutdown().await;
    nb.shutdown().await;
}

/// Çevrimdışı arkadaşa yazılan mesaj kuyruğa girer; arkadaş çevrimiçi olunca düğüm
/// kendiliğinden teslim eder (makbuzla ✓✓).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_message_delivered_when_friend_comes_online() {
    let (addr, pin) = start_server().await;
    let a = user("queue", "asli", &addr, pin).await;
    let b = user("queue", "baris", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    assert_eq!(
        na.send(&pb, "sen yokken").await.unwrap(),
        SendOutcome::Queued { delivering: false }
    );
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    assert_eq!(
        wait(&mut eb, "kuyruktaki mesaj", |e| message_from(e, &pa)).await,
        "sen yokken"
    );
    wait(&mut ea, "makbuz", |e| {
        matches!(
            e,
            NodeEvent::Session {
                event: SessionEvent::Delivered { .. },
                ..
            }
        )
        .then_some(())
    })
    .await;
    assert!(Mailbox::new(&a).undelivered(&pb).unwrap().is_empty());
    assert_eq!(Mailbox::new(&b).inbox(&pa).unwrap().len(), 1);
    na.shutdown().await;
    nb.shutdown().await;
}

/// Kişi listesinde olmayan biri bağlanamaz; listede olmayan kişiye bağlanılamaz.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_are_refused() {
    let (addr, pin) = start_server().await;
    let a = user("stranger", "alp", &addr, pin).await;
    let b = user("stranger", "bulut", &addr, pin).await;
    let pb = peer_of(&b);
    let (na, _ea) = Node::start(a.clone(), opts()).await.unwrap();
    let err = na.connect(&pb, ChatMode::Chat).await.unwrap_err();
    assert!(err.to_string().contains("kişi listesinde yok"), "{err}");
    na.shutdown().await;
}
