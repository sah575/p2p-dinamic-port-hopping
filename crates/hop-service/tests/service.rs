//! Hizmet katmanı uçtan uca (Faz 6.1): masaüstü ve Android'in kullandığı akış — sunucu
//! ayarı, hesap açma, düğümü başlatma, arkadaşlık, mesaj ve olaylar.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hop_app::store::{KeyStore, Store};
use hop_core::config::SessionParams;
use hop_core::identity::Identity;
use hop_proto::tls;
use hop_server::db::Db;
use hop_server::server::{serve, Options, Server};
use hop_service::ipc::UiEvent;
use hop_service::{BuildInfo, Service, Settings, Sink};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;

const T: Duration = Duration::from_secs(20);

async fn start_server() -> (String, String) {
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
    let pin = format!("sha256:{}", data_encoding::HEXLOWER.encode(&pin));
    (addr, pin)
}

/// Olayları kanala, bildirimleri listeye yazar.
struct Rec {
    tx: mpsc::UnboundedSender<UiEvent>,
    notes: Mutex<Vec<(String, String)>>,
}

impl Sink for Rec {
    fn emit(&self, ev: &UiEvent) {
        let _ = self.tx.send(ev.clone());
    }
    fn notify(&self, title: &str, body: &str, _peer: &str) {
        self.notes.lock().unwrap().push((title.into(), body.into()));
    }
}

struct User {
    svc: Arc<Service>,
    rec: Arc<Rec>,
    ev: mpsc::UnboundedReceiver<UiEvent>,
    dir: PathBuf,
}

async fn user(nick: &str, addr: &str, pin: &str) -> User {
    let dir = std::env::temp_dir().join(format!("hop-svc-{nick}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Testte gerçek anahtar zincirine yazılmasın: kimlik dosyada.
    Store::new(dir.clone())
        .save_identity(&Identity::generate(1), KeyStore::File)
        .unwrap();
    Settings {
        mode: "udp".into(),
        interval_s: 5,
        ..Settings::default()
    }
    .save(&dir)
    .unwrap();
    let (tx, ev) = mpsc::unbounded_channel();
    let rec = Arc::new(Rec {
        tx,
        notes: Mutex::new(Vec::new()),
    });
    let svc = Service::new(
        dir.clone(),
        dir.join("in"),
        BuildInfo {
            version: "0.0.0".into(),
            build: "test".into(),
            commit: "x".into(),
        },
        SessionParams::desktop(),
        rec.clone(),
    );
    let setup = svc.setup_status().await.unwrap();
    assert!(setup.has_identity && !setup.has_server && !setup.running);
    svc.set_server(addr, pin).await.unwrap();
    assert_eq!(
        svc.register_account(nick, None).await.unwrap().as_deref(),
        Some(nick)
    );
    tokio::spawn(svc.start().expect("ilk başlatma"));
    assert!(svc.start().is_none(), "ikinci başlatma yok sayılır");
    let mut u = User { svc, rec, ev, dir };
    u.wait(|e| matches!(e, UiEvent::Online { .. }).then_some(()))
        .await;
    u
}

impl User {
    async fn wait<R>(&mut self, mut f: impl FnMut(&UiEvent) -> Option<R>) -> R {
        tokio::time::timeout(T, async {
            loop {
                let e = self.ev.recv().await.expect("olay akışı bitti");
                if let Some(r) = f(&e) {
                    return r;
                }
            }
        })
        .await
        .expect("olay gelmedi")
    }

    async fn peer_id(&self) -> String {
        self.svc.status().await.unwrap().peer_id.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setup_friend_and_message() {
    let (addr, pin) = start_server().await;
    let mut a = user("svcasli", &addr, &pin).await;
    let mut b = user("svcbaris", &addr, &pin).await;
    let st = a.svc.status().await.unwrap();
    assert!(st.online && st.nickname.as_deref() == Some("svcasli"));
    assert!(a.svc.setup_status().await.unwrap().running);

    // Arkadaşlık: istek → karşıda görünür → kabul.
    let r = a.svc.send_request("@svcbaris").await.unwrap();
    assert!(!r.added);
    b.wait(|e| matches!(e, UiEvent::FriendRequest { .. }).then_some(()))
        .await;
    let pending = b.svc.requests().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].incoming);
    let pa = a.peer_id().await;
    let pb = b.peer_id().await;
    assert_eq!(pending[0].peer_id, pa);
    b.svc.respond(&pa, true).await.unwrap().unwrap();
    a.wait(|e| matches!(e, UiEvent::FriendAdded { .. }).then_some(()))
        .await;
    assert_eq!(a.svc.contacts().await.unwrap().len(), 1);

    // Mesaj: gönderilir, karşıda olay + bildirim, gönderende teslim.
    let out = a.svc.send(&pb, "merhaba android", None).await.unwrap();
    assert!(matches!(out, "sent" | "delivering"), "{out}");
    let text = b
        .wait(|e| match e {
            UiEvent::Message { text, .. } => Some(text.clone()),
            _ => None,
        })
        .await;
    assert_eq!(text, "merhaba android");
    a.wait(|e| matches!(e, UiEvent::Delivered { .. }).then_some(()))
        .await;
    let notes = b.rec.notes.lock().unwrap().clone();
    assert!(
        notes.iter().any(|(_, body)| body == "merhaba android"),
        "{notes:?}"
    );
    let h = b.svc.history(&pa).await.unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].dir, "in");

    // Ayar: önizleme kapalıyken bildirim içerik göstermez.
    let mut s = b.svc.get_settings().await.unwrap();
    s.preview = false;
    b.svc.set_settings(s).await.unwrap();
    a.svc.send(&pb, "gizli", None).await.unwrap();
    b.wait(|e| matches!(e, UiEvent::Message { .. }).then_some(()))
        .await;
    let last = b.rec.notes.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.1, "yeni mesaj");

    let info = a.svc.app_info().await.unwrap();
    assert_eq!(info.key_store, Some(KeyStore::File.describe()));

    a.svc.shutdown().await;
    b.svc.shutdown().await;
    for d in [&a.dir, &b.dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}
