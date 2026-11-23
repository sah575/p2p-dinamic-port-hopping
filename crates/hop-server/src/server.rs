//! WSS sunucusu: TLS 1.3 → WebSocket → kimlik doğrulama → komutlar.
//!
//! Bağlantı durumları:
//! 1. `hello { identity }` → sertifika doğrulanır → `challenge { nonce }`
//! 2. `auth { sig }` → imza (sunucu parmak izine bağlı) doğrulanır → `welcome`
//! 3. Kimliği doğrulanmış komutlar (`register`, `ping`, …)
//!
//! Kimlik doğrulama süresi içinde bitmezse ya da başarısız olursa bağlantı kapatılır.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use hop_core::identity::PublicIdentity;
use hop_proto::msg::{ClientMsg, Envelope, ErrorCode, ServerMsg, B64};
use hop_proto::{auth, WS_PATH};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

use hop_proto::nickname;

use crate::db::{Db, RegisterError, SetNicknameError};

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
        }
    }
}

pub struct Server {
    pub db: Db,
    /// TLS sertifikasının parmak izi; kimlik doğrulama imzası buna bağlıdır.
    pub fingerprint: [u8; 32],
    pub tls: TlsAcceptor,
    pub opts: Options,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Bağlantıları kabul eder (iptal edilene kadar).
pub async fn serve(listener: TcpListener, server: Arc<Server>) {
    loop {
        match listener.accept().await {
            Ok((tcp, addr)) => {
                let server = server.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle(tcp, addr, server).await {
                        tracing::debug!(%addr, "bağlantı bitti: {e}");
                    }
                });
            }
            Err(e) => {
                tracing::warn!("accept hatası: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn ws_config() -> WebSocketConfig {
    hop_proto::client::ws_config()
}

async fn handle(tcp: TcpStream, addr: SocketAddr, server: Arc<Server>) -> anyhow::Result<()> {
    tcp.set_nodelay(true)?;
    let tls = tokio::time::timeout(Duration::from_secs(10), server.tls.accept(tcp)).await??;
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
        Duration::from_secs(10),
        tokio_tungstenite::accept_hdr_async_with_config(tls, check_path, Some(ws_config())),
    )
    .await??;
    tracing::debug!(%addr, "WebSocket açıldı");
    Conn::new(server).run(ws).await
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

    fn allow(&mut self) -> bool {
        let now = Instant::now();
        self.tokens =
            (self.tokens + now.duration_since(self.last).as_secs_f64() * self.rate).min(self.burst);
        self.last = now;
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
    state: State,
    limiter: RateLimiter,
    lookup_limiter: RateLimiter,
}

/// Bir mesajı işledikten sonra ne yapılacağı.
enum Next {
    Continue,
    Close,
}

impl Conn {
    fn new(server: Arc<Server>) -> Self {
        let limiter = RateLimiter::new(server.opts.rate_per_sec, server.opts.rate_burst);
        let per_min = server.opts.lookups_per_min;
        let lookup_limiter = RateLimiter::new(per_min / 60.0, per_min);
        Self {
            server,
            state: State::AwaitHello,
            limiter,
            lookup_limiter,
        }
    }

    async fn run<S>(mut self, mut ws: tokio_tungstenite::WebSocketStream<S>) -> anyhow::Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let auth_deadline = tokio::time::Instant::now() + self.server.opts.auth_timeout;
        loop {
            let timeout = if matches!(self.state, State::Authenticated { .. }) {
                tokio::time::Instant::now() + self.server.opts.idle_timeout
            } else {
                auth_deadline
            };
            let msg = match tokio::time::timeout_at(timeout, ws.next()).await {
                Err(_) => {
                    let _ =
                        send(&mut ws, None, error(ErrorCode::Unauthorized, "zaman aşımı")).await;
                    break;
                }
                Ok(None) => break,
                Ok(Some(m)) => m?,
            };
            let text = match msg {
                Message::Text(t) => t,
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => break,
                Message::Binary(_) | Message::Frame(_) => {
                    send(
                        &mut ws,
                        None,
                        error(ErrorCode::BadRequest, "metin mesajı bekleniyor"),
                    )
                    .await?;
                    continue;
                }
            };
            if !self.limiter.allow() {
                let _ = send(
                    &mut ws,
                    None,
                    error(ErrorCode::RateLimited, "çok fazla mesaj"),
                )
                .await;
                break;
            }
            let env: Envelope<ClientMsg> = match serde_json::from_str(&text) {
                Ok(e) => e,
                Err(_) => {
                    send(
                        &mut ws,
                        None,
                        error(ErrorCode::BadRequest, "mesaj ayrıştırılamadı"),
                    )
                    .await?;
                    continue;
                }
            };
            let (replies, next) = self.handle(env.body);
            for r in replies {
                send(&mut ws, env.id, r).await?;
            }
            if let Next::Close = next {
                break;
            }
        }
        let _ = ws.close(None).await;
        Ok(())
    }

    fn handle(&mut self, msg: ClientMsg) -> (Vec<ServerMsg>, Next) {
        match (&self.state, msg) {
            (State::AwaitHello, ClientMsg::Hello { identity }) => {
                let Ok(identity) = PublicIdentity::decode(&identity.0) else {
                    return close(ErrorCode::Unauthorized, "kimlik çözülemedi");
                };
                if identity.verify().is_err() {
                    return close(ErrorCode::Unauthorized, "kimlik sertifikası geçersiz");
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
                    return close(ErrorCode::Unauthorized, "imza doğrulanamadı");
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
                    }],
                    Next::Continue,
                )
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
                    Ok(Err(RegisterError::InvalidInvite)) => reply(error(
                        ErrorCode::InvalidInvite,
                        "davet kodu geçersiz, kullanılmış ya da süresi dolmuş",
                    )),
                    Ok(Err(RegisterError::NicknameTaken)) => {
                        reply(error(ErrorCode::NicknameTaken, "bu nickname alınmış"))
                    }
                    Err(e) => internal(e),
                }
            }
            (State::Authenticated { .. }, ClientMsg::Ping) => reply(ServerMsg::Pong),
            (
                State::Authenticated {
                    registered: false, ..
                },
                ClientMsg::SetNickname { .. } | ClientMsg::Lookup { .. },
            ) => reply(error(ErrorCode::NotRegistered, "önce hesap açılmalı")),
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
            (State::Authenticated { .. }, ClientMsg::Lookup { nickname }) => {
                if !self.lookup_limiter.allow() {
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
