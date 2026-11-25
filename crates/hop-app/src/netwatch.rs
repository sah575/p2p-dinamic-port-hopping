//! Ağ değişimi ve uyku/uyanma algılama (Faz 4.2, `docs/FAZ4-PLAN.md` §4.2).
//!
//! Platforma özel API kullanmaz; macOS ve Linux'ta aynı kod çalışır:
//!
//! - **Ağ değişimi:** varsayılan çıkış adresleri (`hop_net::punch::local_ips`: yerel IPv4 +
//!   global IPv6; yalnızca rota seçimi, **paket gönderilmez**) düzenli aralıkla okunur;
//!   küme değişirse [`NetChange::Addresses`]. Wi‑Fi ↔ mobil, kablo takılıp çıkarılması, VPN.
//! - **Uyku:** monoton saat (`Instant`) uykuda ilerlemez, duvar saati ilerler. İki ölçüm
//!   arasında duvar saati monoton saatten belirgin fazla ilerlediyse cihaz uyumuştur:
//!   [`NetChange::Woke`]. Uyanınca oturumların adım çizelgesi karşı taraftan kaymıştır
//!   (karşı taraf uyumadıysa) ve yeni el sıkışma gerekir.
//!
//! İşletim sisteminin bildirimlerini doğrudan alan bir kabuk (ör. masaüstü uygulaması) da
//! aynı olayları [`crate::node::Node::network_changed`] ile verebilir.

use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::mpsc;

/// Algılanan değişiklik.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetChange {
    /// Varsayılan çıkış adresleri değişti.
    Addresses {
        before: Vec<IpAddr>,
        after: Vec<IpAddr>,
    },
    /// Cihaz uyudu ve uyandı (yaklaşık uyku süresi).
    Woke { slept: Duration },
}

/// Uyku sayılması için duvar saati ile monoton saat arasındaki en az fark.
pub const SLEEP_THRESHOLD: Duration = Duration::from_secs(5);
/// Varsayılan yoklama aralığı.
pub const POLL: Duration = Duration::from_secs(2);

/// Saf algılayıcı (test edilebilir): her yoklamada adresleri ve iki saati alır.
#[derive(Debug)]
pub struct Detector {
    ips: Vec<IpAddr>,
    wall: SystemTime,
    mono: Instant,
}

impl Detector {
    pub fn new(ips: Vec<IpAddr>, wall: SystemTime, mono: Instant) -> Self {
        Self {
            ips: sorted(ips),
            wall,
            mono,
        }
    }

    /// Bir yoklama. Uyku ve adres değişikliği birlikte olabilir (önce uyku).
    pub fn tick(&mut self, ips: Vec<IpAddr>, wall: SystemTime, mono: Instant) -> Vec<NetChange> {
        let mut out = Vec::new();
        let mono_gap = mono.saturating_duration_since(self.mono);
        // Saat geri alınırsa (NTP düzeltmesi) uyku sayılmaz.
        let wall_gap = wall.duration_since(self.wall).unwrap_or_default();
        if wall_gap > mono_gap + SLEEP_THRESHOLD {
            out.push(NetChange::Woke {
                slept: wall_gap - mono_gap,
            });
        }
        let ips = sorted(ips);
        if ips != self.ips {
            out.push(NetChange::Addresses {
                before: std::mem::replace(&mut self.ips, ips.clone()),
                after: ips,
            });
        }
        self.wall = wall;
        self.mono = mono;
        out
    }
}

fn sorted(mut v: Vec<IpAddr>) -> Vec<IpAddr> {
    v.sort();
    v.dedup();
    v
}

/// Arka planda yoklayan izleyici; alıcı bırakılınca durur.
pub fn spawn(interval: Duration) -> mpsc::UnboundedReceiver<NetChange> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut d = Detector::new(
            hop_net::punch::local_ips(),
            SystemTime::now(),
            Instant::now(),
        );
        loop {
            tokio::time::sleep(interval).await;
            let ips = tokio::task::spawn_blocking(hop_net::punch::local_ips)
                .await
                .unwrap_or_default();
            for c in d.tick(ips, SystemTime::now(), Instant::now()) {
                tracing::debug!(?c, "ağ/uyku değişikliği");
                if tx.send(c).is_err() {
                    return;
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn detects_address_change_and_sleep() {
        let (w0, m0) = (SystemTime::now(), Instant::now());
        let home = vec![ip("192.168.1.108"), ip("2001:db8:19d0:9500::1")];
        let mut d = Detector::new(home.clone(), w0, m0);
        let s = Duration::from_secs;

        // Aynı adresler (sıra farklı), saatler birlikte ilerliyor: değişiklik yok.
        let rev: Vec<IpAddr> = home.iter().rev().copied().collect();
        assert!(d.tick(rev, w0 + s(2), m0 + s(2)).is_empty());

        // Wi‑Fi → hotspot: IPv6 gitti, IPv4 değişti.
        let hotspot = vec![ip("10.134.187.140")];
        assert_eq!(
            d.tick(hotspot.clone(), w0 + s(4), m0 + s(4)),
            vec![NetChange::Addresses {
                before: {
                    let mut v = home.clone();
                    v.sort();
                    v
                },
                after: hotspot.clone(),
            }]
        );

        // 2 sn yoklama arasında duvar saati 62 sn ilerledi: 60 sn uyku.
        let c = d.tick(hotspot.clone(), w0 + s(66), m0 + s(6));
        assert_eq!(c, vec![NetChange::Woke { slept: s(60) }]);

        // Uyanınca ağ da değişmiş olabilir: ikisi birden, önce uyku.
        let c = d.tick(home.clone(), w0 + s(200), m0 + s(8));
        assert!(matches!(
            c.as_slice(),
            [NetChange::Woke { .. }, NetChange::Addresses { .. }]
        ));

        // Küçük sapma (ör. yoğun yük, 3 sn) uyku sayılmaz; saat geri alınması da.
        assert!(d.tick(home.clone(), w0 + s(205), m0 + s(10)).is_empty());
        assert!(d.tick(home, w0 + s(100), m0 + s(12)).is_empty());
    }
}
