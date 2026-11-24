//! STUN istemcisi: yerel sahte sunucuya ve (elle) gerçek coturn'e karşı.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hop_core::stun::{attr, Class, Message};
use hop_net::stun::binding;
use tokio::net::UdpSocket;

/// Binding isteklerine kaynak adresiyle cevap veren sahte sunucu. İlk `drop` isteği yanıtsız
/// bırakır; önce bir çöp paket ve yanlış işlem kimlikli bir cevap da yollar (yok sayılmalı).
async fn fake_server(drop: usize) -> (SocketAddr, Arc<AtomicUsize>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let s = seen.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let (n, from) = sock.recv_from(&mut buf).await.unwrap();
            let Ok(req) = Message::decode(&buf[..n]) else {
                continue;
            };
            if s.fetch_add(1, Ordering::SeqCst) < drop {
                continue;
            }
            sock.send_to(&[0x41; 40], from).await.unwrap();
            let mut wrong = Message::new(Class::Success, req.method, [9; 12]);
            wrong.add_xor_address(attr::XOR_MAPPED_ADDRESS, "1.2.3.4:5".parse().unwrap());
            sock.send_to(&wrong.encode(None, true), from).await.unwrap();
            let mut resp = Message::new(Class::Success, req.method, req.txid);
            resp.add_xor_address(attr::XOR_MAPPED_ADDRESS, from);
            sock.send_to(&resp.encode(None, true), from).await.unwrap();
        }
    });
    (addr, seen)
}

#[tokio::test]
async fn learns_own_address() {
    let (server, _) = fake_server(0).await;
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mapped = binding(&sock, server, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(mapped, sock.local_addr().unwrap());
}

#[tokio::test]
async fn retransmits_on_loss() {
    let (server, seen) = fake_server(2).await;
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mapped = binding(&sock, server, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(mapped, sock.local_addr().unwrap());
    assert_eq!(
        seen.load(Ordering::SeqCst),
        3,
        "iki kayıptan sonra üçüncü deneme"
    );
}

#[tokio::test]
async fn times_out_without_server() {
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let t = std::time::Instant::now();
    let err = binding(
        &sock,
        silent.local_addr().unwrap(),
        Duration::from_millis(400),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        t.elapsed() < Duration::from_millis(900),
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test]
async fn error_response_is_reported() {
    let sock_srv = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = sock_srv.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        let (n, from) = sock_srv.recv_from(&mut buf).await.unwrap();
        let req = Message::decode(&buf[..n]).unwrap();
        let mut resp = Message::new(Class::Error, req.method, req.txid);
        let mut v = vec![0, 0, 4, 20];
        v.extend_from_slice(b"Unknown Attribute");
        resp.add(attr::ERROR_CODE, v);
        sock_srv
            .send_to(&resp.encode(None, true), from)
            .await
            .unwrap();
    });
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let err = binding(&sock, server, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("420"), "{err}");
}

/// Gerçek coturn'e karşı (elle): `HOP_STUN=188.132.198.43:3478 cargo test -p hop-net --test stun live -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_server() {
    let server: SocketAddr = std::env::var("HOP_STUN")
        .expect("HOP_STUN")
        .parse()
        .unwrap();
    let sock = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let local = sock.local_addr().unwrap();
    let t = std::time::Instant::now();
    let mapped = binding(&sock, server, Duration::from_secs(3))
        .await
        .unwrap();
    println!(
        "yerel port {} → dış adres {mapped} ({:?}); port korunmuş: {}",
        local.port(),
        t.elapsed(),
        mapped.port() == local.port()
    );
    // Aynı soketten ikinci istek: dış adres aynı kalmalı (aynı hedef).
    let again = binding(&sock, server, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(again, mapped);
}

/// İki sahte sunucu; ikincisi dış portu +1 bildirir (simetrik NAT benzetimi).
async fn mapping_server(port_shift: u16) -> SocketAddr {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let (n, mut from) = sock.recv_from(&mut buf).await.unwrap();
            let Ok(req) = Message::decode(&buf[..n]) else {
                continue;
            };
            let to = from;
            from.set_port(from.port() + port_shift);
            let mut resp = Message::new(Class::Success, req.method, req.txid);
            resp.add_xor_address(attr::XOR_MAPPED_ADDRESS, from);
            sock.send_to(&resp.encode(None, true), to).await.unwrap();
        }
    });
    addr
}

#[tokio::test]
async fn nat_detection_against_fake_servers() {
    use hop_net::nat::{detect, NatBehavior};
    let t = Duration::from_millis(500);
    // NAT yok: iki sunucu da yerel adresi görür.
    let (s1, s2) = (mapping_server(0).await, mapping_server(0).await);
    let r = detect(&[s1, s2], t).await.unwrap();
    assert_eq!(r.behavior, NatBehavior::NoNat);
    assert_eq!(r.mapped.len(), 2);
    // Hedefe göre değişen dış port: simetrik.
    let s3 = mapping_server(1).await;
    assert_eq!(
        detect(&[s1, s3], t).await.unwrap().behavior,
        NatBehavior::EndpointDependent
    );
    // Biri cevap vermiyor: yerel adres göründüğü için yine NAT yok; ikisi de yoksa engelli.
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dead = silent.local_addr().unwrap();
    assert_eq!(
        detect(&[s1, dead], t).await.unwrap().behavior,
        NatBehavior::NoNat
    );
    assert_eq!(
        detect(&[dead], t).await.unwrap().behavior,
        NatBehavior::Blocked
    );
}

/// Gerçek sunucuya karşı: `HOP_STUN=IP:3478,IP:3480 cargo test -p hop-net --test stun live_nat -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_nat() {
    let servers: Vec<SocketAddr> = std::env::var("HOP_STUN")
        .expect("HOP_STUN")
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let r = hop_net::nat::detect(&servers, Duration::from_secs(2))
        .await
        .unwrap();
    println!(
        "yerel {} · {:?} · {}",
        r.local,
        r.mapped,
        r.behavior.describe()
    );
}

/// Gerçek coturn'e karşı TURN (elle):
/// `HOP_TURN=IP:3478 HOP_TURN_USER=… HOP_TURN_PASS=… HOP_STUN=IP:3478 cargo test -p hop-net --test stun live_turn -- --ignored --nocapture`
/// İkinci bir yerel soket "karşı taraf" olur: relay üzerinden iki yönde paket geçer.
#[tokio::test]
#[ignore]
async fn live_turn() {
    use hop_net::turn::TurnSocket;
    let server: SocketAddr = std::env::var("HOP_TURN")
        .expect("HOP_TURN")
        .parse()
        .unwrap();
    let user = std::env::var("HOP_TURN_USER").expect("HOP_TURN_USER");
    let pass = std::env::var("HOP_TURN_PASS").expect("HOP_TURN_PASS");
    let stun: SocketAddr = std::env::var("HOP_STUN")
        .expect("HOP_STUN")
        .parse()
        .unwrap();
    let t0 = std::time::Instant::now();
    let (mut turn, relayed) = TurnSocket::allocate(server, &user, &pass, Duration::from_secs(5))
        .await
        .unwrap();
    println!("relay adresi {relayed} ({:?})", t0.elapsed());

    // Karşı taraf: ayrı soket, dış adresi STUN ile.
    let peer_sock = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let peer = binding(&peer_sock, stun, Duration::from_secs(3))
        .await
        .unwrap();
    turn.bind(peer, Duration::from_secs(5)).await.unwrap();
    println!("kanal bağlandı → karşı {peer}");

    // Karşı önce relay adresine gönderir: kendi NAT'ı o adresten geleni kabul etsin
    // (mobil CGNAT port kısıtlı filtreleme yapıyor; gerçekte iki taraf da gönderir).
    peer_sock.send_to(b"ac", relayed).await.unwrap();
    let (_, opened) = turn.recv(Duration::from_secs(3)).await.unwrap();
    assert_eq!(opened, b"ac");
    // Biz → relay → karşı.
    turn.send_to(peer, b"relay uzerinden merhaba")
        .await
        .unwrap();
    let mut buf = [0u8; 1500];
    let (n, from) = tokio::time::timeout(Duration::from_secs(3), peer_sock.recv_from(&mut buf))
        .await
        .expect("karşıya ulaşmadı")
        .unwrap();
    assert_eq!(&buf[..n], b"relay uzerinden merhaba");
    assert_eq!(from, relayed, "karşı, paketi relay adresinden görür");
    // Karşı → relay → biz.
    peer_sock.send_to(b"cevap", relayed).await.unwrap();
    let (got_from, data) = turn.recv(Duration::from_secs(3)).await.unwrap();
    assert_eq!((got_from, data.as_slice()), (peer, &b"cevap"[..]));
    println!("iki yön tamam ({:?})", t0.elapsed());
    turn.release().await.unwrap();
}

/// Relay ↔ relay (elle, Faz 3.7): iki allocation aynı coturn'de birbirine iletir mi?
/// `HOP_TURN=IP:3478 HOP_TURN_USER=… HOP_TURN_PASS=… cargo test -p hop-net --test stun live_relay_to_relay -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_relay_to_relay() {
    use hop_net::turn::TurnSocket;
    let server: SocketAddr = std::env::var("HOP_TURN")
        .expect("HOP_TURN")
        .parse()
        .unwrap();
    let user = std::env::var("HOP_TURN_USER").expect("HOP_TURN_USER");
    let pass = std::env::var("HOP_TURN_PASS").expect("HOP_TURN_PASS");
    let t = Duration::from_secs(5);
    let (mut a, ra) = TurnSocket::allocate(server, &user, &pass, t).await.unwrap();
    let (mut b, rb) = TurnSocket::allocate(server, &user, &pass, t).await.unwrap();
    println!("relay A {ra}, relay B {rb}");
    a.bind(rb, t).await.unwrap();
    b.bind(ra, t).await.unwrap();
    a.send_to(rb, b"a->b").await.unwrap();
    let (from, data) = b.recv(Duration::from_secs(3)).await.expect("B'ye ulaşmadı");
    assert_eq!((from, data.as_slice()), (ra, &b"a->b"[..]));
    b.send_to(ra, b"b->a").await.unwrap();
    let (from, data) = a.recv(Duration::from_secs(3)).await.expect("A'ya ulaşmadı");
    assert_eq!((from, data.as_slice()), (rb, &b"b->a"[..]));
    println!("relay ↔ relay iki yön tamam");
    a.release().await.unwrap();
    b.release().await.unwrap();
}
