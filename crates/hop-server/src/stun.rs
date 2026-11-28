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
/// Takip edilen en fazla IP (bellek sınırı). Dolunca yalnızca dolu (boşta) kovalar
/// atılır; yine de yer yoksa yeni IP'ye cevap verilmez — tabloyu sıfırlamak sahte kaynak
/// adresli selde IP başına sınırı etkisiz bırakırdı.
const MAX_TRACKED: usize = 10_000;
/// Tüm IP'ler için toplam saniyede cevap (yansıtma/yükseltme saldırısına karşı tavan).
const GLOBAL_PER_SEC: f64 = 2_000.0;

struct Bucket {
    tokens: f64,
    last: Instant,
}

pub struct RateLimit {
    buckets: HashMap<IpAddr, Bucket>,
    global: Bucket,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            buckets: HashMap::new(),
            global: Bucket {
                tokens: GLOBAL_PER_SEC,
                last: Instant::now(),
            },
        }
    }
}

impl RateLimit {
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let g = &mut self.global;
        g.tokens = (g.tokens + now.duration_since(g.last).as_secs_f64() * GLOBAL_PER_SEC)
            .min(GLOBAL_PER_SEC);
        g.last = now;
        if g.tokens < 1.0 {
            return false;
        }
        if self.buckets.len() >= MAX_TRACKED && !self.buckets.contains_key(&ip) {
            self.buckets.retain(|_, b| {
                b.tokens + now.duration_since(b.last).as_secs_f64() * RATE_PER_SEC < BURST
            });
            if self.buckets.len() >= MAX_TRACKED {
                return false;
            }
        }
        let b = self.buckets.entry(ip).or_insert(Bucket {
            tokens: BURST,
            last: now,
        });
        b.tokens = (b.tokens + now.duration_since(b.last).as_secs_f64() * RATE_PER_SEC).min(BURST);
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            self.global.tokens -= 1.0;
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
    // SOFTWARE alanı yok: cevap küçük kalsın (yükseltme oranı) ve sürüm sızmasın.
    resp.add_xor_address(attr::XOR_MAPPED_ADDRESS, from);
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

    /// Sahte kaynak adresli sel tabloyu sıfırlayamaz: sınırı aşmış IP sınırlı kalır,
    /// tablo doluyken yeni IP'lere cevap verilmez; genel tavan da işler.
    #[test]
    fn flood_does_not_reset_limits() {
        let mut l = RateLimit::default();
        let now = Instant::now();
        let victim: IpAddr = "203.0.113.7".parse().unwrap();
        while l.allow(victim, now) {}
        assert!(!l.allow(victim, now));
        // Tabloyu yeni (sahte) adreslerle doldur — genel tavan ilk 2000'de devreye girer.
        let mut answered = 0;
        for i in 0..(MAX_TRACKED as u32 + 50) {
            let ip = IpAddr::from([10, (i >> 16) as u8, (i >> 8) as u8, i as u8]);
            if l.allow(ip, now) {
                answered += 1;
            }
        }
        assert!(answered <= GLOBAL_PER_SEC as usize, "{answered}");
        assert!(!l.allow(victim, now), "kurbanın sınırı sıfırlanmadı");
        // Zaman geçince genel tavan yeniden dolar, kurban da yeniden cevap alır.
        let later = now + std::time::Duration::from_secs(3);
        assert!(l.allow(victim, later));
    }
}
