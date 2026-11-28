//! Oturum durum makinesi — `docs/protocol-v2.md` §7, §10, §11, §12 (LAN alt kümesi).
//!
//! I/O yapmaz (quinn-proto tarzı "sans-io"). Ağ katmanı:
//! 1. Soket olaylarını `handle_packet`, zamanı `handle_timeout` ile verir,
//! 2. `poll_output` ile çıkan işleri (yol aç/kapat, paket gönder, mesaj teslim) uygular,
//! 3. Bir sonraki uyanma anını `poll_timeout` ile öğrenir.
//!
//! **Yollar.** Her adımın bir ana yolu (`Slot::Main`) ve acil durum yolları
//! (`Slot::Emergency(seviye)`) vardır; ağ katmanı her yolu [`PathId`] ile tanır.
//! Adım `n+1`'in ana yolu `start(n+1) − L` anında açılır (make-before-break), gönderim
//! `start(n+1)`'de yeni yola geçer, eski yol `G` süre daha dinlenip kapatılır. Yeni yol
//! sınırda hazır değilse gönderim önceki yoldan sürer (geç hop).
//!
//! **Taşıma** adım başına seçilir (§11): UDP'de ana yol bir UDP soketidir; TCP'de adımın
//! lideri (`leader(n)`) hesaplanan portunda dinler, diğer taraf ona bağlanır. AUTO'da
//! lider `start(n+1) − L` anında ölçümlere göre seçer ve `HOP_ANNOUNCE` ile duyurur;
//! takipçi uygular ve yansıtır; süre aşımında iki taraf da UDP'ye düşer.
//!
//! **Acil durum** (§12, LAN): Her adım için seviye 1 acil portu (`emerg(n, i, 1)`) pasif
//! olarak açık tutulur (doğrulanmamış paketler sessizce atılır). `3 × heartbeat` boyunca
//! hiç doğrulanmış paket gelmezse taraf seviye 1'e geçer: tüm trafiği kendi acil
//! soketinden karşının acil portuna gönderir ve PROBE yollar. Karşı taraf acil soketine
//! doğrulanmış bir paket aldığı an aynı seviyeye geçer (koordinasyon: v1'deki tek taraflı
//! geçiş sorunu yok). Sessizlik sürerse seviye 2 denenir. Acil yollar her zaman UDP'dir;
//! sonraki adım normal ana yolla başlar.
//!
//! **Çalışırken config değişikliği** (§13): `mode` ve `port_range` öneri/kabul ile
//! değişir. Öneren `CONFIG_PROPOSE { effective_step = n+3 }` gönderir; karşı taraf
//! doğrulayıp `CONFIG_ACCEPT` ile cevap verir ve o adımdan itibaren uygular. Öneren,
//! kabulü adım hazırlanmadan önce aldıysa aynı adımda uygular; geç aldıysa bir sonraki
//! hazırladığı adımda uygular (kısa ayrışma; acil durum ve ARQ toparlar).
//!
//! **Saat düzeltmesi** (§7): PING/PONG zaman damgaları oturum saatini (`şimdi − epoch`)
//! taşır; böylece ölçülen fark doğrudan iki tarafın adım saatleri arasındaki kaymadır
//! (ideali 0). Fark EWMA ile yumuşatılır. Salınımı önlemek için düzeltmeyi yalnızca B
//! tarafı yapar: epoch'unu her ölçümde en fazla ±50 ms kaydırarak A'ya yaklaşır.
//!
//! **Anahtar yenileme** (§6.3, DH ratchet): A her `rekey_interval`'da (varsayılan 30 dk)
//! `REKEY_INIT { etkin adım = n+4, geçici açık anahtar }` gönderir. B yeni zinciri
//! hesaplar ve `REKEY_ACK` ile kendi geçici anahtarını yollar. İki taraf etkin adımı
//! hazırlarken yeni zincire geçer. A, `etkin−1` adımını hazırlarken hâlâ ACK almadıysa
//! `REKEY_CANCEL` gönderir; B iptali, kendi geçişinden en az bir adım önce alır.
//!
//! Karşı tarafın o adımdaki gerçek adresi doğrulanmış paketlerin kaynağından öğrenilir
//! (peer-reflexive, §10.2); bu sayede bind yedeği (`attempt` 1..3) de çalışır.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};

use crate::arq::{ArqError, ArqReceiver, ArqSender};
use crate::auto::{self, LinkMonitor, NetState};
use crate::config::Mode;
use crate::config::{SessionParams, GRACE_MS};
use crate::control::{
    Candidate, CandidateKind, ConfigChanges, ControlError, ControlMsg, PathStats, Transport,
};
use crate::frame::{Frame, ACK_LEN};
use crate::keys::{KeyChain, SessionSecret, StepKeys};
use crate::packet::{Opener, Sealer, MAX_PLAINTEXT_LEN};
use crate::schedule::{emergency_port, leader, port, proto_roll, PeerIndex};
use crate::wire::random_bytes;
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};

/// Sohbet mesajları için kanal (§8.2).
pub const CHANNEL_CHAT: u8 = 1;
/// Kontrol mesajları için kanal.
pub const CHANNEL_CONTROL: u8 = 0;

/// Bu kadar heartbeat süresi boyunca paket gelmezse karşı taraf "sessiz" sayılır ve
/// acil durum başlar (§12: `D = 3 × heartbeat`).
const SILENT_AFTER_HEARTBEATS: u64 = 3;
/// Gönderilmeyi bekleyen PING/PONG/PROBE_ACK sınırı.
const MAX_PENDING_CONTROL: usize = 32;
/// Bu süre boyunca paket gelmezse oturum kapanır.
const MIN_IDLE_TIMEOUT_MS: u64 = 30_000;
/// LAN'da kullanılan en yüksek acil durum seviyesi (3 = relay, WAN).
pub const MAX_LAN_EMERGENCY_LEVEL: u8 = 2;
/// WAN acil durumunda relay seviyesi (§12).
pub const WAN_RELAY_LEVEL: u8 = 3;
/// Acil durumda PROBE gönderme aralığı.
const PROBE_INTERVAL_MS: u64 = 200;
/// Adayla kurulan (WAN) yolda doğrulanana kadar PROBE aralığı.
const PATH_PROBE_INTERVAL_MS: u64 = 100;
/// Anahtar yenileme varsayılan aralığı (§6.3: oturum anahtarı en fazla 1 saat).
pub const DEFAULT_REKEY_INTERVAL_MS: u64 = 30 * 60 * 1000;
/// Yenileme bu kadar adım sonra yürürlüğe girer.
pub const REKEY_LEAD_STEPS: u64 = 4;
/// Başarısız yenilemeden sonra yeniden deneme beklemesi.
const REKEY_RETRY_MS: u64 = 60_000;
/// Zincir adım sınırına bu kadar kala zaman beklenmeden yenilenir.
const REKEY_STEP_MARGIN: u64 = 1_000;
/// Saat düzeltmesi: tek seferde en fazla kaydırma (§7).
pub const CLOCK_MAX_SLEW_MS: i64 = 50;
/// Bu kadar küçük farklar düzeltilmez (ölçüm gürültüsü).
const CLOCK_DEADBAND_MS: i64 = 2;
/// Bundan uzun RTT'li ölçümler saat tahmininde kullanılmaz (asimetri hatası büyük).
const CLOCK_MAX_SAMPLE_RTT_MS: i64 = 1_000;

/// Oturumun kapanma sebebi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// Yerel kullanıcı kapattı.
    Local,
    /// Karşı taraf CLOSE gönderdi.
    Remote,
    /// Uzun süre hiç doğrulanmış paket gelmedi.
    IdleTimeout,
    /// Bir adım için hiçbir aday porta bağlanılamadı.
    BindFailed,
    /// Karşı taraf protokolü ihlal etti.
    ProtocolError,
    /// Oturumun adım sınırı doldu; yeniden el sıkışma gerekli.
    Expired,
}

/// Bir adımın içindeki yol yuvası.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// Adımın normal yolu.
    Main,
    /// Acil durum yolu (seviye 1..=2; her zaman UDP).
    Emergency(u8),
}

/// Ağ katmanındaki bir yolun kimliği.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PathId {
    pub step: u64,
    pub slot: Slot,
}

impl PathId {
    pub fn main(step: u64) -> Self {
        Self {
            step,
            slot: Slot::Main,
        }
    }

    pub fn emergency(step: u64, level: u8) -> Self {
        Self {
            step,
            slot: Slot::Emergency(level),
        }
    }
}

/// Ağ katmanının yapması gereken işler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Bir yol aç: yerel adayları sırayla dene. Yol gönderime hazır olunca
    /// (UDP: bind, TCP: bağlantı kuruldu) `on_bound` ile bildir.
    Bind {
        path: PathId,
        candidates: [u16; 4],
        kind: PathKind,
    },
    /// `step`'in tüm yollarını (ana + acil) kapat.
    CloseSocket { step: u64 },
    /// Paketi `path` yolundan gönder (`to` sadece UDP'de anlamlıdır).
    Transmit {
        path: PathId,
        to: SocketAddr,
        packet: Vec<u8>,
    },
    /// Uygulamaya teslim edilecek mesaj.
    Message { channel: u8, data: Vec<u8> },
    /// Gönderim yeni adıma geçti.
    StepStarted {
        step: u64,
        transport: Transport,
        local_port: Option<u16>,
        peer_port: u16,
    },
    /// Karşı taraftan bir süredir paket gelmiyor (`true`) ya da tekrar geliyor (`false`).
    PeerSilent(bool),
    /// Bu adımda acil durum seviyesine geçildi (kendimiz başlattık ya da karşıdan
    /// benimsedik).
    Emergency {
        step: u64,
        level: u8,
        initiated_by_us: bool,
    },
    /// Oturum bitti; başka çıktı gelmeyecek.
    Closed(CloseReason),
    /// Çalışırken config değişikliğiyle ilgili olay (§13).
    Config(ConfigEvent),
    /// Oturum anahtarları yenilendi; `step`'ten itibaren yeni zincir (`epoch`: kaçıncı).
    Rekeyed { step: u64, epoch: u32 },
    /// Oturumun kendisinin işlemediği bir kontrol mesajı (§8.2 kanal 0).
    Control(ControlMsg),
    /// Bir adımın yerel adayları öğrenildi (ör. STUN). Oturum bunları mevcut yoldan zaten
    /// gönderir; mevcut yol yoksa (adım 0, acil durum) uygulama sinyal kanalından iletip
    /// karşıda [`Session::add_peer_candidates`] ile verebilir.
    LocalCandidates {
        step: u64,
        candidates: Vec<Candidate>,
    },
    /// Sinyal bağından (sunucu üzerinden, şifreli) gönderilecek kontrol mesajı: doğrudan
    /// yol sessizken WAN acil durumu (§12, Faz 3.8). Karşıda [`Session::handle_signal`].
    Signal(ControlMsg),
    /// `path` yolunun dış adresini yeniden öğren (STUN); sonuç [`Session::on_reflexive`].
    /// Ağ değişiminde ya da NAT eşlemesi düştüğünde yeni aday için.
    RefreshCandidates { path: PathId },
    /// Relay'e yükselme gerekiyor: uygulama TURN kimlik bilgisini alıp sürücüye vermeli
    /// (sürücü [`Session::upgrade_to_relay`]'i çağırır).
    NeedRelay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RekeyRole {
    Initiator,
    Acceptor,
}

/// Devam eden anahtar yenilemesi.
struct PendingRekey {
    id: u32,
    effective_step: u64,
    role: RekeyRole,
    secret: StaticSecret,
    epk: [u8; 32],
    /// Hesaplandıysa yeni zincir (B: INIT'te, A: ACK'te).
    new_chain: Option<KeyChain>,
}

/// Config değişikliği olayları.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigEvent {
    /// Karşı taraf önerimizi kabul etti; `effective_step`'te uygulanacak.
    Accepted { id: u32, effective_step: u64 },
    /// Önerimiz reddedildi ya da zamanında kabul edilmedi.
    Rejected { id: u32, reason: RejectReason },
    /// Karşı tarafın önerisini kabul ettik.
    PeerProposed {
        id: u32,
        effective_step: u64,
        changes: ConfigChanges,
    },
    /// Değişiklik bu adımdan itibaren yürürlükte.
    Applied {
        id: u32,
        step: u64,
        changes: ConfigChanges,
    },
}

/// Bir config önerisinin reddedilme sebebi (`CONFIG_ACCEPT.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// Etkin adım çok yakın (hazırlanmış) ya da çok uzak.
    BadStep,
    /// İstenen değişiklik desteklenmiyor (ör. TCP mümkün değil).
    Unsupported,
    /// Zaten bekleyen bir değişiklik var.
    Busy,
    /// Kabul, adım hazırlanana kadar gelmedi (yerel karar).
    Timeout,
    /// Bilinmeyen sebep kodu.
    Other(u8),
}

impl RejectReason {
    fn to_u8(self) -> u8 {
        match self {
            RejectReason::BadStep => 1,
            RejectReason::Unsupported => 2,
            RejectReason::Busy => 3,
            RejectReason::Timeout => 4,
            RejectReason::Other(v) => v,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => RejectReason::BadStep,
            2 => RejectReason::Unsupported,
            3 => RejectReason::Busy,
            4 => RejectReason::Timeout,
            other => RejectReason::Other(other),
        }
    }
}

/// Config önerisi yapılamadı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProposeError {
    #[error("değişiklik boş")]
    Empty,
    #[error("zaten bekleyen bir config değişikliği var")]
    Busy,
    #[error("TCP modu bu bağlantıda kullanılamıyor")]
    Unsupported,
    #[error("aralık sınırların dışında")]
    BadInterval,
    #[error("kontrol kanalı dolu")]
    QueueFull,
}

/// Önerilen config bu kadar adım sonra yürürlüğe girer (§13: ≥ n+3).
pub const CONFIG_LEAD_STEPS: u64 = 3;
/// Bundan uzak etkin adımlar reddedilir.
const MAX_CONFIG_AHEAD_STEPS: u64 = 100;

#[derive(Debug, Clone, Copy)]
enum ConfigRole {
    /// Biz önerdik; `accepted`: karşı taraf kabul etti.
    Proposer { accepted: bool },
    /// Karşı taraf önerdi, biz kabul ettik.
    Acceptor,
}

#[derive(Debug, Clone, Copy)]
struct PendingConfig {
    id: u32,
    effective_step: u64,
    changes: ConfigChanges,
    role: ConfigRole,
}

/// Bir yolun türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// UDP soketi; karşıya `Transmit::to` adresine gönderilir.
    Udp,
    /// TCP: bu adımın lideriyiz, yerel adaylardan birinde dinle; sadece karşı IP'den
    /// gelen ilk bağlantıyı kabul et.
    TcpListen,
    /// TCP: yerel adaydan, karşının adaylarına (sırayla, tekrar tekrar) bağlan.
    TcpConnect { peers: [SocketAddr; 4] },
}

/// Kontrol mesajı gönderme hatası.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendControlError {
    #[error(transparent)]
    Encode(#[from] ControlError),
    #[error(transparent)]
    Arq(#[from] ArqError),
}

/// Anlık durum (arayüz / `/status` için).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub step: u64,
    pub transport: Transport,
    pub local_port: Option<u16>,
    pub peer_addr: SocketAddr,
    pub srtt_ms: Option<u64>,
    /// Karşının oturum saati − bizimki (EWMA, ms). İdeali 0.
    pub clock_offset_ms: Option<i64>,
    /// Bu oturumda epoch'a uygulanan toplam düzeltme (ms; sadece B tarafında ≠ 0).
    pub clock_adjusted_ms: i64,
    /// Saat referansı biz miyiz (A tarafı)? Referans düzeltme yapmaz.
    pub clock_reference: bool,
    pub last_recv_ago_ms: u64,
    pub unacked: bool,
    /// Karşı tarafın son bildirdiği adım ölçümü (PATH_STATS).
    pub peer_stats: Option<PathStats>,
    /// İki tarafın ölçümlerine göre ağ durumu (AUTO kararının girdisi).
    pub net_state: NetState,
    /// Mevcut adımın acil durum seviyesi (0 = normal).
    pub emergency_level: u8,
    /// Yürürlükteki taşıma modu ve port aralığı.
    pub mode: Mode,
    pub port_range: crate::schedule::PortRange,
    /// Bekleyen config değişikliğinin etkin adımı.
    pub pending_config_step: Option<u64>,
    /// Bu oturumda yapılan anahtar yenileme sayısı.
    pub key_epoch: u32,
}

/// Bir acil durum yolu.
struct EmergencyPath {
    level: u8,
    local_port: Option<u16>,
    peer_addr: SocketAddr,
}

struct StepState {
    step: u64,
    transport: Transport,
    sealer: Sealer,
    opener: Opener,
    local_port: Option<u16>,
    peer_addr: SocketAddr,
    /// Yerel ve karşı acil portları (seviye 1, 2).
    emerg_local: [u16; 2],
    emerg_peer: [u16; 2],
    /// İstenmiş acil yollar.
    emergency: Vec<EmergencyPath>,
    /// Etkin acil seviyesi (0 = yok).
    active_level: u8,
    emergency_since: u64,
    /// Acil durumu biz başlattık ve karşıdan henüz acil yoldan paket gelmedi.
    probing: bool,
    next_probe_ms: u64,
    /// Ana yolda karşıdan doğrulanmış paket geldi mi (karşı adres kesinleşti).
    peer_validated: bool,
    /// Ana yol adaylarla kuruldu: doğrulanana kadar PROBE atılır (WAN, §10.2).
    path_probe: bool,
    next_path_probe_ms: u64,
    /// Karşı adres biliniyor mu? Relay modunda karşının adresi (relay) adaydan ya da
    /// doğrulanmış paketten öğrenilene kadar ana yoldan gönderilmez (Faz 3.7).
    peer_known: bool,
    /// Bu adımın bildiğimiz yerel adayları (STUN/relay); WAN acil durumunda sinyalden gider.
    local_cands: Vec<Candidate>,
}

impl StepState {
    fn new(
        keys: &StepKeys,
        local: PeerIndex,
        params: &SessionParams,
        peer_ip: IpAddr,
        transport: Transport,
    ) -> Self {
        let range = params.port_range;
        let peer_port = port(keys.ports(), range, local.other(), 0);
        let em = |who: PeerIndex| [1u8, 2].map(|lvl| emergency_port(keys.ports(), range, who, lvl));
        Self {
            step: keys.step(),
            transport,
            sealer: Sealer::new(keys, local),
            opener: Opener::new(keys, local),
            local_port: None,
            peer_addr: SocketAddr::new(peer_ip, peer_port),
            emerg_local: em(local),
            emerg_peer: em(local.other()),
            emergency: Vec::new(),
            active_level: 0,
            emergency_since: 0,
            probing: false,
            next_probe_ms: 0,
            peer_validated: false,
            path_probe: false,
            next_path_probe_ms: 0,
            peer_known: true,
            local_cands: Vec::new(),
        }
    }

    /// Ana yol PROBE bekliyor mu (bağlı, adaylı, doğrulanmamış)?
    fn wants_path_probe(&self) -> bool {
        self.path_probe && !self.peer_validated && self.local_port.is_some() && self.peer_known
    }

    fn emergency_path(&self, level: u8) -> Option<&EmergencyPath> {
        self.emergency.iter().find(|e| e.level == level)
    }

    fn emergency_path_mut(&mut self, level: u8) -> Option<&mut EmergencyPath> {
        self.emergency.iter_mut().find(|e| e.level == level)
    }

    /// Etkin acil yol hazırsa onu, değilse hazırsa ana yolu döndürür.
    fn send_target(&self) -> Option<(PathId, SocketAddr)> {
        if self.active_level > 0 {
            if let Some(e) = self.emergency_path(self.active_level) {
                if e.local_port.is_some() {
                    return Some((PathId::emergency(self.step, e.level), e.peer_addr));
                }
            }
        }
        self.local_port
            .filter(|_| self.peer_known)
            .map(|_| (PathId::main(self.step), self.peer_addr))
    }

    fn can_send(&self) -> bool {
        self.send_target().is_some()
    }
}

/// AUTO modunda bir sonraki adımın taşıma müzakeresi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Negotiation {
    /// Lider TCP önerdi; takipçinin yansıtmasını bekliyor.
    LeaderWaiting { proposed: Transport, deadline: u64 },
    /// Takipçi liderin duyurusunu bekliyor.
    FollowerWaiting { deadline: u64 },
}

impl Negotiation {
    fn deadline(&self) -> u64 {
        match self {
            Negotiation::LeaderWaiting { deadline, .. }
            | Negotiation::FollowerWaiting { deadline } => *deadline,
        }
    }
}

pub struct Session {
    local: PeerIndex,
    params: SessionParams,
    peer_ip: IpAddr,
    /// Adım 0'ın başladığı an (yerel monotonik ms).
    epoch_ms: u64,
    /// Aralık değişikliği sonrası takvim: `seg_step` adımı epoch'tan `seg_off_ms` sonra
    /// başlar; ondan sonraki adımlar `params.interval_ms`, öncekiler `prev_interval_ms`
    /// sürer. Değişiklik yoksa (0, 0, aralık). Epoch'a göre tutulur, saat düzeltmesi
    /// (epoch kaydırma) takvimi bozmaz.
    seg_step: u64,
    seg_off_ms: u64,
    prev_interval_ms: u32,
    chain: KeyChain,
    current: StepState,
    next: Option<StepState>,
    previous: Option<(StepState, u64)>,
    arq_tx: ArqSender,
    arq_rx: ArqReceiver,
    pending_control: Vec<Frame>,
    next_ping_id: u32,
    next_probe_id: u64,
    clock_offset_ms: Option<i64>,
    clock_adjusted_ms: i64,
    last_ping_ms: u64,
    /// Saat düzeltmesi açık mı (test ve karşılaştırma için kapatılabilir).
    clock_sync: bool,
    peer_stats: Option<PathStats>,
    monitor: LinkMonitor,
    /// `next` adımı için devam eden AUTO müzakeresi; `None` ⇒ karar verildi.
    negotiation: Option<Negotiation>,
    /// İki taraf da doğrudan TCP kullanabiliyor mu (AUTO'da TCP seçilebilir mi)?
    tcp_allowed: bool,
    /// Bekleyen config değişikliği (§13); aynı anda en fazla bir tane.
    pending_config: Option<PendingConfig>,
    /// Kabulü zamanında gelmediği için bırakılan önerimiz (geç kabulde yakalama).
    abandoned_config: Option<PendingConfig>,
    /// Geç gelen kabul: bir sonraki hazırlanan adımda uygulanacak.
    late_config: Option<PendingConfig>,
    config_counter: u32,
    rekey: Option<PendingRekey>,
    rekey_interval_ms: u64,
    last_rekey_ms: u64,
    rekey_counter: u32,
    key_epoch: u32,
    last_recv_ms: u64,
    silent: bool,
    closed: bool,
    outputs: VecDeque<Output>,
    /// Henüz hazırlanmamış bir adım için erken gelen karşı adaylar.
    early_candidates: Option<(u64, SocketAddr)>,
    /// Relay modu (Faz 3.7), bkz. [`Session::set_relay`].
    relay: bool,
    /// Sinyal bağı var: WAN acil durumu sunucu üzerinden koordine edilir (Faz 3.8).
    signal: bool,
    /// WAN acil durumunun başladığı an (sessizlik sürerken; paket gelince sıfırlanır).
    wan_since: Option<u64>,
    /// Sinyalden acil durum (seviye 1) gönderdiğimiz son adım (adım başına bir kez).
    wan_signaled_step: Option<u64>,
    /// Relay'e yükselme istendi (bir kez).
    relay_requested: bool,
    /// Ağ değişti (işletim sisteminden): bu ana kadar sessizlik daha kısa sürede (1,5
    /// heartbeat) acil durum sayılır (Faz 4.2). Pakete bağlı kapanmaz: değişiklik anında
    /// yolda olan son paketler eski yolun hâlâ çalıştığı yanılgısını verirdi; yol sağlamsa
    /// PING'ler her heartbeat'te geldiği için kısa eşik yanlış alarm üretmez.
    suspect_until: Option<u64>,
}

impl Session {
    /// El sıkışmadan sonra oturumu kurar. Adım 0'ın yolları hemen istenir.
    pub fn new(
        secret: &SessionSecret,
        local: PeerIndex,
        params: SessionParams,
        peer_ip: IpAddr,
        epoch_ms: u64,
        now_ms: u64,
    ) -> Self {
        let chain = KeyChain::new(secret);
        let mut s = Self {
            local,
            params,
            peer_ip,
            epoch_ms,
            seg_step: 0,
            seg_off_ms: 0,
            prev_interval_ms: params.interval_ms,
            current: StepState::new(
                &chain.keys(),
                local,
                &params,
                peer_ip,
                match params.mode {
                    Mode::Tcp => Transport::Tcp,
                    // AUTO: adım 0 için müzakere zamanı yok.
                    Mode::Udp | Mode::Auto => Transport::Udp,
                },
            ),
            chain,
            next: None,
            previous: None,
            arq_tx: ArqSender::new(),
            arq_rx: ArqReceiver::new(),
            pending_control: Vec::new(),
            next_ping_id: 0,
            next_probe_id: 0,
            clock_offset_ms: None,
            clock_adjusted_ms: 0,
            last_ping_ms: now_ms,
            clock_sync: true,
            peer_stats: None,
            monitor: LinkMonitor::default(),
            negotiation: None,
            tcp_allowed: false,
            pending_config: None,
            abandoned_config: None,
            late_config: None,
            config_counter: 0,
            rekey: None,
            rekey_interval_ms: DEFAULT_REKEY_INTERVAL_MS,
            last_rekey_ms: now_ms,
            rekey_counter: 0,
            key_epoch: 0,
            last_recv_ms: now_ms,
            silent: false,
            closed: false,
            outputs: VecDeque::new(),
            early_candidates: None,
            relay: false,
            signal: false,
            wan_since: None,
            wan_signaled_step: None,
            relay_requested: false,
            suspect_until: None,
        };
        let t0 = s.current.transport;
        s.request_main(0, t0);
        s.request_emergency(0, 1);
        s
    }

    /// İki tarafın da doğrudan TCP kullanabildiğini bildirir (el sıkışmadaki
    /// `tcp_direct` yetenekleri). Sadece AUTO modunu etkiler.
    pub fn set_tcp_allowed(&mut self, allowed: bool) {
        self.tcp_allowed = allowed;
    }

    /// Relay modu (Faz 3.7, §10.5): doğrudan yol yok, her adımın ana yolu TURN üzerinden.
    ///
    /// - Ana yolun karşı adresi hesaplanan port değil, karşının adayıdır (her adımda yeni
    ///   relay adresi). Aday gelene ya da doğrulanmış paket alınana kadar ana yoldan
    ///   gönderilmez; hesaplanan adrese (relay sunucusunun rastgele bir portu) paket gitmez.
    /// - LAN acil yolları (sabit portlar, karşının IP'si) relay'de anlamsız: istenmez,
    ///   sessizlikte acil seviye yükseltilmez (WAN acil durumu 3.8).
    ///
    /// Oturum kurulur kurulmaz, sürücüye verilmeden önce çağrılmalı.
    pub fn set_relay(&mut self, on: bool) {
        self.relay = on;
        if !on {
            return;
        }
        for st in [Some(&mut self.current), self.next.as_mut()]
            .into_iter()
            .flatten()
        {
            if !st.peer_validated {
                st.peer_known = false;
            }
            st.emergency.clear();
        }
        // `new` içinde istenmiş acil yollar henüz sürücüye gitmedi: geri al.
        self.outputs
            .retain(|o| !matches!(o, Output::Bind { path, .. } if path.slot != Slot::Main));
    }

    /// Sinyal bağı var (sunucu üzerinden kurulan oturum): doğrudan yol sessizleşince WAN acil
    /// durumu sinyalden koordine edilir (Faz 3.8, §12):
    ///
    /// - **Seviye 1:** `EMERGENCY { adım, 1, adaylar }` sinyalden gider, dış adres yeniden
    ///   öğrenilir (STUN; ağ değişimi, düşen NAT eşlemesi) ve yeni aday da sinyalden gider. Karşı
    ///   taraf beklemeden kendi adaylarıyla cevap verir; iki taraf yeni adreslere PROBE atar.
    ///   Sessizlik sürdükçe her yeni adımda tekrarlanır.
    /// - **Seviye 3:** `2 × D` sonra hâlâ sessizse relay: `EMERGENCY { adım, 3 }` gider, iki
    ///   taraf da [`Output::NeedRelay`] verir; oturumun geri kalanı relay modunda sürer.
    ///
    /// LAN acil yolları (seviye 1–2, sabit portlar) relay modunda değilse aynen çalışır.
    pub fn set_signal(&mut self, on: bool) {
        self.signal = on;
    }

    /// İşletim sistemi ağın değiştiğini bildirdi (adres değişti, arayüz geldi/gitti; Faz 4.2).
    ///
    /// - Bir süre (3 heartbeat) sessizlik daha çabuk (1,5 heartbeat) acil durum sayılır: yol
    ///   ölmüşse acil durum ve (sinyal bağı varsa) WAN koordinasyonu beklemeden başlar.
    /// - Mevcut ana yolun dış adresi yeniden öğrenilir (yeni ağın STUN adresi aday olur).
    ///
    /// Yol sağlamsa paketler gelmeye devam eder ve hiçbir şey değişmez.
    pub fn network_changed(&mut self, now_ms: u64) {
        if self.closed {
            return;
        }
        let window = SILENT_AFTER_HEARTBEATS * u64::from(self.params.heartbeat_ms);
        self.suspect_until = Some(now_ms + window);
        if self.current.local_port.is_some() && !self.relay {
            self.outputs.push_back(Output::RefreshCandidates {
                path: PathId::main(self.current.step),
            });
        }
    }

    /// Oturum ortasında relay'e geçiş (sürücü, TURN kimlik bilgisini alınca çağırır). Mevcut
    /// ve sonraki adımın ana yolu yeniden doğrulanır; karşı adres karşının relay adayıdır
    /// (sinyalden gelir). Sonraki adımlar relay modunda kurulur.
    pub fn upgrade_to_relay(&mut self, now_ms: u64) {
        if self.relay || self.closed {
            return;
        }
        self.relay = true;
        self.tcp_allowed = false;
        for st in [Some(&mut self.current), self.next.as_mut()]
            .into_iter()
            .flatten()
        {
            st.peer_validated = false;
            st.peer_known = false;
            st.path_probe = true;
            st.emergency.clear();
            st.active_level = 0;
            st.probing = false;
        }
        self.outputs
            .retain(|o| !matches!(o, Output::Bind { path, .. } if path.slot != Slot::Main));
        let step = self.current.step;
        self.outputs.push_back(Output::Emergency {
            step,
            level: WAN_RELAY_LEVEL,
            initiated_by_us: true,
        });
        self.flush(now_ms);
    }

    /// Sinyal bağından gelen kontrol mesajı (`CANDIDATES`, `EMERGENCY`).
    pub fn handle_signal(&mut self, msg: ControlMsg, now_ms: u64) {
        if self.closed {
            return;
        }
        match msg {
            ControlMsg::Candidates { step, candidates } => {
                if self.wan_since.is_some() {
                    // Acil durumda gelen aday eskisinin yerine geçer (ağ değişimi, relay).
                    if let Some(st) = self.state_mut(step) {
                        st.peer_validated = false;
                    }
                }
                self.add_peer_candidates(step, &candidates, now_ms);
            }
            ControlMsg::Emergency {
                step,
                level,
                candidates,
            } => self.on_peer_emergency(step, level, &candidates, now_ms),
            _ => {}
        }
    }

    fn on_peer_emergency(&mut self, step: u64, level: u8, candidates: &[Candidate], now_ms: u64) {
        let current = self.current.step;
        if let Some(st) = self.state_mut(step) {
            if let Some(first) = candidates.first() {
                // Yol bozuk: karşının yeni adresi doğrulanana kadar PROBE.
                st.peer_addr = first.addr;
                st.peer_validated = false;
                st.peer_known = true;
                st.path_probe = true;
                st.next_path_probe_ms = 0;
            }
        } else if step > current {
            if let Some(first) = candidates.first() {
                self.early_candidates = Some((step, first.addr));
            }
        }
        if self.wan_since.is_none() {
            self.wan_since = Some(now_ms);
        }
        if level >= WAN_RELAY_LEVEL {
            if !self.relay && !self.relay_requested {
                self.relay_requested = true;
                self.outputs.push_back(Output::NeedRelay);
            }
        } else if step == current && self.wan_signaled_step != Some(step) {
            // Karşı taraf beklemeden: kendi adaylarımız (ve yenisi STUN'dan gelince).
            self.signal_emergency(step, 1);
        }
        self.path_probes(now_ms);
        self.flush(now_ms);
    }

    /// Sinyalden acil durum mesajı + dış adresi yeniden öğren.
    fn signal_emergency(&mut self, step: u64, level: u8) {
        let Some(st) = self.state_mut(step) else {
            return;
        };
        let candidates = st.local_cands.clone();
        self.wan_signaled_step = Some(step);
        self.outputs
            .push_back(Output::Signal(ControlMsg::Emergency {
                step,
                level,
                candidates,
            }));
        if level < WAN_RELAY_LEVEL {
            self.outputs.push_back(Output::RefreshCandidates {
                path: PathId::main(step),
            });
        }
    }

    /// WAN acil durumu (sinyal bağı varsa), sessizlik sürerken her zamanlayıcıda.
    fn escalate_wan(&mut self, now_ms: u64) {
        if !self.signal {
            return;
        }
        let since = *self.wan_since.get_or_insert(now_ms);
        let step = self.current.step;
        if self.wan_signaled_step != Some(step) {
            self.signal_emergency(step, 1);
        }
        let relay_after = 2 * self.silence_ms();
        if !self.relay
            && !self.relay_requested
            && self.params.mode != Mode::Tcp
            && now_ms.saturating_sub(since) >= relay_after
        {
            self.relay_requested = true;
            self.signal_emergency(step, WAN_RELAY_LEVEL);
            self.outputs.push_back(Output::NeedRelay);
        }
    }

    /// Anahtar yenileme aralığını ayarlar (yalnızca A tarafında etkili; A başlatır).
    pub fn set_rekey_interval(&mut self, interval_ms: u64) {
        self.rekey_interval_ms = interval_ms.max(1_000);
    }

    fn send_ctrl(&mut self, msg: ControlMsg) {
        if let Ok(bytes) = msg.encode() {
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
    }

    fn new_ephemeral() -> (StaticSecret, [u8; 32]) {
        let secret = StaticSecret::from(random_bytes::<32>());
        let epk = X25519Public::from(&secret).to_bytes();
        (secret, epk)
    }

    /// Ortak sır; karşının anahtarı düşük dereceli bir noktaysa (`None`) reddedilir.
    fn dh(secret: &StaticSecret, peer_epk: &[u8; 32]) -> Option<zeroize::Zeroizing<[u8; 32]>> {
        let shared = secret.diffie_hellman(&X25519Public::from(*peer_epk));
        shared
            .was_contributory()
            .then(|| zeroize::Zeroizing::new(*shared.as_bytes()))
    }

    /// A: süre dolduysa (ya da zincir adım sınırına yaklaştıysa) yenileme başlatır.
    fn maybe_start_rekey(&mut self, now_ms: u64) {
        if self.local != PeerIndex::A || self.rekey.is_some() || !self.can_send() {
            return;
        }
        let near_limit = self.chain.step() - self.chain.base()
            >= crate::keys::MAX_SESSION_STEPS - REKEY_STEP_MARGIN;
        if !near_limit && now_ms.saturating_sub(self.last_rekey_ms) < self.rekey_interval_ms {
            return;
        }
        self.rekey_counter += 1;
        let id = self.rekey_counter;
        let effective_step = self.current.step + REKEY_LEAD_STEPS;
        let (secret, epk) = Self::new_ephemeral();
        self.send_ctrl(ControlMsg::RekeyInit {
            id,
            effective_step,
            epk,
        });
        self.rekey = Some(PendingRekey {
            id,
            effective_step,
            role: RekeyRole::Initiator,
            secret,
            epk,
            new_chain: None,
        });
    }

    /// B: A'nın yenileme isteği.
    fn on_rekey_init(&mut self, id: u32, effective_step: u64, epk_a: [u8; 32]) {
        if self.local != PeerIndex::B || self.rekey.is_some() {
            return;
        }
        // Etkin adım henüz hazırlanmamış olmalı; değilse yanıt verme (A iptal eder).
        let prepared = self.next.as_ref().map_or(self.current.step, |n| n.step);
        if effective_step <= prepared {
            return;
        }
        let (secret, epk_b) = Self::new_ephemeral();
        let Some(shared) = Self::dh(&secret, &epk_a) else {
            return;
        };
        let new_chain = self.chain.rekeyed(&shared, &epk_a, &epk_b, effective_step);
        self.rekey = Some(PendingRekey {
            id,
            effective_step,
            role: RekeyRole::Acceptor,
            secret,
            epk: epk_b,
            new_chain: Some(new_chain),
        });
        self.send_ctrl(ControlMsg::RekeyAck { id, epk: epk_b });
    }

    /// A: B'nin kabulü.
    fn on_rekey_ack(&mut self, id: u32, epk_b: [u8; 32]) {
        let Some(r) = self.rekey.as_ref() else {
            return;
        };
        if r.role != RekeyRole::Initiator || r.id != id || r.new_chain.is_some() {
            return;
        }
        let Some(shared) = Self::dh(&r.secret, &epk_b) else {
            return;
        };
        let new_chain = self
            .chain
            .rekeyed(&shared, &r.epk, &epk_b, r.effective_step);
        if let Some(r) = self.rekey.as_mut() {
            r.new_chain = Some(new_chain);
        }
    }

    /// B: A yenilemeyi iptal etti.
    fn on_rekey_cancel(&mut self, id: u32) {
        if self
            .rekey
            .as_ref()
            .is_some_and(|r| r.role == RekeyRole::Acceptor && r.id == id)
        {
            self.rekey = None;
        }
    }

    /// `step` hazırlanırken: yeni zincire geçiş ya da (A) zamanında kabul gelmediyse iptal.
    fn apply_rekey_for(&mut self, step: u64, now_ms: u64) {
        let Some(r) = self.rekey.as_ref() else {
            return;
        };
        if r.role == RekeyRole::Initiator && r.new_chain.is_none() && step + 1 >= r.effective_step {
            // B'nin geçişinden en az bir adım önce iptal (§6.3).
            let id = r.id;
            self.rekey = None;
            self.send_ctrl(ControlMsg::RekeyCancel { id });
            self.last_rekey_ms = now_ms
                .saturating_sub(self.rekey_interval_ms)
                .saturating_add(REKEY_RETRY_MS);
            return;
        }
        if step >= r.effective_step && r.new_chain.is_some() {
            let Some(r) = self.rekey.take() else {
                return;
            };
            if let Some(chain) = r.new_chain {
                self.chain = chain;
                self.key_epoch += 1;
                self.last_rekey_ms = now_ms;
                self.outputs.push_back(Output::Rekeyed {
                    step,
                    epoch: self.key_epoch,
                });
            }
        }
    }

    /// Saat düzeltmesini açar/kapatır (varsayılan açık).
    pub fn set_clock_sync(&mut self, enabled: bool) {
        self.clock_sync = enabled;
    }

    /// Oturum saati: epoch'tan bu yana geçen süre (epoch'tan önce negatif).
    fn session_time(&self, now_ms: u64) -> i64 {
        now_ms as i64 - self.epoch_ms as i64
    }

    /// PING/PONG'dan bir saat örneği (oturum saatleri: s1, s4 bizim; s2, s3 karşının).
    fn on_clock_sample(&mut self, s1: i64, s2: i64, s3: i64, s4: i64) {
        let rtt = (s4 - s1) - (s3 - s2);
        if !(0..=CLOCK_MAX_SAMPLE_RTT_MS).contains(&rtt) {
            return;
        }
        let theta = ((s2 - s1) + (s3 - s4)) / 2;
        let est = match self.clock_offset_ms {
            None => theta,
            // EWMA, α = 1/4
            Some(prev) => prev + (theta - prev) / 4,
        };
        self.clock_offset_ms = Some(est);
        // Sadece B düzeltir; A referanstır.
        if !self.clock_sync || self.local != PeerIndex::B || est.abs() <= CLOCK_DEADBAND_MS {
            return;
        }
        let step = est.clamp(-CLOCK_MAX_SLEW_MS, CLOCK_MAX_SLEW_MS);
        // Karşı ileride (est > 0) → bizim oturum saatimiz de ileri gitmeli → epoch geri.
        self.epoch_ms = (self.epoch_ms as i64 - step).max(0) as u64;
        self.clock_adjusted_ms += step;
        // Tahmin artık kaydırılmış saate göre.
        self.clock_offset_ms = Some(est - step);
    }

    fn start_of(&self, step: u64) -> u64 {
        self.epoch_ms + self.offset_of(step)
    }

    /// `step`'in epoch'a göre başlangıcı (parçalı takvim).
    fn offset_of(&self, step: u64) -> u64 {
        if step >= self.seg_step {
            self.seg_off_ms + (step - self.seg_step) * u64::from(self.params.interval_ms)
        } else {
            self.seg_off_ms
                .saturating_sub((self.seg_step - step) * u64::from(self.prev_interval_ms))
        }
    }

    /// `now`'da hangi adımda olunmalı (epoch'tan önce 0).
    fn step_at(&self, now_ms: u64) -> u64 {
        let t = now_ms.saturating_sub(self.epoch_ms);
        if t >= self.seg_off_ms {
            self.seg_step + (t - self.seg_off_ms) / u64::from(self.params.interval_ms)
        } else {
            let back = (self.seg_off_ms - t).div_ceil(u64::from(self.prev_interval_ms));
            self.seg_step.saturating_sub(back)
        }
    }

    /// Aralığı `step`'ten itibaren değiştirir; `step`'in başlangıcı aynı kalır (iki taraf
    /// da aynı etkin adımla çağırır, takvimler ayrışmaz).
    fn set_interval_from(&mut self, step: u64, interval_ms: u32) {
        if interval_ms == self.params.interval_ms {
            return;
        }
        let off = self.offset_of(step);
        self.prev_interval_ms = self.params.interval_ms;
        self.seg_step = step;
        self.seg_off_ms = off;
        self.params.interval_ms = interval_ms;
    }

    fn idle_timeout_ms(&self) -> u64 {
        (u64::from(self.params.heartbeat_ms) * 10).max(MIN_IDLE_TIMEOUT_MS)
    }

    fn silence_ms(&self) -> u64 {
        if self.suspect_until.is_some() {
            // Ağ değişti: yol büyük olasılıkla öldü, 3 heartbeat beklemeye gerek yok.
            return u64::from(self.params.heartbeat_ms) * 3 / 2;
        }
        SILENT_AFTER_HEARTBEATS * u64::from(self.params.heartbeat_ms)
    }

    fn candidates(&self, keys: &StepKeys) -> [u16; 4] {
        [0u8, 1, 2, 3].map(|j| port(keys.ports(), self.params.port_range, self.local, j))
    }

    fn request_main(&mut self, step: u64, transport: Transport) {
        debug_assert_eq!(self.chain.step(), step);
        let keys = self.chain.keys();
        let candidates = self.candidates(&keys);
        let kind = match transport {
            Transport::Udp => PathKind::Udp,
            Transport::Tcp if leader(keys.ports()) == self.local => PathKind::TcpListen,
            Transport::Tcp => PathKind::TcpConnect {
                peers: [0u8, 1, 2, 3].map(|j| {
                    SocketAddr::new(
                        self.peer_ip,
                        port(keys.ports(), self.params.port_range, self.local.other(), j),
                    )
                }),
            },
        };
        self.outputs.push_back(Output::Bind {
            path: PathId::main(step),
            candidates,
            kind,
        });
    }

    /// `step` adımı için `level` seviyesindeki acil yolu ister (zaten istendiyse bir şey
    /// yapmaz).
    fn request_emergency(&mut self, step: u64, level: u8) {
        if self.relay {
            return;
        }
        let peer_ip = self.peer_ip;
        let Some(st) = self.state_mut(step) else {
            return;
        };
        if st.emergency_path(level).is_some() {
            return;
        }
        let idx = usize::from(level - 1);
        let local_port = st.emerg_local[idx];
        st.emergency.push(EmergencyPath {
            level,
            local_port: None,
            peer_addr: SocketAddr::new(peer_ip, st.emerg_peer[idx]),
        });
        self.outputs.push_back(Output::Bind {
            path: PathId::emergency(step, level),
            candidates: [local_port; 4],
            kind: PathKind::Udp,
        });
    }

    fn state_mut(&mut self, step: u64) -> Option<&mut StepState> {
        if self.current.step == step {
            return Some(&mut self.current);
        }
        if let Some(n) = self.next.as_mut().filter(|n| n.step == step) {
            return Some(n);
        }
        self.previous
            .as_mut()
            .map(|(p, _)| p)
            .filter(|p| p.step == step)
    }

    // ---------- Girdiler ----------

    /// Ağ katmanı `path` yolunu `port`'ta hazır etti.
    pub fn on_bound(&mut self, path: PathId, port: u16) {
        let Some(s) = self.state_mut(path.step) else {
            return;
        };
        match path.slot {
            Slot::Main => s.local_port = Some(port),
            Slot::Emergency(level) => {
                if let Some(e) = s.emergency_path_mut(level) {
                    e.local_port = Some(port);
                }
            }
        }
    }

    /// Ağ katmanı `path` için hiçbir adaya bağlanamadı. Ana yol için ölümcüldür; acil
    /// yol için sadece o seviye kullanılamaz.
    pub fn on_bind_failed(&mut self, path: PathId) {
        if path.slot == Slot::Main {
            self.close_with(CloseReason::BindFailed);
        }
    }

    /// Ağ katmanı `path` yolunun koptuğunu bildirdi (ör. TCP bağlantısı kapandı).
    /// O yol artık gönderim için kullanılmaz; varsa diğer hazır yola geçilir.
    pub fn on_path_lost(&mut self, path: PathId) {
        let Some(s) = self.state_mut(path.step) else {
            return;
        };
        match path.slot {
            Slot::Main => s.local_port = None,
            Slot::Emergency(level) => {
                if let Some(e) = s.emergency_path_mut(level) {
                    e.local_port = None;
                }
            }
        }
    }

    /// Kontrol kanalına (0) bir mesaj koyar ve gönderir.
    pub fn send_control(&mut self, msg: &ControlMsg, now_ms: u64) -> Result<(), SendControlError> {
        let bytes = msg.encode()?;
        self.arq_tx.send_message(CHANNEL_CONTROL, &bytes)?;
        self.flush(now_ms);
        Ok(())
    }

    /// Çalışırken config değişikliği önerir (§13). Döner: (öneri kimliği, etkin adım).
    pub fn propose_config(
        &mut self,
        changes: ConfigChanges,
        now_ms: u64,
    ) -> Result<(u32, u64), ProposeError> {
        if changes.is_empty() {
            return Err(ProposeError::Empty);
        }
        if self.pending_config.is_some() {
            return Err(ProposeError::Busy);
        }
        if changes.mode == Some(Mode::Tcp) && !self.tcp_allowed {
            return Err(ProposeError::Unsupported);
        }
        if changes
            .interval_ms
            .is_some_and(|i| !crate::config::limits::INTERVAL_MS.contains(&i))
        {
            return Err(ProposeError::BadInterval);
        }
        self.config_counter += 1;
        // Kimlikler iki taraf arasında çakışmasın: sayaç × 2 + indeks.
        let id = self.config_counter * 2 + u32::from(self.local.as_u8());
        let effective_step = self.current.step + CONFIG_LEAD_STEPS;
        let msg = ControlMsg::ConfigPropose {
            config_id: id,
            effective_step,
            changes,
        };
        let bytes = msg.encode().map_err(|_| ProposeError::Empty)?;
        self.arq_tx
            .send_message(CHANNEL_CONTROL, &bytes)
            .map_err(|_| ProposeError::QueueFull)?;
        self.pending_config = Some(PendingConfig {
            id,
            effective_step,
            changes,
            role: ConfigRole::Proposer { accepted: false },
        });
        self.flush(now_ms);
        Ok((id, effective_step))
    }

    fn send_config_accept(&mut self, id: u32, accepted: bool, reason: u8) {
        let msg = ControlMsg::ConfigAccept {
            config_id: id,
            accepted,
            reason,
        };
        if let Ok(bytes) = msg.encode() {
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
    }

    /// Karşıdan gelen CONFIG_PROPOSE.
    fn on_config_propose(&mut self, id: u32, effective_step: u64, changes: ConfigChanges) {
        // Etkin adım henüz hazırlanmamış olmalı (hazırlanan en ileri adım: next ya da current).
        let prepared = self.next.as_ref().map_or(self.current.step, |n| n.step);
        let reject = if self.pending_config.is_some() {
            Some(RejectReason::Busy)
        } else if effective_step <= prepared
            || effective_step > self.current.step + MAX_CONFIG_AHEAD_STEPS
        {
            Some(RejectReason::BadStep)
        } else if changes.mode == Some(Mode::Tcp) && !self.tcp_allowed {
            Some(RejectReason::Unsupported)
        } else {
            None
        };
        match reject {
            Some(r) => self.send_config_accept(id, false, r.to_u8()),
            None => {
                self.send_config_accept(id, true, 0);
                self.pending_config = Some(PendingConfig {
                    id,
                    effective_step,
                    changes,
                    role: ConfigRole::Acceptor,
                });
                self.outputs
                    .push_back(Output::Config(ConfigEvent::PeerProposed {
                        id,
                        effective_step,
                        changes,
                    }));
            }
        }
    }

    /// Karşıdan gelen CONFIG_ACCEPT.
    fn on_config_accept(&mut self, id: u32, accepted: bool, reason: u8) {
        if let Some(p) = self.pending_config.as_mut() {
            if p.id == id {
                if let ConfigRole::Proposer { accepted: done } = &mut p.role {
                    if accepted {
                        *done = true;
                        let effective_step = p.effective_step;
                        self.outputs
                            .push_back(Output::Config(ConfigEvent::Accepted {
                                id,
                                effective_step,
                            }));
                    } else {
                        self.pending_config = None;
                        self.outputs
                            .push_back(Output::Config(ConfigEvent::Rejected {
                                id,
                                reason: RejectReason::from_u8(reason),
                            }));
                    }
                }
                return;
            }
        }
        // Geç kabul: önerimizi bırakmıştık ama karşı taraf onu uyguluyor. Ayrışmayı
        // kapatmak için bir sonraki hazırlanan adımda biz de uygularız.
        if accepted {
            if let Some(a) = self.abandoned_config.take().filter(|a| a.id == id) {
                self.late_config = Some(a);
            }
        }
    }

    /// Hazırlanan `step` için yürürlüğe giren config değişikliklerini uygular.
    fn apply_config_for(&mut self, step: u64) {
        if let Some(late) = self.late_config.take() {
            self.apply_changes(late.id, step, late.effective_step, late.changes);
        }
        let Some(p) = self.pending_config else {
            return;
        };
        if step < p.effective_step {
            return;
        }
        self.pending_config = None;
        match p.role {
            ConfigRole::Acceptor | ConfigRole::Proposer { accepted: true } => {
                self.apply_changes(p.id, step, p.effective_step, p.changes);
            }
            ConfigRole::Proposer { accepted: false } => {
                // Kabul zamanında gelmedi: değiştirmiyoruz (§13).
                self.abandoned_config = Some(p);
                self.outputs
                    .push_back(Output::Config(ConfigEvent::Rejected {
                        id: p.id,
                        reason: RejectReason::Timeout,
                    }));
            }
        }
    }

    /// `step`: hazırlanan adım; `effective_step`: anlaşılan adım (aralık takvimi bundan
    /// bağlanır — uyku sonrası atlamada bile iki tarafta aynı).
    fn apply_changes(&mut self, id: u32, step: u64, effective_step: u64, changes: ConfigChanges) {
        if let Some(m) = changes.mode {
            self.params.mode = m;
        }
        if let Some(r) = changes.port_range {
            self.params.port_range = r;
        }
        if let Some(i) = changes.interval_ms {
            self.set_interval_from(effective_step, i);
        }
        self.outputs
            .push_back(Output::Config(ConfigEvent::Applied { id, step, changes }));
    }

    /// Uygulamadan gelen mesajı güvenilir kanala koyar ve gönderir.
    pub fn send_message(&mut self, channel: u8, data: &[u8], now_ms: u64) -> Result<(), ArqError> {
        self.arq_tx.send_message(channel, data)?;
        self.flush(now_ms);
        Ok(())
    }

    /// Oturumu kapatır ve karşı tarafa CLOSE gönderir.
    ///
    /// CLOSE güvenilir kanalda değildir (tek paket); kapanmakta olan bir yola denk gelip
    /// kaybolmasın diye hazır olan **her** yoldan (her adımın ana ve acil yolları) ayrı
    /// ayrı gönderilir. Hiçbiri ulaşmazsa karşı taraf boşta kalma süresiyle kapanır.
    pub fn close(&mut self, now_ms: u64) {
        if self.closed {
            return;
        }
        self.flush(now_ms);
        let mut states: Vec<&mut StepState> = vec![&mut self.current];
        states.extend(self.next.as_mut());
        states.extend(self.previous.as_mut().map(|(p, _)| p));
        for st in states {
            let mut targets = Vec::new();
            if st.local_port.is_some() && st.peer_known {
                targets.push((PathId::main(st.step), st.peer_addr));
            }
            for e in &st.emergency {
                if e.local_port.is_some() {
                    targets.push((PathId::emergency(st.step, e.level), e.peer_addr));
                }
            }
            for (path, to) in targets {
                if let Ok(packet) = st.sealer.seal(&[Frame::Close { reason: 0 }]) {
                    self.outputs
                        .push_back(Output::Transmit { path, to, packet });
                }
            }
        }
        self.close_with(CloseReason::Local);
    }

    /// `path` yoluna `from`'dan gelen paket.
    pub fn handle_packet(&mut self, path: PathId, from: SocketAddr, packet: &[u8], now_ms: u64) {
        if self.closed {
            return;
        }
        let is_current = self.current.step == path.step;
        let Some(state) = self.state_mut(path.step) else {
            return;
        };
        let Ok(opened) = state.opener.open(packet) else {
            // §8.3: sessizce at.
            return;
        };
        // CLOSE her yoldan gönderildiği için (acil yollar dahil) bir acil geçiş sinyali
        // sayılmamalı.
        let has_close = opened
            .frames
            .iter()
            .any(|f| matches!(f, Frame::Close { .. }));
        // Peer-reflexive: karşı tarafın bu yoldaki gerçek adresi.
        let mut adopted = None;
        match path.slot {
            Slot::Main => {
                state.peer_addr = from;
                state.peer_validated = true;
                state.peer_known = true;
            }
            Slot::Emergency(level) => {
                if let Some(e) = state.emergency_path_mut(level) {
                    e.peer_addr = from;
                }
                if level == state.active_level {
                    // Karşı taraf acil yoldan cevap verdi: geçiş doğrulandı.
                    state.probing = false;
                } else if level > state.active_level && is_current && !has_close {
                    // Karşı taraf mevcut adımda acil duruma geçmiş: biz de aynı seviyeye
                    // geçiyoruz. (Önceki/sonraki adımın acil yolundan gelen paket yine
                    // işlenir ama geçiş sayılmaz.)
                    state.active_level = level;
                    state.emergency_since = now_ms;
                    state.probing = false;
                    adopted = Some(level);
                }
            }
        }
        if let Some(level) = adopted {
            self.outputs.push_back(Output::Emergency {
                step: path.step,
                level,
                initiated_by_us: false,
            });
            if is_current {
                self.arq_tx.on_path_change();
            }
        }
        self.last_recv_ms = now_ms;
        self.wan_since = None;
        if self.silent {
            self.silent = false;
            self.outputs.push_back(Output::PeerSilent(false));
        }

        for frame in opened.frames {
            match frame {
                Frame::Msg {
                    channel,
                    seq,
                    frag_idx,
                    frag_cnt,
                    data,
                } => {
                    if self
                        .arq_rx
                        .on_msg(channel, seq, frag_idx, frag_cnt, data, now_ms)
                        .is_err()
                    {
                        self.close_with(CloseReason::ProtocolError);
                        return;
                    }
                }
                Frame::Ack {
                    cumulative,
                    largest,
                    delay_ms,
                    bitmap,
                } => self
                    .arq_tx
                    .on_ack(cumulative, largest, delay_ms, bitmap, now_ms),
                Frame::Ping { .. } | Frame::Probe(_)
                    if self.pending_control.len() >= MAX_PENDING_CONTROL => {}
                Frame::Ping { id, t_send } => {
                    let t_recv = self.session_time(now_ms) as u64;
                    self.pending_control.push(Frame::Pong {
                        id,
                        t_echo: t_send,
                        t_recv,
                        t_send: 0, // gönderirken doldurulur
                    })
                }
                Frame::Pong {
                    t_echo,
                    t_recv,
                    t_send,
                    ..
                } => {
                    self.monitor.on_pong_received();
                    // Zaman damgaları oturum saatidir (i64, u64 alanda taşınır).
                    let s4 = self.session_time(now_ms);
                    self.on_clock_sample(t_echo as i64, t_recv as i64, t_send as i64, s4);
                }
                Frame::Probe(c) if path.slot == Slot::Main && path.step != self.current.step => {
                    // Hazırlanan adımın yolu: cevap aynı yoldan gider (NAT'ı o yolda açar).
                    self.transmit_on(path.step, vec![Frame::ProbeAck(c)]);
                }
                Frame::Probe(c) => self.pending_control.push(Frame::ProbeAck(c)),
                Frame::Close { .. } => {
                    self.close_with(CloseReason::Remote);
                    return;
                }
                Frame::ProbeAck(_) | Frame::Datagram(_) | Frame::Padding(_) => {}
            }
        }
        for (channel, data) in self.arq_rx.take_delivered() {
            if channel != CHANNEL_CONTROL {
                self.outputs.push_back(Output::Message { channel, data });
                continue;
            }
            match ControlMsg::decode(&data) {
                Ok(ControlMsg::PathStats(stats)) => {
                    self.peer_stats = Some(stats);
                    self.monitor.on_peer_stats(stats);
                }
                Ok(ControlMsg::HopAnnounce { step, proto, .. }) => {
                    self.on_hop_announce(step, proto);
                }
                Ok(ControlMsg::Candidates { step, candidates }) => {
                    self.add_peer_candidates(step, &candidates, now_ms);
                }
                Ok(ControlMsg::ConfigPropose {
                    config_id,
                    effective_step,
                    changes,
                }) => self.on_config_propose(config_id, effective_step, changes),
                Ok(ControlMsg::ConfigAccept {
                    config_id,
                    accepted,
                    reason,
                }) => self.on_config_accept(config_id, accepted, reason),
                Ok(ControlMsg::RekeyInit {
                    id,
                    effective_step,
                    epk,
                }) => self.on_rekey_init(id, effective_step, epk),
                Ok(ControlMsg::RekeyAck { id, epk }) => self.on_rekey_ack(id, epk),
                Ok(ControlMsg::RekeyCancel { id }) => self.on_rekey_cancel(id),
                Ok(other) => self.outputs.push_back(Output::Control(other)),
                // İleriye uyumluluk: bilinmeyen kontrol mesajı yok sayılır.
                Err(ControlError::UnknownType(_)) => {}
                Err(_) => {
                    self.close_with(CloseReason::ProtocolError);
                    return;
                }
            }
        }
        self.flush(now_ms);
    }

    /// Zamanlayıcı tetiklendi (ya da herhangi bir anda çağrılabilir).
    pub fn handle_timeout(&mut self, now_ms: u64) {
        if self.closed {
            return;
        }
        // Eski adımın tolerans süresi doldu mu?
        if let Some((prev, close_at)) = &self.previous {
            if now_ms >= *close_at {
                let step = prev.step;
                self.previous = None;
                self.outputs.push_back(Output::CloseSocket { step });
            }
        }

        // AUTO müzakeresinin süresi doldu mu? (§11.1: iki taraf da UDP'ye düşer)
        if self.negotiation.is_some_and(|n| now_ms >= n.deadline()) {
            self.decide_next(Transport::Udp);
        }

        let target = self.step_at(now_ms);
        if target > self.current.step {
            // Normalde target = current + 1; uyku/askı sonrası birden fazla adım atlanabilir.
            if self.next.as_ref().map(|n| n.step) != Some(target) && !self.prepare(target, now_ms) {
                return;
            }
            if self.negotiation.is_some() {
                // Karar sınıra kadar çıkmadı (olmamalı; süreler sınırdan önce dolar).
                self.decide_next(Transport::Udp);
            }
            self.switch(now_ms);
        } else if self.next.is_none()
            && now_ms + u64::from(self.params.lead_ms()) >= self.start_of(self.current.step + 1)
            && !self.prepare(self.current.step + 1, now_ms)
        {
            return;
        }

        // Ağ değişikliği şüphesi süresi doldu (sessizlik olmadan): normale dön.
        if self.suspect_until.is_some_and(|t| now_ms >= t) && !self.silent {
            self.suspect_until = None;
        }
        // Canlılık.
        let quiet = now_ms.saturating_sub(self.last_recv_ms);
        if quiet >= self.idle_timeout_ms() {
            self.close_with(CloseReason::IdleTimeout);
            return;
        }
        if quiet >= self.silence_ms() {
            if !self.silent {
                self.silent = true;
                self.outputs.push_back(Output::PeerSilent(true));
            }
            self.escalate_emergency(now_ms);
            self.escalate_wan(now_ms);
        }
        self.maybe_start_rekey(now_ms);
        // Acil durumda düzenli PROBE.
        if self.current.probing && now_ms >= self.current.next_probe_ms {
            self.current.next_probe_ms = now_ms + PROBE_INTERVAL_MS;
            let id = self.next_probe_id;
            self.next_probe_id = self.next_probe_id.wrapping_add(1);
            self.pending_control.push(Frame::Probe(id.to_be_bytes()));
        }
        // Heartbeat PING'i trafikten bağımsız olarak her heartbeat'te bir: hem canlılık
        // hem de saat/RTT örneği içindir (sadece PONG gönderen taraf da örnek alabilsin).
        // Yol hazır değilken ya da kuyrukta bekleyen PING varken eklenmez.
        if self.can_send()
            && !self
                .pending_control
                .iter()
                .any(|f| matches!(f, Frame::Ping { .. }))
            && now_ms.saturating_sub(self.last_ping_ms) >= u64::from(self.params.heartbeat_ms)
        {
            self.last_ping_ms = now_ms;
            let t_send = self.session_time(now_ms) as u64;
            self.pending_control.push(Frame::Ping {
                id: self.next_ping_id,
                t_send,
            });
            self.monitor.on_ping_sent();
            self.next_ping_id = self.next_ping_id.wrapping_add(1);
        }
        self.path_probes(now_ms);
        self.flush(now_ms);
    }

    /// Adayla kurulan, henüz doğrulanmamış ana yollara PROBE (§10.2 PUNCH). İki taraf
    /// aynı anda gönderdiği için iki NAT da o yolda açılır; ilk doğrulanmış paket karşının
    /// gerçek adresini verir.
    fn path_probes(&mut self, now_ms: u64) {
        let mut due = Vec::new();
        for st in [Some(&mut self.current), self.next.as_mut()]
            .into_iter()
            .flatten()
        {
            if st.wants_path_probe() && now_ms >= st.next_path_probe_ms {
                st.next_path_probe_ms = now_ms + PATH_PROBE_INTERVAL_MS;
                due.push(st.step);
            }
        }
        for step in due {
            let id = self.next_probe_id;
            self.next_probe_id = self.next_probe_id.wrapping_add(1);
            self.transmit_on(step, vec![Frame::Probe(id.to_be_bytes())]);
        }
    }

    /// `step` adımının ana yolundan, o yolun karşı adresine doğrudan gönderir.
    fn transmit_on(&mut self, step: u64, frames: Vec<Frame>) {
        let Some(st) = self.state_mut(step) else {
            return;
        };
        if st.local_port.is_none() || !st.peer_known {
            return;
        }
        let to = st.peer_addr;
        if let Ok(packet) = st.sealer.seal(&frames) {
            self.outputs.push_back(Output::Transmit {
                path: PathId::main(step),
                to,
                packet,
            });
        }
    }

    /// Sürücü, `path` yolunun soketinin dış (STUN) adresini öğrendi. Aday karşıya mevcut
    /// yoldan gönderilir ve [`Output::LocalCandidates`] olarak da bildirilir.
    pub fn on_reflexive(&mut self, path: PathId, addr: SocketAddr, now_ms: u64) {
        self.on_local_candidate(
            path,
            Candidate {
                kind: CandidateKind::ServerReflexive,
                addr,
            },
            now_ms,
        );
    }

    /// Sürücü, `path` yolunun bir yerel adayını öğrendi (STUN dış adresi ya da TURN relay
    /// adresi). Aday karşıya mevcut yoldan gönderilir ve [`Output::LocalCandidates`] olarak
    /// da bildirilir (adım 0'da uygulama sinyal bağından iletir).
    pub fn on_local_candidate(&mut self, path: PathId, candidate: Candidate, now_ms: u64) {
        if self.closed || path.slot != Slot::Main {
            return;
        }
        let wan_active = self.signal && self.wan_since.is_some();
        let Some(st) = self.state_mut(path.step) else {
            return;
        };
        // Biz de doğrulanana kadar PROBE atarız (karşı adres hesaplanan ya da gelen adaydır).
        st.path_probe = true;
        st.local_cands.retain(|c| c.kind != candidate.kind);
        st.local_cands.insert(0, candidate);
        let candidates = vec![candidate];
        if wan_active {
            // Mevcut yol sessiz: aday sunucu üzerinden de gider.
            self.outputs
                .push_back(Output::Signal(ControlMsg::Candidates {
                    step: path.step,
                    candidates: candidates.clone(),
                }));
        }
        let msg = ControlMsg::Candidates {
            step: path.step,
            candidates: candidates.clone(),
        };
        if let Ok(bytes) = msg.encode() {
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
        self.outputs.push_back(Output::LocalCandidates {
            step: path.step,
            candidates,
        });
        self.path_probes(now_ms);
        self.flush(now_ms);
    }

    /// Karşının bir adım için adayları (kontrol kanalından ya da uygulama sinyal kanalından).
    /// Ana yol henüz doğrulanmadıysa karşı adres ilk aday olur ve PROBE başlar.
    pub fn add_peer_candidates(&mut self, step: u64, candidates: &[Candidate], now_ms: u64) {
        let Some(first) = candidates.first() else {
            return;
        };
        let addr = first.addr;
        let current = self.current.step;
        match self.state_mut(step) {
            Some(st) => {
                if !st.peer_validated {
                    st.peer_addr = addr;
                }
                st.peer_known = true;
                st.path_probe = true;
                st.next_path_probe_ms = 0;
                self.path_probes(now_ms);
            }
            // Karşı taraf bu adımı bizden önce hazırladı: hazırlayınca uygulanır.
            None if step > current => self.early_candidates = Some((step, addr)),
            None => {}
        }
    }

    /// Sessizlik sürüyor: acil duruma geç ya da bir üst seviyeye çık (§12).
    fn escalate_emergency(&mut self, now_ms: u64) {
        if self.relay {
            return;
        }
        let cur = &self.current;
        let level = if cur.active_level == 0 {
            1
        } else if cur.active_level < MAX_LAN_EMERGENCY_LEVEL
            && now_ms.saturating_sub(cur.emergency_since) >= self.silence_ms()
        {
            cur.active_level + 1
        } else {
            return;
        };
        let step = cur.step;
        self.request_emergency(step, level);
        let cur = &mut self.current;
        cur.active_level = level;
        cur.emergency_since = now_ms;
        cur.probing = true;
        cur.next_probe_ms = now_ms;
        self.arq_tx.on_path_change();
        self.outputs.push_back(Output::Emergency {
            step,
            level,
            initiated_by_us: true,
        });
    }

    /// Bir sonraki adımı hazırlar: anahtarlar, taşıma kararı (AUTO'da müzakere), pasif
    /// acil yol ve karar verilince ana yol isteği. Başarısızsa oturum kapanır.
    fn prepare(&mut self, step: u64, now_ms: u64) -> bool {
        if let Some(n) = self.next.take() {
            // Atlanan bir adım için hazırlanmıştı (yol henüz istenmediyse kapatma zararsız).
            self.outputs.push_back(Output::CloseSocket { step: n.step });
        }
        self.negotiation = None;
        // Anahtar yenileme: etkin adımdan itibaren yeni zincir (zincir ilerletilmeden önce).
        self.apply_rekey_for(step, now_ms);
        if self.chain.advance_to(step).is_err() {
            self.close_with(CloseReason::Expired);
            return false;
        }
        // Bu adımdan itibaren geçerli config değişiklikleri (§13) portlardan önce uygulanır.
        self.apply_config_for(step);
        let keys = self.chain.keys();
        self.next = Some(StepState::new(
            &keys,
            self.local,
            &self.params,
            self.peer_ip,
            Transport::Udp,
        ));
        if self.relay {
            if let Some(n) = self.next.as_mut() {
                n.peer_known = false;
            }
        }
        if let Some((s, addr)) = self.early_candidates.take() {
            if s == step {
                if let Some(n) = self.next.as_mut() {
                    n.peer_addr = addr;
                    n.path_probe = true;
                    n.peer_known = true;
                }
            }
        }
        self.request_emergency(step, 1);
        match self.params.mode {
            Mode::Udp => self.decide_next(Transport::Udp),
            Mode::Tcp => self.decide_next(Transport::Tcp),
            Mode::Auto => {
                let start = self.start_of(step);
                let lead = u64::from(self.params.lead_ms());
                let follower_deadline = start.saturating_sub(lead / 2);
                if now_ms >= follower_deadline {
                    // Müzakere için zaman yok (adım 0, uyku sonrası atlama).
                    self.decide_next(Transport::Udp);
                } else if leader(keys.ports()) == self.local {
                    let state = self.monitor.state(self.arq_tx.rtt().srtt_ms());
                    let proposed = auto::decide(proto_roll(keys.ports()), state, self.tcp_allowed);
                    self.send_announce(step, proposed);
                    if proposed == Transport::Udp {
                        // UDP'de uyuşmazlık riski yok: takipçi ya UDP'yi alır ya da süre
                        // aşımında zaten UDP'ye düşer.
                        self.decide_next(Transport::Udp);
                    } else {
                        self.negotiation = Some(Negotiation::LeaderWaiting {
                            proposed,
                            deadline: start.saturating_sub(lead / 4),
                        });
                    }
                } else {
                    self.negotiation = Some(Negotiation::FollowerWaiting {
                        deadline: follower_deadline,
                    });
                }
            }
        }
        true
    }

    /// `next` adımının taşımasını kesinleştirir ve ana yolunu ister.
    fn decide_next(&mut self, transport: Transport) {
        self.negotiation = None;
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.transport = transport;
        let step = next.step;
        self.request_main(step, transport);
    }

    fn send_announce(&mut self, step: u64, proto: Transport) {
        let msg = ControlMsg::HopAnnounce {
            step,
            candidates: Vec::new(),
            proto,
            config_id: 0,
        };
        if let Ok(bytes) = msg.encode() {
            // Gönderilemezse süre aşımında UDP'ye düşülür.
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
    }

    /// Karşıdan gelen HOP_ANNOUNCE (§11.1).
    fn on_hop_announce(&mut self, step: u64, proto: Transport) {
        if self.next.as_ref().map(|n| n.step) != Some(step) {
            return; // eski ya da beklenmeyen adım
        }
        match self.negotiation {
            Some(Negotiation::FollowerWaiting { .. }) => {
                let chosen = if proto == Transport::Tcp && !self.tcp_allowed {
                    Transport::Udp
                } else {
                    proto
                };
                self.send_announce(step, chosen);
                self.decide_next(chosen);
            }
            Some(Negotiation::LeaderWaiting { proposed, .. }) => {
                let chosen = if proto == proposed {
                    proposed
                } else {
                    Transport::Udp
                };
                self.decide_next(chosen);
            }
            None => {}
        }
    }

    fn switch(&mut self, now_ms: u64) {
        let Some(next) = self.next.take() else {
            return;
        };
        if let Some((old, _)) = self.previous.take() {
            self.outputs
                .push_back(Output::CloseSocket { step: old.step });
        }
        let new_start = self.start_of(next.step);
        let old = std::mem::replace(&mut self.current, next);
        self.previous = Some((old, new_start.max(now_ms) + u64::from(GRACE_MS)));
        // Onaylanmamış her şey yeni yoldan hemen gitsin (§9).
        self.arq_tx.on_path_change();
        // Biten adımın ölçümünü karşı tarafa bildir (§11.2).
        let finished = self.previous.as_ref().map_or(0, |(p, _)| p.step);
        let srtt = self.arq_tx.rtt().srtt_ms();
        let stats = self
            .monitor
            .finish_step(finished, self.arq_tx.take_stats(), srtt);
        if let Ok(bytes) = ControlMsg::PathStats(stats).encode() {
            // Kuyruk doluysa bu adımın ölçümü atlanır; kritik değil.
            let _ = self.arq_tx.send_message(CHANNEL_CONTROL, &bytes);
        }
        self.outputs.push_back(Output::StepStarted {
            step: self.current.step,
            transport: self.current.transport,
            local_port: self.current.local_port,
            peer_port: self.current.peer_addr.port(),
        });
    }

    fn close_with(&mut self, reason: CloseReason) {
        if self.closed {
            return;
        }
        self.closed = true;
        let mut steps = vec![self.current.step];
        steps.extend(self.next.as_ref().map(|n| n.step));
        steps.extend(self.previous.as_ref().map(|(p, _)| p.step));
        for step in steps {
            self.outputs.push_back(Output::CloseSocket { step });
        }
        self.outputs.push_back(Output::Closed(reason));
    }

    /// Gönderim için kullanılacak adım: mevcut adımınki hazırsa o; değilse ("geç hop",
    /// §10.2) tolerans süresi içindeki önceki adımınki. `None`: hiçbir yol hazır değil.
    fn send_state(&mut self) -> Option<&mut StepState> {
        if self.current.can_send() {
            return Some(&mut self.current);
        }
        self.previous
            .as_mut()
            .map(|(p, _)| p)
            .filter(|p| p.can_send())
    }

    fn can_send(&self) -> bool {
        self.current.can_send() || self.previous.as_ref().is_some_and(|(p, _)| p.can_send())
    }

    /// Bekleyen ACK/kontrol/veri frame'lerini paketleyip uygun yoldan gönderir.
    fn flush(&mut self, now_ms: u64) {
        if !self.can_send() {
            // Hiçbir yol hazır değil; hazır olunca sürücü handle_timeout çağırır.
            return;
        }
        loop {
            let mut frames = Vec::new();
            let mut budget = MAX_PLAINTEXT_LEN;
            if let Some(ack) = self.arq_rx.poll_ack(now_ms) {
                budget -= ACK_LEN;
                frames.push(ack);
            }
            // Sığmayan kontrol frame'leri bir sonraki pakete kalır.
            while self
                .pending_control
                .last()
                .is_some_and(|f| f.encoded_len() <= budget)
            {
                let Some(f) = self.pending_control.pop() else {
                    break;
                };
                let f = match f {
                    Frame::Pong {
                        id, t_echo, t_recv, ..
                    } => Frame::Pong {
                        id,
                        t_echo,
                        t_recv,
                        t_send: self.session_time(now_ms) as u64,
                    },
                    other => other,
                };
                budget -= f.encoded_len();
                frames.push(f);
            }
            let data = self.arq_tx.poll_frames(now_ms, budget);
            let more = !data.is_empty();
            frames.extend(data);
            if frames.is_empty() {
                break;
            }
            let Some(state) = self.send_state() else {
                return;
            };
            let Some((path, to)) = state.send_target() else {
                return;
            };
            match state.sealer.seal(&frames) {
                Ok(packet) => {
                    self.outputs
                        .push_back(Output::Transmit { path, to, packet });
                }
                Err(_) => {
                    self.close_with(CloseReason::Expired);
                    return;
                }
            }
            if !more {
                break;
            }
        }
    }

    // ---------- Çıktılar ----------

    pub fn poll_output(&mut self) -> Option<Output> {
        self.outputs.pop_front()
    }

    /// Bir sonraki `handle_timeout` çağrısının yapılması gereken an.
    pub fn poll_timeout(&self) -> Option<u64> {
        if self.closed {
            return None;
        }
        let next_start = self.start_of(self.current.step + 1);
        let mut t = vec![
            if self.next.is_some() {
                next_start
            } else {
                next_start.saturating_sub(u64::from(self.params.lead_ms()))
            },
            self.last_recv_ms + self.idle_timeout_ms(),
        ];
        // Gönderimle ilgili zamanlayıcılar yalnızca yol hazırken anlamlı; aksi halde
        // geçmişte kalan bir an sürücüyü boş döngüye sokar (yol hazır olunca sürücü
        // zaten handle_timeout çağırır).
        let ready = self.can_send();
        if ready {
            t.push(self.last_ping_ms + u64::from(self.params.heartbeat_ms));
            t.extend(self.arq_tx.next_timeout());
            if self.current.probing {
                t.push(self.current.next_probe_ms);
            }
        }
        for st in [Some(&self.current), self.next.as_ref()]
            .into_iter()
            .flatten()
        {
            if st.wants_path_probe() {
                t.push(st.next_path_probe_ms);
            }
        }
        let silence = self.silence_ms();
        if let (Some(end), false) = (self.suspect_until, self.silent) {
            t.push(end);
        }
        if !self.silent {
            t.push(self.last_recv_ms + silence);
        } else if self.current.active_level == 0 {
            // Yeni adım: sessizlik sürüyorsa hemen acil duruma geç.
            t.push(self.last_recv_ms + silence);
        } else if self.current.active_level < MAX_LAN_EMERGENCY_LEVEL {
            t.push(self.current.emergency_since + silence);
        }
        if let (true, false, false, Some(since)) = (
            self.signal,
            self.relay,
            self.relay_requested,
            self.wan_since,
        ) {
            if self.silent && self.params.mode != Mode::Tcp {
                t.push(since + 2 * silence);
            }
        }
        if self.signal && self.silent && self.wan_signaled_step != Some(self.current.step) {
            t.push(self.last_recv_ms + silence);
        }
        t.extend(self.previous.as_ref().map(|(_, at)| *at));
        t.extend(self.negotiation.map(|n| n.deadline()));
        if self.arq_tx.has_pending() && ready {
            t.push(0);
        }
        t.into_iter().min()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn status(&self, now_ms: u64) -> Status {
        Status {
            step: self.current.step,
            transport: self.current.transport,
            local_port: self.current.local_port,
            peer_addr: self.current.peer_addr,
            srtt_ms: self.arq_tx.rtt().srtt_ms(),
            clock_offset_ms: self.clock_offset_ms,
            clock_adjusted_ms: self.clock_adjusted_ms,
            clock_reference: self.local == PeerIndex::A,
            last_recv_ago_ms: now_ms.saturating_sub(self.last_recv_ms),
            unacked: !self.arq_tx.is_idle(),
            peer_stats: self.peer_stats,
            net_state: self.monitor.state(self.arq_tx.rtt().srtt_ms()),
            emergency_level: self.current.active_level,
            mode: self.params.mode,
            port_range: self.params.port_range,
            pending_config_step: self.pending_config.map(|p| p.effective_step),
            key_epoch: self.key_epoch,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SessionParams;
    use std::net::Ipv4Addr;

    const A_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    const B_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

    fn params() -> SessionParams {
        SessionParams {
            interval_ms: 2_000,
            heartbeat_ms: 500,
            start_delay_ms: 500,
            mode: Mode::Udp,
            ..SessionParams::desktop()
        }
    }

    /// Benzetimde bağlanılacak port: adaylardan kullanımda olmayan ilki (OS gibi); hiçbiri
    /// boş değilse `None` (gerçek sürücüdeki gibi bağlama başarısız).
    fn free_port(socks: &[(PathId, u16)], candidates: &[u16; 4]) -> Option<u16> {
        candidates
            .iter()
            .copied()
            .find(|c| !socks.iter().any(|(_, p)| *p == *c))
    }

    /// İki oturumu bellek içi bir "ağ" ile birbirine bağlayan simülasyon.
    struct Net {
        a: Session,
        b: Session,
        now: u64,
        /// (varış anı, alıcı A mı, adım, kaynak, paket)
        wire: Vec<(u64, bool, u64, SocketAddr, Vec<u8>)>,
        /// Her tarafın açık yolları: (yol, port)
        a_socks: Vec<(PathId, u16)>,
        b_socks: Vec<(PathId, u16)>,
        /// Bu hedef portlara giden paketler düşer (güvenlik duvarı benzetimi).
        blocked: Vec<u16>,
        /// (A mı, adım, seviye, biz mi başlattık)
        emergencies: Vec<(bool, u64, u8, bool)>,
        /// A'nın kendi başlattığı ilk acil durumun anı.
        a_emergency_at: Option<u64>,
        configs: Vec<(bool, ConfigEvent)>,
        /// (A mı, adım, epoch)
        rekeys: Vec<(bool, u64, u32)>,
        /// B'den A'ya giden her şey düşer.
        drop_to_a: bool,
        /// B'nin saati: gerçek zaman + kayma + ppm hızında sapma.
        b_offset: i64,
        b_ppm: i64,
        /// (A mı, adım, adımın başladığı gerçek an)
        step_times: Vec<(bool, u64, u64)>,
        a_msgs: Vec<Vec<u8>>,
        b_msgs: Vec<Vec<u8>>,
        a_steps: Vec<u64>,
        closed: Vec<(bool, CloseReason)>,
        controls: Vec<(bool, ControlMsg)>,
        drop_all: bool,
        /// Tek yön gecikme (ms).
        delay: u64,
        /// (A mı, adım, taşıma)
        transports: Vec<(bool, u64, Transport)>,
        /// Port çakışması yüzünden ilk aday dışındaki porta (ya da hiç) bağlanılan yollar.
        bind_fallbacks: usize,
    }

    impl Net {
        fn new() -> Self {
            Self::with(params(), false, 5)
        }

        fn with(p: SessionParams, tcp_allowed: bool, delay: u64) -> Self {
            let secret = SessionSecret::from_bytes([42; 32]);
            let mut a = Session::new(&secret, PeerIndex::A, p, B_IP, 500, 0);
            let mut b = Session::new(&secret, PeerIndex::B, p, A_IP, 500, 0);
            a.set_tcp_allowed(tcp_allowed);
            b.set_tcp_allowed(tcp_allowed);
            let mut n = Self {
                a,
                b,
                now: 0,
                wire: Vec::new(),
                a_socks: Vec::new(),
                b_socks: Vec::new(),
                a_msgs: Vec::new(),
                b_msgs: Vec::new(),
                a_steps: Vec::new(),
                closed: Vec::new(),
                controls: Vec::new(),
                drop_all: false,
                delay,
                transports: Vec::new(),
                blocked: Vec::new(),
                a_emergency_at: None,
                emergencies: Vec::new(),
                configs: Vec::new(),
                rekeys: Vec::new(),
                drop_to_a: false,
                b_offset: 0,
                b_ppm: 0,
                step_times: Vec::new(),
                bind_fallbacks: 0,
            };
            n.pump();
            n
        }

        fn pump(&mut self) {
            for is_a in [true, false] {
                loop {
                    let s = if is_a { &mut self.a } else { &mut self.b };
                    let Some(out) = s.poll_output() else { break };
                    let socks = if is_a {
                        &mut self.a_socks
                    } else {
                        &mut self.b_socks
                    };
                    match out {
                        Output::Bind {
                            path, candidates, ..
                        } => {
                            // İşletim sistemi gibi: kullanımdaki port bağlanamaz, sıradaki aday
                            // denenir (gerçek sürücü de böyle; karşı taraf portu paketin kaynak
                            // adresinden öğrenir). Önceden hep ilk aday alınıyordu: nadiren bir
                            // önceki adımın açık portuyla çakışıp paket yanlış sokete gidiyordu (#66).
                            // Aynı yol yeniden bağlanıyorsa eski soketi kapanır.
                            socks.retain(|(p, _)| *p != path);
                            let s = if is_a { &mut self.a } else { &mut self.b };
                            match free_port(socks, &candidates) {
                                Some(port) => {
                                    if port != candidates[0] {
                                        self.bind_fallbacks += 1;
                                    }
                                    socks.push((path, port));
                                    s.on_bound(path, port);
                                }
                                None => {
                                    self.bind_fallbacks += 1;
                                    s.on_bind_failed(path);
                                }
                            }
                        }
                        Output::CloseSocket { step } => socks.retain(|(p, _)| p.step != step),
                        Output::Transmit { path, to, packet } => {
                            let from_ip = if is_a { A_IP } else { B_IP };
                            let from_port = socks.iter().find(|(p, _)| *p == path).unwrap().1;
                            let to_a_dropped = self.drop_to_a && !is_a;
                            if !self.drop_all && !to_a_dropped && !self.blocked.contains(&to.port())
                            {
                                // Alıcı, hedef portu dinleyen soketin adımına teslim eder.
                                self.wire.push((
                                    self.now + self.delay,
                                    !is_a,
                                    u64::from(to.port()),
                                    SocketAddr::new(from_ip, from_port),
                                    packet,
                                ));
                            }
                        }
                        Output::Message { data, .. } => {
                            if is_a {
                                self.a_msgs.push(data)
                            } else {
                                self.b_msgs.push(data)
                            }
                        }
                        Output::StepStarted {
                            step, transport, ..
                        } => {
                            self.step_times.push((is_a, step, self.now));
                            self.transports.push((is_a, step, transport));
                            if is_a {
                                self.a_steps.push(step)
                            }
                        }
                        Output::PeerSilent(_) => {}
                        Output::Emergency {
                            step,
                            level,
                            initiated_by_us,
                        } => {
                            if is_a && initiated_by_us && self.a_emergency_at.is_none() {
                                self.a_emergency_at = Some(self.now);
                            }
                            self.emergencies.push((is_a, step, level, initiated_by_us))
                        }
                        Output::Closed(r) => self.closed.push((is_a, r)),
                        Output::Control(m) => self.controls.push((is_a, m)),
                        Output::Config(e) => self.configs.push((is_a, e)),
                        Output::Rekeyed { step, epoch } => self.rekeys.push((is_a, step, epoch)),
                        Output::LocalCandidates { .. }
                        | Output::Signal(_)
                        | Output::RefreshCandidates { .. }
                        | Output::NeedRelay => {}
                    }
                }
            }
        }

        /// B'nin yerel saati (gerçek zaman `now`'a karşılık).
        fn b_time(&self, now: u64) -> u64 {
            (now as i64 + self.b_offset + now as i64 * self.b_ppm / 1_000_000).max(0) as u64
        }

        /// Bir adımın belirli yuvasındaki iki tarafın portları.
        fn ports(&self, step: u64, slot: Slot) -> Vec<u16> {
            self.a_socks
                .iter()
                .chain(self.b_socks.iter())
                .filter(|(p, _)| p.step == step && p.slot == slot)
                .map(|(_, port)| *port)
                .collect()
        }

        fn run_until(&mut self, end: u64) {
            while self.now < end {
                self.now += 5;
                let now = self.now;
                let (due, rest): (Vec<_>, Vec<_>) =
                    self.wire.drain(..).partition(|(t, ..)| *t <= now);
                self.wire = rest;
                for (_, to_a, port, from, packet) in due {
                    let socks = if to_a { &self.a_socks } else { &self.b_socks };
                    // Port'u dinleyen soket yoksa paket kaybolur.
                    if let Some((path, _)) = socks.iter().find(|(_, p)| u64::from(*p) == port) {
                        let path = *path;
                        if to_a {
                            self.a.handle_packet(path, from, &packet, now);
                        } else {
                            let bt = self.b_time(now);
                            self.b.handle_packet(path, from, &packet, bt);
                        }
                    }
                }
                if self.a.poll_timeout().is_some_and(|t| t <= now) {
                    self.a.handle_timeout(now);
                }
                let bt = self.b_time(now);
                if self.b.poll_timeout().is_some_and(|t| t <= bt) {
                    self.b.handle_timeout(bt);
                }
                self.pump();
            }
        }
    }

    #[test]
    fn messages_flow_across_hops() {
        let mut n = Net::new();
        n.run_until(600);
        n.a.send_message(CHANNEL_CHAT, b"merhaba", n.now).unwrap();
        n.pump();
        n.run_until(1_000);
        assert_eq!(n.b_msgs, vec![b"merhaba".to_vec()]);

        // Birkaç hop sonra iki yönde de çalışıyor.
        n.run_until(7_000);
        assert!(n.a_steps.len() >= 3, "adımlar: {:?}", n.a_steps);
        n.b.send_message(CHANNEL_CHAT, b"selam", n.now).unwrap();
        n.pump();
        n.run_until(7_500);
        assert_eq!(n.a_msgs, vec![b"selam".to_vec()]);
        assert!(n.closed.is_empty());
        // Sağlıklı oturumda acil durum yok.
        assert!(n.emergencies.is_empty(), "{:?}", n.emergencies);
        // Aynı anda en fazla üç soket açık: önceki (G süresince), mevcut, sonraki (L önceden).
        let mut steps: Vec<u64> = n.a_socks.iter().map(|(p, _)| p.step).collect();
        steps.dedup();
        assert!(steps.len() <= 3, "{:?}", n.a_socks);
    }

    #[test]
    fn message_sent_right_before_hop_survives() {
        let mut n = Net::new();
        // Adım 1, 2500 ms'de başlıyor; tam sınırdan hemen önce gönder.
        n.run_until(2_495);
        n.a.send_message(CHANNEL_CHAT, b"sinirda", n.now).unwrap();
        n.pump();
        n.run_until(3_500);
        assert_eq!(n.b_msgs, vec![b"sinirda".to_vec()]);
    }

    #[test]
    fn ports_change_every_step() {
        let mut n = Net::new();
        let mut seen = Vec::new();
        for end in [1_000, 3_000, 5_000, 7_000] {
            n.run_until(end);
            seen.push(n.a.status(n.now).local_port.unwrap());
        }
        seen.dedup();
        assert!(seen.len() >= 3, "portlar: {seen:?}");
    }

    #[test]
    fn silence_and_idle_timeout() {
        let mut n = Net::new();
        n.run_until(1_000);
        n.drop_all = true;
        n.run_until(1_000 + 3 * 500 + 100);
        n.run_until(1_000 + MIN_IDLE_TIMEOUT_MS + 100);
        assert!(n.closed.contains(&(true, CloseReason::IdleTimeout)));
    }

    /// Faz 4.2: ağ değişikliği bildirilince yol ölmüşse acil durum 1,5 heartbeat'te başlar
    /// (bildirilmezse 3 heartbeat); yol sağlamsa hiçbir şey olmaz.
    #[test]
    fn network_change_speeds_up_emergency() {
        let first_emergency = |notify: bool| {
            let mut n = Net::new();
            n.run_until(2_000);
            let t0 = n.now;
            n.drop_all = true;
            if notify {
                n.a.network_changed(t0);
            }
            n.run_until(t0 + 3_000);
            (
                n.a_emergency_at.expect("acil durum yok") - t0,
                n.a.suspect_until,
            )
        };
        let (slow, _) = first_emergency(false);
        let (fast, _) = first_emergency(true);
        println!("acil durum: bildirimsiz {slow} ms, ağ değişikliği bildirilince {fast} ms");
        // Son alımdan itibaren: 3 × 500 ms ile 1,5 × 500 ms (ping aralığı kadar pay).
        assert!(slow >= 1_000, "{slow}");
        assert!(fast <= 900 && fast + 500 <= slow, "{fast} / {slow}");

        // Yol sağlamken bildirim: acil durum yok, şüphe kendiliğinden kapanır.
        let mut n = Net::new();
        n.run_until(2_000);
        n.a.network_changed(n.now);
        n.run_until(6_000);
        assert!(n.emergencies.is_empty(), "{:?}", n.emergencies);
        assert!(n.a.suspect_until.is_none());
        assert!(n.closed.is_empty());
    }

    #[test]
    fn close_reaches_peer() {
        let mut n = Net::new();
        n.run_until(1_000);
        n.a.close(n.now);
        n.pump();
        n.run_until(1_100);
        assert!(n.closed.contains(&(true, CloseReason::Local)));
        assert!(n.closed.contains(&(false, CloseReason::Remote)));
    }

    #[test]
    fn path_stats_exchanged_every_step() {
        let mut n = Net::new();
        n.run_until(1_000);
        n.a.send_message(CHANNEL_CHAT, b"olcum icin", n.now)
            .unwrap();
        n.pump();
        n.run_until(5_000);
        let a =
            n.a.status(n.now)
                .peer_stats
                .expect("A, B'nin ölçümünü almadı");
        let b =
            n.b.status(n.now)
                .peer_stats
                .expect("B, A'nın ölçümünü almadı");
        // 5000 ms'de adım 2; son biten adım 1.
        assert_eq!((a.step, b.step), (1, 1));
        assert_eq!(a.loss_permille, 0);
        // Mesajlar sohbet kanalına sızmadı.
        assert!(n.a_msgs.is_empty());
        assert_eq!(n.b_msgs, vec![b"olcum icin".to_vec()]);
    }

    #[test]
    fn other_control_messages_surface_as_output() {
        let mut n = Net::new();
        n.run_until(600);
        // EMERGENCY (sinyal kanalı mesajı, WAN) LAN oturumunda işlenmez, dışarı verilir.
        let msg = ControlMsg::Emergency {
            step: 0,
            level: 1,
            candidates: vec![],
        };
        n.a.send_control(&msg, n.now).unwrap();
        n.pump();
        n.run_until(800);
        assert_eq!(n.controls, vec![(false, msg)]);
    }

    #[test]
    fn unknown_control_type_ignored_but_malformed_closes() {
        let mut n = Net::new();
        n.run_until(600);
        n.a.send_message(CHANNEL_CONTROL, &[0x7f, 1, 2, 3], n.now)
            .unwrap();
        n.pump();
        n.run_until(800);
        assert!(n.closed.is_empty());

        // Bilinen tip ama bozuk (kesik PATH_STATS) → protokol hatası.
        n.a.send_message(CHANNEL_CONTROL, &[0x02, 0, 0], n.now)
            .unwrap();
        n.pump();
        n.run_until(1_000);
        assert!(n.closed.contains(&(false, CloseReason::ProtocolError)));
    }

    /// TCP modunda her adımda tam olarak bir taraf dinler, diğeri onun portlarına bağlanır.
    #[test]
    fn tcp_roles_follow_step_leader() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let tcp = SessionParams {
            mode: Mode::Tcp,
            ..params()
        };
        let mut a = Session::new(&secret, PeerIndex::A, tcp, B_IP, 500, 0);
        let mut b = Session::new(&secret, PeerIndex::B, tcp, A_IP, 500, 0);
        let mut binds: Vec<(bool, u64, [u16; 4], PathKind)> = Vec::new();
        for now in (0..12_000).step_by(50) {
            for (is_a, s) in [(true, &mut a), (false, &mut b)] {
                s.handle_timeout(now);
                while let Some(o) = s.poll_output() {
                    if let Output::Bind {
                        path,
                        candidates,
                        kind,
                    } = o
                    {
                        s.on_bound(path, candidates[0]);
                        if path.slot == Slot::Main {
                            binds.push((is_a, path.step, candidates, kind));
                        }
                    }
                }
            }
        }
        let mut leaders = Vec::new();
        for step in 0..5u64 {
            let a_bind = binds.iter().find(|x| x.0 && x.1 == step).unwrap();
            let b_bind = binds.iter().find(|x| !x.0 && x.1 == step).unwrap();
            let (listener, dialer) = match (a_bind.3, b_bind.3) {
                (PathKind::TcpListen, PathKind::TcpConnect { .. }) => (a_bind, b_bind),
                (PathKind::TcpConnect { .. }, PathKind::TcpListen) => (b_bind, a_bind),
                other => panic!("adım {step}: beklenmeyen roller {other:?}"),
            };
            let PathKind::TcpConnect { peers } = dialer.3 else {
                unreachable!()
            };
            // Bağlanan, dinleyenin aday portlarını ve IP'sini hedefliyor.
            let listener_ip = if listener.0 { A_IP } else { B_IP };
            for (peer, cand) in peers.iter().zip(listener.2) {
                assert_eq!(*peer, SocketAddr::new(listener_ip, cand));
            }
            leaders.push(listener.0);
        }
        // Lider PRF'ten geldiği için dinleyen taraf sabit değil, adımdan adıma değişiyor.
        assert!(
            leaders.contains(&true) && leaders.contains(&false),
            "{leaders:?}"
        );
        assert_eq!(a.status(0).transport, Transport::Tcp);
    }

    /// Yol uzun süre hazır olmazsa (ör. TCP bağlantısı gecikir) zamanlayıcı geçmişte
    /// kalıp boş döngüye girmemeli, kuyruk şişmemeli; yol hazır olunca normal gönderim.
    #[test]
    fn unready_path_does_not_spin_or_queue_pings() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        let mut step0 = None;
        while let Some(o) = a.poll_output() {
            if let Output::Bind {
                path: step,
                candidates,
                ..
            } = o
            {
                if step.slot == Slot::Main {
                    step0 = Some((step, candidates[0]));
                }
            }
        }
        a.send_message(CHANNEL_CHAT, b"bekleyen", 0).unwrap();
        // 1,5 sn boyunca sık sık uyandır; yol hiç hazır olmasın.
        for now in (0..1_500).step_by(10) {
            a.handle_timeout(now);
            let next = a.poll_timeout().unwrap();
            assert!(next > now, "boş döngü: now={now}, timeout={next}");
            while a.poll_output().is_some() {}
        }
        assert!(
            a.pending_control.len() <= 1,
            "{:?}",
            a.pending_control.len()
        );

        // Yol hazır: bekleyen mesaj ve tek bir heartbeat gider.
        let (step, port) = step0.unwrap();
        a.on_bound(step, port);
        a.handle_timeout(1_500);
        let sent = std::iter::from_fn(|| a.poll_output())
            .filter(|o| matches!(o, Output::Transmit { .. }))
            .count();
        assert!(sent >= 1);
        assert!(a.pending_control.is_empty());
    }

    /// Yeni adımın yolu sınırda hazır değilse gönderim önceki yoldan sürer (geç hop).
    #[test]
    fn late_hop_keeps_sending_on_previous_path() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        let mut bound_steps = Vec::new();
        let mut drain = |a: &mut Session, bind: bool| {
            let mut tx_steps = Vec::new();
            while let Some(o) = a.poll_output() {
                match o {
                    Output::Bind {
                        path: step,
                        candidates,
                        ..
                    } if bind => {
                        a.on_bound(step, candidates[0]);
                        if step.slot == Slot::Main {
                            bound_steps.push(step.step);
                        }
                    }
                    Output::Transmit { path, .. } => tx_steps.push(path.step),
                    _ => {}
                }
            }
            tx_steps
        };
        // Adım 0 hazır.
        drain(&mut a, true);
        // Adım 1'in yolu hazırlanıyor ama hiç hazır olmuyor.
        a.handle_timeout(1_000);
        drain(&mut a, false);
        a.handle_timeout(2_600); // adım 1 başladı (500 + 2000)
        drain(&mut a, false);
        a.send_message(CHANNEL_CHAT, b"gec hop", 2_610).unwrap();
        let tx = drain(&mut a, false);
        assert_eq!(a.status(2_610).step, 1);
        assert_eq!(tx, vec![0], "önceki adımın yolundan gönderilmeli");
        // Kapanış da önceki yoldan gider.
        a.close(2_620);
        assert!(drain(&mut a, false).contains(&0));
        assert_eq!(bound_steps, vec![0]);
    }

    #[test]
    fn close_is_sent_on_every_ready_path() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        let mut tx = Vec::new();
        for now in [0, 1_000, 2_600, 2_650] {
            a.handle_timeout(now);
            while let Some(o) = a.poll_output() {
                if let Output::Bind {
                    path: step,
                    candidates,
                    ..
                } = o
                {
                    a.on_bound(step, candidates[0]);
                }
            }
        }
        // Adım 1 başladı; adım 0 (önceki) ve adım 2 (sonraki) de hazır.
        a.close(2_700);
        while let Some(o) = a.poll_output() {
            if let Output::Transmit { path, .. } = o {
                tx.push(path.step);
            }
        }
        tx.sort_unstable();
        tx.dedup();
        assert_eq!(tx, vec![0, 1, 2]);
    }

    #[test]
    fn lost_path_falls_back_to_previous() {
        let secret = SessionSecret::from_bytes([42; 32]);
        // Uzun heartbeat: tek taraflı testte sessizlik (acil durum) devreye girmesin.
        let quiet = SessionParams {
            heartbeat_ms: 5_000,
            ..params()
        };
        let mut a = Session::new(&secret, PeerIndex::A, quiet, B_IP, 500, 0);
        for now in [0, 1_000, 2_600] {
            a.handle_timeout(now);
            while let Some(o) = a.poll_output() {
                if let Output::Bind {
                    path: step,
                    candidates,
                    ..
                } = o
                {
                    a.on_bound(step, candidates[0]);
                }
            }
        }
        assert_eq!(a.status(2_600).step, 1);
        a.on_path_lost(PathId::main(1));
        a.send_message(CHANNEL_CHAT, b"yedek yol", 2_610).unwrap();
        let steps: Vec<u64> = std::iter::from_fn(|| a.poll_output())
            .filter_map(|o| match o {
                Output::Transmit { path, .. } => Some(path.step),
                _ => None,
            })
            .collect();
        assert_eq!(steps, vec![0]);
    }

    fn auto_params() -> SessionParams {
        SessionParams {
            mode: Mode::Auto,
            ..params()
        }
    }

    fn side(n: &Net, a: bool) -> Vec<(u64, Transport)> {
        n.transports
            .iter()
            .filter(|t| t.0 == a)
            .map(|t| (t.1, t.2))
            .collect()
    }

    /// AUTO: her adımda iki taraf aynı taşımayı kullanır; hem TCP hem UDP adımları olur.
    #[test]
    fn auto_both_sides_agree_every_step() {
        let mut n = Net::with(auto_params(), true, 5);
        for i in 0..14u64 {
            n.run_until(1_000 + i * 2_000);
            n.a.send_message(CHANNEL_CHAT, format!("m{i}").as_bytes(), n.now)
                .unwrap();
            n.pump();
        }
        n.run_until(30_000);
        let (a, b) = (side(&n, true), side(&n, false));
        assert!(a.len() >= 12, "{a:?}");
        assert_eq!(a, b, "taraflar farklı taşıma seçti");
        assert!(a.iter().any(|(_, t)| *t == Transport::Tcp), "{a:?}");
        assert!(a.iter().any(|(_, t)| *t == Transport::Udp), "{a:?}");
        assert_eq!(n.b_msgs.len(), 14);
        assert!(n.closed.is_empty());
    }

    /// İletişim yokken müzakere süre aşımına uğrar: iki taraf da UDP'ye düşer.
    #[test]
    fn auto_timeout_falls_back_to_udp_on_both_sides() {
        let mut n = Net::with(auto_params(), true, 5);
        // Adım 1'in müzakeresi 500 ms'de başlar; ondan önce bağlantıyı kes.
        n.run_until(300);
        n.drop_all = true;
        n.run_until(12_000);
        let (a, b) = (side(&n, true), side(&n, false));
        assert!(a.len() >= 4);
        assert_eq!(a, b);
        assert!(a.iter().all(|(_, t)| *t == Transport::Udp), "{a:?}");
    }

    #[test]
    fn auto_without_tcp_support_is_always_udp() {
        let mut n = Net::with(auto_params(), false, 5);
        n.run_until(20_000);
        let a = side(&n, true);
        assert!(a.len() >= 8);
        assert!(a.iter().all(|(_, t)| *t == Transport::Udp), "{a:?}");
        assert_eq!(a, side(&n, false));
    }

    /// Yüksek gecikme (RTT ~300 ms) tıkanıklık sayılır; kararlar yine de iki tarafta aynı.
    #[test]
    fn auto_detects_congestion_from_rtt() {
        let mut n = Net::with(auto_params(), true, 150);
        for i in 0..8u64 {
            n.run_until(1_000 + i * 2_000);
            n.a.send_message(CHANNEL_CHAT, b"x", n.now).unwrap();
            n.b.send_message(CHANNEL_CHAT, b"y", n.now).unwrap();
            n.pump();
        }
        n.run_until(18_000);
        assert_eq!(n.a.status(n.now).net_state, NetState::Congested);
        assert_eq!(n.b.status(n.now).net_state, NetState::Congested);
        assert_eq!(side(&n, true), side(&n, false));
    }

    /// Adım 2'nin ana portları iki yönde engellenir: iki taraf acil yola geçer, mesaj
    /// aynı adım içinde ulaşır, sonraki adım normal başlar.
    #[test]
    fn emergency_recovers_two_way_block() {
        let mut n = Net::new();
        // Adım 2: 4500–6500 ms; yolları 2500'de hazırlanır.
        n.run_until(3_000);
        let blocked = n.ports(2, Slot::Main);
        assert_eq!(blocked.len(), 2);
        n.blocked = blocked;
        n.run_until(4_600);
        n.a.send_message(CHANNEL_CHAT, b"engele ragmen", n.now)
            .unwrap();
        n.pump();
        n.run_until(6_400);
        assert_eq!(n.b_msgs, vec![b"engele ragmen".to_vec()]);
        assert_eq!(n.a.status(n.now).emergency_level, 1);
        assert_eq!(n.b.status(n.now).emergency_level, 1);
        assert!(n.emergencies.iter().any(|e| e.0 && e.1 == 2 && e.2 == 1));
        assert!(n.emergencies.iter().any(|e| !e.0 && e.1 == 2 && e.2 == 1));
        // Adım 3 normal yolla başlar.
        n.run_until(7_000);
        assert_eq!(n.a.status(n.now).step, 3);
        assert_eq!(n.a.status(n.now).emergency_level, 0);
        n.b.send_message(CHANNEL_CHAT, b"normal", n.now).unwrap();
        n.pump();
        n.run_until(7_300);
        assert_eq!(n.a_msgs, vec![b"normal".to_vec()]);
        assert!(n.closed.is_empty());
        // Kapanış (CLOSE önceki adımın acil yolundan da gider) yeni bir acil geçiş
        // olarak yorumlanmamalı.
        let before = n.emergencies.len();
        n.a.close(n.now);
        n.pump();
        n.run_until(7_500);
        assert!(n.closed.contains(&(false, CloseReason::Remote)));
        assert_eq!(n.emergencies.len(), before, "{:?}", n.emergencies);
    }

    /// Sadece A → B yönü engelli: B sessizliği fark edip acil duruma geçer, A bunu
    /// acil yoldan gelen paketle **benimser** (v1'deki tek taraflı geçiş sorunu yok).
    #[test]
    fn emergency_one_way_block_is_adopted_by_peer() {
        let mut n = Net::new();
        n.run_until(3_000);
        let b_main = n
            .b_socks
            .iter()
            .find(|(p, _)| p.step == 2 && p.slot == Slot::Main)
            .unwrap()
            .1;
        n.blocked = vec![b_main];
        n.run_until(4_600);
        n.a.send_message(CHANNEL_CHAT, b"tek yon", n.now).unwrap();
        n.pump();
        n.run_until(6_400);
        assert_eq!(n.b_msgs, vec![b"tek yon".to_vec()]);
        // B başlattı, A benimsedi.
        assert!(
            n.emergencies.contains(&(false, 2, 1, true)),
            "{:?}",
            n.emergencies
        );
        assert!(
            n.emergencies.contains(&(true, 2, 1, false)),
            "{:?}",
            n.emergencies
        );
    }

    /// Ana yol ve seviye 1 acil portları da engelli: sessizlik sürünce seviye 2.
    #[test]
    fn emergency_escalates_to_level_two() {
        let p = SessionParams {
            interval_ms: 8_000,
            ..params()
        };
        let mut n = Net::with(p, false, 5);
        // Adım 1: 8500–16500 ms; yolları 6500'de hazırlanır.
        n.run_until(7_000);
        let mut blocked = n.ports(1, Slot::Main);
        blocked.extend(n.ports(1, Slot::Emergency(1)));
        assert_eq!(blocked.len(), 4);
        n.blocked = blocked;
        n.run_until(8_600);
        n.a.send_message(CHANNEL_CHAT, b"seviye iki", n.now)
            .unwrap();
        n.pump();
        n.run_until(14_000);
        assert_eq!(n.b_msgs, vec![b"seviye iki".to_vec()]);
        assert_eq!(n.a.status(n.now).emergency_level, 2);
        assert_eq!(n.b.status(n.now).emergency_level, 2);
        assert!(n.closed.is_empty());
    }

    fn applied(n: &Net, a: bool) -> Vec<(u32, u64)> {
        n.configs
            .iter()
            .filter(|c| c.0 == a)
            .filter_map(|c| match c.1 {
                ConfigEvent::Applied { id, step, .. } => Some((id, step)),
                _ => None,
            })
            .collect()
    }

    fn starts(n: &Net, a: bool) -> Vec<(u64, u64)> {
        n.step_times
            .iter()
            .filter(|t| t.0 == a)
            .map(|t| (t.1, t.2))
            .collect()
    }

    /// Aralık değişikliği (Faz 4.7): etkin adımın başlangıcı aynı kalır, sonraki adımlar
    /// yeni aralıkla ilerler; iki taraf aynı anlarda adım değiştirir. Sonra karşı taraf
    /// başka bir değer önerir: son değiştiren kazanır.
    #[test]
    fn config_interval_change_last_writer_wins() {
        let mut n = Net::new();
        n.run_until(1_000);
        let (id, eff) =
            n.a.propose_config(
                ConfigChanges {
                    interval_ms: Some(5_000),
                    ..ConfigChanges::default()
                },
                n.now,
            )
            .unwrap();
        assert_eq!(eff, 3);
        // Adım 3 eski takvimle 500 + 3·2000 = 6500'de başlar; sonrası 5 sn arayla.
        n.run_until(17_000);
        assert_eq!(applied(&n, true), vec![(id, 3)]);
        assert_eq!(applied(&n, false), vec![(id, 3)]);
        for a in [true, false] {
            let st = starts(&n, a);
            let at = |step| st.iter().find(|s| s.0 == step).map(|s| s.1).unwrap();
            assert!((6_500..6_600).contains(&at(3)), "{a} {st:?}");
            assert!((11_500..11_600).contains(&at(4)), "{a} {st:?}");
            assert!((16_500..16_600).contains(&at(5)), "{a} {st:?}");
        }
        for s in [&n.a, &n.b] {
            assert_eq!(s.params.interval_ms, 5_000);
        }

        // B 3 sn'ye çeker (adım 5'te): 5 + 3 = adım 8, başlangıcı 16500 + 3·5000 = 31500.
        let (bid, beff) =
            n.b.propose_config(
                ConfigChanges {
                    interval_ms: Some(3_000),
                    ..ConfigChanges::default()
                },
                n.now,
            )
            .unwrap();
        assert_eq!(beff, 8);
        n.run_until(38_000);
        assert_eq!(applied(&n, false).last(), Some(&(bid, 8)));
        for a in [true, false] {
            let st = starts(&n, a);
            let at = |step| st.iter().find(|s| s.0 == step).map(|s| s.1).unwrap();
            assert!((31_500..31_600).contains(&at(8)), "{a} {st:?}");
            assert!((34_500..34_600).contains(&at(9)), "{a} {st:?}");
            assert!((37_500..37_600).contains(&at(10)), "{a} {st:?}");
        }
        for s in [&n.a, &n.b] {
            assert_eq!(s.params.interval_ms, 3_000);
            assert_eq!(s.step_at(n.now), 10);
            // Değişiklik öncesi adımların takvimi de tutarlı.
            assert_eq!(s.start_of(3) - s.epoch_ms, 6_000);
            assert_eq!(s.step_at(s.epoch_ms + 6_000 + 4_999), 3);
        }
        n.a.send_message(CHANNEL_CHAT, b"yeni aralik", n.now)
            .unwrap();
        n.pump();
        n.run_until(38_300);
        assert_eq!(n.b_msgs, vec![b"yeni aralik".to_vec()]);
        assert!(n.emergencies.is_empty());
        assert!(n.closed.is_empty());
    }

    /// Sınır dışı aralık önerilmez.
    #[test]
    fn config_interval_out_of_limits_is_refused() {
        let mut n = Net::new();
        n.run_until(1_000);
        let bad = |ms| ConfigChanges {
            interval_ms: Some(ms),
            ..ConfigChanges::default()
        };
        assert_eq!(
            n.a.propose_config(bad(1_000), n.now),
            Err(ProposeError::BadInterval)
        );
        assert_eq!(
            n.a.propose_config(bad(4_000_000), n.now),
            Err(ProposeError::BadInterval)
        );
    }

    /// Port aralığı değişikliği iki tarafta aynı adımda uygulanır; sonra portlar yeni
    /// aralıkta ve trafik akmaya devam eder.
    #[test]
    fn config_port_range_change_applies_on_both_sides() {
        let mut n = Net::new();
        n.run_until(1_000);
        let range = crate::schedule::PortRange::new(40_000, 40_999).unwrap();
        let (id, eff) =
            n.a.propose_config(
                ConfigChanges {
                    mode: None,
                    port_range: Some(range),
                    ..ConfigChanges::default()
                },
                n.now,
            )
            .unwrap();
        assert_eq!(eff, 3);
        assert_eq!(id % 2, 0); // A'nın kimlikleri çift
        n.pump();
        n.run_until(1_200);
        assert!(n.configs.contains(&(
            true,
            ConfigEvent::Accepted {
                id,
                effective_step: 3
            }
        )));
        assert!(matches!(
            n.configs.iter().find(|c| !c.0).unwrap().1,
            ConfigEvent::PeerProposed {
                effective_step: 3,
                ..
            }
        ));
        n.run_until(7_000);
        assert_eq!(applied(&n, true), vec![(id, 3)]);
        assert_eq!(applied(&n, false), vec![(id, 3)]);
        for s in [&n.a, &n.b] {
            let st = s.status(n.now);
            assert_eq!(st.step, 3);
            assert_eq!(st.port_range, range);
            assert!((40_000..=40_999).contains(&st.local_port.unwrap()));
            assert_eq!(st.pending_config_step, None);
        }
        n.a.send_message(CHANNEL_CHAT, b"yeni aralik", n.now)
            .unwrap();
        n.pump();
        n.run_until(7_300);
        assert_eq!(n.b_msgs, vec![b"yeni aralik".to_vec()]);
        assert!(n.emergencies.is_empty());
    }

    #[test]
    fn config_mode_change_to_tcp() {
        let mut n = Net::with(params(), true, 5);
        n.run_until(1_000);
        n.b.propose_config(
            ConfigChanges {
                mode: Some(Mode::Tcp),
                port_range: None,
                ..ConfigChanges::default()
            },
            n.now,
        )
        .unwrap();
        n.pump();
        n.run_until(9_000);
        let a = side(&n, true);
        assert_eq!(a, side(&n, false));
        assert!(a
            .iter()
            .filter(|(s, _)| *s < 3)
            .all(|(_, t)| *t == Transport::Udp));
        assert!(a
            .iter()
            .filter(|(s, _)| *s >= 3)
            .all(|(_, t)| *t == Transport::Tcp));
        assert_eq!(n.a.status(n.now).mode, Mode::Tcp);
    }

    #[test]
    fn config_rejections() {
        // Karşı taraf TCP desteklemiyor.
        let mut n = Net::new();
        n.a.set_tcp_allowed(true);
        n.run_until(1_000);
        let (id, _) =
            n.a.propose_config(
                ConfigChanges {
                    mode: Some(Mode::Tcp),
                    port_range: None,
                    ..ConfigChanges::default()
                },
                n.now,
            )
            .unwrap();
        n.pump();
        n.run_until(8_000);
        assert!(n.configs.contains(&(
            true,
            ConfigEvent::Rejected {
                id,
                reason: RejectReason::Unsupported
            }
        )));
        assert!(applied(&n, true).is_empty() && applied(&n, false).is_empty());
        assert_eq!(n.a.status(n.now).mode, Mode::Udp);

        // Bekleyen öneri varken ikincisi yapılamaz; boş öneri yapılamaz.
        let mut n = Net::new();
        n.run_until(1_000);
        let range = ConfigChanges {
            mode: None,
            port_range: Some(crate::schedule::PortRange::new(30_000, 31_000).unwrap()),
            ..ConfigChanges::default()
        };
        n.a.propose_config(range, n.now).unwrap();
        assert_eq!(n.a.propose_config(range, n.now), Err(ProposeError::Busy));
        assert_eq!(
            n.b.propose_config(ConfigChanges::default(), n.now),
            Err(ProposeError::Empty)
        );
        // Çapraz öneri: B'nin önerisi A'nın bekleyeni yüzünden reddedilir.
        let (bid, _) = n.b.propose_config(range, n.now).unwrap();
        n.pump();
        n.run_until(1_500);
        assert!(n.configs.contains(&(
            false,
            ConfigEvent::Rejected {
                id: bid,
                reason: RejectReason::Busy
            }
        )));
    }

    /// Kabul öneren tarafa geç ulaşırsa öneren değişikliği bırakır, karşı taraf
    /// uygular; geç kabul gelince öneren de bir sonraki adımda uygular ve iki taraf
    /// yeniden aynı aralıkta buluşur.
    #[test]
    fn config_late_accept_converges() {
        let mut n = Net::new();
        n.run_until(1_000);
        let range = crate::schedule::PortRange::new(40_000, 40_999).unwrap();
        // Öneri B'ye ulaşsın ama B'nin kabulü A'ya gitmesin.
        n.a.propose_config(
            ConfigChanges {
                mode: None,
                port_range: Some(range),
                ..ConfigChanges::default()
            },
            n.now,
        )
        .unwrap();
        // B → A yönü kesik: öneri B'ye ulaşır, kabul A'ya gidemez.
        n.drop_to_a = true;
        n.pump();
        // Adım 3'ün hazırlanması (4500) geçene kadar kesik kalsın.
        n.run_until(4_700);
        n.drop_to_a = false;
        n.run_until(14_000);
        assert!(n.configs.iter().any(|c| c.0
            && matches!(
                c.1,
                ConfigEvent::Rejected {
                    reason: RejectReason::Timeout,
                    ..
                }
            )));
        // Sonunda iki taraf da yeni aralıkta ve konuşabiliyor.
        assert_eq!(n.a.status(n.now).port_range, range);
        assert_eq!(n.b.status(n.now).port_range, range);
        n.a.send_message(CHANNEL_CHAT, b"bulustuk", n.now).unwrap();
        n.pump();
        n.run_until(16_000);
        assert_eq!(n.b_msgs, vec![b"bulustuk".to_vec()]);
        assert!(n.closed.is_empty());
    }

    /// A ve B'nin aynı adıma gerçek zamanda girdiği anlar arasındaki fark (ms).
    fn boundary_skew(n: &Net, step: u64) -> i64 {
        let at = |a: bool| {
            n.step_times
                .iter()
                .find(|x| x.0 == a && x.1 == step)
                .map(|x| x.2 as i64)
                .unwrap()
        };
        at(true) - at(false)
    }

    fn skewed_net(sync: bool) -> Net {
        let p = SessionParams {
            heartbeat_ms: 500,
            ..params()
        };
        let mut n = Net::with(p, false, 5);
        // B'nin saati 400 ms ileride ve 500 ppm hızlı (saatte ~1,8 sn).
        n.b_offset = 400;
        n.b_ppm = 500;
        n.a.set_clock_sync(sync);
        n.b.set_clock_sync(sync);
        n
    }

    #[test]
    fn clock_sync_aligns_step_boundaries_despite_offset_and_drift() {
        let mut n = skewed_net(true);
        n.run_until(60_000);
        // 400 ms ayrık başlar; heartbeat başına ≤ 50 ms düzeltildiği için ilk adımlarda
        // fark hızla küçülür...
        let (s1, s3) = (boundary_skew(&n, 1).abs(), boundary_skew(&n, 3).abs());
        assert!(s1 < 400 && s3 < s1, "{s1} → {s3}");
        // ...ve kayma boyunca hizalı kalır.
        for step in 10..=29 {
            let skew = boundary_skew(&n, step);
            assert!(skew.abs() <= 25, "adım {step}: {skew} ms");
        }
        let b = n.b.status(n.b_time(n.now));
        assert!(b.clock_offset_ms.unwrap().abs() <= 10, "{b:?}");
        // A referanstır, düzeltme yapmaz.
        assert_eq!(n.a.status(n.now).clock_adjusted_ms, 0);
        assert!(b.clock_adjusted_ms < -400, "{}", b.clock_adjusted_ms);
        n.a.send_message(CHANNEL_CHAT, b"hizali", n.now).unwrap();
        n.pump();
        n.run_until(60_300);
        assert_eq!(n.b_msgs, vec![b"hizali".to_vec()]);
        assert!(n.closed.is_empty());
    }

    /// Karşılaştırma: düzeltme kapalıyken fark kalır ve kayma ile büyür.
    #[test]
    fn without_clock_sync_boundaries_drift_apart() {
        let mut n = skewed_net(false);
        n.run_until(60_000);
        let early = boundary_skew(&n, 2).abs();
        let late = boundary_skew(&n, 29).abs();
        assert!(early >= 390, "{early}");
        assert!(late > early + 20, "{early} → {late}");
    }

    #[test]
    fn clock_sample_math_and_slew_limit() {
        let secret = SessionSecret::from_bytes([1; 32]);
        let mut b = Session::new(&secret, PeerIndex::B, params(), A_IP, 500, 0);
        // Karşı 100 ms ileride, RTT 20 ms.
        b.on_clock_sample(0, 110, 110, 20);
        assert_eq!(b.epoch_ms, 450); // en fazla 50 ms kaydırma
        assert_eq!(b.clock_adjusted_ms, 50);
        assert_eq!(b.clock_offset_ms, Some(50));
        // RTT'si çok büyük örnek yok sayılır.
        b.on_clock_sample(0, 5_000, 5_000, 3_000);
        assert_eq!(b.epoch_ms, 450);
        // A düzeltme yapmaz.
        let mut a = Session::new(&secret, PeerIndex::A, params(), B_IP, 500, 0);
        a.on_clock_sample(0, 110, 110, 20);
        assert_eq!((a.epoch_ms, a.clock_offset_ms), (500, Some(100)));
    }

    fn rekeys_of(n: &Net, a: bool) -> Vec<(u64, u32)> {
        n.rekeys
            .iter()
            .filter(|r| r.0 == a)
            .map(|r| (r.1, r.2))
            .collect()
    }

    /// Kısa aralıkla sürekli yenileme: iki taraf aynı adımda yeni zincire geçer,
    /// trafik ve port değişimi kesintisiz sürer.
    #[test]
    fn periodic_rekey_keeps_session_alive() {
        let mut n = Net::new();
        n.a.set_rekey_interval(5_000);
        for i in 0..18u64 {
            n.run_until(1_000 + i * 2_000);
            n.a.send_message(CHANNEL_CHAT, format!("a{i}").as_bytes(), n.now)
                .unwrap();
            n.b.send_message(CHANNEL_CHAT, format!("b{i}").as_bytes(), n.now)
                .unwrap();
            n.pump();
        }
        n.run_until(38_000);
        let (a, b) = (rekeys_of(&n, true), rekeys_of(&n, false));
        // Aralık son yenilemeden sayılır + 4 adım öncelik → ~10 sn'de bir.
        assert!(a.len() >= 3, "{a:?}");
        assert_eq!(a, b, "iki taraf aynı adımda aynı epoch'a geçmeli");
        assert_eq!(n.a.status(n.now).key_epoch, n.b.status(n.now).key_epoch);
        assert_eq!(n.b_msgs.len(), 18);
        assert_eq!(n.a_msgs.len(), 18);
        // Yenileme rastgele anahtarla → portlar rastgele; nadiren yeni port hâlâ açık bir
        // portla çakışır, yedek porta geçilir ve karşı taraf onu öğrenene kadar kısa bir
        // acil durum olabilir (gerçekte de böyle; #66). Yoksa acil durum olmamalı.
        assert!(
            n.emergencies.is_empty() || n.bind_fallbacks > 0,
            "{:?}",
            n.emergencies
        );
        assert!(n.closed.is_empty());
    }

    /// B'nin kabulü A'ya ulaşmazsa A, B'nin geçişinden önce iptal eder: ayrışma olmaz.
    /// Bağlantı düzelince yenileme yeniden denenir ve başarılır.
    #[test]
    fn rekey_cancelled_when_ack_lost_then_retried() {
        let mut n = Net::new();
        n.a.set_rekey_interval(5_000);
        // A ~5000 ms'de başlatır; B → A yönünü o andan A'nın iptal anına kadar kes.
        n.run_until(4_900);
        n.drop_to_a = true;
        n.run_until(14_000);
        n.drop_to_a = false;
        assert!(rekeys_of(&n, true).is_empty() && rekeys_of(&n, false).is_empty());
        assert_eq!(
            n.b.status(n.now).key_epoch,
            0,
            "B iptali almalı ve geçmemeli"
        );
        // Yeniden deneme (60 sn) sonrası başarılı.
        n.run_until(80_000);
        let (a, b) = (rekeys_of(&n, true), rekeys_of(&n, false));
        assert!(!a.is_empty());
        assert_eq!(a, b);
        n.a.send_message(CHANNEL_CHAT, b"yeni anahtarlar", n.now)
            .unwrap();
        n.pump();
        n.run_until(80_500);
        assert!(n.b_msgs.contains(&b"yeni anahtarlar".to_vec()));
        assert!(n.closed.is_empty());
    }

    /// Yenilemeden sonra eski adımların anahtarlarıyla yeni adımın paketi açılamaz.
    #[test]
    fn rekeyed_steps_use_fresh_keys() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let old = KeyChain::new(&secret);
        let mut a = Net::new();
        a.a.set_rekey_interval(3_000);
        a.run_until(20_000);
        let (step, _) = *rekeys_of(&a, true).first().expect("yenileme olmadı");
        // Aynı adım için eski zincirin anahtarları ile oturumun anahtarları farklı.
        let mut old_at = old;
        old_at.advance_to(step).unwrap();
        let st = a.a.status(a.now);
        assert!(st.key_epoch >= 1);
        let mut probe = Sealer::new(&old_at.keys(), PeerIndex::A);
        let pkt = probe.seal(&[Frame::Ping { id: 1, t_send: 0 }]).unwrap();
        let cur = a.a.status(a.now).step;
        // Son alımdan sonraki bir anda enjekte et: kabul edilseydi "son paket" 0 ms olurdu.
        let later = a.now + 7;
        a.b.handle_packet(PathId::main(cur), from_a(), &pkt, later);
        assert!(
            a.b.status(later).last_recv_ago_ms >= 7,
            "eski anahtarlı paket kabul edildi"
        );
        // Kontrol: oturumun bu adımdaki kendi şifreleyicisiyle mühürlenen paket kabul edilir.
        let ok =
            a.a.current
                .sealer
                .seal(&[Frame::Ping { id: 2, t_send: 0 }])
                .unwrap();
        a.b.handle_packet(PathId::main(cur), from_a(), &ok, later);
        assert_eq!(a.b.status(later).last_recv_ago_ms, 0);
    }

    fn from_a() -> SocketAddr {
        SocketAddr::new(A_IP, 1)
    }

    #[test]
    fn forged_packet_ignored() {
        let mut n = Net::new();
        n.run_until(1_000);
        let before = n.b.status(n.now);
        let step = before.step;
        n.b.handle_packet(
            PathId::main(step),
            "10.9.9.9:1234".parse().unwrap(),
            &[0x40; 64],
            n.now,
        );
        // Sahte paket karşı adresi değiştirmedi, oturum açık.
        assert_eq!(n.b.status(n.now).peer_addr, before.peer_addr);
        assert!(!n.b.is_closed());
    }

    // ---- NAT arkasında oturum (3.3 benzetimi; 3.4'ün temel çizgisi) ----

    use crate::netsim::{relay_msg, HostId, Mapping, NatConfig, World};
    use crate::stun::{Message as StunMsg, TxId};

    /// İki oturumu bellekteki dünya (NAT'lar dahil) üzerinden çalıştırır.
    struct NatNet {
        w: World,
        a: Session,
        b: Session,
        ha: HostId,
        hb: HostId,
        a_socks: Vec<(PathId, u16)>,
        b_socks: Vec<(PathId, u16)>,
        a_msgs: Vec<Vec<u8>>,
        b_msgs: Vec<Vec<u8>>,
        now: u64,
        closed: Vec<(bool, CloseReason)>,
        emergencies: usize,
        /// Sürücünün yapacağını taklit: port korumayan NAT arkasındaki taraf her yeni ana
        /// yol için STUN'a sorar ve sonucu `on_reflexive` ile verir (K3).
        stun: Option<SocketAddr>,
        a_stun: bool,
        b_stun: bool,
        stun_wait: Vec<(TxId, bool, PathId)>,
        /// Adım 0'ın adayları sunucu üzerinden iletilir mi (3.5'i taklit).
        rendezvous: bool,
        /// Benzetimdeki relay sunucusu (varsa).
        relay: Option<SocketAddr>,
        /// Taraf relay modunda mı (3.7; 3.8'de oturum ortasında da açılabilir).
        a_relay: bool,
        b_relay: bool,
        /// Sinyal bağından giden mesajlar: (varış anı, A'ya mı, mesaj).
        signal_q: Vec<(u64, bool, ControlMsg)>,
        /// Relay'e yükselme bekleyen taraflar: (an, A mı).
        relay_q: Vec<(u64, bool)>,
        signals: usize,
        need_relay: usize,
        /// Gözlenen en yüksek eşzamanlı allocation sayısı (iki taraf toplamı).
        max_allocs: usize,
    }

    /// Bir host: `None` açık (genel IP), `Some(cfg)` NAT arkasında.
    type Side = Option<fn(IpAddr) -> NatConfig>;

    impl NatNet {
        fn new(side_a: Side, side_b: Side) -> Self {
            Self::new_with_latency(side_a, side_b, 15)
        }

        fn new_with_latency(side_a: Side, side_b: Side, latency: u64) -> Self {
            Self::build(side_a, side_b, latency, None)
        }

        /// Faz 3.7: iki taraf da relay modunda (adım 0'ın adayları sunucu üzerinden).
        fn with_relay(side_a: Side, side_b: Side) -> Self {
            Self::with_relay_latency(side_a, side_b, 15)
        }

        fn with_relay_latency(side_a: Side, side_b: Side, latency: u64) -> Self {
            let server = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(188, 132, 198, 43)), 3478);
            Self::build(side_a, side_b, latency, Some(server))
        }

        fn build(side_a: Side, side_b: Side, latency: u64, relay: Option<SocketAddr>) -> Self {
            let mut w = World::new(latency);
            let (pub_a, pub_b) = (
                IpAddr::V4(Ipv4Addr::new(95, 10, 172, 157)),
                IpAddr::V4(Ipv4Addr::new(78, 160, 1, 2)),
            );
            let ha = match side_a {
                Some(nat) => w.host_behind(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)), nat(pub_a)),
                None => w.public_host(pub_a),
            };
            let hb = match side_b {
                Some(nat) => w.host_behind(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7)), nat(pub_b)),
                None => w.public_host(pub_b),
            };
            let needs_stun =
                |side: Side| side.is_some_and(|f| f(pub_a).mapping != Mapping::PortPreserving);
            let (a_stun, b_stun) = (needs_stun(side_a), needs_stun(side_b));
            let secret = SessionSecret::from_bytes([42; 32]);
            // Karşının IP'si bilinir (sunucudan), port adımdan hesaplanır.
            // Relay modunda karşının IP'si yerine relay sunucusununki (gerçekte de öyle).
            let (ip_for_a, ip_for_b) = match relay {
                Some(r) => (r.ip(), r.ip()),
                None => (w.public_ip(hb), w.public_ip(ha)),
            };
            let mut a = Session::new(&secret, PeerIndex::A, params(), ip_for_a, 500, 0);
            let mut b = Session::new(&secret, PeerIndex::B, params(), ip_for_b, 500, 0);
            if let Some(r) = relay {
                w.add_relay(r);
                a.set_relay(true);
                b.set_relay(true);
            }
            let mut n = Self {
                w,
                a,
                b,
                ha,
                hb,
                a_socks: Vec::new(),
                b_socks: Vec::new(),
                a_msgs: Vec::new(),
                b_msgs: Vec::new(),
                now: 0,
                closed: Vec::new(),
                emergencies: 0,
                stun: None,
                a_stun,
                b_stun,
                stun_wait: Vec::new(),
                rendezvous: relay.is_some(),
                relay,
                a_relay: relay.is_some(),
                b_relay: relay.is_some(),
                signal_q: Vec::new(),
                relay_q: Vec::new(),
                signals: 0,
                need_relay: 0,
                max_allocs: 0,
            };
            n.pump();
            n
        }

        /// Faz 3.4: STUN adayları + adım 0'ın adayları sunucu üzerinden.
        fn with_candidates(side_a: Side, side_b: Side) -> Self {
            Self::with_candidates_latency(side_a, side_b, 15)
        }

        fn with_candidates_latency(side_a: Side, side_b: Side, latency: u64) -> Self {
            let mut n = Self::new_with_latency(side_a, side_b, latency);
            let stun = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(188, 132, 198, 43)), 3478);
            n.w.add_stun(stun);
            n.stun = Some(stun);
            n.rendezvous = true;
            // Adım 0'ın yolları `new` içinde zaten istendi: STUN'u şimdi başlat.
            for (is_a, socks) in [(true, n.a_socks.clone()), (false, n.b_socks.clone())] {
                for (path, port) in socks {
                    n.maybe_stun(is_a, path, port);
                }
            }
            n
        }

        /// Faz 3.8: STUN adayları + sinyal bağı (WAN acil durumu) + relay sunucusu (yükselme).
        fn with_signal(side_a: Side, side_b: Side) -> Self {
            let mut n = Self::with_candidates(side_a, side_b);
            n.a.set_signal(true);
            n.b.set_signal(true);
            let relay = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(188, 132, 198, 43)), 3479);
            n.w.add_relay(relay);
            n.relay = Some(relay);
            n
        }

        fn side_relay(&self, is_a: bool) -> bool {
            if is_a {
                self.a_relay
            } else {
                self.b_relay
            }
        }

        fn maybe_stun(&mut self, is_a: bool, path: PathId, port: u16) {
            if !(if is_a { self.a_stun } else { self.b_stun }) {
                return;
            }
            self.stun_now(is_a, path, port);
        }

        fn stun_now(&mut self, is_a: bool, path: PathId, port: u16) {
            let Some(stun) = self.stun else {
                return;
            };
            if path.slot != Slot::Main {
                return;
            }
            let mut txid = [0u8; 12];
            txid[..8].copy_from_slice(&(self.stun_wait.len() as u64 + 1).to_be_bytes());
            txid[8] = u8::from(is_a);
            self.stun_wait.push((txid, is_a, path));
            let req = StunMsg::binding_request(txid).encode(None, false);
            let host = if is_a { self.ha } else { self.hb };
            self.w.send(host, port, stun, req, self.now);
        }

        fn pump(&mut self) {
            for is_a in [true, false] {
                loop {
                    let s = if is_a { &mut self.a } else { &mut self.b };
                    let Some(out) = s.poll_output() else { break };
                    let socks = if is_a {
                        &mut self.a_socks
                    } else {
                        &mut self.b_socks
                    };
                    match out {
                        Output::Bind {
                            path, candidates, ..
                        } => {
                            socks.retain(|(p, _)| *p != path);
                            let Some(port) = free_port(socks, &candidates) else {
                                let s = if is_a { &mut self.a } else { &mut self.b };
                                s.on_bind_failed(path);
                                continue;
                            };
                            let candidates = [port; 4];
                            socks.push((path, port));
                            let side_relay = self.side_relay(is_a);
                            if let (Some(server), Slot::Main, true) =
                                (self.relay, path.slot, side_relay)
                            {
                                // Yol, allocation gelince hazır olur.
                                let host = if is_a { self.ha } else { self.hb };
                                let req = relay_msg::encode(relay_msg::ALLOC, server, &[]);
                                self.w.send(host, candidates[0], server, req, self.now);
                                continue;
                            }
                            let s = if is_a { &mut self.a } else { &mut self.b };
                            s.on_bound(path, candidates[0]);
                            self.maybe_stun(is_a, path, candidates[0]);
                        }
                        Output::CloseSocket { step } => {
                            let host = if is_a { self.ha } else { self.hb };
                            let side_relay = if is_a { self.a_relay } else { self.b_relay };
                            if let (Some(server), true) = (self.relay, side_relay) {
                                for (p, port) in socks.iter().filter(|(p, _)| p.step == step) {
                                    if p.slot == Slot::Main {
                                        let m = relay_msg::encode(relay_msg::RELEASE, server, &[]);
                                        self.w.send(host, *port, server, m, self.now);
                                    }
                                }
                            }
                            socks.retain(|(p, _)| p.step != step)
                        }
                        Output::Transmit { path, to, packet } => {
                            if let Some((_, port)) = socks.iter().find(|(p, _)| *p == path) {
                                let host = if is_a { self.ha } else { self.hb };
                                let side_relay = if is_a { self.a_relay } else { self.b_relay };
                                match self.relay {
                                    Some(server) if path.slot == Slot::Main && side_relay => {
                                        let m = relay_msg::encode(relay_msg::SEND, to, &packet);
                                        self.w.send(host, *port, server, m, self.now);
                                    }
                                    _ => self.w.send(host, *port, to, packet, self.now),
                                }
                            }
                        }
                        Output::LocalCandidates {
                            step: 0,
                            candidates,
                        } if self.rendezvous => {
                            // Sunucu üzerinden (3.5): adım 0'da henüz çalışan yol yok.
                            let other = if is_a { &mut self.b } else { &mut self.a };
                            other.add_peer_candidates(0, &candidates, self.now);
                        }
                        Output::Message { data, .. } => {
                            if is_a {
                                self.a_msgs.push(data)
                            } else {
                                self.b_msgs.push(data)
                            }
                        }
                        Output::Closed(r) => self.closed.push((is_a, r)),
                        Output::Emergency { .. } => self.emergencies += 1,
                        Output::Signal(msg) => {
                            // Sunucu üzerinden: iki bacak.
                            self.signals += 1;
                            self.signal_q
                                .push((self.now + 2 * self.w.latency, !is_a, msg));
                        }
                        Output::RefreshCandidates { path } => {
                            if let Some(&(_, port)) = socks.iter().find(|(p, _)| *p == path) {
                                self.stun_now(is_a, path, port);
                            }
                        }
                        Output::NeedRelay => {
                            // Kimlik bilgisi sunucudan (bir tur).
                            self.need_relay += 1;
                            self.relay_q.push((self.now + 2 * self.w.latency, is_a));
                        }
                        _ => {}
                    }
                }
            }
        }

        fn run_until(&mut self, end: u64) {
            while self.now < end {
                self.now += 5;
                let now = self.now;
                for d in self.w.poll(now) {
                    let to_a = d.host == self.ha;
                    if Some(d.from) == self.stun {
                        let Ok(m) = StunMsg::decode(&d.data) else {
                            continue;
                        };
                        if let Some(&(_, is_a, path)) =
                            self.stun_wait.iter().find(|(t, ..)| *t == m.txid)
                        {
                            if let Some(mapped) = m.mapped_address() {
                                let s = if is_a { &mut self.a } else { &mut self.b };
                                s.on_reflexive(path, mapped, now);
                            }
                        }
                        continue;
                    }
                    let socks = if to_a { &self.a_socks } else { &self.b_socks };
                    let Some((path, _)) = socks.iter().find(|(_, p)| *p == d.local.port()) else {
                        continue;
                    };
                    let path = *path;
                    let via_relay = Some(d.from) == self.relay && self.side_relay_of(to_a);
                    let s = if to_a { &mut self.a } else { &mut self.b };
                    if via_relay {
                        match relay_msg::decode(&d.data) {
                            Some((relay_msg::ALLOC, relayed, _)) => {
                                s.on_bound(path, d.local.port());
                                let c = Candidate {
                                    kind: CandidateKind::Relay,
                                    addr: relayed,
                                };
                                s.on_local_candidate(path, c, now);
                            }
                            Some((relay_msg::DATA, peer, data)) => {
                                s.handle_packet(path, peer, data, now);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    s.handle_packet(path, d.from, &d.data, now);
                }
                let due: Vec<(u64, bool, ControlMsg)> = {
                    let (due, rest) = std::mem::take(&mut self.signal_q)
                        .into_iter()
                        .partition(|(at, ..)| *at <= now);
                    self.signal_q = rest;
                    due
                };
                for (_, to_a, msg) in due {
                    let s = if to_a { &mut self.a } else { &mut self.b };
                    s.handle_signal(msg, now);
                }
                let due: Vec<(u64, bool)> = {
                    let (due, rest) = std::mem::take(&mut self.relay_q)
                        .into_iter()
                        .partition(|(at, _)| *at <= now);
                    self.relay_q = rest;
                    due
                };
                for (_, is_a) in due {
                    self.upgrade(is_a);
                }
                for s in [&mut self.a, &mut self.b] {
                    if s.poll_timeout().is_some_and(|t| t <= now) {
                        s.handle_timeout(now);
                    }
                }
                self.pump();
                self.max_allocs = self.max_allocs.max(self.w.relay_allocations());
            }
        }

        fn side_relay_of(&self, is_a: bool) -> bool {
            self.side_relay(is_a)
        }

        /// Sürücünün yaptığı gibi: relay modunu aç, açık ana soketler için allocation iste.
        fn upgrade(&mut self, is_a: bool) {
            let Some(server) = self.relay else {
                return;
            };
            if is_a {
                self.a_relay = true;
                self.a.upgrade_to_relay(self.now);
            } else {
                self.b_relay = true;
                self.b.upgrade_to_relay(self.now);
            }
            let host = if is_a { self.ha } else { self.hb };
            let socks = if is_a { &self.a_socks } else { &self.b_socks };
            let mains: Vec<u16> = socks
                .iter()
                .filter(|(p, _)| p.slot == Slot::Main)
                .map(|(_, port)| *port)
                .collect();
            for port in mains {
                let req = relay_msg::encode(relay_msg::ALLOC, server, &[]);
                self.w.send(host, port, server, req, self.now);
            }
        }

        /// Her 2 sn'de (her adımda) bir mesaj göndererek kaç tanesinin vardığını sayar.
        fn chat(&mut self, steps: u64) -> (usize, usize) {
            self.run_until(600);
            for i in 0..steps {
                let t = self.now;
                let _ = self
                    .a
                    .send_message(CHANNEL_CHAT, format!("a{i}").as_bytes(), t);
                let _ = self
                    .b
                    .send_message(CHANNEL_CHAT, format!("b{i}").as_bytes(), t);
                self.pump();
                self.run_until(t + 2_000);
            }
            self.run_until(self.now + 3_000);
            (self.b_msgs.len(), self.a_msgs.len())
        }
    }

    /// Bugünkü (Faz 3.4 öncesi) davranışın kaydı: karşının adresi = bilinen IP + adımdan
    /// hesaplanan port; doğrulanmış paketin kaynağı karşı adres olarak öğrenilir (prflx).
    /// Sonuç: **bir taraf port koruyorsa** çalışır (doğru porta ulaşan taraf, öbürünün gerçek
    /// adresini cevaptan öğrenir); iki tarafta da port korunmuyorsa hiçbir paket geçmez.
    ///
    /// Beklenen değişim: 3.4 (adım başı STUN adayı + PROBE) → cone↔cone ve cone↔simetrik
    /// çalışır; 3.7 (relay) → simetrik↔simetrik çalışır. O işlerde bu tablo güncellenir.
    /// Faz 3.4: port korumayan taraf adım başı STUN adayını duyurur, iki taraf PROBE atar.
    /// Port kısıtlı cone ↔ simetrik ve simetrik ↔ simetrik hâlâ çalışmaz (relay, 3.7).
    #[test]
    fn candidates_matrix() {
        // Cone, IP'ye bağlı filtreleme ile: simetrik karşının hangi porttan geldiği önemsiz.
        fn cone_ip_filter(ip: IpAddr) -> NatConfig {
            NatConfig {
                filtering: crate::netsim::Filtering::AddressDependent,
                ..NatConfig::cone(ip)
            }
        }
        let cases: [(&str, Side, Side, bool); 9] = [
            ("açık ↔ açık", None, None, true),
            (
                "ev ↔ ev",
                Some(NatConfig::home),
                Some(NatConfig::home),
                true,
            ),
            (
                "cone ↔ ev",
                Some(NatConfig::cone),
                Some(NatConfig::home),
                true,
            ),
            (
                "simetrik ↔ ev",
                Some(NatConfig::symmetric),
                Some(NatConfig::home),
                true,
            ),
            ("cone ↔ açık", Some(NatConfig::cone), None, true),
            (
                "cone ↔ cone",
                Some(NatConfig::cone),
                Some(NatConfig::cone),
                true,
            ),
            (
                "cone(IP filtre) ↔ simetrik",
                Some(cone_ip_filter),
                Some(NatConfig::symmetric),
                true,
            ),
            // Port kısıtlı cone ↔ simetrik: simetrik tarafın STUN adayı yanlış porttur, cone
            // tarafı da gerçek portundan geleni kabul etmez. ICE'de de relay gerekir (3.7).
            (
                "cone(port kısıtlı) ↔ simetrik",
                Some(NatConfig::cone),
                Some(NatConfig::symmetric),
                false,
            ),
            (
                "simetrik ↔ simetrik",
                Some(NatConfig::symmetric),
                Some(NatConfig::symmetric),
                false,
            ),
        ];
        for (name, a, b, works) in cases {
            let mut n = NatNet::with_candidates(a, b);
            let (to_b, to_a) = n.chat(5);
            println!(
                "{name:<22} A→B {to_b}/5  B→A {to_a}/5  acil {}  düşen {}",
                n.emergencies, n.w.dropped
            );
            if works {
                assert_eq!(
                    (to_b, to_a),
                    (5, 5),
                    "{name}: tüm mesajlar iki yönde varmalı"
                );
                assert_eq!(n.emergencies, 0, "{name}: acil duruma gerek olmamalı");
            } else {
                assert_eq!((to_b, to_a), (0, 0), "{name}: relay olmadan geçmemeli");
            }
            assert!(n.closed.is_empty(), "{name}: {:?}", n.closed);
        }
    }

    /// Faz 3.7: relay modunda her NAT türü çalışır; her adımda yeni allocation (yeni relay
    /// portu), eskisi bırakılır. Doğrudan yolun çalışmadığı iki durum dahil.
    #[test]
    fn relay_matrix() {
        let cases: [(&str, Side, Side); 6] = [
            ("açık ↔ açık", None, None),
            ("ev ↔ ev", Some(NatConfig::home), Some(NatConfig::home)),
            ("cone ↔ cone", Some(NatConfig::cone), Some(NatConfig::cone)),
            (
                "cone(port kısıtlı) ↔ simetrik",
                Some(NatConfig::cone),
                Some(NatConfig::symmetric),
            ),
            (
                "simetrik ↔ simetrik",
                Some(NatConfig::symmetric),
                Some(NatConfig::symmetric),
            ),
            ("simetrik ↔ açık", Some(NatConfig::symmetric), None),
        ];
        for (name, a, b) in cases {
            let mut n = NatNet::with_relay(a, b);
            let (to_b, to_a) = n.chat(5);
            println!(
                "{name:<30} A→B {to_b}/5  B→A {to_a}/5  acil {}  düşen {}  en çok allocation {}",
                n.emergencies, n.w.dropped, n.max_allocs
            );
            assert_eq!((to_b, to_a), (5, 5), "{name}: relay üzerinden iki yönde");
            assert_eq!(n.emergencies, 0, "{name}");
            assert!(n.closed.is_empty(), "{name}: {:?}", n.closed);
            // Taraf başına en çok önceki + mevcut + sonraki adım (coturn user-quota=4).
            assert!(n.max_allocs <= 6, "{name}: {} allocation", n.max_allocs);
        }
    }

    /// Relay'de hopping: relay portu her adımda değişir, uzun oturumda ve yüksek
    /// gecikmede mesaj kaybolmaz, allocation birikmez.
    #[test]
    fn relay_hops_over_many_steps() {
        for (latency, steps) in [(15, 20), (150, 8)] {
            let mut n = NatNet::with_relay_latency(
                Some(NatConfig::symmetric),
                Some(NatConfig::symmetric),
                latency,
            );
            let mut relay_ports = std::collections::HashSet::new();
            n.run_until(600);
            for i in 0..steps {
                let t = n.now;
                let _ =
                    n.a.send_message(CHANNEL_CHAT, format!("a{i}").as_bytes(), t);
                let _ =
                    n.b.send_message(CHANNEL_CHAT, format!("b{i}").as_bytes(), t);
                n.pump();
                n.run_until(t + 2_000);
                relay_ports.insert(n.a.status(n.now).peer_addr);
            }
            n.run_until(n.now + 3_000);
            println!(
                "gecikme {latency} ms, {steps} adım: A→B {}  B→A {}  farklı relay adresi {}  en çok allocation {}",
                n.b_msgs.len(),
                n.a_msgs.len(),
                relay_ports.len(),
                n.max_allocs
            );
            assert_eq!(
                (n.b_msgs.len(), n.a_msgs.len()),
                (steps as usize, steps as usize)
            );
            assert!(
                relay_ports.len() as u64 >= steps - 1,
                "relay adresi adım başı değişmeli"
            );
            assert!(n.max_allocs <= 6);
            assert!(n.closed.is_empty());
        }
    }

    /// Relay modunda karşının adresi gelmeden ana yoldan (relay sunucusunun rastgele
    /// portuna) hiçbir paket gönderilmez.
    #[test]
    fn relay_mode_waits_for_peer_candidate() {
        let secret = SessionSecret::from_bytes([42; 32]);
        let server: IpAddr = "188.132.198.43".parse().unwrap();
        let mut a = Session::new(&secret, PeerIndex::A, params(), server, 500, 0);
        a.set_relay(true);
        let mut binds = Vec::new();
        while let Some(o) = a.poll_output() {
            if let Output::Bind { path, .. } = o {
                binds.push(path);
            }
        }
        assert_eq!(binds, vec![PathId::main(0)], "relay'de acil yol istenmez");
        a.on_bound(PathId::main(0), 40_000);
        a.send_message(CHANNEL_CHAT, b"bekle", 600).unwrap();
        a.handle_timeout(700);
        let sent = |a: &mut Session| {
            let mut n = 0;
            while let Some(o) = a.poll_output() {
                if matches!(o, Output::Transmit { .. }) {
                    n += 1;
                }
            }
            n
        };
        assert_eq!(sent(&mut a), 0, "aday yokken gönderilmemeli");
        let peer: SocketAddr = "188.132.198.43:49170".parse().unwrap();
        a.add_peer_candidates(
            0,
            &[Candidate {
                kind: CandidateKind::Relay,
                addr: peer,
            }],
            800,
        );
        a.handle_timeout(800);
        assert!(sent(&mut a) > 0, "aday gelince gönderim başlar");
    }

    /// Faz 3.8 senaryosu: 3 adım sohbet, sonra A'nın ağı değişir (`nat`), 8 adım daha.
    /// Dönüş: (B'ye varan, A'ya varan) / 11.
    fn network_change(n: &mut NatNet, nat: NatConfig) -> (usize, usize) {
        n.run_until(600);
        for i in 0..11u64 {
            if i == 3 {
                n.w.change_nat(n.ha, nat);
            }
            let t = n.now;
            let _ =
                n.a.send_message(CHANNEL_CHAT, format!("a{i}").as_bytes(), t);
            let _ =
                n.b.send_message(CHANNEL_CHAT, format!("b{i}").as_bytes(), t);
            n.pump();
            n.run_until(t + 2_000);
        }
        n.run_until(n.now + 8_000);
        (n.b_msgs.len(), n.a_msgs.len())
    }

    fn new_ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(31, 223, 5, 9))
    }

    /// Ağ değişimi (yeni dış IP, yine cone): mevcut yol ölür; sinyal bağı olmadan kurtulamaz
    /// (yeni aday ancak ölü yoldan gidebilir), sinyalle WAN acil durumu yeni adayları
    /// sunucu üzerinden değiştirir ve doğrudan yol geri gelir — relay gerekmez.
    #[test]
    fn network_change_recovers_via_signal() {
        let mut without = NatNet::with_candidates(Some(NatConfig::cone), Some(NatConfig::cone));
        let (to_b, to_a) = network_change(&mut without, NatConfig::cone(new_ip()));
        println!("sinyalsiz: A→B {to_b}/11  B→A {to_a}/11");
        assert!(to_b < 11 && to_a < 11, "sinyal olmadan kurtulmamalı");

        let mut n = NatNet::with_signal(Some(NatConfig::cone), Some(NatConfig::cone));
        let (to_b, to_a) = network_change(&mut n, NatConfig::cone(new_ip()));
        println!(
            "sinyalli:  A→B {to_b}/11  B→A {to_a}/11  sinyal mesajı {}  relay isteği {}",
            n.signals, n.need_relay
        );
        assert_eq!(
            (to_b, to_a),
            (11, 11),
            "kesintiden sonra tüm mesajlar (ARQ)"
        );
        assert_eq!(n.need_relay, 0, "doğrudan yol yeterli");
        assert!(n.signals > 0);
        assert!(n.closed.is_empty(), "{:?}", n.closed);
        // Kurtulduktan sonra sinyale gerek kalmaz: son adımlarda yeni sinyal yok.
        let before = n.signals;
        n.run_until(n.now + 6_000);
        assert_eq!(n.signals, before, "yol sağlıklıyken sinyal gitmemeli");
    }

    /// Yeni ağ simetrik NAT (ör. mobil CGNAT) ve karşı port kısıtlı cone: doğrudan yol
    /// imkânsız. İki taraf koordineli relay'e yükselir, oturum relay'de hopping ile sürer.
    #[test]
    fn network_change_to_symmetric_upgrades_to_relay() {
        let mut n = NatNet::with_signal(Some(NatConfig::cone), Some(NatConfig::cone));
        let (to_b, to_a) = network_change(&mut n, NatConfig::symmetric(new_ip()));
        println!(
            "A→B {to_b}/11  B→A {to_a}/11  sinyal {}  relay isteği {}  en çok allocation {}",
            n.signals, n.need_relay, n.max_allocs
        );
        assert_eq!((to_b, to_a), (11, 11));
        assert_eq!(n.need_relay, 2, "iki taraf da relay'e geçer");
        assert!(n.a_relay && n.b_relay);
        assert!(n.max_allocs <= 6);
        assert!(n.closed.is_empty(), "{:?}", n.closed);
        // Relay'de de port değişiyor ve sinyal artık susuyor.
        let before = n.signals;
        let p1 = n.a.status(n.now).peer_addr;
        n.run_until(n.now + 4_000);
        assert_ne!(
            n.a.status(n.now).peer_addr,
            p1,
            "relay adresi adım başı değişmeli"
        );
        assert_eq!(n.signals, before);
    }

    /// Sinyal bağı varken sağlıklı oturumda sunucuya hiçbir şey gitmez.
    #[test]
    fn healthy_session_sends_nothing_over_signal() {
        let mut n = NatNet::with_signal(Some(NatConfig::cone), Some(NatConfig::cone));
        let (to_b, to_a) = n.chat(5);
        assert_eq!((to_b, to_a), (5, 5));
        assert_eq!((n.signals, n.need_relay), (0, 0));
    }

    /// Uzun oturum (her adımda yeni port + STUN) ve kıtalar arası gecikme.
    #[test]
    fn candidates_hold_over_many_steps_and_high_latency() {
        for (latency, steps) in [(15, 20), (150, 8)] {
            let mut n = NatNet::with_candidates_latency(
                Some(NatConfig::cone),
                Some(NatConfig::cone),
                latency,
            );
            let (to_b, to_a) = n.chat(steps);
            println!(
                "gecikme {latency} ms, {steps} adım: A→B {to_b}  B→A {to_a}  acil {}",
                n.emergencies
            );
            assert_eq!(
                (to_b, to_a),
                (steps as usize, steps as usize),
                "gecikme {latency}"
            );
            assert_eq!(n.emergencies, 0, "gecikme {latency}");
            assert!(n.closed.is_empty());
        }
    }

    #[test]
    fn baseline_matrix_today() {
        let cases: [(&str, Side, Side, bool); 8] = [
            ("açık ↔ açık", None, None, true),
            (
                "ev ↔ ev",
                Some(NatConfig::home),
                Some(NatConfig::home),
                true,
            ),
            ("ev ↔ açık", Some(NatConfig::home), None, true),
            (
                "cone ↔ ev",
                Some(NatConfig::cone),
                Some(NatConfig::home),
                true,
            ),
            (
                "simetrik ↔ ev",
                Some(NatConfig::symmetric),
                Some(NatConfig::home),
                true,
            ),
            (
                "cone ↔ cone",
                Some(NatConfig::cone),
                Some(NatConfig::cone),
                false,
            ),
            (
                "cone ↔ simetrik",
                Some(NatConfig::cone),
                Some(NatConfig::symmetric),
                false,
            ),
            (
                "simetrik ↔ simetrik",
                Some(NatConfig::symmetric),
                Some(NatConfig::symmetric),
                false,
            ),
        ];
        for (name, a, b, works) in cases {
            let mut n = NatNet::new(a, b);
            let (to_b, to_a) = n.chat(5);
            println!(
                "{name:<22} A→B {to_b}/5  B→A {to_a}/5  acil {}  düşen {}",
                n.emergencies, n.w.dropped
            );
            if works {
                assert_eq!(
                    (to_b, to_a),
                    (5, 5),
                    "{name}: tüm mesajlar iki yönde varmalı"
                );
                assert_eq!(n.emergencies, 0, "{name}: acil duruma gerek olmamalı");
            } else {
                assert_eq!((to_b, to_a), (0, 0), "{name}: bugün hiçbir mesaj geçmemeli");
                assert!(
                    n.emergencies > 0,
                    "{name}: sessizlik acil durumu tetiklemeli"
                );
            }
            assert!(n.closed.is_empty(), "{name}: {:?}", n.closed);
        }
    }
}
