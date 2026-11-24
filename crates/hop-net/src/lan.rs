//! LAN modu: sunucusuz el sıkışma — `docs/protocol-v2.md` §6.4.
//!
//! Dinleyen taraf bir TCP keşif portunda (varsayılan 55000) bekler. Bu bağlantı üzerinden
//! yalnızca şunlar geçer (her biri `u16 uzunluk ‖ veri`):
//! 1. Noise IK mesaj 0 (başlatan → dinleyen)
//! 2. Noise IK mesaj 1 (dinleyen → başlatan)
//! 3. START (başlatan → dinleyen, Noise transport ile şifreli): adım 0'a kalan süre
//!
//! Ardından keşif bağlantısı kapanır; trafik adım adım değişen UDP portlarına geçer.
//!
//! **Eşleştirme** (`hop pair`, §4.2) aynı porttan Noise **XX** ile yapılır: taraflar
//! birbirini önceden bilmez, el sıkışmadan sonra iki ekranda aynı 6 haneli doğrulama kodu
//! (SAS) görünür. Kullanıcılar kodları karşılaştırıp onaylar; kararlar şifreli kanaldan
//! karşılıklı gönderilir ve kişi yalnızca **iki taraf da onaylarsa** kaydedilir. Araya
//! giren biri iki tarafla ayrı el sıkışma yapmak zorunda kalır ve kodlar tutmaz.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use hop_core::handshake::{
    Established, Handshake, HandshakeError, LocalHello, Pattern, Sas, SignalingChannel,
};
use hop_core::identity::{Identity, PeerId, PublicIdentity};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use crate::MonoClock;

pub const DEFAULT_DISCOVERY_PORT: u16 = 55_000;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Eşleştirmede kullanıcının kodu karşılaştırıp karar vermesi için süre.
pub const PAIR_DECISION_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_FRAME: usize = 4096;

#[derive(Debug, Error)]
pub enum LanError {
    #[error("ağ hatası: {0}")]
    Io(#[from] std::io::Error),
    #[error("el sıkışma zaman aşımına uğradı")]
    Timeout,
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error("bağlanan cihaz kişi listesinde yok (PeerId {0})")]
    UnknownPeer(String),
    #[error("karşı taraf bozuk bir mesaj gönderdi")]
    Malformed,
    #[error("karşı taraf zamanında karar vermedi")]
    DecisionTimeout,
}

/// Kurulan oturum için gereken her şey.
#[derive(Debug)]
pub struct Connected {
    pub established: Established,
    pub peer_ip: IpAddr,
    /// Adım 0'ın başlangıcı (`MonoClock` ms).
    pub epoch_ms: u64,
    /// Doğrudan yol bulunamadı, oturum relay modunda (Faz 3.7; yalnızca sunucu üzerinden
    /// kurulan oturumda). `peer_ip` bu durumda TURN sunucusunun IP'sidir.
    pub relay: Option<crate::driver::RelayConfig>,
}

async fn write_frame(stream: &mut TcpStream, data: &[u8]) -> Result<(), LanError> {
    let len = u16::try_from(data.len()).map_err(|_| LanError::Malformed)?;
    let mut buf = Vec::with_capacity(2 + data.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(data);
    stream.write_all(&buf).await?;
    Ok(())
}

async fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>, LanError> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len).await?;
    let len = usize::from(u16::from_be_bytes(len));
    if len > MAX_FRAME {
        return Err(LanError::Malformed);
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Keşif portunda bekleyen taraf.
pub struct LanListener {
    listener: TcpListener,
}

impl LanListener {
    pub async fn bind(addr: SocketAddr) -> Result<Self, LanError> {
        Ok(Self {
            listener: TcpListener::bind(addr).await?,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, LanError> {
        Ok(self.listener.local_addr()?)
    }

    /// Bir bağlantı kabul eder ve el sıkışmayı tamamlar. Yalnızca `contacts` içindeki
    /// kimlikler kabul edilir.
    pub async fn accept(
        &self,
        identity: &Identity,
        contacts: &[PublicIdentity],
        hello: LocalHello,
        clock: &MonoClock,
    ) -> Result<Connected, LanError> {
        let (mut stream, addr) = self.listener.accept().await?;
        tracing::debug!(%addr, "keşif bağlantısı");
        timeout(
            HANDSHAKE_TIMEOUT,
            respond(&mut stream, addr.ip(), identity, contacts, hello, clock),
        )
        .await
        .map_err(|_| LanError::Timeout)?
    }
}

/// Kimlik doğrulaması bekleyen bir eşleştirme: kod iki ekranda karşılaştırılmalı.
pub struct Pairing {
    pub remote: PublicIdentity,
    pub remote_peer_id: PeerId,
    pub peer_ip: IpAddr,
    /// İki ekranda da aynı görünmesi gereken 6 haneli doğrulama kodu.
    pub sas: Sas,
    stream: TcpStream,
    signaling: SignalingChannel,
}

impl Pairing {
    fn from_established(e: Established, stream: TcpStream, peer_ip: IpAddr) -> Self {
        Self {
            remote: e.remote,
            remote_peer_id: e.remote_peer_id,
            peer_ip,
            sas: e.sas,
            stream,
            signaling: e.signaling,
        }
    }

    /// Yerel kararı (kodlar aynı mı) şifreli kanaldan gönderir ve karşının kararını
    /// bekler. `true` ancak iki taraf da onayladıysa.
    pub async fn exchange_decision(mut self, accept: bool) -> Result<bool, LanError> {
        let ct = self.signaling.encrypt(&[u8::from(accept)])?;
        write_frame(&mut self.stream, &ct).await?;
        let reply = timeout(PAIR_DECISION_TIMEOUT, read_frame(&mut self.stream))
            .await
            .map_err(|_| LanError::DecisionTimeout)??;
        let plain = self.signaling.decrypt(&reply)?;
        let peer_accept = match plain.as_slice() {
            [0] => false,
            [1] => true,
            _ => return Err(LanError::Malformed),
        };
        self.stream.shutdown().await.ok();
        Ok(accept && peer_accept)
    }
}

impl LanListener {
    /// Bir eşleştirme isteği kabul eder (Noise XX). Kimlik henüz doğrulanmamıştır:
    /// çağıran `Pairing::sas`'ı göstermeli ve kullanıcı onayıyla `exchange_decision`
    /// çağırmalıdır.
    pub async fn accept_pairing(
        &self,
        identity: &Identity,
        clock: &MonoClock,
    ) -> Result<Pairing, LanError> {
        let (mut stream, addr) = self.listener.accept().await?;
        timeout(HANDSHAKE_TIMEOUT, async {
            let mut hs = Handshake::respond(identity, Pattern::XX, None, LocalHello::default())?;
            hs.read_message(&read_frame(&mut stream).await?, clock.now_ms())?;
            write_frame(&mut stream, &hs.write_message(clock.now_ms())?).await?;
            hs.read_message(&read_frame(&mut stream).await?, clock.now_ms())?;
            let e = hs.finish()?;
            Ok(Pairing::from_established(e, stream, addr.ip()))
        })
        .await
        .map_err(|_| LanError::Timeout)?
    }
}

/// Bir cihazla eşleştirme başlatır (Noise XX).
pub async fn pair_connect(
    addr: SocketAddr,
    identity: &Identity,
    clock: &MonoClock,
) -> Result<Pairing, LanError> {
    timeout(HANDSHAKE_TIMEOUT, async {
        let mut stream = TcpStream::connect(addr).await?;
        let mut hs = Handshake::initiate_xx(identity, None, LocalHello::default())?;
        write_frame(&mut stream, &hs.write_message(clock.now_ms())?).await?;
        hs.read_message(&read_frame(&mut stream).await?, clock.now_ms())?;
        write_frame(&mut stream, &hs.write_message(clock.now_ms())?).await?;
        let e = hs.finish()?;
        Ok(Pairing::from_established(e, stream, addr.ip()))
    })
    .await
    .map_err(|_| LanError::Timeout)?
}

async fn respond(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    identity: &Identity,
    contacts: &[PublicIdentity],
    hello: LocalHello,
    clock: &MonoClock,
) -> Result<Connected, LanError> {
    let mut hs = Handshake::respond(identity, Pattern::IK, None, hello)?;
    let msg0 = read_frame(stream).await?;
    hs.read_message(&msg0, clock.now_ms())?;
    let msg1 = hs.write_message(clock.now_ms())?;
    write_frame(stream, &msg1).await?;
    let mut established = hs.finish()?;

    if !contacts.iter().any(|c| c == &established.remote) {
        return Err(LanError::UnknownPeer(
            established.remote_peer_id.to_string(),
        ));
    }

    let start = established.signaling.decrypt(&read_frame(stream).await?)?;
    let start_in: [u8; 4] = start.try_into().map_err(|_| LanError::Malformed)?;
    let start_in = u64::from(u32::from_be_bytes(start_in));
    if start_in > 60_000 {
        return Err(LanError::Malformed);
    }
    Ok(Connected {
        established,
        peer_ip,
        epoch_ms: clock.now_ms() + start_in,
        relay: None,
    })
}

/// Bir kişiye LAN üzerinden bağlanır.
pub async fn connect(
    addr: SocketAddr,
    identity: &Identity,
    remote: &PublicIdentity,
    hello: LocalHello,
    clock: &MonoClock,
) -> Result<Connected, LanError> {
    timeout(HANDSHAKE_TIMEOUT, async {
        let mut stream = TcpStream::connect(addr).await?;
        let mut hs = Handshake::initiate_ik(identity, remote, hello)?;
        write_frame(&mut stream, &hs.write_message(clock.now_ms())?).await?;
        let msg1 = read_frame(&mut stream).await?;
        hs.read_message(&msg1, clock.now_ms())?;
        let mut established = hs.finish()?;

        // Adım 0: bizde start_delay sonra; karşı tarafa mesaj yolda geçireceği
        // süreyi (RTT/2) düşerek bildir.
        let now = clock.now_ms();
        let delay = u64::from(established.params.start_delay_ms);
        let half_rtt = established
            .clock
            .map(|c| u64::try_from(c.rtt_ms().max(0)).unwrap_or(0) / 2)
            .unwrap_or(0);
        let start_in = u32::try_from(delay.saturating_sub(half_rtt)).unwrap_or(0);
        let ct = established.signaling.encrypt(&start_in.to_be_bytes())?;
        write_frame(&mut stream, &ct).await?;
        stream.shutdown().await.ok();

        Ok(Connected {
            established,
            peer_ip: addr.ip(),
            epoch_ms: now + delay,
            relay: None,
        })
    })
    .await
    .map_err(|_| LanError::Timeout)?
}
