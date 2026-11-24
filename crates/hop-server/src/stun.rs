//! Küçük STUN Binding cevaplayıcı (`docs/FAZ3-PLAN.md` §3.2).
//!
//! coturn 3478'de çalışırken bu, aynı IP'nin **ikinci bir portunda** cevap verir. İstemci aynı
//! soketten ikisine de sorup dış portları karşılaştırır: farklıysa NAT hedefe göre eşleme yapıyor
//! (simetrik). Yalnızca Binding isteğine cevap verilir; başka her şey sessizce atılır.
//!
//! **Yansıtma saldırısı:** UDP'de kaynak adres sahte olabilir; cevap (~48 bayt) istekten
//! (~28 bayt) biraz büyük. Kaynak IP başına oran sınırı ile sunucu bir yükseltici olarak
//! kullanılamaz.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Instant;

use hop_core::stun::{attr, method, Class, Message};
use tokio::net::UdpSocket;

/// Kaynak IP başına saniyede cevap ve patlama payı.
const RATE_PER_SEC: f64 = 5.0;
const BURST: f64 = 10.0;
/// Takip edilen en fazla IP (aşılırsa tablo sıfırlanır; bellek sınırı).
const MAX_TRACKED: usize = 10_000;

struct Bucket {
    tokens: f64,
    last: Instant,
}

#[derive(Default)]
pub struct RateLimit {
    buckets: HashMap<IpAddr, Bucket>,
}

impl RateLimit {
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if self.buckets.len() >= MAX_TRACKED && !self.buckets.contains_key(&ip) {
            self.buckets.clear();
        }
        let b = self.buckets.entry(ip).or_insert(Bucket {
            tokens: BURST,
            last: now,
        });
        b.tokens = (b.tokens + now.duration_since(b.last).as_secs_f64() * RATE_PER_SEC).min(BURST);
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Gelen paketi işler; cevaplanacaksa cevabı döner.
pub fn respond(packet: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
    let req = Message::decode(packet).ok()?;
    if req.class != Class::Request || req.method != method::BINDING {
        return None;
    }
    let mut resp = Message::new(Class::Success, method::BINDING, req.txid);
    resp.add_xor_address(attr::XOR_MAPPED_ADDRESS, from)
        .add(attr::SOFTWARE, &b"hop-server"[..]);
    Some(resp.encode(None, true))
}

/// Soketten gelen Binding isteklerine sonsuza kadar cevap verir.
pub async fn serve(sock: UdpSocket) {
    let mut limit = RateLimit::default();
    let mut buf = [0u8; 1500];
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(r) => r,
            // ICMP "port ulaşılamaz" gibi geçici hatalar döngüyü bitirmemeli.
            Err(_) => continue,
        };
        let Some(resp) = respond(&buf[..n], from) else {
            continue;
        };
        if limit.allow(from.ip(), Instant::now()) {
            let _ = sock.send_to(&resp, from).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn answers_only_binding_requests() {
        let from: SocketAddr = "203.0.113.157:40000".parse().unwrap();
        let req = Message::binding_request([5; 12]).encode(None, true);
        let resp = Message::decode(&respond(&req, from).unwrap()).unwrap();
        assert_eq!((resp.class, resp.txid), (Class::Success, [5; 12]));
        assert_eq!(resp.mapped_address().unwrap(), from);

        // Allocate isteği, cevap mesajları ve çöp: cevap yok.
        let alloc = Message::new(Class::Request, method::ALLOCATE, [1; 12]).encode(None, false);
        assert!(respond(&alloc, from).is_none());
        let success = Message::new(Class::Success, method::BINDING, [1; 12]).encode(None, false);
        assert!(respond(&success, from).is_none());
        assert!(respond(&[0x41; 40], from).is_none());
        assert!(respond(&[], from).is_none());
    }

    #[test]
    fn rate_limit_per_ip() {
        let mut l = RateLimit::default();
        let t = Instant::now();
        let a: IpAddr = "1.1.1.1".parse().unwrap();
        let b: IpAddr = "2.2.2.2".parse().unwrap();
        assert_eq!(
            (0..20).filter(|_| l.allow(a, t)).count(),
            10,
            "patlama payı"
        );
        assert!(l.allow(b, t), "başka IP etkilenmez");
        assert!(!l.allow(a, t));
        assert!(l.allow(a, t + Duration::from_millis(250)), "zamanla dolar");
    }
}
