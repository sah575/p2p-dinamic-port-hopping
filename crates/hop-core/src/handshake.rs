//! Noise el sıkışması ve SAS — `docs/protocol-v2.md` §6.2.
//!
//! - Kayıtlı kişi: `Noise_IK_25519_ChaChaPoly_BLAKE2s` (2 mesaj).
//! - İlk eşleştirme: `Noise_XX_25519_ChaChaPoly_BLAKE2s` (3 mesaj) + SAS karşılaştırması.
//!
//! I/O yapmaz: `write_message` / `read_message` bayt üretir ve tüketir; taşıma
//! (sinyal kanalı ya da LAN keşif soketi) çağıranın işidir. Zaman damgaları da dışarıdan
//! verilir (yerel monotonik saat, ms).
//!
//! Hello payload'ı yalnızca şifreli Noise mesajlarında taşınır:
//!
//! | Desen | mesaj 0 (B→) | mesaj 1 (←K) | mesaj 2 (B→) |
//! |---|---|---|---|
//! | IK | başlatanın hello'su | karşı tarafın hello'su | — |
//! | XX | boş (henüz şifre yok) | karşı tarafın hello'su | başlatanın hello'su |

use std::fmt;

use hkdf::Hkdf;
use sha2::Sha256;
use snow::params::NoiseParams;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::config::{ParamsError, SessionParams};
use crate::identity::{Identity, IdentityError, PeerId, PublicIdentity};
use crate::keys::SessionSecret;
use crate::schedule::PeerIndex;
use crate::wire::{random_bytes, DecodeError, Reader, Writer};

const PROLOGUE: &[u8] = b"hop/v2";
const HELLO_VERSION: u8 = 1;
/// Noise mesajı üst sınırı.
const MAX_NOISE_MSG: usize = 65_535;
const NOISE_TAG_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    /// Karşı tarafın statik anahtarı biliniyor (kayıtlı kişi).
    IK,
    /// İki taraf da statik anahtarını el sıkışmada gönderir (ilk eşleştirme).
    XX,
}

impl Pattern {
    fn noise_params(self) -> NoiseParams {
        let name = match self {
            Pattern::IK => "Noise_IK_25519_ChaChaPoly_BLAKE2s",
            Pattern::XX => "Noise_XX_25519_ChaChaPoly_BLAKE2s",
        };
        name.parse().expect("sabit Noise parametreleri geçerli")
    }

    /// `index` numaralı mesaj bir hello taşır mı?
    fn carries_hello(self, index: usize) -> bool {
        match self {
            Pattern::IK => index <= 1,
            Pattern::XX => index == 1 || index == 2,
        }
    }
}

#[derive(Debug, Error)]
pub enum HandshakeError {
    #[error("Noise hatası: {0}")]
    Noise(#[from] snow::Error),
    #[error("el sıkışma mesajı sıra dışı")]
    OutOfOrder,
    #[error("el sıkışma henüz bitmedi")]
    NotFinished,
    #[error("el sıkışma payload'ı bozuk: {0}")]
    Malformed(#[from] DecodeError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("karşı tarafın Noise anahtarı sertifikasıyla uyuşmuyor")]
    StaticKeyMismatch,
    #[error("karşı taraf beklenen kişi değil")]
    UnexpectedPeer,
    #[error("cihaz kendisine bağlanmaya çalışıyor")]
    SelfConnection,
    #[error(transparent)]
    Params(#[from] ParamsError),
    #[error("mesaj Noise sınırını aşıyor")]
    TooLarge,
}

/// Cihazın el sıkışmada bildirdiği yetenekler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub ipv6: bool,
    /// Doğrudan yolda TCP kullanabilir. §11.1
    pub tcp_direct: bool,
}

impl Capabilities {
    fn to_u8(self) -> u8 {
        u8::from(self.ipv6) | (u8::from(self.tcp_direct) << 1)
    }

    /// Bilinmeyen bitler ileriye uyumluluk için yok sayılır.
    fn from_u8(v: u8) -> Self {
        Self {
            ipv6: v & 1 != 0,
            tcp_direct: v & 2 != 0,
        }
    }
}

/// Yerel tarafın el sıkışmaya kattığı tercihler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalHello {
    pub params: SessionParams,
    pub caps: Capabilities,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hello {
    identity: PublicIdentity,
    params: SessionParams,
    caps: Capabilities,
    random: [u8; 32],
    t_send_ms: u64,
    /// Göndericinin bizden önceki mesajı aldığı an (kendi saatiyle).
    t_prev_recv_ms: Option<u64>,
}

impl Hello {
    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(HELLO_VERSION);
        self.identity.encode_into(&mut w);
        self.params.encode_into(&mut w);
        w.u8(self.caps.to_u8())
            .bytes(&self.random)
            .u64(self.t_send_ms)
            .u8(u8::from(self.t_prev_recv_ms.is_some()))
            .u64(self.t_prev_recv_ms.unwrap_or(0));
        w.finish()
    }

    fn decode(data: &[u8]) -> Result<Self, HandshakeError> {
        let mut r = Reader::new(data);
        if r.u8()? != HELLO_VERSION {
            return Err(DecodeError::InvalidValue("hello version").into());
        }
        let identity = PublicIdentity::decode_from(&mut r)?;
        let params = SessionParams::decode_from(&mut r)?;
        let caps = Capabilities::from_u8(r.u8()?);
        let random = r.array()?;
        let t_send_ms = r.u64()?;
        let has_prev = r.u8()?;
        let prev = r.u64()?;
        let t_prev_recv_ms = match has_prev {
            0 => None,
            1 => Some(prev),
            _ => return Err(DecodeError::InvalidValue("hello flag").into()),
        };
        r.finish()?;
        Ok(Self {
            identity,
            params,
            caps,
            random,
            t_send_ms,
            t_prev_recv_ms,
        })
    }
}

/// Fuzzing: hello ayrıştırıcısı; başarılıysa kodla-çöz gidiş-dönüşü tutarlı olmalı.
#[cfg(fuzzing)]
#[doc(hidden)]
pub fn fuzz_hello(data: &[u8]) {
    if let Ok(h) = Hello::decode(data) {
        let again = Hello::decode(&h.encode()).expect("kodlanmış hello yeniden çözülmeli");
        assert_eq!(again, h);
    }
}

/// NTP tarzı dört zaman damgası. §7
///
/// `t1`/`t4` yerel saatle, `t2`/`t3` karşı tarafın saatiyle (ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSample {
    pub t1_local_send: u64,
    pub t2_remote_recv: u64,
    pub t3_remote_send: u64,
    pub t4_local_recv: u64,
}

impl ClockSample {
    /// Karşı tarafın saati − yerel saat (ms).
    pub fn offset_ms(&self) -> i64 {
        let a = self.t2_remote_recv as i128 - self.t1_local_send as i128;
        let b = self.t3_remote_send as i128 - self.t4_local_recv as i128;
        ((a + b) / 2) as i64
    }

    /// Gidiş-dönüş süresi (karşı taraftaki işlem süresi hariç, ms).
    pub fn rtt_ms(&self) -> i64 {
        let total = self.t4_local_recv as i128 - self.t1_local_send as i128;
        let remote = self.t3_remote_send as i128 - self.t2_remote_recv as i128;
        (total - remote) as i64
    }
}

/// Kısa doğrulama dizesi: iki ekranda gösterilip karşılaştırılan 6 hane. §4.2
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sas(u32);

impl Sas {
    fn from_handshake_hash(h: &[u8]) -> Self {
        let (_, hk) = Hkdf::<Sha256>::extract(None, h);
        let mut out = [0u8; 4];
        hk.expand(b"hop/v2 sas", &mut out)
            .expect("4 bayt HKDF sınırı içinde");
        Self(u32::from_be_bytes(out) % 1_000_000)
    }

    pub fn value(&self) -> u32 {
        self.0
    }
}

impl fmt::Display for Sas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06}", self.0)
    }
}

impl fmt::Debug for Sas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sas({self})")
    }
}

/// Devam eden bir el sıkışma.
pub struct Handshake {
    state: snow::HandshakeState,
    pattern: Pattern,
    local_public: PublicIdentity,
    local: LocalHello,
    expected_remote: Option<[u8; 32]>,
    random: [u8; 32],
    remote_hello: Option<Hello>,
    index: usize,
    last_send_ms: Option<u64>,
    last_recv_ms: Option<u64>,
    clock: Option<ClockSample>,
}

impl Handshake {
    /// Kayıtlı bir kişiye IK ile bağlanır.
    pub fn initiate_ik(
        identity: &Identity,
        remote: &PublicIdentity,
        local: LocalHello,
    ) -> Result<Self, HandshakeError> {
        remote.verify()?;
        let state = snow::Builder::new(Pattern::IK.noise_params())
            .prologue(PROLOGUE)
            .local_private_key(identity.noise_private())
            .remote_public_key(&remote.cert.noise_static_pub)
            .build_initiator()?;
        Ok(Self::new(
            state,
            Pattern::IK,
            identity,
            local,
            Some(remote.sign_pub),
        ))
    }

    /// XX ile bağlanır. `expected_remote`: QR'dan biliniyorsa karşı tarafın `sign_pub`'ı.
    pub fn initiate_xx(
        identity: &Identity,
        expected_remote: Option<[u8; 32]>,
        local: LocalHello,
    ) -> Result<Self, HandshakeError> {
        let state = snow::Builder::new(Pattern::XX.noise_params())
            .prologue(PROLOGUE)
            .local_private_key(identity.noise_private())
            .build_initiator()?;
        Ok(Self::new(
            state,
            Pattern::XX,
            identity,
            local,
            expected_remote,
        ))
    }

    /// Gelen bir el sıkışmaya cevap verir. IK'de karşı taraf ilk mesajla belli olur;
    /// çağıran `Established::remote`'u kişi listesiyle karşılaştırmalıdır.
    pub fn respond(
        identity: &Identity,
        pattern: Pattern,
        expected_remote: Option<[u8; 32]>,
        local: LocalHello,
    ) -> Result<Self, HandshakeError> {
        let state = snow::Builder::new(pattern.noise_params())
            .prologue(PROLOGUE)
            .local_private_key(identity.noise_private())
            .build_responder()?;
        Ok(Self::new(state, pattern, identity, local, expected_remote))
    }

    fn new(
        state: snow::HandshakeState,
        pattern: Pattern,
        identity: &Identity,
        local: LocalHello,
        expected_remote: Option<[u8; 32]>,
    ) -> Self {
        Self {
            state,
            pattern,
            local_public: identity.public().clone(),
            local,
            expected_remote,
            random: random_bytes(),
            remote_hello: None,
            index: 0,
            last_send_ms: None,
            last_recv_ms: None,
            clock: None,
        }
    }

    pub fn pattern(&self) -> Pattern {
        self.pattern
    }

    pub fn is_initiator(&self) -> bool {
        self.state.is_initiator()
    }

    /// Sıradaki mesajı yazma sırası bizde mi?
    pub fn is_my_turn(&self) -> bool {
        !self.state.is_handshake_finished() && self.state.is_my_turn()
    }

    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Sıradaki el sıkışma mesajını üretir. `now_ms`: yerel monotonik saat.
    pub fn write_message(&mut self, now_ms: u64) -> Result<Vec<u8>, HandshakeError> {
        if !self.is_my_turn() {
            return Err(HandshakeError::OutOfOrder);
        }
        let payload = if self.pattern.carries_hello(self.index) {
            Hello {
                identity: self.local_public.clone(),
                params: self.local.params,
                caps: self.local.caps,
                random: self.random,
                t_send_ms: now_ms,
                t_prev_recv_ms: self.last_recv_ms,
            }
            .encode()
        } else {
            Vec::new()
        };
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self.state.write_message(&payload, &mut buf)?;
        buf.truncate(len);
        self.last_send_ms = Some(now_ms);
        self.index += 1;
        Ok(buf)
    }

    /// Karşı taraftan gelen el sıkışma mesajını işler.
    pub fn read_message(&mut self, msg: &[u8], now_ms: u64) -> Result<(), HandshakeError> {
        if self.state.is_handshake_finished() || self.state.is_my_turn() {
            return Err(HandshakeError::OutOfOrder);
        }
        if msg.len() > MAX_NOISE_MSG {
            return Err(HandshakeError::TooLarge);
        }
        let mut payload = vec![0u8; MAX_NOISE_MSG];
        let len = self.state.read_message(msg, &mut payload)?;
        payload.truncate(len);

        if self.pattern.carries_hello(self.index) {
            let hello = Hello::decode(&payload)?;
            self.check_remote(&hello)?;
            if let (Some(t1), Some(t2)) = (self.last_send_ms, hello.t_prev_recv_ms) {
                self.clock = Some(ClockSample {
                    t1_local_send: t1,
                    t2_remote_recv: t2,
                    t3_remote_send: hello.t_send_ms,
                    t4_local_recv: now_ms,
                });
            }
            self.remote_hello = Some(hello);
        } else if !payload.is_empty() {
            return Err(DecodeError::TrailingBytes(payload.len()).into());
        }

        self.last_recv_ms = Some(now_ms);
        self.index += 1;
        Ok(())
    }

    fn check_remote(&self, hello: &Hello) -> Result<(), HandshakeError> {
        hello.identity.verify()?;
        let noise_remote = self
            .state
            .get_remote_static()
            .ok_or(HandshakeError::StaticKeyMismatch)?;
        if noise_remote != hello.identity.cert.noise_static_pub {
            return Err(HandshakeError::StaticKeyMismatch);
        }
        if hello.identity.sign_pub == self.local_public.sign_pub {
            return Err(HandshakeError::SelfConnection);
        }
        if let Some(expected) = self.expected_remote {
            if expected != hello.identity.sign_pub {
                return Err(HandshakeError::UnexpectedPeer);
            }
        }
        Ok(())
    }

    /// Biten el sıkışmadan oturumu kurar.
    pub fn finish(mut self) -> Result<Established, HandshakeError> {
        if !self.state.is_handshake_finished() {
            return Err(HandshakeError::NotFinished);
        }
        let remote = self
            .remote_hello
            .take()
            .ok_or(HandshakeError::NotFinished)?;
        let local_peer_id = self.local_public.peer_id();
        let remote_peer_id = remote.identity.peer_id();
        let local_index = local_peer_id
            .index_against(&remote_peer_id)
            .ok_or(HandshakeError::SelfConnection)?;
        let params = SessionParams::negotiate(&self.local.params, &remote.params)?;

        let handshake_hash = self.state.get_handshake_hash().to_vec();
        let (k1, k2) = self.state.dangerously_get_raw_split();
        let (k1, k2) = (Zeroizing::new(k1), Zeroizing::new(k2));
        let (r_i, r_r) = if self.state.is_initiator() {
            (self.random, remote.random)
        } else {
            (remote.random, self.random)
        };
        let secret = SessionSecret::derive(&handshake_hash, &k1, &k2, &r_i, &r_r);
        let sas = Sas::from_handshake_hash(&handshake_hash);
        let signaling = SignalingChannel(self.state.into_transport_mode()?);

        Ok(Established {
            remote: remote.identity,
            remote_peer_id,
            local_index,
            params,
            remote_caps: remote.caps,
            secret,
            signaling,
            clock: self.clock,
            sas,
        })
    }
}

impl fmt::Debug for Handshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handshake")
            .field("pattern", &self.pattern)
            .field("initiator", &self.is_initiator())
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

/// Başarılı el sıkışmanın sonucu.
#[derive(Debug)]
pub struct Established {
    pub remote: PublicIdentity,
    pub remote_peer_id: PeerId,
    pub local_index: PeerIndex,
    /// Müzakere edilmiş, iki tarafta aynı parametreler.
    pub params: SessionParams,
    pub remote_caps: Capabilities,
    /// Adım anahtar zincirinin kökü (`keys::KeyChain::new`).
    pub secret: SessionSecret,
    /// Sunucu üzerinden giden şifreli kontrol mesajları için kanal.
    pub signaling: SignalingChannel,
    /// Saat farkı ölçümü. IK'de sadece başlatanda, XX'te iki tarafta da vardır.
    pub clock: Option<ClockSample>,
    pub sas: Sas,
}

/// Sinyal kanalı (rendezvous üzerinden) için Noise transport şifrelemesi.
///
/// Noise nonce'u sayaçtır; mesajlar gönderildiği sırayla çözülmelidir
/// (WebSocket sıralı teslim eder).
pub struct SignalingChannel(snow::TransportState);

impl SignalingChannel {
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, HandshakeError> {
        if plaintext.len() + NOISE_TAG_LEN > MAX_NOISE_MSG {
            return Err(HandshakeError::TooLarge);
        }
        let mut buf = vec![0u8; plaintext.len() + NOISE_TAG_LEN];
        let len = self.0.write_message(plaintext, &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, HandshakeError> {
        if ciphertext.len() > MAX_NOISE_MSG {
            return Err(HandshakeError::TooLarge);
        }
        let mut buf = vec![0u8; ciphertext.len()];
        let len = self.0.read_message(ciphertext, &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }
}

impl fmt::Debug for SignalingChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignalingChannel(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;
    use crate::keys::KeyChain;
    use crate::schedule::{port, PortRange};

    fn hello() -> LocalHello {
        LocalHello::default()
    }

    /// İki tarafı mesaj alışverişiyle sonuna kadar götürür.
    fn run(
        mut init: Handshake,
        mut resp: Handshake,
    ) -> Result<(Established, Established), HandshakeError> {
        let mut now = 1_000;
        loop {
            if init.is_finished() && resp.is_finished() {
                break;
            }
            let (from, to) = if init.is_my_turn() {
                (&mut init, &mut resp)
            } else {
                (&mut resp, &mut init)
            };
            let msg = from.write_message(now)?;
            now += 7;
            to.read_message(&msg, now)?;
            now += 3;
        }
        Ok((init.finish()?, resp.finish()?))
    }

    fn assert_same_session(a: &mut Established, b: &mut Established) {
        assert_eq!(a.params, b.params);
        assert_eq!(a.sas, b.sas);
        assert_eq!(a.local_index, b.local_index.other());

        // Aynı anahtar zinciri → aynı portlar ve birbirini çözen anahtarlar.
        let ka = KeyChain::new(&a.secret).keys();
        let kb = KeyChain::new(&b.secret).keys();
        assert_eq!(ka.send_key(a.local_index), kb.recv_key(b.local_index));
        assert_eq!(
            port(ka.ports(), PortRange::DEFAULT, PeerIndex::A, 0),
            port(kb.ports(), PortRange::DEFAULT, PeerIndex::A, 0)
        );

        // Sinyal kanalı iki yönde çalışıyor.
        let ct = a.signaling.encrypt(b"merhaba").unwrap();
        assert_eq!(b.signaling.decrypt(&ct).unwrap(), b"merhaba");
        let ct = b.signaling.encrypt(b"selam").unwrap();
        assert_eq!(a.signaling.decrypt(&ct).unwrap(), b"selam");
    }

    #[test]
    fn ik_handshake() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let init = Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap();
        let resp = Handshake::respond(&bob, Pattern::IK, None, hello()).unwrap();
        let (mut a, mut b) = run(init, resp).unwrap();

        assert_eq!(&a.remote, bob.public());
        assert_eq!(&b.remote, alice.public());
        assert_eq!(b.remote_peer_id, alice.peer_id());
        assert_same_session(&mut a, &mut b);
        // IK: saat ölçümü sadece başlatanda.
        assert!(a.clock.is_some());
        assert!(b.clock.is_none());
    }

    #[test]
    fn xx_handshake_with_sas() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let init = Handshake::initiate_xx(&alice, Some(bob.public().sign_pub), hello()).unwrap();
        let resp = Handshake::respond(&bob, Pattern::XX, None, hello()).unwrap();
        let (mut a, mut b) = run(init, resp).unwrap();

        assert_same_session(&mut a, &mut b);
        assert_eq!(a.sas.to_string().len(), 6);
        assert!(a.clock.is_some());
        assert!(b.clock.is_some());
    }

    #[test]
    fn sessions_are_unique() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let s1 = run(
            Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap(),
            Handshake::respond(&bob, Pattern::IK, None, hello()).unwrap(),
        )
        .unwrap();
        let s2 = run(
            Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap(),
            Handshake::respond(&bob, Pattern::IK, None, hello()).unwrap(),
        )
        .unwrap();
        let k1 = KeyChain::new(&s1.0.secret).keys();
        let k2 = KeyChain::new(&s2.0.secret).keys();
        assert_ne!(k1.send_key(PeerIndex::A), k2.send_key(PeerIndex::A));
    }

    #[test]
    fn params_are_negotiated() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let desktop = LocalHello {
            params: SessionParams::desktop(),
            ..hello()
        };
        let mobile = LocalHello {
            params: SessionParams {
                mode: Mode::Udp,
                ..SessionParams::mobile()
            },
            ..hello()
        };
        let (a, b) = run(
            Handshake::initiate_ik(&alice, bob.public(), desktop).unwrap(),
            Handshake::respond(&bob, Pattern::IK, None, mobile).unwrap(),
        )
        .unwrap();
        assert_eq!(a.params, b.params);
        assert_eq!(a.params.interval_ms, 20_000);
        assert_eq!(a.params.mode, Mode::Udp);
    }

    #[test]
    fn incompatible_params_fail_on_both_sides() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let tcp = LocalHello {
            params: SessionParams {
                mode: Mode::Tcp,
                ..SessionParams::desktop()
            },
            ..hello()
        };
        let udp = LocalHello {
            params: SessionParams {
                mode: Mode::Udp,
                ..SessionParams::desktop()
            },
            ..hello()
        };
        let mut init = Handshake::initiate_ik(&alice, bob.public(), tcp).unwrap();
        let mut resp = Handshake::respond(&bob, Pattern::IK, None, udp).unwrap();
        resp.read_message(&init.write_message(0).unwrap(), 1)
            .unwrap();
        init.read_message(&resp.write_message(2).unwrap(), 3)
            .unwrap();
        assert!(matches!(init.finish(), Err(HandshakeError::Params(_))));
        assert!(matches!(resp.finish(), Err(HandshakeError::Params(_))));
    }

    #[test]
    fn ik_to_wrong_responder_fails() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let mallory = Identity::generate(1);
        let mut init = Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap();
        let mut resp = Handshake::respond(&mallory, Pattern::IK, None, hello()).unwrap();
        let msg = init.write_message(0).unwrap();
        assert!(matches!(
            resp.read_message(&msg, 1),
            Err(HandshakeError::Noise(_))
        ));
    }

    #[test]
    fn xx_unexpected_peer_rejected() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let mallory = Identity::generate(1);
        let init = Handshake::initiate_xx(&alice, Some(bob.public().sign_pub), hello()).unwrap();
        let resp = Handshake::respond(&mallory, Pattern::XX, None, hello()).unwrap();
        assert!(matches!(
            run(init, resp),
            Err(HandshakeError::UnexpectedPeer)
        ));
    }

    #[test]
    fn tampered_message_rejected() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let mut init = Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap();
        let mut resp = Handshake::respond(&bob, Pattern::IK, None, hello()).unwrap();
        let mut msg = init.write_message(0).unwrap();
        let last = msg.len() - 1;
        msg[last] ^= 0x01;
        assert!(matches!(
            resp.read_message(&msg, 1),
            Err(HandshakeError::Noise(_))
        ));
    }

    #[test]
    fn self_connection_rejected() {
        let alice = Identity::generate(1);
        let init = Handshake::initiate_ik(&alice, alice.public(), hello()).unwrap();
        let resp = Handshake::respond(&alice, Pattern::IK, None, hello()).unwrap();
        assert!(matches!(
            run(init, resp),
            Err(HandshakeError::SelfConnection)
        ));
    }

    #[test]
    fn out_of_order_calls_rejected() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let mut init = Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap();
        let mut resp = Handshake::respond(&bob, Pattern::IK, None, hello()).unwrap();
        assert!(matches!(
            resp.write_message(0),
            Err(HandshakeError::OutOfOrder)
        ));
        assert!(matches!(
            init.read_message(&[0; 48], 0),
            Err(HandshakeError::OutOfOrder)
        ));
        assert!(matches!(init.finish(), Err(HandshakeError::NotFinished)));
    }

    #[test]
    fn signaling_rejects_replay() {
        let alice = Identity::generate(1);
        let bob = Identity::generate(1);
        let (mut a, mut b) = run(
            Handshake::initiate_ik(&alice, bob.public(), hello()).unwrap(),
            Handshake::respond(&bob, Pattern::IK, None, hello()).unwrap(),
        )
        .unwrap();
        let ct = a.signaling.encrypt(b"bir kez").unwrap();
        b.signaling.decrypt(&ct).unwrap();
        assert!(b.signaling.decrypt(&ct).is_err());
    }

    #[test]
    fn clock_sample_math() {
        // Karşı tarafın saati ~4890 ms ileride, ağ gecikmesi 20 ms, işlem süresi 10 ms.
        let s = ClockSample {
            t1_local_send: 100,
            t2_remote_recv: 5_000,
            t3_remote_send: 5_010,
            t4_local_recv: 130,
        };
        assert_eq!(s.offset_ms(), 4_890);
        assert_eq!(s.rtt_ms(), 20);
    }

    /// Python ile hesaplanan SAS test vektörü.
    #[test]
    fn sas_vector() {
        let h: Vec<u8> = (0x10u8..0x30).collect();
        assert_eq!(Sas::from_handshake_hash(&h).to_string(), "245851");
    }

    #[test]
    fn hello_rejects_garbage() {
        assert!(Hello::decode(&[]).is_err());
        assert!(Hello::decode(&[HELLO_VERSION; 300]).is_err());
    }
}
