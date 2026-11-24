//! Sunucu üzerinden oturum kurma — `docs/FAZ2-PLAN.md` §7, `docs/protocol-v2.md` §6.2.
//!
//! LAN modundaki TCP keşif bağlantısının yerini sinyal kanalı alır. Sunucu yalnızca
//! opak blobları taşır: el sıkışma Noise IK'dir, sonraki her şey Noise transport ile
//! şifrelidir (sunucu adayları da okuyamaz).
//!
//! ```text
//! A (başlatan)                       sunucu                        B
//!  HS0  Noise IK mesaj 0 ─────────────────────────────────────────►
//!       ◄───────────────────────────────────────── HS1  Noise IK mesaj 1
//!       ◄───────────────────────────────────────── CANDS  B'nin adayları (şifreli)
//!  CANDS  A'nın adayları (şifreli) ───────────────────────────────►
//!  ◄═════════════ PROBE / PROBE_ACK (doğrudan UDP, iki yönde) ═════════════►
//!  SELECT  seçilen yol + adım 0'a kalan süre (şifreli) ───────────►
//! ```
//!
//! Yolu başlatan seçer (öncelik §10.3; ilk doğrulamadan sonra 200 ms daha iyisi beklenir).
//! `probe_timeout` içinde hiçbir aday doğrulanmazsa ve relay açıksa ([`WanOptions::relay`])
//! başlatan, SELECT'te TURN sunucusunun adresini **relay** türünde aday olarak gönderir: iki
//! taraf da sunucudan kendi TURN kimlik bilgisini alır ve oturum relay modunda başlar
//! (Faz 3.7). Relay adresleri her adımda yeni allocation'dan gelir; adım 0'ınkiler sinyal
//! bağından, sonrakiler oturumun kontrol kanalından gider.
//! Karşı taraf, seçilen adayla **aynı adres ailesinden** doğrulanmış PROBE aldığı adresi
//! kullanır; böylece iki taraf farklı aile seçemez. Ardından iki taraf da normal oturumu
//! (`driver::spawn`) o IP ile başlatır.
//!
//! Sinyal blob biçimi: `0x48 ‖ sürüm 1 ‖ tür u8 ‖ oturum_kimliği[8] ‖ gövde`.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hop_core::control::ControlMsg;
use hop_core::handshake::{Handshake, HandshakeError, LocalHello, Pattern};
use hop_core::identity::{Identity, PublicIdentity};
use hop_core::probe::{
    decode_candidates, encode_candidates, Candidate, CandidateKind, LinkKey, ProbeKey,
};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::lan::Connected;
use crate::punch::{local_ips, ProbeSockets, Prober, GRACE};
use crate::signaling::{SignalClient, SignalError};
use crate::MonoClock;

const TAG: u8 = 0x48;
const VERSION: u8 = 1;

mod ty {
    pub const HS0: u8 = 1;
    pub const HS1: u8 = 2;
    pub const CANDS: u8 = 3;
    pub const SELECT: u8 = 4;
    pub const ABORT: u8 = 5;
    /// Oturum boyunca: bağ anahtarıyla şifreli kontrol mesajı (Faz 3.5).
    pub const LINK: u8 = 6;
}

#[derive(Debug, Clone)]
pub struct WanOptions {
    /// Aday IP'leri. `None`: yönlendirme tablosundan (yerel IPv4 + global IPv6).
    pub candidate_ips: Option<Vec<IpAddr>>,
    /// El sıkışma ve aday değişiminde bir mesajın en fazla bekleme süresi.
    pub message_timeout: Duration,
    /// PROBE ile yol bulma süresi.
    pub probe_timeout: Duration,
    /// STUN sunucusu: verilirse PROBE soketinin dış adresi de aday olur (NAT arkasında
    /// IPv4 için gerekli; yerel adres dışarıdan erişilemez). Faz 3.5.
    pub stun: Option<SocketAddr>,
    /// Doğrudan yol bulunamazsa sunucunun TURN'üne düş (Faz 3.7).
    pub relay: bool,
    /// Tanılama: başlatan doğrudan yolu hiç denemeden relay'e geçer (karşı relay'i
    /// desteklemeli). Relay'in gerçek ağda sınanması için.
    pub force_relay: bool,
}

impl Default for WanOptions {
    fn default() -> Self {
        Self {
            candidate_ips: None,
            stun: None,
            relay: false,
            force_relay: false,
            message_timeout: Duration::from_secs(10),
            probe_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Error)]
pub enum WanError {
    #[error(transparent)]
    Signal(#[from] SignalError),
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error("ağ hatası: {0}")]
    Io(#[from] std::io::Error),
    #[error("karşı taraf zamanında cevap vermedi")]
    Timeout,
    #[error("doğrudan yol bulunamadı")]
    NoPath,
    #[error("doğrudan yol bulunamadı, relay de kullanılamıyor: {0}")]
    NoRelay(String),
    #[error("karşı taraf iptal etti: {0}")]
    Aborted(String),
    #[error("bağlanan cihaz kişi listesinde yok (PeerId {0})")]
    UnknownPeer(String),
    #[error(
        "sunucunun bildirdiği gönderen ({claimed}) el sıkışmadaki kimlikle ({actual}) uyuşmuyor"
    )]
    IdentityMismatch { claimed: String, actual: String },
    #[error("karşı taraf bozuk bir mesaj gönderdi")]
    Malformed,
    #[error("kullanılabilir yerel adres yok")]
    NoCandidates,
}

type Msg = (u8, Vec<u8>);

struct Route {
    peer: String,
    tx: mpsc::UnboundedSender<Msg>,
}

struct Inner {
    sig: SignalClient,
    identity: Arc<Identity>,
    opts: WanOptions,
    routes: Mutex<HashMap<[u8; 8], Route>>,
    incoming: mpsc::UnboundedSender<Incoming>,
}

impl Inner {
    fn routes(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 8], Route>> {
        self.routes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Oturum bitince yönlendirme kaydını siler.
struct RouteGuard {
    inner: Arc<Inner>,
    sid: [u8; 8],
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        self.inner.routes().remove(&self.sid);
    }
}

/// Gelen bir bağlantı isteği. [`Rendezvous::accept`] ya da [`Rendezvous::reject`].
pub struct Incoming {
    /// Sunucunun bildirdiği gönderen (el sıkışmada doğrulanır).
    pub from: String,
    sid: [u8; 8],
    hs0: Vec<u8>,
    rx: mpsc::UnboundedReceiver<Msg>,
    _guard: RouteGuard,
}

/// Sunucu üzerinden oturum kurucu. Uygulama sinyal olaylarını [`Self::handle_signal`]'a
/// iletmelidir.
#[derive(Clone)]
pub struct Rendezvous {
    inner: Arc<Inner>,
}

impl Rendezvous {
    pub fn new(
        sig: SignalClient,
        identity: Arc<Identity>,
        opts: WanOptions,
    ) -> (Self, mpsc::UnboundedReceiver<Incoming>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                inner: Arc::new(Inner {
                    sig,
                    identity,
                    opts,
                    routes: Mutex::new(HashMap::new()),
                    incoming: tx,
                }),
            },
            rx,
        )
    }

    /// Kullandığı sinyal istemcisi (ör. relay kimlik bilgisini yenilemek için).
    pub fn signal_client(&self) -> SignalClient {
        self.inner.sig.clone()
    }

    /// `signaling::Event::SignalIn`'i işler. Bu modüle ait değilse `false`.
    pub fn handle_signal(&self, from: &str, blob: &[u8]) -> bool {
        let Some((t, sid, body)) = parse(blob) else {
            return false;
        };
        let mut routes = self.inner.routes();
        if let Some(route) = routes.get(&sid) {
            // Başkası araya oturum kimliğiyle mesaj sokamaz.
            if route.peer == from {
                let _ = route.tx.send((t, body.to_vec()));
            }
            return true;
        }
        if t != ty::HS0 {
            return true; // bitmiş bir oturumun geç mesajı
        }
        let (tx, rx) = mpsc::unbounded_channel();
        routes.insert(
            sid,
            Route {
                peer: from.to_string(),
                tx,
            },
        );
        drop(routes);
        let _ = self.inner.incoming.send(Incoming {
            from: from.to_string(),
            sid,
            hs0: body.to_vec(),
            rx,
            _guard: RouteGuard {
                inner: self.inner.clone(),
                sid,
            },
        });
        true
    }

    fn open_route(&self, peer: &str) -> ([u8; 8], mpsc::UnboundedReceiver<Msg>, RouteGuard) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut routes = self.inner.routes();
        let sid = loop {
            let sid: [u8; 8] = random();
            if !routes.contains_key(&sid) {
                break sid;
            }
        };
        routes.insert(
            sid,
            Route {
                peer: peer.to_string(),
                tx,
            },
        );
        (
            sid,
            rx,
            RouteGuard {
                inner: self.inner.clone(),
                sid,
            },
        )
    }

    async fn send(&self, to: &str, t: u8, sid: &[u8; 8], body: &[u8]) -> Result<(), WanError> {
        let mut blob = Vec::with_capacity(11 + body.len());
        blob.extend_from_slice(&[TAG, VERSION, t]);
        blob.extend_from_slice(sid);
        blob.extend_from_slice(body);
        Ok(self.inner.sig.signal(to, &blob).await?)
    }

    async fn abort(&self, to: &str, sid: &[u8; 8], reason: &str) {
        let _ = self.send(to, ty::ABORT, sid, reason.as_bytes()).await;
    }

    async fn expect(
        &self,
        rx: &mut mpsc::UnboundedReceiver<Msg>,
        want: u8,
    ) -> Result<Vec<u8>, WanError> {
        match tokio::time::timeout(self.inner.opts.message_timeout, rx.recv()).await {
            Err(_) => Err(WanError::Timeout),
            Ok(None) => Err(WanError::Timeout),
            Ok(Some((ty::ABORT, reason))) => Err(WanError::Aborted(
                String::from_utf8_lossy(&reason).into_owned(),
            )),
            Ok(Some((t, body))) if t == want => Ok(body),
            Ok(Some(_)) => Err(WanError::Malformed),
        }
    }

    async fn local_candidates(&self, socks: &ProbeSockets) -> Result<Vec<Candidate>, WanError> {
        let ips = match &self.inner.opts.candidate_ips {
            Some(ips) => ips.clone(),
            None => local_ips(),
        };
        let mut c = socks.candidates(&ips);
        // NAT arkasında yerel IPv4 dışarıdan erişilemez: dış (STUN) adres de aday.
        if let (Some(stun), Some(sock)) = (self.inner.opts.stun, socks.v4()) {
            // Mobil ağda tek bir kayıp, NAT arkasındaki IPv4'ün tek erişilebilir adayını
            // kaybettirir: süre birkaç yeniden gönderime yetecek kadar uzun.
            match crate::stun::binding(sock, stun, Duration::from_millis(2500)).await {
                Ok(mapped) if !c.iter().any(|x| x.addr == mapped) => {
                    c.push(Candidate {
                        kind: CandidateKind::ServerReflexive,
                        addr: mapped,
                    });
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(
                    "dış adres öğrenilemedi ({e}); NAT arkasındaysan doğrudan bağlantı kurulamayabilir"
                ),
            }
        }
        c.sort_by_key(Candidate::priority);
        c.truncate(hop_core::probe::MAX_CANDIDATES - 1);
        if c.is_empty() {
            return Err(WanError::NoCandidates);
        }
        if self.inner.opts.relay {
            // Yetenek işareti: "doğrudan yol olmazsa relay'e düşebilirim". Adres anlamsız
            // (0.0.0.0, port 0 kodlanamadığı için 3478); PROBE edilmez. Başlatan, yalnızca iki
            // taraf da işaretliyse relay'e geçer.
            c.push(Candidate {
                kind: CandidateKind::Relay,
                addr: SocketAddr::from(([0, 0, 0, 0], 3478)),
            });
        }
        Ok(c)
    }

    async fn relay_config(&self) -> Result<crate::driver::RelayConfig, WanError> {
        fetch_relay_config(&self.inner.sig).await
    }

    /// Bir arkadaşa sunucu üzerinden bağlanır (başlatan taraf).
    pub async fn connect(
        &self,
        remote: &PublicIdentity,
        hello: LocalHello,
        clock: &MonoClock,
    ) -> Result<(Connected, SignalLink), WanError> {
        let peer = remote.peer_id().to_string();
        let (sid, mut rx, guard) = self.open_route(&peer);
        let result = self
            .connect_inner(&peer, sid, &mut rx, remote, hello, clock)
            .await;
        match result {
            Ok(c) => {
                let link = self.link(&c, peer, sid, rx, guard);
                Ok((c, link))
            }
            Err(e) => {
                if !matches!(e, WanError::Aborted(_) | WanError::Signal(_)) {
                    self.abort(&peer, &sid, &e.to_string()).await;
                }
                Err(e)
            }
        }
    }

    fn link(
        &self,
        c: &Connected,
        peer: String,
        sid: [u8; 8],
        rx: mpsc::UnboundedReceiver<Msg>,
        guard: RouteGuard,
    ) -> SignalLink {
        SignalLink {
            rv: self.clone(),
            peer,
            sid,
            rx,
            _guard: guard,
            key: LinkKey::new(&c.established.secret),
            local: c.established.local_index,
        }
    }

    async fn connect_inner(
        &self,
        peer: &str,
        sid: [u8; 8],
        rx: &mut mpsc::UnboundedReceiver<Msg>,
        remote: &PublicIdentity,
        hello: LocalHello,
        clock: &MonoClock,
    ) -> Result<Connected, WanError> {
        let socks = ProbeSockets::bind().await?;
        let mine = self.local_candidates(&socks).await?;

        let mut hs = Handshake::initiate_ik(&self.inner.identity, remote, hello)?;
        self.send(peer, ty::HS0, &sid, &hs.write_message(clock.now_ms())?)
            .await?;
        let hs1 = self.expect(rx, ty::HS1).await?;
        hs.read_message(&hs1, clock.now_ms())?;
        let mut est = hs.finish()?;

        let ct = est.signaling.encrypt(&encode_candidates(&mine))?;
        self.send(peer, ty::CANDS, &sid, &ct).await?;
        let theirs = decode_candidates(&est.signaling.decrypt(&self.expect(rx, ty::CANDS).await?)?)
            .map_err(|_| WanError::Malformed)?;
        tracing::debug!(?mine, ?theirs, "adaylar");
        let (peer_relay, theirs) = split_relay(theirs);

        let key = ProbeKey::new(&est.secret);
        let mut prober = Prober::new(&socks, &key, est.local_index, theirs);
        let deadline = if self.inner.opts.force_relay && self.inner.opts.relay && peer_relay {
            Instant::now()
        } else {
            Instant::now() + self.inner.opts.probe_timeout
        };
        let mut first_ack: Option<Instant> = None;
        let chosen: Option<SocketAddr> = loop {
            if let Some(best) = prober.best() {
                let since = *first_ack.get_or_insert_with(Instant::now);
                let top = Candidate::host(best).priority() == 1;
                if top || since.elapsed() >= GRACE {
                    break Some(best);
                }
            }
            if let Ok((ty::ABORT, reason)) = rx.try_recv() {
                return Err(WanError::Aborted(
                    String::from_utf8_lossy(&reason).into_owned(),
                ));
            }
            if !prober.step(deadline).await {
                if !self.inner.opts.relay {
                    return Err(WanError::NoPath);
                }
                if !peer_relay {
                    return Err(WanError::NoRelay("karşı tarafta relay kapalı".into()));
                }
                break None;
            }
        };
        // Doğrudan yol yok: relay (Faz 3.7).
        let relay = match chosen {
            Some(_) => None,
            None => {
                tracing::info!("doğrudan yol bulunamadı, relay'e geçiliyor");
                Some(self.relay_config().await?)
            }
        };
        let select = match (&relay, chosen) {
            (Some(r), _) => Candidate {
                kind: CandidateKind::Relay,
                addr: r.server,
            },
            (None, Some(c)) => Candidate::host(c),
            (None, None) => unreachable!("relay yoksa yukarıda döndü"),
        };

        // Adım 0: bizde start_delay sonra; karşıya, mesajın yolda geçireceği süre (RTT/2)
        // düşülerek bildirilir (LAN modundaki START ile aynı).
        let delay = u64::from(est.params.start_delay_ms);
        let half_rtt = est
            .clock
            .map(|c| u64::try_from(c.rtt_ms().max(0)).unwrap_or(0) / 2)
            .unwrap_or(0);
        let start_in = u32::try_from(delay.saturating_sub(half_rtt)).unwrap_or(0);
        let mut body = encode_candidates(&[select]);
        body.extend_from_slice(&start_in.to_be_bytes());
        let ct = est.signaling.encrypt(&body)?;
        self.send(peer, ty::SELECT, &sid, &ct).await?;
        let epoch_ms = clock.now_ms() + delay;
        tracing::debug!(?select, "sunucu üzerinden oturum kuruldu");
        Ok(Connected {
            established: est,
            peer_ip: select.addr.ip(),
            epoch_ms,
            relay,
        })
    }

    /// Gelen isteği reddeder.
    pub async fn reject(&self, inc: Incoming, reason: &str) {
        self.abort(&inc.from, &inc.sid, reason).await;
    }

    /// Gelen isteği kabul eder. Yalnızca `contacts` içindeki kimlikler kabul edilir.
    pub async fn accept(
        &self,
        mut inc: Incoming,
        contacts: &[PublicIdentity],
        hello: LocalHello,
        clock: &MonoClock,
    ) -> Result<(Connected, SignalLink), WanError> {
        let (from, sid) = (inc.from.clone(), inc.sid);
        let result = self.accept_inner(&mut inc, contacts, hello, clock).await;
        match result {
            Ok(c) => {
                let Incoming { rx, _guard, .. } = inc;
                let link = self.link(&c, from, sid, rx, _guard);
                Ok((c, link))
            }
            Err(e) => {
                if !matches!(e, WanError::Aborted(_) | WanError::Signal(_)) {
                    self.abort(&from, &sid, &e.to_string()).await;
                }
                Err(e)
            }
        }
    }

    async fn accept_inner(
        &self,
        inc: &mut Incoming,
        contacts: &[PublicIdentity],
        hello: LocalHello,
        clock: &MonoClock,
    ) -> Result<Connected, WanError> {
        let mut hs = Handshake::respond(&self.inner.identity, Pattern::IK, None, hello)?;
        hs.read_message(&inc.hs0, clock.now_ms())?;
        let msg1 = hs.write_message(clock.now_ms())?;
        let mut est = hs.finish()?;
        let actual = est.remote_peer_id.to_string();
        if actual != inc.from {
            return Err(WanError::IdentityMismatch {
                claimed: inc.from.clone(),
                actual,
            });
        }
        if !contacts.iter().any(|c| c == &est.remote) {
            return Err(WanError::UnknownPeer(actual));
        }
        self.send(&inc.from, ty::HS1, &inc.sid, &msg1).await?;

        let socks = ProbeSockets::bind().await?;
        let mine = self.local_candidates(&socks).await?;
        let ct = est.signaling.encrypt(&encode_candidates(&mine))?;
        self.send(&inc.from, ty::CANDS, &inc.sid, &ct).await?;
        let theirs = decode_candidates(
            &est.signaling
                .decrypt(&self.expect(&mut inc.rx, ty::CANDS).await?)?,
        )
        .map_err(|_| WanError::Malformed)?;
        tracing::debug!(?mine, ?theirs, "adaylar");
        let (_, theirs) = split_relay(theirs);

        let key = ProbeKey::new(&est.secret);
        let mut prober = Prober::new(&socks, &key, est.local_index, theirs);
        // Başlatanın seçimi gelene kadar PROBE'lara cevap ver.
        let deadline =
            Instant::now() + self.inner.opts.probe_timeout + self.inner.opts.message_timeout;
        let select = loop {
            tokio::select! {
                alive = prober.step(deadline) => if !alive { return Err(WanError::NoPath) },
                m = inc.rx.recv() => match m {
                    Some((ty::SELECT, ct)) => break est.signaling.decrypt(&ct)?,
                    Some((ty::ABORT, reason)) => {
                        return Err(WanError::Aborted(String::from_utf8_lossy(&reason).into_owned()))
                    }
                    Some(_) => return Err(WanError::Malformed),
                    None => return Err(WanError::Timeout),
                },
            }
        };
        if select.len() < 4 {
            return Err(WanError::Malformed);
        }
        let (cands, start) = select.split_at(select.len() - 4);
        let chosen: Candidate = match decode_candidates(cands)
            .map_err(|_| WanError::Malformed)?
            .as_slice()
        {
            [c] => *c,
            _ => return Err(WanError::Malformed),
        };
        let start_in = u64::from(u32::from_be_bytes(start.try_into().expect("4 bayt")));
        if start_in > 60_000 {
            return Err(WanError::Malformed);
        }
        let epoch_ms = clock.now_ms() + start_in;
        if chosen.kind == CandidateKind::Relay {
            // Başlatan doğrudan yol bulamadı: relay modu. Sunucu adresi bizim kimlik
            // bilgisiyle gelen adrestir (başlatanınki yalnızca işaret).
            if !self.inner.opts.relay {
                return Err(WanError::NoRelay("bu cihazda relay kapalı".into()));
            }
            let relay = self.relay_config().await?;
            tracing::debug!(server = %relay.server, "oturum relay modunda kabul edildi");
            return Ok(Connected {
                established: est,
                peer_ip: relay.server.ip(),
                epoch_ms,
                relay: Some(relay),
            });
        }
        let chosen = chosen.addr;
        // Başlatan bizim `chosen` adayımızdan ACK aldıysa biz de onun o ailedeki PROBE'unu
        // duymuşuzdur (ACK'i biz gönderdik).
        let peer = prober
            .heard_in_family(chosen.is_ipv6())
            .ok_or(WanError::NoPath)?;
        tracing::debug!(%peer, "sunucu üzerinden oturum kabul edildi");
        Ok(Connected {
            established: est,
            peer_ip: peer.ip(),
            epoch_ms,
            relay: None,
        })
    }
}

/// Sunucudan kısa ömürlü TURN kimlik bilgisi alır (relay modu; kurulumda ya da oturum
/// ortasında relay'e yükselirken).
pub async fn fetch_relay_config(
    sig: &SignalClient,
) -> Result<crate::driver::RelayConfig, WanError> {
    let c = sig
        .turn_credentials()
        .await
        .map_err(|e| WanError::NoRelay(e.to_string()))?;
    let server = c
        .urls
        .iter()
        .find_map(|u| parse_turn_url(u))
        .ok_or_else(|| WanError::NoRelay("sunucu UDP TURN adresi bildirmedi".into()))?;
    Ok(crate::driver::RelayConfig {
        server,
        username: c.username,
        password: c.password,
    })
}

/// Karşının adaylarından relay yetenek işaretini ayırır: (relay var mı, PROBE edilecekler).
fn split_relay(c: Vec<Candidate>) -> (bool, Vec<Candidate>) {
    let relay = c.iter().any(|x| x.kind == CandidateKind::Relay);
    (
        relay,
        c.into_iter()
            .filter(|x| x.kind != CandidateKind::Relay)
            .collect(),
    )
}

/// `turn:IP:PORT[?transport=udp]` → adres (yalnızca UDP ve IP; alan adı çözülmez).
fn parse_turn_url(url: &str) -> Option<SocketAddr> {
    let rest = url.strip_prefix("turn:")?;
    let (hostport, query) = match rest.split_once('?') {
        Some((h, q)) => (h, Some(q)),
        None => (rest, None),
    };
    if query.is_some_and(|q| {
        q.split('&')
            .any(|kv| kv.starts_with("transport=") && kv != "transport=udp")
    }) {
        return None;
    }
    hostport.parse().ok().or_else(|| {
        hostport
            .parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, 3478))
    })
}

fn parse(blob: &[u8]) -> Option<(u8, [u8; 8], &[u8])> {
    if blob.len() < 11 || blob[0] != TAG || blob[1] != VERSION {
        return None;
    }
    Some((blob[2], blob[3..11].try_into().ok()?, &blob[11..]))
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("işletim sisteminin rastgele sayı üreteci");
    b
}

/// Oturum boyunca sunucu üzerinden açık kalan şifreli bağ (Faz 3.5). Doğrudan yol yokken
/// (adım 0, acil durum) kontrol mesajlarını (`CANDIDATES`, ileride `EMERGENCY`) taşır.
/// İçerik [`LinkKey`] ile şifrelidir; sunucu göremez. Bırakılınca yönlendirme kaydı silinir.
pub struct SignalLink {
    rv: Rendezvous,
    peer: String,
    sid: [u8; 8],
    rx: mpsc::UnboundedReceiver<Msg>,
    _guard: RouteGuard,
    key: LinkKey,
    local: hop_core::schedule::PeerIndex,
}

impl std::fmt::Debug for SignalLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalLink")
            .field("peer", &self.peer)
            .finish()
    }
}

impl SignalLink {
    /// Kontrol mesajını sunucu üzerinden gönderir.
    pub async fn send(&self, msg: &ControlMsg) -> Result<(), WanError> {
        let plain = msg.encode().map_err(|_| WanError::Malformed)?;
        let sealed = self.key.seal(self.local, &plain, random());
        self.rv.send(&self.peer, ty::LINK, &self.sid, &sealed).await
    }

    /// Sıradaki kontrol mesajı. Doğrulanamayan ya da bozuk mesajlar atlanır; bağ
    /// kapanınca (rendezvous düştü) `None`.
    pub async fn recv(&mut self) -> Option<ControlMsg> {
        loop {
            let (t, body) = self.rx.recv().await?;
            if t != ty::LINK {
                continue; // geç gelen el sıkışma mesajları, ABORT
            }
            let Some(plain) = self.key.open(self.local, &body) else {
                continue;
            };
            if let Ok(m) = ControlMsg::decode(&plain) {
                return Some(m);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_turn_url;

    #[test]
    fn turn_urls() {
        let a = |s: &str| parse_turn_url(s).map(|x| x.to_string());
        assert_eq!(
            a("turn:188.132.198.43:3478?transport=udp").as_deref(),
            Some("188.132.198.43:3478")
        );
        assert_eq!(
            a("turn:188.132.198.43").as_deref(),
            Some("188.132.198.43:3478")
        );
        assert_eq!(
            a("turn:[2001:db8::1]:3478").as_deref(),
            Some("[2001:db8::1]:3478")
        );
        assert_eq!(a("turn:1.2.3.4:3478?transport=tcp"), None);
        assert_eq!(a("turns:1.2.3.4:5349"), None);
        assert_eq!(a("turn:example.com:3478"), None);
    }
}
