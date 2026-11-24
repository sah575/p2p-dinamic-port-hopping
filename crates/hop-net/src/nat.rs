//! NAT davranışı tespiti — `docs/protocol-v2.md` §10.4, `docs/FAZ3-PLAN.md` §3.2.
//!
//! Aynı UDP soketinden iki STUN adresine (aynı IP'de iki port: coturn 3478 + hop-server 3480)
//! sorulur ve görülen dış adresler karşılaştırılır:
//!
//! | Sonuç | Sınıf | Strateji (K3) |
//! |---|---|---|
//! | dış adres = yerel adres | [`NatBehavior::NoNat`] | STUN gerekmez |
//! | iki hedefte aynı, dış port = yerel port | [`NatBehavior::PortPreserving`] | adım başı STUN atlanır |
//! | iki hedefte aynı, port farklı | [`NatBehavior::EndpointIndependent`] (cone) | adım başı STUN + PROBE |
//! | hedefe göre farklı | [`NatBehavior::EndpointDependent`] (simetrik) | prflx (karşı cone ise) ya da relay |
//!
//! Tek IP'li sunucuyla "yalnızca IP'ye bağlı" eşleme "bağımsız"dan ayırt edilemez; pratikte
//! etkisi yok (bkz. FAZ3-PLAN §3.2). Sonuç ağ başına (yerel IPv4) önbelleğe alınır.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;

use crate::punch::local_ips;
use crate::stun::binding;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NatBehavior {
    /// Dış adres = yerel adres (genel IP doğrudan arayüzde).
    NoNat,
    /// Dış port = yerel port ve hedeften bağımsız.
    PortPreserving,
    /// Dış adres hedeften bağımsız, port yerel porttan farklı (cone).
    EndpointIndependent,
    /// Dış adres hedefe göre değişiyor (simetrik).
    EndpointDependent,
    /// Yalnızca bir sunucu cevap verdi; dış adres biliniyor, davranış belirsiz.
    Unknown,
    /// Hiçbir sunucu cevap vermedi (UDP engelli olabilir).
    Blocked,
}

impl NatBehavior {
    pub fn describe(self) -> &'static str {
        match self {
            Self::NoNat => "NAT yok (genel IP doğrudan bu cihazda)",
            Self::PortPreserving => "port koruyan NAT (dış port = yerel port)",
            Self::EndpointIndependent => "uç noktadan bağımsız NAT (cone)",
            Self::EndpointDependent => "simetrik NAT (dış port hedefe göre değişiyor)",
            Self::Unknown => "belirsiz (yalnızca bir STUN sunucusu cevap verdi)",
            Self::Blocked => "STUN'a cevap yok (UDP engelli olabilir)",
        }
    }

    /// Doğrudan yol (hole punching) şansı.
    pub fn direct_likely(self) -> bool {
        matches!(
            self,
            Self::NoNat | Self::PortPreserving | Self::EndpointIndependent
        )
    }

    /// Adım başı STUN gerekli mi (K3).
    pub fn needs_per_step_stun(self) -> bool {
        matches!(self, Self::EndpointIndependent | Self::Unknown)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NatReport {
    /// Soketin yerel adresi (IP'si belirtilmemişse varsayılan çıkış adresi).
    pub local: SocketAddr,
    /// (STUN sunucusu, görülen dış adres) — cevap verenler.
    pub mapped: Vec<(SocketAddr, SocketAddr)>,
    pub behavior: NatBehavior,
}

/// Görülen dış adreslerden sınıf (saf fonksiyon).
pub fn classify(local: SocketAddr, mapped: &[SocketAddr]) -> NatBehavior {
    let Some(first) = mapped.first() else {
        return NatBehavior::Blocked;
    };
    if first.ip() == local.ip() && mapped.iter().all(|m| m == first) {
        return NatBehavior::NoNat;
    }
    if mapped.len() < 2 {
        return NatBehavior::Unknown;
    }
    if mapped.iter().any(|m| m != first) {
        return NatBehavior::EndpointDependent;
    }
    if first.port() == local.port() {
        NatBehavior::PortPreserving
    } else {
        NatBehavior::EndpointIndependent
    }
}

/// Tek soketten bütün `servers`'a sırayla sorar ve sınıflandırır. Sunucular aynı adres
/// ailesinden olmalı.
pub async fn detect(servers: &[SocketAddr], timeout: Duration) -> io::Result<NatReport> {
    let first = servers
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "STUN sunucusu yok"))?;
    let bind_ip: IpAddr = match first.ip() {
        ip if ip.is_loopback() => ip,
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let sock = UdpSocket::bind((bind_ip, 0)).await?;
    let mut local = sock.local_addr()?;
    if local.ip().is_unspecified() {
        if let Some(ip) = local_ips()
            .into_iter()
            .find(|ip| ip.is_ipv4() == first.is_ipv4())
        {
            local.set_ip(ip);
        }
    }
    let mut mapped = Vec::new();
    for s in servers {
        match binding(&sock, *s, timeout).await {
            Ok(m) => mapped.push((*s, m)),
            Err(e) => tracing::debug!(server = %s, "STUN cevabı yok: {e}"),
        }
    }
    let seen: Vec<SocketAddr> = mapped.iter().map(|(_, m)| *m).collect();
    Ok(NatReport {
        local,
        behavior: classify(local, &seen),
        mapped,
    })
}

/// Ağ başına (varsayılan yerel IPv4) önbellek; ağ değişince ya da süre dolunca yeniden ölçülür.
pub struct NatCache {
    ttl: Duration,
    entries: Mutex<HashMap<Option<IpAddr>, (Instant, NatReport)>>,
}

impl NatCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub async fn get(&self, servers: &[SocketAddr], timeout: Duration) -> io::Result<NatReport> {
        let key = local_ips().into_iter().find(IpAddr::is_ipv4);
        if let Some((at, r)) = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            if at.elapsed() < self.ttl {
                return Ok(r.clone());
            }
        }
        let r = detect(servers, timeout).await?;
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (Instant::now(), r.clone()));
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn classification() {
        let local = a("192.168.1.5:5000");
        assert_eq!(classify(local, &[]), NatBehavior::Blocked);
        assert_eq!(
            classify(
                a("203.0.113.9:5000"),
                &[a("203.0.113.9:5000"), a("203.0.113.9:5000")]
            ),
            NatBehavior::NoNat
        );
        assert_eq!(
            classify(local, &[a("203.0.113.157:5000"), a("203.0.113.157:5000")]),
            NatBehavior::PortPreserving
        );
        assert_eq!(
            classify(local, &[a("203.0.113.157:40000"), a("203.0.113.157:40000")]),
            NatBehavior::EndpointIndependent
        );
        assert_eq!(
            classify(local, &[a("203.0.113.157:40000"), a("203.0.113.157:40001")]),
            NatBehavior::EndpointDependent
        );
        assert_eq!(
            classify(local, &[a("203.0.113.157:5000"), a("203.0.113.158:5000")]),
            NatBehavior::EndpointDependent,
            "farklı dış IP de hedefe bağımlılık"
        );
        assert_eq!(
            classify(local, &[a("203.0.113.157:5000")]),
            NatBehavior::Unknown
        );
        assert_eq!(
            classify(a("203.0.113.9:5000"), &[a("203.0.113.9:5000")]),
            NatBehavior::NoNat
        );
        assert!(NatBehavior::PortPreserving.direct_likely());
        assert!(!NatBehavior::EndpointDependent.direct_likely());
        assert!(!NatBehavior::PortPreserving.needs_per_step_stun());
        assert!(NatBehavior::EndpointIndependent.needs_per_step_stun());
    }
}
