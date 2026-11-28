//! Uçtan uca: gerçek TLS + WebSocket üzerinden kimlik doğrulama ve kayıt.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use hop_core::identity::Identity;
use hop_proto::client::{connect, ClientStream};
use hop_proto::msg::{ClientMsg, Envelope, ErrorCode, ServerMsg, B64, MAX_SIGNAL_BYTES};
use hop_proto::{auth, tls};
use hop_server::db::{format_invite, Db};
use hop_server::server::{serve, Options, Server};
use hop_server::turn::TurnConfig;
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
        stun,
    } = welcome
    else {
        panic!("welcome bekleniyordu: {welcome:?}");
    };
    assert_eq!(peer_id, alice.peer_id().to_string());
    assert!(!registered);
    assert_eq!(nickname, None);
    assert!(stun.is_empty(), "STUN ayarlanmadıysa bildirilmez");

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
async fn registered_account_is_told_so_even_without_invite() {
    let ts = start(Options::default()).await; // kapalı sunucu
    let alice = Identity::generate(1);
    ts.server
        .db
        .register(
            &alice.peer_id().to_string(),
            &alice.public().encode(),
            None,
            None,
            now(),
        )
        .unwrap()
        .unwrap();
    let (mut ws, _) = login(&ts, &alice).await;
    send(
        &mut ws,
        3,
        ClientMsg::Register {
            invite: None,
            nickname: Some("ali".into()),
        },
    )
    .await;
    assert_eq!(
        error_code(recv(&mut ws).await),
        ErrorCode::AlreadyRegistered
    );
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
        proof: None,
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
        Some(ServerMsg::FriendRequestIn { from, proof }) => {
            assert!(proof.is_none());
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
            assert_eq!(friend.info.peer_id, alice.peer_id().to_string());
            assert_eq!(friend.info.identity.0, alice.public().encode());
        }
        other => panic!("{other:?}"),
    }
    match recv(&mut a).await {
        Some(ServerMsg::FriendAdded { friend }) => {
            assert_eq!(friend.info.peer_id, bob.peer_id().to_string());
            assert_eq!(friend.info.nickname.as_deref(), Some("bob"));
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

    // Bob çıkınca Alice'e varlık bildirimi gelir; listede çevrimdışı görünür.
    drop(b);
    match recv(&mut a).await {
        Some(ServerMsg::Presence { peer_id, online }) => {
            assert_eq!(peer_id, bob.peer_id().to_string());
            assert!(!online);
        }
        other => panic!("presence bekleniyordu: {other:?}"),
    }
    assert_eq!(
        friends(&mut a).await,
        vec![(bob.peer_id().to_string(), false)]
    );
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
        Some(ServerMsg::FriendAdded { friend }) if friend.info.peer_id == alice.peer_id().to_string()
    ));
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::FriendAdded { friend }) if friend.info.peer_id == bob.peer_id().to_string()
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

// ---- Varlık, sinyal, TURN (2.5) ----

/// İki arkadaş, ikisi de bağlı; bildirimler tüketilmiş.
async fn friends_pair(ts: &TestServer) -> (Identity, Identity, ClientStream, ClientStream) {
    let (alice, bob) = (Identity::generate(1), Identity::generate(1));
    let mut a = registered(ts, &alice, None).await;
    let mut b = registered(ts, &bob, None).await;
    req(&mut a, friend_request(&bob)).await.unwrap();
    assert!(matches!(
        recv(&mut b).await,
        Some(ServerMsg::FriendRequestIn { .. })
    ));
    let accept = ClientMsg::Respond {
        from: alice.peer_id().to_string(),
        accept: true,
    };
    match req(&mut b, accept).await {
        Some(ServerMsg::FriendAdded { friend }) => assert!(friend.online),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::FriendAdded { .. })
    ));
    (alice, bob, a, b)
}

#[tokio::test]
async fn presence_goes_only_to_friends() {
    let ts = start(open()).await;
    let (alice, bob, mut a, b) = friends_pair(&ts).await;
    let mut stranger = registered(&ts, &Identity::generate(1), None).await;

    drop(b);
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::Presence { peer_id, online: false }) if peer_id == bob.peer_id().to_string()
    ));
    let (_b, _) = login(&ts, &bob).await;
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::Presence { peer_id, online: true }) if peer_id == bob.peer_id().to_string()
    ));
    // Arkadaş olmayan hiçbir varlık bildirimi almadı: sıradaki mesajı kendi cevabı.
    assert!(matches!(
        req(&mut stranger, ClientMsg::Ping).await,
        Some(ServerMsg::Pong)
    ));
    let _ = alice;
}

#[tokio::test]
async fn signal_between_friends() {
    let ts = start(open()).await;
    let (alice, bob, mut a, mut b) = friends_pair(&ts).await;
    let blob = vec![0xAB; MAX_SIGNAL_BYTES];
    let sig = |to: &Identity, blob: Vec<u8>| ClientMsg::Signal {
        to: to.peer_id().to_string(),
        blob: B64(blob),
    };

    assert!(matches!(
        req(&mut a, sig(&bob, blob.clone())).await,
        Some(ServerMsg::Ok)
    ));
    match recv(&mut b).await {
        Some(ServerMsg::SignalIn { from, blob: got }) => {
            assert_eq!(from, alice.peer_id().to_string());
            assert_eq!(got.0, blob, "içerik değişmeden iletilmeli");
        }
        other => panic!("{other:?}"),
    }
    // Ters yön.
    assert!(matches!(
        req(&mut b, sig(&alice, b"cevap".to_vec())).await,
        Some(ServerMsg::Ok)
    ));
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::SignalIn { blob, .. }) if blob.0 == b"cevap"
    ));

    // 4 KiB sınırı.
    assert_eq!(
        error_code(req(&mut a, sig(&bob, vec![0; MAX_SIGNAL_BYTES + 1])).await),
        ErrorCode::BadRequest
    );
    // Arkadaş olmayana sinyal yok.
    let carol = Identity::generate(1);
    let _c = registered(&ts, &carol, None).await;
    assert_eq!(
        error_code(req(&mut a, sig(&carol, b"x".to_vec())).await),
        ErrorCode::NotFriends
    );
    // Çevrimdışı arkadaşa sinyal yok.
    drop(b);
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::Presence { online: false, .. })
    ));
    assert_eq!(
        error_code(req(&mut a, sig(&bob, b"x".to_vec())).await),
        ErrorCode::PeerOffline
    );
}

#[tokio::test]
async fn turn_credentials_rules() {
    // TURN ayarlı değil.
    let ts = start(open()).await;
    let (_, _, mut a, _b) = friends_pair(&ts).await;
    assert_eq!(
        error_code(req(&mut a, ClientMsg::TurnCredentials).await),
        ErrorCode::Unavailable
    );

    let ts = start(Options {
        turn: Some(TurnConfig {
            secret: "hop-test-secret".into(),
            urls: vec!["turn:192.0.2.1:3478?transport=udp".into()],
            ttl: Duration::from_secs(600),
        }),
        ..open()
    })
    .await;
    // Arkadaşı olmayan alamaz.
    let mut lonely = registered(&ts, &Identity::generate(1), None).await;
    assert_eq!(
        error_code(req(&mut lonely, ClientMsg::TurnCredentials).await),
        ErrorCode::NotFriends
    );

    let (alice, _, mut a, _b) = friends_pair(&ts).await;
    let before = now();
    match req(&mut a, ClientMsg::TurnCredentials).await {
        Some(ServerMsg::TurnCredentials {
            username,
            password,
            ttl,
            urls,
        }) => {
            assert_eq!(ttl, 600);
            assert_eq!(urls, vec!["turn:192.0.2.1:3478?transport=udp"]);
            let (expiry, pid) = username.split_once(':').unwrap();
            assert_eq!(pid, alice.peer_id().to_string());
            let expiry: i64 = expiry.parse().unwrap();
            assert!((before + 600..=now() + 600).contains(&expiry));
            // coturn'ün yapacağı kontrol.
            let (_, want) = hop_server::turn::credentials(
                "hop-test-secret",
                pid,
                expiry - 600,
                Duration::from_secs(600),
            );
            assert_eq!(password, want);
        }
        other => panic!("{other:?}"),
    }
}

/// Faz 4.4: QR eşleştirme kanıtı karşıya olduğu gibi iletilir; 64 bayttan uzunu reddedilir.
#[tokio::test]
async fn pair_proof_is_relayed_and_bounded() {
    let ts = start(open()).await;
    let (alice, bob) = (Identity::generate(1), Identity::generate(1));
    let mut a = registered(&ts, &alice, Some("alice")).await;
    let mut b = registered(&ts, &bob, Some("bob")).await;
    let long = ClientMsg::FriendRequest {
        to: bob.peer_id().to_string(),
        proof: Some(hop_proto::msg::B64(vec![1; 65])),
    };
    assert_eq!(error_code(req(&mut a, long).await), ErrorCode::BadRequest);
    let ok = ClientMsg::FriendRequest {
        to: bob.peer_id().to_string(),
        proof: Some(hop_proto::msg::B64(vec![7; 32])),
    };
    assert!(matches!(
        req(&mut a, ok).await,
        Some(ServerMsg::RequestSent { .. })
    ));
    match recv(&mut b).await {
        Some(ServerMsg::FriendRequestIn { from, proof }) => {
            assert_eq!(from.peer_id, alice.peer_id().to_string());
            assert_eq!(proof.map(|p| p.0), Some(vec![7; 32]));
        }
        other => panic!("{other:?}"),
    }
}

// ---- Hesap silme ----

#[tokio::test]
async fn delete_account_notifies_friends_and_holds_nickname() {
    let ts = start(open()).await;
    let (alice, bob, mut a, mut b) = friends_pair(&ts).await;
    let aid = alice.peer_id().to_string();
    assert!(matches!(
        req(
            &mut a,
            ClientMsg::SetNickname {
                nickname: "alice".into()
            }
        )
        .await,
        Some(ServerMsg::NicknameSet { .. })
    ));
    // Carol'dan Alice'e bekleyen istek.
    let carol = Identity::generate(1);
    let mut c = registered(&ts, &carol, Some("carol")).await;
    assert!(matches!(
        req(&mut c, friend_request(&alice)).await,
        Some(ServerMsg::RequestSent { .. })
    ));
    assert!(matches!(
        recv(&mut a).await,
        Some(ServerMsg::FriendRequestIn { .. })
    ));

    // Sil: cevap, ardından bağlantı kapanır.
    assert_eq!(
        req(&mut a, ClientMsg::DeleteAccount).await,
        Some(ServerMsg::AccountDeleted)
    );
    assert!(recv(&mut a).await.is_none(), "bağlantı kapanmalı");

    // Bob tek bir "çevrimdışı" bildirimi alır; arkadaş listesinde artık yok.
    assert!(matches!(
        recv(&mut b).await,
        Some(ServerMsg::Presence { peer_id, online: false }) if peer_id == aid
    ));
    assert!(friends(&mut b).await.is_empty());
    let sig = ClientMsg::Signal {
        to: aid.clone(),
        blob: B64(vec![1]),
    };
    assert_eq!(error_code(req(&mut b, sig).await), ErrorCode::NotFriends);
    let lookup = ClientMsg::Lookup {
        nickname: "alice".into(),
    };
    assert_eq!(error_code(req(&mut b, lookup).await), ErrorCode::NotFound);
    // Carol'un giden isteği de silindi.
    match req(&mut c, ClientMsg::Requests).await {
        Some(ServerMsg::RequestsList { incoming, outgoing }) => {
            assert!(incoming.is_empty() && outgoing.is_empty())
        }
        other => panic!("{other:?}"),
    }

    // Nickname bekletmede: başkası ne kayıtta ne sonradan alabilir.
    let (mut m, _) = login(&ts, &Identity::generate(1)).await;
    let reg = ClientMsg::Register {
        invite: None,
        nickname: Some("alice".into()),
    };
    assert_eq!(error_code(req(&mut m, reg).await), ErrorCode::NicknameTaken);
    let set = ClientMsg::SetNickname {
        nickname: "alice".into(),
    };
    assert_eq!(error_code(req(&mut b, set).await), ErrorCode::NicknameTaken);

    // Aynı kimlik: hesap yok; yeniden silmek de başarılı (cevap kaybolduysa tekrar güvenli).
    let (mut a2, welcome) = login(&ts, &alice).await;
    assert!(matches!(
        welcome,
        ServerMsg::Welcome {
            registered: false,
            nickname: None,
            ..
        }
    ));
    assert_eq!(
        req(&mut a2, ClientMsg::DeleteAccount).await,
        Some(ServerMsg::AccountDeleted)
    );
    assert!(recv(&mut a2).await.is_none());

    // Aynı kimlik yeniden kayıt olursa adını geri alır; arkadaşlık geri gelmez.
    let (mut a3, _) = login(&ts, &alice).await;
    let reg = ClientMsg::Register {
        invite: None,
        nickname: Some("alice".into()),
    };
    assert!(matches!(
        req(&mut a3, reg).await,
        Some(ServerMsg::Registered { nickname: Some(n), .. }) if n == "alice"
    ));
    assert!(friends(&mut a3).await.is_empty());
    let _ = bob;
}

#[tokio::test]
async fn delete_account_needs_authentication() {
    let ts = start(open()).await;
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(&mut ws, 1, ClientMsg::DeleteAccount).await;
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::Unauthorized);
    assert!(recv(&mut ws).await.is_none());
}

// ---- Kötüye kullanım sınırları (#55) ----

/// Arama sınırı hesaba bağlı: yeniden bağlanmak sıfırlamaz.
#[tokio::test]
async fn lookup_limit_survives_reconnect() {
    let ts = start(Options {
        lookups_per_min: 2.0,
        ..open()
    })
    .await;
    let id = Identity::generate(1);
    let mut ws = registered(&ts, &id, None).await;
    for i in 0..2 {
        let m = req(
            &mut ws,
            ClientMsg::Lookup {
                nickname: format!("yok{i}"),
            },
        )
        .await;
        assert_eq!(error_code(m), ErrorCode::NotFound);
    }
    drop(ws);
    let (mut ws, _) = login(&ts, &id).await;
    let m = req(
        &mut ws,
        ClientMsg::Lookup {
            nickname: "yok9".into(),
        },
    )
    .await;
    assert_eq!(error_code(m), ErrorCode::RateLimited);
}

/// IP başına eşzamanlı bağlantı tavanı: el sıkışmayı hiç bitirmeyen bağlantılar (slowloris)
/// tavanı doldurunca yenisi reddedilir; biri kapanınca yer açılır.
#[tokio::test]
async fn per_ip_connection_cap() {
    let ts = start(Options {
        max_conns_per_ip: 3,
        handshake_timeout: Duration::from_secs(30),
        ..open()
    })
    .await;
    let mut idle = Vec::new();
    for _ in 0..3 {
        idle.push(tokio::net::TcpStream::connect(&ts.addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        connect(&ts.addr, ts.pin).await.is_err(),
        "tavan doluyken kabul edilmemeli"
    );
    idle.pop();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        connect(&ts.addr, ts.pin).await.is_ok(),
        "yer açılınca kabul"
    );
}

async fn bad_login(ts: &TestServer) -> ErrorCode {
    let id = Identity::generate(1);
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(
        &mut ws,
        1,
        ClientMsg::Hello {
            identity: B64(id.public().encode()),
        },
    )
    .await;
    match recv(&mut ws).await {
        Some(ServerMsg::Challenge { nonce }) => {
            let nonce: [u8; 32] = nonce.0.try_into().unwrap();
            let sig = id.sign(&auth::auth_message(&[0u8; 32], &nonce));
            send(
                &mut ws,
                2,
                ClientMsg::Auth {
                    sig: B64(sig.to_vec()),
                },
            )
            .await;
            error_code(recv(&mut ws).await)
        }
        other => error_code(other),
    }
}

/// IP başına başarısız giriş sınırı: aşılınca o IP bir süre giriş deneyemez.
#[tokio::test]
async fn auth_failures_limited_per_ip() {
    let ts = start(Options {
        auth_failures_per_hour: 2.0,
        ..open()
    })
    .await;
    assert_eq!(bad_login(&ts).await, ErrorCode::Unauthorized);
    assert_eq!(bad_login(&ts).await, ErrorCode::Unauthorized);
    assert_eq!(bad_login(&ts).await, ErrorCode::RateLimited);
    // Doğru kimlikle de bir süre giriş yok.
    let (_ws, m) = login_any(&ts).await;
    assert_eq!(error_code(Some(m)), ErrorCode::RateLimited);
}

async fn login_any(ts: &TestServer) -> (ClientStream, ServerMsg) {
    let id = Identity::generate(1);
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    send(
        &mut ws,
        1,
        ClientMsg::Hello {
            identity: B64(id.public().encode()),
        },
    )
    .await;
    let m = recv(&mut ws).await.unwrap();
    (ws, m)
}

/// İkili çerçeve: cevap üretmeden bağlantı kapanır.
#[tokio::test]
async fn binary_frame_closes_connection() {
    let ts = start(Options::default()).await;
    let mut ws = connect(&ts.addr, ts.pin).await.unwrap();
    ws.send(Message::Binary(vec![1, 2, 3])).await.unwrap();
    assert_eq!(error_code(recv(&mut ws).await), ErrorCode::BadRequest);
    assert!(recv(&mut ws).await.is_none(), "bağlantı kapanmalı");
}

// ---- FCM ile uyandırma (Faz 6.6) ----

/// Sahte Google: `/token` (JWT'nin RS256 imzası doğrulanır) ve FCM `messages:send`.
/// Gönderilen bildirimlerin gövdeleri `sent`e yazılır; jeton "olu" ise 404 UNREGISTERED.
struct FakeGoogle {
    base: String,
    sent: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    tokens: Arc<std::sync::atomic::AtomicUsize>,
}

async fn fake_google(public_key: Vec<u8>) -> FakeGoogle {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let tokens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (s2, t2) = (sent.clone(), tokens.clone());
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (sent, tokens, pk) = (s2.clone(), t2.clone(), public_key.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                // Başlıklar + Content-Length kadar gövde.
                let (head, body) = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..i]).to_string();
                        let len: usize = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        while buf.len() < i + 4 + len {
                            let n = sock.read(&mut tmp).await.unwrap();
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        break (head, buf[i + 4..i + 4 + len].to_vec());
                    }
                };
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let (status, resp) = if path == "/token" {
                    let form = String::from_utf8(body).unwrap();
                    let jwt = form
                        .split('&')
                        .find_map(|kv| kv.strip_prefix("assertion="))
                        .unwrap();
                    let parts: Vec<&str> = jwt.split('.').collect();
                    let sig = data_encoding::BASE64URL_NOPAD
                        .decode(parts[2].as_bytes())
                        .unwrap();
                    let ok = ring::signature::UnparsedPublicKey::new(
                        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
                        &pk,
                    )
                    .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
                    .is_ok();
                    let claims: serde_json::Value = serde_json::from_slice(
                        &data_encoding::BASE64URL_NOPAD
                            .decode(parts[1].as_bytes())
                            .unwrap(),
                    )
                    .unwrap();
                    if ok && claims["scope"] == "https://www.googleapis.com/auth/firebase.messaging"
                    {
                        tokens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (
                            "200 OK",
                            r#"{"access_token":"erisim","expires_in":3600}"#.to_string(),
                        )
                    } else {
                        ("401 Unauthorized", "{}".to_string())
                    }
                } else if path == "/v1/projects/hop-test/messages:send"
                    && head.contains("Bearer erisim")
                {
                    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    let dead = v["message"]["token"] == "olu";
                    sent.lock().unwrap().push(v);
                    if dead {
                        ("404 Not Found", r#"{"error":{"status":"NOT_FOUND","details":[{"errorCode":"UNREGISTERED"}]}}"#.to_string())
                    } else {
                        (
                            "200 OK",
                            r#"{"name":"projects/hop-test/messages/1"}"#.to_string(),
                        )
                    }
                } else {
                    ("400 Bad Request", "{}".to_string())
                };
                let out = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = sock.write_all(out.as_bytes()).await;
            });
        }
    });
    FakeGoogle { base, sent, tokens }
}

/// Teste özel RSA anahtarı (PKCS#8 PEM), çalışma başına bir kez üretilir.
fn test_key() -> String {
    use rsa::pkcs8::EncodePrivateKey;
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let k = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        k.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
            .unwrap()
            .to_string()
    })
    .clone()
}

async fn push_server() -> (TestServer, FakeGoogle) {
    let pem = test_key();
    let pem = pem.as_str();
    let der = data_encoding::BASE64
        .decode(
            pem.lines()
                .filter(|l| !l.starts_with("-----"))
                .collect::<String>()
                .as_bytes(),
        )
        .unwrap();
    let pk = ring::signature::RsaKeyPair::from_pkcs8(&der).unwrap();
    let google = fake_google(ring::signature::KeyPair::public_key(&pk).as_ref().to_vec()).await;
    let sa = serde_json::json!({
        "project_id": "hop-test",
        "client_email": "hop@hop-test.iam.gserviceaccount.com",
        "private_key": pem,
        "token_uri": format!("{}/token", google.base),
    });
    let fcm = hop_server::push::Fcm::from_service_account(sa.to_string().as_bytes())
        .unwrap()
        .with_base(&google.base);
    let ts = start(Options {
        push: Some(Arc::new(fcm)),
        ..open()
    })
    .await;
    (ts, google)
}

/// İstek gönderir; araya giren bildirimleri (varlık, arkadaşlık) atlayıp cevabı döner.
async fn call(ws: &mut ClientStream, msg: ClientMsg) -> Option<ServerMsg> {
    send(ws, 98, msg).await;
    loop {
        match recv(ws).await {
            Some(
                ServerMsg::Presence { .. }
                | ServerMsg::FriendAdded { .. }
                | ServerMsg::FriendRequestIn { .. },
            ) => {}
            other => return other,
        }
    }
}

fn woken(m: Option<ServerMsg>) -> String {
    match m {
        Some(ServerMsg::Woken { status }) => status,
        other => panic!("woken bekleniyordu: {other:?}"),
    }
}

async fn wait_sent(g: &FakeGoogle, n: usize) {
    for _ in 0..100 {
        if g.sent.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("FCM'e {n} bildirim gitmedi");
}

#[tokio::test]
async fn wake_offline_friend_via_fcm() {
    let (ts, google) = push_server().await;
    let (alice, bob, eve) = (
        Identity::generate(1),
        Identity::generate(1),
        Identity::generate(1),
    );
    let mut a = registered(&ts, &alice, None).await;
    let mut b = registered(&ts, &bob, None).await;
    let mut e = registered(&ts, &eve, None).await;
    req(&mut a, friend_request(&bob)).await.unwrap();
    recv(&mut b).await.unwrap();
    req(&mut b, friend_request(&alice)).await.unwrap();
    recv(&mut a).await.unwrap();
    let bob_id = bob.peer_id().to_string();

    // Bob jetonunu kaydeder; çevrimiçiyken uyandırma gereksiz.
    let set = |t: Option<&str>| ClientMsg::SetPushToken {
        platform: "android".into(),
        token: t.map(Into::into),
    };
    assert_eq!(
        call(&mut b, set(Some("bob-jeton"))).await,
        Some(ServerMsg::Ok)
    );
    assert_eq!(
        woken(call(&mut a, ClientMsg::Wake { to: bob_id.clone() }).await),
        "online"
    );
    // Bob kapanır (çevrimdışı olduğunu sunucu görsün).
    drop(b);
    for _ in 0..50 {
        if !ts.server.online.is_online(&bob_id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        woken(call(&mut a, ClientMsg::Wake { to: bob_id.clone() }).await),
        "sent"
    );
    wait_sent(&google, 1).await;
    {
        // İçeriksiz: yalnızca "uyan"; gönderen yazılmaz; yüksek öncelik.
        let m = &google.sent.lock().unwrap()[0]["message"];
        assert_eq!(m["token"], "bob-jeton");
        assert_eq!(m["data"], serde_json::json!({"t": "wake"}));
        assert_eq!(m["android"]["priority"], "HIGH");
        assert!(!m.to_string().contains(&alice.peer_id().to_string()));
    }
    // Aynı kişiyi hemen tekrar uyandırmak: hız sınırı.
    assert_eq!(
        woken(call(&mut a, ClientMsg::Wake { to: bob_id.clone() }).await),
        "rate_limited"
    );
    // Arkadaş olmayan uyandıramaz.
    assert_eq!(
        error_code(call(&mut e, ClientMsg::Wake { to: bob_id.clone() }).await),
        ErrorCode::NotFriends
    );
    // Erişim belirteci önbellekte: tek OAuth2 isteği.
    assert_eq!(google.tokens.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Geçersiz jeton (uygulama kaldırılmış): FCM 404 → UNREGISTERED (sunucu jetonu siler).
    ts.server
        .db
        .set_push_token(&bob_id, "android", Some("olu"), now())
        .unwrap();
    let fcm = ts.server.opts.push.clone().unwrap();
    assert_eq!(
        fcm.wake("olu").await,
        Err(hop_server::push::PushError::Unregistered)
    );
    ts.server.db.drop_push_token(&bob_id, "olu").unwrap();
    assert_eq!(ts.server.db.push_token(&bob_id).unwrap(), None);
}

#[tokio::test]
async fn push_token_rules() {
    let ts = start(open()).await;
    let (alice, bob) = (Identity::generate(1), Identity::generate(1));
    let mut a = registered(&ts, &alice, None).await;
    let mut b = registered(&ts, &bob, None).await;
    req(&mut a, friend_request(&bob)).await.unwrap();
    recv(&mut b).await.unwrap();
    req(&mut b, friend_request(&alice)).await.unwrap();
    // Push kapalı sunucu: "unavailable"; jeton yoksa önce "no_token" değil (sunucu kapalı).
    drop(b);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        woken(
            call(
                &mut a,
                ClientMsg::Wake {
                    to: bob.peer_id().to_string()
                }
            )
            .await
        ),
        "unavailable"
    );
    // Hatalı jetonlar reddedilir.
    let big = "x".repeat(hop_proto::msg::MAX_PUSH_TOKEN + 1);
    for t in [Some(""), Some(big.as_str())] {
        assert_eq!(
            error_code(
                call(
                    &mut a,
                    ClientMsg::SetPushToken {
                        platform: "android".into(),
                        token: t.map(Into::into)
                    }
                )
                .await
            ),
            ErrorCode::BadRequest
        );
    }
    // Kaydet / sil; hesap silinince jeton da silinir.
    let me = alice.peer_id().to_string();
    assert_eq!(
        call(
            &mut a,
            ClientMsg::SetPushToken {
                platform: "android".into(),
                token: Some("t1".into())
            }
        )
        .await,
        Some(ServerMsg::Ok)
    );
    assert_eq!(
        ts.server.db.push_token(&me).unwrap(),
        Some(("android".into(), "t1".into()))
    );
    assert_eq!(
        call(
            &mut a,
            ClientMsg::SetPushToken {
                platform: "android".into(),
                token: None
            }
        )
        .await,
        Some(ServerMsg::Ok)
    );
    assert_eq!(ts.server.db.push_token(&me).unwrap(), None);
    call(
        &mut a,
        ClientMsg::SetPushToken {
            platform: "android".into(),
            token: Some("t2".into()),
        },
    )
    .await;
    assert!(matches!(
        call(&mut a, ClientMsg::DeleteAccount).await,
        Some(ServerMsg::AccountDeleted)
    ));
    assert_eq!(ts.server.db.push_token(&me).unwrap(), None);
}
