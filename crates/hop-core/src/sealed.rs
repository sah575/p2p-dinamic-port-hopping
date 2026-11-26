//! Cihazda saklanan veriyi şifreleme (Faz 5.2): XChaCha20-Poly1305, rastgele 24 baytlık
//! nonce (rastgele nonce ile çakışma olasılığı ihmal edilebilir).
//!
//! ```text
//! "HOPS1" ‖ nonce[24] ‖ şifreli metin + etiket[16]
//! ```
//!
//! Anahtar [`crate::identity::Identity::storage_key`] ile türetilir.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use thiserror::Error;

use crate::wire::random_bytes;

/// Dosya başı (şifresiz eski dosyaları ayırmak için).
pub const MAGIC: &[u8; 5] = b"HOPS1";
const NONCE: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SealError {
    #[error("şifreli veri değil")]
    NotSealed,
    #[error("şifreli veri çözülemedi (anahtar yanlış ya da veri bozuk)")]
    Corrupt,
}

/// `aad`: verinin bağlamı (ör. dosya adı) — başka yere taşınan veri açılmaz.
pub fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE] = random_bytes();
    let ct = XChaCha20Poly1305::new(key.into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("XChaCha20-Poly1305 şifreleme başarısız olmaz");
    let mut out = Vec::with_capacity(MAGIC.len() + NONCE + ct.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    out
}

pub fn is_sealed(data: &[u8]) -> bool {
    data.starts_with(MAGIC)
}

pub fn open(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Vec<u8>, SealError> {
    let rest = data.strip_prefix(MAGIC).ok_or(SealError::NotSealed)?;
    if rest.len() < NONCE + 16 {
        return Err(SealError::Corrupt);
    }
    let (nonce, ct) = rest.split_at(NONCE);
    XChaCha20Poly1305::new(key.into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| SealError::Corrupt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    #[test]
    fn roundtrip_and_tamper() {
        let id = Identity::from_secrets(&[1; 32], &[2; 32], 1);
        let k = id.storage_key("outbox");
        let sealed = seal(&k, b"outbox/ALI", b"gizli mesaj");
        assert!(is_sealed(&sealed));
        assert!(!sealed.windows(5).any(|w| w == b"gizli"));
        assert_eq!(open(&k, b"outbox/ALI", &sealed).unwrap(), b"gizli mesaj");
        // Başka bağlam, başka anahtar, bozulmuş veri, şifresiz veri.
        assert_eq!(open(&k, b"outbox/VELI", &sealed), Err(SealError::Corrupt));
        let other = Identity::from_secrets(&[3; 32], &[2; 32], 1).storage_key("outbox");
        assert_eq!(
            open(&other, b"outbox/ALI", &sealed),
            Err(SealError::Corrupt)
        );
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(open(&k, b"outbox/ALI", &bad), Err(SealError::Corrupt));
        assert_eq!(open(&k, b"", b"duz metin"), Err(SealError::NotSealed));
        assert_eq!(open(&k, b"", &sealed[..20]), Err(SealError::Corrupt));
        // Aynı veri her seferinde farklı şifrelenir (rastgele nonce).
        assert_ne!(seal(&k, b"x", b"a"), seal(&k, b"x", b"a"));
    }

    #[test]
    fn storage_keys_differ_by_label_and_identity() {
        let a = Identity::from_secrets(&[1; 32], &[2; 32], 1);
        assert_ne!(*a.storage_key("outbox"), *a.storage_key("archive"));
        assert_eq!(*a.storage_key("outbox"), *a.storage_key("outbox"));
        let b = Identity::from_secrets(&[9; 32], &[2; 32], 1);
        assert_ne!(*a.storage_key("outbox"), *b.storage_key("outbox"));
    }
}
