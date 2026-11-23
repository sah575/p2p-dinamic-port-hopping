//! Port, rol ve protokol çizelgesi — `docs/protocol-v2.md` §10.1.
//!
//! Tüm değerler adım başı PRF anahtarından (`pk[n]`, §6.3) türetilir:
//!
//! ```text
//! PRF(n, etiket, ...) = HMAC-SHA256(pk[n], etiket ‖ ...)
//! port(n, i, j)       = port_min + (u64_be(PRF(n, "port", i, j)[0..8]) mod aralık)
//! emerg(n, i, k)      = aynı formül, etiket "emerg"
//! leader(n)           = PRF(n, "role")[0] & 1
//! proto_roll(n)       = u64_be(PRF(n, "proto")[0..8]) mod 100
//! ```

use std::fmt;

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Adım başı PRF anahtarı (`pk[n]`).
#[derive(Clone)]
pub struct PortKey([u8; 32]);

impl PortKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    fn prf(&self, label: &[u8], parts: &[u8]) -> [u8; 32] {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.0)
            .expect("HMAC her uzunlukta anahtarı kabul eder");
        mac.update(label);
        mac.update(parts);
        mac.finalize().into_bytes().into()
    }
}

impl Drop for PortKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl fmt::Debug for PortKey {
    // Anahtar materyali asla loglanmaz.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PortKey(..)")
    }
}

/// Peer indeksi: PeerId'si sözlük sırasında küçük olan A (0), diğeri B (1). §4.1
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerIndex {
    A,
    B,
}

impl PeerIndex {
    pub fn as_u8(self) -> u8 {
        match self {
            PeerIndex::A => 0,
            PeerIndex::B => 1,
        }
    }

    pub fn other(self) -> Self {
        match self {
            PeerIndex::A => PeerIndex::B,
            PeerIndex::B => PeerIndex::A,
        }
    }
}

/// Kapalı port aralığı `[min, max]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortRange {
    min: u16,
    max: u16,
}

impl PortRange {
    /// Varsayılan aralık: işletim sistemlerinin geçici port aralıklarının altında. §6.5
    pub const DEFAULT: PortRange = PortRange {
        min: 20000,
        max: 32767,
    };

    pub fn new(min: u16, max: u16) -> Result<Self, InvalidPortRange> {
        if min < 1024 || min > max {
            return Err(InvalidPortRange { min, max });
        }
        Ok(Self { min, max })
    }

    pub fn min(&self) -> u16 {
        self.min
    }

    pub fn max(&self) -> u16 {
        self.max
    }

    /// Aralıktaki port sayısı.
    pub fn size(&self) -> u32 {
        u32::from(self.max - self.min) + 1
    }

    fn map(&self, digest: &[u8; 32]) -> u16 {
        let mut head = [0u8; 8];
        head.copy_from_slice(&digest[..8]);
        let offset = u64::from_be_bytes(head) % u64::from(self.size());
        // offset < size olduğu için min + offset <= max; taşma olmaz.
        self.min + offset as u16
    }
}

impl Default for PortRange {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPortRange {
    pub min: u16,
    pub max: u16,
}

impl fmt::Display for InvalidPortRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "geçersiz port aralığı {}-{} (1024 <= min <= max olmalı)",
            self.min, self.max
        )
    }
}

impl std::error::Error for InvalidPortRange {}

/// Bir peer'ın bu adımdaki portu. `attempt` 0 normal, 1..=3 bind hatası yedeği.
pub fn port(key: &PortKey, range: PortRange, peer: PeerIndex, attempt: u8) -> u16 {
    range.map(&key.prf(b"port", &[peer.as_u8(), attempt]))
}

/// Acil durum portu, `level` 1..=3. §12
pub fn emergency_port(key: &PortKey, range: PortRange, peer: PeerIndex, level: u8) -> u16 {
    range.map(&key.prf(b"emerg", &[peer.as_u8(), level]))
}

/// Bu adımın lideri (AUTO kararını veren taraf). §11
pub fn leader(key: &PortKey) -> PeerIndex {
    if key.prf(b"role", &[])[0] & 1 == 0 {
        PeerIndex::A
    } else {
        PeerIndex::B
    }
}

/// AUTO kararında kullanılan 0..100 aralığındaki sayı. §11.1
pub fn proto_roll(key: &PortKey) -> u8 {
    let digest = key.prf(b"proto", &[]);
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    (u64::from_be_bytes(head) % 100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test anahtarı: 0x00, 0x01, ..., 0x1f
    fn test_key() -> PortKey {
        let mut bytes = [0u8; 32];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = i as u8;
        }
        PortKey::from_bytes(bytes)
    }

    /// Diller arası test vektörleri (Python `hmac` ile bağımsız hesaplandı). §18
    #[test]
    fn test_vectors() {
        let k = test_key();
        let r = PortRange::DEFAULT;
        assert_eq!(port(&k, r, PeerIndex::A, 0), 22766);
        assert_eq!(port(&k, r, PeerIndex::A, 1), 23976);
        assert_eq!(port(&k, r, PeerIndex::B, 0), 20764);
        assert_eq!(port(&k, r, PeerIndex::B, 1), 23446);
        assert_eq!(emergency_port(&k, r, PeerIndex::A, 1), 24000);
        assert_eq!(emergency_port(&k, r, PeerIndex::A, 2), 30017);
        assert_eq!(emergency_port(&k, r, PeerIndex::A, 3), 21426);
        assert_eq!(emergency_port(&k, r, PeerIndex::B, 1), 29098);
        assert_eq!(emergency_port(&k, r, PeerIndex::B, 2), 25158);
        assert_eq!(emergency_port(&k, r, PeerIndex::B, 3), 26794);
        assert_eq!(leader(&k), PeerIndex::A);
        assert_eq!(proto_roll(&k), 23);
    }

    #[test]
    fn ports_stay_in_range() {
        let r = PortRange::new(40000, 40009).unwrap();
        for seed in 0..=255u8 {
            let k = PortKey::from_bytes([seed; 32]);
            for peer in [PeerIndex::A, PeerIndex::B] {
                let p = port(&k, r, peer, 0);
                assert!((r.min()..=r.max()).contains(&p));
            }
            assert!(proto_roll(&k) < 100);
        }
    }

    #[test]
    fn single_port_range() {
        let r = PortRange::new(25000, 25000).unwrap();
        assert_eq!(r.size(), 1);
        assert_eq!(port(&test_key(), r, PeerIndex::B, 2), 25000);
    }

    #[test]
    fn full_range_does_not_overflow() {
        let r = PortRange::new(1024, u16::MAX).unwrap();
        for seed in 0..=255u8 {
            let p = port(&PortKey::from_bytes([seed; 32]), r, PeerIndex::A, 0);
            assert!(p >= 1024);
        }
    }

    #[test]
    fn invalid_ranges_rejected() {
        assert!(PortRange::new(30000, 20000).is_err());
        assert!(PortRange::new(80, 9000).is_err());
    }

    #[test]
    fn debug_hides_key() {
        assert_eq!(format!("{:?}", test_key()), "PortKey(..)");
    }
}
