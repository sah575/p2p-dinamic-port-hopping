//! Sinyal istemcisi ↔ gerçek hop-server (TLS + WebSocket, bellekte veritabanı).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hop_core::identity::Identity;
use hop_net::signaling::{
    ConnState, Event, RequestResult, SignalClient, SignalConfig, SignalError, StopReason,
};
use hop_proto::msg::ErrorCode;
use hop_proto::tls;
use hop_server::db::Db;
use hop_server::server::{serve, Options, Server};
use hop_server::turn::TurnConfig;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

const T: Duration = Duration::from_secs(5);

async fn start_server(opts: Options) -> (String, [u8; 32]) {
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

fn open() -> Options {
    Options {
        open_registration: true,
        ..Options::default()
    }
}

fn fast(addr: &str, pin: [u8; 32]) -> SignalConfig {
    SignalConfig {
        backoff_min: Duration::from_millis(50),
        backoff_max: Duration::from_millis(200),
        ..SignalConfig::new(addr, pin)
    }
}

async fn client(cfg: SignalConfig) -> (SignalClient, UnboundedReceiver<Event>, Arc<Identity>) {
    let id = Arc::new(Identity::generate(1));
    let (c, mut ev) = SignalClient::start(cfg, id.clone());
    c.wait_connected(T).await.unwrap();
    assert!(matches!(next(&mut ev).await, Event::Connected { .. }));
    (c, ev, id)
}

async fn next(ev: &mut UnboundedReceiver<Event>) -> Event {
    tokio::time::timeout(T, ev.recv())
        .await
        .expect("olay gelmedi")
        .expect("kanal kapandı")
}

/// Bağlantıları istendiğinde koparılabilen TCP vekili.
struct Proxy {
    addr: String,
    conns: Arc<Mutex<Vec<JoinHandle<()>>>>,
    /// `true` iken yeni bağlantılar hemen kapatılır (sunucu çökmüş gibi).
    down: Arc<std::sync::atomic::AtomicBool>,
}

impl Proxy {
    async fn start(target: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let conns: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let down: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let c = conns.clone();
        let d = down.clone();
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                if d.load(std::sync::atomic::Ordering::SeqCst) {
                    drop(inbound);
                    continue;
                }
                let target = target.clone();
                let h = tokio::spawn(async move {
                    if let Ok(mut out) = TcpStream::connect(&target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut out).await;
                    }
                });
                c.lock().unwrap().push(h);
            }
        });
        Self { addr, conns, down }
    }

    fn set_down(&self, down: bool) {
        self.down.store(down, std::sync::atomic::Ordering::SeqCst);
    }

    /// Açık bağlantıların hepsini koparır (sunucuya FIN gitmez, ağ kopması gibi).
    fn cut(&self) {
        for h in self.conns.lock().unwrap().drain(..) {
            h.abort();
        }
    }
}

#[tokio::test]
async fn full_flow_through_client_api() {
    let (addr, pin) = start_server(open()).await;
    let (alice, mut aev, aid) = client(fast(&addr, pin)).await;
    let (bob, mut bev, bid) = client(fast(&addr, pin)).await;

    assert_eq!(
        alice
            .register(None, Some("Alice"))
            .await
            .unwrap()
            .as_deref(),
        Some("alice")
    );
    bob.register(None, Some("bob")).await.unwrap();
    assert_eq!(bob.set_nickname("Bobby").await.unwrap(), "bobby");

    // lookup: kimlik doğrulanır ve peer_id ile eşleşir.
    let found = alice.lookup("BOBBY").await.unwrap().unwrap();
    assert_eq!(found.peer_id, bid.peer_id().to_string());
    assert_eq!(found.identity, *bid.public());
    assert!(alice.lookup("kimse_yok").await.unwrap().is_none());

    assert_eq!(
        alice.friend_request(&found.peer_id).await.unwrap(),
        RequestResult::Sent
    );
    match next(&mut bev).await {
        Event::FriendRequestIn(p) => assert_eq!(p.peer_id, aid.peer_id().to_string()),
        other => panic!("{other:?}"),
    }
    let (incoming, _) = bob.requests().await.unwrap();
    assert_eq!(incoming.len(), 1);
    let friend = bob
        .respond(&aid.peer_id().to_string(), true)
        .await
        .unwrap()
        .unwrap();
    assert!(friend.online);
    assert!(
        matches!(next(&mut aev).await, Event::FriendAdded(f) if f.info.nickname.as_deref() == Some("bobby"))
    );
    assert_eq!(alice.friends().await.unwrap().len(), 1);

    // Sinyal iki yönde.
    alice.signal(&found.peer_id, b"noise-0").await.unwrap();
    assert_eq!(
        next(&mut bev).await,
        Event::SignalIn {
            from: aid.peer_id().to_string(),
            blob: b"noise-0".to_vec()
        }
    );
    bob.signal(&aid.peer_id().to_string(), b"noise-1")
        .await
        .unwrap();
    assert!(matches!(next(&mut aev).await, Event::SignalIn { blob, .. } if blob == b"noise-1"));

    // Sunucu hataları kodlarıyla döner.
    let err = alice.signal("YABANCI", b"x").await.unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::NotFriends));
    assert_eq!(
        alice.turn_credentials().await.unwrap_err().code(),
        Some(ErrorCode::Unavailable)
    );

    // Bob kapanınca Alice varlık bildirimi alır.
    bob.shutdown().await;
    assert!(matches!(
        next(&mut bev).await,
        Event::Stopped(StopReason::Shutdown)
    ));
    assert_eq!(
        next(&mut aev).await,
        Event::Presence {
            peer_id: bid.peer_id().to_string(),
            online: false
        }
    );
    assert!(matches!(
        bob.friends().await,
        Err(SignalError::Stopped(StopReason::Shutdown))
    ));
}

#[tokio::test]
async fn delete_account_through_client_api() {
    let (addr, pin) = start_server(open()).await;
    let (alice, mut aev, aid) = client(fast(&addr, pin)).await;
    let (bob, mut bev, bid) = client(fast(&addr, pin)).await;
    alice.register(None, Some("alice")).await.unwrap();
    bob.register(None, Some("bob")).await.unwrap();
    bob.friend_request(&aid.peer_id().to_string())
        .await
        .unwrap();
    assert!(matches!(next(&mut aev).await, Event::FriendRequestIn(_)));
    alice
        .respond(&bid.peer_id().to_string(), true)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(next(&mut bev).await, Event::FriendAdded(_)));

    alice.delete_account().await.unwrap();
    // Bob: arkadaş çevrimdışı oldu ve artık listede yok.
    assert_eq!(
        next(&mut bev).await,
        Event::Presence {
            peer_id: aid.peer_id().to_string(),
            online: false
        }
    );
    assert!(bob.friends().await.unwrap().is_empty());
    assert!(bob.lookup("alice").await.unwrap().is_none());
    // Sunucu bağlantıyı kapattı; istemci hesapsız olarak yeniden bağlanır.
    assert!(matches!(next(&mut aev).await, Event::Disconnected { .. }));
    assert_eq!(
        next(&mut aev).await,
        Event::Connected {
            registered: false,
            nickname: None
        }
    );
    // Yeniden denemek güvenli.
    alice.delete_account().await.unwrap();
    alice.shutdown().await;
}

#[tokio::test]
async fn reconnects_after_network_cut() {
    let (addr, pin) = start_server(open()).await;
    let proxy = Proxy::start(addr).await;
    let (c, mut ev, _) = client(fast(&proxy.addr, pin)).await;
    c.register(None, Some("gezgin")).await.unwrap();

    proxy.cut();
    // Kopma algılanır, yeniden bağlanılır ve kimlik yeniden doğrulanır.
    assert!(matches!(next(&mut ev).await, Event::Disconnected { .. }));
    match next(&mut ev).await {
        Event::Connected {
            registered,
            nickname,
        } => {
            assert!(registered);
            assert_eq!(nickname.as_deref(), Some("gezgin"));
        }
        other => panic!("{other:?}"),
    }
    assert!(c.friends().await.unwrap().is_empty());

    // Sunucu bir süre yokken birçok deneme başarısız olur; yine de tek `Disconnected`.
    proxy.set_down(true);
    proxy.cut();
    assert!(matches!(next(&mut ev).await, Event::Disconnected { .. }));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(ev.try_recv().is_err(), "tekrar eden Disconnected olmamalı");
    proxy.set_down(false);
    assert!(matches!(next(&mut ev).await, Event::Connected { .. }));

    // Tekrar tekrar.
    for _ in 0..3 {
        proxy.cut();
        assert!(matches!(next(&mut ev).await, Event::Disconnected { .. }));
        assert!(matches!(next(&mut ev).await, Event::Connected { .. }));
    }
}

#[tokio::test]
async fn waits_while_server_is_down() {
    // Sunucu henüz yok: istemci denemeye devam eder; sunucu gelince bağlanır.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    drop(listener);
    let ck = rcgen::generate_simple_self_signed(vec![tls::SERVER_NAME.to_string()]).unwrap();
    let pin = tls::fingerprint(ck.cert.der());
    let (c, mut ev) = SignalClient::start(fast(&addr, pin), Arc::new(Identity::generate(1)));
    assert!(matches!(next(&mut ev).await, Event::Disconnected { .. }));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(matches!(
        c.state(),
        ConnState::Waiting { .. } | ConnState::Connecting { .. }
    ));
    assert!(matches!(c.friends().await, Err(SignalError::NotConnected)));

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
        open(),
    ));
    let listener = TcpListener::bind(&addr).await.unwrap();
    tokio::spawn(serve(listener, server));
    c.wait_connected(T).await.unwrap();
    assert!(matches!(next(&mut ev).await, Event::Connected { .. }));
}

#[tokio::test]
async fn wrong_pin_never_connects() {
    let (addr, mut pin) = start_server(open()).await;
    pin[0] ^= 1;
    let (c, mut ev) = SignalClient::start(fast(&addr, pin), Arc::new(Identity::generate(1)));
    match next(&mut ev).await {
        Event::Disconnected { error } => assert!(error.contains("parmak izi"), "{error}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        c.wait_connected(Duration::from_millis(500)).await,
        Err(SignalError::Timeout)
    );
}

#[tokio::test]
async fn second_device_stops_first_without_flapping() {
    let (addr, pin) = start_server(open()).await;
    let id = Arc::new(Identity::generate(1));
    let (first, mut fev) = SignalClient::start(fast(&addr, pin), id.clone());
    first.wait_connected(T).await.unwrap();
    assert!(matches!(next(&mut fev).await, Event::Connected { .. }));

    let (second, mut sev) = SignalClient::start(fast(&addr, pin), id);
    second.wait_connected(T).await.unwrap();
    assert!(matches!(next(&mut sev).await, Event::Connected { .. }));

    assert_eq!(next(&mut fev).await, Event::Stopped(StopReason::Replaced));
    assert_eq!(first.state(), ConnState::Stopped(StopReason::Replaced));
    // İlki geri gelip ikincisini düşürmez.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(matches!(second.state(), ConnState::Connected { .. }));
    assert!(second
        .friends()
        .await
        .is_err_and(|e| e.code() == Some(ErrorCode::NotRegistered)));
}

#[tokio::test]
async fn keepalive_holds_idle_connection() {
    let (addr, pin) = start_server(Options {
        idle_timeout: Duration::from_millis(600),
        ..open()
    })
    .await;
    let cfg = SignalConfig {
        ping_interval: Duration::from_millis(150),
        ..fast(&addr, pin)
    };
    let (c, mut ev, _) = client(cfg).await;
    // Sunucunun boşta zaman aşımının 3 katı bekle: ping sayesinde bağlantı açık kalır.
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert!(matches!(c.state(), ConnState::Connected { .. }));
    assert!(ev.try_recv().is_err(), "kopma olmamalı");

    // Ping'siz istemci düşer (karşılaştırma).
    let cfg = SignalConfig {
        ping_interval: Duration::from_secs(3600),
        ..fast(&addr, pin)
    };
    let (_c2, mut ev2, _) = client(cfg).await;
    assert!(matches!(next(&mut ev2).await, Event::Disconnected { .. }));
}

#[tokio::test]
async fn turn_credentials_via_client() {
    let (addr, pin) = start_server(Options {
        turn: Some(TurnConfig {
            secret: "s3cret-s3cret-s3cret".into(),
            urls: vec!["turn:192.0.2.1:3478?transport=udp".into()],
            ttl: Duration::from_secs(600),
        }),
        ..open()
    })
    .await;
    let (a, mut aev, _) = client(fast(&addr, pin)).await;
    let (b, _bev, bid) = client(fast(&addr, pin)).await;
    a.register(None, None).await.unwrap();
    b.register(None, None).await.unwrap();
    a.friend_request(&bid.peer_id().to_string()).await.unwrap();
    let from = a.state();
    let ConnState::Connected { peer_id, .. } = from else {
        panic!()
    };
    b.respond(&peer_id, true).await.unwrap();
    assert!(matches!(next(&mut aev).await, Event::FriendAdded(_)));
    let creds = a.turn_credentials().await.unwrap();
    assert_eq!(creds.ttl, Duration::from_secs(600));
    assert!(creds.username.ends_with(&peer_id));
    assert_eq!(creds.urls.len(), 1);
}

/// Gerçek sunucuya karşı elle çalıştırılır (açık kayıtlı sunucu gerekir):
/// `HOP_SERVER=ip:port HOP_PIN=sha256:… cargo test -p hop-net --test signaling remote -- --ignored --nocapture`
/// Test sırasında sunucu yeniden başlatılırsa istemcinin geri geldiği de görülür
/// (`HOP_EXPECT_RESTART=1`).
#[tokio::test]
#[ignore]
async fn remote_server() {
    let addr = std::env::var("HOP_SERVER").expect("HOP_SERVER");
    let pin = tls::parse_pin(&std::env::var("HOP_PIN").expect("HOP_PIN")).unwrap();
    let cfg = || SignalConfig::new(addr.clone(), pin);
    let t0 = std::time::Instant::now();
    let (a, mut aev, _) = client(cfg()).await;
    let (b, mut bev, bid) = client(cfg()).await;
    println!("iki istemci bağlandı: {:?}", t0.elapsed());
    a.register(None, None).await.unwrap();
    b.register(None, None).await.unwrap();
    a.friend_request(&bid.peer_id().to_string()).await.unwrap();
    assert!(matches!(next(&mut bev).await, Event::FriendRequestIn(_)));
    let ConnState::Connected { peer_id: apid, .. } = a.state() else {
        panic!()
    };
    b.respond(&apid, true).await.unwrap();
    assert!(matches!(next(&mut aev).await, Event::FriendAdded(_)));
    let t = std::time::Instant::now();
    a.signal(&bid.peer_id().to_string(), &[7; 4096])
        .await
        .unwrap();
    assert!(matches!(next(&mut bev).await, Event::SignalIn { blob, .. } if blob.len() == 4096));
    println!("4 KiB sinyal A→sunucu→B: {:?}", t.elapsed());

    if std::env::var("HOP_EXPECT_RESTART").is_ok() {
        println!("sunucunun yeniden başlatılması bekleniyor…");
        let t = std::time::Instant::now();
        assert!(wait_reconnect(&mut aev).await);
        assert!(wait_reconnect(&mut bev).await);
        println!("ikisi de geri bağlandı: {:?}", t.elapsed());
        assert_eq!(a.friends().await.unwrap().len(), 1);
        b.signal(&apid, b"tekrar").await.unwrap();
        loop {
            if let Event::SignalIn { blob, .. } = next(&mut aev).await {
                assert_eq!(blob, b"tekrar");
                break;
            }
        }
        println!("yeniden bağlantı sonrası sinyal çalışıyor");
    }
}

async fn wait_reconnect(ev: &mut UnboundedReceiver<Event>) -> bool {
    loop {
        match tokio::time::timeout(Duration::from_secs(60), ev.recv()).await {
            Ok(Some(Event::Connected { registered, .. })) => return registered,
            Ok(Some(e)) => println!("  olay: {e:?}"),
            other => panic!("{other:?}"),
        }
    }
}

/// Bağlantıları istendiğinde **sessizce** donduran vekil: soketler açık kalır ama veri
/// geçmez (ağ değişiminde eski adresle kalan TCP bağlantısı gibi; FIN/RST gelmez).
async fn freezing_proxy(target: String) -> (String, Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let frozen: Arc<AtomicBool> = Arc::default();
    let f = frozen.clone();
    tokio::spawn(async move {
        while let Ok((inbound, _)) = listener.accept().await {
            // Yeni bağlantı her zaman çalışır (yeni ağ); yalnızca o andaki eskiler donar.
            let gen_frozen = Arc::new(AtomicBool::new(false));
            let (fc, target) = (f.clone(), target.clone());
            tokio::spawn(async move {
                let f = fc;
                let Ok(out) = TcpStream::connect(&target).await else {
                    return;
                };
                let (mut ir, mut iw) = inbound.into_split();
                let (mut or, mut ow) = out.into_split();
                let mine = gen_frozen.clone();
                let watch = async {
                    loop {
                        if f.load(Ordering::SeqCst) {
                            mine.store(true, Ordering::SeqCst);
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                let up = async {
                    let mut b = [0u8; 4096];
                    while let Ok(n) = ir.read(&mut b).await {
                        if n == 0 {
                            break;
                        }
                        if !gen_frozen.load(Ordering::SeqCst)
                            && ow.write_all(&b[..n]).await.is_err()
                        {
                            break;
                        }
                    }
                    std::future::pending::<()>().await
                };
                let down = async {
                    let mut b = [0u8; 4096];
                    while let Ok(n) = or.read(&mut b).await {
                        if n == 0 {
                            break;
                        }
                        if !gen_frozen.load(Ordering::SeqCst)
                            && iw.write_all(&b[..n]).await.is_err()
                        {
                            break;
                        }
                    }
                    std::future::pending::<()>().await
                };
                tokio::join!(watch, up, down);
            });
            // Donma isteği yeni bağlantılara uygulanmaz.
            f.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    });
    (addr, frozen)
}

/// Faz 3.10'da bulunan: ağ değişiminde sinyal bağlantısı sessizce ölür; `check` ile birkaç
/// saniyede fark edilip yeniden bağlanılır (düzenli ping'i, ≥ 25 sn, beklemeden).
#[tokio::test]
async fn check_detects_silently_dead_connection() {
    let (addr, pin) = start_server(open()).await;
    let (paddr, frozen) = freezing_proxy(addr).await;
    let (c, mut ev, _) = client(fast(&paddr, pin)).await;
    c.register(None, Some("donmus")).await.unwrap();
    // Canlı bağlantıda sınama bir şey değiştirmez.
    c.check(Duration::from_millis(500));
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(ev.try_recv().is_err(), "canlı bağlantı koparılmamalı");
    // Bağlantı sessizce donar (FIN/RST yok).
    frozen.store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let t0 = std::time::Instant::now();
    c.check(Duration::from_millis(500));
    assert!(matches!(next(&mut ev).await, Event::Disconnected { .. }));
    assert!(matches!(next(&mut ev).await, Event::Connected { .. }));
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    // Yeni bağlantı çalışıyor.
    assert!(c.friends().await.unwrap().is_empty());
}
