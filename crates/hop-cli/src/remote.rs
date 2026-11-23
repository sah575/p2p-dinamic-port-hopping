//! Sinyal sunucusu üzerinden çalışan komutlar (`docs/FAZ2-PLAN.md` §7, §8).
//!
//! Sunucudan gelen her kimlik önce doğrulanır (`signaling::verify_peer`: sertifika geçerli,
//! `peer_id` ondan türüyor), sonra kişi listesine göre kontrol edilir (TOFU,
//! [`crate::store::KeyChanged`]). Kişi listesinde kayıtlı bir nickname için sunucu başka
//! bir kimlik gösterirse işlem durur.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use hop_core::identity::{safety_number, Identity, PublicIdentity};
use hop_net::lan::Connected;
use hop_net::rendezvous::{Rendezvous, WanError, WanOptions};
use hop_net::signaling::{
    verify_peer, Event as SigEvent, RequestResult, SignalClient, SignalConfig, StopReason,
};
use hop_net::MonoClock;
use hop_proto::msg::{ErrorCode, PeerInfo};
use tokio::sync::mpsc;

use crate::store::{Contact, Store, Trust};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Sunucuya bağlı bir oturum.
pub struct Remote {
    pub sig: SignalClient,
    pub events: mpsc::UnboundedReceiver<SigEvent>,
    pub identity: Arc<Identity>,
}

pub async fn connect(store: &Store) -> Result<Remote> {
    let (addr, pin) = store.server()?;
    let identity = Arc::new(store.load_identity()?);
    let (sig, mut events) = SignalClient::start(SignalConfig::new(&addr, pin), identity.clone());
    if let Err(e) = sig.wait_connected(CONNECT_TIMEOUT).await {
        let detail = match events.try_recv() {
            Ok(SigEvent::Disconnected { error }) => format!(": {error}"),
            _ => String::new(),
        };
        bail!("{addr} sunucusuna bağlanılamadı ({e}){detail}");
    }
    // İlk `Connected` olayını tüket.
    let _ = events.try_recv();
    Ok(Remote {
        sig,
        events,
        identity,
    })
}

impl Remote {
    pub async fn close(self) {
        self.sig.shutdown().await;
    }
}

/// Sunucunun verdiği kimliği doğrular ve kişi listesiyle karşılaştırır (yazmaz).
fn check(store: &Store, info: &PeerInfo) -> Result<(PublicIdentity, Trust)> {
    let id = verify_peer(&info.peer_id, &info.identity.0)
        .with_context(|| format!("sunucu {} için geçersiz kimlik verdi", info.peer_id))?;
    match store.check_server_identity(info.nickname.as_deref(), &id)? {
        Ok(t) => Ok((id, t)),
        Err(changed) => Err(changed.into()),
    }
}

/// Sunucudan gelen kişiyi sabitler (TOFU); kişi listesindeki adı döner.
pub fn pin(store: &Store, info: &PeerInfo) -> Result<Contact> {
    let (id, _) = check(store, info)?;
    let name = free_name(store, info)?;
    match store.pin_server_identity(&name, info.nickname.as_deref(), &id)? {
        Ok(c) => Ok(c),
        Err(changed) => Err(changed.into()),
    }
}

/// Yeni kişi için ad: nickname (alınmışsa sonuna sayı), yoksa `peer-xxxxxx`.
fn free_name(store: &Store, info: &PeerInfo) -> Result<String> {
    let base = info
        .nickname
        .clone()
        .unwrap_or_else(|| format!("peer-{}", info.peer_id[..6].to_ascii_lowercase()));
    if store.check_new_name(&base).is_ok() {
        return Ok(base);
    }
    for i in 2..100 {
        let n = format!("{base}{i}");
        if store.check_new_name(&n).is_ok() {
            return Ok(n);
        }
    }
    bail!("'{base}' için boş kişi adı bulunamadı")
}

fn label(info: &PeerInfo) -> String {
    match &info.nickname {
        Some(n) => format!("@{n}"),
        None => info.peer_id.clone(),
    }
}

fn mark(c: &Contact) -> &'static str {
    if c.verified {
        "✓"
    } else {
        "· (doğrulanmamış)"
    }
}

pub async fn register(store: &Store, nickname: &str, invite: Option<&str>) -> Result<()> {
    let r = connect(store).await?;
    // Hesap zaten varsa (sunucu bağlanırken söyler) yalnızca nickname değiştirilir.
    if let hop_net::signaling::ConnState::Connected {
        registered: true, ..
    } = r.sig.state()
    {
        let res = r.sig.set_nickname(nickname).await;
        r.close().await;
        let n = res.map_err(|e| anyhow::anyhow!("nickname ayarlanamadı: {e}"))?;
        println!("Hesap zaten vardı; nickname @{n} olarak ayarlandı.");
        return Ok(());
    }
    let result = r.sig.register(invite, Some(nickname)).await;
    let out = match result {
        Ok(n) => {
            println!(
                "✓ Hesap açıldı: @{} (PeerId {})",
                n.unwrap_or_default(),
                r.identity.peer_id().grouped()
            );
            Ok(())
        }
        Err(e) if e.code() == Some(ErrorCode::AlreadyRegistered) => {
            // Hesap var: nickname'i güncelle.
            match r.sig.set_nickname(nickname).await {
                Ok(n) => {
                    println!("Hesap zaten vardı; nickname @{n} olarak ayarlandı.");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("nickname ayarlanamadı: {e}")),
            }
        }
        Err(e) if e.code() == Some(ErrorCode::InvalidInvite) => Err(anyhow::anyhow!(
            "davet kodu gerekli ya da geçersiz: {e} (`hop register <nick> --invite KOD`)"
        )),
        Err(e) => Err(anyhow::anyhow!("kayıt başarısız: {e}")),
    };
    r.close().await;
    out
}

pub async fn find(store: &Store, nickname: &str) -> Result<()> {
    let r = connect(store).await?;
    let found = r.sig.lookup(nickname).await;
    r.sig.shutdown().await;
    let Some(f) = found? else {
        bail!("@{nickname} bulunamadı");
    };
    println!("@{}  PeerId {}", f.nickname, f.identity.peer_id().grouped());
    println!(
        "  Güvenlik numarası: {}",
        safety_number(r.identity.public(), &f.identity)
    );
    match store.check_server_identity(Some(&f.nickname), &f.identity)? {
        Ok(Trust::Known(c)) => println!("  Kişi listende: '{}' {}", c.name, mark(&c)),
        Ok(Trust::Unknown) => println!(
            "  Kişi listende yok. İstek için: `hop request {}`",
            f.nickname
        ),
        Err(changed) => println!("  {changed}"),
    }
    Ok(())
}

pub async fn request(store: &Store, nickname: &str) -> Result<()> {
    let r = connect(store).await?;
    let out = async {
        let f = r
            .sig
            .lookup(nickname)
            .await?
            .with_context(|| format!("@{nickname} bulunamadı"))?;
        let info = PeerInfo {
            peer_id: f.peer_id.clone(),
            nickname: Some(f.nickname.clone()),
            identity: hop_proto::msg::B64(f.identity.encode()),
            since: 0,
        };
        // Önce TOFU kontrolü: anahtar değiştiyse istek bile gönderilmez.
        check(store, &info)?;
        let res = r.sig.friend_request(&f.peer_id).await?;
        let c = pin(store, &info)?;
        match res {
            RequestResult::Sent => println!(
                "✓ @{} kullanıcısına arkadaşlık isteği gönderildi (kişi listende '{}').",
                f.nickname, c.name
            ),
            RequestResult::Added(_) => println!(
                "✓ @{} de sana istek göndermişti: artık arkadaşsınız ('{}').",
                f.nickname, c.name
            ),
        }
        println!(
            "  Güvenlik numarası: {}  (`hop verify {}` ile karşılaştırın)",
            safety_number(r.identity.public(), &f.identity),
            c.name
        );
        anyhow::Ok(())
    }
    .await;
    r.close().await;
    out
}

pub async fn requests(store: &Store) -> Result<()> {
    let r = connect(store).await?;
    let res = r.sig.requests().await;
    r.close().await;
    let (incoming, outgoing) = res?;
    if incoming.is_empty() && outgoing.is_empty() {
        println!("Bekleyen istek yok.");
    }
    for i in &incoming {
        let warn = match check(store, i) {
            Ok(_) => String::new(),
            Err(e) => format!("  ⚠ {e}"),
        };
        println!(
            "← {}  `hop accept {}` / `hop reject {}`{warn}",
            label(i),
            short(i),
            short(i)
        );
    }
    for o in &outgoing {
        println!("→ {}  (kabul bekleniyor)", label(o));
    }
    Ok(())
}

/// `hop accept/reject` argümanı: nickname ya da peer_id.
fn short(i: &PeerInfo) -> String {
    i.nickname.clone().unwrap_or_else(|| i.peer_id.clone())
}

pub async fn respond(store: &Store, who: &str, accept: bool) -> Result<()> {
    let r = connect(store).await?;
    let out = async {
        let (incoming, _) = r.sig.requests().await?;
        let who_l = who.trim_start_matches('@').to_ascii_lowercase();
        let info = incoming
            .iter()
            .find(|i| {
                i.nickname.as_deref() == Some(who_l.as_str()) || i.peer_id.eq_ignore_ascii_case(who)
            })
            .with_context(|| format!("{who} adlı bekleyen istek yok (`hop requests`)"))?;
        if accept {
            check(store, info)?;
            let friend = r
                .sig
                .respond(&info.peer_id, true)
                .await?
                .context("sunucu arkadaşı döndürmedi")?;
            let c = pin(store, &friend.info)?;
            println!(
                "✓ {} ile arkadaş oldunuz (kişi listende '{}').",
                label(info),
                c.name
            );
            println!(
                "  Güvenlik numarası: {}  (`hop verify {}`)",
                safety_number(r.identity.public(), &c.identity),
                c.name
            );
        } else {
            r.sig.respond(&info.peer_id, false).await?;
            println!(
                "{} isteği reddedildi (karşı tarafa bildirilmez).",
                label(info)
            );
        }
        anyhow::Ok(())
    }
    .await;
    r.close().await;
    out
}

/// Tanılama: sunucudan kısa ömürlü TURN kimlik bilgisi alır.
pub async fn turn(store: &Store, show_password: bool) -> Result<()> {
    let r = connect(store).await?;
    let res = r.sig.turn_credentials().await;
    r.close().await;
    let c = match res {
        Ok(c) => c,
        Err(e) if e.code() == Some(ErrorCode::NotFriends) => {
            bail!("TURN kimlik bilgisi için en az bir arkadaş gerekli")
        }
        Err(e) if e.code() == Some(ErrorCode::Unavailable) => bail!("bu sunucuda TURN yok"),
        Err(e) => return Err(e.into()),
    };
    for u in &c.urls {
        println!("adres:      {u}");
    }
    println!("kullanıcı:  {}", c.username);
    if show_password {
        println!("şifre:      {}", c.password);
    } else {
        println!("şifre:      (gizli; göstermek için --show-password)");
    }
    println!("geçerlilik: {} sn", c.ttl.as_secs());
    Ok(())
}

pub async fn friends(store: &Store) -> Result<()> {
    let r = connect(store).await?;
    let list = r.sig.friends().await;
    r.close().await;
    let list = list?;
    if list.is_empty() {
        println!("Arkadaş yok. `hop find <nick>` ve `hop request <nick>` ile ekle.");
    }
    for f in &list {
        let status = if f.online {
            "● çevrimiçi "
        } else {
            "○ çevrimdışı"
        };
        match pin(store, &f.info) {
            Ok(c) => println!(
                "{status}  {:<16} {:<20} {}",
                c.name,
                label(&f.info),
                mark(&c)
            ),
            Err(e) => println!("{status}  {}  ⚠ {e}", label(&f.info)),
        }
    }
    Ok(())
}

/// Sinyal olaylarını işleyen görev: `SignalIn` rendezvous'a gider, diğerleri ekrana.
/// Oturum kalıcı olarak durursa `stop` ile bildirir.
fn spawn_pump(
    store_dir: std::path::PathBuf,
    rv: Rendezvous,
    mut events: mpsc::UnboundedReceiver<SigEvent>,
    stop: mpsc::UnboundedSender<StopReason>,
) {
    tokio::spawn(async move {
        while let Some(e) = events.recv().await {
            // `Store` anahtar zinciri arka ucu taşıdığı için `Send` değil; her olayda kurulur.
            let store = Store::new(store_dir.clone());
            match e {
                SigEvent::SignalIn { from, blob } => {
                    rv.handle_signal(&from, &blob);
                }
                SigEvent::FriendRequestIn(p) => {
                    println!(
                        "📨 {} arkadaşlık isteği gönderdi: `hop accept {}`",
                        label(&p),
                        short(&p)
                    );
                }
                SigEvent::FriendAdded(f) => match pin(&store, &f.info) {
                    Ok(c) => println!("✓ {} artık arkadaşın ('{}')", label(&f.info), c.name),
                    Err(e) => println!("⚠ {e}"),
                },
                SigEvent::Presence { peer_id, online } => {
                    let name = store
                        .load_contacts()
                        .ok()
                        .and_then(|l| l.into_iter().find(|c| c.peer_id().to_string() == peer_id))
                        .map(|c| c.name)
                        .unwrap_or(peer_id);
                    println!(
                        "{} {name} {}",
                        if online { "●" } else { "○" },
                        if online {
                            "çevrimiçi"
                        } else {
                            "çevrimdışı"
                        }
                    );
                }
                SigEvent::Disconnected { error } => {
                    println!("… sunucu bağlantısı koptu ({error}); yeniden deneniyor")
                }
                SigEvent::Connected { .. } => println!("✓ sunucuya yeniden bağlanıldı"),
                SigEvent::Stopped(r) => {
                    let _ = stop.send(r);
                    break;
                }
            }
        }
    });
}

/// `HOP_CANDIDATES=ip,ip` ile aday adresler elle verilebilir (birden fazla ağ arayüzü,
/// test); verilmezse yönlendirme tablosundan seçilir.
fn wan_options() -> Result<WanOptions> {
    let candidate_ips = match std::env::var("HOP_CANDIDATES") {
        Ok(v) if !v.trim().is_empty() => Some(
            v.split(',')
                .map(|s| s.trim().parse())
                .collect::<std::result::Result<Vec<_>, _>>()
                .context("HOP_CANDIDATES: virgülle ayrılmış IP adresleri bekleniyor")?,
        ),
        _ => None,
    };
    Ok(WanOptions {
        candidate_ips,
        ..WanOptions::default()
    })
}

fn wan_hello(args_hello: hop_core::handshake::LocalHello) -> hop_core::handshake::LocalHello {
    let mut h = args_hello;
    h.caps.ipv6 = true;
    h
}

fn stop_text(r: &StopReason) -> String {
    match r {
        StopReason::Replaced => "hesaba başka bir yerden bağlanıldı".into(),
        StopReason::Unauthorized(m) => format!("sunucu kimliği reddetti: {m}"),
        StopReason::Shutdown => "kapatıldı".into(),
    }
}

/// Çevrimiçi bekler; kişi listesindeki arkadaşlardan gelen bağlantıyı kabul eder.
/// İlk kurulan oturumu döner (kişi adıyla).
pub async fn online(
    store: &Store,
    hello: hop_core::handshake::LocalHello,
    clock: &MonoClock,
) -> Result<(Connected, String)> {
    let r = connect(store).await?;
    // Arkadaş listesini eşitle (kabul edilmiş ama henüz sabitlenmemiş olanlar).
    for f in r.sig.friends().await? {
        if let Err(e) = pin(store, &f.info) {
            println!("⚠ {e}");
        }
    }
    let (rv, mut incoming) = Rendezvous::new(r.sig.clone(), r.identity.clone(), wan_options()?);
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    spawn_pump(store.dir().to_path_buf(), rv.clone(), r.events, stop_tx);
    let me = match r.sig.state() {
        hop_net::signaling::ConnState::Connected { nickname, .. } => {
            nickname.map(|n| format!("@{n}")).unwrap_or_default()
        }
        _ => String::new(),
    };
    println!(
        "Çevrimiçi {me} (PeerId {}). Arkadaşlarından gelen bağlantılar kabul edilecek. Çıkış: Ctrl+C",
        r.identity.peer_id().grouped()
    );
    let hello = wan_hello(hello);
    loop {
        tokio::select! {
            inc = incoming.recv() => {
                let Some(inc) = inc else { bail!("sinyal kanalı kapandı") };
                let contacts = store.load_contacts()?;
                let known: Vec<PublicIdentity> = contacts.iter().map(|c| c.identity.clone()).collect();
                let from = inc.from.clone();
                match rv.accept(inc, &known, hello, clock).await {
                    Ok(c) => {
                        let name = contacts
                            .iter()
                            .find(|k| k.peer_id() == c.established.remote_peer_id)
                            .map(|k| k.name.clone())
                            .unwrap_or_default();
                        return Ok((c, name));
                    }
                    Err(WanError::UnknownPeer(id)) => println!("✗ kişi listesinde olmayan {id} reddedildi"),
                    Err(e) => println!("✗ {from} ile bağlantı kurulamadı: {e}"),
                }
            }
            r = stop_rx.recv() => {
                bail!("sunucu oturumu durdu: {}", r.map(|r| stop_text(&r)).unwrap_or_default());
            }
            _ = tokio::signal::ctrl_c() => bail!("çıkılıyor"),
        }
    }
}

/// Kişi listesindeki bir arkadaşa sunucu üzerinden bağlanır.
pub async fn dial(
    store: &Store,
    contact: &Contact,
    hello: hop_core::handshake::LocalHello,
    clock: &MonoClock,
) -> Result<Connected> {
    let r = connect(store).await?;
    let (rv, _incoming) = Rendezvous::new(r.sig.clone(), r.identity.clone(), wan_options()?);
    let (stop_tx, _stop_rx) = mpsc::unbounded_channel();
    spawn_pump(store.dir().to_path_buf(), rv.clone(), r.events, stop_tx);
    if !contact.verified {
        println!(
            "Not: '{}' doğrulanmamış; `hop verify {}` ile güvenlik numarasını karşılaştır.",
            contact.name, contact.name
        );
    }
    let online = r
        .sig
        .friends()
        .await?
        .into_iter()
        .find(|f| f.info.peer_id == contact.peer_id().to_string());
    match online {
        None => bail!(
            "'{}' sunucuda arkadaşın değil (`hop request {}` ile istek gönder)",
            contact.name,
            contact.nickname.as_deref().unwrap_or(&contact.name)
        ),
        Some(f) if !f.online => bail!(
            "'{}' şu an çevrimiçi değil (`hop online` çalıştırmalı)",
            contact.name
        ),
        Some(_) => {}
    }
    println!(
        "{} ile sunucu üzerinden bağlantı kuruluyor...",
        contact.name
    );
    let c = rv
        .connect(&contact.identity, wan_hello(hello), clock)
        .await
        .with_context(|| format!("{} ile oturum kurulamadı", contact.name))?;
    println!("  yol: {} (doğrudan)", c.peer_ip);
    Ok(c)
}
