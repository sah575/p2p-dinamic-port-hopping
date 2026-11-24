//! Uygulama düzeyi mesajlar (`docs/FAZ2-PLAN.md` §7, #37): oturumun güvenilir kanalı
//! üzerinden taşınan, kimlikli metin mesajları ve teslim makbuzları.
//!
//! ```text
//! TEXT     0xA1 ‖ 0x01 ‖ id[16] ‖ sent_at_ms u64 ‖ metin (UTF-8)
//! RECEIPT  0xA1 ‖ 0x02 ‖ id[16]
//! ```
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

pub type MsgId = [u8; 16];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMsg {
    Text {
        id: MsgId,
        /// Göndericinin duvar saati (Unix ms); kuyrukta bekleyen mesajın yazıldığı an.
        sent_at_ms: u64,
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
                text,
            } => {
                w.u8(TAG)
                    .u8(1)
                    .bytes(id)
                    .u64(*sent_at_ms)
                    .bytes(text.as_bytes());
            }
            AppMsg::Receipt { id } => {
                w.u8(TAG).u8(2).bytes(id);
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
            1 => {
                let id = r.array()?;
                let sent_at_ms = r.u64()?;
                let rest = r.rest();
                if rest.len() > MAX_TEXT {
                    return Err(DecodeError::InvalidValue("metin çok uzun"));
                }
                let text = std::str::from_utf8(rest)
                    .map_err(|_| DecodeError::InvalidValue("metin UTF-8 değil"))?
                    .to_string();
                Ok(AppMsg::Text {
                    id,
                    sent_at_ms,
                    text,
                })
            }
            2 => {
                let id = r.array()?;
                r.finish()?;
                Ok(AppMsg::Receipt { id })
            }
            _ => Err(DecodeError::InvalidValue("uygulama mesaj türü")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let t = AppMsg::Text {
            id: [7; 16],
            sent_at_ms: 1_795_000_000_000,
            text: "merhaba şahin 👋".into(),
        };
        assert_eq!(AppMsg::decode(&t.encode()).unwrap(), t);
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
}
