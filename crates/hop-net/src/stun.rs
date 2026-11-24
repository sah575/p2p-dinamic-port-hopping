//! STUN istemcisi: bir UDP soketinin dış (server-reflexive) adresini öğrenir —
//! `docs/protocol-v2.md` §10.4, `docs/FAZ3-PLAN.md` §3.1.
//!
//! Kodlama `hop_core::stun`'da (sans-io). Burada yalnızca gönderme, yeniden gönderme ve cevabı
//! eşleme var. Aynı soket ileride hop paketleri de taşıyacağı için sunucudan gelmeyen ya da
//! işlem kimliği tutmayan paketler yok sayılır.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use hop_core::stun::{attr, Class, Message, TxId};
use tokio::net::UdpSocket;
use tokio::time::Instant;

/// İlk yeniden gönderme aralığı; her denemede iki katına çıkar (RFC 8489 §6.2.1'in kısaltılmışı:
/// sohbet uygulamasında saniyeler beklemek yerine toplam süre `timeout` ile sınırlı).
const FIRST_RTO: Duration = Duration::from_millis(250);

fn random_txid() -> TxId {
    let mut t = [0u8; 12];
    getrandom::fill(&mut t).expect("işletim sisteminin rastgele sayı üreteci");
    t
}

/// `sock`'un `server`'a göre dış adresi. `timeout` içinde cevap gelmezse `TimedOut`.
pub async fn binding(
    sock: &UdpSocket,
    server: SocketAddr,
    timeout: Duration,
) -> io::Result<SocketAddr> {
    let txid = random_txid();
    let mut req = Message::binding_request(txid);
    req.add(attr::SOFTWARE, &b"hop"[..]);
    let packet = req.encode(None, true);

    let deadline = Instant::now() + timeout;
    let mut rto = FIRST_RTO;
    let mut next_send = Instant::now();
    let mut buf = [0u8; 1500];
    loop {
        if Instant::now() >= next_send {
            sock.send_to(&packet, server).await?;
            next_send = (Instant::now() + rto).min(deadline);
            rto *= 2;
        }
        let wait = next_send.min(deadline);
        tokio::select! {
            _ = tokio::time::sleep_until(wait) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("{server} STUN sunucusundan cevap gelmedi"),
                    ));
                }
            }
            r = sock.recv_from(&mut buf) => {
                let (n, from) = r?;
                if from != server {
                    continue;
                }
                let Ok(msg) = Message::decode(&buf[..n]) else { continue };
                if msg.txid != txid {
                    continue;
                }
                match msg.class {
                    Class::Success => {
                        return msg.mapped_address().ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "STUN cevabında adres yok")
                        });
                    }
                    Class::Error => {
                        let (code, reason) = msg.error_code().unwrap_or((0, String::new()));
                        return Err(io::Error::other(format!("STUN hatası {code}: {reason}")));
                    }
                    _ => continue,
                }
            }
        }
    }
}
