//! STUN mesajları (RFC 8489; TURN öznitelikleri RFC 8656) — sans-io kodlama/çözme.
//! `docs/protocol-v2.md` §10.4–10.5, `docs/FAZ3-PLAN.md` §3.1.
//!
//! ```text
//!  0                   1                   2                   3
//! |0 0|     mesaj tipi (14 bit)   |         uzunluk (16 bit)          |
//! |                   magic cookie = 0x2112A442                       |
//! |                 işlem kimliği (96 bit)                            |
//! |   öznitelikler: tip (16) ‖ uzunluk (16) ‖ değer ‖ 4'e dolgu        |
//! ```
//!
//! - `MESSAGE-INTEGRITY`: HMAC-SHA1(anahtar, mesaj öznitelikten önceki kısmı), uzunluk alanı
//!   özniteliği içerecek şekilde ayarlanarak. Uzun süreli kimlikte anahtar
//!   `MD5(kullanıcı ":" realm ":" şifre)` ([`long_term_key`]; coturn REST kimlik bilgisi bu).
//! - `FINGERPRINT`: CRC-32(mesaj) XOR `0x5354554E`, her zaman son öznitelik.
//! - `MESSAGE-INTEGRITY`'den sonra gelen öznitelikler (`FINGERPRINT` hariç) yok sayılır.
//! - Dolgu baytlarının içeriğine bakılmaz (RFC 5769 örnekleri boşluk kullanır).
//!
//! **Ayrıştırma:** hop paketinin ilk baytı `0x40–0x7F` (§8.1), STUN'unki `0x00–0x3F`; TURN
//! ChannelData da `0x40–0x7F` olduğundan sunucudan gelen trafik kaynak adresle ayrılır.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use sha1::Sha1;

pub const MAGIC_COOKIE: u32 = 0x2112_A442;
pub const HEADER_LEN: usize = 20;
const FINGERPRINT_XOR: u32 = 0x5354_554E;
/// Bir STUN mesajının kabul edilen en fazla boyu.
pub const MAX_MESSAGE: usize = 1500;

pub type TxId = [u8; 12];

/// Yöntemler.
pub mod method {
    pub const BINDING: u16 = 0x001;
    pub const ALLOCATE: u16 = 0x003;
    pub const REFRESH: u16 = 0x004;
    pub const SEND: u16 = 0x006;
    pub const DATA: u16 = 0x007;
    pub const CREATE_PERMISSION: u16 = 0x008;
    pub const CHANNEL_BIND: u16 = 0x009;
}

/// Öznitelik tipleri.
pub mod attr {
    pub const MAPPED_ADDRESS: u16 = 0x0001;
    pub const USERNAME: u16 = 0x0006;
    pub const MESSAGE_INTEGRITY: u16 = 0x0008;
    pub const ERROR_CODE: u16 = 0x0009;
    pub const CHANNEL_NUMBER: u16 = 0x000C;
    pub const LIFETIME: u16 = 0x000D;
    pub const XOR_PEER_ADDRESS: u16 = 0x0012;
    pub const DATA: u16 = 0x0013;
    pub const REALM: u16 = 0x0014;
    pub const NONCE: u16 = 0x0015;
    pub const XOR_RELAYED_ADDRESS: u16 = 0x0016;
    pub const REQUESTED_TRANSPORT: u16 = 0x0019;
    pub const XOR_MAPPED_ADDRESS: u16 = 0x0020;
    pub const SOFTWARE: u16 = 0x8022;
    pub const FINGERPRINT: u16 = 0x8028;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Request,
    Indication,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StunError {
    #[error("STUN mesajı değil ya da kesik")]
    NotStun,
    #[error("uzunluk alanı tutarsız")]
    BadLength,
    #[error("öznitelik kesik")]
    TruncatedAttribute,
    #[error("FINGERPRINT tutmuyor")]
    BadFingerprint,
    #[error("FINGERPRINT son öznitelik değil")]
    FingerprintNotLast,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub typ: u16,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub class: Class,
    pub method: u16,
    pub txid: TxId,
    /// `MESSAGE-INTEGRITY` ve `FINGERPRINT` hariç öznitelikler, sırasıyla.
    pub attrs: Vec<Attr>,
    /// Çözülen mesajda `MESSAGE-INTEGRITY` vardı mı (doğrulama: [`verify_integrity`]).
    pub has_integrity: bool,
}

fn type_field(class: Class, method: u16) -> u16 {
    let c: u16 = match class {
        Class::Request => 0b00,
        Class::Indication => 0b01,
        Class::Success => 0b10,
        Class::Error => 0b11,
    };
    (method & 0x000F)
        | ((method & 0x0070) << 1)
        | ((method & 0x0F80) << 2)
        | ((c & 1) << 4)
        | ((c & 2) << 7)
}

fn split_type(t: u16) -> (Class, u16) {
    let method = (t & 0x000F) | ((t >> 1) & 0x0070) | ((t >> 2) & 0x0F80);
    let class = match ((t >> 4) & 1) | ((t >> 7) & 2) {
        0 => Class::Request,
        1 => Class::Indication,
        2 => Class::Success,
        _ => Class::Error,
    };
    (class, method)
}

/// Verinin STUN mesajı gibi görünüp görünmediği (başlık düzeyinde, ucuz kontrol).
pub fn is_stun(data: &[u8]) -> bool {
    data.len() >= HEADER_LEN
        && data[0] & 0xC0 == 0
        && u32::from_be_bytes([data[4], data[5], data[6], data[7]]) == MAGIC_COOKIE
        && usize::from(u16::from_be_bytes([data[2], data[3]])) % 4 == 0
}

/// Uzun süreli kimlik anahtarı: `MD5(kullanıcı:realm:şifre)`. Şifre SASLprep'ten geçmiş
/// kabul edilir (coturn REST şifreleri base64'tür, etkilenmez).
pub fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut h = Md5::new();
    h.update(username.as_bytes());
    h.update(b":");
    h.update(realm.as_bytes());
    h.update(b":");
    h.update(password.as_bytes());
    h.finalize().into()
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC her uzunlukta anahtar alır");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn xor_addr(addr: &SocketAddr, txid: &TxId) -> Vec<u8> {
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let port = addr.port() ^ (MAGIC_COOKIE >> 16) as u16;
    let mut v = Vec::with_capacity(20);
    match addr.ip() {
        IpAddr::V4(ip) => {
            v.extend_from_slice(&[0, 1]);
            v.extend_from_slice(&port.to_be_bytes());
            v.extend(ip.octets().iter().zip(cookie).map(|(a, b)| a ^ b));
        }
        IpAddr::V6(ip) => {
            v.extend_from_slice(&[0, 2]);
            v.extend_from_slice(&port.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&cookie);
            mask[4..].copy_from_slice(txid);
            v.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b));
        }
    }
    v
}

fn parse_xor_addr(v: &[u8], txid: &TxId) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let port = u16::from_be_bytes([v[2], v[3]]) ^ (MAGIC_COOKIE >> 16) as u16;
    let cookie = MAGIC_COOKIE.to_be_bytes();
    match (v[1], v.len()) {
        (1, 8) => {
            let o: Vec<u8> = v[4..8].iter().zip(cookie).map(|(a, b)| a ^ b).collect();
            Some(SocketAddr::new(
                Ipv4Addr::new(o[0], o[1], o[2], o[3]).into(),
                port,
            ))
        }
        (2, 20) => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&cookie);
            mask[4..].copy_from_slice(txid);
            let mut o = [0u8; 16];
            for (i, b) in o.iter_mut().enumerate() {
                *b = v[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(Ipv6Addr::from(o).into(), port))
        }
        _ => None,
    }
}

fn parse_plain_addr(v: &[u8]) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let port = u16::from_be_bytes([v[2], v[3]]);
    match (v[1], v.len()) {
        (1, 8) => Some(SocketAddr::new(
            Ipv4Addr::new(v[4], v[5], v[6], v[7]).into(),
            port,
        )),
        (2, 20) => {
            let o: [u8; 16] = v[4..20].try_into().ok()?;
            Some(SocketAddr::new(Ipv6Addr::from(o).into(), port))
        }
        _ => None,
    }
}

impl Message {
    pub fn new(class: Class, method: u16, txid: TxId) -> Self {
        Self {
            class,
            method,
            txid,
            attrs: Vec::new(),
            has_integrity: false,
        }
    }

    /// Binding isteği (kimliksiz).
    pub fn binding_request(txid: TxId) -> Self {
        Self::new(Class::Request, method::BINDING, txid)
    }

    pub fn add(&mut self, typ: u16, value: impl Into<Vec<u8>>) -> &mut Self {
        self.attrs.push(Attr {
            typ,
            value: value.into(),
        });
        self
    }

    pub fn add_xor_address(&mut self, typ: u16, addr: SocketAddr) -> &mut Self {
        let v = xor_addr(&addr, &self.txid);
        self.add(typ, v)
    }

    pub fn get(&self, typ: u16) -> Option<&[u8]> {
        self.attrs
            .iter()
            .find(|a| a.typ == typ)
            .map(|a| a.value.as_slice())
    }

    pub fn xor_address(&self, typ: u16) -> Option<SocketAddr> {
        parse_xor_addr(self.get(typ)?, &self.txid)
    }

    /// `XOR-MAPPED-ADDRESS`, yoksa eski `MAPPED-ADDRESS`.
    pub fn mapped_address(&self) -> Option<SocketAddr> {
        self.xor_address(attr::XOR_MAPPED_ADDRESS)
            .or_else(|| parse_plain_addr(self.get(attr::MAPPED_ADDRESS)?))
    }

    /// `(kod, açıklama)`.
    pub fn error_code(&self) -> Option<(u16, String)> {
        let v = self.get(attr::ERROR_CODE)?;
        if v.len() < 4 {
            return None;
        }
        let code = u16::from(v[2] & 0x07) * 100 + u16::from(v[3]);
        Some((code, String::from_utf8_lossy(&v[4..]).into_owned()))
    }

    pub fn text(&self, typ: u16) -> Option<String> {
        self.get(typ)
            .map(|v| String::from_utf8_lossy(v).into_owned())
    }

    /// Kodlar. `integrity`: `MESSAGE-INTEGRITY` anahtarı; `fingerprint`: `FINGERPRINT` eklensin mi.
    pub fn encode(&self, integrity: Option<&[u8]>, fingerprint: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        out.extend_from_slice(&type_field(self.class, self.method).to_be_bytes());
        out.extend_from_slice(&[0, 0]); // uzunluk sonra
        out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(&self.txid);
        for a in &self.attrs {
            push_attr(&mut out, a.typ, &a.value);
        }
        if let Some(key) = integrity {
            let l = out.len() - HEADER_LEN + 24;
            set_len(&mut out, l);
            let mac = hmac_sha1(key, &out);
            push_attr(&mut out, attr::MESSAGE_INTEGRITY, &mac);
        }
        if fingerprint {
            let l = out.len() - HEADER_LEN + 8;
            set_len(&mut out, l);
            let crc = crc32fast::hash(&out) ^ FINGERPRINT_XOR;
            push_attr(&mut out, attr::FINGERPRINT, &crc.to_be_bytes());
        }
        let l = out.len() - HEADER_LEN;
        set_len(&mut out, l);
        out
    }

    /// Çözer; `FINGERPRINT` varsa doğrular. `MESSAGE-INTEGRITY` için [`verify_integrity`].
    pub fn decode(data: &[u8]) -> Result<Self, StunError> {
        if !is_stun(data) || data.len() > MAX_MESSAGE {
            return Err(StunError::NotStun);
        }
        let len = usize::from(u16::from_be_bytes([data[2], data[3]]));
        if data.len() != HEADER_LEN + len {
            return Err(StunError::BadLength);
        }
        let (class, method) = split_type(u16::from_be_bytes([data[0], data[1]]));
        let txid: TxId = data[8..20].try_into().expect("12 bayt");
        let mut msg = Message::new(class, method, txid);
        let mut i = HEADER_LEN;
        while i < data.len() {
            if i + 4 > data.len() {
                return Err(StunError::TruncatedAttribute);
            }
            let typ = u16::from_be_bytes([data[i], data[i + 1]]);
            let alen = usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
            let start = i + 4;
            let end = start + alen;
            let padded = start + alen.div_ceil(4) * 4;
            if padded > data.len() {
                return Err(StunError::TruncatedAttribute);
            }
            match typ {
                attr::FINGERPRINT => {
                    if padded != data.len() || alen != 4 {
                        return Err(StunError::FingerprintNotLast);
                    }
                    let want = u32::from_be_bytes(data[start..end].try_into().expect("4 bayt"));
                    // CRC, uzunluk alanı mesajın tamamını gösterirken önceki baytlar üzerinden.
                    if crc32fast::hash(&data[..i]) ^ FINGERPRINT_XOR != want {
                        return Err(StunError::BadFingerprint);
                    }
                }
                attr::MESSAGE_INTEGRITY => msg.has_integrity = true,
                // MESSAGE-INTEGRITY'den sonrakiler (FINGERPRINT hariç) yok sayılır.
                _ if msg.has_integrity => {}
                _ => msg.attrs.push(Attr {
                    typ,
                    value: data[start..end].to_vec(),
                }),
            }
            i = padded;
        }
        Ok(msg)
    }
}

fn push_attr(out: &mut Vec<u8>, typ: u16, value: &[u8]) {
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
    out.resize(out.len() + (4 - value.len() % 4) % 4, 0);
}

fn set_len(out: &mut [u8], len: usize) {
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
}

/// Ham mesajın `MESSAGE-INTEGRITY`'sini doğrular (yoksa ya da tutmazsa `false`).
pub fn verify_integrity(data: &[u8], key: &[u8]) -> bool {
    if !is_stun(data) {
        return false;
    }
    let mut i = HEADER_LEN;
    while i + 4 <= data.len() {
        let typ = u16::from_be_bytes([data[i], data[i + 1]]);
        let alen = usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
        let next = i + 4 + alen.div_ceil(4) * 4;
        if typ == attr::MESSAGE_INTEGRITY {
            if alen != 20 || i + 24 > data.len() {
                return false;
            }
            let mut head = data[..i].to_vec();
            set_len(&mut head, i - HEADER_LEN + 24);
            let mac = hmac_sha1(key, &head);
            // Sabit zamanlı karşılaştırma.
            let got = &data[i + 4..i + 24];
            return mac.iter().zip(got).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
        }
        i = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    // RFC 5769 örnek mesajları (metinden programla çıkarıldı).
    const V21: &str = "000100582112a442b7e7a701bc34d686fa87dfae802200105354554e207465737420636c69656e74002400046e0001ff80290008932ff9b151263b36000600096576746a3a68367659202020000800149aeaa70cbfd8cb56781ef2b5b2d3f249c1b571a280280004e57a3bcf";
    const V22: &str = "0101003c2112a442b7e7a701bc34d686fa87dfae8022000b7465737420766563746f7220002000080001a147e112a643000800142b91f599fd9e90c38c7489f92af9ba53f06be7d780280004c07d4c96";
    const V23: &str = "010100482112a442b7e7a701bc34d686fa87dfae8022000b7465737420766563746f7220002000140002a1470113a9faa5d3f179bc25f4b5bed2b9d900080014a382954e4be67bf11784c97c8292c275bfe3ed4180280004c8fb0b4c";
    const V24: &str = "000100602112a44278ad3433c6ad72c029da412e00060012e3839ee38388e383aae38383e382afe382b900000015001c662f2f3439396b39353464364f4c33346f4c394653547679363473410014000b6578616d706c652e6f72670000080014f67024656dd64a3e02b8e0712e85c9a28ca89666";
    const SHORT_TERM: &[u8] = b"VOkJxbRl1RmTxUk/WvJxBt";

    #[test]
    fn rfc5769_request() {
        let raw = hex(V21);
        assert!(is_stun(&raw));
        let m = Message::decode(&raw).unwrap(); // FINGERPRINT doğrulandı
        assert_eq!((m.class, m.method), (Class::Request, method::BINDING));
        assert_eq!(m.text(attr::USERNAME).unwrap(), "evtj:h6vY");
        assert_eq!(m.text(attr::SOFTWARE).unwrap(), "STUN test client");
        assert!(m.has_integrity);
        assert!(verify_integrity(&raw, SHORT_TERM));
        assert!(!verify_integrity(&raw, b"yanlis"));
    }

    #[test]
    fn rfc5769_ipv4_and_ipv6_responses() {
        for (v, want) in [
            (V22, "192.0.2.1:32853"),
            (V23, "[2001:db8:1234:5678:11:2233:4455:6677]:32853"),
        ] {
            let raw = hex(v);
            let m = Message::decode(&raw).unwrap();
            assert_eq!((m.class, m.method), (Class::Success, method::BINDING));
            assert_eq!(m.mapped_address().unwrap(), want.parse().unwrap());
            assert_eq!(m.text(attr::SOFTWARE).unwrap(), "test vector");
            assert!(verify_integrity(&raw, SHORT_TERM));
        }
    }

    #[test]
    fn rfc5769_long_term_auth_reproduced_byte_for_byte() {
        let raw = hex(V24);
        let username = "\u{30DE}\u{30C8}\u{30EA}\u{30C3}\u{30AF}\u{30B9}";
        let key = long_term_key(username, "example.org", "TheMatrIX");
        let m = Message::decode(&raw).unwrap();
        assert!(verify_integrity(&raw, &key));
        assert_eq!(m.text(attr::NONCE).unwrap(), "f//499k954d6OL34oL9FSTvy64sA");
        // Kodlayıcımız aynı baytları üretir (bu örnekte dolgular sıfır).
        let mut ours = Message::new(Class::Request, method::BINDING, m.txid);
        ours.add(attr::USERNAME, username.as_bytes())
            .add(attr::NONCE, &b"f//499k954d6OL34oL9FSTvy64sA"[..])
            .add(attr::REALM, &b"example.org"[..]);
        assert_eq!(ours.encode(Some(&key), false), raw);
    }

    #[test]
    fn roundtrip_with_integrity_and_fingerprint() {
        let txid = [3u8; 12];
        let mut m = Message::new(Class::Success, method::ALLOCATE, txid);
        m.add_xor_address(
            attr::XOR_RELAYED_ADDRESS,
            "188.132.198.43:49177".parse().unwrap(),
        )
        .add_xor_address(
            attr::XOR_MAPPED_ADDRESS,
            "[2001:db8::1]:5000".parse().unwrap(),
        )
        .add(attr::LIFETIME, 600u32.to_be_bytes());
        let key = long_term_key("1795:PEER", "hop", "sifre");
        let raw = m.encode(Some(&key), true);
        let back = Message::decode(&raw).unwrap();
        assert_eq!(back.attrs, m.attrs);
        assert_eq!(
            back.xor_address(attr::XOR_RELAYED_ADDRESS).unwrap(),
            "188.132.198.43:49177".parse().unwrap()
        );
        assert_eq!(
            back.mapped_address().unwrap(),
            "[2001:db8::1]:5000".parse().unwrap()
        );
        assert!(verify_integrity(&raw, &key));
        // Tek bit değişirse FINGERPRINT tutmaz.
        let mut bad = raw.clone();
        bad[30] ^= 1;
        assert_eq!(Message::decode(&bad), Err(StunError::BadFingerprint));
    }

    #[test]
    fn error_code_and_type_bits() {
        let mut m = Message::new(Class::Error, method::ALLOCATE, [0; 12]);
        let mut v = vec![0, 0, 4, 1];
        v.extend_from_slice(b"Unauthorized");
        m.add(attr::ERROR_CODE, v);
        let raw = m.encode(None, false);
        // Allocate hata cevabı: 0x0113.
        assert_eq!(&raw[..2], &[0x01, 0x13]);
        let back = Message::decode(&raw).unwrap();
        assert_eq!(back.error_code().unwrap(), (401, "Unauthorized".into()));
        for (c, mth, t) in [
            (Class::Request, method::BINDING, 0x0001u16),
            (Class::Success, method::BINDING, 0x0101),
            (Class::Indication, method::DATA, 0x0017),
            (Class::Success, method::CHANNEL_BIND, 0x0109),
        ] {
            assert_eq!(type_field(c, mth), t);
            assert_eq!(split_type(t), (c, mth));
        }
    }

    #[test]
    fn rejects_non_stun_and_malformed() {
        assert!(!is_stun(&[0x41; 30]), "hop paketi (0x40–0x7F)");
        assert!(Message::decode(&[0; 10]).is_err());
        let mut raw = Message::binding_request([1; 12]).encode(None, true);
        raw[3] += 4; // uzunluk tutarsız
        assert_eq!(Message::decode(&raw), Err(StunError::BadLength));
        let mut raw = Message::binding_request([1; 12]).encode(None, false);
        raw.extend_from_slice(&[0x00, 0x06, 0x00, 0x09, b'a']); // kesik öznitelik
        let l = (raw.len() - HEADER_LEN) as u16;
        raw[2..4].copy_from_slice(&(l + 3).to_be_bytes());
        raw.extend_from_slice(&[0, 0, 0]);
        assert!(Message::decode(&raw).is_err());
        assert!(!verify_integrity(
            &Message::binding_request([1; 12]).encode(None, false),
            b"k"
        ));
    }
}
