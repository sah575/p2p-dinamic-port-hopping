//! Oturum anahtarı ve adım anahtar zinciri — `docs/protocol-v2.md` §6.3.
//!
//! ```text
//! S           = HKDF-Extract(salt = h, IKM = k1 ‖ k2 ‖ r_i ‖ r_r)
//! chain_0     = HKDF-Expand(S, "hop/v2 chain", 32)
//! chain_{n+1} = HKDF-Expand(chain_n, "hop/v2 next", 32)
//! k_AB[n]     = HKDF-Expand(chain_n, "hop/v2 data A->B", 32)
//! k_BA[n]     = HKDF-Expand(chain_n, "hop/v2 data B->A", 32)
//! pk[n]       = HKDF-Expand(chain_n, "hop/v2 ports", 32)
//! ```
//!
//! Zincir yalnızca ileri gider ve eski halkalar üzerine yazılarak silinir; bu yüzden
//! o an ele geçirilen durum geçmiş adımların anahtarlarını vermez (oturum içi forward secrecy).
//!
//! **Anahtar yenileme** (§6.3, DH ratchet): oturum içinde taze X25519 değişimiyle
//!
//! ```text
//! R           = HKDF-Expand(S, "hop/v2 rekey root", 32)
//! S'          = HKDF-Extract(salt = R, IKM = DH(e_A, e_B) ‖ epk_A ‖ epk_B)
//! zincir'     = S'den yeni zincir; adım indeksi = adım − etkin_adım
//! R'          = HKDF-Expand(S', "hop/v2 rekey root", 32)
//! ```
//!
//! `R` eski oturuma bağlar (kimlik doğrulaması korunur), taze DH ise ele geçirme sonrası
//! güvenliği sağlar.

use std::fmt;

use hkdf::Hkdf;
use sha2::Sha256;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::schedule::{PeerIndex, PortKey};

/// Bir oturumdaki en fazla adım sayısı; sonrasında yeni el sıkışma gerekir. §6.3
pub const MAX_SESSION_STEPS: u64 = 1 << 20;

/// Tek seferde ileri sarılabilecek en fazla adım (bozuk saat/girdiye karşı koruma).
pub const MAX_STEP_JUMP: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeyChainError {
    #[error("adım geriye gidemez: mevcut {current}, istenen {requested}")]
    Backwards { current: u64, requested: u64 },
    #[error("adım atlaması çok büyük: mevcut {current}, istenen {requested}")]
    JumpTooLarge { current: u64, requested: u64 },
    #[error("oturum en fazla {MAX_SESSION_STEPS} adım sürebilir; yeniden el sıkışma gerekli")]
    SessionExpired,
}

fn expand(prk: &[u8; 32], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let hk = Hkdf::<Sha256>::from_prk(prk).expect("32 baytlık PRK her zaman geçerlidir");
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(info, out.as_mut())
        .expect("32 bayt çıktı HKDF sınırı içinde");
    out
}

/// El sıkışmadan türetilen oturum sırrı `S`.
pub struct SessionSecret(Zeroizing<[u8; 32]>);

impl SessionSecret {
    /// `h`: Noise handshake hash, `(k1, k2)`: Noise `Split()`, `r_i`/`r_r`: el sıkışmadaki
    /// başlatan/karşı taraf rastgele değerleri.
    pub(crate) fn derive(
        h: &[u8],
        k1: &[u8; 32],
        k2: &[u8; 32],
        r_i: &[u8; 32],
        r_r: &[u8; 32],
    ) -> Self {
        let mut ikm = Zeroizing::new([0u8; 128]);
        ikm[..32].copy_from_slice(k1);
        ikm[32..64].copy_from_slice(k2);
        ikm[64..96].copy_from_slice(r_i);
        ikm[96..].copy_from_slice(r_r);
        let (prk, _) = Hkdf::<Sha256>::extract(Some(h), ikm.as_ref());
        let mut s = Zeroizing::new([0u8; 32]);
        s.copy_from_slice(&prk);
        Self(s)
    }

    /// Oturum sırrından etiketle ayrılmış bir anahtar (ör. `b"hop/v2 probe"`). Etiketler
    /// zincirinkilerden farklı olmalı.
    pub(crate) fn expand_label(&self, label: &[u8]) -> Zeroizing<[u8; 32]> {
        expand(&self.0, label)
    }

    /// Testler ve fuzzing için: sabit bir oturum sırrı.
    #[cfg(any(test, fuzzing))]
    #[doc(hidden)]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    #[cfg(test)]
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SessionSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionSecret(..)")
    }
}

/// İleri giden adım anahtar zinciri.
pub struct KeyChain {
    /// Bu zincirin başladığı adım (yenilemeden sonra > 0).
    base: u64,
    step: u64,
    chain: Zeroizing<[u8; 32]>,
    /// Bir sonraki anahtar yenilemesinin tuzu (`R`).
    rekey_root: Zeroizing<[u8; 32]>,
}

impl KeyChain {
    /// Adım 0'da başlayan zincir.
    pub fn new(secret: &SessionSecret) -> Self {
        Self::from_secret(&secret.0, 0)
    }

    fn from_secret(s: &[u8; 32], base: u64) -> Self {
        Self {
            base,
            step: base,
            chain: expand(s, b"hop/v2 chain"),
            rekey_root: expand(s, b"hop/v2 rekey root"),
        }
    }

    /// DH ratchet: `shared` = X25519(e_yerel, epk_karşı); `epk_a`/`epk_b` A ve B'nin geçici
    /// açık anahtarları. Dönen zincir `base_step`'te başlar.
    pub fn rekeyed(
        &self,
        shared: &[u8; 32],
        epk_a: &[u8; 32],
        epk_b: &[u8; 32],
        base_step: u64,
    ) -> Self {
        let mut ikm = Zeroizing::new([0u8; 96]);
        ikm[..32].copy_from_slice(shared);
        ikm[32..64].copy_from_slice(epk_a);
        ikm[64..].copy_from_slice(epk_b);
        let (prk, _) = Hkdf::<Sha256>::extract(Some(self.rekey_root.as_ref()), ikm.as_ref());
        let mut s = Zeroizing::new([0u8; 32]);
        s.copy_from_slice(&prk);
        Self::from_secret(&s, base_step)
    }

    /// Bu zincirin başladığı adım.
    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn step(&self) -> u64 {
        self.step
    }

    /// Mevcut adımın anahtarları.
    pub fn keys(&self) -> StepKeys {
        StepKeys {
            step: self.step,
            a_to_b: expand(&self.chain, b"hop/v2 data A->B"),
            b_to_a: expand(&self.chain, b"hop/v2 data B->A"),
            ports: PortKey::from_bytes(*expand(&self.chain, b"hop/v2 ports")),
        }
    }

    /// Zinciri `step`'e kadar ilerletir; aradaki halkalar silinir.
    pub fn advance_to(&mut self, step: u64) -> Result<(), KeyChainError> {
        let current = self.step;
        if step < current {
            return Err(KeyChainError::Backwards {
                current,
                requested: step,
            });
        }
        if step - self.base >= MAX_SESSION_STEPS {
            return Err(KeyChainError::SessionExpired);
        }
        if step - current > MAX_STEP_JUMP {
            return Err(KeyChainError::JumpTooLarge {
                current,
                requested: step,
            });
        }
        for _ in current..step {
            self.chain = expand(&self.chain, b"hop/v2 next");
        }
        self.step = step;
        Ok(())
    }
}

impl fmt::Debug for KeyChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyChain")
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

/// Tek bir adımın anahtarları. Adım + tolerans süresi bitince düşürülmelidir (drop = silme).
pub struct StepKeys {
    step: u64,
    a_to_b: Zeroizing<[u8; 32]>,
    b_to_a: Zeroizing<[u8; 32]>,
    ports: PortKey,
}

impl StepKeys {
    pub fn step(&self) -> u64 {
        self.step
    }

    /// `local` tarafının göndermede kullanacağı AEAD anahtarı.
    pub fn send_key(&self, local: PeerIndex) -> &[u8; 32] {
        match local {
            PeerIndex::A => &self.a_to_b,
            PeerIndex::B => &self.b_to_a,
        }
    }

    /// `local` tarafının almada kullanacağı AEAD anahtarı.
    pub fn recv_key(&self, local: PeerIndex) -> &[u8; 32] {
        self.send_key(local.other())
    }

    /// Port/rol/protokol çizelgesi için PRF anahtarı (`pk[n]`).
    pub fn ports(&self) -> &PortKey {
        &self.ports
    }
}

impl fmt::Debug for StepKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepKeys")
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{port, PortRange};
    use data_encoding::HEXLOWER;

    fn seq(base: u8) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, b) in out.iter_mut().enumerate() {
            *b = base.wrapping_add(i as u8);
        }
        out
    }

    fn hex(s: &str) -> [u8; 32] {
        HEXLOWER.decode(s.as_bytes()).unwrap().try_into().unwrap()
    }

    fn vector_secret() -> SessionSecret {
        SessionSecret::derive(&seq(0x10), &seq(0x20), &seq(0x30), &seq(0x40), &seq(0x50))
    }

    /// Diller arası test vektörleri (Python `hmac` ile bağımsız HKDF uygulaması). §18
    #[test]
    fn test_vectors() {
        let s = vector_secret();
        assert_eq!(
            s.as_bytes(),
            &hex("f3a5944f2133753c5d15e43485238997ca10e4057acbd204c4229d47b497eaf2")
        );

        let mut chain = KeyChain::new(&s);
        let k0 = chain.keys();
        assert_eq!(
            k0.send_key(PeerIndex::A),
            &hex("0356ecf15f4574fff9815383ae025df0418f72c032d4148322a82457812181ca")
        );
        assert_eq!(
            k0.send_key(PeerIndex::B),
            &hex("803e2044fbba9017a6a7a0b290a0cd249cd55035422ff64fd416a25d570e46fa")
        );
        assert_eq!(port(k0.ports(), PortRange::DEFAULT, PeerIndex::A, 0), 24788);

        chain.advance_to(1).unwrap();
        let k1 = chain.keys();
        assert_eq!(
            k1.send_key(PeerIndex::A),
            &hex("4e8024c1f59931776a9eb2328c06dbe8029affafbf65d9bf88cc4a94f34b2777")
        );
        assert_eq!(
            k1.send_key(PeerIndex::B),
            &hex("ac3fc6f28f307190d700c958af79b2655b74093b796780198d6643b8e179b16e")
        );
        assert_eq!(port(k1.ports(), PortRange::DEFAULT, PeerIndex::A, 0), 30269);
    }

    #[test]
    fn send_and_recv_keys_mirror() {
        let k = KeyChain::new(&SessionSecret::from_bytes([7; 32])).keys();
        assert_eq!(k.send_key(PeerIndex::A), k.recv_key(PeerIndex::B));
        assert_eq!(k.send_key(PeerIndex::B), k.recv_key(PeerIndex::A));
        assert_ne!(k.send_key(PeerIndex::A), k.send_key(PeerIndex::B));
    }

    #[test]
    fn jumping_equals_stepping() {
        let s = SessionSecret::from_bytes([9; 32]);
        let mut stepwise = KeyChain::new(&s);
        for n in 1..=5 {
            stepwise.advance_to(n).unwrap();
        }
        let mut jumped = KeyChain::new(&s);
        jumped.advance_to(5).unwrap();
        assert_eq!(
            stepwise.keys().send_key(PeerIndex::A),
            jumped.keys().send_key(PeerIndex::A)
        );
    }

    #[test]
    fn steps_have_distinct_keys() {
        let mut c = KeyChain::new(&SessionSecret::from_bytes([1; 32]));
        let k0 = *c.keys().send_key(PeerIndex::A);
        c.advance_to(1).unwrap();
        assert_ne!(&k0, c.keys().send_key(PeerIndex::A));
    }

    #[test]
    fn advance_limits() {
        let mut c = KeyChain::new(&SessionSecret::from_bytes([1; 32]));
        c.advance_to(3).unwrap();
        assert_eq!(c.advance_to(3), Ok(()));
        assert!(matches!(
            c.advance_to(2),
            Err(KeyChainError::Backwards { .. })
        ));
        assert!(matches!(
            c.advance_to(3 + MAX_STEP_JUMP + 1),
            Err(KeyChainError::JumpTooLarge { .. })
        ));
        assert_eq!(
            c.advance_to(MAX_SESSION_STEPS),
            Err(KeyChainError::SessionExpired)
        );
        assert_eq!(c.step(), 3);
    }

    /// Anahtar yenileme türetmesi — Python ile bağımsız hesaplandı.
    #[test]
    fn rekey_test_vectors() {
        let chain = KeyChain::new(&vector_secret());
        assert_eq!(
            chain.rekey_root.as_ref(),
            &hex("884e93411c6da87d4a1d7adba26e5d05326e88843265573b55aa94f61f903013")
        );
        let next = chain.rekeyed(&seq(0x60), &seq(0x70), &seq(0x80), 100);
        assert_eq!((next.base(), next.step()), (100, 100));
        let k = next.keys();
        assert_eq!(k.step(), 100);
        assert_eq!(
            k.send_key(PeerIndex::A),
            &hex("178124c4099ff3931f4ce74e8dec617822428305b9518e3b91cd4121472ab5fa")
        );
        assert_eq!(
            next.rekey_root.as_ref(),
            &hex("52919aa88af028bc606b80eaaeb2854839c00226e5d662961d305445246a1739")
        );
    }

    #[test]
    fn rekeyed_chain_limits_are_relative_to_base() {
        let chain = KeyChain::new(&SessionSecret::from_bytes([1; 32]));
        let mut next = chain.rekeyed(&[2; 32], &[3; 32], &[4; 32], MAX_SESSION_STEPS - 10);
        // Eski zincir için sınır olan adım, yeni zincirde sorun değil.
        next.advance_to(MAX_SESSION_STEPS + 5).unwrap();
        assert!(matches!(
            next.advance_to(5),
            Err(KeyChainError::Backwards { .. })
        ));
        // Farklı DH → farklı anahtarlar.
        let other = chain.rekeyed(&[9; 32], &[3; 32], &[4; 32], MAX_SESSION_STEPS - 10);
        let a = chain.rekeyed(&[2; 32], &[3; 32], &[4; 32], MAX_SESSION_STEPS - 10);
        assert_ne!(
            a.keys().send_key(PeerIndex::A),
            other.keys().send_key(PeerIndex::A)
        );
    }

    #[test]
    fn debug_hides_keys() {
        let s = SessionSecret::from_bytes([1; 32]);
        assert_eq!(format!("{s:?}"), "SessionSecret(..)");
        let k = KeyChain::new(&s).keys();
        assert_eq!(format!("{k:?}"), "StepKeys { step: 0, .. }");
    }
}
