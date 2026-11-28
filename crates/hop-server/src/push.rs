//! FCM ile uyandırma (Faz 6.6, K24, K25).
//!
//! Sunucu, çevrimdışı bir hesabın telefonuna **içeriksiz** bir "uyan" bildirimi gönderir: veri
//! yalnızca `{"t": "wake"}`; gönderen, mesaj ya da kimlik yazılmaz. Telefon uyanır, sunucuya
//! bağlanır, bekleyen mesajlar P2P gelir. Google'a içerik gitmez.
//!
//! Kimlik doğrulama: Firebase hizmet hesabı anahtarı (JSON) ile RS256 imzalı JWT →
//! `token_uri`'den OAuth2 erişim belirteci (≈1 saat, önbellekte) → FCM HTTP v1
//! `projects/<proje>/messages:send`. Anahtar yalnızca sunucuda durur (`/var/lib/hop`, 600).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use data_encoding::BASE64URL_NOPAD;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const FCM_BASE: &str = "https://fcm.googleapis.com";

/// Gönderim sonucu.
#[derive(Debug, PartialEq, Eq)]
pub enum PushError {
    /// Jeton geçersiz (uygulama kaldırılmış vb.): silinmeli.
    Unregistered,
    Failed(String),
}

impl std::fmt::Display for PushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PushError::Unregistered => write!(f, "jeton geçersiz"),
            PushError::Failed(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Deserialize)]
struct ServiceAccount {
    project_id: String,
    client_email: String,
    private_key: String,
    #[serde(default = "default_token_uri")]
    token_uri: String,
}

fn default_token_uri() -> String {
    "https://oauth2.googleapis.com/token".into()
}

pub struct Fcm {
    project_id: String,
    client_email: String,
    token_uri: String,
    base: String,
    key: RsaKeyPair,
    http: reqwest::Client,
    access: Mutex<Option<(String, Instant)>>,
}

fn pem_to_der(pem: &str) -> anyhow::Result<Vec<u8>> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(str::trim)
        .collect();
    Ok(data_encoding::BASE64.decode(body.as_bytes())?)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl std::fmt::Debug for Fcm {
    // Anahtar ve belirteç yazılmaz.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fcm")
            .field("project_id", &self.project_id)
            .finish_non_exhaustive()
    }
}

impl Fcm {
    /// Hizmet hesabı JSON'undan (Firebase konsolu → Proje ayarları → Hizmet hesapları).
    pub fn from_service_account(json: &[u8]) -> anyhow::Result<Self> {
        let sa: ServiceAccount =
            serde_json::from_slice(json).map_err(|e| anyhow::anyhow!("hizmet hesabı JSON: {e}"))?;
        let key = RsaKeyPair::from_pkcs8(&pem_to_der(&sa.private_key)?)
            .map_err(|e| anyhow::anyhow!("hizmet hesabı anahtarı okunamadı: {e}"))?;
        // reqwest'in rustls'ü için sağlayıcı (sunucunun TLS'iyle aynı: ring).
        let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            project_id: sa.project_id,
            client_email: sa.client_email,
            token_uri: sa.token_uri,
            base: FCM_BASE.into(),
            key,
            http,
            access: Mutex::new(None),
        })
    }

    /// Testler için: FCM adresi.
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').into();
        self
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    fn jwt(&self, now: u64) -> anyhow::Result<String> {
        let header = BASE64URL_NOPAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = BASE64URL_NOPAD.encode(
            json!({
                "iss": self.client_email,
                "scope": SCOPE,
                "aud": self.token_uri,
                "iat": now,
                "exp": now + 3600,
            })
            .to_string()
            .as_bytes(),
        );
        let input = format!("{header}.{claims}");
        let mut sig = vec![0u8; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .map_err(|_| anyhow::anyhow!("JWT imzalanamadı"))?;
        Ok(format!("{input}.{}", BASE64URL_NOPAD.encode(&sig)))
    }

    /// OAuth2 erişim belirteci (süresi dolmadan 5 dk önce yenilenir).
    async fn access_token(&self) -> Result<String, PushError> {
        let mut a = self.access.lock().await;
        if let Some((t, until)) = a.as_ref() {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        let jwt = self
            .jwt(now_secs())
            .map_err(|e| PushError::Failed(e.to_string()))?;
        #[derive(Deserialize)]
        struct Tok {
            access_token: String,
            expires_in: u64,
        }
        let r = self
            .http
            .post(&self.token_uri)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", jwt.as_str()),
            ])
            .send()
            .await
            .map_err(|e| PushError::Failed(format!("OAuth2: {e}")))?;
        if !r.status().is_success() {
            return Err(PushError::Failed(format!("OAuth2: HTTP {}", r.status())));
        }
        let t: Tok = r
            .json()
            .await
            .map_err(|e| PushError::Failed(format!("OAuth2 cevabı: {e}")))?;
        let until = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(300).max(60));
        *a = Some((t.access_token.clone(), until));
        Ok(t.access_token)
    }

    /// İçeriksiz "uyan" bildirimi (yüksek öncelik: Doze'da da teslim edilir; 60 sn ömür).
    pub async fn wake(&self, device_token: &str) -> Result<(), PushError> {
        let access = self.access_token().await?;
        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.base, self.project_id
        );
        let body = json!({
            "message": {
                "token": device_token,
                "data": { "t": "wake" },
                "android": { "priority": "HIGH", "ttl": "60s" },
            }
        });
        let r = self
            .http
            .post(&url)
            .bearer_auth(&access)
            .json(&body)
            .send()
            .await
            .map_err(|e| PushError::Failed(format!("FCM: {e}")))?;
        let status = r.status();
        if status.is_success() {
            return Ok(());
        }
        let text = r.text().await.unwrap_or_default();
        if status.as_u16() == 404 || text.contains("UNREGISTERED") {
            return Err(PushError::Unregistered);
        }
        if status.as_u16() == 401 {
            // Belirteç geçersizleşmiş olabilir: bir sonraki denemede yenilensin.
            *self.access.lock().await = None;
        }
        Err(PushError::Failed(format!("FCM: HTTP {status}")))
    }
}
