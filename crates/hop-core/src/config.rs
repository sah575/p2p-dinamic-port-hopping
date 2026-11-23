//! Oturum parametreleri ve müzakeresi — `docs/protocol-v2.md` §6.5.
//!
//! Her iki taraf da el sıkışmada kendi tercihini gönderir. Sonuç, iki girdinin
//! **simetrik** bir fonksiyonudur (`negotiate(a, b) == negotiate(b, a)`), bu yüzden
//! iki taraf mesaj sırasından bağımsız olarak aynı parametrelere ulaşır.
//!
//! Çalışırken config değişikliği (§13) ileride bu modüle eklenecek.

use thiserror::Error;

use crate::schedule::{InvalidPortRange, PortRange};
use crate::wire::{DecodeError, Reader, Writer};

/// Taşıma modu. §11
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Udp,
    Tcp,
}

impl Mode {
    pub(crate) fn to_u8(self) -> u8 {
        match self {
            Mode::Auto => 0,
            Mode::Udp => 1,
            Mode::Tcp => 2,
        }
    }

    pub(crate) fn from_u8(v: u8) -> Result<Self, DecodeError> {
        match v {
            0 => Ok(Mode::Auto),
            1 => Ok(Mode::Udp),
            2 => Ok(Mode::Tcp),
            _ => Err(DecodeError::InvalidValue("mode")),
        }
    }
}

/// Bir peer'ın önerdiği ya da müzakere sonucu oluşan oturum parametreleri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionParams {
    pub interval_ms: u32,
    pub port_range: PortRange,
    pub mode: Mode,
    pub heartbeat_ms: u32,
    /// El sıkışma bittikten sonra adım 0'a kadar bekleme.
    pub start_delay_ms: u32,
}

/// Kabul edilen değer sınırları.
pub mod limits {
    pub const INTERVAL_MS: std::ops::RangeInclusive<u32> = 2_000..=3_600_000;
    pub const HEARTBEAT_MS: std::ops::RangeInclusive<u32> = 200..=60_000;
    pub const START_DELAY_MS: std::ops::RangeInclusive<u32> = 500..=60_000;
}

/// Eski adımın açık tutulma süresi (G). §6.5
pub const GRACE_MS: u32 = 2_000;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParamsError {
    #[error("{field} sınır dışında: {value}")]
    OutOfRange { field: &'static str, value: u32 },
    #[error(transparent)]
    PortRange(#[from] InvalidPortRange),
    #[error("port aralıkları kesişmiyor")]
    DisjointPortRanges,
    #[error("taraflar farklı sabit modlar istiyor: {0:?} / {1:?}")]
    ConflictingModes(Mode, Mode),
    #[error(transparent)]
    Decode(#[from] DecodeError),
}

impl SessionParams {
    pub const ENCODED_LEN: usize = 4 + 2 + 2 + 1 + 4 + 4;

    pub fn desktop() -> Self {
        Self {
            interval_ms: 10_000,
            port_range: PortRange::DEFAULT,
            mode: Mode::Auto,
            heartbeat_ms: 1_000,
            start_delay_ms: 3_000,
        }
    }

    pub fn mobile() -> Self {
        Self {
            interval_ms: 20_000,
            heartbeat_ms: 5_000,
            ..Self::desktop()
        }
    }

    /// Bir sonraki adımı hazırlama süresi: max(2 sn, 0.3·T). §6.5
    pub fn lead_ms(&self) -> u32 {
        (self.interval_ms / 10 * 3).max(2_000)
    }

    pub fn validate(&self) -> Result<(), ParamsError> {
        check("interval_ms", self.interval_ms, limits::INTERVAL_MS)?;
        check("heartbeat_ms", self.heartbeat_ms, limits::HEARTBEAT_MS)?;
        check(
            "start_delay_ms",
            self.start_delay_ms,
            limits::START_DELAY_MS,
        )?;
        Ok(())
    }

    /// İki tarafın tercihlerinden ortak parametreleri üretir (simetrik).
    ///
    /// - Süreler: büyük olan (yavaş/kısıtlı cihaz belirler).
    /// - Port aralığı: kesişim.
    /// - Mod: ikisi aynıysa o; biri AUTO ise diğerinin sabit modu; iki farklı sabit mod hata.
    pub fn negotiate(a: &Self, b: &Self) -> Result<Self, ParamsError> {
        a.validate()?;
        b.validate()?;
        let min = a.port_range.min().max(b.port_range.min());
        let max = a.port_range.max().min(b.port_range.max());
        if min > max {
            return Err(ParamsError::DisjointPortRanges);
        }
        let mode = match (a.mode, b.mode) {
            (x, y) if x == y => x,
            (Mode::Auto, m) | (m, Mode::Auto) => m,
            (x, y) => return Err(ParamsError::ConflictingModes(x, y)),
        };
        Ok(Self {
            interval_ms: a.interval_ms.max(b.interval_ms),
            port_range: PortRange::new(min, max)?,
            mode,
            heartbeat_ms: a.heartbeat_ms.max(b.heartbeat_ms),
            start_delay_ms: a.start_delay_ms.max(b.start_delay_ms),
        })
    }

    pub(crate) fn encode_into(&self, w: &mut Writer) {
        w.u32(self.interval_ms)
            .u16(self.port_range.min())
            .u16(self.port_range.max())
            .u8(self.mode.to_u8())
            .u32(self.heartbeat_ms)
            .u32(self.start_delay_ms);
    }

    pub(crate) fn decode_from(r: &mut Reader<'_>) -> Result<Self, ParamsError> {
        let interval_ms = r.u32()?;
        let port_range = PortRange::new(r.u16()?, r.u16()?)?;
        Ok(Self {
            interval_ms,
            port_range,
            mode: Mode::from_u8(r.u8()?)?,
            heartbeat_ms: r.u32()?,
            start_delay_ms: r.u32()?,
        })
    }
}

impl Default for SessionParams {
    fn default() -> Self {
        Self::desktop()
    }
}

fn check(
    field: &'static str,
    value: u32,
    range: std::ops::RangeInclusive<u32>,
) -> Result<(), ParamsError> {
    if range.contains(&value) {
        Ok(())
    } else {
        Err(ParamsError::OutOfRange { field, value })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_and_mobile_negotiate_to_slower() {
        let p =
            SessionParams::negotiate(&SessionParams::desktop(), &SessionParams::mobile()).unwrap();
        assert_eq!(p.interval_ms, 20_000);
        assert_eq!(p.heartbeat_ms, 5_000);
        assert_eq!(p.mode, Mode::Auto);
    }

    #[test]
    fn negotiation_is_symmetric() {
        let a = SessionParams {
            port_range: PortRange::new(20000, 30000).unwrap(),
            mode: Mode::Udp,
            ..SessionParams::desktop()
        };
        let b = SessionParams {
            port_range: PortRange::new(25000, 40000).unwrap(),
            ..SessionParams::mobile()
        };
        let ab = SessionParams::negotiate(&a, &b).unwrap();
        assert_eq!(ab, SessionParams::negotiate(&b, &a).unwrap());
        assert_eq!(ab.port_range, PortRange::new(25000, 30000).unwrap());
        assert_eq!(ab.mode, Mode::Udp);
    }

    #[test]
    fn negotiation_failures() {
        let tcp = SessionParams {
            mode: Mode::Tcp,
            ..SessionParams::desktop()
        };
        let udp = SessionParams {
            mode: Mode::Udp,
            ..SessionParams::desktop()
        };
        assert!(matches!(
            SessionParams::negotiate(&tcp, &udp),
            Err(ParamsError::ConflictingModes(..))
        ));

        let low = SessionParams {
            port_range: PortRange::new(20000, 21000).unwrap(),
            ..SessionParams::desktop()
        };
        let high = SessionParams {
            port_range: PortRange::new(30000, 31000).unwrap(),
            ..SessionParams::desktop()
        };
        assert_eq!(
            SessionParams::negotiate(&low, &high),
            Err(ParamsError::DisjointPortRanges)
        );

        let fast = SessionParams {
            interval_ms: 100,
            ..SessionParams::desktop()
        };
        assert!(matches!(
            SessionParams::negotiate(&fast, &fast),
            Err(ParamsError::OutOfRange { .. })
        ));
    }

    #[test]
    fn lead_time() {
        assert_eq!(SessionParams::desktop().lead_ms(), 3_000);
        let short = SessionParams {
            interval_ms: 4_000,
            ..SessionParams::desktop()
        };
        assert_eq!(short.lead_ms(), 2_000);
    }

    #[test]
    fn encoding_roundtrip() {
        let p = SessionParams::mobile();
        let mut w = Writer::new();
        p.encode_into(&mut w);
        let bytes = w.finish();
        assert_eq!(bytes.len(), SessionParams::ENCODED_LEN);
        let mut r = Reader::new(&bytes);
        assert_eq!(SessionParams::decode_from(&mut r).unwrap(), p);
        r.finish().unwrap();
    }
}
