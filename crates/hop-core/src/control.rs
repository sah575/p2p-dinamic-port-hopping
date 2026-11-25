//! Kontrol kanalı mesajları — `docs/protocol-v2.md` §8.2 (kanal 0), §10.2, §11, §12, §13.
//!
//! Kontrol mesajları güvenilir kanalın (§9) 0 numaralı kanalında taşınır; yani şifreli,
//! sıralı ve kayıpsızdır. Her mesaj `tip (u8)` ile başlar, alanlar big-endian'dır.
//!
//! | Tip | Mesaj |
//! |---|---|
//! | 0x01 | `HOP_ANNOUNCE` — bir sonraki adımın adayları, protokol, config kimliği |
//! | 0x02 | `PATH_STATS` — biten adımın RTT/kayıp ölçümü |
//! | 0x10 | `CONFIG_PROPOSE` — çalışırken config değişikliği önerisi |
//! | 0x11 | `CONFIG_ACCEPT` — öneriye cevap |
//! | 0x20 | `EMERGENCY` — acil durum seviyesi ve yeni adaylar |
//! | 0x30 | `REKEY_INIT` — anahtar yenileme: kimlik, etkin adım, geçici açık anahtar |
//! | 0x31 | `REKEY_ACK` — kabul ve karşının geçici açık anahtarı |
//! | 0x32 | `REKEY_CANCEL` — yenileme iptali |
//!
//! Bilinen bir tipin bozuk gelmesi protokol hatasıdır. Bilinmeyen tip ise
//! [`ControlError::UnknownType`] döner; alıcı bunu yok sayar (ileriye uyumluluk).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use thiserror::Error;

use crate::config::Mode;
use crate::schedule::{InvalidPortRange, PortRange};
use crate::wire::{DecodeError, Reader, Writer};

/// Bir mesajdaki en fazla aday sayısı.
pub const MAX_CANDIDATES: usize = 8;
/// `PathStats::rtt_ms` için "ölçüm yok" değeri.
pub const RTT_UNKNOWN: u16 = u16::MAX;

mod kind {
    pub const HOP_ANNOUNCE: u8 = 0x01;
    pub const PATH_STATS: u8 = 0x02;
    pub const CANDIDATES: u8 = 0x03;
    pub const CONFIG_PROPOSE: u8 = 0x10;
    pub const CONFIG_ACCEPT: u8 = 0x11;
    pub const EMERGENCY: u8 = 0x20;
    pub const REKEY_INIT: u8 = 0x30;
    pub const REKEY_ACK: u8 = 0x31;
    pub const REKEY_CANCEL: u8 = 0x32;
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ControlError {
    #[error("bilinmeyen kontrol mesajı tipi 0x{0:02x}")]
    UnknownType(u8),
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    PortRange(#[from] InvalidPortRange),
    #[error("en fazla {MAX_CANDIDATES} aday olabilir")]
    TooManyCandidates,
}

/// Taşıma protokolü (§11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Udp,
    Tcp,
}

impl Transport {
    fn to_u8(self) -> u8 {
        match self {
            Transport::Udp => 0,
            Transport::Tcp => 1,
        }
    }

    fn from_u8(v: u8) -> Result<Self, DecodeError> {
        match v {
            0 => Ok(Transport::Udp),
            1 => Ok(Transport::Tcp),
            _ => Err(DecodeError::InvalidValue("transport")),
        }
    }
}

/// Aday adresin kaynağı (§10.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// Cihazın kendi arayüz adresi (LAN, global IPv6).
    Host,
    /// STUN ile öğrenilen dış adres.
    ServerReflexive,
    /// Karşı taraftan gelen doğrulanmış paketin kaynağı.
    PeerReflexive,
    /// TURN relay adresi.
    Relay,
    /// UPnP / NAT-PMP / PCP ile eşlenen adres.
    Mapped,
}

impl CandidateKind {
    fn to_u8(self) -> u8 {
        match self {
            CandidateKind::Host => 0,
            CandidateKind::ServerReflexive => 1,
            CandidateKind::PeerReflexive => 2,
            CandidateKind::Relay => 3,
            CandidateKind::Mapped => 4,
        }
    }

    fn from_u8(v: u8) -> Result<Self, DecodeError> {
        Ok(match v {
            0 => CandidateKind::Host,
            1 => CandidateKind::ServerReflexive,
            2 => CandidateKind::PeerReflexive,
            3 => CandidateKind::Relay,
            4 => CandidateKind::Mapped,
            _ => return Err(DecodeError::InvalidValue("candidate kind")),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub addr: SocketAddr,
}

/// Çalışırken değiştirilebilecek ayarlar (§13). `None` ⇒ değişmiyor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfigChanges {
    pub mode: Option<Mode>,
    pub port_range: Option<PortRange>,
    /// Port değiştirme aralığı (ms, [`crate::config::limits::INTERVAL_MS`] içinde). Etkin
    /// adımdan itibaren adımlar bu süreyle ilerler; etkin adımın başlangıcı değişmez.
    pub interval_ms: Option<u32>,
}

impl ConfigChanges {
    pub fn is_empty(&self) -> bool {
        self.mode.is_none() && self.port_range.is_none() && self.interval_ms.is_none()
    }
}

/// Biten bir adımın ölçümü (§11.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStats {
    pub step: u64,
    /// Düzleştirilmiş RTT (ms); ölçüm yoksa [`RTT_UNKNOWN`].
    pub rtt_ms: u16,
    /// Kayıp oranı, binde (0–1000).
    pub loss_permille: u16,
    /// Ölçümün dayandığı parça sayısı.
    pub samples: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMsg {
    /// Bir adımın yerel adayları (Faz 3.4): ör. o adımın soketinin STUN ile öğrenilen dış
    /// adresi. Karşı taraf o adımın karşı adresini bundan alır ve PROBE ile doğrular.
    /// `HOP_ANNOUNCE`'tan ayrıdır: AUTO müzakeresini etkilemez. Eski sürümler bilinmeyen
    /// tip olarak yok sayar.
    Candidates {
        step: u64,
        candidates: Vec<Candidate>,
    },
    HopAnnounce {
        step: u64,
        candidates: Vec<Candidate>,
        proto: Transport,
        config_id: u32,
    },
    PathStats(PathStats),
    ConfigPropose {
        config_id: u32,
        effective_step: u64,
        changes: ConfigChanges,
    },
    ConfigAccept {
        config_id: u32,
        accepted: bool,
        reason: u8,
    },
    Emergency {
        step: u64,
        level: u8,
        candidates: Vec<Candidate>,
    },
    RekeyInit {
        id: u32,
        effective_step: u64,
        epk: [u8; 32],
    },
    RekeyAck {
        id: u32,
        epk: [u8; 32],
    },
    RekeyCancel {
        id: u32,
    },
}

fn write_candidates(w: &mut Writer, cands: &[Candidate]) -> Result<(), ControlError> {
    if cands.len() > MAX_CANDIDATES {
        return Err(ControlError::TooManyCandidates);
    }
    w.u8(cands.len() as u8);
    for c in cands {
        w.u8(c.kind.to_u8());
        match c.addr.ip() {
            IpAddr::V4(ip) => w.u8(4).bytes(&ip.octets()),
            IpAddr::V6(ip) => w.u8(6).bytes(&ip.octets()),
        };
        w.u16(c.addr.port());
    }
    Ok(())
}

fn read_candidates(r: &mut Reader<'_>) -> Result<Vec<Candidate>, ControlError> {
    let n = usize::from(r.u8()?);
    if n > MAX_CANDIDATES {
        return Err(ControlError::TooManyCandidates);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let kind = CandidateKind::from_u8(r.u8()?)?;
        let ip = match r.u8()? {
            4 => IpAddr::V4(Ipv4Addr::from(r.array::<4>()?)),
            6 => IpAddr::V6(Ipv6Addr::from(r.array::<16>()?)),
            _ => return Err(DecodeError::InvalidValue("address family").into()),
        };
        let port = r.u16()?;
        if port == 0 {
            return Err(DecodeError::InvalidValue("port").into());
        }
        out.push(Candidate {
            kind,
            addr: SocketAddr::new(ip, port),
        });
    }
    Ok(out)
}

impl ControlMsg {
    pub fn encode(&self) -> Result<Vec<u8>, ControlError> {
        let mut w = Writer::new();
        match self {
            ControlMsg::Candidates { step, candidates } => {
                w.u8(kind::CANDIDATES).u64(*step);
                write_candidates(&mut w, candidates)?;
            }
            ControlMsg::HopAnnounce {
                step,
                candidates,
                proto,
                config_id,
            } => {
                w.u8(kind::HOP_ANNOUNCE).u64(*step);
                write_candidates(&mut w, candidates)?;
                w.u8(proto.to_u8()).u32(*config_id);
            }
            ControlMsg::PathStats(s) => {
                w.u8(kind::PATH_STATS)
                    .u64(s.step)
                    .u16(s.rtt_ms)
                    .u16(s.loss_permille.min(1000))
                    .u16(s.samples);
            }
            ControlMsg::ConfigPropose {
                config_id,
                effective_step,
                changes,
            } => {
                let flags = u8::from(changes.mode.is_some())
                    | (u8::from(changes.port_range.is_some()) << 1)
                    | (u8::from(changes.interval_ms.is_some()) << 2);
                w.u8(kind::CONFIG_PROPOSE)
                    .u32(*config_id)
                    .u64(*effective_step)
                    .u8(flags);
                if let Some(m) = changes.mode {
                    w.u8(m.to_u8());
                }
                if let Some(r) = changes.port_range {
                    w.u16(r.min()).u16(r.max());
                }
                if let Some(i) = changes.interval_ms {
                    w.u32(i);
                }
            }
            ControlMsg::ConfigAccept {
                config_id,
                accepted,
                reason,
            } => {
                w.u8(kind::CONFIG_ACCEPT)
                    .u32(*config_id)
                    .u8(u8::from(*accepted))
                    .u8(*reason);
            }
            ControlMsg::Emergency {
                step,
                level,
                candidates,
            } => {
                w.u8(kind::EMERGENCY).u64(*step).u8(*level);
                write_candidates(&mut w, candidates)?;
            }
            ControlMsg::RekeyInit {
                id,
                effective_step,
                epk,
            } => {
                w.u8(kind::REKEY_INIT)
                    .u32(*id)
                    .u64(*effective_step)
                    .bytes(epk);
            }
            ControlMsg::RekeyAck { id, epk } => {
                w.u8(kind::REKEY_ACK).u32(*id).bytes(epk);
            }
            ControlMsg::RekeyCancel { id } => {
                w.u8(kind::REKEY_CANCEL).u32(*id);
            }
        }
        Ok(w.finish())
    }

    pub fn decode(data: &[u8]) -> Result<Self, ControlError> {
        let mut r = Reader::new(data);
        let t = r.u8()?;
        let msg = match t {
            kind::CANDIDATES => ControlMsg::Candidates {
                step: r.u64()?,
                candidates: read_candidates(&mut r)?,
            },
            kind::HOP_ANNOUNCE => ControlMsg::HopAnnounce {
                step: r.u64()?,
                candidates: read_candidates(&mut r)?,
                proto: Transport::from_u8(r.u8()?)?,
                config_id: r.u32()?,
            },
            kind::PATH_STATS => {
                let s = PathStats {
                    step: r.u64()?,
                    rtt_ms: r.u16()?,
                    loss_permille: r.u16()?,
                    samples: r.u16()?,
                };
                if s.loss_permille > 1000 {
                    return Err(DecodeError::InvalidValue("loss").into());
                }
                ControlMsg::PathStats(s)
            }
            kind::CONFIG_PROPOSE => {
                let config_id = r.u32()?;
                let effective_step = r.u64()?;
                let flags = r.u8()?;
                if flags & !0b111 != 0 || flags == 0 {
                    return Err(DecodeError::InvalidValue("config flags").into());
                }
                let mode = if flags & 1 != 0 {
                    Some(Mode::from_u8(r.u8()?)?)
                } else {
                    None
                };
                let port_range = if flags & 2 != 0 {
                    Some(PortRange::new(r.u16()?, r.u16()?)?)
                } else {
                    None
                };
                let interval_ms = if flags & 4 != 0 {
                    let i = r.u32()?;
                    if !crate::config::limits::INTERVAL_MS.contains(&i) {
                        return Err(DecodeError::InvalidValue("interval").into());
                    }
                    Some(i)
                } else {
                    None
                };
                ControlMsg::ConfigPropose {
                    config_id,
                    effective_step,
                    changes: ConfigChanges {
                        mode,
                        port_range,
                        interval_ms,
                    },
                }
            }
            kind::CONFIG_ACCEPT => {
                let config_id = r.u32()?;
                let accepted = match r.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(DecodeError::InvalidValue("accepted").into()),
                };
                ControlMsg::ConfigAccept {
                    config_id,
                    accepted,
                    reason: r.u8()?,
                }
            }
            kind::EMERGENCY => {
                let step = r.u64()?;
                let level = r.u8()?;
                if !(1..=3).contains(&level) {
                    return Err(DecodeError::InvalidValue("emergency level").into());
                }
                ControlMsg::Emergency {
                    step,
                    level,
                    candidates: read_candidates(&mut r)?,
                }
            }
            kind::REKEY_INIT => ControlMsg::RekeyInit {
                id: r.u32()?,
                effective_step: r.u64()?,
                epk: r.array()?,
            },
            kind::REKEY_ACK => ControlMsg::RekeyAck {
                id: r.u32()?,
                epk: r.array()?,
            },
            kind::REKEY_CANCEL => ControlMsg::RekeyCancel { id: r.u32()? },
            other => return Err(ControlError::UnknownType(other)),
        };
        r.finish()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cands() -> Vec<Candidate> {
        vec![
            Candidate {
                kind: CandidateKind::Host,
                addr: "192.168.1.105:24788".parse().unwrap(),
            },
            Candidate {
                kind: CandidateKind::ServerReflexive,
                addr: "[2001:db8::1]:30269".parse().unwrap(),
            },
            Candidate {
                kind: CandidateKind::Relay,
                addr: "203.0.113.7:49200".parse().unwrap(),
            },
        ]
    }

    fn all() -> Vec<ControlMsg> {
        vec![
            ControlMsg::HopAnnounce {
                step: 42,
                candidates: cands(),
                proto: Transport::Tcp,
                config_id: 7,
            },
            ControlMsg::HopAnnounce {
                step: 0,
                candidates: vec![],
                proto: Transport::Udp,
                config_id: 0,
            },
            ControlMsg::Candidates {
                step: 7,
                candidates: cands(),
            },
            ControlMsg::PathStats(PathStats {
                step: 9,
                rtt_ms: 37,
                loss_permille: 12,
                samples: 140,
            }),
            ControlMsg::ConfigPropose {
                config_id: 3,
                effective_step: 12,
                changes: ConfigChanges {
                    mode: Some(Mode::Udp),
                    port_range: Some(PortRange::new(15000, 25000).unwrap()),
                    interval_ms: None,
                },
            },
            ControlMsg::ConfigPropose {
                config_id: 5,
                effective_step: 20,
                changes: ConfigChanges {
                    mode: None,
                    port_range: Some(PortRange::new(40000, 41000).unwrap()),
                    interval_ms: None,
                },
            },
            ControlMsg::ConfigPropose {
                config_id: 7,
                effective_step: 30,
                changes: ConfigChanges {
                    mode: Some(Mode::Auto),
                    port_range: None,
                    interval_ms: Some(15_000),
                },
            },
            ControlMsg::ConfigAccept {
                config_id: 3,
                accepted: false,
                reason: 2,
            },
            ControlMsg::Emergency {
                step: 13,
                level: 2,
                candidates: cands(),
            },
            ControlMsg::RekeyInit {
                id: 4,
                effective_step: 99,
                epk: [7; 32],
            },
            ControlMsg::RekeyAck {
                id: 4,
                epk: [8; 32],
            },
            ControlMsg::RekeyCancel { id: 4 },
        ]
    }

    #[test]
    fn roundtrip_all() {
        for m in all() {
            let bytes = m.encode().unwrap();
            assert_eq!(ControlMsg::decode(&bytes).unwrap(), m, "{m:?}");
        }
    }

    #[test]
    fn hop_announce_layout() {
        let m = ControlMsg::HopAnnounce {
            step: 1,
            candidates: vec![Candidate {
                kind: CandidateKind::Host,
                addr: "10.0.0.2:20001".parse().unwrap(),
            }],
            proto: Transport::Udp,
            config_id: 2,
        };
        let expected: Vec<u8> = [
            &[0x01][..],
            &1u64.to_be_bytes(),
            &[1, 0, 4, 10, 0, 0, 2],
            &20001u16.to_be_bytes(),
            &[0],
            &2u32.to_be_bytes(),
        ]
        .concat();
        assert_eq!(m.encode().unwrap(), expected);
    }

    #[test]
    fn candidate_limit() {
        let many = vec![cands()[0]; MAX_CANDIDATES + 1];
        let m = ControlMsg::Emergency {
            step: 1,
            level: 1,
            candidates: many,
        };
        assert_eq!(m.encode(), Err(ControlError::TooManyCandidates));
    }

    #[test]
    fn unknown_type_is_distinguishable() {
        assert_eq!(
            ControlMsg::decode(&[0x7f, 1, 2]),
            Err(ControlError::UnknownType(0x7f))
        );
    }

    #[test]
    fn malformed_known_types_rejected() {
        // Kesik mesajlar
        for m in all() {
            let bytes = m.encode().unwrap();
            assert!(ControlMsg::decode(&bytes[..bytes.len() - 1]).is_err());
            let mut longer = bytes.clone();
            longer.push(0);
            assert!(ControlMsg::decode(&longer).is_err());
        }
        // Geçersiz değerler
        let mut stats = all()[2].encode().unwrap();
        stats[11] = 0xff; // loss > 1000
        stats[12] = 0xff;
        assert!(ControlMsg::decode(&stats).is_err());

        let em = ControlMsg::Emergency {
            step: 1,
            level: 1,
            candidates: vec![],
        };
        let mut bytes = em.encode().unwrap();
        bytes[9] = 4; // seviye 1..=3 olmalı
        assert!(ControlMsg::decode(&bytes).is_err());

        // Boş config önerisi
        let mut empty = vec![0x10];
        empty.extend_from_slice(&[0; 12]);
        empty.push(0);
        assert!(ControlMsg::decode(&empty).is_err());

        // Port 0'lı aday
        let mut zero = vec![0x01];
        zero.extend_from_slice(&0u64.to_be_bytes());
        zero.extend_from_slice(&[1, 0, 4, 10, 0, 0, 1, 0, 0, 0]);
        zero.extend_from_slice(&0u32.to_be_bytes());
        assert!(ControlMsg::decode(&zero).is_err());
    }
}
