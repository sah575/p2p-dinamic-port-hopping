//! TLS 1.3 ve sunucu sertifikası sabitleme (`docs/FAZ2-PLAN.md` §4, §9).
//!
//! Sunucu kendinden imzalı bir sertifika kullanır. İstemci, sertifikanın SHA-256 parmak
//! izini önceden bilir (`hop server set … --pin sha256:…`) ve **yalnızca** o sertifikayı
//! kabul eder. Alan adı ya da sertifika otoritesi gerekmez; bir CA'nın yanlış sertifika
//! vermesi de araya girmeyi sağlamaz.

use std::sync::Arc;

use data_encoding::HEXLOWER;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Sertifikada ve SNI'da kullanılan ad (sabitleme yüzünden doğrulamada önemi yok).
pub const SERVER_NAME: &str = "hop-server";

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("geçersiz parmak izi (beklenen biçim: sha256:<64 hex>)")]
    BadPin,
    #[error("sertifika/anahtar okunamadı: {0}")]
    Pem(String),
    #[error(transparent)]
    Rustls(#[from] rustls::Error),
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Sertifikanın (DER) SHA-256 parmak izi.
pub fn fingerprint(cert_der: &[u8]) -> [u8; 32] {
    Sha256::digest(cert_der).into()
}

/// `sha256:<hex>` biçimi.
pub fn format_pin(fp: &[u8; 32]) -> String {
    format!("sha256:{}", HEXLOWER.encode(fp))
}

pub fn parse_pin(s: &str) -> Result<[u8; 32], TlsError> {
    let hex = s.trim().strip_prefix("sha256:").ok_or(TlsError::BadPin)?;
    let bytes = HEXLOWER
        .decode(hex.to_ascii_lowercase().as_bytes())
        .map_err(|_| TlsError::BadPin)?;
    bytes.try_into().map_err(|_| TlsError::BadPin)
}

/// PEM sertifikanın parmak izi.
pub fn fingerprint_pem(cert_pem: &[u8]) -> Result<[u8; 32], TlsError> {
    let cert =
        CertificateDer::from_pem_slice(cert_pem).map_err(|e| TlsError::Pem(e.to_string()))?;
    Ok(fingerprint(&cert))
}

/// Sunucu yapılandırması (yalnızca TLS 1.3).
pub fn server_config(cert_pem: &[u8], key_pem: &[u8]) -> Result<Arc<ServerConfig>, TlsError> {
    let certs = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| TlsError::Pem(e.to_string()))?;
    let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|e| TlsError::Pem(e.to_string()))?;
    let cfg = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    Ok(Arc::new(cfg))
}

/// İstemci yapılandırması: yalnızca parmak izi `pin` olan sertifika kabul edilir.
pub fn client_config(pin: [u8; 32]) -> Result<Arc<ClientConfig>, TlsError> {
    let p = provider();
    let cfg = ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { pin, provider: p }))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

pub fn server_name() -> ServerName<'static> {
    ServerName::try_from(SERVER_NAME).expect("sabit ad geçerli")
}

/// Sertifikayı parmak iziyle doğrulayan doğrulayıcı. İmza doğrulaması (sunucunun özel
/// anahtara sahip olduğunun kanıtı) normal şekilde yapılır.
#[derive(Debug)]
struct PinnedVerifier {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity) == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "sunucu sertifikası sabitlenen parmak iziyle eşleşmiyor".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_format_roundtrip() {
        let fp = [0xabu8; 32];
        let s = format_pin(&fp);
        assert!(s.starts_with("sha256:ab"));
        assert_eq!(parse_pin(&s).unwrap(), fp);
        assert_eq!(
            parse_pin(&s.to_uppercase().replace("SHA256", "sha256")).unwrap(),
            fp
        );
        assert!(parse_pin("ab").is_err());
        assert!(parse_pin("sha256:abcd").is_err());
    }
}
