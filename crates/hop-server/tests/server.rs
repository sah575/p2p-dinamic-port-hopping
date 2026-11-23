//! Uçtan uca: gerçek TLS + WebSocket üzerinden kimlik doğrulama ve kayıt.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use hop_core::identity::Identity;
use hop_proto::client::{connect, ClientStream};
use hop_proto::msg::{ClientMsg, Envelope, ErrorCode, ServerMsg, B64};
use hop_proto::{auth, tls};
use hop_server::db::{format_invite, Db};
use hop_server::server::{serve, Options, Server};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;

struct TestServer {
    addr: String,
    pin: [u8; 32],
    server: Arc<Server>,
}

async fn start(opts: Options) -> TestServer {
    let ck = rcgen::generate_simple_self_signed(vec![tls::SERVER_NAME.to_string()]).unwrap();
    let cert = ck.cert.pem();
    let key = ck.key_pair.serialize_pem();
    let pin = tls::fingerprint(ck.cert.der());
    let server = Arc::new(Server {
        db: Db::open_in_memory().unwrap(),
        fingerprint: pin,
        tls: TlsAcceptor::from(tls::server_config(cert.as_bytes(), key.as_bytes()).unwrap()),
        opts,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(serve(listener, server.clone()));
    TestServer { addr, pin, server }
}

async fn send(ws: &mut ClientStream, id: u64, msg: ClientMsg) {
    let text = serde_json::to_string(&Envelope::new(Some(id), msg)).unwrap();
    ws.send(Message::Text(text)).await.unwrap();
}

/// Sonraki sunucu mesajı; bağlantı kapandıysa `None`.
async fn recv(ws: &mut ClientStream) -> Option<ServerMsg> {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("sunucu yanıt vermedi");
        match m {
            Some(Ok(Message::Text(t))) => {
                return Some(
                    serde_json::from_str::<Envelope<ServerMsg>>(&t)
                        .unwrap()
                        .body,
                )
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
            Some(Ok(_)) => continue,
        }
    }
}

fn error_code(m: Option<ServerMsg>) -> ErrorCode {
    match m {
        Some(ServerMsg::Error { code, .. }) => code,
        other => panic!("hata bekleniyordu: {other:?}"),
    }
}

/// hello + auth; `welcome` döner.
async fn login(ts: &TestServer, id: &Identity) -> (ClientStream, ServerMsg) {
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(
        &mut ws,
        1,
        ClientMsg::Hello {
            identity: B64(id.public().encode()),
        },
    )
    .await;
    let Some(ServerMsg::Challenge { nonce }) = recv(&mut ws).await else {
        panic!("challenge bekleniyordu");
    };
    let nonce: [u8; 32] = nonce.0.try_into().unwrap();
    let sig = id.sign(&auth::auth_message(&ts.pin, &nonce));
    send(
        &mut ws,
        2,
        ClientMsg::Auth {
            sig: B64(sig.to_vec()),
        },
    )
    .await;
    let welcome = recv(&mut ws).await.unwrap();
    (ws, welcome)
}

#[tokio::test]
async fn auth_register_with_invite_and_reconnect() {
    let ts = start(Options::default()).await;
    let alice = Identity::generate(1);
    let (mut ws, welcome) = login(&ts, &alice).await;
    let ServerMsg::Welcome {
        peer_id,
        registered,
        nickname,
    } = welcome
    else {
        panic!("welcome bekleniyordu: {welcome:?}");
    };
    assert_eq!(peer_id, alice.peer_id().to_string());
    assert!(!registered);
    assert_eq!(nickname, None);

    // Kapalı sunucu: davetsiz kayıt yok, yanlış kod yok.
    send(&mut ws, 3, ClientMsg::Register { invite: None }).await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::InvalidInvite);
    send(
        &mut ws,
        4,
        ClientMsg::Register {
            invite: Some("AAAA-BBBB-CCCC-DDDD".into()),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::InvalidInvite);

    let code = ts.server.db.create_invite(now(), 3600).unwrap();
    send(
        &mut ws,
        5,
        ClientMsg::Register {
            invite: Some(format_invite(&code)),
        },
    )
    .await;
    assert!(
        matches!(recv(&mut ws).await, Some(ServerMsg::Registered { peer_id: p }) if p == peer_id)
    );
    send(&mut ws, 6, ClientMsg::Ping).await;
    assert!(matches!(recv(&mut ws).await, Some(ServerMsg::Pong)));
    send(
        &mut ws,
        7,
        ClientMsg::Register {
            invite: Some(code.clone()),
        },
    )
    .await;
    assert_eq!(
        error_code(recv(&mut ws).await),
        ErrorCode::AlreadyRegistered
    );
    drop(ws);

    // Yeniden bağlanınca kayıtlı görünür.
    let (_ws, welcome) = login(&ts, &alice).await;
    assert!(matches!(
        welcome,
        ServerMsg::Welcome {
            registered: true,
            ..
        }
    ));

    // Kullanılmış kod başka kimlik için geçersiz.
    let bob = Identity::generate(1);
    let (mut ws, _) = login(&ts, &bob).await;
    send(&mut ws, 3, ClientMsg::Register { invite: Some(code) }).await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::InvalidInvite);
}

#[tokio::test]
async fn open_registration_needs_no_invite() {
    let ts = start(Options {
        open_registration: true,
        ..Options::default()
    })
    .await;
    let (mut ws, _) = login(&ts, &Identity::generate(1)).await;
    send(&mut ws, 3, ClientMsg::Register { invite: None }).await;
    assert!(matches!(
        recv(&mut ws).await,
        Some(ServerMsg::Registered { .. })
    ));
}

#[tokio::test]
async fn bad_signature_is_rejected() {
    let ts = start(Options::default()).await;
    let alice = Identity::generate(1);
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(
        &mut ws,
        1,
        ClientMsg::Hello {
            identity: B64(alice.public().encode()),
        },
    )
    .await;
    let Some(ServerMsg::Challenge { nonce }) = recv(&mut ws).await else {
        panic!()
    };
    let nonce: [u8; 32] = nonce.0.try_into().unwrap();
    // Başka bir sunucunun parmak izine bağlı imza (aktarma saldırısı) kabul edilmez.
    let sig = alice.sign(&auth::auth_message(&[0u8; 32], &nonce));
    send(
        &mut ws,
        2,
        ClientMsg::Auth {
            sig: B64(sig.to_vec()),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::Unauthorized);
    assert!(recv(&mut ws).await.is_none(), "bağlantı kapanmalı");

    // Başkasının kimliğiyle (anahtarı olmadan) giriş: imza tutmaz.
    let mallory = Identity::generate(1);
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(
        &mut ws,
        1,
        ClientMsg::Hello {
            identity: B64(alice.public().encode()),
        },
    )
    .await;
    let Some(ServerMsg::Challenge { nonce }) = recv(&mut ws).await else {
        panic!()
    };
    let nonce: [u8; 32] = nonce.0.try_into().unwrap();
    let sig = mallory.sign(&auth::auth_message(&ts.pin, &nonce));
    send(
        &mut ws,
        2,
        ClientMsg::Auth {
            sig: B64(sig.to_vec()),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::Unauthorized);
}

#[tokio::test]
async fn garbage_identity_and_unauthenticated_commands() {
    let ts = start(Options::default()).await;
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(
        &mut ws,
        1,
        ClientMsg::Hello {
            identity: B64(vec![7; 136]),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::Unauthorized);

    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(&mut ws, 1, ClientMsg::Register { invite: None }).await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::Unauthorized);
    assert!(recv(&mut ws).await.is_none());

    // Ayrıştırılamayan mesaj bağlantıyı düşürmez.
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    ws.send(Message::Text("{\"t\":\"yok\"}".into()))
        .await
        .unwrap();
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::BadRequest);
}

#[tokio::test]
async fn wrong_pin_fails_tls() {
    let ts = start(Options::default()).await;
    let mut wrong = ts.pin;
    wrong[0] ^= 1;
    assert!(connect(&ts.addr, wrong).await.is_err());
}

#[tokio::test]
async fn auth_timeout_closes_connection() {
    let ts = start(Options {
        auth_timeout: Duration::from_millis(300),
        ..Options::default()
    })
    .await;
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::Unauthorized);
    assert!(recv(&mut ws).await.is_none());
}

#[tokio::test]
async fn rate_limit_closes_flooding_client() {
    let ts = start(Options {
        rate_per_sec: 1.0,
        rate_burst: 5.0,
        ..Options::default()
    })
    .await;
    let (mut ws, _) = login(&ts, &Identity::generate(1)).await; // 2 jeton
    for i in 0..10 {
        send(&mut ws, 10 + i, ClientMsg::Ping).await;
    }
    let mut pongs = 0;
    let code = loop {
        match recv(&mut ws).await {
            Some(ServerMsg::Pong) => pongs += 1,
            other => break error_code(other),
        }
    };
    assert_eq!(code, ErrorCode::RateLimited);
    assert!((3..=4).contains(&pongs), "pong sayısı {pongs}");
    assert!(recv(&mut ws).await.is_none());
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}
