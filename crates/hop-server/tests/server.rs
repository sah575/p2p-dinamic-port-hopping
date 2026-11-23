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
    let server = Arc::new(Server::new(
        Db::open_in_memory().unwrap(),
        pin,
        TlsAcceptor::from(tls::server_config(cert.as_bytes(), key.as_bytes()).unwrap()),
        opts,
    ));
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
    send(
        &mut ws,
        3,
        ClientMsg::Register {
            invite: None,
            nickname: None,
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::InvalidInvite);
    send(
        &mut ws,
        4,
        ClientMsg::Register {
            invite: Some("AAAA-BBBB-CCCC-DDDD".into()),
            nickname: None,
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
            nickname: None,
        },
    )
    .await;
    assert!(
        matches!(recv(&mut ws).await, Some(ServerMsg::Registered { peer_id: p, .. }) if p == peer_id)
    );
    send(&mut ws, 6, ClientMsg::Ping).await;
    assert!(matches!(recv(&mut ws).await, Some(ServerMsg::Pong)));
    send(
        &mut ws,
        7,
        ClientMsg::Register {
            invite: Some(code.clone()),
            nickname: None,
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
    send(
        &mut ws,
        3,
        ClientMsg::Register {
            invite: Some(code),
            nickname: None,
        },
    )
    .await;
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
    send(
        &mut ws,
        3,
        ClientMsg::Register {
            invite: None,
            nickname: None,
        },
    )
    .await;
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
    send(
        &mut ws,
        1,
        ClientMsg::Register {
            invite: None,
            nickname: None,
        },
    )
    .await;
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

/// Açık kayıt + kayıtlı bağlantı.
async fn registered(ts: &TestServer, id: &Identity, nickname: Option<&str>) -> ClientStream {
    let (mut ws, _) = login(ts, id).await;
    send(
        &mut ws,
        3,
        ClientMsg::Register {
            invite: None,
            nickname: nickname.map(Into::into),
        },
    )
    .await;
    assert!(matches!(
        recv(&mut ws).await,
        Some(ServerMsg::Registered { .. })
    ));
    ws
}

fn open() -> Options {
    Options {
        open_registration: true,
        ..Options::default()
    }
}

#[tokio::test]
async fn nickname_register_and_lookup() {
    let ts = start(open()).await;
    let alice = Identity::generate(1);
    let (mut ws, _) = login(&ts, &alice).await;
    send(
        &mut ws,
        3,
        ClientMsg::Register {
            invite: None,
            nickname: Some("Ali_42".into()),
        },
    )
    .await;
    match recv(&mut ws).await {
        Some(ServerMsg::Registered { nickname, .. }) => {
            assert_eq!(nickname.as_deref(), Some("ali_42"))
        }
        other => panic!("{other:?}"),
    }

    let bob = Identity::generate(1);
    let mut ws = registered(&ts, &bob, None).await;
    send(
        &mut ws,
        4,
        ClientMsg::Lookup {
            nickname: "ALI_42".into(),
        },
    )
    .await;
    let Some(ServerMsg::Found {
        nickname,
        peer_id,
        identity,
    }) = recv(&mut ws).await
    else {
        panic!("found bekleniyordu");
    };
    assert_eq!(nickname, "ali_42");
    assert_eq!(peer_id, alice.peer_id().to_string());
    // İstemci tarafı kontrolü: kimlik geçerli ve peer_id ondan türüyor.
    let pi = hop_core::identity::PublicIdentity::decode(&identity.0).unwrap();
    pi.verify().unwrap();
    assert_eq!(pi.peer_id().to_string(), peer_id);

    send(
        &mut ws,
        5,
        ClientMsg::Lookup {
            nickname: "kimse_yok".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::NotFound);
    send(
        &mut ws,
        6,
        ClientMsg::Lookup {
            nickname: "ali veli".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::InvalidNickname);
}

#[tokio::test]
async fn taken_nickname_does_not_burn_invite() {
    let ts = start(Options::default()).await;
    let code = ts.server.db.create_invite(now(), 3600).unwrap();
    ts.server
        .db
        .register("X", b"x", None, Some("ali"), now())
        .unwrap()
        .unwrap();

    let (mut ws, _) = login(&ts, &Identity::generate(1)).await;
    for (id, nick, want) in [
        (3, "ali", ErrorCode::NicknameTaken),
        (4, "admin", ErrorCode::InvalidNickname),
        (5, "a", ErrorCode::InvalidNickname),
    ] {
        send(
            &mut ws,
            id,
            ClientMsg::Register {
                invite: Some(code.clone()),
                nickname: Some(nick.into()),
            },
        )
        .await;
        assert_eq!(error_code(recv(&mut ws).await), want, "{nick}");
    }
    // Kod hâlâ geçerli.
    send(
        &mut ws,
        6,
        ClientMsg::Register {
            invite: Some(code),
            nickname: Some("veli".into()),
        },
    )
    .await;
    assert!(matches!(
        recv(&mut ws).await,
        Some(ServerMsg::Registered { .. })
    ));
}

#[tokio::test]
async fn directory_needs_account() {
    let ts = start(open()).await;
    let (mut ws, _) = login(&ts, &Identity::generate(1)).await;
    send(
        &mut ws,
        3,
        ClientMsg::SetNickname {
            nickname: "ali".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::NotRegistered);
    send(
        &mut ws,
        4,
        ClientMsg::Lookup {
            nickname: "ali".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::NotRegistered);
}

#[tokio::test]
async fn nickname_change_holds_old_name() {
    let ts = start(open()).await;
    let alice = Identity::generate(1);
    let mut a = registered(&ts, &alice, Some("ali")).await;
    let mut b = registered(&ts, &Identity::generate(1), None).await;

    send(
        &mut a,
        4,
        ClientMsg::SetNickname {
            nickname: "Veli".into(),
        },
    )
    .await;
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::NicknameSet { nickname }) if nickname == "veli"
    ));

    send(
        &mut b,
        4,
        ClientMsg::Lookup {
            nickname: "ali".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut b).await), ErrorCode::NotFound);
    // Eski ad 30 gün bekletilir.
    send(
        &mut b,
        5,
        ClientMsg::SetNickname {
            nickname: "ali".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut b).await), ErrorCode::NicknameTaken);
    send(
        &mut b,
        6,
        ClientMsg::SetNickname {
            nickname: "veli".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut b).await), ErrorCode::NicknameTaken);

    drop(a);
    let (_a, welcome) = login(&ts, &alice).await;
    assert!(matches!(
        welcome,
        ServerMsg::Welcome { nickname: Some(n), .. } if n == "veli"
    ));
}

#[tokio::test]
async fn lookup_rate_limit() {
    let ts = start(Options {
        lookups_per_min: 3.0,
        ..open()
    })
    .await;
    let mut ws = registered(&ts, &Identity::generate(1), None).await;
    for i in 0..3 {
        send(
            &mut ws,
            10 + i,
            ClientMsg::Lookup {
                nickname: "kimse".into(),
            },
        )
        .await;
        assert_eq!(error_code(recv(&mut ws).await), ErrorCode::NotFound);
    }
    send(
        &mut ws,
        20,
        ClientMsg::Lookup {
            nickname: "kimse".into(),
        },
    )
    .await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::RateLimited);
    assert!(recv(&mut ws).await.is_none());
}

// ---- Arkadaşlık (2.4) ----

async fn req(ws: &mut ClientStream, msg: ClientMsg) -> Option<ServerMsg> {
    send(ws, 99, msg).await;
    recv(ws).await
}

fn friend_request(to: &Identity) -> ClientMsg {
    ClientMsg::FriendRequest {
        to: to.peer_id().to_string(),
    }
}

/// `friends` → (peer_id, online) listesi.
async fn friends(ws: &mut ClientStream) -> Vec<(String, bool)> {
    match req(ws, ClientMsg::Friends).await {
        Some(ServerMsg::FriendsList { friends }) => friends
            .into_iter()
            .map(|f| (f.info.peer_id, f.online))
            .collect(),
        other => panic!("friends_list bekleniyordu: {other:?}"),
    }
}

#[tokio::test]
async fn friend_request_accept_with_live_notifications() {
    let ts = start(open()).await;
    let (alice, bob) = (Identity::generate(1), Identity::generate(1));
    let mut a = registered(&ts, &alice, Some("alice")).await;
    let mut b = registered(&ts, &bob, Some("bob")).await;

    assert!(matches!(
        req(&mut a, friend_request(&bob)).await,
        Some(ServerMsg::RequestSent { to }) if to == bob.peer_id().to_string()
    ));
    // Bob çevrimiçi: istek anında gelir, gönderenin kimliğiyle.
    match recv(&mut b).await {
        Some(ServerMsg::FriendRequestIn { from }) => {
            assert_eq!(from.peer_id, alice.peer_id().to_string());
            assert_eq!(from.nickname.as_deref(), Some("alice"));
            assert_eq!(from.identity.0, alice.public().encode());
        }
        other => panic!("{other:?}"),
    }
    match req(&mut b, ClientMsg::Requests).await {
        Some(ServerMsg::RequestsList { incoming, outgoing }) => {
            assert_eq!(incoming.len(), 1);
            assert!(outgoing.is_empty());
        }
        other => panic!("{other:?}"),
    }
    match req(&mut a, ClientMsg::Requests).await {
        Some(ServerMsg::RequestsList { incoming, outgoing }) => {
            assert!(incoming.is_empty());
            assert_eq!(outgoing[0].nickname.as_deref(), Some("bob"));
        }
        other => panic!("{other:?}"),
    }

    let accept = ClientMsg::Respond {
        from: alice.peer_id().to_string(),
        accept: true,
    };
    match req(&mut b, accept.clone()).await {
        Some(ServerMsg::FriendAdded { friend }) => {
            assert_eq!(friend.peer_id, alice.peer_id().to_string());
            assert_eq!(friend.identity.0, alice.public().encode());
        }
        other => panic!("{other:?}"),
    }
    match recv(&mut a).await {
        Some(ServerMsg::FriendAdded { friend }) => {
            assert_eq!(friend.peer_id, bob.peer_id().to_string());
            assert_eq!(friend.nickname.as_deref(), Some("bob"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        friends(&mut a).await,
        vec![(bob.peer_id().to_string(), true)]
    );
    assert_eq!(
        friends(&mut b).await,
        vec![(alice.peer_id().to_string(), true)]
    );
    // İkinci kabul / tekrar istek.
    assert_eq!(error_code(req(&mut b, accept).await), ErrorCode::NotFound);
    assert_eq!(
        error_code(req(&mut a, friend_request(&bob)).await),
        ErrorCode::AlreadyFriends
    );

    // Bob çıkınca listede çevrimdışı görünür.
    drop(b);
    let mut online = true;
    for _ in 0..50 {
        online = friends(&mut a).await[0].1;
        if !online {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!online, "bob hâlâ çevrimiçi görünüyor");
}

#[tokio::test]
async fn offline_request_waits_and_reject_is_silent() {
    let ts = start(open()).await;
    let (alice, bob) = (Identity::generate(1), Identity::generate(1));
    let mut a = registered(&ts, &alice, None).await;
    drop(registered(&ts, &bob, None).await); // bob hesabı var, çevrimdışı

    assert!(matches!(
        req(&mut a, friend_request(&bob)).await,
        Some(ServerMsg::RequestSent { .. })
    ));
    let (mut b, _) = login(&ts, &bob).await;
    match req(&mut b, ClientMsg::Requests).await {
        Some(ServerMsg::RequestsList { incoming, .. }) => {
            assert_eq!(incoming[0].peer_id, alice.peer_id().to_string())
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        req(
            &mut b,
            ClientMsg::Respond {
                from: alice.peer_id().to_string(),
                accept: false,
            }
        )
        .await,
        Some(ServerMsg::Ok)
    ));
    // Alice'e bildirim gitmez; bir sonraki mesajı kendi isteğinin cevabıdır.
    assert!(friends(&mut a).await.is_empty());
    match req(&mut a, ClientMsg::Requests).await {
        Some(ServerMsg::RequestsList { outgoing, .. }) => assert!(outgoing.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn mutual_requests_become_friends() {
    let ts = start(open()).await;
    let (alice, bob) = (Identity::generate(1), Identity::generate(1));
    let mut a = registered(&ts, &alice, None).await;
    let mut b = registered(&ts, &bob, None).await;
    req(&mut a, friend_request(&bob)).await.unwrap();
    assert!(matches!(
        recv(&mut b).await,
        Some(ServerMsg::FriendRequestIn { .. })
    ));
    assert!(matches!(
        req(&mut b, friend_request(&alice)).await,
        Some(ServerMsg::FriendAdded { friend }) if friend.peer_id == alice.peer_id().to_string()
    ));
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::FriendAdded { friend }) if friend.peer_id == bob.peer_id().to_string()
    ));
}

#[tokio::test]
async fn friend_request_errors() {
    let ts = start(open()).await;
    let alice = Identity::generate(1);
    let mut a = registered(&ts, &alice, None).await;
    assert_eq!(
        error_code(req(&mut a, friend_request(&alice)).await),
        ErrorCode::BadRequest
    );
    assert_eq!(
        error_code(req(&mut a, friend_request(&Identity::generate(1))).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        error_code(
            req(
                &mut a,
                ClientMsg::Respond {
                    from: "YOK".into(),
                    accept: true
                }
            )
            .await
        ),
        ErrorCode::NotFound
    );
    // Hesabı olmayan arkadaşlık işlemi yapamaz.
    let (mut x, _) = login(&ts, &Identity::generate(1)).await;
    assert_eq!(
        error_code(req(&mut x, friend_request(&alice)).await),
        ErrorCode::NotRegistered
    );
    assert_eq!(
        error_code(req(&mut x, ClientMsg::Friends).await),
        ErrorCode::NotRegistered
    );
}

#[tokio::test]
async fn second_login_replaces_first() {
    let ts = start(open()).await;
    let alice = Identity::generate(1);
    let mut first = registered(&ts, &alice, None).await;
    let (mut second, _) = login(&ts, &alice).await;
    assert_eq!(
        error_code(recv(&mut first).await),
        ErrorCode::SessionReplaced
    );
    assert!(recv(&mut first).await.is_none());
    assert!(matches!(
        req(&mut second, ClientMsg::Ping).await,
        Some(ServerMsg::Pong)
    ));
    // Bildirimler yeni bağlantıya gider.
    let bob = Identity::generate(1);
    let mut b = registered(&ts, &bob, None).await;
    req(&mut b, friend_request(&alice)).await.unwrap();
    assert!(matches!(
        recv(&mut second).await,
        Some(ServerMsg::FriendRequestIn { .. })
    ));
}

#[tokio::test]
async fn friend_request_rate_limit() {
    let ts = start(Options {
        friend_requests_per_hour: 2.0,
        ..open()
    })
    .await;
    let mut a = registered(&ts, &Identity::generate(1), None).await;
    for _ in 0..2 {
        // Var olmayan hesaplar da sınırdan düşer (tarama yavaşlar).
        assert_eq!(
            error_code(req(&mut a, friend_request(&Identity::generate(1))).await),
            ErrorCode::NotFound
        );
    }
    assert_eq!(
        error_code(req(&mut a, friend_request(&Identity::generate(1))).await),
        ErrorCode::RateLimited
    );
    assert!(recv(&mut a).await.is_none());
}
