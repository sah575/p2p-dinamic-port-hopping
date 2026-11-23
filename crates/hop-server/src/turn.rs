//! coturn REST API kimlik bilgileri (`use-auth-secret` + `static-auth-secret`).
//!
//! coturn aynı sırrı bilir ve kullanıcı adındaki bitiş zamanını kontrol eder; hop-server
//! ile coturn arasında başka bir bağlantı gerekmez.
//!
//! ```text
//! username = "<bitiş_unix>:<peer_id>"
//! password = base64(HMAC-SHA1(sır, username))
//! ```

use std::time::Duration;

use data_encoding::BASE64;
use hmac::{Hmac, Mac};
use sha1::Sha1;

#[derive(Clone)]
pub struct TurnConfig {
    /// coturn'deki `static-auth-secret` ile aynı.
    pub secret: String,
    /// İstemciye verilen adresler, ör. `turn:188.132.198.43:3478?transport=udp`.
    pub urls: Vec<String>,
    pub ttl: Duration,
}

impl std::fmt::Debug for TurnConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnConfig")
            .field("secret", &"<gizli>")
            .field("urls", &self.urls)
            .field("ttl", &self.ttl)
            .finish()
    }
}

/// `(username, password)`.
pub fn credentials(secret: &str, peer_id: &str, now: i64, ttl: Duration) -> (String, String) {
    let username = format!("{}:{peer_id}", now + ttl.as_secs() as i64);
    let mut mac =
        Hmac::<Sha1>::new_from_slice(secret.as_bytes()).expect("HMAC her uzunlukta anahtar alır");
    mac.update(username.as_bytes());
    (username, BASE64.encode(&mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Beklenen değer OpenSSL ile üretildi:
    /// `printf %s "1700000600:ABC…XYZ" | openssl dgst -sha1 -hmac "hop-test-secret" -binary | base64`
    #[test]
    fn matches_openssl_vector() {
        let (u, p) = credentials(
            "hop-test-secret",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            1_700_000_000,
            Duration::from_secs(600),
        );
        assert_eq!(u, "1700000600:ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        assert_eq!(p, "BZAGCZE39r3iTuXMcwTSaUhJNIk=");
    }
}
