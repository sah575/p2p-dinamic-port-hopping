//! Güvenilir mesaj kanalı — `docs/protocol-v2.md` §9.
//!
//! - Her parça (MSG frame'i) oturum boyunca artan bir `seq` alır; adım/yol değişiminde
//!   sıfırlanmaz. Onaylanmamış parçalar yeni yoldan yeniden gönderilir.
//! - ACK: kümülatif onay (`cumulative`) + en büyük seq ve önceki 64 seq için bitmap.
//! - Yeniden gönderme süresi (RTO) RFC 6298'e göre; alt sınır 200 ms, üst sınır 5 sn.
//! - Alıcı tekrarları eler, parçaları birleştirir ve mesajları **sıralı** teslim eder.
//!
//! I/O yapmaz: zaman (`now_ms`, yerel monotonik saat) dışarıdan verilir.

use std::collections::{BTreeMap, VecDeque};

use thiserror::Error;

use crate::frame::{Frame, ACK_LEN, MSG_OVERHEAD};
use crate::packet::MAX_PLAINTEXT_LEN;

/// Bir MSG frame'indeki en fazla veri: pakette ACK'e de yer kalacak şekilde.
pub const FRAGMENT_SIZE: usize = MAX_PLAINTEXT_LEN - MSG_OVERHEAD - ACK_LEN;
/// Tek bir mesajın en fazla boyutu.
pub const MAX_MESSAGE_LEN: usize = 256 * 1024;
/// Gönderilmiş ama onaylanmamış en fazla parça sayısı (tıkanıklık penceresinin üst sınırı).
pub const SEND_WINDOW: usize = 1024;
/// Tıkanıklık penceresi (Reno benzeri; parça cinsinden): yavaş başlangıçla büyür, kayıpta
/// yarıya, zaman aşımında en küçüğe iner. Ağdaki diğer trafiği (ve kendi el sıkışmalarımızı)
/// tek seferde 1024 parçalık patlamayla boğmamak için.
pub const INITIAL_CWND: f64 = 32.0;
pub const MIN_CWND: f64 = 4.0;
/// Kayıpta pencere bu oranla küçülür (CUBIC'teki gibi 0,7; Reno'nun 0,5'i Wi-Fi'nin
/// tıkanıklık olmayan rastgele kayıplarında pencereyi gereksiz küçük tutuyordu: gerçek
/// ölçümde RTT 10 ms, kayıp ‰10 iken 4 MB/sn, aynı bağlantıda TCP 12 MB/sn).
pub const LOSS_BETA: f64 = 0.7;
/// Tıkanıklıktan kaçınmada RTT başına bu kadar parça büyür (Reno'da 1).
pub const CA_INCREASE: f64 = 4.0;
/// Kontrol kanalı (`session::CHANNEL_CONTROL`); pencereden muaf.
const CONTROL_CHANNEL: u8 = 0;
/// Gönderilmeyi bekleyen + onay bekleyen verinin üst sınırı.
pub const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
/// Alıcının `cumulative`'den ileride tamponlayacağı en fazla seq.
pub const RECV_WINDOW: u64 = 2048;

pub const MIN_RTO_MS: u64 = 200;
/// Hızlı yeniden gönderim (RFC 9002 §6.1.1 paket eşiği): kendisinden en az bu kadar
/// sonraki bir parça onaylanmış ve kendisinden önce gönderilmiş parça kayıp sayılır, RTO
/// beklenmeden hemen yeniden gönderilir. (Gerçek Wi-Fi'de patlama kayıpları her seferinde
/// ≥ 200 ms bekletiyordu; dosya aktarımı ≈ 1,2 MB/sn'de kalıyordu.)
pub const PACKET_THRESHOLD: u64 = 3;
pub const MAX_RTO_MS: u64 = 5_000;
pub const INITIAL_RTO_MS: u64 = 1_000;

const MAX_FRAGMENTS: usize = MAX_MESSAGE_LEN.div_ceil(FRAGMENT_SIZE);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ArqError {
    #[error("mesaj {MAX_MESSAGE_LEN} baytı aşıyor")]
    MessageTooLarge,
    #[error("gönderme kuyruğu dolu")]
    QueueFull,
    #[error("karşı taraf tutarsız parça gönderdi (seq {0})")]
    BadFragment(u64),
}

/// RTT tahmini ve RTO hesabı (RFC 6298).
#[derive(Debug, Clone)]
pub struct RttEstimator {
    srtt: Option<f64>,
    rttvar: f64,
    latest: Option<u64>,
}

impl Default for RttEstimator {
    fn default() -> Self {
        Self {
            srtt: None,
            rttvar: 0.0,
            latest: None,
        }
    }
}

impl RttEstimator {
    pub fn on_sample(&mut self, rtt_ms: u64) {
        let r = rtt_ms as f64;
        match self.srtt {
            None => {
                self.srtt = Some(r);
                self.rttvar = r / 2.0;
            }
            Some(srtt) => {
                self.rttvar = 0.75 * self.rttvar + 0.25 * (srtt - r).abs();
                self.srtt = Some(0.875 * srtt + 0.125 * r);
            }
        }
        self.latest = Some(rtt_ms);
    }

    /// Düzleştirilmiş RTT (ms); henüz ölçüm yoksa `None`.
    pub fn srtt_ms(&self) -> Option<u64> {
        self.srtt.map(|s| s.round() as u64)
    }

    pub fn latest_ms(&self) -> Option<u64> {
        self.latest
    }

    pub fn rto_ms(&self) -> u64 {
        match self.srtt {
            None => INITIAL_RTO_MS,
            Some(srtt) => {
                let rto = srtt + (4.0 * self.rttvar).max(1.0);
                (rto.ceil() as u64).clamp(MIN_RTO_MS, MAX_RTO_MS)
            }
        }
    }
}

/// AUTO kararı için gönderim sayaçları (§11.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SendStats {
    /// İlk kez gönderilen parça sayısı.
    pub sent: u64,
    /// Zaman aşımıyla yeniden gönderilen parça sayısı (kayıp göstergesi).
    pub retransmitted: u64,
    /// Onaylanan parça sayısı.
    pub acked: u64,
}

#[derive(Debug)]
struct Outgoing {
    channel: u8,
    frag_idx: u16,
    frag_cnt: u16,
    data: Vec<u8>,
    /// Son gönderim zamanı; `None` ⇒ hemen gönderilmeli.
    last_sent: Option<u64>,
    /// Toplam gönderim sayısı (Karn: 1'den büyükse RTT örneği alınmaz).
    transmissions: u32,
    /// Zaman aşımı sayısı (üstel geri çekilme).
    backoff: u32,
    /// ACK'lere göre kayıp sayıldı; bir sonraki gönderimde hemen yeniden gönderilir.
    lost: bool,
}

impl Outgoing {
    fn frame(&self, seq: u64) -> Frame {
        Frame::Msg {
            channel: self.channel,
            seq,
            frag_idx: self.frag_idx,
            frag_cnt: self.frag_cnt,
            data: self.data.clone(),
        }
    }

    fn deadline(&self, rto: u64) -> Option<u64> {
        let backoff = 1u64 << self.backoff.min(5);
        self.last_sent
            .map(|t| t + (rto.saturating_mul(backoff)).min(MAX_RTO_MS))
    }
}

/// Gönderen taraf.
#[derive(Debug)]
pub struct ArqSender {
    next_seq: u64,
    /// Onaylanmamış tüm parçalar (gönderilmiş ya da sırada).
    outgoing: BTreeMap<u64, Outgoing>,
    queued_bytes: usize,
    rtt: RttEstimator,
    stats: SendStats,
    cwnd: f64,
    ssthresh: f64,
    /// Bu seq'ten önceki kayıplar aynı kayıp olayı sayılır (pencere bir kez küçülür).
    recovery_seq: u64,
}

impl Default for ArqSender {
    fn default() -> Self {
        Self::new()
    }
}

impl ArqSender {
    pub fn new() -> Self {
        Self {
            next_seq: 0,
            outgoing: BTreeMap::new(),
            queued_bytes: 0,
            rtt: RttEstimator::default(),
            stats: SendStats::default(),
            cwnd: INITIAL_CWND,
            ssthresh: SEND_WINDOW as f64,
            recovery_seq: 0,
        }
    }

    /// Şu anki tıkanıklık penceresi (parça).
    pub fn cwnd(&self) -> usize {
        self.cwnd as usize
    }

    /// Kayıp olayı: pencere yarıya (zaman aşımında en küçüğe). Aynı penceredeki diğer
    /// kayıplar ikinci kez küçültmez.
    fn on_loss(&mut self, seq: u64, timeout: bool) {
        // Zaman aşımı her zaman küçültür (TCP gibi); hızlı yeniden gönderim olay başına bir kez.
        if !timeout && seq < self.recovery_seq {
            return;
        }
        self.ssthresh = (self.cwnd * LOSS_BETA).max(MIN_CWND);
        self.cwnd = if timeout { MIN_CWND } else { self.ssthresh };
        self.recovery_seq = self.next_seq;
    }

    /// Mesajı parçalayıp kuyruğa ekler; ilk parçanın seq'ini döndürür.
    pub fn send_message(&mut self, channel: u8, data: &[u8]) -> Result<u64, ArqError> {
        if data.len() > MAX_MESSAGE_LEN {
            return Err(ArqError::MessageTooLarge);
        }
        if self.queued_bytes + data.len() > MAX_QUEUED_BYTES {
            return Err(ArqError::QueueFull);
        }
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(FRAGMENT_SIZE).collect()
        };
        let frag_cnt = chunks.len() as u16;
        let first = self.next_seq;
        for (i, chunk) in chunks.into_iter().enumerate() {
            self.outgoing.insert(
                self.next_seq,
                Outgoing {
                    channel,
                    frag_idx: i as u16,
                    frag_cnt,
                    data: chunk.to_vec(),
                    last_sent: None,
                    transmissions: 0,
                    backoff: 0,
                    lost: false,
                },
            );
            self.next_seq += 1;
        }
        self.queued_bytes += data.len();
        Ok(first)
    }

    /// Şimdi gönderilmesi gereken MSG frame'leri (zaman aşımına uğrayanlar önce, sonra
    /// yeniler), toplam kodlanmış boyutları `budget` baytı aşmayacak şekilde.
    pub fn poll_frames(&mut self, now_ms: u64, mut budget: usize) -> Vec<Frame> {
        let rto = self.rtt.rto_ms();
        let in_flight = self
            .outgoing
            .values()
            .filter(|o| o.last_sent.is_some())
            .count();
        let window = (self.cwnd as usize).clamp(MIN_CWND as usize, SEND_WINDOW);
        let mut new_allowed = window.saturating_sub(in_flight);
        // Zaman aşımında da en çok bir pencere kadar yeniden gönderilir (hepsi birden değil).
        let mut retx_allowed = window;
        let mut frames = Vec::new();
        let mut timed_out: Option<u64> = None;

        for (&seq, o) in self.outgoing.iter_mut() {
            let size = MSG_OVERHEAD + o.data.len();
            if size > budget {
                break;
            }
            let due = match o.deadline(rto) {
                // Kontrol kanalı (0: acil durum, adaylar, config) tıkanıklık penceresine
                // takılmaz: küçük ve yolun kurtulması için gerekli (yoksa pencere kayıp
                // sohbet verisiyle dolunca kurtarma mesajları da bekler).
                None if o.channel == CONTROL_CHANNEL => {
                    if o.transmissions == 0 {
                        self.stats.sent += 1;
                    } else if o.lost {
                        self.stats.retransmitted += 1;
                    }
                    o.lost = false;
                    true
                }
                None => {
                    if new_allowed == 0 {
                        continue;
                    }
                    new_allowed -= 1;
                    if o.transmissions == 0 {
                        self.stats.sent += 1;
                    } else if o.lost {
                        // Hızlı yeniden gönderim (yol değişimiyle yeniden gönderilen sayılmaz).
                        self.stats.retransmitted += 1;
                    }
                    o.lost = false;
                    true
                }
                Some(deadline) if now_ms >= deadline => {
                    if o.channel != CONTROL_CHANNEL {
                        if retx_allowed == 0 {
                            continue;
                        }
                        retx_allowed -= 1;
                    }
                    o.backoff += 1;
                    self.stats.retransmitted += 1;
                    timed_out.get_or_insert(seq);
                    true
                }
                Some(_) => false,
            };
            if due {
                o.last_sent = Some(now_ms);
                o.transmissions += 1;
                budget -= size;
                frames.push(o.frame(seq));
            }
        }
        if let Some(seq) = timed_out {
            self.on_loss(seq, true);
        }
        frames
    }

    /// Karşı taraftan gelen ACK'i işler.
    pub fn on_ack(
        &mut self,
        cumulative: u64,
        largest: u64,
        delay_ms: u16,
        bitmap: u64,
        now_ms: u64,
    ) {
        // Karn: sadece bir kez gönderilmiş `largest`'tan RTT örneği al.
        if let Some(o) = self.outgoing.get(&largest) {
            if o.transmissions == 1 {
                if let Some(sent) = o.last_sent {
                    let rtt = now_ms.saturating_sub(sent);
                    let delay = u64::from(delay_ms);
                    self.rtt
                        .on_sample(if rtt > delay { rtt - delay } else { rtt });
                }
            }
        }

        // Bu ACK'le onaylanan en büyük parçanın gönderildiği an (kayıp tespiti için).
        let largest_sent = self.outgoing.get(&largest).and_then(|o| o.last_sent);
        let mut acked: Vec<u64> = self.outgoing.range(..cumulative).map(|(s, _)| *s).collect();
        if self.outgoing.contains_key(&largest) {
            acked.push(largest);
        }
        for i in 0..64u64 {
            if bitmap & (1 << i) != 0 {
                if let Some(seq) = largest.checked_sub(1 + i) {
                    if seq >= cumulative && self.outgoing.contains_key(&seq) {
                        acked.push(seq);
                    }
                }
            }
        }
        let mut progress = false;
        for seq in acked {
            if let Some(o) = self.outgoing.remove(&seq) {
                self.queued_bytes -= o.data.len();
                self.stats.acked += 1;
                progress = true;
                // Yavaş başlangıç / tıkanıklıktan kaçınma.
                self.cwnd += if self.cwnd < self.ssthresh {
                    1.0
                } else {
                    CA_INCREASE / self.cwnd
                };
                self.cwnd = self.cwnd.min(SEND_WINDOW as f64);
            }
        }
        // Yeni onay geldi (yol çalışıyor): bekleyenlerin geri çekilmesini sıfırla.
        if progress {
            for o in self.outgoing.values_mut() {
                o.backoff = 0;
            }
        }
        // Paket eşiği: `largest`'tan en az PACKET_THRESHOLD önce olup ondan önce (ya da
        // aynı anda) gönderilmiş, hâlâ onaylanmamış parçalar kayıp → hemen yeniden gönder.
        if let (Some(ls), Some(limit)) = (largest_sent, largest.checked_sub(PACKET_THRESHOLD - 1)) {
            let mut first_lost = None;
            for (&seq, o) in self.outgoing.range_mut(..limit) {
                if o.last_sent.is_some_and(|t| t <= ls) {
                    o.last_sent = None;
                    o.lost = true;
                    first_lost.get_or_insert(seq);
                }
            }
            if let Some(seq) = first_lost {
                self.on_loss(seq, false);
            }
        }
    }

    /// Yol değişti (hop, acil durum): onaylanmamış her şeyi yeni yoldan hemen gönder.
    pub fn on_path_change(&mut self) {
        for o in self.outgoing.values_mut() {
            if o.last_sent.is_some() {
                o.last_sent = None;
                o.backoff = 0;
            }
        }
    }

    /// Bir sonraki zaman aşımının ne zaman olacağı (zamanlayıcı kurmak için).
    pub fn next_timeout(&self) -> Option<u64> {
        let rto = self.rtt.rto_ms();
        self.outgoing.values().filter_map(|o| o.deadline(rto)).min()
    }

    /// Hemen gönderilecek (hiç gönderilmemiş ya da yol değişimiyle işaretlenmiş) veri var mı?
    pub fn has_pending(&self) -> bool {
        self.outgoing.values().any(|o| o.last_sent.is_none())
    }

    /// Onay bekleyen parça var mı?
    pub fn is_idle(&self) -> bool {
        self.outgoing.is_empty()
    }

    pub fn rtt(&self) -> &RttEstimator {
        &self.rtt
    }

    /// Sayaçları döndürür ve sıfırlar (adım başına ölçüm için).
    pub fn take_stats(&mut self) -> SendStats {
        std::mem::take(&mut self.stats)
    }
}

#[derive(Debug)]
struct Incoming {
    channel: u8,
    frag_idx: u16,
    frag_cnt: u16,
    data: Vec<u8>,
}

/// Birleştirilmekte olan mesaj.
#[derive(Debug)]
struct Assembly {
    channel: u8,
    frag_cnt: u16,
    next_idx: u16,
    data: Vec<u8>,
}

/// Alan taraf.
#[derive(Debug, Default)]
pub struct ArqReceiver {
    /// Bundan küçük tüm seq'ler alındı ve birleştiriciye verildi.
    cumulative: u64,
    largest: Option<u64>,
    largest_recv_at: u64,
    buffer: BTreeMap<u64, Incoming>,
    assembly: Option<Assembly>,
    delivered: VecDeque<(u8, Vec<u8>)>,
    ack_pending: bool,
}

impl ArqReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Doğrulanmış bir paketten gelen MSG frame'ini işler.
    pub fn on_msg(
        &mut self,
        channel: u8,
        seq: u64,
        frag_idx: u16,
        frag_cnt: u16,
        data: Vec<u8>,
        now_ms: u64,
    ) -> Result<(), ArqError> {
        // Tekrar da olsa ACK gönderilir: önceki ACK kaybolmuş olabilir.
        self.ack_pending = true;
        if seq < self.cumulative || self.buffer.contains_key(&seq) {
            return Ok(());
        }
        if seq >= self.cumulative + RECV_WINDOW {
            // Pencere dışı: tamponlama; gönderen yeniden gönderecek.
            return Ok(());
        }
        if usize::from(frag_cnt) > MAX_FRAGMENTS || data.len() > FRAGMENT_SIZE {
            return Err(ArqError::BadFragment(seq));
        }
        if self.largest.map_or(true, |l| seq > l) {
            self.largest = Some(seq);
            self.largest_recv_at = now_ms;
        }
        self.buffer.insert(
            seq,
            Incoming {
                channel,
                frag_idx,
                frag_cnt,
                data,
            },
        );
        while let Some(inc) = self.buffer.remove(&self.cumulative) {
            let seq = self.cumulative;
            self.cumulative += 1;
            self.assemble(seq, inc)?;
        }
        Ok(())
    }

    fn assemble(&mut self, seq: u64, inc: Incoming) -> Result<(), ArqError> {
        let asm = match self.assembly.take() {
            None if inc.frag_idx == 0 => Assembly {
                channel: inc.channel,
                frag_cnt: inc.frag_cnt,
                next_idx: 0,
                data: Vec::new(),
            },
            Some(a)
                if a.channel == inc.channel
                    && a.frag_cnt == inc.frag_cnt
                    && a.next_idx == inc.frag_idx =>
            {
                a
            }
            _ => return Err(ArqError::BadFragment(seq)),
        };
        let mut asm = asm;
        asm.data.extend_from_slice(&inc.data);
        asm.next_idx += 1;
        if asm.next_idx == asm.frag_cnt {
            self.delivered.push_back((asm.channel, asm.data));
        } else {
            self.assembly = Some(asm);
        }
        Ok(())
    }

    /// Gönderilmesi gereken bir ACK varsa üretir.
    pub fn poll_ack(&mut self, now_ms: u64) -> Option<Frame> {
        if !self.ack_pending {
            return None;
        }
        self.ack_pending = false;
        self.ack_frame(now_ms)
    }

    /// Henüz hiçbir seq alınmadıysa `None`: `largest` alanı her zaman gerçekten
    /// alınmış bir seq'i göstermek zorundadır.
    fn ack_frame(&self, now_ms: u64) -> Option<Frame> {
        let largest = match self.largest {
            Some(l) if l >= self.cumulative => l,
            // Tampon boş: her şey sırayla geldi; en son alınan cumulative − 1.
            _ => self.cumulative.checked_sub(1)?,
        };
        let mut bitmap = 0u64;
        for i in 0..64u64 {
            if let Some(seq) = largest.checked_sub(1 + i) {
                if seq < self.cumulative || self.buffer.contains_key(&seq) {
                    bitmap |= 1 << i;
                }
            }
        }
        let delay = now_ms.saturating_sub(self.largest_recv_at);
        Some(Frame::Ack {
            cumulative: self.cumulative,
            largest,
            delay_ms: u16::try_from(delay).unwrap_or(u16::MAX),
            bitmap,
        })
    }

    /// Tamamlanmış mesajları sırayla teslim eder: `(kanal, veri)`.
    pub fn take_delivered(&mut self) -> Vec<(u8, Vec<u8>)> {
        self.delivered.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Basit simülasyon: `drop(n)` true dönerse n'inci frame kaybolur.
    struct Link {
        now: u64,
        sent: u64,
        one_way_ms: u64,
    }

    /// İki yönlü, kayıplı bağlantı üzerinden tüm mesajlar teslim edilene kadar çalıştırır.
    fn run(
        sender: &mut ArqSender,
        receiver: &mut ArqReceiver,
        expected: usize,
        mut drop: impl FnMut(u64) -> bool,
    ) -> (Vec<(u8, Vec<u8>)>, Link) {
        let mut link = Link {
            now: 0,
            sent: 0,
            one_way_ms: 20,
        };
        let mut out = Vec::new();
        let mut in_flight: Vec<(u64, Frame)> = Vec::new();
        let mut acks: Vec<(u64, Frame)> = Vec::new();
        for _ in 0..20_000 {
            for f in sender.poll_frames(link.now, MAX_PLAINTEXT_LEN) {
                link.sent += 1;
                if !drop(link.sent) {
                    in_flight.push((link.now + link.one_way_ms, f));
                }
            }
            let (arrived, rest): (Vec<_>, Vec<_>) =
                in_flight.drain(..).partition(|(t, _)| *t <= link.now);
            in_flight = rest;
            for (_, f) in arrived {
                if let Frame::Msg {
                    channel,
                    seq,
                    frag_idx,
                    frag_cnt,
                    data,
                } = f
                {
                    receiver
                        .on_msg(channel, seq, frag_idx, frag_cnt, data, link.now)
                        .unwrap();
                }
            }
            if let Some(a) = receiver.poll_ack(link.now) {
                link.sent += 1;
                if !drop(link.sent) {
                    acks.push((link.now + link.one_way_ms, a));
                }
            }
            let (arrived, rest): (Vec<_>, Vec<_>) =
                acks.drain(..).partition(|(t, _)| *t <= link.now);
            acks = rest;
            for (_, a) in arrived {
                if let Frame::Ack {
                    cumulative,
                    largest,
                    delay_ms,
                    bitmap,
                } = a
                {
                    sender.on_ack(cumulative, largest, delay_ms, bitmap, link.now);
                }
            }
            out.extend(receiver.take_delivered());
            if out.len() == expected && sender.is_idle() {
                break;
            }
            link.now += 5;
        }
        (out, link)
    }

    fn messages(n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|i| format!("mesaj {i}").into_bytes()).collect()
    }

    #[test]
    fn lossless_in_order() {
        let (mut s, mut r) = (ArqSender::new(), ArqReceiver::new());
        let msgs = messages(10);
        for m in &msgs {
            s.send_message(1, m).unwrap();
        }
        let (out, _) = run(&mut s, &mut r, msgs.len(), |_| false);
        let got: Vec<_> = out.into_iter().map(|(_, d)| d).collect();
        assert_eq!(got, msgs);
        let stats = s.take_stats();
        assert_eq!(stats.sent, 10);
        assert_eq!(stats.retransmitted, 0);
        assert_eq!(stats.acked, 10);
        // RTT ≈ 2 × 20 ms (5 ms'lik adımlarla ölçülüyor).
        let srtt = s.rtt().srtt_ms().unwrap();
        assert!((40..=50).contains(&srtt), "srtt = {srtt}");
    }

    #[test]
    fn heavy_loss_still_delivers_exactly_once_in_order() {
        let (mut s, mut r) = (ArqSender::new(), ArqReceiver::new());
        let msgs = messages(100);
        for m in &msgs {
            s.send_message(1, m).unwrap();
        }
        // Her 3 frame'den biri (veri ve ACK dahil) kayboluyor.
        let (out, _) = run(&mut s, &mut r, msgs.len(), |n| n % 3 == 0);
        let got: Vec<_> = out.into_iter().map(|(_, d)| d).collect();
        assert_eq!(got, msgs);
        assert!(s.take_stats().retransmitted > 0);
    }

    #[test]
    fn large_message_is_fragmented_and_reassembled() {
        let (mut s, mut r) = (ArqSender::new(), ArqReceiver::new());
        let big: Vec<u8> = (0..(FRAGMENT_SIZE * 5 + 17)).map(|i| i as u8).collect();
        s.send_message(1, &big).unwrap();
        s.send_message(0, b"kontrol").unwrap();
        let (out, _) = run(&mut s, &mut r, 2, |n| n % 4 == 0);
        assert_eq!(out, vec![(1, big), (0, b"kontrol".to_vec())]);
    }

    #[test]
    fn empty_message() {
        let (mut s, mut r) = (ArqSender::new(), ArqReceiver::new());
        s.send_message(1, b"").unwrap();
        let (out, _) = run(&mut s, &mut r, 1, |_| false);
        assert_eq!(out, vec![(1, Vec::new())]);
    }

    #[test]
    fn reordered_and_duplicated_fragments() {
        let mut r = ArqReceiver::new();
        let frag = |seq: u64, idx: u16| (1u8, seq, idx, 3u16, vec![b'a' + idx as u8]);
        for (c, seq, idx, cnt, d) in [frag(2, 2), frag(0, 0), frag(2, 2), frag(1, 1), frag(0, 0)] {
            r.on_msg(c, seq, idx, cnt, d, 0).unwrap();
        }
        assert_eq!(r.take_delivered(), vec![(1, b"abc".to_vec())]);
        assert!(r.take_delivered().is_empty());
    }

    #[test]
    fn ack_bitmap_and_cumulative() {
        let mut r = ArqReceiver::new();
        // 0, 1 alındı; 2 kayıp; 3 ve 5 alındı.
        for seq in [0, 1, 3, 5] {
            r.on_msg(1, seq, 0, 1, vec![], 10).unwrap();
        }
        match r.poll_ack(12).unwrap() {
            Frame::Ack {
                cumulative,
                largest,
                delay_ms,
                bitmap,
            } => {
                assert_eq!(cumulative, 2);
                assert_eq!(largest, 5);
                assert_eq!(delay_ms, 2);
                // bit0 ⇒ 4 (yok), bit1 ⇒ 3, bit2 ⇒ 2 (yok), bit3 ⇒ 1, bit4 ⇒ 0
                assert_eq!(bitmap & 0b11111, 0b11010);
            }
            f => panic!("beklenmeyen frame {f:?}"),
        }
        assert!(r.poll_ack(13).is_none());
    }

    /// Bitmap'in kapsamadığı eski bir kayıp da kümülatif onayla kapanmalı.
    #[test]
    fn old_loss_beyond_bitmap_is_acked() {
        let mut s = ArqSender::new();
        s.cwnd = SEND_WINDOW as f64; // pencere mekaniği sınanıyor, tıkanıklık değil
        for _ in 0..100 {
            s.send_message(1, b"x").unwrap();
        }
        let frames = s.poll_frames(0, usize::MAX);
        let mut r = ArqReceiver::new();
        for f in &frames {
            if let Frame::Msg { seq, .. } = f {
                if *seq != 0 {
                    r.on_msg(1, *seq, 0, 1, b"x".to_vec(), 1).unwrap();
                }
            }
        }
        // seq 0 sonradan (yeniden gönderimle) geliyor.
        r.on_msg(1, 0, 0, 1, b"x".to_vec(), 2).unwrap();
        if let Some(Frame::Ack {
            cumulative,
            largest,
            delay_ms,
            bitmap,
        }) = r.poll_ack(3)
        {
            s.on_ack(cumulative, largest, delay_ms, bitmap, 3);
        }
        assert!(s.is_idle());
        assert_eq!(r.take_delivered().len(), 100);
    }

    /// Paket eşiği: sonraki parçalar onaylanınca aradaki kayıp parça RTO beklenmeden
    /// yeniden gönderilir; eşiğin içindekiler (sırası karışmış olabilir) beklenir.
    #[test]
    fn fast_retransmit_on_packet_threshold() {
        let mut s = ArqSender::new();
        for i in 0..10u8 {
            s.send_message(1, &[i]).unwrap();
        }
        assert_eq!(s.poll_frames(0, usize::MAX).len(), 10);
        // 2 kayıp; 0,1 ve 3..=9 geldi (largest 9, bitmap: 8..3 + kümülatif 2).
        let mut bitmap = 0u64;
        for seq in 3..9u64 {
            bitmap |= 1 << (9 - 1 - seq);
        }
        s.on_ack(2, 9, 0, bitmap, 10);
        let again = s.poll_frames(10, usize::MAX);
        let seqs: Vec<u64> = again
            .iter()
            .map(|f| match f {
                Frame::Msg { seq, .. } => *seq,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(seqs, vec![2], "yalnızca kayıp olan, hemen");
        assert_eq!(s.take_stats().retransmitted, 1);
        // Aynı ACK tekrar gelirse yeniden gönderilen parça yine kayıp sayılmaz (sonra gönderildi).
        s.on_ack(2, 9, 0, bitmap, 11);
        assert!(s.poll_frames(11, usize::MAX).is_empty());

        // Eşik içindeki boşluk (sıra karışması olabilir) beklenir.
        let mut t = ArqSender::new();
        for i in 0..4u8 {
            t.send_message(1, &[i]).unwrap();
        }
        t.poll_frames(0, usize::MAX);
        t.on_ack(0, 2, 0, 0b1, 5); // 2 ve 1 geldi, 0 eksik ama eşik 3
        assert!(t.poll_frames(5, usize::MAX).is_empty());
        t.on_ack(0, 3, 0, 0b11, 6); // 3 de geldi: 0, 3'ün 3 gerisinde → kayıp
        assert_eq!(t.poll_frames(6, usize::MAX).len(), 1);
    }

    /// Tıkanıklık penceresi: başta INITIAL_CWND parça, onaylarla büyür (yavaş başlangıç),
    /// hızlı yeniden gönderimde yarıya, zaman aşımında en küçüğe iner; aynı kayıp olayı
    /// pencereyi bir kez küçültür.
    #[test]
    fn congestion_window() {
        let mut s = ArqSender::new();
        for _ in 0..2000 {
            s.send_message(1, b"x").unwrap();
        }
        assert_eq!(s.poll_frames(0, usize::MAX).len(), INITIAL_CWND as usize);
        // 32'nin hepsi onaylanınca pencere 64.
        s.on_ack(32, 31, 0, 0, 40);
        assert_eq!(s.cwnd(), 64);
        assert_eq!(s.poll_frames(40, usize::MAX).len(), 64);
        // 32..=95 içinde 40 ve 41 kayıp: 95'e kadar gelenler onaylanır → hızlı yeniden
        // gönderim, pencere bir kez LOSS_BETA ile küçülür.
        let before = s.cwnd;
        let mut bitmap = 0u64;
        for seq in 42..95u64 {
            if 95 - 1 - seq < 64 {
                bitmap |= 1 << (95 - 1 - seq);
            }
        }
        s.on_ack(40, 95, 0, bitmap, 80);
        let acked_now = 8.0 + 1.0 + (42..95u64).filter(|q| 95 - 1 - q < 64).count() as f64;
        assert!(
            (s.cwnd - (before + acked_now) * LOSS_BETA).abs() < 1.0,
            "{} {}",
            s.cwnd,
            before
        );
        let half = s.cwnd;
        let again = s.poll_frames(80, usize::MAX);
        assert!(again
            .iter()
            .any(|f| matches!(f, Frame::Msg { seq: 40, .. })));
        // Aynı olaydaki ikinci kayıp bildirimi pencereyi yeniden küçültmez.
        s.on_ack(40, 95, 0, bitmap, 81);
        assert!(s.cwnd >= half);
        // Zaman aşımı: pencere en küçüğe.
        s.poll_frames(80 + MAX_RTO_MS * 2, usize::MAX);
        assert_eq!(s.cwnd(), MIN_CWND as usize);
        // Zaman aşımında bile en çok pencere kadar yeniden gönderilir.
        assert!(s.poll_frames(80 + MAX_RTO_MS * 6, usize::MAX).len() <= MIN_CWND as usize);
    }

    #[test]
    fn retransmit_after_rto_with_backoff() {
        let mut s = ArqSender::new();
        s.send_message(1, b"merhaba").unwrap();
        assert_eq!(s.poll_frames(0, usize::MAX).len(), 1);
        assert!(s.poll_frames(INITIAL_RTO_MS - 1, usize::MAX).is_empty());
        assert_eq!(s.next_timeout(), Some(INITIAL_RTO_MS));
        assert_eq!(s.poll_frames(INITIAL_RTO_MS, usize::MAX).len(), 1);
        // İkinci zaman aşımı iki kat sürer.
        assert_eq!(s.next_timeout(), Some(INITIAL_RTO_MS + 2 * INITIAL_RTO_MS));
        // Yeni bir şey onaylamayan ACK geri çekilmeyi sıfırlamaz.
        s.on_ack(0, 5, 0, 0, INITIAL_RTO_MS + 1);
        assert!(!s.is_idle());
        assert_eq!(s.next_timeout(), Some(INITIAL_RTO_MS + 2 * INITIAL_RTO_MS));
        assert_eq!(s.take_stats().retransmitted, 1);
    }

    #[test]
    fn karn_no_sample_from_retransmission() {
        let mut s = ArqSender::new();
        s.send_message(1, b"x").unwrap();
        s.poll_frames(0, usize::MAX);
        s.poll_frames(INITIAL_RTO_MS, usize::MAX); // yeniden gönderim
        s.on_ack(1, 0, 0, 0, INITIAL_RTO_MS + 10);
        assert!(s.is_idle());
        assert_eq!(s.rtt().srtt_ms(), None);
    }

    #[test]
    fn path_change_resends_unacked_immediately() {
        let mut s = ArqSender::new();
        s.send_message(1, b"a").unwrap();
        s.send_message(1, b"b").unwrap();
        assert_eq!(s.poll_frames(0, usize::MAX).len(), 2);
        assert!(!s.has_pending());
        s.on_path_change();
        assert!(s.has_pending());
        assert_eq!(s.poll_frames(1, usize::MAX).len(), 2);
        // Yol değişimi kayıp sayılmaz.
        assert_eq!(s.take_stats().retransmitted, 0);
    }

    #[test]
    fn send_window_and_budget() {
        let mut s = ArqSender::new();
        s.cwnd = SEND_WINDOW as f64;
        for _ in 0..(SEND_WINDOW + 10) {
            s.send_message(1, b"x").unwrap();
        }
        assert_eq!(s.poll_frames(0, usize::MAX).len(), SEND_WINDOW);
        assert!(s.poll_frames(1, usize::MAX).is_empty());

        let mut s = ArqSender::new();
        s.send_message(1, &[0; 100]).unwrap();
        s.send_message(1, &[0; 100]).unwrap();
        // Bütçe sadece bir frame'e yetiyor.
        assert_eq!(s.poll_frames(0, MSG_OVERHEAD + 150).len(), 1);
        assert!(s.poll_frames(0, MSG_OVERHEAD + 50).is_empty());
    }

    #[test]
    fn limits() {
        let mut s = ArqSender::new();
        assert_eq!(
            s.send_message(1, &vec![0; MAX_MESSAGE_LEN + 1]),
            Err(ArqError::MessageTooLarge)
        );
        for _ in 0..(MAX_QUEUED_BYTES / MAX_MESSAGE_LEN) {
            s.send_message(1, &vec![0; MAX_MESSAGE_LEN]).unwrap();
        }
        assert_eq!(s.send_message(1, b"x"), Err(ArqError::QueueFull));
    }

    #[test]
    fn inconsistent_fragments_rejected() {
        let mut r = ArqReceiver::new();
        r.on_msg(1, 0, 0, 2, vec![1], 0).unwrap();
        // Aynı mesajın devamı farklı kanalda gelemez.
        assert_eq!(
            r.on_msg(0, 1, 1, 2, vec![2], 0),
            Err(ArqError::BadFragment(1))
        );

        let mut r = ArqReceiver::new();
        // İlk teslim edilen parça bir mesajın ortası olamaz.
        assert_eq!(
            r.on_msg(1, 0, 1, 2, vec![], 0),
            Err(ArqError::BadFragment(0))
        );
    }

    #[test]
    fn far_future_seq_not_buffered() {
        let mut r = ArqReceiver::new();
        r.on_msg(1, RECV_WINDOW + 5, 0, 1, vec![], 0).unwrap();
        // Hiçbir şey alınmadı: seq 0'ı yanlışlıkla onaylayan bir ACK üretilmemeli.
        assert!(r.poll_ack(0).is_none());

        r.on_msg(1, 0, 0, 1, vec![], 1).unwrap();
        r.on_msg(1, RECV_WINDOW + 5, 0, 1, vec![], 2).unwrap();
        match r.poll_ack(2).unwrap() {
            Frame::Ack {
                cumulative,
                largest,
                ..
            } => assert_eq!((cumulative, largest), (1, 0)),
            f => panic!("{f:?}"),
        }
    }

    #[test]
    fn rto_formula() {
        let mut e = RttEstimator::default();
        assert_eq!(e.rto_ms(), INITIAL_RTO_MS);
        e.on_sample(100);
        // srtt 100, rttvar 50 → 100 + 200 = 300
        assert_eq!(e.rto_ms(), 300);
        e.on_sample(100);
        // rttvar 37.5 → 100 + 150 = 250
        assert_eq!(e.rto_ms(), 250);
        let mut fast = RttEstimator::default();
        fast.on_sample(1);
        assert_eq!(fast.rto_ms(), MIN_RTO_MS);
        let mut slow = RttEstimator::default();
        slow.on_sample(10_000);
        assert_eq!(slow.rto_ms(), MAX_RTO_MS);
    }
}
