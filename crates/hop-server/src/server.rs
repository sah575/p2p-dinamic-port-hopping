//! WSS sunucusu: TLS 1.3 → WebSocket → kimlik doğrulama → komutlar.
//!
//! Bağlantı durumları:
//! 1. `hello { identity }` → sertifika doğrulanır → `challenge { nonce }`
//! 2. `auth { sig }` → imza (sunucu parmak izine bağlı) doğrulanır → `welcome`
//! 3. Kimliği doğrulanmış komutlar (`register`, `lookup`, `friend_request`, …) ve diğer
//!    bağlantılardan gelen bildirimler ([`crate::online`])
//!
//! Kimlik doğrulama süresi içinde bitmezse ya da başarısız olursa bağlantı kapatılır.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use hop_core::identity::PublicIdentity;
use hop_proto::msg::{
    ClientMsg, Envelope, ErrorCode, Friend, PeerInfo, ServerMsg, B64, MAX_PUSH_TOKEN,
};
use hop_proto::{auth, WS_PATH};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

use hop_proto::nickname;

use crate::db::{
    Account, Db, FriendError, PeerEntry, RegisterError, RequestOutcome, SetNicknameError,
};
use crate::online::{Delivery, Event, Online, OnlineGuard};
use crate::turn::TurnConfig;
use hop_proto::msg::MAX_SIGNAL_BYTES;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

/// QR eşleştirme kanıtının en büyük boyu (HMAC-SHA256 = 32 bayt; pay bırakılır).
const MAX_PAIR_PROOF: usize = 64;

/// Sunucu ayarları.
#[derive(Debug, Clone)]
pub struct Options {
    /// Davet kodu olmadan kayıt (açık sunucu). Varsayılan: kapalı.
    pub open_registration: bool,
    /// `hello` + `auth` bu sürede tamamlanmalı.
    pub auth_timeout: Duration,
    /// Bağlantı başına saniyede mesaj (token kovası doluluk hızı) ve kova boyu.
    pub rate_per_sec: f64,
    pub rate_burst: f64,
    /// Bu kadar süre mesaj gelmezse bağlantı kapatılır (istemci 25 sn'de bir ping atar).
    pub idle_timeout: Duration,
    /// Bağlantı başına dakikada `lookup` (nickname taramasını yavaşlatır).
    pub lookups_per_min: f64,
    /// Bağlantı başına saatte `friend_request` (spam'e karşı).
    pub friend_requests_per_hour: f64,
    /// TURN (coturn) ayarlıysa kimlik bilgisi verilir.
    pub turn: Option<TurnConfig>,
    /// İstemcilere `welcome` ile bildirilen STUN adresleri (NAT tespiti).
    pub stun_addrs: Vec<SocketAddr>,
    /// Aynı anda en çok bu kadar bağlantı (fazlası kabul edilmeden kapatılır).
    pub max_connections: usize,
    /// Bir IP'den aynı anda en çok bu kadar bağlantı (yavaş bağlantı / slowloris).
    pub max_conns_per_ip: usize,
    /// TLS ve WebSocket el sıkışmasının her biri bu sürede bitmeli.
    pub handshake_timeout: Duration,
    /// IP başına saatte en çok bu kadar başarısız kimlik doğrulama / geçersiz davet.
    pub auth_failures_per_hour: f64,
    /// FCM ile uyandırma (Faz 6.6); yoksa `wake` → `unavailable`.
    pub push: Option<std::sync::Arc<crate::push::Fcm>>,
    /// Aynı kişiyi en sık bu aralıkla uyandırma (gönderen → alıcı çifti başına).
    pub wake_interval: Duration,
    /// Bir hesabın saatte en çok uyandırma isteği (bütün alıcılar).
    pub wakes_per_hour: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            open_registration: false,
            auth_timeout: Duration::from_secs(10),
            rate_per_sec: 20.0,
            rate_burst: 40.0,
            idle_timeout: Duration::from_secs(90),
            lookups_per_min: 30.0,
            friend_requests_per_hour: 20.0,
            turn: None,
            stun_addrs: Vec::new(),
            max_connections: 2_000,
            max_conns_per_ip: 32,
            handshake_timeout: Duration::from_secs(5),
            auth_failures_per_hour: 20.0,
            push: None,
            wake_interval: Duration::from_secs(30),
            wakes_per_hour: 60.0,
        }
    }
}

/// Anahtar başına token kovaları (hesap ya da IP). Bağlantıdan bağımsızdır: yeniden
/// bağlanmak sınırı sıfırlamaz. Bellek sınırlı: tablo dolunca dolu (boşta) kovalar atılır;
/// yine de yer yoksa yeni anahtar reddedilir (sıfırlamak saldırgana yarardı).
struct KeyedLimits<K> {
    map: HashMap<K, RateLimiter>,
    rate: f64,
    burst: f64,
    cap: usize,
}

impl<K: Eq + Hash + Clone> KeyedLimits<K> {
    fn new(rate: f64, burst: f64, cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            rate,
            burst,
            cap,
        }
    }

    /// Hiç kova kalmadı mı (tüketmeden bakar)?
    fn exhausted(&mut self, key: &K) -> bool {
        self.map.get_mut(key).is_some_and(|l| {
            l.refill();
            l.tokens < 1.0
        })
    }

    fn allow(&mut self, key: &K) -> bool {
        if !self.map.contains_key(key) && self.map.len() >= self.cap {
            self.map.retain(|_, l| !l.is_full());
            if self.map.len() >= self.cap {
                return false;
            }
        }
        self.map
            .entry(key.clone())
            .or_insert_with(|| RateLimiter::new(self.rate, self.burst))
            .allow()
    }
}

/// Bağlantı sayacı: genel izin + IP başına sayı; düşünce ikisi de bırakılır.
struct ConnSlot {
    _permit: OwnedSemaphorePermit,
    ip: IpAddr,
    server: Arc<Server>,
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut m = self.server.per_ip.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.ip);
            }
        }
    }
}

pub struct Server {
    pub db: Db,
    /// TLS sertifikasının parmak izi; kimlik doğrulama imzası buna bağlıdır.
    pub fingerprint: [u8; 32],
    pub tls: TlsAcceptor,
    pub opts: Options,
    pub online: Online,
    slots: Arc<Semaphore>,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    /// Hesap başına arama ve arkadaşlık isteği sınırları (yeniden bağlanınca sıfırlanmaz).
    lookups: Mutex<KeyedLimits<String>>,
    requests: Mutex<KeyedLimits<String>>,
    /// IP başına başarısız kimlik doğrulama / geçersiz davet.
    auth_failures: Mutex<KeyedLimits<IpAddr>>,
    /// Uyandırma: çift başına (`gönderen>alıcı`) ve gönderen başına.
    wake_pairs: Mutex<KeyedLimits<String>>,
    wake_senders: Mutex<KeyedLimits<String>>,
}

/// Anahtarlı sınır tablolarının en büyük boyu.
const MAX_LIMIT_KEYS: usize = 100_000;

impl Server {
    pub fn new(db: Db, fingerprint: [u8; 32], tls: TlsAcceptor, opts: Options) -> Self {
        let per_min = opts.lookups_per_min;
        let per_hour = opts.friend_requests_per_hour;
        let fails = opts.auth_failures_per_hour;
        Self {
            db,
            fingerprint,
            tls,
            slots: Arc::new(Semaphore::new(opts.max_connections)),
            per_ip: Mutex::new(HashMap::new()),
            lookups: Mutex::new(KeyedLimits::new(per_min / 60.0, per_min, MAX_LIMIT_KEYS)),
            requests: Mutex::new(KeyedLimits::new(
                per_hour / 3600.0,
                per_hour,
                MAX_LIMIT_KEYS,
            )),
            auth_failures: Mutex::new(KeyedLimits::new(fails / 3600.0, fails, MAX_LIMIT_KEYS)),
            wake_pairs: Mutex::new(KeyedLimits::new(
                1.0 / opts.wake_interval.as_secs_f64().max(1.0),
                1.0,
                MAX_LIMIT_KEYS,
            )),
            wake_senders: Mutex::new(KeyedLimits::new(
                opts.wakes_per_hour / 3600.0,
                opts.wakes_per_hour,
                MAX_LIMIT_KEYS,
            )),
            opts,
            online: Online::default(),
        }
    }

    fn take_slot(self: &Arc<Self>, ip: IpAddr) -> Option<ConnSlot> {
        let permit = self.slots.clone().try_acquire_owned().ok()?;
        let mut m = self.per_ip.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(ip).or_insert(0);
        if *n >= self.opts.max_conns_per_ip {
            return None;
        }
        *n += 1;
        Some(ConnSlot {
            _permit: permit,
            ip,
            server: self.clone(),
        })
    }

    fn limit(m: &Mutex<KeyedLimits<String>>, key: &str) -> bool {
        m.lock()
            .unwrap_or_else(|e| e.into_inner())
            .allow(&key.to_string())
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Bağlantıları kabul eder (iptal edilene kadar).
pub async fn serve(listener: TcpListener, server: Arc<Server>) {
    let mut backoff = Duration::from_millis(10);
    loop {
        match listener.accept().await {
            Ok((tcp, addr)) => {
                backoff = Duration::from_millis(10);
                // Genel ve IP başına tavan: aşılırsa hiçbir iş yapılmadan kapatılır.
                let Some(slot) = server.take_slot(addr.ip()) else {
                    tracing::debug!(%addr, "bağlantı tavanı: reddedildi");
                    drop(tcp);
                    continue;
                };
                let server = server.clone();
                tokio::spawn(async move {
                    let _slot = slot;
                    if let Err(e) = handle(tcp, addr, server).await {
                        tracing::debug!(%addr, "bağlantı bitti: {e}");
                    }
                });
            }
            Err(e) => {
                // Ör. dosya tanıtıcısı tükendi: üstel bekleme (en çok 1 sn).
                tracing::warn!("accept hatası: {e}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(1));
            }
        }
    }
}

fn ws_config() -> WebSocketConfig {
    hop_proto::client::ws_config()
}

async fn handle(tcp: TcpStream, addr: SocketAddr, server: Arc<Server>) -> anyhow::Result<()> {
    tcp.set_nodelay(true)?;
    let tls = tokio::time::timeout(server.opts.handshake_timeout, server.tls.accept(tcp)).await??;
    // İmza tungstenite `Callback` trait'inden geliyor; büyük `Err` tipi bizim seçimimiz değil.
    #[allow(clippy::result_large_err)]
    let check_path = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().path() == WS_PATH {
            Ok(resp)
        } else {
            let mut r = ErrorResponse::new(None);
            *r.status_mut() = StatusCode::NOT_FOUND;
            Err(r)
        }
    };
    let ws = tokio::time::timeout(
        server.opts.handshake_timeout,
        tokio_tungstenite::accept_hdr_async_with_config(tls, check_path, Some(ws_config())),
    )
    .await??;
    tracing::debug!(%addr, "WebSocket açıldı");
    Conn::new(server, addr.ip()).run(ws).await
}

/// Token kovası.
struct RateLimiter {
    tokens: f64,
    last: Instant,
    rate: f64,
    burst: f64,
}

impl RateLimiter {
    fn new(rate: f64, burst: f64) -> Self {
        Self {
            tokens: burst,
            last: Instant::now(),
            rate,
            burst,
        }
    }

    fn refill(&mut self) {
        let now = Instant::now();
        self.tokens =
            (self.tokens + now.duration_since(self.last).as_secs_f64() * self.rate).min(self.burst);
        self.last = now;
    }

    /// Kova dolu (bir süredir kullanılmıyor): tablodan atılabilir.
    fn is_full(&mut self) -> bool {
        self.refill();
        self.tokens >= self.burst
    }

    fn allow(&mut self) -> bool {
        self.refill();
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

enum State {
    AwaitHello,
    AwaitAuth {
        identity: PublicIdentity,
        nonce: [u8; 32],
    },
    Authenticated {
        peer_id: String,
        identity: PublicIdentity,
        registered: bool,
    },
}

/// Bir istemci bağlantısı.
struct Conn {
    server: Arc<Server>,
    ip: IpAddr,
    state: State,
    limiter: RateLimiter,
    /// Kimlik doğrulandıktan sonra: bildirim kanalı ve çevrimiçi kaydı.
    events: Option<mpsc::Receiver<Event>>,
    _online: Option<OnlineGuard>,
}

async fn next_event(rx: &mut Option<mpsc::Receiver<Event>>) -> Option<Event> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Bir mesajı işledikten sonra ne yapılacağı.
enum Next {
    Continue,
    Close,
}

impl Conn {
    fn new(server: Arc<Server>, ip: IpAddr) -> Self {
        let limiter = RateLimiter::new(server.opts.rate_per_sec, server.opts.rate_burst);
        Self {
            server,
            ip,
            state: State::AwaitHello,
            limiter,
            events: None,
            _online: None,
        }
    }

    async fn run<S>(mut self, mut ws: tokio_tungstenite::WebSocketStream<S>) -> anyhow::Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let auth_deadline = tokio::time::Instant::now() + self.server.opts.auth_timeout;
        let mut idle_deadline = auth_deadline;
        loop {
            let deadline = if self.events.is_some() {
                idle_deadline
            } else {
                auth_deadline
            };
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    let _ =
                        send(&mut ws, None, error(ErrorCode::Unauthorized, "zaman aşımı")).await;
                    break;
                }
                ev = next_event(&mut self.events) => match ev {
                    Some(Event::Msg(m)) => send(&mut ws, None, m).await?,
                    Some(Event::Kick) | None => {
                        let _ = send(
                            &mut ws,
                            None,
                            error(ErrorCode::SessionReplaced, "hesaba başka bir bağlantıdan girildi"),
                        )
                        .await;
                        break;
                    }
                },
                msg = ws.next() => {
                    let Some(msg) = msg else { break };
                    idle_deadline = tokio::time::Instant::now() + self.server.opts.idle_timeout;
                    if let Next::Close = self.on_message(msg?, &mut ws).await? {
                        break;
                    }
                }
            }
        }
        let _ = ws.close(None).await;
        Ok(())
    }

    async fn on_message<S>(
        &mut self,
        msg: Message,
        ws: &mut tokio_tungstenite::WebSocketStream<S>,
    ) -> anyhow::Result<Next>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let text = match msg {
            Message::Text(t) => t,
            Message::Ping(_) | Message::Pong(_) => return Ok(Next::Continue),
            Message::Close(_) => return Ok(Next::Close),
            // İkili çerçeve protokolde yok: cevap üretmeden (sınırsız cevap üretilemesin)
            // bağlantı kapatılır.
            Message::Binary(_) | Message::Frame(_) => {
                let _ = send(
                    ws,
                    None,
                    error(ErrorCode::BadRequest, "metin mesajı bekleniyor"),
                )
                .await;
                return Ok(Next::Close);
            }
        };
        if !self.limiter.allow() {
            let _ = send(ws, None, error(ErrorCode::RateLimited, "çok fazla mesaj")).await;
            return Ok(Next::Close);
        }
        let env: Envelope<ClientMsg> = match serde_json::from_str(&text) {
            Ok(e) => e,
            Err(_) => {
                send(
                    ws,
                    None,
                    error(ErrorCode::BadRequest, "mesaj ayrıştırılamadı"),
                )
                .await?;
                return Ok(Next::Continue);
            }
        };
        let (replies, next) = self.handle(env.body);
        // Kimlik yeni doğrulandıysa bildirim almak için kaydol.
        if self.events.is_none() {
            if let State::Authenticated { peer_id, .. } = &self.state {
                let (guard, rx) = Online::register(&self.server, peer_id);
                self._online = Some(guard);
                self.events = Some(rx);
            }
        }
        for r in replies {
            send(ws, env.id, r).await?;
        }
        Ok(next)
    }

    /// Bu hesabın başkalarına gösterilen bilgisi.
    fn me(&self, since: i64) -> Result<PeerInfo, crate::db::DbError> {
        let State::Authenticated {
            peer_id, identity, ..
        } = &self.state
        else {
            unreachable!("yalnızca kimliği doğrulanmış bağlantıda çağrılır");
        };
        let nickname = self.server.db.account(peer_id)?.and_then(|a| a.nickname);
        Ok(PeerInfo {
            peer_id: peer_id.clone(),
            nickname,
            identity: B64(identity.encode()),
            since,
        })
    }

    /// Çevrimdışı arkadaşı uyandırır (Faz 6.6). Gönderim arka planda; cevap hemen döner.
    fn wake(&self, from: &str, to: &str) -> (Vec<ServerMsg>, Next) {
        let status = |s: &str| {
            reply(ServerMsg::Woken {
                status: s.to_string(),
            })
        };
        match self.server.db.are_friends(from, to) {
            Ok(true) => {}
            Ok(false) => {
                return reply(error(
                    ErrorCode::NotFriends,
                    "yalnızca arkadaşlar uyandırılabilir",
                ))
            }
            Err(e) => return internal(e),
        }
        if self.server.online.is_online(to) {
            return status("online");
        }
        let Some(fcm) = self.server.opts.push.clone() else {
            return status("unavailable");
        };
        let token = match self.server.db.push_token(to) {
            Ok(Some((_, t))) => t,
            Ok(None) => return status("no_token"),
            Err(e) => return internal(e),
        };
        if !Server::limit(&self.server.wake_pairs, &format!("{from}>{to}"))
            || !Server::limit(&self.server.wake_senders, from)
        {
            return status("rate_limited");
        }
        let (server, to) = (self.server.clone(), to.to_string());
        tokio::spawn(async move {
            match fcm.wake(&token).await {
                Ok(()) => tracing::debug!(%to, "uyandırma gönderildi"),
                Err(crate::push::PushError::Unregistered) => {
                    tracing::info!(%to, "push jetonu geçersiz; silindi");
                    let _ = server.db.drop_push_token(&to, &token);
                }
                Err(e) => tracing::warn!(%to, "uyandırma gönderilemedi: {e}"),
            }
        });
        status("sent")
    }

    /// Başarısız deneme sayılır; IP sınırı aşıldıysa `false`.
    fn note_failure(&self) -> bool {
        self.server
            .auth_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .allow(&self.ip)
    }

    /// Kimlik doğrulama başarısız: IP ile günlüğe yazılır (`hop-auth-fail`, fail2ban
    /// süzgeci için) ve bağlantı kapatılır.
    fn auth_failed(&self, why: &str) -> (Vec<ServerMsg>, Next) {
        tracing::warn!(ip = %self.ip, "hop-auth-fail: {why}");
        self.note_failure();
        close(ErrorCode::Unauthorized, why)
    }

    fn handle(&mut self, msg: ClientMsg) -> (Vec<ServerMsg>, Next) {
        match (&self.state, msg) {
            (State::AwaitHello, ClientMsg::Hello { identity }) => {
                // Çok sayıda başarısız denemesi olan IP bir süre giriş yapamaz.
                if self
                    .server
                    .auth_failures
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .exhausted(&self.ip)
                {
                    return close(
                        ErrorCode::RateLimited,
                        "çok fazla hatalı deneme; sonra dene",
                    );
                }
                let Ok(identity) = PublicIdentity::decode(&identity.0) else {
                    return self.auth_failed("kimlik çözülemedi");
                };
                if identity.verify().is_err() {
                    return self.auth_failed("kimlik sertifikası geçersiz");
                }
                let mut nonce = [0u8; 32];
                getrandom::fill(&mut nonce).expect("işletim sisteminin rastgele sayı üreteci");
                self.state = State::AwaitAuth { identity, nonce };
                (
                    vec![ServerMsg::Challenge {
                        nonce: B64(nonce.to_vec()),
                    }],
                    Next::Continue,
                )
            }
            (State::AwaitAuth { identity, nonce }, ClientMsg::Auth { sig }) => {
                if !auth::verify(&identity.sign_pub, &self.server.fingerprint, nonce, &sig.0) {
                    return self.auth_failed("imza doğrulanamadı");
                }
                let identity = identity.clone();
                let peer_id = identity.peer_id().to_string();
                let account = match self.server.db.account(&peer_id) {
                    Ok(a) => a,
                    Err(e) => return internal(e),
                };
                if account.is_some() {
                    if let Err(e) = self.server.db.touch(&peer_id, now()) {
                        return internal(e);
                    }
                }
                tracing::info!(%peer_id, registered = account.is_some(), "kimlik doğrulandı");
                self.state = State::Authenticated {
                    peer_id: peer_id.clone(),
                    identity,
                    registered: account.is_some(),
                };
                (
                    vec![ServerMsg::Welcome {
                        peer_id,
                        registered: account.is_some(),
                        nickname: account.and_then(|a| a.nickname),
                        stun: self
                            .server
                            .opts
                            .stun_addrs
                            .iter()
                            .map(|a| a.to_string())
                            .collect(),
                    }],
                    Next::Continue,
                )
            }
            (
                State::Authenticated {
                    registered: true, ..
                },
                ClientMsg::Register { .. },
            ) => {
                // Hesap varken davet kodu sorulmaz: doğru cevap "zaten var"dır.
                reply(error(ErrorCode::AlreadyRegistered, "hesap zaten var"))
            }
            (
                State::Authenticated {
                    peer_id, identity, ..
                },
                ClientMsg::Register { invite, nickname },
            ) => {
                let invite = match (self.server.opts.open_registration, invite) {
                    (true, i) => i,
                    (false, Some(i)) => Some(i),
                    (false, None) => {
                        return reply(error(
                            ErrorCode::InvalidInvite,
                            "bu sunucuda kayıt için davet kodu gerekli",
                        ))
                    }
                };
                let nickname = match nickname.as_deref().map(nickname::normalize) {
                    None => None,
                    Some(Ok(n)) => Some(n),
                    Some(Err(e)) => {
                        return reply(error(ErrorCode::InvalidNickname, &e.to_string()))
                    }
                };
                let peer_id = peer_id.clone();
                // Açık kayıtta da verilmiş bir kod doğrulanır; yanlış kod reddedilir.
                match self.server.db.register(
                    &peer_id,
                    &identity.encode(),
                    invite.as_deref(),
                    nickname.as_deref(),
                    now(),
                ) {
                    Ok(Ok(())) => {
                        tracing::info!(%peer_id, ?nickname, "hesap açıldı");
                        if let State::Authenticated { registered, .. } = &mut self.state {
                            *registered = true;
                        }
                        reply(ServerMsg::Registered { peer_id, nickname })
                    }
                    Ok(Err(RegisterError::AlreadyRegistered)) => {
                        reply(error(ErrorCode::AlreadyRegistered, "hesap zaten var"))
                    }
                    Ok(Err(RegisterError::InvalidInvite)) => {
                        tracing::warn!(ip = %self.ip, "hop-auth-fail: geçersiz davet kodu");
                        if !self.note_failure() {
                            return close(ErrorCode::RateLimited, "çok fazla hatalı deneme");
                        }
                        reply(error(
                            ErrorCode::InvalidInvite,
                            "davet kodu geçersiz, kullanılmış ya da süresi dolmuş",
                        ))
                    }
                    Ok(Err(RegisterError::NicknameTaken)) => {
                        reply(error(ErrorCode::NicknameTaken, "bu nickname alınmış"))
                    }
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { .. }, ClientMsg::Ping) => reply(ServerMsg::Pong),
            (State::Authenticated { peer_id, .. }, ClientMsg::DeleteAccount) => {
                let peer_id = peer_id.clone();
                self.delete_account(&peer_id)
            }
            (
                State::Authenticated {
                    registered: false, ..
                },
                ClientMsg::SetNickname { .. }
                | ClientMsg::Lookup { .. }
                | ClientMsg::FriendRequest { .. }
                | ClientMsg::Requests
                | ClientMsg::Respond { .. }
                | ClientMsg::Friends
                | ClientMsg::Signal { .. }
                | ClientMsg::TurnCredentials
                | ClientMsg::SetPushToken { .. }
                | ClientMsg::Wake { .. },
            ) => reply(error(ErrorCode::NotRegistered, "önce hesap açılmalı")),
            (State::Authenticated { peer_id, .. }, ClientMsg::SetPushToken { platform, token }) => {
                if platform.len() > 16
                    || token
                        .as_ref()
                        .is_some_and(|t| t.is_empty() || t.len() > MAX_PUSH_TOKEN)
                {
                    return reply(error(ErrorCode::BadRequest, "geçersiz push jetonu"));
                }
                match self
                    .server
                    .db
                    .set_push_token(peer_id, &platform, token.as_deref(), now())
                {
                    Ok(()) => reply(ServerMsg::Ok),
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::Wake { to }) => {
                let from = peer_id.clone();
                self.wake(&from, &to)
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::FriendRequest { to, proof }) => {
                if !Server::limit(&self.server.requests, peer_id) {
                    return close(ErrorCode::RateLimited, "çok fazla arkadaşlık isteği");
                }
                if proof.as_ref().is_some_and(|p| p.0.len() > MAX_PAIR_PROOF) {
                    return reply(error(ErrorCode::BadRequest, "eşleştirme kanıtı çok uzun"));
                }
                let me = peer_id.clone();
                let t = now();
                match self.server.db.friend_request(&me, &to, t) {
                    Ok(Ok(RequestOutcome::Pending)) => {
                        match self.me(t) {
                            Ok(info) => {
                                self.server
                                    .online
                                    .deliver(&to, ServerMsg::FriendRequestIn { from: info, proof });
                            }
                            Err(e) => return internal(e),
                        }
                        reply(ServerMsg::RequestSent { to })
                    }
                    Ok(Ok(RequestOutcome::Accepted)) => self.friendship_made(&to, t),
                    Ok(Err(e)) => reply(friend_error(e)),
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::Requests) => {
                match self.server.db.pending_requests(peer_id) {
                    Ok((incoming, outgoing)) => reply(ServerMsg::RequestsList {
                        incoming: incoming.into_iter().map(peer_info).collect(),
                        outgoing: outgoing.into_iter().map(peer_info).collect(),
                    }),
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::Respond { from, accept }) => {
                let me = peer_id.clone();
                let t = now();
                match self.server.db.respond(&me, &from, accept, t) {
                    Ok(Ok(())) if accept => self.friendship_made(&from, t),
                    Ok(Ok(())) => reply(ServerMsg::Ok),
                    Ok(Err(e)) => reply(friend_error(e)),
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::Signal { to, blob }) => {
                if blob.0.len() > MAX_SIGNAL_BYTES {
                    return reply(error(ErrorCode::BadRequest, "sinyal en fazla 4 KiB"));
                }
                match self.server.db.are_friends(peer_id, &to) {
                    Ok(true) => {}
                    Ok(false) => {
                        return reply(error(
                            ErrorCode::NotFriends,
                            "sinyal yalnızca arkadaşlara gönderilebilir",
                        ))
                    }
                    Err(e) => return internal(e),
                }
                let msg = ServerMsg::SignalIn {
                    from: peer_id.clone(),
                    blob,
                };
                match self.server.online.deliver(&to, msg) {
                    Delivery::Delivered => reply(ServerMsg::Ok),
                    Delivery::Offline => {
                        reply(error(ErrorCode::PeerOffline, "alıcı çevrimiçi değil"))
                    }
                    Delivery::Full => {
                        reply(error(ErrorCode::PeerBusy, "alıcı meşgul, tekrar dene"))
                    }
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::TurnCredentials) => {
                let Some(turn) = &self.server.opts.turn else {
                    return reply(error(ErrorCode::Unavailable, "bu sunucuda TURN yok"));
                };
                // Relay bant genişliği yabancılara açılmaz: en az bir arkadaş gerekir.
                match self.server.db.friends(peer_id) {
                    Ok(f) if !f.is_empty() => {}
                    Ok(_) => {
                        return reply(error(
                            ErrorCode::NotFriends,
                            "TURN için en az bir arkadaş gerekli",
                        ))
                    }
                    Err(e) => return internal(e),
                }
                let (username, password) =
                    crate::turn::credentials(&turn.secret, peer_id, now(), turn.ttl);
                reply(ServerMsg::TurnCredentials {
                    username,
                    password,
                    ttl: turn.ttl.as_secs(),
                    urls: turn.urls.clone(),
                })
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::Friends) => {
                match self.server.db.friends(peer_id) {
                    Ok(list) => reply(ServerMsg::FriendsList {
                        friends: list
                            .into_iter()
                            .map(|e| Friend {
                                online: self.server.online.is_online(&e.peer_id),
                                info: peer_info(e),
                            })
                            .collect(),
                    }),
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::SetNickname { nickname }) => {
                let nickname = match nickname::normalize(&nickname) {
                    Ok(n) => n,
                    Err(e) => return reply(error(ErrorCode::InvalidNickname, &e.to_string())),
                };
                match self.server.db.set_nickname(peer_id, &nickname, now()) {
                    Ok(Ok(())) => {
                        tracing::info!(%peer_id, %nickname, "nickname atandı");
                        reply(ServerMsg::NicknameSet { nickname })
                    }
                    Ok(Err(SetNicknameError::NicknameTaken)) => {
                        reply(error(ErrorCode::NicknameTaken, "bu nickname alınmış"))
                    }
                    Ok(Err(SetNicknameError::NotRegistered)) => {
                        reply(error(ErrorCode::NotRegistered, "önce hesap açılmalı"))
                    }
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { peer_id, .. }, ClientMsg::Lookup { nickname }) => {
                if !Server::limit(&self.server.lookups, peer_id) {
                    return close(ErrorCode::RateLimited, "çok fazla arama");
                }
                let nickname = match nickname::normalize(&nickname) {
                    Ok(n) => n,
                    Err(e) => return reply(error(ErrorCode::InvalidNickname, &e.to_string())),
                };
                match self.server.db.find_by_nickname(&nickname) {
                    Ok(Some(a)) => reply(ServerMsg::Found {
                        nickname,
                        peer_id: a.peer_id,
                        identity: B64(a.identity),
                    }),
                    Ok(None) => reply(error(ErrorCode::NotFound, "bu nickname ile kimse yok")),
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { .. }, _) => {
                reply(error(ErrorCode::BadRequest, "bu durumda geçersiz mesaj"))
            }
            // Kimlik doğrulanmadan başka mesaj: bağlantı kapatılır.
            _ => close(ErrorCode::Unauthorized, "önce kimlik doğrulaması gerekli"),
        }
    }
}

fn error(code: ErrorCode, msg: &str) -> ServerMsg {
    ServerMsg::Error {
        code,
        msg: msg.into(),
    }
}

impl Conn {
    /// Hesabı siler (`delete_account`), çevrimiçi eski arkadaşlara `presence {online:false}`
    /// gönderir ve bağlantıyı kapatır. Arkadaşlık satırları silindiği için bağlantı kapanınca
    /// ([`OnlineGuard`]) ikinci bir bildirim gitmez; ayrı bir "arkadaş silindi" mesajı yok:
    /// istemciler sonraki `friends` listesinde hesabı görmez, `signal` `not_friends` döner.
    /// Hesap yoksa da (önceki deneme başarılı olup cevap kaybolduysa) `account_deleted`.
    fn delete_account(&mut self, peer_id: &str) -> (Vec<ServerMsg>, Next) {
        match self.server.db.delete_account(peer_id, now()) {
            Ok(Some(d)) => {
                tracing::info!(
                    %peer_id,
                    nickname = ?d.nickname,
                    friends = d.friends.len(),
                    requests = d.requests,
                    "hesap silindi"
                );
                for f in &d.friends {
                    self.server.online.deliver(
                        f,
                        ServerMsg::Presence {
                            peer_id: peer_id.to_string(),
                            online: false,
                        },
                    );
                }
            }
            Ok(None) => tracing::info!(%peer_id, "silinecek hesap yok"),
            Err(e) => return internal(e),
        }
        if let State::Authenticated { registered, .. } = &mut self.state {
            *registered = false;
        }
        (vec![ServerMsg::AccountDeleted], Next::Close)
    }

    /// Arkadaşlık kuruldu: karşı tarafa bildirim, bu bağlantıya karşı tarafın bilgisi.
    fn friendship_made(&self, other: &str, since: i64) -> (Vec<ServerMsg>, Next) {
        let other_acc: Account = match self.server.db.account(other) {
            Ok(Some(a)) => a,
            Ok(None) => return internal("arkadaş hesabı bulunamadı"),
            Err(e) => return internal(e),
        };
        match self.me(since) {
            Ok(me) => {
                self.server.online.deliver(
                    other,
                    ServerMsg::FriendAdded {
                        friend: Friend {
                            info: me,
                            online: true,
                        },
                    },
                );
            }
            Err(e) => return internal(e),
        }
        tracing::info!(peer = %other, "arkadaşlık kuruldu");
        reply(ServerMsg::FriendAdded {
            friend: Friend {
                online: self.server.online.is_online(&other_acc.peer_id),
                info: PeerInfo {
                    peer_id: other_acc.peer_id,
                    nickname: other_acc.nickname,
                    identity: B64(other_acc.identity),
                    since,
                },
            },
        })
    }
}

fn peer_info(e: PeerEntry) -> PeerInfo {
    PeerInfo {
        peer_id: e.peer_id,
        nickname: e.nickname,
        identity: B64(e.identity),
        since: e.since,
    }
}

fn friend_error(e: FriendError) -> ServerMsg {
    let code = match e {
        FriendError::NotFound | FriendError::NoSuchRequest => ErrorCode::NotFound,
        FriendError::SelfRequest => ErrorCode::BadRequest,
        FriendError::AlreadyFriends => ErrorCode::AlreadyFriends,
        FriendError::TooManyPending => ErrorCode::TooManyPending,
    };
    error(code, &e.to_string())
}

fn reply(msg: ServerMsg) -> (Vec<ServerMsg>, Next) {
    (vec![msg], Next::Continue)
}

fn close(code: ErrorCode, msg: &str) -> (Vec<ServerMsg>, Next) {
    (vec![error(code, msg)], Next::Close)
}

fn internal(e: impl std::fmt::Display) -> (Vec<ServerMsg>, Next) {
    tracing::error!("iç hata: {e}");
    close(ErrorCode::Internal, "sunucu hatası")
}

async fn send<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    id: Option<u64>,
    msg: ServerMsg,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let text = serde_json::to_string(&Envelope::new(id, msg))?;
    ws.send(Message::Text(text)).await?;
    Ok(())
}
