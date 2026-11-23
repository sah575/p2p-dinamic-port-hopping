//! AUTO taşıma kararı ve bağlantı ölçümü — `docs/protocol-v2.md` §11.
//!
//! - **Ölçüm** ([`LinkMonitor`]): her adımın sonunda yerel RTT ve kayıp hesaplanır
//!   (ARQ yeniden gönderimleri + cevapsız PING'ler) ve `PATH_STATS` ile karşıya gider.
//!   Karşıdan gelen ölçümler de saklanır. Son 3 adımlık pencere kullanılır.
//! - **Durum:** iki tarafın **kötü olanına** göre: RTT > 200 ms ya da kayıp > %5 ⇒
//!   `Congested`, aksi halde `Stable` (v1 / SDD 5.2 eşikleri).
//! - **Karar** ([`decide`]): `proto_roll(n) ≥ eşik ? UDP : TCP`, eşik Stable'da 50,
//!   Congested'da 20 (yani tıkanıklıkta %80 UDP). TCP mümkün değilse UDP.
//!
//! Kararı sadece adımın lideri verir ve duyurur; müzakere `session` modülündedir.

use std::collections::VecDeque;

use crate::arq::SendStats;
use crate::control::{PathStats, Transport, RTT_UNKNOWN};

/// Ölçüm penceresi (adım).
pub const WINDOW_STEPS: usize = 3;
/// Bu RTT'nin üstü tıkanıklık sayılır.
pub const CONGESTED_RTT_MS: u64 = 200;
/// Bu kaybın (binde) üstü tıkanıklık sayılır.
pub const CONGESTED_LOSS_PERMILLE: u64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetState {
    Stable,
    Congested,
}

/// Adımın taşımasını hesaplar (§11.1).
pub fn decide(roll: u8, state: NetState, tcp_allowed: bool) -> Transport {
    let threshold = match state {
        NetState::Stable => 50,
        NetState::Congested => 20,
    };
    if !tcp_allowed || roll >= threshold {
        Transport::Udp
    } else {
        Transport::Tcp
    }
}

/// Bağlantı ölçümleri.
#[derive(Debug, Default, Clone)]
pub struct LinkMonitor {
    local: VecDeque<PathStats>,
    peer: VecDeque<PathStats>,
    pings_sent: u64,
    pongs_received: u64,
}

impl LinkMonitor {
    pub fn on_ping_sent(&mut self) {
        self.pings_sent += 1;
    }

    pub fn on_pong_received(&mut self) {
        self.pongs_received += 1;
    }

    pub fn on_peer_stats(&mut self, s: PathStats) {
        push(&mut self.peer, s);
    }

    /// Biten adımın yerel ölçümünü üretir, pencereye ekler ve sayaçları sıfırlar.
    pub fn finish_step(&mut self, step: u64, arq: SendStats, srtt_ms: Option<u64>) -> PathStats {
        let lost_pings = self.pings_sent.saturating_sub(self.pongs_received);
        let sent = arq.sent + self.pings_sent;
        let lost = arq.retransmitted + lost_pings;
        self.pings_sent = 0;
        self.pongs_received = 0;
        let stats = PathStats {
            step,
            rtt_ms: srtt_ms.map_or(RTT_UNKNOWN, |r| u16::try_from(r).unwrap_or(RTT_UNKNOWN - 1)),
            loss_permille: (lost * 1000).checked_div(sent).unwrap_or(0).min(1000) as u16,
            samples: u16::try_from(sent).unwrap_or(u16::MAX),
        };
        push(&mut self.local, stats);
        stats
    }

    /// İki tarafın kötü olanına göre ağ durumu.
    pub fn state(&self, local_srtt_ms: Option<u64>) -> NetState {
        let peer_rtt = self
            .peer
            .back()
            .map(|s| s.rtt_ms)
            .filter(|r| *r != RTT_UNKNOWN)
            .map(u64::from);
        let rtt = local_srtt_ms.into_iter().chain(peer_rtt).max().unwrap_or(0);
        let loss = window_loss(&self.local).max(window_loss(&self.peer));
        if rtt > CONGESTED_RTT_MS || loss > CONGESTED_LOSS_PERMILLE {
            NetState::Congested
        } else {
            NetState::Stable
        }
    }
}

fn push(q: &mut VecDeque<PathStats>, s: PathStats) {
    if q.len() == WINDOW_STEPS {
        q.pop_front();
    }
    q.push_back(s);
}

/// Pencerede örnek sayısıyla ağırlıklı kayıp (binde).
fn window_loss(q: &VecDeque<PathStats>) -> u64 {
    let samples: u64 = q.iter().map(|s| u64::from(s.samples)).sum();
    let weighted: u64 = q
        .iter()
        .map(|s| u64::from(s.loss_permille) * u64::from(s.samples))
        .sum();
    weighted.checked_div(samples).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(rtt_ms: u16, loss_permille: u16, samples: u16) -> PathStats {
        PathStats {
            step: 0,
            rtt_ms,
            loss_permille,
            samples,
        }
    }

    #[test]
    fn decision_thresholds() {
        use NetState::*;
        use Transport::*;
        assert_eq!(decide(49, Stable, true), Tcp);
        assert_eq!(decide(50, Stable, true), Udp);
        assert_eq!(decide(19, Congested, true), Tcp);
        assert_eq!(decide(20, Congested, true), Udp);
        assert_eq!(decide(0, Stable, false), Udp);
        // Tıkanıklıkta UDP olasılığı %80, normalde %50.
        let udp = |st| (0..100u8).filter(|r| decide(*r, st, true) == Udp).count();
        assert_eq!(udp(Stable), 50);
        assert_eq!(udp(Congested), 80);
    }

    #[test]
    fn fresh_monitor_is_stable() {
        assert_eq!(LinkMonitor::default().state(None), NetState::Stable);
    }

    #[test]
    fn high_rtt_on_either_side_is_congested() {
        let mut m = LinkMonitor::default();
        assert_eq!(m.state(Some(250)), NetState::Congested);
        assert_eq!(m.state(Some(150)), NetState::Stable);
        m.on_peer_stats(stats(210, 0, 10));
        assert_eq!(m.state(Some(5)), NetState::Congested);
        m.on_peer_stats(stats(RTT_UNKNOWN, 0, 10));
        assert_eq!(m.state(Some(5)), NetState::Stable);
    }

    #[test]
    fn loss_from_retransmits_and_lost_pings() {
        let mut m = LinkMonitor::default();
        for _ in 0..10 {
            m.on_ping_sent();
        }
        for _ in 0..9 {
            m.on_pong_received();
        }
        let s = m.finish_step(
            4,
            SendStats {
                sent: 10,
                retransmitted: 1,
                acked: 10,
            },
            Some(12),
        );
        // 20 gönderimin 2'si kayıp → ‰100.
        assert_eq!(
            (s.step, s.rtt_ms, s.loss_permille, s.samples),
            (4, 12, 100, 20)
        );
        assert_eq!(m.state(Some(12)), NetState::Congested);
        // Sayaçlar sıfırlandı.
        let clean = m.finish_step(5, SendStats::default(), None);
        assert_eq!(
            (clean.loss_permille, clean.samples, clean.rtt_ms),
            (0, 0, RTT_UNKNOWN)
        );
    }

    #[test]
    fn window_forgets_old_loss() {
        let mut m = LinkMonitor::default();
        m.on_peer_stats(stats(5, 500, 10));
        assert_eq!(m.state(None), NetState::Congested);
        for _ in 0..WINDOW_STEPS {
            m.on_peer_stats(stats(5, 0, 10));
        }
        assert_eq!(m.state(None), NetState::Stable);
    }

    #[test]
    fn loss_is_weighted_by_samples() {
        let mut m = LinkMonitor::default();
        // Tek örnekte %100 kayıp + 99 örnekte kayıp yok → ‰10: stabil.
        m.on_peer_stats(stats(5, 1000, 1));
        m.on_peer_stats(stats(5, 0, 99));
        assert_eq!(m.state(None), NetState::Stable);
    }
}
