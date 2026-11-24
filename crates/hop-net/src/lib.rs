//! # hop-net
//!
//! `hop-core` durum makinesini gerçek ağa bağlayan katman (tokio).
//!
//! - [`lan`]: sunucusuz LAN modunda Noise el sıkışması (TCP keşif soketi, §6.4)
//! - [`driver`]: oturumun UDP soketlerini, zamanlayıcısını ve komutlarını yürüten görev
//! - [`signaling`]: sinyal sunucusu istemcisi (WSS, sabitleme, yeniden bağlanma)
//! - [`rendezvous`] + [`punch`]: sunucu üzerinden oturum kurma, aday değişimi, PROBE

pub mod driver;
pub mod lan;
pub mod nat;
pub mod punch;
pub mod rendezvous;
pub mod signaling;
pub mod stun;
pub mod turn;

use std::time::{Duration, Instant};

/// Süreç içi monotonik saat; `hop-core`'a verilen tüm zamanlar (ms) buradan gelir.
#[derive(Debug, Clone, Copy)]
pub struct MonoClock {
    base: Instant,
}

impl MonoClock {
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
        }
    }

    pub fn now_ms(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// `ms` anına karşılık gelen tokio zamanı.
    pub fn instant_at(&self, ms: u64) -> tokio::time::Instant {
        tokio::time::Instant::from_std(self.base + Duration::from_millis(ms))
    }
}

impl Default for MonoClock {
    fn default() -> Self {
        Self::new()
    }
}
