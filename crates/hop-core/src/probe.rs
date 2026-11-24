//! Oturum başlamadan önce yol doğrulama (PROBE / PROBE_ACK) ve aday kodlaması.
//! `docs/protocol-v2.md` §10.2–10.3, `docs/FAZ2-PLAN.md` §7.
//!
//! Sunucu üzerinden kurulan oturumda taraflar adaylarını (IP + port) şifreli sinyal
//! kanalından değiş tokuş eder, sonra birbirinin tüm adaylarına PROBE atar. Karşılıklı
//! gönderim IPv6 durum tutan güvenlik duvarlarını da açar.
//!
//! **Anahtar ayrımı:** PROBE paketleri veri paketlerinin anahtarlarını kullanmaz; oturum
//! sırrından ayrı bir anahtar türetilir (`HKDF-Expand(S, "hop/v2 probe")`). Nonce her
//! pakette rastgeledir (sayaç durumu yok, sıra dışı UDP teslimi sorun değil). Paket,
//! göndereni (`PeerIndex`) taşır: kendi PROBE'umuz bize geri yansıtılırsa reddedilir.
//!
//! ```text
//! "HOPP" ‖ tür u8 ‖ nonce[12] ‖ AEAD(k, nonce, aad = "HOPP" ‖ tür, gönderen u8 ‖ challenge[8])
//! ```

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use zeroize::Zeroizing;

use crate::keys::SessionSecret;
use crate::schedule::PeerIndex;
use crate::wire::{Reader, Writer};
use crate::DecodeError;

pub const MAGIC: [u8; 4] = *b"HOPP";
/// Mühürlenmiş PROBE paketinin boyu.
pub const PROBE_LEN: usize = 4 + 1 + 12 + 1 + 8 + 16;
/// Bir mesajdaki en fazla aday (§8.2).
pub const MAX_CANDIDATES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeKind {
    Probe = 1,
    Ack = 2,
}

/// PROBE paketleri için anahtar.
pub struct ProbeKey(Zeroizing<[u8; 32]>);

impl ProbeKey {
    pub fn new(secret: &SessionSecret) -> Self {
        Self(secret.expand_label(b"hop/v2 probe"))
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(self.0.as_ref()))
    }

    /// `nonce` her paket için rastgele olmalı.
    pub fn seal(
        &self,
        kind: ProbeKind,
        sender: PeerIndex,
        challenge: [u8; 8],
        nonce: [u8; 12],
    ) -> Vec<u8> {
        let mut aad = MAGIC.to_vec();
        aad.push(kind as u8);
        let mut plain = [0u8; 9];
        plain[0] = sender.as_u8();
        plain[1..].copy_from_slice(&challenge);
        let ct = self
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &plain,
                    aad: &aad,
                },
            )
            .expect("ChaCha20-Poly1305 şifreleme başarısız olmaz");
        let mut out = aad;
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    /// Doğrulanmış paket: (tür, challenge). Karşı taraftan (`local` değil) gelmeli.
    pub fn open(&self, packet: &[u8], local: PeerIndex) -> Option<(ProbeKind, [u8; 8])> {
        if packet.len() != PROBE_LEN || packet[..4] != MAGIC {
            return None;
        }
        let kind = match packet[4] {
            1 => ProbeKind::Probe,
            2 => ProbeKind::Ack,
            _ => return None,
        };
        let plain = self
            .cipher()
            .decrypt(
                Nonce::from_slice(&packet[5..17]),
                Payload {
                    msg: &packet[17..],
                    aad: &packet[..5],
                },
            )
            .ok()?;
        let sender = match plain[0] {
            0 => PeerIndex::A,
            1 => PeerIndex::B,
            _ => return None,
        };
        if sender == local {
            return None;
        }
        Some((kind, plain[1..].try_into().ok()?))
    }
}

/// Oturum boyunca açık kalan sinyal bağı (sunucu üzerinden) için anahtar — Faz 3.5.
///
/// El sıkışmadaki Noise transport kanalı sıralı nonce kullanır ve oturum kurulunca bırakılır;
/// bu bağ oturum sırrından ayrı türetilen anahtarla (`HKDF-Expand(S, "hop/v2 signal link")`)
/// ve her mesajda rastgele nonce ile çalışır: sıra bozulsa da açılır, durum tutmaz. Gönderen
/// `PeerIndex` AAD'dedir; kendi mesajımız bize yansıtılırsa açılmaz. Sunucu içeriği göremez.
///
/// ```text
/// nonce[12] ‖ AEAD(k, nonce, aad = "hop/v2 link" ‖ gönderen u8, düz metin)
/// ```
pub struct LinkKey(Zeroizing<[u8; 32]>);

const LINK_AAD: &[u8] = b"hop/v2 link";

impl LinkKey {
    pub fn new(secret: &SessionSecret) -> Self {
        Self(secret.expand_label(b"hop/v2 signal link"))
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(self.0.as_ref()))
    }

    fn aad(sender: PeerIndex) -> Vec<u8> {
        let mut a = LINK_AAD.to_vec();
        a.push(sender.as_u8());
        a
    }

    /// `nonce` her mesaj için rastgele olmalı.
    pub fn seal(&self, sender: PeerIndex, plaintext: &[u8], nonce: [u8; 12]) -> Vec<u8> {
        let ct = self
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &Self::aad(sender),
                },
            )
            .expect("ChaCha20-Poly1305 şifreleme başarısız olmaz");
        let mut out = nonce.to_vec();
        out.extend_from_slice(&ct);
        out
    }

    /// Karşı taraftan (`local` değil) gelen mesajı açar.
    pub fn open(&self, local: PeerIndex, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < 12 + 16 {
            return None;
        }
        self.cipher()
            .decrypt(
                Nonce::from_slice(&data[..12]),
                Payload {
                    msg: &data[12..],
                    aad: &Self::aad(local.other()),
                },
            )
            .ok()
    }
}

/// Aday türü (§8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Host = 0,
    ServerReflexive = 1,
    PeerReflexive = 2,
    Relay = 3,
    Mapped = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub addr: SocketAddr,
}

impl Candidate {
    pub fn host(addr: SocketAddr) -> Self {
        Self {
            kind: CandidateKind::Host,
            addr,
        }
    }

    /// Öncelik (küçük = önce), §10.3: global IPv6 > IPv4 LAN > diğerleri > relay.
    pub fn priority(&self) -> u8 {
        match (self.kind, self.addr.ip()) {
            (CandidateKind::Relay, _) => 4,
            (CandidateKind::Host, IpAddr::V6(ip)) if is_global_v6(&ip) => 1,
            (CandidateKind::Host, IpAddr::V4(ip)) if ip.is_private() => 2,
            _ => 3,
        }
    }
}

/// `2000::/3` (genel tek yönlü yayın).
pub fn is_global_v6(ip: &Ipv6Addr) -> bool {
    ip.segments()[0] & 0xe000 == 0x2000
}

/// K1: TCP yalnızca doğrudan erişilen yolda. Karşı adres özel/yerel IPv4 (aynı LAN), loopback
/// ya da global IPv6 ise doğrudan sayılır. Genel IPv4 bir NAT'ın dış adresi olabilir (srflx,
/// prflx, CGNAT): orada TCP delinemez, yalnızca UDP.
pub fn is_direct_path(peer: IpAddr) -> bool {
    match peer {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => is_global_v6(&ip) || ip.is_loopback(),
    }
}

/// `n u8 ‖ (tür u8 ‖ aile u8 ‖ IP ‖ port u16) × n`
pub fn encode_candidates(c: &[Candidate]) -> Vec<u8> {
    let c = &c[..c.len().min(MAX_CANDIDATES)];
    let mut w = Writer::new();
    w.u8(c.len() as u8);
    for cand in c {
        w.u8(cand.kind as u8);
        match cand.addr.ip() {
            IpAddr::V4(ip) => w.u8(4).bytes(&ip.octets()),
            IpAddr::V6(ip) => w.u8(6).bytes(&ip.octets()),
        };
        w.u16(cand.addr.port());
    }
    w.finish()
}

pub fn decode_candidates(data: &[u8]) -> Result<Vec<Candidate>, DecodeError> {
    let mut r = Reader::new(data);
    let c = decode_candidates_from(&mut r)?;
    r.finish()?;
    Ok(c)
}

fn decode_candidates_from(r: &mut Reader<'_>) -> Result<Vec<Candidate>, DecodeError> {
    let n = usize::from(r.u8()?);
    if n > MAX_CANDIDATES {
        return Err(DecodeError::InvalidValue("aday sayısı"));
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let kind = match r.u8()? {
            0 => CandidateKind::Host,
            1 => CandidateKind::ServerReflexive,
            2 => CandidateKind::PeerReflexive,
            3 => CandidateKind::Relay,
            4 => CandidateKind::Mapped,
            _ => return Err(DecodeError::InvalidValue("aday türü")),
        };
        let ip = match r.u8()? {
            4 => IpAddr::V4(Ipv4Addr::from(r.array::<4>()?)),
            6 => IpAddr::V6(Ipv6Addr::from(r.array::<16>()?)),
            _ => return Err(DecodeError::InvalidValue("adres ailesi")),
        };
        let port = r.u16()?;
        if port == 0 {
            return Err(DecodeError::InvalidValue("port 0"));
        }
        out.push(Candidate {
            kind,
            addr: SocketAddr::new(ip, port),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> ProbeKey {
        ProbeKey::new(&SessionSecret::from_bytes([b; 32]))
    }

    #[test]
    fn probe_roundtrip_and_rejections() {
        let k = key(1);
        let p = k.seal(ProbeKind::Probe, PeerIndex::A, [9; 8], [3; 12]);
        assert_eq!(p.len(), PROBE_LEN);
        assert_eq!(k.open(&p, PeerIndex::B), Some((ProbeKind::Probe, [9; 8])));
        // Kendi paketimiz bize yansıtılırsa reddedilir.
        assert_eq!(k.open(&p, PeerIndex::A), None);
        // Başka oturumun anahtarı.
        assert_eq!(key(2).open(&p, PeerIndex::B), None);
        // Tür değiştirilirse (PROBE → ACK) doğrulama tutmaz.
        let mut t = p.clone();
        t[4] = 2;
        assert_eq!(k.open(&t, PeerIndex::B), None);
        let mut t = p.clone();
        t[20] ^= 1;
        assert_eq!(k.open(&t, PeerIndex::B), None);
        assert_eq!(k.open(&p[..p.len() - 1], PeerIndex::B), None);
        let a = k.seal(ProbeKind::Ack, PeerIndex::B, [9; 8], [4; 12]);
        assert_eq!(k.open(&a, PeerIndex::A), Some((ProbeKind::Ack, [9; 8])));
    }

    #[test]
    fn link_roundtrip_and_rejections() {
        let s = SessionSecret::from_bytes([1; 32]);
        let k = LinkKey::new(&s);
        let m = k.seal(PeerIndex::A, b"aday listesi", [5; 12]);
        assert_eq!(k.open(PeerIndex::B, &m).unwrap(), b"aday listesi");
        assert!(
            k.open(PeerIndex::A, &m).is_none(),
            "kendi mesajımız yansıtıldı"
        );
        assert!(LinkKey::new(&SessionSecret::from_bytes([2; 32]))
            .open(PeerIndex::B, &m)
            .is_none());
        let mut bad = m.clone();
        bad[15] ^= 1;
        assert!(k.open(PeerIndex::B, &bad).is_none());
        assert!(k.open(PeerIndex::B, &m[..20]).is_none());
        // Bağ anahtarı PROBE anahtarından farklı.
        assert_ne!(k.0.as_ref(), ProbeKey::new(&s).0.as_ref());
    }

    #[test]
    fn probe_key_differs_from_data_keys() {
        let s = SessionSecret::from_bytes([7; 32]);
        let chain = crate::keys::KeyChain::new(&s).keys();
        let pk = ProbeKey::new(&s);
        assert_ne!(pk.0.as_ref(), chain.send_key(PeerIndex::A));
        assert_ne!(pk.0.as_ref(), chain.send_key(PeerIndex::B));
    }

    #[test]
    fn direct_path_rule() {
        for (ip, direct) in [
            ("192.168.1.105", true),
            ("10.223.15.140", true),
            ("127.0.0.1", true),
            ("188.132.198.43", false),
            ("198.51.100.146", false),
            ("2001:db8:19d0:9500::1", true),
            ("::1", true),
            ("fe80::1", false),
        ] {
            assert_eq!(is_direct_path(ip.parse().unwrap()), direct, "{ip}");
        }
    }

    #[test]
    fn candidates_roundtrip_and_priority() {
        let c = vec![
            Candidate::host("192.168.1.5:4000".parse().unwrap()),
            Candidate::host("[2001:db8::1]:5000".parse().unwrap()),
            Candidate {
                kind: CandidateKind::Relay,
                addr: "203.0.113.1:3478".parse().unwrap(),
            },
        ];
        let enc = encode_candidates(&c);
        assert_eq!(decode_candidates(&enc).unwrap(), c);
        assert_eq!(c[1].priority(), 1);
        assert_eq!(c[0].priority(), 2);
        assert_eq!(c[2].priority(), 4);
        assert_eq!(
            Candidate::host("[fe80::1]:1".parse().unwrap()).priority(),
            3
        );

        assert!(decode_candidates(&[9]).is_err());
        assert!(
            decode_candidates(&[1, 0, 4, 1, 2, 3, 4, 0, 0]).is_err(),
            "port 0"
        );
        assert!(
            decode_candidates(&[1, 0, 5, 1, 2, 3, 4, 0, 1]).is_err(),
            "aile"
        );
        let many = vec![c[0]; 12];
        assert_eq!(
            decode_candidates(&encode_candidates(&many)).unwrap().len(),
            MAX_CANDIDATES
        );
    }
}
