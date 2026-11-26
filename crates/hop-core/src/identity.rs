//! Cihaz kimliği, cihaz sertifikası ve PeerId — `docs/protocol-v2.md` §4.1.
//!
//! Her cihazın iki anahtarı vardır:
//! - `id_sign` (Ed25519): uzun ömürlü kimlik, sertifika imzalar.
//! - `noise_static` (X25519): Noise el sıkışmasındaki statik anahtar.
//!
//! `DeviceCert`, ikinci anahtarın birinciye ait olduğunu imzayla bağlar.

use std::fmt;
use std::str::FromStr;

use data_encoding::BASE32_NOPAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};
use zeroize::Zeroizing;

use crate::schedule::PeerIndex;
use crate::wire::{random_bytes, DecodeError, Reader, Writer};

const CERT_CONTEXT: &[u8] = b"hop/v2 device-cert";

/// PeerId uzunluğu (base32 karakter, ~130 bit).
pub const PEER_ID_LEN: usize = 26;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdentityError {
    #[error("geçersiz Ed25519 açık anahtarı")]
    InvalidSigningKey,
    #[error("cihaz sertifikası imzası geçersiz")]
    BadCertSignature,
    #[error("geçersiz PeerId: {0}")]
    InvalidPeerId(String),
    #[error(transparent)]
    Decode(#[from] DecodeError),
}

/// `noise_static` açık anahtarını kimliğe bağlayan imzalı sertifika.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceCert {
    pub noise_static_pub: [u8; 32],
    /// Unix zamanı (saniye).
    pub created_at: u64,
    pub sig: [u8; 64],
}

impl DeviceCert {
    fn signed_message(noise_static_pub: &[u8; 32], created_at: u64) -> Vec<u8> {
        Writer::new()
            .bytes(CERT_CONTEXT)
            .bytes(noise_static_pub)
            .u64(created_at)
            .finish()
    }

    fn sign(signing: &SigningKey, noise_static_pub: [u8; 32], created_at: u64) -> Self {
        let msg = Self::signed_message(&noise_static_pub, created_at);
        Self {
            noise_static_pub,
            created_at,
            sig: signing.sign(&msg).to_bytes(),
        }
    }
}

impl fmt::Debug for DeviceCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCert")
            .field("noise_static_pub", &hex_prefix(&self.noise_static_pub))
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

/// Karşı tarafa gösterilen kimlik: kişi listesinde saklanan da budur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicIdentity {
    pub sign_pub: [u8; 32],
    pub cert: DeviceCert,
}

impl PublicIdentity {
    /// Kodlanmış uzunluk: 32 + 32 + 8 + 64.
    pub const ENCODED_LEN: usize = 136;

    /// Sertifika imzasını `sign_pub` ile doğrular.
    pub fn verify(&self) -> Result<(), IdentityError> {
        let key = VerifyingKey::from_bytes(&self.sign_pub)
            .map_err(|_| IdentityError::InvalidSigningKey)?;
        let msg = DeviceCert::signed_message(&self.cert.noise_static_pub, self.cert.created_at);
        key.verify_strict(&msg, &Signature::from_bytes(&self.cert.sig))
            .map_err(|_| IdentityError::BadCertSignature)
    }

    pub fn peer_id(&self) -> PeerId {
        PeerId::from_sign_pub(&self.sign_pub)
    }

    pub(crate) fn encode_into(&self, w: &mut Writer) {
        w.bytes(&self.sign_pub)
            .bytes(&self.cert.noise_static_pub)
            .u64(self.cert.created_at)
            .bytes(&self.cert.sig);
    }

    pub(crate) fn decode_from(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            sign_pub: r.array()?,
            cert: DeviceCert {
                noise_static_pub: r.array()?,
                created_at: r.u64()?,
                sig: r.array()?,
            },
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        self.encode_into(&mut w);
        w.finish()
    }

    pub fn decode(data: &[u8]) -> Result<Self, IdentityError> {
        let mut r = Reader::new(data);
        let id = Self::decode_from(&mut r)?;
        r.finish()?;
        Ok(id)
    }
}

/// Bu cihazın gizli anahtarlarını da içeren kimliği.
pub struct Identity {
    signing: SigningKey,
    noise_private: Zeroizing<[u8; 32]>,
    public: PublicIdentity,
}

/// Güvenli depoya (Keychain/Keystore) yazılacak gizli materyal. §16
pub struct IdentitySecrets {
    pub sign_seed: Zeroizing<[u8; 32]>,
    pub noise_private: Zeroizing<[u8; 32]>,
    pub created_at: u64,
}

impl Identity {
    /// Yeni kimlik üretir. `created_at`: Unix zamanı (saniye).
    pub fn generate(created_at: u64) -> Self {
        let sign_seed = Zeroizing::new(random_bytes::<32>());
        let noise_private = Zeroizing::new(random_bytes::<32>());
        Self::from_secrets(&sign_seed, &noise_private, created_at)
    }

    /// Depodan okunan gizli anahtarlardan kimliği yeniden kurar.
    pub fn from_secrets(sign_seed: &[u8; 32], noise_private: &[u8; 32], created_at: u64) -> Self {
        let signing = SigningKey::from_bytes(sign_seed);
        let noise_pub = X25519Public::from(&StaticSecret::from(*noise_private)).to_bytes();
        let cert = DeviceCert::sign(&signing, noise_pub, created_at);
        let public = PublicIdentity {
            sign_pub: signing.verifying_key().to_bytes(),
            cert,
        };
        Self {
            signing,
            noise_private: Zeroizing::new(*noise_private),
            public,
        }
    }

    pub fn export_secrets(&self) -> IdentitySecrets {
        IdentitySecrets {
            sign_seed: Zeroizing::new(self.signing.to_bytes()),
            noise_private: self.noise_private.clone(),
            created_at: self.public.cert.created_at,
        }
    }

    pub fn public(&self) -> &PublicIdentity {
        &self.public
    }

    /// Bu cihazda veri saklamak için anahtar (Faz 5.2: şifreli giden kutusu, arşiv).
    /// Kimlik sırrından HKDF ile türetilir; `label` farklı kullanımları ayırır. Kimlik
    /// zaten işletim sisteminin anahtar zincirinde durduğu için ek bir sır gerekmez.
    pub fn storage_key(&self, label: &str) -> Zeroizing<[u8; 32]> {
        let seed = Zeroizing::new(self.signing.to_bytes());
        let hk = hkdf::Hkdf::<Sha256>::new(Some(b"hop/v2 storage"), seed.as_ref());
        let mut out = Zeroizing::new([0u8; 32]);
        hk.expand(label.as_bytes(), out.as_mut())
            .expect("32 bayt HKDF sınırının altında");
        out
    }

    pub fn peer_id(&self) -> PeerId {
        self.public.peer_id()
    }

    /// Rendezvous sunucusuna kimlik kanıtı vb. için imza. §6.1
    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        self.signing.sign(msg).to_bytes()
    }

    pub(crate) fn noise_private(&self) -> &[u8; 32] {
        &self.noise_private
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("peer_id", &self.peer_id())
            .finish_non_exhaustive()
    }
}

/// `base32(SHA-256(id_sign_pub))` ilk 26 karakter.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(String);

impl PeerId {
    pub fn from_sign_pub(sign_pub: &[u8; 32]) -> Self {
        let digest = Sha256::digest(sign_pub);
        let mut s = BASE32_NOPAD.encode(&digest);
        s.truncate(PEER_ID_LEN);
        Self(s)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Kullanıcıya gösterim için dörtlü gruplar: `K7QF-M2XA-…`.
    pub fn grouped(&self) -> String {
        let chars: Vec<char> = self.0.chars().collect();
        chars
            .chunks(4)
            .map(|c| c.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("-")
    }

    /// Bu cihazın karşı tarafa göre indeksi (A = sözlük sırasında küçük olan).
    /// Aynı PeerId ise `None` (kendine bağlanma).
    pub fn index_against(&self, remote: &PeerId) -> Option<PeerIndex> {
        match self.cmp(remote) {
            std::cmp::Ordering::Less => Some(PeerIndex::A),
            std::cmp::Ordering::Greater => Some(PeerIndex::B),
            std::cmp::Ordering::Equal => None,
        }
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.0)
    }
}

impl FromStr for PeerId {
    type Err = IdentityError;

    /// Gruplu (`-` içeren) veya düz biçimi kabul eder.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let plain: String = s
            .chars()
            .filter(|c| *c != '-')
            .collect::<String>()
            .to_uppercase();
        let valid = plain.len() == PEER_ID_LEN
            && plain
                .chars()
                .all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c));
        if valid {
            Ok(Self(plain))
        } else {
            Err(IdentityError::InvalidPeerId(s.to_owned()))
        }
    }
}

fn hex_prefix(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        + ".."
}

/// Güvenlik numarası basamak sayısı (5'li gruplar).
pub const SAFETY_NUMBER_DIGITS: usize = 25;

/// İki kimliğin güvenlik numarası (`docs/FAZ2-PLAN.md` §4): iki tarafta aynı görünür,
/// telefonda ya da yüz yüze karşılaştırılır. Yalnızca imza anahtarlarına bağlıdır;
/// sıra fark etmez.
///
/// `SHA-256("hop/v2 safety number" ‖ küçük sign_pub ‖ büyük sign_pub)`'ın ilk 25 baytı, 5'er
/// baytlık parçalar halinde `u40 mod 100000` → 25 hane (~83 bit). 12 hane (~40 bit)
/// planlanmıştı; o boyda bir numara, numarası tutan bir anahtar bulana kadar anahtar üreterek
/// makul bir donanımla aşılabilir.
pub fn safety_number(a: &PublicIdentity, b: &PublicIdentity) -> String {
    let (lo, hi) = if a.sign_pub <= b.sign_pub {
        (&a.sign_pub, &b.sign_pub)
    } else {
        (&b.sign_pub, &a.sign_pub)
    };
    let mut h = Sha256::new();
    h.update(b"hop/v2 safety number");
    h.update(lo);
    h.update(hi);
    let digest = h.finalize();
    let groups: Vec<String> = digest[..25]
        .chunks(5)
        .map(|c| {
            let v = c.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
            format!("{:05}", v % 100_000)
        })
        .collect();
    groups.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_identity_verifies() {
        let id = Identity::generate(1_700_000_000);
        id.public().verify().unwrap();
        assert_eq!(id.peer_id().as_str().len(), PEER_ID_LEN);
    }

    #[test]
    fn secrets_roundtrip() {
        let id = Identity::generate(1);
        let s = id.export_secrets();
        let again = Identity::from_secrets(&s.sign_seed, &s.noise_private, s.created_at);
        assert_eq!(id.public(), again.public());
    }

    #[test]
    fn tampered_cert_rejected() {
        let id = Identity::generate(1);
        let mut public = id.public().clone();
        public.cert.noise_static_pub[0] ^= 1;
        assert_eq!(public.verify(), Err(IdentityError::BadCertSignature));

        let mut public = id.public().clone();
        public.cert.created_at += 1;
        assert_eq!(public.verify(), Err(IdentityError::BadCertSignature));
    }

    #[test]
    fn cert_from_other_identity_rejected() {
        let a = Identity::generate(1);
        let b = Identity::generate(1);
        let forged = PublicIdentity {
            sign_pub: a.public().sign_pub,
            cert: b.public().cert.clone(),
        };
        assert_eq!(forged.verify(), Err(IdentityError::BadCertSignature));
    }

    #[test]
    fn public_identity_encoding_roundtrip() {
        let id = Identity::generate(5);
        let bytes = id.public().encode();
        assert_eq!(bytes.len(), PublicIdentity::ENCODED_LEN);
        assert_eq!(&PublicIdentity::decode(&bytes).unwrap(), id.public());
        assert!(PublicIdentity::decode(&bytes[1..]).is_err());
    }

    #[test]
    fn peer_id_parsing_and_grouping() {
        let id = Identity::generate(1).peer_id();
        let grouped = id.grouped();
        assert_eq!(grouped.matches('-').count(), 6);
        assert_eq!(grouped.parse::<PeerId>().unwrap(), id);
        assert_eq!(id.as_str().to_lowercase().parse::<PeerId>().unwrap(), id);
        assert!("KISA".parse::<PeerId>().is_err());
        assert!("0".repeat(PEER_ID_LEN).parse::<PeerId>().is_err());
    }

    #[test]
    fn peer_index_is_opposite() {
        let a = Identity::generate(1).peer_id();
        let b = Identity::generate(1).peer_id();
        let ia = a.index_against(&b).unwrap();
        let ib = b.index_against(&a).unwrap();
        assert_eq!(ia, ib.other());
        assert_eq!(a.index_against(&a), None);
    }

    #[test]
    fn debug_does_not_leak_secrets() {
        let id = Identity::generate(1);
        let dbg = format!("{id:?}");
        assert!(dbg.contains(id.peer_id().as_str()));
        assert!(!dbg.contains("signing"));
    }

    #[test]
    fn safety_number_symmetric_and_distinct() {
        let a = Identity::generate(1);
        let b = Identity::generate(1);
        let c = Identity::generate(1);
        let ab = safety_number(a.public(), b.public());
        assert_eq!(ab, safety_number(b.public(), a.public()));
        assert_ne!(ab, safety_number(a.public(), c.public()));
        assert_eq!(ab.len(), SAFETY_NUMBER_DIGITS + 4);
        assert!(ab
            .split(' ')
            .all(|g| g.len() == 5 && g.bytes().all(|d| d.is_ascii_digit())));
        // Sertifika (noise anahtarı) yenilense de numara değişmez.
        let b2 = Identity::from_secrets(&[5; 32], &[6; 32], 1);
        let b3 = Identity::from_secrets(&[5; 32], &[7; 32], 2);
        assert_eq!(
            safety_number(a.public(), b2.public()),
            safety_number(a.public(), b3.public())
        );
    }

    #[test]
    fn safety_number_vector() {
        // Sabit girdi, sabit çıktı: biçim ve türetme değişirse iki sürüm uyuşmaz.
        let a = Identity::from_secrets(&[1; 32], &[2; 32], 1);
        let b = Identity::from_secrets(&[3; 32], &[4; 32], 1);
        let n = safety_number(a.public(), b.public());
        assert_eq!(n, "08465 33741 64257 73563 69891");
    }
}
