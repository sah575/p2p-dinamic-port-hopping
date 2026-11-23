//! # hop-proto
//!
//! Rendezvous sunucusu ile istemci arasındaki protokol (`docs/FAZ2-PLAN.md` §6):
//! - [`msg`]: WebSocket üzerinde JSON mesaj tipleri
//! - [`auth`]: Ed25519 meydan okumalı kimlik doğrulama
//! - [`tls`]: TLS 1.3 yapılandırması ve sunucu sertifikası **sabitleme** (pinning)
//! - [`client`]: sabitlenmiş sertifikayla WSS bağlantısı
//! - [`nickname`]: nickname kuralları

pub mod auth;
pub mod client;
pub mod msg;
pub mod nickname;
pub mod tls;

/// WebSocket uç noktasının yolu.
pub const WS_PATH: &str = "/v1";
/// Bir WebSocket mesajının en fazla boyutu.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;
