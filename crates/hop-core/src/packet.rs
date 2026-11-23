//! Paket formatı, şifreleme ve replay koruması — `docs/protocol-v2.md` §8.
//!
//! ```text
//! +----------------+----------------------------+-------------------+---------+
//! | flags (1 bayt) | packet_number (8 bayt, BE) | şifreli frame'ler | tag 16B |
//! +----------------+----------------------------+-------------------+---------+
//! flags: [7:6] sürüm (01) · [5:1] ayrılmış (0) · [0] anahtar fazı (adım & 1)
//! ```
//!
//! AEAD: ChaCha20-Poly1305, nonce = `0x00000000 ‖ packet_number (BE)`, AAD = 9 baytlık başlık.
//! `Opener::open` hata döndürdüğünde çağıran paketi **sessizce atar** (§8.3): cevap yok.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use thiserror::Error;

use crate::frame::{decode_frames, encode_frames, EncodeError, Frame};
use crate::keys::StepKeys;
use crate::schedule::PeerIndex;
use crate::wire::DecodeError;

pub const HEADER_LEN: usize = 9;
pub const TAG_LEN: usize = 16;
/// En küçük geçerli paket: başlık + en az 1 baytlık frame + tag.
pub const MIN_PACKET_LEN: usize = HEADER_LEN + 1 + TAG_LEN;
/// UDP yükü üst sınırı (IPv6 asgari MTU'su 1280'in altında; parçalanma olmaz).
pub const MAX_PACKET_LEN: usize = 1200;
/// Bir pakete sığan en fazla düz metin.
pub const MAX_PLAINTEXT_LEN: usize = MAX_PACKET_LEN - HEADER_LEN - TAG_LEN;

const VERSION_BITS: u8 = 0b0100_0000;
const VERSION_MASK: u8 = 0b1100_0000;
const RESERVED_MASK: u8 = 0b0011_1110;
const KEY_PHASE_MASK: u8 = 0b0000_0001;

/// Adımın anahtar fazı biti.
pub fn key_phase(step: u64) -> u8 {
    (step & 1) as u8
}

/// Şifresi çözülmeden okunabilen başlık.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub key_phase: u8,
    pub packet_number: u64,
}

impl Header {
    fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0] = VERSION_BITS | (self.key_phase & KEY_PHASE_MASK);
        out[1..].copy_from_slice(&self.packet_number.to_be_bytes());
        out
    }
}

/// Başlığı doğrulamadan okur. Geçiş anında hangi adımın anahtarının deneneceğini
/// seçmek için kullanılır (§10.2). Uzunluk/sürüm/ayrılmış bitler hatalıysa `None`.
pub fn peek_header(packet: &[u8]) -> Option<Header> {
    if !(MIN_PACKET_LEN..=MAX_PACKET_LEN).contains(&packet.len()) {
        return None;
    }
    let flags = packet[0];
    if flags & VERSION_MASK != VERSION_BITS || flags & RESERVED_MASK != 0 {
        return None;
    }
    let mut pn = [0u8; 8];
    pn.copy_from_slice(&packet[1..HEADER_LEN]);
    Some(Header {
        key_phase: flags & KEY_PHASE_MASK,
        packet_number: u64::from_be_bytes(pn),
    })
}

fn nonce(packet_number: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&packet_number.to_be_bytes());
    n
}

fn cipher(key: &[u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(Key::from_slice(key))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SealError {
    #[error(transparent)]
    Encode(#[from] EncodeError),
    #[error("paket {0} baytı aşıyor")]
    TooLarge(usize),
    #[error("bu adımın paket numaraları tükendi")]
    PacketNumberExhausted,
}

/// Paketin atılma sebebi. Hepsi aynı muameleyi görür: sessizce at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum OpenError {
    #[error("başlık veya uzunluk geçersiz")]
    BadHeader,
    #[error("anahtar fazı bu adıma ait değil")]
    WrongKeyPhase,
    #[error("tekrarlanan veya çok eski paket")]
    Replay,
    #[error("kimlik doğrulama başarısız")]
    Auth,
    #[error("frame'ler bozuk: {0}")]
    Frames(DecodeError),
}

/// Bir adım ve bir yön için paket şifreleyici.
pub struct Sealer {
    cipher: ChaCha20Poly1305,
    step: u64,
    next_pn: u64,
}

impl Sealer {
    /// `local` tarafının bu adımda göndereceği paketler için.
    pub fn new(keys: &StepKeys, local: PeerIndex) -> Self {
        Self {
            cipher: cipher(keys.send_key(local)),
            step: keys.step(),
            next_pn: 0,
        }
    }

    pub fn step(&self) -> u64 {
        self.step
    }

    /// Sıradaki paket numarası.
    pub fn next_packet_number(&self) -> u64 {
        self.next_pn
    }

    pub fn seal(&mut self, frames: &[Frame]) -> Result<Vec<u8>, SealError> {
        let plaintext = encode_frames(frames)?;
        self.seal_plaintext(plaintext)
    }

    /// Paketi toplam uzunluğu `bucket`'ın katı olacak şekilde padding ile büyütür
    /// (mesaj boyutunu gizlemek için, §14). Sonuç `MAX_PACKET_LEN`'i aşmaz.
    pub fn seal_padded(&mut self, frames: &[Frame], bucket: usize) -> Result<Vec<u8>, SealError> {
        let mut plaintext = encode_frames(frames)?;
        if frames.iter().any(|f| matches!(f, Frame::Padding(_))) {
            return Err(EncodeError::PaddingNotLast.into());
        }
        let overhead = HEADER_LEN + TAG_LEN;
        let total = plaintext.len() + overhead;
        if bucket > 0 {
            let target = total.div_ceil(bucket) * bucket;
            let target = target.min(MAX_PACKET_LEN).max(total);
            plaintext.resize(target - overhead, 0);
        }
        self.seal_plaintext(plaintext)
    }

    fn seal_plaintext(&mut self, plaintext: Vec<u8>) -> Result<Vec<u8>, SealError> {
        if plaintext.len() > MAX_PLAINTEXT_LEN {
            return Err(SealError::TooLarge(MAX_PACKET_LEN));
        }
        if self.next_pn == u64::MAX {
            return Err(SealError::PacketNumberExhausted);
        }
        let header = Header {
            key_phase: key_phase(self.step),
            packet_number: self.next_pn,
        }
        .encode();
        let ciphertext = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce(self.next_pn)),
                Payload {
                    msg: &plaintext,
                    aad: &header,
                },
            )
            .expect("ChaCha20-Poly1305 şifrelemesi bu boyutlarda başarısız olmaz");
        self.next_pn += 1;
        let mut packet = Vec::with_capacity(HEADER_LEN + ciphertext.len());
        packet.extend_from_slice(&header);
        packet.extend_from_slice(&ciphertext);
        Ok(packet)
    }
}

/// Çözülmüş paket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub packet_number: u64,
    pub frames: Vec<Frame>,
}

/// Bir adım ve bir yön için paket çözücü + replay penceresi.
pub struct Opener {
    cipher: ChaCha20Poly1305,
    step: u64,
    window: ReplayWindow,
}

impl Opener {
    /// `local` tarafının bu adımda alacağı paketler için.
    pub fn new(keys: &StepKeys, local: PeerIndex) -> Self {
        Self {
            cipher: cipher(keys.recv_key(local)),
            step: keys.step(),
            window: ReplayWindow::default(),
        }
    }

    pub fn step(&self) -> u64 {
        self.step
    }

    pub fn open(&mut self, packet: &[u8]) -> Result<Opened, OpenError> {
        let header = peek_header(packet).ok_or(OpenError::BadHeader)?;
        if header.key_phase != key_phase(self.step) {
            return Err(OpenError::WrongKeyPhase);
        }
        let pn = header.packet_number;
        if !self.window.check(pn) {
            return Err(OpenError::Replay);
        }
        let plaintext = self
            .cipher
            .decrypt(
                Nonce::from_slice(&nonce(pn)),
                Payload {
                    msg: &packet[HEADER_LEN..],
                    aad: &packet[..HEADER_LEN],
                },
            )
            .map_err(|_| OpenError::Auth)?;
        // Sadece doğrulanmış paketler pencereyi ilerletir.
        self.window.commit(pn);
        let frames = decode_frames(&plaintext).map_err(OpenError::Frames)?;
        Ok(Opened {
            packet_number: pn,
            frames,
        })
    }
}

/// 128 paketlik kayan replay penceresi (§8.3).
#[derive(Debug, Default, Clone)]
pub struct ReplayWindow {
    /// Görülen en büyük paket numarası.
    max: Option<u64>,
    /// bit i ⇒ `max − i` görüldü.
    seen: u128,
}

impl ReplayWindow {
    pub const SIZE: u64 = 128;

    /// `pn` kabul edilebilir mi? (Durumu değiştirmez.)
    pub fn check(&self, pn: u64) -> bool {
        match self.max {
            None => true,
            Some(max) if pn > max => true,
            Some(max) => {
                let diff = max - pn;
                diff < Self::SIZE && self.seen & (1u128 << diff) == 0
            }
        }
    }

    /// `pn`'i görüldü olarak işaretler. Önce `check` çağrılmış olmalıdır.
    pub fn commit(&mut self, pn: u64) {
        match self.max {
            Some(max) if pn <= max => {
                let diff = max - pn;
                if diff < Self::SIZE {
                    self.seen |= 1u128 << diff;
                }
            }
            Some(max) => {
                let shift = pn - max;
                self.seen = if shift >= Self::SIZE {
                    0
                } else {
                    self.seen << shift
                };
                self.seen |= 1;
                self.max = Some(pn);
            }
            None => {
                self.seen = 1;
                self.max = Some(pn);
            }
        }
    }
}

/// TCP modunda paket çerçeveleme: `u16 uzunluk ‖ paket` (§8.1).
pub fn tcp_frame(packet: &[u8]) -> Vec<u8> {
    debug_assert!(packet.len() <= MAX_PACKET_LEN);
    let mut out = Vec::with_capacity(2 + packet.len());
    out.extend_from_slice(&(packet.len() as u16).to_be_bytes());
    out.extend_from_slice(packet);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("TCP akışında geçersiz paket uzunluğu: {0}; bağlantı kapatılmalı")]
pub struct TcpFrameError(pub usize);

/// TCP akışından paketleri ayıklar.
#[derive(Debug, Default)]
pub struct TcpDeframer {
    buf: Vec<u8>,
}

impl TcpDeframer {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Tam bir paket varsa döndürür. Hata, akışın senkronunu kaybettiği anlamına gelir.
    pub fn next_packet(&mut self) -> Result<Option<Vec<u8>>, TcpFrameError> {
        if self.buf.len() < 2 {
            return Ok(None);
        }
        let len = usize::from(u16::from_be_bytes([self.buf[0], self.buf[1]]));
        if !(MIN_PACKET_LEN..=MAX_PACKET_LEN).contains(&len) {
            return Err(TcpFrameError(len));
        }
        if self.buf.len() < 2 + len {
            return Ok(None);
        }
        let packet = self.buf[2..2 + len].to_vec();
        self.buf.drain(..2 + len);
        Ok(Some(packet))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KeyChain, SessionSecret};
    use data_encoding::HEXLOWER;

    fn step_keys(step: u64) -> StepKeys {
        let mut chain = KeyChain::new(&SessionSecret::from_bytes([3; 32]));
        chain.advance_to(step).unwrap();
        chain.keys()
    }

    fn pair(step: u64) -> (Sealer, Opener) {
        let k = step_keys(step);
        (Sealer::new(&k, PeerIndex::A), Opener::new(&k, PeerIndex::B))
    }

    fn ping() -> Vec<Frame> {
        vec![Frame::Ping {
            id: 7,
            t_send: 1000,
        }]
    }

    #[test]
    fn seal_open_roundtrip() {
        let (mut s, mut o) = pair(4);
        let frames = vec![
            Frame::Msg {
                channel: 1,
                seq: 1,
                frag_idx: 0,
                frag_cnt: 1,
                data: "merhaba dünya".as_bytes().to_vec(),
            },
            Frame::Ack {
                cumulative: 2,
                largest: 3,
                delay_ms: 1,
                bitmap: 0,
            },
        ];
        let p = s.seal(&frames).unwrap();
        assert_eq!(
            p.len(),
            HEADER_LEN + 1 + 1 + 8 + 2 + 2 + 2 + 14 + 27 + TAG_LEN
        );
        let opened = o.open(&p).unwrap();
        assert_eq!(opened.packet_number, 0);
        assert_eq!(opened.frames, frames);
        // Düz metin pakette görünmüyor.
        assert!(!p.windows(7).any(|w| w == b"merhaba"));
    }

    #[test]
    fn direction_matters() {
        let k = step_keys(0);
        let mut a_send = Sealer::new(&k, PeerIndex::A);
        // A'nın kendi gönderdiğini kendi alıcısıyla açamaması gerekir (yönler ayrı anahtar).
        let mut a_recv = Opener::new(&k, PeerIndex::A);
        let p = a_send.seal(&ping()).unwrap();
        assert_eq!(a_recv.open(&p), Err(OpenError::Auth));
    }

    #[test]
    fn other_step_key_rejected() {
        let (mut s, _) = pair(2);
        let mut o4 = Opener::new(&step_keys(4), PeerIndex::B);
        let mut o3 = Opener::new(&step_keys(3), PeerIndex::B);
        let p = s.seal(&ping()).unwrap();
        // Aynı faz (çift) ama farklı anahtar → doğrulama hatası.
        assert_eq!(o4.open(&p), Err(OpenError::Auth));
        // Farklı faz → anahtar denenmeden reddedilir.
        assert_eq!(o3.open(&p), Err(OpenError::WrongKeyPhase));
    }

    #[test]
    fn tampering_detected() {
        let (mut s, mut o) = pair(0);
        let p = s.seal(&ping()).unwrap();
        for i in 0..p.len() {
            let mut bad = p.clone();
            bad[i] ^= 0x01;
            assert!(o.open(&bad).is_err(), "bayt {i} değişikliği fark edilmedi");
        }
        // Orijinal hâlâ açılabiliyor (hatalı denemeler pencereyi bozmadı).
        assert!(o.open(&p).is_ok());
    }

    #[test]
    fn replay_rejected() {
        let (mut s, mut o) = pair(0);
        let p0 = s.seal(&ping()).unwrap();
        let p1 = s.seal(&ping()).unwrap();
        o.open(&p1).unwrap();
        o.open(&p0).unwrap(); // sıra dışı ama yeni → kabul
        assert_eq!(o.open(&p0), Err(OpenError::Replay));
        assert_eq!(o.open(&p1), Err(OpenError::Replay));
    }

    #[test]
    fn too_old_rejected() {
        let (mut s, mut o) = pair(0);
        let old = s.seal(&ping()).unwrap();
        let mut last = Vec::new();
        for _ in 0..ReplayWindow::SIZE {
            last = s.seal(&ping()).unwrap();
        }
        o.open(&last).unwrap();
        assert_eq!(o.open(&old), Err(OpenError::Replay));
    }

    #[test]
    fn replay_window_logic() {
        let mut w = ReplayWindow::default();
        for pn in [5, 3, 130, 4] {
            assert!(w.check(pn));
            w.commit(pn);
        }
        assert!(!w.check(5));
        assert!(!w.check(130));
        assert!(!w.check(2)); // 130 − 2 = 128 → pencere dışı
        assert!(w.check(129));
        w.commit(1_000);
        assert!(!w.check(130));
        assert!(w.check(999));
    }

    #[test]
    fn header_rules() {
        let (mut s, _) = pair(1);
        let p = s.seal(&ping()).unwrap();
        assert_eq!(
            peek_header(&p),
            Some(Header {
                key_phase: 1,
                packet_number: 0
            })
        );
        let mut reserved = p.clone();
        reserved[0] |= 0b10;
        assert_eq!(peek_header(&reserved), None);
        let mut version = p.clone();
        version[0] ^= 0b1100_0000;
        assert_eq!(peek_header(&version), None);
        assert_eq!(peek_header(&p[..MIN_PACKET_LEN - 1]), None);
        assert_eq!(peek_header(&[0x40; MAX_PACKET_LEN + 1]), None);
    }

    #[test]
    fn size_limits() {
        let (mut s, mut o) = pair(0);
        let fits = vec![Frame::Datagram(vec![
            0xAB;
            MAX_PLAINTEXT_LEN
                - crate::frame::DATAGRAM_OVERHEAD
        ])];
        let p = s.seal(&fits).unwrap();
        assert_eq!(p.len(), MAX_PACKET_LEN);
        assert_eq!(o.open(&p).unwrap().frames, fits);

        let too_big = vec![Frame::Datagram(vec![
            0;
            MAX_PLAINTEXT_LEN
                - crate::frame::DATAGRAM_OVERHEAD
                + 1
        ])];
        assert_eq!(s.seal(&too_big), Err(SealError::TooLarge(MAX_PACKET_LEN)));
    }

    #[test]
    fn padding_to_bucket() {
        let (mut s, mut o) = pair(0);
        let p = s.seal_padded(&ping(), 256).unwrap();
        assert_eq!(p.len(), 256);
        let frames = o.open(&p).unwrap().frames;
        assert_eq!(frames[0], ping()[0]);
        assert!(matches!(frames[1], Frame::Padding(_)));

        // Kova MAX_PACKET_LEN'i aşarsa üst sınırda durur.
        let p = s.seal_padded(&ping(), 4096).unwrap();
        assert_eq!(p.len(), MAX_PACKET_LEN);
    }

    #[test]
    fn tcp_deframing() {
        let (mut s, _) = pair(0);
        let a = s.seal(&ping()).unwrap();
        let b = s.seal(&ping()).unwrap();
        let mut stream = tcp_frame(&a);
        stream.extend(tcp_frame(&b));

        let mut d = TcpDeframer::default();
        // Bayt bayt besleme: parçalı gelen TCP verisi.
        let mut out = Vec::new();
        for byte in stream {
            d.push(&[byte]);
            while let Some(p) = d.next_packet().unwrap() {
                out.push(p);
            }
        }
        assert_eq!(out, vec![a, b]);

        let mut bad = TcpDeframer::default();
        bad.push(&[0, 3, 1, 2, 3]);
        assert_eq!(bad.next_packet(), Err(TcpFrameError(3)));
    }

    /// Diller arası test vektörü: Python `cryptography` ile üretildi. §18
    #[test]
    fn packet_test_vector() {
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = 0x60 + i as u8;
        }
        let mut s = Sealer {
            cipher: cipher(&key),
            step: 3,
            next_pn: 5,
        };
        let p = s.seal(&ping()).unwrap();
        assert_eq!(HEXLOWER.encode(&p), PACKET_VECTOR);
    }

    const PACKET_VECTOR: &str =
        "4100000000000000054e9f90f122566dc09738ec1d65b0910a44ce8a5ee50bc3c6cea7c5e942";
}
