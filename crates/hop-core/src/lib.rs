//! # hop-core
//!
//! Protokol v2'nin I/O içermeyen çekirdeği (`docs/protocol-v2.md`).
//! Soket, zamanlayıcı veya thread kullanmaz; girdileri alır, çıktı üretir.
//! Bu sayede deterministik test edilebilir ve mobil platformlara taşınabilir.

pub mod app;
pub mod arq;
pub mod auto;
pub mod clock;
pub mod config;
pub mod control;
pub mod frame;
pub mod handshake;
pub mod identity;
pub mod keys;
#[cfg(test)]
pub(crate) mod netsim;
pub mod packet;
pub mod probe;
pub mod schedule;
pub mod sealed;
pub mod session;
pub mod stun;
pub mod turn;
mod wire;

pub use wire::DecodeError;

/// Kablo üzerindeki protokol sürümü (§8.1).
pub const PROTOCOL_VERSION: u8 = 2;
