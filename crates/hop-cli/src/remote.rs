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
use hop_net::driver::DriverOptions;
use hop_net::lan::Connected;
use hop_net::nat::NatCache;
use hop_net::rendezvous::{Incoming, Rendezvous, SignalLink, WanError, WanOptions};
use hop_net::signaling::{
    verify_peer, Event as SigEvent, RequestResult, SignalClient, SignalConfig, StopReason,
};
use hop_net::MonoClock;
use hop_proto::msg::{ErrorCode, PeerInfo};
use tokio::sync::mpsc;

use crate::messages::Mailbox;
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

/// Tanılama: bu ağın NAT davranışını sunucunun STUN adresleriyle ölçer.
pub async fn nat(store: &Store) -> Result<()> {
    let r = connect(store).await?;
    let stun = match r.sig.state() {
        hop_net::signaling::ConnState::Connected { stun, .. } => stun,
        _ => Vec::new(),
    };
    r.close().await;
    if stun.is_empty() {
        bail!("sunucu STUN adresi bildirmiyor (eski sunucu ya da `--stun-addr` ayarlanmamış)");
    }
    let rep = hop_net::nat::detect(&stun, Duration::from_secs(2)).await?;
    println!("yerel adres:  {}", rep.local);
    for s in &stun {
        match rep.mapped.iter().find(|(srv, _)| srv == s) {
            Some((_, m)) => println!("  {s:<22} → dış adres {m}"),
            None => println!("  {s:<22} → cevap yok"),
        }
    }
    println!("sonuç:        {}", rep.behavior.describe());
    use hop_net::nat::NatBehavior as B;
    let strategy = match rep.behavior {
        B::NoNat | B::PortPreserving => "doğrudan bağlantı kolay; adım başı STUN gerekmez",
        B::EndpointIndependent => "doğrudan bağlantı mümkün (her adımda STUN + delme)",
        B::EndpointDependent => {
            "doğrudan bağlantı ancak karşı taraf daha serbest bir NAT'taysa; yoksa relay"
        }
        B::Unknown => "kesin değil; doğrudan yol denenir, olmazsa relay",
        B::Blocked => "UDP engelli görünüyor; relay de çalışmayabilir",
    };
    println!("strateji:     {strategy}");
    Ok(())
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
    came_online: Option<mpsc::UnboundedSender<String>>,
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
                    if online {
                        if let Some(tx) = &came_online {
                            let _ = tx.send(peer_id.clone());
                        }
                    }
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
fn wan_options(plan: &NatPlan) -> Result<WanOptions> {
    let candidate_ips = match std::env::var("HOP_CANDIDATES") {
        Ok(v) if !v.trim().is_empty() => Some(
            v.split(',')
                .map(|s| s.trim().parse())
                .collect::<std::result::Result<Vec<_>, _>>()
                .context("HOP_CANDIDATES: virgülle ayrılmış IP adresleri bekleniyor")?,
        ),
        _ => None,
    };
    // Doğrudan yol bulunamazsa sunucunun TURN'üne düş (3.7); `HOP_RELAY=0` kapatır.
    let relay = std::env::var("HOP_RELAY").map_or(true, |v| v.trim() != "0");
    Ok(WanOptions {
        candidate_ips,
        stun: plan.stun,
        relay,
        // Tanılama: doğrudan yolu deneme, relay'e geç (yalnızca başlatan tarafta etkili).
        force_relay: std::env::var("HOP_FORCE_RELAY").is_ok_and(|v| v.trim() == "1"),
        ..WanOptions::default()
    })
}

/// Bu ağın NAT'ına göre bağlantı planı (Faz 3.5, K3).
#[derive(Debug, Clone, Copy, Default)]
pub struct NatPlan {
    /// Sunucunun bildirdiği STUN adresi: oturum kurulumunda PROBE soketinin dış adresi
    /// aday olur (NAT arkasında IPv4 için şart).
    pub stun: Option<std::net::SocketAddr>,
    /// Adım başı STUN gerekli mi (cone NAT; port koruyanda ve NAT yokken gereksiz).
    pub per_step: bool,
}

impl NatPlan {
    pub fn driver(&self) -> DriverOptions {
        DriverOptions {
            stun: if self.per_step { self.stun } else { None },
            ..DriverOptions::default()
        }
    }
}

static NAT_CACHE: std::sync::OnceLock<NatCache> = std::sync::OnceLock::new();

/// Sunucunun STUN adresleriyle NAT türünü ölçer (süreç içinde 10 dk önbellek).
async fn nat_plan(sig: &SignalClient) -> NatPlan {
    let stun = match sig.state() {
        hop_net::signaling::ConnState::Connected { stun, .. } => stun,
        _ => Vec::new(),
    };
    let Some(first) = stun.first().copied() else {
        return NatPlan::default();
    };
    let cache = NAT_CACHE.get_or_init(|| NatCache::new(Duration::from_secs(600)));
    match cache.get(&stun, Duration::from_millis(1500)).await {
        Ok(r) => {
            tracing::debug!(behavior = ?r.behavior, mapped = ?r.mapped, "NAT türü");
            NatPlan {
                stun: Some(first),
                per_step: r.behavior.needs_per_step_stun(),
            }
        }
        Err(e) => {
            tracing::debug!("NAT ölçülemedi: {e}");
            NatPlan {
                stun: Some(first),
                per_step: false,
            }
        }
    }
}

/// Sunucu üzerinden kurulan oturumun ek parçaları: sinyal bağı ve sürücü seçenekleri.
pub struct Wan {
    pub link: SignalLink,
    pub opts: DriverOptions,
    /// Relay modunda TURN kimlik bilgisini yenilemek için.
    pub sig: SignalClient,
}

impl Wan {
    /// Oturumun kuruluş biçimine göre: relay modunda TURN (adım başı STUN yok), değilse
    /// NAT planı.
    fn new(c: &Connected, link: SignalLink, plan: &NatPlan, sig: SignalClient) -> Self {
        let opts = match &c.relay {
            Some(r) => DriverOptions {
                relay: Some(r.clone()),
                ..DriverOptions::default()
            },
            None => plan.driver(),
        };
        let opts = DriverOptions {
            stun_server: plan.stun,
            ..opts
        };
        Self { link, opts, sig }
    }
}

/// Relay modunda TURN kimlik bilgisini süresi dolmadan yeniler (sunucu 10 dk veriyor;
/// yarısında). Sürücü kapanınca biter.
pub fn spawn_relay_refresh(sig: SignalClient, cmds: mpsc::Sender<hop_net::driver::Command>) {
    tokio::spawn(async move {
        let mut wait = Duration::from_secs(240);
        loop {
            tokio::time::sleep(wait).await;
            if cmds.is_closed() {
                return;
            }
            match sig.turn_credentials().await {
                Ok(c) => {
                    wait = (c.ttl / 2).max(Duration::from_secs(30));
                    let cmd = hop_net::driver::Command::RelayCredentials {
                        username: c.username,
                        password: c.password,
                    };
                    if cmds.send(cmd).await.is_err() {
                        return;
                    }
                    tracing::debug!("relay kimlik bilgisi yenilendi");
                }
                Err(e) => {
                    tracing::warn!("relay kimlik bilgisi yenilenemedi: {e}");
                    wait = Duration::from_secs(30);
                }
            }
        }
    });
}

/// Sinyal bağı ↔ sürücü köprüsü: bağdan gelen kontrol mesajları (adaylar, acil durum)
/// sürücüye, sürücünün sinyalden gitmesi gerekenleri (adım 0 adayları, WAN acil durumu) bağa.
/// Oturum bitince kendiliğinden kapanır.
pub fn spawn_link_bridge(
    mut link: SignalLink,
    cmds: mpsc::Sender<hop_net::driver::Command>,
) -> mpsc::UnboundedSender<hop_core::control::ControlMsg> {
    use hop_core::control::ControlMsg;
    let (tx, mut rx) = mpsc::unbounded_channel::<ControlMsg>();
    tokio::spawn(async move {
        enum Act {
            In(Option<ControlMsg>),
            Out(Option<ControlMsg>),
        }
        loop {
            let act = tokio::select! {
                m = link.recv() => Act::In(m),
                o = rx.recv() => Act::Out(o),
            };
            match act {
                Act::In(Some(msg)) => {
                    tracing::debug!(?msg, "bağdan kontrol mesajı");
                    if cmds
                        .send(hop_net::driver::Command::Signal(msg))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Act::Out(Some(msg)) => {
                    if let Err(e) = link.send(&msg).await {
                        tracing::debug!("bağdan gönderilemedi: {e}");
                    }
                }
                Act::In(None) | Act::Out(None) => break,
            }
        }
    });
    tx
}

/// Sinyal bağlantısı sınamasında ping cevabının bekleneceği süre (mobil ağda RTT birkaç
/// yüz ms olabilir).
const SIGNAL_CHECK: Duration = Duration::from_secs(3);

/// Sohbet döngüsünün sunucu tarafı: sinyal bağı ve relay'e yükselme (Faz 3.8).
pub struct WanCtl {
    link: mpsc::UnboundedSender<hop_core::control::ControlMsg>,
    sig: SignalClient,
    cmds: mpsc::Sender<hop_net::driver::Command>,
    relay_asked: bool,
    /// Son "yeni kimlik bilgisi" isteği (reddedilen allocation sonrası; sık istenmesin).
    last_refresh: Option<std::time::Instant>,
}

impl WanCtl {
    pub fn new(
        link: SignalLink,
        sig: SignalClient,
        cmds: mpsc::Sender<hop_net::driver::Command>,
        relay_active: bool,
    ) -> Self {
        let link = spawn_link_bridge(link, cmds.clone());
        if relay_active {
            spawn_relay_refresh(sig.clone(), cmds.clone());
        }
        Self {
            link,
            sig,
            cmds,
            relay_asked: relay_active,
            last_refresh: None,
        }
    }

    /// Sürücü olayını sunucu tarafı için işler.
    pub fn on_event(&mut self, ev: &hop_net::driver::Event) {
        use hop_core::control::ControlMsg;
        use hop_net::driver::Event;
        match ev {
            // Adım 0'da henüz çalışan yol yok: adaylar sunucu üzerinden.
            Event::LocalCandidates {
                step: 0,
                candidates,
            } => {
                let _ = self.link.send(ControlMsg::Candidates {
                    step: 0,
                    candidates: candidates.clone(),
                });
            }
            Event::Signal(msg) => {
                let _ = self.link.send(msg.clone());
            }
            // Yol sessiz: ağ değişmiş olabilir. Sinyal bağlantısı eski ağın adresiyle sessizce
            // ölmüş olabilir; acil durum mesajları ve relay kimlik bilgisi ona bağlı → hemen sına.
            Event::PeerSilent(true) => self.sig.check(SIGNAL_CHECK),
            Event::RelayFailed => {
                self.sig.check(SIGNAL_CHECK);
                let recent = self
                    .last_refresh
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                if recent {
                    return;
                }
                self.last_refresh = Some(std::time::Instant::now());
                let (sig, cmds) = (self.sig.clone(), self.cmds.clone());
                tokio::spawn(async move {
                    match sig.turn_credentials().await {
                        Ok(c) => {
                            tracing::info!(
                                "relay reddedildi, yeni kimlik bilgisiyle yeniden deneniyor"
                            );
                            let _ = cmds
                                .send(hop_net::driver::Command::RelayCredentials {
                                    username: c.username,
                                    password: c.password,
                                })
                                .await;
                        }
                        Err(e) => tracing::warn!("relay kimlik bilgisi alınamadı: {e}"),
                    }
                });
            }
            Event::NeedRelay if !self.relay_asked => {
                self.relay_asked = true;
                println!("  ↯ doğrudan yol kurtarılamadı, relay'e geçiliyor…");
                let (sig, cmds) = (self.sig.clone(), self.cmds.clone());
                tokio::spawn(async move {
                    match hop_net::rendezvous::fetch_relay_config(&sig).await {
                        Ok(cfg) => {
                            let server = cfg.server;
                            if cmds
                                .send(hop_net::driver::Command::EnableRelay(cfg))
                                .await
                                .is_ok()
                            {
                                println!("  ↯ relay üzerinden devam ({server})");
                                spawn_relay_refresh(sig, cmds);
                            }
                        }
                        Err(e) => println!("  ✗ relay alınamadı: {e}"),
                    }
                });
            }
            _ => {}
        }
    }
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

/// `peer_id`'si büyük olan taraf, aynı anda karşılıklı bağlanma denemesinde geri çekilir;
/// teslim için bağlanmadan önce de bu kadar bekler (karşıdan bağlantı gelirse onu kullanır).
const YIELD_DELAY: Duration = Duration::from_secs(3);

/// Bir arkadaşla oturum kurar. Bağlanırken aynı kişiden bağlantı isteği gelirse
/// `peer_id`'si büyük olan taraf kendi denemesini bırakıp gelen isteği kabul eder; böylece
/// iki taraf aynı anda bağlanmaya çalışınca kilitlenmez.
async fn establish(
    rv: &Rendezvous,
    incoming: &mut mpsc::UnboundedReceiver<Incoming>,
    me: &str,
    contact: &Contact,
    hello: hop_core::handshake::LocalHello,
    clock: &MonoClock,
    plan: &NatPlan,
) -> Result<(Connected, Wan)> {
    let peer = contact.peer_id().to_string();
    let yield_to_peer = me > peer.as_str();
    let connect = rv.connect(&contact.identity, hello, clock);
    tokio::pin!(connect);
    let wrap = |r: std::result::Result<(Connected, SignalLink), WanError>| {
        r.map(|(c, link)| {
            let wan = Wan::new(&c, link, plan, rv.signal_client());
            (c, wan)
        })
        .with_context(|| format!("{} ile oturum kurulamadı", contact.name))
    };
    loop {
        tokio::select! {
            r = &mut connect => {
                return wrap(r);
            }
            inc = incoming.recv(), if yield_to_peer => {
                let Some(inc) = inc else { continue };
                if inc.from != peer {
                    // Başka biri: bu oturum kurulurken beklemesi gerekmez, reddet.
                    rv.reject(inc, "meşgul").await;
                    continue;
                }
                let known = [contact.identity.clone()];
                return wrap(rv.accept(inc, &known, hello, clock).await);
            }
        }
    }
}

fn contact_by_peer(store: &Store, peer_id: &str) -> Result<Option<Contact>> {
    Ok(store
        .load_contacts()?
        .into_iter()
        .find(|c| c.peer_id().to_string() == peer_id))
}

/// Sunucuya bağlı kalır: arkadaşlardan gelen bağlantıları kabul eder (sohbet), çevrimiçi
/// olan arkadaşlara kuyruktaki mesajları teslim eder. Bir oturum bitince beklemeye devam eder.
pub async fn online(store: &Store, args: crate::SessionArgs) -> Result<()> {
    let clock = MonoClock::new();
    let hello = wan_hello(args.hello()?);
    let mailbox = Mailbox::new(store.dir());
    let r = connect(store).await?;
    let me = r.identity.peer_id().to_string();
    // Arkadaş listesini eşitle (kabul edilmiş ama henüz sabitlenmemiş olanlar).
    let friends = r.sig.friends().await?;
    for f in &friends {
        if let Err(e) = pin(store, &f.info) {
            println!("⚠ {e}");
        }
    }
    let plan = nat_plan(&r.sig).await;
    let (rv, mut incoming) =
        Rendezvous::new(r.sig.clone(), r.identity.clone(), wan_options(&plan)?);
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
    let (online_tx, mut online_rx) = mpsc::unbounded_channel::<String>();
    spawn_pump(
        store.dir().to_path_buf(),
        rv.clone(),
        r.events,
        stop_tx,
        Some(online_tx.clone()),
    );
    let nick = match r.sig.state() {
        hop_net::signaling::ConnState::Connected { nickname, .. } => {
            nickname.map(|n| format!("@{n}")).unwrap_or_default()
        }
        _ => String::new(),
    };
    println!(
        "Çevrimiçi {nick} (PeerId {}). Arkadaşlarından gelen bağlantılar kabul edilir, \
         kuyruktaki mesajlar çevrimiçi olunca teslim edilir. Çıkış: Ctrl+C",
        r.identity.peer_id().grouped()
    );
    // Şu an çevrimiçi olan arkadaşlar için teslim dene.
    for f in friends.iter().filter(|f| f.online) {
        let _ = online_tx.send(f.info.peer_id.clone());
    }
    // Geri çekilen tarafın gecikmeli teslim denemeleri.
    let (later_tx, mut later_rx) = mpsc::unbounded_channel::<String>();

    loop {
        tokio::select! {
            inc = incoming.recv() => {
                let Some(inc) = inc else { bail!("sinyal kanalı kapandı") };
                let contacts = store.load_contacts()?;
                let known: Vec<PublicIdentity> = contacts.iter().map(|c| c.identity.clone()).collect();
                let from = inc.from.clone();
                match rv.accept(inc, &known, hello, &clock).await {
                    Ok((c, link)) => {
                        let wan = Wan::new(&c, link, &plan, rv.signal_client());
                        let name = contacts
                            .iter()
                            .find(|k| k.peer_id() == c.established.remote_peer_id)
                            .map(|k| k.name.clone())
                            .unwrap_or_default();
                        crate::run_chat(c, name.clone(), clock, args, &mailbox, crate::ChatMode::Interactive { close_on_eof: false }, Some(wan)).await?;
                        println!("… beklemeye devam ({name} ile oturum bitti)");
                    }
                    Err(WanError::UnknownPeer(id)) => println!("✗ kişi listesinde olmayan {id} reddedildi"),
                    Err(e) => println!("✗ {from} ile bağlantı kurulamadı: {e}"),
                }
            }
            pid = online_rx.recv() => {
                let Some(pid) = pid else { continue };
                if mailbox.undelivered(&pid)?.is_empty() || contact_by_peer(store, &pid)?.is_none() {
                    continue;
                }
                if me > pid {
                    // Karşı taraf da teslim için bağlanacaksa ona fırsat ver.
                    let tx = later_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(YIELD_DELAY).await;
                        let _ = tx.send(pid);
                    });
                    continue;
                }
                deliver(store, &rv, &mut incoming, &me, &pid, hello, &clock, args, &mailbox, &plan).await;
            }
            pid = later_rx.recv() => {
                let Some(pid) = pid else { continue };
                if mailbox.undelivered(&pid)?.is_empty() {
                    continue; // bu arada karşıdan gelen oturumda teslim edildi
                }
                deliver(store, &rv, &mut incoming, &me, &pid, hello, &clock, args, &mailbox, &plan).await;
            }
            r = stop_rx.recv() => {
                bail!("sunucu oturumu durdu: {}", r.map(|r| stop_text(&r)).unwrap_or_default());
            }
            _ = tokio::signal::ctrl_c() => {
                println!("çıkılıyor");
                return Ok(());
            }
        }
    }
}

/// Kuyruktaki mesajları teslim etmek için bağlanır (hata yalnızca ekrana yazılır).
#[allow(clippy::too_many_arguments)]
async fn deliver(
    store: &Store,
    rv: &Rendezvous,
    incoming: &mut mpsc::UnboundedReceiver<Incoming>,
    me: &str,
    pid: &str,
    hello: hop_core::handshake::LocalHello,
    clock: &MonoClock,
    args: crate::SessionArgs,
    mailbox: &Mailbox,
    plan: &NatPlan,
) {
    let contact = match contact_by_peer(store, pid) {
        Ok(Some(c)) => c,
        _ => return,
    };
    let n = mailbox.undelivered(pid).map(|v| v.len()).unwrap_or(0);
    println!(
        "→ {} çevrimiçi; {n} bekleyen mesaj teslim ediliyor",
        contact.name
    );
    let result = async {
        let (c, wan) = establish(rv, incoming, me, &contact, hello, clock, plan).await?;
        crate::run_chat(
            c,
            contact.name.clone(),
            *clock,
            args,
            mailbox,
            crate::ChatMode::Deliver,
            Some(wan),
        )
        .await
    }
    .await;
    if let Err(e) = result {
        println!(
            "✗ {}: teslim edilemedi ({e:#}); sonra yeniden denenecek",
            contact.name
        );
    }
}

/// Mesajı kuyruğa alır; karşı taraf çevrimiçiyse hemen teslim eder.
pub async fn send(store: &Store, name: &str, text: &str) -> Result<()> {
    let contact = store
        .contact(name)?
        .with_context(|| format!("'{name}' adında kişi yok (`hop contacts`)"))?;
    anyhow::ensure!(!text.trim().is_empty(), "boş mesaj");
    anyhow::ensure!(
        text.len() <= hop_core::app::MAX_TEXT,
        "mesaj en fazla {} bayt olabilir",
        hop_core::app::MAX_TEXT
    );
    let peer = contact.peer_id().to_string();
    let mailbox = Mailbox::new(store.dir());
    mailbox.enqueue(&peer, text)?;
    let queued = || {
        println!(
            "⏳ kuyrukta: {name} çevrimiçi olunca teslim edilecek (`hop online` açıkken otomatik; \
             durum: `hop outbox`)"
        )
    };
    let r = match connect(store).await {
        Ok(r) => r,
        Err(e) => {
            println!("Sunucuya bağlanılamadı ({e:#}).");
            queued();
            return Ok(());
        }
    };
    let online = r
        .sig
        .friends()
        .await?
        .into_iter()
        .any(|f| f.online && f.info.peer_id == peer);
    if !online {
        r.close().await;
        queued();
        return Ok(());
    }
    let me = r.identity.peer_id().to_string();
    let plan = nat_plan(&r.sig).await;
    let (rv, mut incoming) =
        Rendezvous::new(r.sig.clone(), r.identity.clone(), wan_options(&plan)?);
    let (stop_tx, _stop_rx) = mpsc::unbounded_channel();
    spawn_pump(
        store.dir().to_path_buf(),
        rv.clone(),
        r.events,
        stop_tx,
        None,
    );
    let clock = MonoClock::new();
    let args = crate::SessionArgs::default();
    let hello = wan_hello(args.hello()?);
    let (c, wan) = match establish(&rv, &mut incoming, &me, &contact, hello, &clock, &plan).await {
        Ok(x) => x,
        Err(e) => {
            println!("Bağlantı kurulamadı ({e:#}).");
            queued();
            return Ok(());
        }
    };
    crate::run_chat(
        c,
        contact.name.clone(),
        clock,
        args,
        &mailbox,
        crate::ChatMode::Deliver,
        Some(wan),
    )
    .await?;
    if mailbox.undelivered(&peer)?.is_empty() {
        println!("✓✓ teslim edildi");
    } else {
        queued();
    }
    Ok(())
}

/// Kişi listesindeki bir arkadaşa sunucu üzerinden bağlanır.
pub async fn dial(
    store: &Store,
    contact: &Contact,
    hello: hop_core::handshake::LocalHello,
    clock: &MonoClock,
) -> Result<(Connected, Wan)> {
    let r = connect(store).await?;
    let me = r.identity.peer_id().to_string();
    let plan = nat_plan(&r.sig).await;
    let (rv, mut incoming) =
        Rendezvous::new(r.sig.clone(), r.identity.clone(), wan_options(&plan)?);
    let (stop_tx, _stop_rx) = mpsc::unbounded_channel();
    spawn_pump(
        store.dir().to_path_buf(),
        rv.clone(),
        r.events,
        stop_tx,
        None,
    );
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
            "'{}' şu an çevrimiçi değil (`hop online` çalıştırmalı; mesaj bırakmak için `hop send`)",
            contact.name
        ),
        Some(_) => {}
    }
    println!(
        "{} ile sunucu üzerinden bağlantı kuruluyor...",
        contact.name
    );
    let (c, wan) = establish(
        &rv,
        &mut incoming,
        &me,
        contact,
        wan_hello(hello),
        clock,
        &plan,
    )
    .await?;
    if c.relay.is_none() {
        println!("  yol: {} (doğrudan)", c.peer_ip);
    }
    Ok((c, wan))
}
