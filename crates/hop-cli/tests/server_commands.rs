//! `hop` ikilisinin sunucu komutları, gerçek bir hop-server'a karşı (süreç olarak çalıştırılır).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use hop_proto::tls;
use hop_server::db::Db;
use hop_server::server::{serve, Options, Server};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const HOP: &str = env!("CARGO_BIN_EXE_hop");

async fn start_server() -> (String, String, Arc<Server>) {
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
        Options::default(), // kapalı sunucu: davet kodu gerekir
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(serve(listener, server.clone()));
    (addr, tls::format_pin(&pin), server)
}

fn home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("hop-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn hop(home: &Path) -> Command {
    let mut c = Command::new(HOP);
    c.arg("--home")
        .arg(home)
        .env("HOP_CANDIDATES", "127.0.0.1")
        .env("RUST_LOG", "warn")
        .env_remove("HOP_HOME");
    c
}

/// Komutu çalıştırır (ayrı thread'de; sunucu aynı süreçte çalışıyor). (başarılı mı, çıktı)
async fn run(home: &Path, args: &[&str]) -> (bool, String) {
    let mut c = hop(home);
    c.args(args);
    let out = tokio::task::spawn_blocking(move || c.output().unwrap())
        .await
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

async fn ok(home: &Path, args: &[&str]) -> String {
    let (success, text) = run(home, args).await;
    assert!(success, "hop {args:?} başarısız:\n{text}");
    text
}

/// Arka planda çalışan `hop` ve satır satır çıktısı.
struct Proc {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Proc {
    fn spawn(home: &Path, args: &[&str]) -> Self {
        let mut child = hop(home)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        for stream in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let _ = tx.send(line);
                }
            });
        }
        Self { child, lines: rx }
    }

    fn send(&mut self, line: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// `needle` içeren satır gelene kadar bekler; görülen satırları döner.
    async fn wait_for(&mut self, needle: &str) -> Vec<String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        loop {
            match self.lines.try_recv() {
                Ok(l) => {
                    let hit = l.contains(needle);
                    seen.push(l);
                    if hit {
                        return seen;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "'{needle}' gelmedi; görülen:\n{}",
                        seen.join("\n")
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("süreç bitti, '{needle}' gelmedi:\n{}", seen.join("\n"))
                }
            }
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn safety_line(text: &str) -> String {
    text.lines()
        .find(|l| l.contains("Güvenlik numarası"))
        .unwrap_or_else(|| panic!("güvenlik numarası yok:\n{text}"))
        .split(':')
        .nth(1)
        .unwrap()
        .split_whitespace()
        .take(5)
        .collect::<Vec<_>>()
        .join(" ")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn register_find_befriend_verify_and_chat_through_server() {
    let (addr, pin, server) = start_server().await;
    let (a, b) = (home("a"), home("b"));
    for h in [&a, &b] {
        ok(h, &["init", "--key-store", "file"]).await;
        ok(h, &["server", "set", &addr, "--pin", &pin]).await;
    }
    assert!(ok(&a, &["server", "show"]).await.contains(&pin));

    // Kapalı sunucu: davetsiz kayıt yok.
    let (success, text) = run(&a, &["register", "alice"]).await;
    assert!(!success && text.contains("davet"), "{text}");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let inv_a = server.db.create_invite(now, 3600).unwrap();
    let inv_b = server.db.create_invite(now, 3600).unwrap();
    assert!(ok(&a, &["register", "Alice", "--invite", &inv_a])
        .await
        .contains("@alice"));
    ok(&b, &["register", "bob", "--invite", &inv_b]).await;

    // Kayıtlı hesap davetsiz `register` ile nickname değiştirir (kapalı sunucuda da).
    let rn = ok(&b, &["register", "robert"]).await;
    assert!(rn.contains("@robert"), "{rn}");
    // Eski ad 30 gün başkasına verilmez ama sahibi geri alabilir.
    let (success, text) = run(&a, &["register", "bob"]).await;
    assert!(!success && text.contains("alınmış"), "{text}");
    ok(&b, &["register", "bob"]).await;

    // Arama ve istek.
    let found = ok(&a, &["find", "bob"]).await;
    assert!(
        found.contains("@bob") && found.contains("Kişi listende yok"),
        "{found}"
    );
    let (success, text) = run(&a, &["find", "kimse_yok"]).await;
    assert!(!success && text.contains("bulunamadı"), "{text}");
    let req = ok(&a, &["request", "bob"]).await;
    assert!(req.contains("isteği gönderildi"), "{req}");
    let reqs = ok(&b, &["requests"]).await;
    assert!(reqs.contains("← @alice"), "{reqs}");
    assert!(ok(&a, &["requests"]).await.contains("→ @bob"));

    let acc = ok(&b, &["accept", "alice"]).await;
    assert!(acc.contains("arkadaş oldunuz"), "{acc}");
    assert!(ok(&b, &["requests"]).await.contains("Bekleyen istek yok"));

    // Kişi listeleri sunucu kaynağıyla, doğrulanmamış olarak sabitlendi.
    let fa = ok(&a, &["friends"]).await;
    assert!(fa.contains("bob") && fa.contains("doğrulanmamış"), "{fa}");
    let ca = std::fs::read_to_string(a.join("contacts")).unwrap();
    assert!(
        ca.contains("bob hop2:") && ca.contains("source=server") && ca.contains("nickname=bob"),
        "{ca}"
    );
    let cb = std::fs::read_to_string(b.join("contacts")).unwrap();
    assert!(
        cb.contains("alice hop2:") && cb.contains("verified=0"),
        "{cb}"
    );

    // İki tarafta aynı güvenlik numarası; doğrulandı işareti.
    let va = ok(&a, &["verify", "bob", "--yes"]).await;
    let vb = ok(&b, &["verify", "alice", "--yes"]).await;
    assert_eq!(safety_line(&va), safety_line(&vb));
    assert!(ok(&a, &["contacts"]).await.contains("✓ bob"));
    assert!(ok(&a, &["find", "bob"]).await.contains("'bob' ✓"));

    // Sunucu üzerinden oturum ve mesajlaşma.
    let mut online = Proc::spawn(&b, &["online", "--interval", "2"]);
    online.wait_for("Çevrimiçi @bob").await;
    let mut dial = Proc::spawn(&a, &["connect", "bob", "--interval", "2"]);
    dial.wait_for("Bağlandı: bob").await;
    online.wait_for("Bağlandı: alice").await;
    dial.send("merhaba sunucu ustunden");
    online.wait_for("[alice] merhaba sunucu ustunden").await;
    online.send("selam");
    dial.wait_for("[bob] selam").await;
    // Port değişiminden sonra da.
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    dial.send("hoplardan sonra");
    online.wait_for("[alice] hoplardan sonra").await;
    dial.send("/quit");
    online.wait_for("karşı taraf oturumu kapattı").await;

    for h in [a, b] {
        std::fs::remove_dir_all(h).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connect_requires_friend_online_and_server_config() {
    let (addr, pin, server) = start_server().await;
    let (a, b) = (home("c"), home("d"));
    for h in [&a, &b] {
        ok(h, &["init", "--key-store", "file"]).await;
    }
    // Sunucu ayarı yok.
    let (success, text) = run(&a, &["friends"]).await;
    assert!(!success && text.contains("hop server set"), "{text}");
    // Yanlış parmak izi: bağlanamaz.
    let mut bad = pin.clone();
    bad.replace_range(bad.len() - 1.., if bad.ends_with('0') { "1" } else { "0" });
    ok(&a, &["server", "set", &addr, "--pin", &bad]).await;
    let (success, text) = run(&a, &["friends"]).await;
    assert!(!success && text.contains("bağlanılamadı"), "{text}");

    for h in [&a, &b] {
        ok(h, &["server", "set", &addr, "--pin", &pin]).await;
    }
    let now = 4_000_000_000;
    for (h, n) in [(&a, "carol"), (&b, "dave")] {
        let inv = server.db.create_invite(0, now).unwrap();
        ok(h, &["register", n, "--invite", &inv]).await;
    }
    ok(&a, &["request", "dave"]).await;
    // Arkadaşlık kabul edilmeden bağlantı yok.
    let (success, text) = run(&a, &["connect", "dave"]).await;
    assert!(!success && text.contains("arkadaşın değil"), "{text}");
    ok(&b, &["accept", "carol"]).await;
    ok(&a, &["friends"]).await;
    // Dave çevrimdışı.
    let (success, text) = run(&a, &["connect", "dave"]).await;
    assert!(!success && text.contains("çevrimiçi değil"), "{text}");
    // Var olmayan kişi.
    let (success, text) = run(&a, &["connect", "yok"]).await;
    assert!(!success && text.contains("kişi yok"), "{text}");

    for h in [a, b] {
        std::fs::remove_dir_all(h).unwrap();
    }
}

/// İki profil: kayıtlı, arkadaş, sunucuya ayarlı.
async fn friends_pair(tag: &str, server: &Server, addr: &str, pin: &str) -> (PathBuf, PathBuf) {
    let (a, b) = (home(&format!("{tag}-a")), home(&format!("{tag}-b")));
    for (h, n) in [(&a, "alice"), (&b, "bob")] {
        ok(h, &["init", "--key-store", "file"]).await;
        ok(h, &["server", "set", addr, "--pin", pin]).await;
        let inv = server.db.create_invite(0, 4_000_000_000).unwrap();
        ok(h, &["register", n, "--invite", &inv]).await;
    }
    ok(&a, &["request", "bob"]).await;
    ok(&b, &["accept", "alice"]).await;
    ok(&a, &["friends"]).await;
    (a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_queue_and_delivery_receipts() {
    let (addr, pin, server) = start_server().await;
    let (a, b) = friends_pair("q", &server, &addr, &pin).await;

    // Bob çevrimdışı: mesajlar Alice'te kuyruğa girer, içerik hiçbir yere gitmez.
    for text in ["kuyruk bir", "kuyruk iki 👋"] {
        let out = ok(&a, &["send", "bob", text]).await;
        assert!(out.contains("⏳ kuyrukta"), "{out}");
    }
    let outbox = ok(&a, &["outbox"]).await;
    let queued = outbox.lines().filter(|l| l.starts_with("  ⏳")).count();
    assert_eq!(queued, 2, "{outbox}");
    // Faz 5.2: gelen mesajlar saklanmaz; `hop inbox` bunu söyler.
    assert!(ok(&b, &["inbox"]).await.contains("artık saklanmıyor"));

    // Alice çevrimiçi bekler; Bob (çevrimdışı) ona mesaj gönderir: hemen teslim.
    let mut alice = Proc::spawn(&a, &["online", "--interval", "2"]);
    alice.wait_for("Çevrimiçi @alice").await;
    let sent = ok(&b, &["send", "alice", "bob'dan hemen"]).await;
    assert!(sent.contains("✓✓ teslim edildi"), "{sent}");
    alice.wait_for("[bob] bob'dan hemen").await;
    // Bu kısa oturumda Bob da çevrimiçi göründüğü için Alice kuyruğunu teslim edebilir;
    // bekleyen mesajlar en geç Bob `hop online` olunca gider.
    let mut bob = Proc::spawn(&b, &["online", "--interval", "2"]);
    bob.wait_for("Çevrimiçi @bob").await;

    // Bob'un tarafında iki kuyruk mesajı görünür (gelenler diske yazılmaz, `hop online`
    // ekrana basar; çift gösterilmemesi birim testlerinde).
    // Kuyruk, Bob'un kısa `hop send` oturumunda da gelmiş olabilir (orada da basılır).
    for text in ["kuyruk bir", "kuyruk iki 👋"] {
        if !sent.contains(text) {
            bob.wait_for(&format!("[alice] {text}")).await;
        }
    }
    // Alice'in giden kutusunda hepsi ✓✓ olur.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let out = ok(&a, &["outbox"]).await;
        // Yalnızca mesaj satırları (iki boşlukla başlar); açıklama satırı sayılmaz.
        let marks: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("  "))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        if marks.len() == 2 && marks.iter().all(|m| *m == "✓✓") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "makbuzlar gelmedi:\n{out}"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    // Bob'un `hop send`'i bitti: teslim edilmiş mesajı çıkışta silindi (K12).
    assert!(ok(&b, &["outbox"]).await.contains("Giden kutusu boş"));
    drop(alice);
    drop(bob);

    // Mesaj dosyaları yalnızca sahibine açık.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(!b.join("inbox").exists());
        for d in [a.join("outbox"), b.join("seen")] {
            assert_eq!(
                std::fs::metadata(&d).unwrap().permissions().mode() & 0o777,
                0o700
            );
            for f in std::fs::read_dir(&d).unwrap() {
                let mode = f.unwrap().metadata().unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
    }
    for h in [a, b] {
        std::fs::remove_dir_all(h).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_delete_needs_yes_then_wipes_server_and_profile() {
    let (addr, pin, server) = start_server().await;
    let (a, b) = friends_pair("del", &server, &addr, &pin).await;
    ok(&a, &["send", "bob", "kuyrukta kalsin"]).await;
    assert!(a.join("outbox").exists());
    std::fs::write(a.join("notlarim.txt"), b"benim").unwrap();

    // --yes olmadan yalnızca anlatır, hiçbir şey silinmez.
    let plan = ok(&a, &["account", "delete"]).await;
    assert!(
        plan.contains("GERİ ALINAMAZ") && plan.contains("@alice") && plan.contains("--yes"),
        "{plan}"
    );
    assert!(
        plan.contains("identity") && plan.contains("outbox"),
        "{plan}"
    );
    assert!(a.join("identity").exists());
    assert!(ok(&b, &["friends"]).await.contains("alice"));

    let done = ok(&a, &["account", "delete", "--yes"]).await;
    assert!(done.contains("Sunucudaki hesap silindi: @alice"), "{done}");
    for gone in ["identity", "contacts", "outbox"] {
        assert!(!a.join(gone).exists(), "{gone} silinmeli");
    }
    // Sunucu ayarı ve kullanıcının dosyası kalır.
    assert!(a.join("server").exists() && a.join("notlarim.txt").exists());

    // Bob artık Alice'i ne arkadaş listesinde ne aramada görür.
    assert!(ok(&b, &["friends"]).await.contains("Arkadaş yok"));
    let (success, text) = run(&b, &["find", "alice"]).await;
    assert!(!success && text.contains("bulunamadı"), "{text}");

    // Yeni kimlikle aynı ad 30 gün alınamaz (taklit edilemez).
    ok(&a, &["init", "--key-store", "file"]).await;
    let inv = server.db.create_invite(0, 4_000_000_000).unwrap();
    let (success, text) = run(&a, &["register", "alice", "--invite", &inv]).await;
    assert!(!success && text.contains("alınmış"), "{text}");
    // Hesabı olmayan kimlik için silme: yalnızca yerel veriler.
    let plan = ok(&a, &["account", "delete"]).await;
    assert!(plan.contains("hesabı yok"), "{plan}");

    for h in [a, b] {
        std::fs::remove_dir_all(h).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_chat_messages_get_receipts_and_history() {
    let (addr, pin, server) = start_server().await;
    let (a, b) = friends_pair("live", &server, &addr, &pin).await;
    let mut bob = Proc::spawn(&b, &["online", "--interval", "2"]);
    bob.wait_for("Çevrimiçi @bob").await;
    let mut alice = Proc::spawn(&a, &["connect", "bob", "--interval", "2"]);
    alice.wait_for("Bağlandı: bob").await;
    alice.send("canlı mesaj");
    bob.wait_for("[alice] canlı mesaj").await;
    // Canlı mesaj da makbuzla ✓✓ olur.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let out = ok(&a, &["outbox"]).await;
        if out.contains("✓✓") && out.contains("canlı mesaj") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{out}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Gelen mesaj diske yazılmaz (Faz 5.2).
    assert!(!b.join("inbox").exists());
    // Oturum bitince `hop online` kapanmaz, beklemeye devam eder.
    alice.send("/quit");
    bob.wait_for("beklemeye devam").await;
    let mut alice2 = Proc::spawn(&a, &["connect", "bob", "--interval", "2"]);
    alice2.wait_for("Bağlandı: bob").await;
    alice2.send("ikinci oturum");
    bob.wait_for("[alice] ikinci oturum").await;
    drop(alice2);
    drop(bob);
    for h in [a, b] {
        std::fs::remove_dir_all(h).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nat_diagnostic_uses_server_stun() {
    // İki STUN cevaplayıcı (hop-server'ınki), sunucu bunları `welcome` ile bildirir.
    let mut stun = Vec::new();
    for _ in 0..2 {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        stun.push(sock.local_addr().unwrap());
        tokio::spawn(hop_server::stun::serve(sock));
    }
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
            stun_addrs: stun.clone(),
            ..Options::default()
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(serve(listener, server));

    let h = home("nat");
    ok(&h, &["init", "--key-store", "file"]).await;
    ok(
        &h,
        &["server", "set", &addr, "--pin", &tls::format_pin(&pin)],
    )
    .await;
    let out = ok(&h, &["nat"]).await;
    // Yerel ağda (127.0.0.1) dış adres = yerel adres.
    assert!(out.contains("NAT yok"), "{out}");
    assert_eq!(out.matches("dış adres").count(), 2, "{out}");
    std::fs::remove_dir_all(h).unwrap();
}

/// Faz 4.4: `hop qr` daveti gösterir, `hop scan` kullanır; arkadaş olunur ve iki taraf
/// birbirini doğrulanmış görür (önceden arkadaş değiller).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_and_scan_pair_two_strangers() {
    let (addr, pin, server) = start_server().await;
    let (a, b) = (home("qr-a"), home("qr-b"));
    for (h, n) in [(&a, "alice"), (&b, "bob")] {
        ok(h, &["init", "--key-store", "file"]).await;
        ok(h, &["server", "set", &addr, "--pin", &pin]).await;
        let inv = server.db.create_invite(0, 4_000_000_000).unwrap();
        ok(h, &["register", n, "--invite", &inv]).await;
    }
    let mut qr = Proc::spawn(&a, &["qr"]);
    let seen = qr.wait_for("hop2://pair?").await;
    let link = seen
        .iter()
        .find_map(|l| l.split_whitespace().find(|w| w.starts_with("hop2://pair?")))
        .unwrap()
        .to_string();
    let out = ok(&b, &["scan", &link]).await;
    assert!(
        out.contains("doğrulanmış olarak eklendi") && out.contains("eşleşildi"),
        "{out}"
    );
    qr.wait_for("ile eşleşildi").await;
    // İki tarafta da doğrulanmış.
    assert!(ok(&a, &["contacts"]).await.contains("✓ bob"));
    assert!(ok(&b, &["contacts"]).await.contains("✓ alice"));
    assert!(ok(&a, &["friends"]).await.contains("bob"));
    // Bozuk bağlantı ağa çıkmadan reddedilir. (Kodun tek kullanımlık olması ve değiştirilmiş
    // kod `hop-app/tests/node.rs` içinde sınanıyor.)
    let (ok2, text) = run(&b, &["scan", "hop2://pair?k=bozuk"]).await;
    assert!(!ok2 && text.contains("kimlik"), "{text}");
}
