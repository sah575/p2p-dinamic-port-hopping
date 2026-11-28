//! Rendezvous / sinyal sunucusu istemcisi (`docs/FAZ2-PLAN.md` §6, §8).
//!
//! Tek bir arka plan görevi bağlantıyı yönetir:
//! - TLS 1.3, sunucu sertifikası SHA-256 parmak iziyle **sabitlenir** (CA yok)
//! - `hello` → `challenge` → `auth` (imza sunucu parmak izine bağlı)
//! - istekler `id` ile eşleştirilir; `id`'siz mesajlar [`Event`] olarak uygulamaya akar
//! - `ping_interval`'da bir `ping`; cevap gelmezse bağlantı kopmuş sayılır
//! - kopunca artan bekleme (`backoff_min` → `backoff_max`, rastgele dağıtılmış) ile yeniden
//!   bağlanır ve yeniden kimlik doğrular; her bağlantıda [`Event::Connected`] gelir
//!   (uygulama arkadaş/istek listesini o an yeniden almalı, arada bildirim kaçmış olabilir)
//!
//! Kalıcı durma: hesaba başka bir bağlantıdan girildi (`session_replaced`; iki cihazın
//! birbirini sürekli düşürmemesi için yeniden bağlanılmaz), kimlik reddedildi ya da
//! [`SignalClient::shutdown`] / tüm tutamaçlar bırakıldı.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use hop_core::identity::{Identity, PublicIdentity};
use hop_proto::auth;
use hop_proto::client::{connect, ClientStream};
use hop_proto::msg::{ClientMsg, Envelope, ErrorCode, Friend, PeerInfo, ServerMsg, B64};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

/// İstemci ayarları.
#[derive(Debug, Clone)]
pub struct SignalConfig {
    /// `host:port`, ör. `188.132.198.43:443`.
    pub addr: String,
    /// Sunucu sertifikasının SHA-256 parmak izi.
    pub pin: [u8; 32],
    pub ping_interval: Duration,
    /// Bir isteğin (ve `ping`'in) cevabı en fazla bu kadar beklenir.
    pub request_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
}

impl SignalConfig {
    pub fn new(addr: impl Into<String>, pin: [u8; 32]) -> Self {
        Self {
            addr: addr.into(),
            pin,
            ping_interval: Duration::from_secs(25),
            request_timeout: Duration::from_secs(10),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
        }
    }
}

/// Bağlantı durumu ([`SignalClient::state`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connecting {
        attempt: u32,
    },
    Connected {
        peer_id: String,
        registered: bool,
        nickname: Option<String>,
        /// Sunucunun bildirdiği STUN adresleri (çözülemeyenler atlanır).
        stun: Vec<SocketAddr>,
    },
    /// Bağlantı yok; `retry_in` sonra yeniden denenecek.
    Waiting {
        retry_in: Duration,
        last_error: String,
    },
    Stopped(StopReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Hesaba başka bir bağlantıdan girildi.
    Replaced,
    /// Sunucu kimliği reddetti.
    Unauthorized(String),
    Shutdown,
}

/// Sunucudan gelen olaylar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// (Yeniden) bağlandı ve kimlik doğrulandı.
    Connected {
        registered: bool,
        nickname: Option<String>,
    },
    Disconnected {
        error: String,
    },
    FriendRequestIn(PeerInfo),
    /// QR eşleştirme kanıtıyla gelen arkadaşlık isteği (Faz 4.4; kanıtı uygulama doğrular).
    PairRequest {
        from: PeerInfo,
        proof: Vec<u8>,
    },
    FriendAdded(Friend),
    Presence {
        peer_id: String,
        online: bool,
    },
    SignalIn {
        from: String,
        blob: Vec<u8>,
    },
    Stopped(StopReason),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignalError {
    #[error("sunucuya bağlı değil")]
    NotConnected,
    #[error("bağlantı koptu")]
    ConnectionLost,
    #[error("sunucu zamanında cevap vermedi")]
    Timeout,
    #[error("istemci durdu: {0:?}")]
    Stopped(StopReason),
    #[error("sunucu hatası ({code:?}): {msg}")]
    Server { code: ErrorCode, msg: String },
    /// Sunucunun verdiği veri doğrulanamadı (ör. kimlik `peer_id` ile uyuşmuyor).
    #[error("sunucu cevabı geçersiz: {0}")]
    Invalid(String),
}

impl SignalError {
    /// Sunucu hata kodu (varsa).
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::Server { code, .. } => Some(*code),
            _ => None,
        }
    }
}

/// `lookup` sonucu; kimlik doğrulanmış ve `peer_id` ondan türetilmiş.
#[derive(Debug, Clone)]
pub struct Found {
    pub nickname: String,
    pub peer_id: String,
    pub identity: PublicIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestResult {
    /// İstek gönderildi, karşı tarafın kabulü bekleniyor.
    Sent,
    /// Karşı taraf da istek göndermişti: artık arkadaşsınız.
    Added(Friend),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnCredentials {
    pub username: String,
    pub password: String,
    pub ttl: Duration,
    pub urls: Vec<String>,
}

/// Sunucunun verdiği bir kimliği doğrular: sertifika geçerli ve `peer_id` ondan türüyor.
/// Sunucuya güvenilmez; kimlik değişimi tespiti (TOFU) bunun üstüne kurulur (2.8).
pub fn verify_peer(peer_id: &str, identity: &[u8]) -> Result<PublicIdentity, SignalError> {
    let pi = PublicIdentity::decode(identity)
        .map_err(|e| SignalError::Invalid(format!("kimlik çözülemedi: {e:?}")))?;
    pi.verify()
        .map_err(|e| SignalError::Invalid(format!("kimlik sertifikası geçersiz: {e:?}")))?;
    if pi.peer_id().to_string() != peer_id {
        return Err(SignalError::Invalid(format!(
            "kimlik {peer_id} ile uyuşmuyor"
        )));
    }
    Ok(pi)
}

enum Cmd {
    Request {
        msg: ClientMsg,
        reply: oneshot::Sender<Result<ServerMsg, SignalError>>,
    },
    /// Bağlantıyı sına: ping, `timeout` içinde cevap yoksa bağlantı kopmuş sayılır ve hemen
    /// yeniden bağlanılır.
    Check(Duration),
    Shutdown,
}

/// Sinyal sunucusu istemcisi. Klonlanabilir; son tutamaç bırakılınca bağlantı kapanır.
#[derive(Clone)]
pub struct SignalClient {
    cmd: mpsc::Sender<Cmd>,
    state: watch::Receiver<ConnState>,
    request_timeout: Duration,
}

impl SignalClient {
    /// Arka plan görevini başlatır (bir tokio çalışma zamanı içinde çağrılmalı).
    pub fn start(
        cfg: SignalConfig,
        identity: Arc<Identity>,
    ) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (state_tx, state_rx) = watch::channel(ConnState::Connecting { attempt: 1 });
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let request_timeout = cfg.request_timeout;
        tokio::spawn(
            Actor {
                cfg,
                identity,
                cmds: cmd_rx,
                state: state_tx,
                events: ev_tx,
            }
            .run(),
        );
        (
            Self {
                cmd: cmd_tx,
                state: state_rx,
                request_timeout,
            },
            ev_rx,
        )
    }

    pub fn state(&self) -> ConnState {
        self.state.borrow().clone()
    }

    /// Bağlanıp kimlik doğrulanana kadar bekler.
    pub async fn wait_connected(&self, timeout: Duration) -> Result<(), SignalError> {
        let mut rx = self.state.clone();
        let result = tokio::time::timeout(timeout, async {
            rx.wait_for(|s| matches!(s, ConnState::Connected { .. } | ConnState::Stopped(_)))
                .await
                .map(|s| s.clone())
        })
        .await;
        match result {
            Err(_) => Err(SignalError::Timeout),
            Ok(Err(_)) => Err(SignalError::Stopped(StopReason::Shutdown)),
            Ok(Ok(ConnState::Stopped(r))) => Err(SignalError::Stopped(r)),
            Ok(Ok(_)) => Ok(()),
        }
    }

    /// Bağlantının canlı olduğunu hızlıca sınar (ör. ağ değişiminden şüphelenince): `timeout`
    /// içinde ping cevabı gelmezse bağlantı bırakılır ve hemen yeniden kurulur. TCP, eski
    /// ağın adresiyle ölmüş bir bağlantıyı ancak düzenli ping'in zaman aşımında (≥ 25 sn)
    /// fark ederdi. Beklemez; sonucu `Disconnected`/`Connected` olaylarından izlenir.
    pub fn check(&self, timeout: Duration) {
        let _ = self.cmd.try_send(Cmd::Check(timeout));
    }

    pub async fn shutdown(&self) {
        let _ = self.cmd.send(Cmd::Shutdown).await;
    }

    /// Ham istek. Bağlantı kurulmakta ise kurulmasını bekler (`request_timeout`'a kadar).
    pub async fn request(&self, msg: ClientMsg) -> Result<ServerMsg, SignalError> {
        let (tx, rx) = oneshot::channel();
        let stopped = || match self.state() {
            ConnState::Stopped(r) => SignalError::Stopped(r),
            _ => SignalError::Stopped(StopReason::Shutdown),
        };
        self.cmd
            .send(Cmd::Request { msg, reply: tx })
            .await
            .map_err(|_| stopped())?;
        match tokio::time::timeout(self.request_timeout, rx).await {
            Err(_) => Err(SignalError::Timeout),
            Ok(Err(_)) => Err(stopped()),
            Ok(Ok(r)) => r,
        }
    }

    pub async fn register(
        &self,
        invite: Option<&str>,
        nickname: Option<&str>,
    ) -> Result<Option<String>, SignalError> {
        match self
            .request(ClientMsg::Register {
                invite: invite.map(Into::into),
                nickname: nickname.map(Into::into),
            })
            .await?
        {
            ServerMsg::Registered { nickname, .. } => Ok(nickname),
            other => Err(unexpected(other)),
        }
    }

    /// Normalleştirilmiş nickname'i döner.
    pub async fn set_nickname(&self, nickname: &str) -> Result<String, SignalError> {
        match self
            .request(ClientMsg::SetNickname {
                nickname: nickname.into(),
            })
            .await?
        {
            ServerMsg::NicknameSet { nickname } => Ok(nickname),
            other => Err(unexpected(other)),
        }
    }

    /// Sunucudaki hesabı siler (arkadaşlıklar ve bekleyen istekler de; nickname 30 gün
    /// bekletilir). Hesap zaten yoksa da başarılı. Sunucu ardından bağlantıyı kapatır;
    /// istemci yeniden bağlanırsa hesapsız (`registered = false`) girer, bu yüzden çağıran
    /// genellikle hemen [`Self::shutdown`] etmeli.
    /// Push jetonunu sunucuya bildirir (Faz 6.6; `None`: siler).
    pub async fn set_push_token(
        &self,
        platform: &str,
        token: Option<String>,
    ) -> Result<(), SignalError> {
        match self
            .request(ClientMsg::SetPushToken {
                platform: platform.into(),
                token,
            })
            .await?
        {
            ServerMsg::Ok => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// Çevrimdışı arkadaşı uyandır (Faz 6.6). Dönüş: sunucunun durumu (`sent`, `online`,
    /// `no_token`, `unavailable`, `rate_limited`).
    pub async fn wake(&self, to: &str) -> Result<String, SignalError> {
        match self.request(ClientMsg::Wake { to: to.into() }).await? {
            ServerMsg::Woken { status } => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    pub async fn delete_account(&self) -> Result<(), SignalError> {
        match self.request(ClientMsg::DeleteAccount).await? {
            ServerMsg::AccountDeleted => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// Bulunamazsa `Ok(None)`.
    pub async fn lookup(&self, nickname: &str) -> Result<Option<Found>, SignalError> {
        match self
            .request(ClientMsg::Lookup {
                nickname: nickname.into(),
            })
            .await
        {
            Ok(ServerMsg::Found {
                nickname,
                peer_id,
                identity,
            }) => {
                let identity = verify_peer(&peer_id, &identity.0)?;
                Ok(Some(Found {
                    nickname,
                    peer_id,
                    identity,
                }))
            }
            Ok(other) => Err(unexpected(other)),
            Err(e) if e.code() == Some(ErrorCode::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn friend_request(&self, to: &str) -> Result<RequestResult, SignalError> {
        self.friend_request_with(to, None).await
    }

    /// QR eşleştirme kanıtıyla arkadaşlık isteği (Faz 4.4).
    pub async fn friend_request_with(
        &self,
        to: &str,
        proof: Option<Vec<u8>>,
    ) -> Result<RequestResult, SignalError> {
        match self
            .request(ClientMsg::FriendRequest {
                to: to.into(),
                proof: proof.map(hop_proto::msg::B64),
            })
            .await?
        {
            ServerMsg::RequestSent { .. } => Ok(RequestResult::Sent),
            ServerMsg::FriendAdded { friend } => Ok(RequestResult::Added(friend)),
            other => Err(unexpected(other)),
        }
    }

    /// (gelen, giden) bekleyen istekler.
    pub async fn requests(&self) -> Result<(Vec<PeerInfo>, Vec<PeerInfo>), SignalError> {
        match self.request(ClientMsg::Requests).await? {
            ServerMsg::RequestsList { incoming, outgoing } => Ok((incoming, outgoing)),
            other => Err(unexpected(other)),
        }
    }

    /// Kabulde yeni arkadaşı döner.
    pub async fn respond(&self, from: &str, accept: bool) -> Result<Option<Friend>, SignalError> {
        match self
            .request(ClientMsg::Respond {
                from: from.into(),
                accept,
            })
            .await?
        {
            ServerMsg::FriendAdded { friend } => Ok(Some(friend)),
            ServerMsg::Ok => Ok(None),
            other => Err(unexpected(other)),
        }
    }

    pub async fn friends(&self) -> Result<Vec<Friend>, SignalError> {
        match self.request(ClientMsg::Friends).await? {
            ServerMsg::FriendsList { friends } => Ok(friends),
            other => Err(unexpected(other)),
        }
    }

    /// Çevrimiçi bir arkadaşa opak veri (≤ 4 KiB).
    pub async fn signal(&self, to: &str, blob: &[u8]) -> Result<(), SignalError> {
        match self
            .request(ClientMsg::Signal {
                to: to.into(),
                blob: B64(blob.to_vec()),
            })
            .await?
        {
            ServerMsg::Ok => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    pub async fn turn_credentials(&self) -> Result<TurnCredentials, SignalError> {
        match self.request(ClientMsg::TurnCredentials).await? {
            ServerMsg::TurnCredentials {
                username,
                password,
                ttl,
                urls,
            } => Ok(TurnCredentials {
                username,
                password,
                ttl: Duration::from_secs(ttl),
                urls,
            }),
            other => Err(unexpected(other)),
        }
    }
}

fn unexpected(m: ServerMsg) -> SignalError {
    SignalError::Invalid(format!("beklenmeyen cevap: {m:?}"))
}

/// Bir bağlantı denemesinin ya da oturumun sonu.
enum End {
    /// Yeniden bağlanılmalı.
    Lost(String),
    Stop(StopReason),
}

struct Actor {
    cfg: SignalConfig,
    identity: Arc<Identity>,
    cmds: mpsc::Receiver<Cmd>,
    state: watch::Sender<ConnState>,
    events: mpsc::UnboundedSender<Event>,
}

impl Actor {
    async fn run(mut self) {
        let mut backoff = self.cfg.backoff_min;
        let mut attempt = 0u32;
        // `Disconnected` yalnızca bağlı → bağlı değil geçişinde (ya da ilk denemede) bir kez.
        let mut down_announced = false;
        let reason = loop {
            attempt += 1;
            self.state.send_replace(ConnState::Connecting { attempt });
            let end = match self.connect().await {
                Ok((ws, welcome)) => {
                    attempt = 0;
                    down_announced = false;
                    backoff = self.cfg.backoff_min;
                    self.session(ws, welcome).await
                }
                Err(e) => e,
            };
            let error = match end {
                End::Stop(r) => break r,
                End::Lost(e) => e,
            };
            tracing::debug!(addr = %self.cfg.addr, "sinyal bağlantısı yok: {error}");
            if !down_announced {
                down_announced = true;
                let _ = self.events.send(Event::Disconnected {
                    error: error.clone(),
                });
            }
            let wait = jitter(backoff);
            self.state.send_replace(ConnState::Waiting {
                retry_in: wait,
                last_error: error,
            });
            if let Some(r) = self.idle(wait).await {
                break r;
            }
            backoff = (backoff * 2).min(self.cfg.backoff_max);
        };
        self.state.send_replace(ConnState::Stopped(reason.clone()));
        let _ = self.events.send(Event::Stopped(reason));
        // Kalan istekleri boşalt.
        self.cmds.close();
        while let Ok(cmd) = self.cmds.try_recv() {
            if let Cmd::Request { reply, .. } = cmd {
                let _ = reply.send(Err(SignalError::Stopped(
                    match self.state.borrow().clone() {
                        ConnState::Stopped(r) => r,
                        _ => StopReason::Shutdown,
                    },
                )));
            }
        }
    }

    /// Bağlantı yokken bekler; gelen isteklere `NotConnected` der. Durulmalıysa nedeni döner.
    async fn idle(&mut self, wait: Duration) -> Option<StopReason> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => return None,
                cmd = self.cmds.recv() => match cmd {
                    None | Some(Cmd::Shutdown) => return Some(StopReason::Shutdown),
                    Some(Cmd::Request { reply, .. }) => {
                        let _ = reply.send(Err(SignalError::NotConnected));
                    }
                    // Ağ değişmiş olabilir: bekleme süresini kısa kes, hemen yeniden dene.
                    Some(Cmd::Check(_)) => return None,
                },
            }
        }
    }

    /// TLS + WebSocket + kimlik doğrulama. `welcome` mesajını döner.
    async fn connect(&mut self) -> Result<(ClientStream, ServerMsg), End> {
        let mut ws = connect(&self.cfg.addr, self.cfg.pin)
            .await
            .map_err(|e| End::Lost(e.to_string()))?;
        send(
            &mut ws,
            Some(1),
            &ClientMsg::Hello {
                identity: B64(self.identity.public().encode()),
            },
        )
        .await?;
        let nonce = match self.handshake_recv(&mut ws).await? {
            ServerMsg::Challenge { nonce } => {
                <[u8; 32]>::try_from(nonce.0).map_err(|_| End::Lost("geçersiz challenge".into()))?
            }
            other => return Err(handshake_error(other)),
        };
        let sig = self
            .identity
            .sign(&auth::auth_message(&self.cfg.pin, &nonce));
        send(
            &mut ws,
            Some(2),
            &ClientMsg::Auth {
                sig: B64(sig.to_vec()),
            },
        )
        .await?;
        match self.handshake_recv(&mut ws).await? {
            w @ ServerMsg::Welcome { .. } => Ok((ws, w)),
            other => Err(handshake_error(other)),
        }
    }

    async fn handshake_recv(&self, ws: &mut ClientStream) -> Result<ServerMsg, End> {
        let fut = async {
            loop {
                match ws.next().await {
                    None => return Err(End::Lost("sunucu bağlantıyı kapattı".into())),
                    Some(Err(e)) => return Err(End::Lost(ws_error(&e))),
                    Some(Ok(Message::Text(t))) => {
                        return serde_json::from_str::<Envelope<ServerMsg>>(&t)
                            .map(|e| e.body)
                            .map_err(|e| End::Lost(format!("geçersiz mesaj: {e}")));
                    }
                    Some(Ok(Message::Close(_))) => {
                        return Err(End::Lost("sunucu bağlantıyı kapattı".into()))
                    }
                    Some(Ok(_)) => continue,
                }
            }
        };
        tokio::time::timeout(self.cfg.request_timeout, fut)
            .await
            .map_err(|_| End::Lost("kimlik doğrulama zaman aşımı".into()))?
    }

    async fn session(&mut self, mut ws: ClientStream, welcome: ServerMsg) -> End {
        let ServerMsg::Welcome {
            peer_id,
            registered,
            nickname,
            stun,
        } = welcome
        else {
            unreachable!()
        };
        tracing::debug!(addr = %self.cfg.addr, %peer_id, "sinyal sunucusuna bağlandı");
        self.state.send_replace(ConnState::Connected {
            peer_id,
            registered,
            nickname: nickname.clone(),
            stun: stun.iter().filter_map(|a| a.parse().ok()).collect(),
        });
        let _ = self.events.send(Event::Connected {
            registered,
            nickname,
        });

        let mut pending: HashMap<u64, oneshot::Sender<Result<ServerMsg, SignalError>>> =
            HashMap::new();
        let mut next_id: u64 = 3;
        let mut ping = tokio::time::interval_at(
            tokio::time::Instant::now() + self.cfg.ping_interval,
            self.cfg.ping_interval,
        );
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Cevabı beklenen ping: (id, gönderilme anı).
        let mut ping_out: Option<(u64, tokio::time::Instant)> = None;
        // Sınama (`Cmd::Check`): bu ana kadar ping cevabı gelmezse bağlantı kopmuş sayılır.
        let mut check_until: Option<tokio::time::Instant> = None;

        let end = loop {
            let check_wait = async {
                match check_until {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = check_wait => {
                    if ping_out.is_some() {
                        break End::Lost("bağlantı sınaması cevapsız kaldı".into());
                    }
                    check_until = None;
                }
                cmd = self.cmds.recv() => match cmd {
                    Some(Cmd::Check(timeout)) => {
                        if check_until.is_some() {
                            continue;
                        }
                        if ping_out.is_none() {
                            let id = next_id;
                            next_id += 1;
                            if let Err(End::Lost(e)) = send(&mut ws, Some(id), &ClientMsg::Ping).await {
                                break End::Lost(e);
                            }
                            ping_out = Some((id, tokio::time::Instant::now()));
                        }
                        check_until = Some(tokio::time::Instant::now() + timeout);
                    }
                    None | Some(Cmd::Shutdown) => {
                        let _ = ws.close(None).await;
                        break End::Stop(StopReason::Shutdown);
                    }
                    Some(Cmd::Request { msg, reply }) => {
                        let id = next_id;
                        next_id += 1;
                        if let Err(End::Lost(e)) = send(&mut ws, Some(id), &msg).await {
                            let _ = reply.send(Err(SignalError::ConnectionLost));
                            break End::Lost(e);
                        }
                        pending.insert(id, reply);
                    }
                },
                _ = ping.tick() => {
                    if let Some((_, sent)) = ping_out {
                        if sent.elapsed() > self.cfg.request_timeout {
                            break End::Lost("ping cevapsız kaldı".into());
                        }
                        continue;
                    }
                    let id = next_id;
                    next_id += 1;
                    if let Err(End::Lost(e)) = send(&mut ws, Some(id), &ClientMsg::Ping).await {
                        break End::Lost(e);
                    }
                    ping_out = Some((id, tokio::time::Instant::now()));
                }
                msg = ws.next() => {
                    let text = match msg {
                        None => break End::Lost("sunucu bağlantıyı kapattı".into()),
                        Some(Err(e)) => break End::Lost(ws_error(&e)),
                        Some(Ok(Message::Text(t))) => t,
                        Some(Ok(Message::Close(_))) => break End::Lost("sunucu bağlantıyı kapattı".into()),
                        Some(Ok(_)) => continue,
                    };
                    let env = match serde_json::from_str::<Envelope<ServerMsg>>(&text) {
                        Ok(e) => e,
                        Err(e) => {
                            tracing::warn!("ayrıştırılamayan sunucu mesajı: {e}");
                            continue;
                        }
                    };
                    match env.id {
                        Some(id) if ping_out.is_some_and(|(p, _)| p == id) => {
                            ping_out = None;
                            check_until = None;
                        }
                        Some(id) => {
                            if let Some(reply) = pending.remove(&id) {
                                let _ = reply.send(match env.body {
                                    ServerMsg::Error { code, msg } => Err(SignalError::Server { code, msg }),
                                    m => Ok(m),
                                });
                            }
                        }
                        None => {
                            if let Some(end) = self.notification(env.body) {
                                break end;
                            }
                        }
                    }
                }
            }
        };
        for (_, reply) in pending {
            let _ = reply.send(Err(SignalError::ConnectionLost));
        }
        end
    }

    /// `id`'siz sunucu mesajı. Bağlantı bitmeliyse sonunu döner.
    fn notification(&self, msg: ServerMsg) -> Option<End> {
        let ev = match msg {
            ServerMsg::FriendRequestIn {
                from,
                proof: Some(proof),
            } => Event::PairRequest {
                from,
                proof: proof.0,
            },
            ServerMsg::FriendRequestIn { from, proof: None } => Event::FriendRequestIn(from),
            ServerMsg::FriendAdded { friend } => Event::FriendAdded(friend),
            ServerMsg::Presence { peer_id, online } => Event::Presence { peer_id, online },
            ServerMsg::SignalIn { from, blob } => Event::SignalIn { from, blob: blob.0 },
            ServerMsg::Error {
                code: ErrorCode::SessionReplaced,
                ..
            } => return Some(End::Stop(StopReason::Replaced)),
            ServerMsg::Error { code, msg } => {
                // Bağlantı düzeyinde hata (oran sınırı, zaman aşımı); sunucu kapatacak.
                tracing::warn!(?code, "sinyal sunucusu: {msg}");
                return None;
            }
            other => {
                tracing::debug!("beklenmeyen bildirim: {other:?}");
                return None;
            }
        };
        let _ = self.events.send(ev);
        None
    }
}

fn handshake_error(m: ServerMsg) -> End {
    match m {
        ServerMsg::Error {
            code: ErrorCode::Unauthorized,
            msg,
        } => End::Stop(StopReason::Unauthorized(msg)),
        ServerMsg::Error { code, msg } => End::Lost(format!("{code:?}: {msg}")),
        other => End::Lost(format!("beklenmeyen el sıkışma mesajı: {other:?}")),
    }
}

async fn send(ws: &mut ClientStream, id: Option<u64>, msg: &ClientMsg) -> Result<(), End> {
    let text = serde_json::to_string(&Envelope::new(id, msg)).expect("serileştirme");
    ws.send(Message::Text(text))
        .await
        .map_err(|e| End::Lost(ws_error(&e)))
}

/// WebSocket hatasını kullanıcıya anlaşılır metne çevirir. Sunucu yeniden başlatıldığında
/// bağlantı TLS kapanışı yapılmadan kesilir; rustls'in iç hata metni yerine bunu söyleriz.
fn ws_error(e: &tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    use tokio_tungstenite::tungstenite::Error as E;
    match e {
        E::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            "sunucu bağlantıyı beklenmedik şekilde kapattı".into()
        }
        E::Io(io)
            if matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
            ) =>
        {
            "bağlantı koptu".into()
        }
        E::ConnectionClosed | E::AlreadyClosed => "sunucu bağlantıyı kapattı".into(),
        E::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            "sunucu bağlantıyı beklenmedik şekilde kapattı".into()
        }
        other => other.to_string(),
    }
}

/// Eşzamanlı yeniden bağlanmaları dağıtmak için süreyi %50–100 arasına rastgele çeker.
fn jitter(d: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.subsec_nanos())
        .unwrap_or(0);
    let frac = 0.5 + f64::from(nanos % 1000) / 2000.0;
    d.mul_f64(frac)
}
