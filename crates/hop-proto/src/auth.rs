//! Meydan okumalı kimlik doğrulama (`docs/protocol-v2.md` §6.1).
//!
//! İmzalanan mesaj sunucunun **sertifika parmak izine** bağlıdır. Böylece bir sunucu
//! aldığı imzayı başka bir sunucuya karşı kullanamaz.

use ed25519_dalek::{Signature, VerifyingKey};

const AUTH_CONTEXT: &[u8] = b"hop/v2 rendezvous";

/// İmzalanacak mesaj: `"hop/v2 rendezvous" ‖ sunucu_parmak_izi ‖ nonce`.
pub fn auth_message(server_fingerprint: &[u8; 32], nonce: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(AUTH_CONTEXT.len() + 64);
    m.extend_from_slice(AUTH_CONTEXT);
    m.extend_from_slice(server_fingerprint);
    m.extend_from_slice(nonce);
    m
}

/// İmzayı `sign_pub` ile doğrular.
pub fn verify(
    sign_pub: &[u8; 32],
    server_fingerprint: &[u8; 32],
    nonce: &[u8; 32],
    sig: &[u8],
) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(sign_pub) else {
        return false;
    };
    let Ok(sig) = <[u8; 64]>::try_from(sig) else {
        return false;
    };
    key.verify_strict(
        &auth_message(server_fingerprint, nonce),
        &Signature::from_bytes(&sig),
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hop_core::identity::Identity;

    #[test]
    fn sign_and_verify() {
        let id = Identity::generate(1);
        let fp = [9u8; 32];
        let nonce = [4u8; 32];
        let sig = id.sign(&auth_message(&fp, &nonce));
        let pk = id.public().sign_pub;
        assert!(verify(&pk, &fp, &nonce, &sig));
        // Başka sunucu, başka nonce, bozuk imza, yanlış uzunluk reddedilir.
        assert!(!verify(&pk, &[8u8; 32], &nonce, &sig));
        assert!(!verify(&pk, &fp, &[5u8; 32], &sig));
        let mut bad = sig;
        bad[0] ^= 1;
        assert!(!verify(&pk, &fp, &nonce, &bad));
        assert!(!verify(&pk, &fp, &nonce, &sig[..63]));
    }
}
