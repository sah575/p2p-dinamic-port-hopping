//! Uygulama düzeyi mesajlar (`docs/FAZ2-PLAN.md` §7, #37): oturumun güvenilir kanalı
//! üzerinden taşınan, kimlikli metin mesajları ve teslim makbuzları.
//!
//! ```text
//! TEXT     0xA1 ‖ 0x01 ‖ id[16] ‖ sent_at_ms u64 ‖ metin (UTF-8)            (v1, yalnızca okunur)
//! RECEIPT  0xA1 ‖ 0x02 ‖ id[16]
//! TEXT2    0xA1 ‖ 0x03 ‖ id[16] ‖ sent_at_ms u64 ‖ ttl_s u32 ‖ bayrak u8
//!               ‖ [reply_id[16] ‖ alıntı_uzunluğu u16 ‖ alıntı (UTF-8)]    (bayrak bit0)
//!               ‖ metin (UTF-8)
//! ```
//!
//! `TEXT2` (Faz 5.1, `docs/FAZ5-PLAN.md` §4): `ttl_s` mesajın teslimden sonra kaç saniye
//! yaşayacağı (0 = süresiz); yanıt, alıntılanan mesajın kimliğini ve en çok
//! [`MAX_SNIPPET_CHARS`] karakterlik bir parçasını taşır (asıl mesaj silinmiş olsa da
//! görünsün diye). Gönderilen her metin `TEXT2`'dir; `TEXT` eski sürümlerden okunur.
//!
//! Kimlik, aynı mesajın (bağlantı koptuğu için) yeniden gönderilmesinde alıcının çift
//! kaydı önlemesini ve gönderenin hangi mesajın teslim edildiğini bilmesini sağlar.
//! `0xA1` ile başlamayan veri eski sürümlerin düz metin mesajıdır ([`AppMsg::Legacy`]);
//! geçerli UTF-8 metin `0xA1` baytıyla başlayamaz, karışma olmaz.

use crate::wire::{Reader, Writer};
use crate::DecodeError;

pub const TAG: u8 = 0xA1;
/// Bir metin mesajının en fazla boyu (bayt).
pub const MAX_TEXT: usize = 16 * 1024;

/// Yanıttaki alıntının en fazla karakter sayısı.
pub const MAX_SNIPPET_CHARS: usize = 200;
/// Bir mesajın en uzun ömrü (teslimden sonra): 7 gün.
pub const MAX_TTL_S: u32 = 7 * 24 * 3600;

pub type MsgId = [u8; 16];

/// Bir mesajın yanıtladığı mesaj.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub id: MsgId,
    /// Alıntılanan metnin başı (en çok [`MAX_SNIPPET_CHARS`] karakter).
    pub snippet: String,
}

impl Reply {
    /// Alıntıyı sınıra göre kısaltır (gerekirse sonuna `…`).
    pub fn new(id: MsgId, quoted: &str) -> Self {
        let snippet = if quoted.chars().count() > MAX_SNIPPET_CHARS {
            let mut s: String = quoted.chars().take(MAX_SNIPPET_CHARS - 1).collect();
            s.push('…');
            s
        } else {
            quoted.to_string()
        };
        Self { id, snippet }
    }
}

mod kind {
    pub const TEXT: u8 = 1;
    pub const RECEIPT: u8 = 2;
    pub const TEXT2: u8 = 3;
}

const FLAG_REPLY: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMsg {
    Text {
        id: MsgId,
        /// Göndericinin duvar saati (Unix ms); kuyrukta bekleyen mesajın yazıldığı an.
        sent_at_ms: u64,
        /// Teslimden sonra ömür (sn); 0 = süresiz (eski sürümün `TEXT`'i).
        ttl_s: u32,
        reply: Option<Reply>,
        text: String,
    },
    /// Alıcı mesajı kaydetti (✓✓).
    Receipt { id: MsgId },
    /// Kimliksiz düz metin (eski sürüm).
    Legacy(String),
}

impl AppMsg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            AppMsg::Text {
                id,
                sent_at_ms,
                ttl_s,
                reply,
                text,
            } => {
                w.u8(TAG)
                    .u8(kind::TEXT2)
                    .bytes(id)
                    .u64(*sent_at_ms)
                    .u32((*ttl_s).min(MAX_TTL_S))
                    .u8(if reply.is_some() { FLAG_REPLY } else { 0 });
                if let Some(r) = reply {
                    // Sınırı aşan alıntı kısaltılır (çözücü reddederdi).
                    let r = Reply::new(r.id, &r.snippet);
                    w.bytes(&r.id)
                        .u16(r.snippet.len() as u16)
                        .bytes(r.snippet.as_bytes());
                }
                w.bytes(text.as_bytes());
            }
            AppMsg::Receipt { id } => {
                w.u8(TAG).u8(kind::RECEIPT).bytes(id);
            }
            AppMsg::Legacy(t) => {
                w.bytes(t.as_bytes());
            }
        }
        w.finish()
    }

    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        if data.first() != Some(&TAG) {
            return Ok(AppMsg::Legacy(String::from_utf8_lossy(data).into_owned()));
        }
        let mut r = Reader::new(&data[1..]);
        match r.u8()? {
            kind::TEXT => {
                let id = r.array()?;
                let sent_at_ms = r.u64()?;
                Ok(AppMsg::Text {
                    id,
                    sent_at_ms,
                    ttl_s: 0,
                    reply: None,
                    text: text(r.rest())?,
                })
            }
            kind::TEXT2 => {
                let id = r.array()?;
                let sent_at_ms = r.u64()?;
                let ttl_s = r.u32()?;
                if ttl_s > MAX_TTL_S {
                    return Err(DecodeError::InvalidValue("süre çok uzun"));
                }
                let flags = r.u8()?;
                if flags & !FLAG_REPLY != 0 {
                    return Err(DecodeError::InvalidValue("mesaj bayrakları"));
                }
                let reply = if flags & FLAG_REPLY != 0 {
                    let rid = r.array()?;
                    let len = usize::from(r.u16()?);
                    let snippet = std::str::from_utf8(r.bytes(len)?)
                        .map_err(|_| DecodeError::InvalidValue("alıntı UTF-8 değil"))?;
                    if snippet.chars().count() > MAX_SNIPPET_CHARS {
                        return Err(DecodeError::InvalidValue("alıntı çok uzun"));
                    }
                    Some(Reply {
                        id: rid,
                        snippet: snippet.to_string(),
                    })
                } else {
                    None
                };
                Ok(AppMsg::Text {
                    id,
                    sent_at_ms,
                    ttl_s,
                    reply,
                    text: text(r.rest())?,
                })
            }
            kind::RECEIPT => {
                let id = r.array()?;
                r.finish()?;
                Ok(AppMsg::Receipt { id })
            }
            _ => Err(DecodeError::InvalidValue("uygulama mesaj türü")),
        }
    }
}

fn text(rest: &[u8]) -> Result<String, DecodeError> {
    if rest.len() > MAX_TEXT {
        return Err(DecodeError::InvalidValue("metin çok uzun"));
    }
    Ok(std::str::from_utf8(rest)
        .map_err(|_| DecodeError::InvalidValue("metin UTF-8 değil"))?
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let t = AppMsg::Text {
            id: [7; 16],
            sent_at_ms: 1_795_000_000_000,
            ttl_s: 300,
            reply: None,
            text: "merhaba şahin 👋".into(),
        };
        let enc = t.encode();
        assert_eq!(enc[1], kind::TEXT2);
        assert_eq!(AppMsg::decode(&enc).unwrap(), t);
        let y = AppMsg::Text {
            id: [8; 16],
            sent_at_ms: 5,
            ttl_s: 60,
            reply: Some(Reply::new([7; 16], "merhaba şahin 👋")),
            text: "sana da".into(),
        };
        assert_eq!(AppMsg::decode(&y.encode()).unwrap(), y);
        let r = AppMsg::Receipt { id: [9; 16] };
        let enc = r.encode();
        assert_eq!(enc.len(), 18);
        assert_eq!(AppMsg::decode(&enc).unwrap(), r);
    }

    #[test]
    fn legacy_and_errors() {
        // Eski sürümün düz metni.
        assert_eq!(
            AppMsg::decode(b"selam").unwrap(),
            AppMsg::Legacy("selam".into())
        );
        assert_eq!(AppMsg::decode(b"").unwrap(), AppMsg::Legacy(String::new()));
        // Geçerli UTF-8, 0xA1 ile başlayamaz (devam baytı).
        assert!(std::str::from_utf8(std::hint::black_box(&[TAG][..])).is_err());
        assert!(AppMsg::decode(&[TAG]).is_err());
        assert!(AppMsg::decode(&[TAG, 9]).is_err());
        assert!(AppMsg::decode(&[TAG, 2, 1, 2]).is_err(), "kısa makbuz");
        let mut long = vec![TAG, 2];
        long.extend_from_slice(&[0; 17]);
        assert!(AppMsg::decode(&long).is_err(), "fazla bayt");
        let mut bad = vec![TAG, 1];
        bad.extend_from_slice(&[0; 24]);
        bad.extend_from_slice(&[0xff, 0xfe]);
        assert!(AppMsg::decode(&bad).is_err(), "UTF-8 değil");
    }

    /// Eski sürümün `TEXT`'i okunur: süresiz, yanıtsız.
    #[test]
    fn v1_text_still_decodes() {
        let mut v1 = vec![TAG, kind::TEXT];
        v1.extend_from_slice(&[3; 16]);
        v1.extend_from_slice(&9u64.to_be_bytes());
        v1.extend_from_slice("eski".as_bytes());
        assert_eq!(
            AppMsg::decode(&v1).unwrap(),
            AppMsg::Text {
                id: [3; 16],
                sent_at_ms: 9,
                ttl_s: 0,
                reply: None,
                text: "eski".into(),
            }
        );
    }

    /// Uzun alıntı karakter sınırına kısaltılır (çok baytlı karakterler bölünmez).
    #[test]
    fn long_snippet_is_cut_on_chars() {
        let long = "ğ".repeat(500);
        let r = Reply::new([1; 16], &long);
        assert_eq!(r.snippet.chars().count(), MAX_SNIPPET_CHARS);
        assert!(r.snippet.ends_with('…'));
        // Elle uzun bırakılan alıntı da kodlanırken kısaltılır.
        let m = AppMsg::Text {
            id: [2; 16],
            sent_at_ms: 1,
            ttl_s: 1,
            reply: Some(Reply {
                id: [1; 16],
                snippet: long,
            }),
            text: String::new(),
        };
        match AppMsg::decode(&m.encode()).unwrap() {
            AppMsg::Text { reply: Some(r), .. } => {
                assert_eq!(r.snippet.chars().count(), MAX_SNIPPET_CHARS)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn text2_rejects_bad_input() {
        let ok = AppMsg::Text {
            id: [4; 16],
            sent_at_ms: 1,
            ttl_s: 300,
            reply: Some(Reply::new([5; 16], "alıntı")),
            text: "metin".into(),
        }
        .encode();
        assert!(AppMsg::decode(&ok).is_ok());
        // Süre üst sınırın üstünde.
        let mut bad = ok.clone();
        bad[26..30].copy_from_slice(&(MAX_TTL_S + 1).to_be_bytes());
        assert!(AppMsg::decode(&bad).is_err());
        // Bilinmeyen bayrak.
        let mut bad = ok.clone();
        bad[30] |= 0x80;
        assert!(AppMsg::decode(&bad).is_err());
        // Alıntı uzunluğu veriden büyük.
        let mut bad = ok.clone();
        bad[47..49].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(AppMsg::decode(&bad).is_err());
        // Kesik.
        for n in 2..31 {
            assert!(AppMsg::decode(&ok[..n]).is_err(), "{n}");
        }
        // Alıntı UTF-8 değil.
        let mut bad = ok.clone();
        bad[49] = 0xff;
        assert!(AppMsg::decode(&bad).is_err());
    }
}
