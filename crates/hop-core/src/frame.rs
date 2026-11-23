//! Şifreli paket içindeki frame'ler — `docs/protocol-v2.md` §8.2.
//!
//! Bir paket bir veya daha fazla frame taşır. Her frame `tip (u8)` ile başlar, alanlar
//! big-endian'dır. Bilinmeyen tip ya da bozuk alan tüm paketin atılmasına yol açar.

use crate::wire::{DecodeError, Reader, Writer};

/// Frame tipleri.
pub mod kind {
    pub const PADDING: u8 = 0x00;
    pub const PING: u8 = 0x01;
    pub const PONG: u8 = 0x02;
    pub const MSG: u8 = 0x03;
    pub const ACK: u8 = 0x04;
    pub const DATAGRAM: u8 = 0x05;
    pub const PROBE: u8 = 0x06;
    pub const PROBE_ACK: u8 = 0x07;
    pub const CLOSE: u8 = 0x3F;
}

/// `MSG` frame'inin sabit başlık boyutu (tip dahil).
pub const MSG_OVERHEAD: usize = 1 + 1 + 8 + 2 + 2 + 2;
/// `ACK` frame'inin boyutu (tip dahil).
pub const ACK_LEN: usize = 1 + 8 + 8 + 2 + 8;
/// `DATAGRAM` frame'inin sabit başlık boyutu (tip dahil).
pub const DATAGRAM_OVERHEAD: usize = 1 + 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Paketin kalanını sıfırla doldurur (boyut gizleme). Her zaman son frame'dir.
    Padding(usize),
    Ping {
        id: u32,
        t_send: u64,
    },
    Pong {
        id: u32,
        t_echo: u64,
        t_recv: u64,
        t_send: u64,
    },
    /// Güvenilir kanal parçası (§9).
    Msg {
        channel: u8,
        seq: u64,
        frag_idx: u16,
        frag_cnt: u16,
        data: Vec<u8>,
    },
    /// Kümülatif onay + seçici onay.
    /// - `cumulative`: bundan küçük tüm seq'ler alındı.
    /// - `largest`: alınan en büyük seq; `bitmap` bit i ⇒ `largest − 1 − i` alındı.
    Ack {
        cumulative: u64,
        largest: u64,
        delay_ms: u16,
        bitmap: u64,
    },
    Datagram(Vec<u8>),
    Probe([u8; 8]),
    ProbeAck([u8; 8]),
    Close {
        reason: u8,
    },
}

impl Frame {
    /// Kodlanmış boyut (bayt).
    pub fn encoded_len(&self) -> usize {
        match self {
            Frame::Padding(n) => *n,
            Frame::Ping { .. } => 1 + 4 + 8,
            Frame::Pong { .. } => 1 + 4 + 8 + 8 + 8,
            Frame::Msg { data, .. } => MSG_OVERHEAD + data.len(),
            Frame::Ack { .. } => ACK_LEN,
            Frame::Datagram(data) => DATAGRAM_OVERHEAD + data.len(),
            Frame::Probe(_) | Frame::ProbeAck(_) => 1 + 8,
            Frame::Close { .. } => 1 + 1,
        }
    }

    /// Alıcının ACK göndermesi gereken frame mi? (§9)
    pub fn is_ack_eliciting(&self) -> bool {
        matches!(self, Frame::Msg { .. })
    }

    fn encode_into(&self, w: &mut Writer) -> Result<(), EncodeError> {
        match self {
            Frame::Padding(n) => {
                if *n == 0 {
                    return Err(EncodeError::EmptyPadding);
                }
                w.bytes(&vec![0u8; *n]);
            }
            Frame::Ping { id, t_send } => {
                w.u8(kind::PING).u32(*id).u64(*t_send);
            }
            Frame::Pong {
                id,
                t_echo,
                t_recv,
                t_send,
            } => {
                w.u8(kind::PONG)
                    .u32(*id)
                    .u64(*t_echo)
                    .u64(*t_recv)
                    .u64(*t_send);
            }
            Frame::Msg {
                channel,
                seq,
                frag_idx,
                frag_cnt,
                data,
            } => {
                if *frag_cnt == 0 || frag_idx >= frag_cnt {
                    return Err(EncodeError::BadFragment);
                }
                w.u8(kind::MSG)
                    .u8(*channel)
                    .u64(*seq)
                    .u16(*frag_idx)
                    .u16(*frag_cnt)
                    .u16(len_u16(data)?)
                    .bytes(data);
            }
            Frame::Ack {
                cumulative,
                largest,
                delay_ms,
                bitmap,
            } => {
                if *cumulative > largest.saturating_add(1) {
                    return Err(EncodeError::BadAck);
                }
                w.u8(kind::ACK)
                    .u64(*cumulative)
                    .u64(*largest)
                    .u16(*delay_ms)
                    .u64(*bitmap);
            }
            Frame::Datagram(data) => {
                w.u8(kind::DATAGRAM).u16(len_u16(data)?).bytes(data);
            }
            Frame::Probe(c) => {
                w.u8(kind::PROBE).bytes(c);
            }
            Frame::ProbeAck(c) => {
                w.u8(kind::PROBE_ACK).bytes(c);
            }
            Frame::Close { reason } => {
                w.u8(kind::CLOSE).u8(*reason);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    #[error("frame listesi boş")]
    NoFrames,
    #[error("padding son frame olmalı ve boş olamaz")]
    EmptyPadding,
    #[error("padding son frame olmalı")]
    PaddingNotLast,
    #[error("ACK'te cumulative > largest + 1")]
    BadAck,
    #[error("geçersiz parça numarası")]
    BadFragment,
    #[error("veri çok büyük")]
    TooLarge,
}

fn len_u16(data: &[u8]) -> Result<u16, EncodeError> {
    u16::try_from(data.len()).map_err(|_| EncodeError::TooLarge)
}

/// Frame listesini düz metne kodlar.
pub fn encode_frames(frames: &[Frame]) -> Result<Vec<u8>, EncodeError> {
    if frames.is_empty() {
        return Err(EncodeError::NoFrames);
    }
    let last = frames.len() - 1;
    let mut w = Writer::new();
    for (i, f) in frames.iter().enumerate() {
        if matches!(f, Frame::Padding(_)) && i != last {
            return Err(EncodeError::PaddingNotLast);
        }
        f.encode_into(&mut w)?;
    }
    Ok(w.finish())
}

/// Düz metni frame listesine çözer. En az bir frame olmalıdır.
pub fn decode_frames(plaintext: &[u8]) -> Result<Vec<Frame>, DecodeError> {
    let mut frames = Vec::new();
    let mut r = Reader::new(plaintext);
    while !r.is_empty() {
        let t = r.u8()?;
        let frame = match t {
            kind::PADDING => {
                // Kalan her şey sıfır olmalı.
                let rest = r.rest();
                if rest.iter().any(|b| *b != 0) {
                    return Err(DecodeError::InvalidValue("padding"));
                }
                let n = 1 + rest.len();
                r.skip_rest();
                Frame::Padding(n)
            }
            kind::PING => Frame::Ping {
                id: r.u32()?,
                t_send: r.u64()?,
            },
            kind::PONG => Frame::Pong {
                id: r.u32()?,
                t_echo: r.u64()?,
                t_recv: r.u64()?,
                t_send: r.u64()?,
            },
            kind::MSG => {
                let channel = r.u8()?;
                let seq = r.u64()?;
                let frag_idx = r.u16()?;
                let frag_cnt = r.u16()?;
                if frag_cnt == 0 || frag_idx >= frag_cnt {
                    return Err(DecodeError::InvalidValue("fragment"));
                }
                let len = usize::from(r.u16()?);
                Frame::Msg {
                    channel,
                    seq,
                    frag_idx,
                    frag_cnt,
                    data: r.bytes(len)?.to_vec(),
                }
            }
            kind::ACK => {
                let cumulative = r.u64()?;
                let largest = r.u64()?;
                if cumulative > largest.saturating_add(1) {
                    return Err(DecodeError::InvalidValue("ack"));
                }
                Frame::Ack {
                    cumulative,
                    largest,
                    delay_ms: r.u16()?,
                    bitmap: r.u64()?,
                }
            }
            kind::DATAGRAM => {
                let len = usize::from(r.u16()?);
                Frame::Datagram(r.bytes(len)?.to_vec())
            }
            kind::PROBE => Frame::Probe(r.array()?),
            kind::PROBE_ACK => Frame::ProbeAck(r.array()?),
            kind::CLOSE => Frame::Close { reason: r.u8()? },
            _ => return Err(DecodeError::InvalidValue("frame type")),
        };
        frames.push(frame);
    }
    if frames.is_empty() {
        return Err(DecodeError::Truncated);
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_frames() -> Vec<Frame> {
        vec![
            Frame::Ping { id: 1, t_send: 2 },
            Frame::Pong {
                id: 1,
                t_echo: 2,
                t_recv: 3,
                t_send: 4,
            },
            Frame::Msg {
                channel: 1,
                seq: 99,
                frag_idx: 0,
                frag_cnt: 2,
                data: b"merhaba".to_vec(),
            },
            Frame::Ack {
                cumulative: 90,
                largest: 99,
                delay_ms: 5,
                bitmap: 0b1011,
            },
            Frame::Datagram(vec![1, 2, 3]),
            Frame::Probe([7; 8]),
            Frame::ProbeAck([7; 8]),
            Frame::Close { reason: 2 },
            Frame::Padding(10),
        ]
    }

    #[test]
    fn roundtrip_all_frames() {
        let frames = all_frames();
        let bytes = encode_frames(&frames).unwrap();
        let len: usize = frames.iter().map(Frame::encoded_len).sum();
        assert_eq!(bytes.len(), len);
        assert_eq!(decode_frames(&bytes).unwrap(), frames);
    }

    #[test]
    fn encode_rules() {
        assert_eq!(encode_frames(&[]), Err(EncodeError::NoFrames));
        assert_eq!(
            encode_frames(&[Frame::Padding(3), Frame::Close { reason: 0 }]),
            Err(EncodeError::PaddingNotLast)
        );
        assert_eq!(
            encode_frames(&[Frame::Padding(0)]),
            Err(EncodeError::EmptyPadding)
        );
        let bad = Frame::Msg {
            channel: 0,
            seq: 0,
            frag_idx: 2,
            frag_cnt: 2,
            data: vec![],
        };
        assert_eq!(encode_frames(&[bad]), Err(EncodeError::BadFragment));
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(decode_frames(&[]).is_err());
        assert!(decode_frames(&[0x99]).is_err());
        // Kesik PING
        assert!(decode_frames(&[kind::PING, 0, 0]).is_err());
        // Sıfır olmayan padding
        assert!(decode_frames(&[kind::PADDING, 0, 1]).is_err());
        // Uzunluğu verisinden büyük DATAGRAM
        assert!(decode_frames(&[kind::DATAGRAM, 0, 5, 1]).is_err());
        // frag_cnt = 0
        let mut msg = vec![kind::MSG, 0];
        msg.extend_from_slice(&[0; 8]);
        msg.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        assert!(decode_frames(&msg).is_err());
    }

    #[test]
    fn only_msg_is_ack_eliciting() {
        for f in all_frames() {
            assert_eq!(f.is_ack_eliciting(), matches!(f, Frame::Msg { .. }));
        }
    }
}
