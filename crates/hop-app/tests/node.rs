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
use hop_core::control::ConfigChanges;
use hop_core::handshake::{Capabilities, LocalHello};
use hop_core::identity::Identity;
use hop_core::session::ConfigEvent;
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
        watch_network: false,
        msg_ttl_s: hop_app::messages::DEFAULT_TTL_S,
        accept_files_dir: None,
    }
}

fn mailbox_of(dir: &Path) -> Mailbox {
    Mailbox::new(dir, &Store::new(dir.to_path_buf()).load_identity().unwrap())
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
    let mb = mailbox_of(&a);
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
    assert!(mailbox_of(&a).undelivered(&pb).unwrap().is_empty());
    // Gelen mesaj diske yazılmaz (Faz 5.2), düğümün geçmişinde durur.
    let h = nb.history(&pa).await;
    assert_eq!(
        (h.len(), h[0].incoming, h[0].text.as_str()),
        (1, true, "sen yokken")
    );
    assert!(!b.join("inbox").exists());
    na.shutdown().await;
    nb.shutdown().await;
}

/// Karşı kendi kuyruğunu teslim ederken gönderilen mesaj karşıya ulaşır; "kuyrukta,
/// çevrimdışı" sayılmaz (gelen oturum kabul aşamasındayken önceden `delivering: false`
/// dönüyordu ve `hop send` hemen "kuyrukta" diyordu).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_during_incoming_delivery_is_delivering() {
    let (addr, pin) = start_server().await;
    let a = user("crossq", "asli", &addr, pin).await;
    let b = user("crossq", "baris", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    na.send(&pb, "sen yokken").await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    // Aslı'nın teslim oturumu Barış'a geldi; oturum hâlâ açıkken Barış yazıyor.
    wait(&mut eb, "kuyruktaki mesaj", |e| message_from(e, &pa)).await;
    // Açık oturumdan hemen gider ya da (oturum kabul aşamasındaysa) "teslim ediliyor" kuyruğa
    // girer; ikisinde de "kuyrukta, çevrimdışı" sayılmamalı.
    let out = nb.send(&pa, "barıştan hemen").await.unwrap();
    assert!(
        matches!(
            out,
            SendOutcome::Sent(_) | SendOutcome::Queued { delivering: true }
        ),
        "{out:?}"
    );
    assert_eq!(
        wait(&mut ea, "barışın mesajı", |e| message_from(e, &pb)).await,
        "barıştan hemen"
    );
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

/// Faz 4.2: uyanınca sohbet kapatılır ve yeni el sıkışmayla kendiliğinden kurulur; sonra
/// mesajlar açık oturumdan gider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wake_reconnects_chat() {
    use hop_app::netwatch::NetChange;
    let (addr, pin) = start_server().await;
    let a = user("wake", "ahu", &addr, pin).await;
    let b = user("wake", "bekir", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    na.connect(&pb, ChatMode::Chat).await.unwrap();
    wait(&mut ea, "ilk oturum", |e| {
        matches!(e, NodeEvent::SessionUp { .. }).then_some(())
    })
    .await;

    na.network_changed(NetChange::Woke {
        slept: Duration::from_secs(120),
    })
    .await;
    wait(&mut ea, "uyanma bildirimi", |e| {
        matches!(e, NodeEvent::Woke { .. }).then_some(())
    })
    .await;
    wait(&mut ea, "yeniden bağlanma", |e| {
        matches!(e, NodeEvent::Reconnecting { attempt: 1, .. }).then_some(())
    })
    .await;
    wait(&mut ea, "yeni oturum", |e| {
        matches!(e, NodeEvent::SessionUp { .. }).then_some(())
    })
    .await;
    assert!(matches!(
        na.send(&pb, "uyandım").await.unwrap(),
        SendOutcome::Sent(_)
    ));
    assert_eq!(
        wait(&mut eb, "yeni oturumdan mesaj", |e| message_from(e, &pa)).await,
        "uyandım"
    );
    na.shutdown().await;
    nb.shutdown().await;
}

/// Ağ değişikliği bildirimi sağlam bir oturumu bozmaz (yol sınanır, sürer).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_change_keeps_healthy_session() {
    use hop_app::netwatch::NetChange;
    let (addr, pin) = start_server().await;
    let a = user("netchg", "aras", &addr, pin).await;
    let b = user("netchg", "bade", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    let s = na.connect(&pb, ChatMode::Chat).await.unwrap();
    na.network_changed(NetChange::Addresses {
        before: vec!["192.168.1.108".parse().unwrap()],
        after: vec!["10.134.187.140".parse().unwrap()],
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    s.send("hâlâ buradayım").await.unwrap();
    assert_eq!(
        wait(&mut eb, "mesaj", |e| message_from(e, &pa)).await,
        "hâlâ buradayım"
    );
    // Oturum kopmadı, yeniden bağlanma olmadı.
    while let Ok(e) = ea.try_recv() {
        assert!(
            !matches!(
                e,
                NodeEvent::SessionDown { .. } | NodeEvent::Reconnecting { .. }
            ),
            "{e:?}"
        );
    }
    na.shutdown().await;
    nb.shutdown().await;
}

/// Karşı taraf kapatınca yeniden bağlanılmaz.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_close_does_not_reconnect() {
    let (addr, pin) = start_server().await;
    let a = user("rclose", "ada", &addr, pin).await;
    let b = user("rclose", "bilge", &addr, pin).await;
    befriend(&a, &b).await;
    let pb = peer_of(&b);
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, _eb) = Node::start(b.clone(), opts()).await.unwrap();
    let s = na.connect(&pb, ChatMode::Chat).await.unwrap();
    let sb = nb.session(&peer_of(&a)).await.expect("B'de oturum");
    sb.close().await;
    wait(&mut ea, "oturum bitti", |e| {
        matches!(e, NodeEvent::SessionDown { .. }).then_some(())
    })
    .await;
    assert!(s.is_closed() || s.status().await.is_none());
    tokio::time::sleep(Duration::from_secs(3)).await;
    while let Ok(e) = ea.try_recv() {
        assert!(!matches!(e, NodeEvent::Reconnecting { .. }), "{e:?}");
    }
    na.shutdown().await;
    nb.shutdown().await;
}

/// Gerçek denemede bulunan (Wi‑Fi kapatıldı): kopan sohbet yeniden kurulurken karşıya
/// ulaşılamıyorsa deneme hakları saniyeler içinde tükeniyordu. Karşı taraf çevrimdışıyken
/// beklenir, deneme harcanmaz; geri gelince sohbet kendiliğinden kurulur ve kesintide
/// yazılan mesaj gider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_waits_for_peer_to_return() {
    use hop_app::netwatch::NetChange;
    let (addr, pin) = start_server().await;
    let a = user("rewait", "arda", &addr, pin).await;
    let b = user("rewait", "buse", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, _eb) = Node::start(b.clone(), opts()).await.unwrap();
    na.connect(&pb, ChatMode::Chat).await.unwrap();
    // B gider (uygulama kapandı); A aynı anda uyanır → oturum yeniden kurulacak.
    nb.shutdown().await;
    na.network_changed(NetChange::Woke {
        slept: Duration::from_secs(60),
    })
    .await;
    wait(&mut ea, "B çevrimdışı", |e| {
        matches!(e, NodeEvent::Presence { online: false, .. }).then_some(())
    })
    .await;
    // Kesintide yazılan mesaj kuyruğa girer.
    let out = na.send(&pb, "sen yokken yazdım").await.unwrap();
    assert!(matches!(out, SendOutcome::Queued { .. }), "{out:?}");
    // 8 sn beklenir: vazgeçilmez.
    tokio::time::sleep(Duration::from_secs(8)).await;
    while let Ok(e) = ea.try_recv() {
        assert!(!matches!(e, NodeEvent::ReconnectGaveUp { .. }), "{e:?}");
    }
    // B geri gelir: sohbet kurulur, kuyruktaki mesaj gider.
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    assert_eq!(
        wait(&mut eb, "kuyruktaki mesaj", |e| message_from(e, &pa)).await,
        "sen yokken yazdım"
    );
    wait(&mut ea, "yeni oturum", |e| {
        matches!(e, NodeEvent::SessionUp { .. }).then_some(())
    })
    .await;
    na.shutdown().await;
    nb.shutdown().await;
}

/// Faz 4.4: QR ile eşleştirme. A daveti gösterir, B okur: istek kendiliğinden kabul edilir,
/// iki taraf birbirini doğrulanmış kaydeder (önceden arkadaş değiller) ve konuşabilirler.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_pairing_end_to_end() {
    let (addr, pin) = start_server().await;
    let a = user("qr", "asya", &addr, pin).await;
    let b = user("qr", "baran", &addr, pin).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();

    let offer = na.pair_offer().unwrap();
    assert!(offer.uri.starts_with("hop2://pair?"), "{}", offer.uri);
    let name = nb.pair_join(&offer.uri).await.unwrap();
    assert_eq!(name, "asya", "nickname QR'dan");
    let paired = wait(&mut ea, "A'da eşleşme", |e| match e {
        NodeEvent::Paired { peer, name } => Some((peer.clone(), name.clone())),
        _ => None,
    })
    .await;
    assert_eq!(paired, (pb.clone(), "baran".to_string()));
    wait(&mut eb, "B'de arkadaşlık", |e| {
        matches!(e, NodeEvent::FriendAdded { .. }).then_some(())
    })
    .await;
    // İki tarafta da doğrulanmış kişi.
    let ca = Store::new(a.clone())
        .contact("baran")
        .unwrap()
        .expect("A'da kişi");
    let cb = Store::new(b.clone())
        .contact("asya")
        .unwrap()
        .expect("B'de kişi");
    assert!(ca.verified && cb.verified);
    assert_eq!(cb.source, hop_app::store::Source::Qr);
    // Konuşabilirler.
    let s = nb.connect(&pa, ChatMode::Chat).await.unwrap();
    s.send("QR'la geldim").await.unwrap();
    assert_eq!(
        wait(&mut ea, "mesaj", |e| message_from(e, &pb)).await,
        "QR'la geldim"
    );
    na.shutdown().await;
    nb.shutdown().await;
}

/// Kod tek kullanımlık; değiştirilmiş kod kendiliğinden kabul edilmez (normal istek olur);
/// başka sunucunun QR'ı reddedilir.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_pairing_rejects_reuse_tampering_and_other_server() {
    let (addr, pin) = start_server().await;
    let a = user("qrbad", "aksel", &addr, pin).await;
    let b = user("qrbad", "begum", &addr, pin).await;
    let c = user("qrbad", "canan", &addr, pin).await;
    let d = user("qrbad", "deniz", &addr, pin).await;
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, _eb) = Node::start(b.clone(), opts()).await.unwrap();
    let (nc, _ec) = Node::start(c.clone(), opts()).await.unwrap();
    let (nd, _ed) = Node::start(d.clone(), opts()).await.unwrap();
    let offer = na.pair_offer().unwrap();

    // B kullanır: eşleşme.
    nb.pair_join(&offer.uri).await.unwrap();
    wait(&mut ea, "B ile eşleşme", |e| {
        matches!(e, NodeEvent::Paired { .. }).then_some(())
    })
    .await;
    // C aynı QR'ı okur: kod harcanmış → kendiliğinden kabul yok, normal istek.
    nc.pair_join(&offer.uri).await.unwrap();
    let from = wait(&mut ea, "C'nin isteği", |e| match e {
        NodeEvent::FriendRequest(p) => Some(p.nickname.clone()),
        NodeEvent::Paired { name, .. } => panic!("ikinci kullanım eşleşmemeli: {name}"),
        _ => None,
    })
    .await;
    assert_eq!(from.as_deref(), Some("canan"));

    // D yeni bir davetin kodunu değiştirir: normal istek.
    let offer2 = na.pair_offer().unwrap();
    let t = offer2
        .uri
        .split("&t=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let mut bytes = data_encoding::BASE64URL_NOPAD.decode(t.as_bytes()).unwrap();
    bytes[0] ^= 1;
    let forged = offer2
        .uri
        .replace(t, &data_encoding::BASE64URL_NOPAD.encode(&bytes));
    nd.pair_join(&forged).await.unwrap();
    wait(&mut ea, "D'nin isteği", |e| match e {
        NodeEvent::FriendRequest(p) if p.nickname.as_deref() == Some("deniz") => Some(()),
        NodeEvent::Paired { name, .. } => panic!("değiştirilmiş kod eşleşmemeli: {name}"),
        _ => None,
    })
    .await;

    // Başka sunucu.
    let other = offer2.uri.replace(&addr, "203.0.113.9:443");
    let err = nd.pair_join(&other).await.unwrap_err();
    assert!(err.to_string().contains("başka bir sunucu"), "{err}");
    for n in [&na, &nb, &nc, &nd] {
        n.shutdown().await;
    }
}

/// Faz 4.5: masaüstünün kullandığı hesap/arkadaşlık işlemleri (arama, istek, bekleyenler,
/// kabul, ayrıntı, doğrulama) veri döner ve kişiyi sabitler.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_find_request_accept_verify() {
    use hop_app::account;
    let (addr, pin) = start_server().await;
    let a = user("acct", "ali", &addr, pin).await;
    let b = user("acct", "banu", &addr, pin).await;
    let (sa, sb) = (Store::new(a.clone()), Store::new(b.clone()));
    let (ra, rb) = (
        wan::connect(&sa).await.unwrap(),
        wan::connect(&sb).await.unwrap(),
    );
    let ida = sa.load_identity().unwrap();

    let f = account::find(&ra.sig, &sa, &ida, "banu")
        .await
        .unwrap()
        .expect("bulunmalı");
    assert_eq!(f.nickname, "banu");
    assert_eq!(
        f.safety_number.chars().filter(char::is_ascii_digit).count(),
        25
    );
    assert!(f.contact.is_none());
    assert!(!f.friend);
    assert!(account::find(&ra.sig, &sa, &ida, "yok_boyle")
        .await
        .unwrap()
        .is_none());

    let (name, added) = account::request(&ra.sig, &sa, "banu").await.unwrap();
    assert_eq!((name.as_str(), added), ("banu", None));
    let pend = account::requests(&rb.sig, &sb).await.unwrap();
    assert_eq!(pend.len(), 1);
    assert!(pend[0].incoming && pend[0].warning.is_none());
    assert_eq!(pend[0].nickname.as_deref(), Some("ali"));
    let got = account::respond(&rb.sig, &sb, &pend[0].peer_id, true)
        .await
        .unwrap();
    // ali'nin bağlantısı (ra) açık: kabul eden taraf onu çevrimiçi görür.
    assert_eq!(got, Some(("ali".to_string(), true)));
    // Kişi listesinde ve artık sunucuda da arkadaş.
    let f = account::find(&ra.sig, &sa, &ida, "banu")
        .await
        .unwrap()
        .unwrap();
    assert!(f.friend && f.contact.is_some());

    // Ayrıntı: iki tarafta aynı güvenlik numarası; doğrulama işareti.
    let idb = sb.load_identity().unwrap();
    let da = account::detail(&sa, ida.public(), &idb.peer_id().to_string()).unwrap();
    let db = account::detail(&sb, idb.public(), &ida.peer_id().to_string()).unwrap();
    assert_eq!(da.safety_number, db.safety_number);
    assert!(!da.contact.verified);
    account::set_verified(&sa, &idb.peer_id().to_string(), true).unwrap();
    assert!(sa.contact("banu").unwrap().unwrap().verified);
    ra.close().await;
    rb.close().await;
}

/// İki düğüm de açıkken kurulan arkadaşlıkta (masaüstünden istek + kabul) taraflar
/// birbirini hemen çevrimiçi görür ve mesaj kuyrukta kalmadan gider. Önceden yeni
/// arkadaş yeniden başlatana kadar çevrimdışı sanılıyordu (gerçek kullanımda bulundu).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_friend_is_online_without_restart() {
    use hop_app::account;
    let (addr, pin) = start_server().await;
    let a = user("newfr", "can", &addr, pin).await;
    let b = user("newfr", "deniz", &addr, pin).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();

    let (_, added) = account::request(na.signal(), &Store::new(a.clone()), "deniz")
        .await
        .unwrap();
    assert_eq!(added, None);
    let (_, online) = account::respond(nb.signal(), &Store::new(b.clone()), &pa, true)
        .await
        .unwrap()
        .unwrap();
    assert!(online);
    nb.friend_added(&pa, online).await;

    // İsteği gönderen taraf: sunucunun `friend_added` bildirimindeki durum.
    wait(&mut ea, "can deniz'i çevrimiçi görür", |e| match e {
        NodeEvent::Presence {
            peer, online: true, ..
        } if *peer == pb => Some(()),
        _ => None,
    })
    .await;
    assert!(na.is_online(&pb).await);
    // Kabul eden taraf: `friend_added` ile.
    assert!(nb.is_online(&pa).await);

    assert_ne!(
        nb.send(&pa, "merhaba").await.unwrap(),
        SendOutcome::Queued { delivering: false }
    );
    assert_eq!(
        wait(&mut ea, "mesaj", |e| message_from(e, &pb)).await,
        "merhaba"
    );
    let _ = &mut eb;
    na.shutdown().await;
    nb.shutdown().await;
}

fn applied_interval(e: &NodeEvent, from: &str) -> Option<u32> {
    match e {
        NodeEvent::Session {
            peer,
            event:
                SessionEvent::Config(ConfigEvent::Applied {
                    changes:
                        ConfigChanges {
                            interval_ms: Some(i),
                            ..
                        },
                    ..
                }),
            ..
        } if peer == from => Some(*i),
        _ => None,
    }
}

/// Faz 4.7 (gerçek denemede bulundu): açık oturumda port değiştirme aralığı değiştirilir;
/// son değiştiren kazanır, iki taraf da yeni değeri sonraki oturumlar için de tutar.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interval_change_last_writer_wins() {
    let (addr, pin) = start_server().await;
    let a = user("intv", "ece", &addr, pin).await;
    let b = user("intv", "ferhat", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    na.connect(&pb, ChatMode::Chat).await.unwrap();

    // A 3 sn yapar → iki tarafta uygulanır.
    assert_eq!(na.set_interval(3_000).await, 1);
    assert_eq!(
        wait(&mut ea, "A'da 3 sn", |e| applied_interval(e, &pb)).await,
        3_000
    );
    assert_eq!(
        wait(&mut eb, "B'de 3 sn", |e| applied_interval(e, &pa)).await,
        3_000
    );
    // Sonra B 2 sn yapar → son değiştiren kazanır.
    assert_eq!(nb.set_interval(2_000).await, 1);
    assert_eq!(
        wait(&mut eb, "B'de 2 sn", |e| applied_interval(e, &pa)).await,
        2_000
    );
    assert_eq!(
        wait(&mut ea, "A'da 2 sn", |e| applied_interval(e, &pb)).await,
        2_000
    );
    // Oturum yeni aralıkla çalışmaya devam eder.
    nb.send(&pa, "2 sn").await.unwrap();
    assert_eq!(
        wait(&mut ea, "mesaj", |e| message_from(e, &pb)).await,
        "2 sn"
    );

    // Yeni oturum da 2 sn ile kurulur: A kendi 3 sn'sini bıraktı (yoksa büyük olan, 3 sn,
    // seçilirdi).
    na.session(&pb).await.unwrap().close().await;
    wait(&mut eb, "oturum kapandı", |e| {
        matches!(e, NodeEvent::SessionDown { peer, .. } if *peer == pa).then_some(())
    })
    .await;
    na.connect(&pb, ChatMode::Chat).await.unwrap();
    let started = wait(&mut ea, "yeni oturum", |e| match e {
        NodeEvent::Session {
            peer,
            event: SessionEvent::Started { interval_ms, .. },
            ..
        } if *peer == pb => Some(*interval_ms),
        _ => None,
    })
    .await;
    assert_eq!(started, 2_000);

    // İki taraf aynı anda farklı değer ister: ikisi de aynı değerde buluşur.
    let (x, y) = tokio::join!(na.set_interval(2_500), nb.set_interval(3_000));
    assert_eq!((x, y), (1, 1));
    let mut last = (0, 0);
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            tokio::select! {
                Some(e) = ea.recv() => if let Some(i) = applied_interval(&e, &pb) { last.0 = i },
                Some(e) = eb.recv() => if let Some(i) = applied_interval(&e, &pa) { last.1 = i },
            }
            if last.0 != 0 && last.0 == last.1 {
                // Bir sonraki öneri hâlâ yolda olabilir: kısa süre daha bekle.
                let settle = tokio::time::sleep(Duration::from_secs(15));
                tokio::pin!(settle);
                loop {
                    tokio::select! {
                        _ = &mut settle => return,
                        Some(e) = ea.recv() => if let Some(i) = applied_interval(&e, &pb) { last.0 = i },
                        Some(e) = eb.recv() => if let Some(i) = applied_interval(&e, &pa) { last.1 = i },
                    }
                }
            }
        }
    })
    .await
    .expect("aralık iki tarafta aynı değere oturmadı");
    assert_eq!(last.0, last.1);
    assert!([2_500, 3_000].contains(&last.0), "{last:?}");
    na.shutdown().await;
    nb.shutdown().await;
}

fn message_v2(e: &NodeEvent, from: &str) -> Option<(String, u32, Option<hop_core::app::Reply>)> {
    match e {
        NodeEvent::Session {
            peer,
            event: SessionEvent::Message {
                text, ttl_s, reply, ..
            },
            ..
        } if peer == from => Some((text.clone(), *ttl_s, reply.clone())),
        _ => None,
    }
}

/// Faz 5.1: yanıt ve ömür karşıya ulaşır — canlı oturumda ve çevrimdışı kuyruktan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reply_and_ttl_reach_peer_live_and_queued() {
    use hop_core::app::Reply;
    let (addr, pin) = start_server().await;
    let a = user("v2", "gul", &addr, pin).await;
    let b = user("v2", "hakan", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();

    // B çevrimdışı: yanıtlı mesaj kuyruğa girer.
    let quoted = Reply::new([9; 16], "yarın sinemaya?");
    assert_eq!(
        na.send_reply(&pb, "olur", Some(quoted.clone()))
            .await
            .unwrap(),
        SendOutcome::Queued { delivering: false }
    );
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    let (text, ttl, reply) = wait(&mut eb, "kuyruktan yanıt", |e| message_v2(e, &pa)).await;
    assert_eq!(text, "olur");
    assert_eq!(ttl, hop_app::messages::DEFAULT_TTL_S);
    assert_eq!(reply, Some(quoted));

    // Canlı: B, A'nın bir mesajını yanıtlar (uzun alıntı kısaltılır).
    let long = "ç".repeat(400);
    nb.send_reply(&pa, "tamam", Some(Reply::new([1; 16], &long)))
        .await
        .unwrap();
    let (text, _, reply) = wait(&mut ea, "canlı yanıt", |e| message_v2(e, &pb)).await;
    assert_eq!(text, "tamam");
    let r = reply.unwrap();
    assert_eq!(r.id, [1; 16]);
    assert_eq!(r.snippet.chars().count(), hop_core::app::MAX_SNIPPET_CHARS);
    na.shutdown().await;
    nb.shutdown().await;
}

fn expired_ids(e: &NodeEvent, from: &str) -> Option<Vec<hop_core::app::MsgId>> {
    match e {
        NodeEvent::Expired { peer, ids } if peer == from => Some(ids.clone()),
        _ => None,
    }
}

/// Faz 5.2 (K12–K14): mesaj teslimden sonra ömrü dolunca iki tarafta da silinir
/// (geçmişten ve giden kutusundan); çıkışta teslim edilmişler silinir, teslim
/// edilmemişler kalır ve sonraki açılışta gider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_expire_on_both_sides_and_on_exit() {
    let (addr, pin) = start_server().await;
    let a = user("ttl", "ilke", &addr, pin).await;
    let b = user("ttl", "jale", &addr, pin).await;
    let c = user("ttl", "kaan", &addr, pin).await;
    befriend(&a, &b).await;
    befriend(&a, &c).await;
    let (pa, pb, pc) = (peer_of(&a), peer_of(&b), peer_of(&c));
    let short = || NodeOpts {
        msg_ttl_s: 2,
        ..opts()
    };
    let (na, mut ea) = Node::start(a.clone(), short()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), short()).await.unwrap();
    na.connect(&pb, ChatMode::Chat).await.unwrap();

    na.send(&pb, "2 sn sonra yok olacak").await.unwrap();
    let (_, ttl, _) = wait(&mut eb, "mesaj", |e| message_v2(e, &pa)).await;
    assert_eq!(ttl, 2);
    wait(&mut ea, "makbuz", |e| match e {
        NodeEvent::Session {
            event: SessionEvent::Delivered { expires_ms, .. },
            ..
        } => {
            assert!(expires_ms.is_some());
            Some(())
        }
        _ => None,
    })
    .await;
    assert_eq!(na.history(&pb).await.len(), 1);
    assert_eq!(nb.history(&pa).await.len(), 1);
    let gone_b = wait(&mut eb, "B'de silindi", |e| expired_ids(e, &pa)).await;
    let gone_a = wait(&mut ea, "A'da silindi", |e| expired_ids(e, &pb)).await;
    assert_eq!(gone_a, gone_b);
    assert!(na.history(&pb).await.is_empty());
    assert!(nb.history(&pa).await.is_empty());
    assert!(mailbox_of(&a).outbox(&pb).unwrap().is_empty());

    // Süresiz (0) mesaj süreyle silinmez ama çıkışta silinir; C çevrimdışıyken yazılan
    // mesaj çıkışta kalır.
    na.set_msg_ttl(0).await;
    na.send(&pb, "çıkışta silinecek").await.unwrap();
    wait(&mut eb, "ikinci mesaj", |e| message_v2(e, &pa)).await;
    wait(&mut ea, "ikinci makbuz", |e| {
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
    assert_eq!(
        na.send(&pc, "kaan çevrimdışı").await.unwrap(),
        SendOutcome::Queued { delivering: false }
    );
    na.shutdown().await;
    nb.shutdown().await;
    let mb = mailbox_of(&a);
    assert!(mb.outbox(&pb).unwrap().is_empty(), "teslim edilmiş silindi");
    assert_eq!(mb.undelivered(&pc).unwrap().len(), 1, "bekleyen kaldı");

    // Yeniden açılınca geçmiş boş; bekleyen mesaj C gelince teslim edilir.
    let (na, _ea) = Node::start(a.clone(), short()).await.unwrap();
    assert!(na.history(&pb).await.is_empty());
    let (nc, mut ec) = Node::start(c.clone(), short()).await.unwrap();
    assert_eq!(
        wait(&mut ec, "kuyruktan", |e| message_from(e, &pa)).await,
        "kaan çevrimdışı"
    );
    na.shutdown().await;
    nc.shutdown().await;
}

fn file_event(e: &NodeEvent, from: &str) -> Option<SessionEvent> {
    match e {
        NodeEvent::Session { peer, event, .. }
            if peer == from
                && matches!(
                    event,
                    SessionEvent::FileOffered { .. }
                        | SessionEvent::FileDone { .. }
                        | SessionEvent::FileFailed { .. }
                ) =>
        {
            Some(event.clone())
        }
        _ => None,
    }
}

/// Faz 5.5: dosya P2P gider, alıcıda doğrulanıp kaydedilir; aktarım sürerken sohbet
/// mesajı beklemez; ret gönderene bildirilir.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_transfer_end_to_end() {
    use hop_core::app::FileKind;
    let (addr, pin) = start_server().await;
    let a = user("file", "lale", &addr, pin).await;
    let b = user("file", "mert", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let inbox = b.join("gelen");
    std::fs::create_dir_all(&inbox).unwrap();
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(
        b.clone(),
        NodeOpts {
            accept_files_dir: Some(inbox.clone()),
            ..opts()
        },
    )
    .await
    .unwrap();
    wait(&mut ea, "B çevrimiçi", |e| {
        matches!(e, NodeEvent::Presence { online: true, .. }).then_some(())
    })
    .await;

    let src = a.join("rapor ünicode.bin");
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let t0 = std::time::Instant::now();
    let fid = na
        .send_file(&pb, src.clone(), FileKind::File)
        .await
        .unwrap();
    // Aktarım sürerken sohbet mesajı.
    na.send(&pb, "dosya geliyor").await.unwrap();
    assert_eq!(
        wait(&mut eb, "mesaj", |e| message_from(e, &pa)).await,
        "dosya geliyor"
    );
    let msg_at = t0.elapsed();
    let saved = wait(&mut eb, "dosya B'de", |e| match file_event(e, &pa) {
        Some(SessionEvent::FileDone { path, .. }) => path,
        Some(SessionEvent::FileFailed { reason, .. }) => panic!("{reason}"),
        _ => None,
    })
    .await;
    assert_eq!(saved, inbox.join("rapor ünicode.bin"));
    assert_eq!(std::fs::read(&saved).unwrap(), data);
    wait(&mut ea, "A'da bitti", |e| match file_event(e, &pb) {
        Some(SessionEvent::FileDone {
            fid: f,
            incoming: false,
            ..
        }) if f == fid => Some(()),
        _ => None,
    })
    .await;
    let done_at = t0.elapsed();
    assert!(
        msg_at <= done_at,
        "mesaj dosyanın arkasında kaldı: {msg_at:?} > {done_at:?}"
    );

    // Ret: kabul klasörü olmayan A'ya B gönderir, A reddeder.
    let back = b.join("geri.txt");
    std::fs::write(&back, b"merhaba").unwrap();
    let fid2 = nb.send_file(&pa, back, FileKind::File).await.unwrap();
    let offered = wait(&mut ea, "teklif A'da", |e| match file_event(e, &pb) {
        Some(SessionEvent::FileOffered {
            fid, name, size, ..
        }) => Some((fid, name, size)),
        _ => None,
    })
    .await;
    assert_eq!(offered, (fid2, "geri.txt".to_string(), 7));
    na.reject_file(&pb, fid2).await.unwrap();
    let reason = wait(&mut eb, "ret B'de", |e| match file_event(e, &pa) {
        Some(SessionEvent::FileFailed { fid, reason, .. }) if fid == fid2 => Some(reason),
        _ => None,
    })
    .await;
    assert!(reason.contains("reddetti"), "{reason}");
    // Çevrimdışı kişiye dosya gönderilmez.
    nb.shutdown().await;
    wait(&mut ea, "B çevrimdışı", |e| {
        matches!(e, NodeEvent::Presence { online: false, .. }).then_some(())
    })
    .await;
    let err = na.send_file(&pb, src, FileKind::File).await.unwrap_err();
    assert!(err.to_string().contains("çevrimdışı"), "{err}");
    na.shutdown().await;
}

/// Faz 5.7: sesli mesaj sormadan alınır, iki tarafta oynatılabilir dosya olarak durur,
/// ömrü dolunca iki tarafta silinir.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_message_auto_received_and_expires() {
    let (addr, pin) = start_server().await;
    let a = user("voice", "nur", &addr, pin).await;
    let b = user("voice", "oya", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let short = || NodeOpts {
        msg_ttl_s: 2,
        ..opts()
    };
    let (na, mut ea) = Node::start(a.clone(), short()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), short()).await.unwrap();
    wait(&mut ea, "B çevrimiçi", |e| {
        matches!(e, NodeEvent::Presence { online: true, .. }).then_some(())
    })
    .await;
    let wav: Vec<u8> = b"RIFF\0\0\0\0WAVE"
        .iter()
        .copied()
        .chain((0..40_000u32).map(|i| i as u8))
        .collect();
    let fid = na.send_voice(&pb, &wav).await.unwrap();
    let got = wait(&mut eb, "ses B'de", |e| match file_event(e, &pa) {
        Some(SessionEvent::FileDone { fid: f, path, .. }) if f == fid => path,
        Some(SessionEvent::FileFailed { reason, .. }) => panic!("{reason}"),
        _ => None,
    })
    .await;
    assert_eq!(std::fs::read(&got).unwrap(), wav);
    assert!(got.starts_with(b.join("voice")));
    assert_eq!(nb.voice_path(fid).await, Some(got.clone()));
    let mine = na.voice_path(fid).await.expect("gönderende de dosya");
    assert_eq!(std::fs::read(&mine).unwrap(), wav);
    // Ömür dolunca iki tarafta silinir.
    let gone_b = wait(&mut eb, "B'de silindi", |e| expired_ids(e, &pa)).await;
    let gone_a = wait(&mut ea, "A'da silindi", |e| expired_ids(e, &pb)).await;
    assert!(gone_a.contains(&fid) && gone_b.contains(&fid));
    assert!(!got.exists() && !mine.exists());
    assert_eq!(nb.voice_path(fid).await, None);
    // Çok büyük kayıt gönderilmez.
    let big = vec![0u8; (hop_app::node::MAX_VOICE_BYTES + 1) as usize];
    assert!(na.send_voice(&pb, &big).await.is_err());
    na.shutdown().await;
    nb.shutdown().await;
    assert!(!a.join("voice").exists() && !b.join("voice").exists());
}

/// Ölçüm (elle: `cargo test --release -p hop-app --test node throughput -- --ignored --nocapture`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn throughput() {
    use hop_core::app::FileKind;
    let (addr, pin) = start_server().await;
    let a = user("thr", "pelin", &addr, pin).await;
    let b = user("thr", "rana", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let inbox = b.join("gelen");
    std::fs::create_dir_all(&inbox).unwrap();
    let (na, mut ea) = Node::start(a.clone(), opts()).await.unwrap();
    let (_nb, mut eb) = Node::start(
        b.clone(),
        NodeOpts {
            accept_files_dir: Some(inbox),
            ..opts()
        },
    )
    .await
    .unwrap();
    wait(&mut ea, "B", |e| {
        matches!(e, NodeEvent::Presence { online: true, .. }).then_some(())
    })
    .await;
    let mb: usize = std::env::var("HOP_THR_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let src = a.join("big.bin");
    std::fs::write(&src, vec![7u8; mb * 1024 * 1024]).unwrap();
    na.connect(&pb, ChatMode::Chat).await.unwrap();
    let t0 = std::time::Instant::now();
    na.send_file(&pb, src, FileKind::File).await.unwrap();
    tokio::time::timeout(Duration::from_secs(600), async {
        loop {
            if let Some(NodeEvent::Session {
                event: SessionEvent::FileDone { .. },
                peer,
                ..
            }) = eb.recv().await
            {
                if peer == pa {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    let s = t0.elapsed().as_secs_f64();
    println!("THROUGHPUT {mb} MB in {s:.2}s = {:.1} MB/s", mb as f64 / s);
}

/// Karşı taraf eski oturumu kaybetmiş (çökme, uyku; CLOSE yolda kaybolmuş) ve yeniden
/// bağlanıyor: bayat oturum yüzünden "meşgul" denmemeli, yeni oturum hemen kurulmalı.
/// (`wake_reconnects_chat` ara sıra bu yüzden 20 sn'de kurulamıyordu.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_session_is_replaced_by_new_handshake() {
    let (addr, pin) = start_server().await;
    let a = user("stale", "sena", &addr, pin).await;
    let b = user("stale", "tuna", &addr, pin).await;
    befriend(&a, &b).await;
    let (pa, pb) = (peer_of(&a), peer_of(&b));
    let (na1, _ea1) = Node::start(a.clone(), opts()).await.unwrap();
    let (nb, mut eb) = Node::start(b.clone(), opts()).await.unwrap();
    na1.connect(&pb, ChatMode::Chat).await.unwrap();
    wait(&mut eb, "ilk oturum", |e| {
        matches!(e, NodeEvent::SessionUp { .. }).then_some(())
    })
    .await;
    // A çöktü: oturum karşıya haber verilmeden gitti (B'de bayat kaldı); A yeniden başlar.
    na1.session(&pb).await.unwrap().abandon().await;
    let (na2, _ea2) = Node::start(a.clone(), opts()).await.unwrap();
    let t0 = std::time::Instant::now();
    let ctl = tokio::time::timeout(Duration::from_secs(8), na2.connect(&pb, ChatMode::Chat))
        .await
        .expect("bayat oturum yüzünden bekletildi")
        .expect("bağlanamadı");
    assert!(t0.elapsed() < Duration::from_secs(8));
    ctl.send("yeniden").await.unwrap();
    assert_eq!(
        wait(&mut eb, "yeni oturumdan mesaj", |e| message_from(e, &pa)).await,
        "yeniden"
    );
    // Eski oturumun kapanışı yeni oturumu düşürmez.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(nb.session(&pa).await.is_some());
    na2.send(&pb, "hâlâ burada").await.unwrap();
    assert_eq!(
        wait(&mut eb, "ikinci mesaj", |e| message_from(e, &pa)).await,
        "hâlâ burada"
    );
    na1.shutdown().await;
    na2.shutdown().await;
    nb.shutdown().await;
}
