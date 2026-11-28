//! Sunucu üzerinden çalışma (Faz 2–3; Faz 4.1'de CLI'den taşındı): sunucuya bağlanma,
//! sunucudan gelen kimliklerin doğrulanıp sabitlenmesi (TOFU), NAT planı, oturum kurma ve
//! oturum boyunca sinyal bağı / relay yönetimi ([`WanCtl`]).
//!
//! Sunucudan gelen her kimlik önce doğrulanır (`signaling::verify_peer`: sertifika geçerli,
//! `peer_id` ondan türüyor), sonra kişi listesine göre kontrol edilir (TOFU,
//! [`crate::store::KeyChanged`]).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use hop_core::identity::{Identity, PublicIdentity};
use hop_net::driver::DriverOptions;
use hop_net::lan::Connected;
use hop_net::nat::NatCache;
use hop_net::rendezvous::{Incoming, Rendezvous, SignalLink, WanError, WanOptions};
use hop_net::signaling::{verify_peer, Event as SigEvent, SignalClient, SignalConfig, StopReason};
use hop_net::MonoClock;
use hop_proto::msg::PeerInfo;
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
pub fn check(store: &Store, info: &PeerInfo) -> Result<(PublicIdentity, Trust)> {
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
pub fn free_name(store: &Store, info: &PeerInfo) -> Result<String> {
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

/// `HOP_CANDIDATES=ip,ip` ile aday adresler elle verilebilir (birden fazla ağ arayüzü,
/// test); verilmezse yönlendirme tablosundan seçilir.
pub fn wan_options(plan: &NatPlan) -> Result<WanOptions> {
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
pub async fn nat_plan(sig: &SignalClient) -> NatPlan {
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
    pub fn new(c: &Connected, link: SignalLink, plan: &NatPlan, sig: SignalClient) -> Self {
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

/// [`WanCtl`]'ın arayüze bildirdikleri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WanNotice {
    /// Doğrudan yol kurtarılamadı, relay isteniyor.
    RelayRequested,
    /// Relay'e geçildi.
    RelayActive(std::net::SocketAddr),
    /// Relay alınamadı.
    RelayError(String),
}

/// Sohbet döngüsünün sunucu tarafı: sinyal bağı ve relay'e yükselme (Faz 3.8).
pub struct WanCtl {
    notices: mpsc::UnboundedSender<WanNotice>,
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
        notices: mpsc::UnboundedSender<WanNotice>,
    ) -> Self {
        let link = spawn_link_bridge(link, cmds.clone());
        if relay_active {
            spawn_relay_refresh(sig.clone(), cmds.clone());
        }
        Self {
            notices,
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
                let _ = self.notices.send(WanNotice::RelayRequested);
                let (sig, cmds, notices) =
                    (self.sig.clone(), self.cmds.clone(), self.notices.clone());
                tokio::spawn(async move {
                    match hop_net::rendezvous::fetch_relay_config(&sig).await {
                        Ok(cfg) => {
                            let server = cfg.server;
                            if cmds
                                .send(hop_net::driver::Command::EnableRelay(cfg))
                                .await
                                .is_ok()
                            {
                                let _ = notices.send(WanNotice::RelayActive(server));
                                spawn_relay_refresh(sig, cmds);
                            }
                        }
                        Err(e) => {
                            let _ = notices.send(WanNotice::RelayError(e.to_string()));
                        }
                    }
                });
            }
            _ => {}
        }
    }
}

pub fn wan_hello(args_hello: hop_core::handshake::LocalHello) -> hop_core::handshake::LocalHello {
    let mut h = args_hello;
    h.caps.ipv6 = true;
    h
}

pub fn stop_text(r: &StopReason) -> String {
    match r {
        StopReason::Replaced => "hesaba başka bir yerden bağlanıldı".into(),
        StopReason::Unauthorized(m) => format!("sunucu kimliği reddetti: {m}"),
        StopReason::Shutdown => "kapatıldı".into(),
    }
}

/// `peer_id`'si büyük olan taraf, aynı anda karşılıklı bağlanma denemesinde geri çekilir;
/// teslim için bağlanmadan önce de bu kadar bekler (karşıdan bağlantı gelirse onu kullanır).
pub const YIELD_DELAY: Duration = Duration::from_secs(3);

/// Bir arkadaşla oturum kurar. Bağlanırken aynı kişiden bağlantı isteği gelirse
/// `peer_id`'si büyük olan taraf kendi denemesini bırakıp gelen isteği kabul eder; böylece
/// iki taraf aynı anda bağlanmaya çalışınca kilitlenmez.
pub async fn establish(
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

pub fn contact_by_peer(store: &Store, peer_id: &str) -> Result<Option<Contact>> {
    Ok(store
        .load_contacts()?
        .into_iter()
        .find(|c| c.peer_id().to_string() == peer_id))
}
