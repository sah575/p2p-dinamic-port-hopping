//! Arayüz ↔ çekirdek sözleşmesi (Faz 4.3, `docs/FAZ4-PLAN.md` §2.3).
//!
//! Arayüz yalnızca Tauri IPC ile konuşur (HTTP sunucusu yok): `invoke` komutları ve
//! `hop://event` olayları. Buradaki JSON biçimleri arayüzün dayandığı sözleşmedir;
//! `tests` modülündeki anlık görüntüler değişirse arayüz de güncellenmelidir.
//!
//! Gizli anahtarlar ve kimlik dosyaları arayüze hiç gelmez; arayüz yalnızca PeerId, ad,
//! nickname, doğrulama durumu ve mesajları görür.

use hop_app::chat::SessionEvent;
use hop_app::messages::{id_hex, now_ms, Status as OutStatus};
use hop_app::node::HistMsg;
use hop_app::node::{NodeEvent, SendOutcome};
use hop_app::store::Contact;
use hop_app::wan::WanNotice;
use hop_core::control::ConfigChanges;
use hop_core::session::{CloseReason, ConfigEvent, Status};
use serde::Serialize;

/// Arayüze giden olay adı.
pub const EVENT: &str = "hop://event";

/// Uygulamanın genel durumu (`status` komutu).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct StatusDto {
    /// Kimlik ve sunucu ayarlı mı (değilse arayüz kurulum ekranını gösterir; 4.5).
    pub configured: bool,
    /// Sunucuya bağlı mı.
    pub online: bool,
    pub peer_id: Option<String>,
    pub nickname: Option<String>,
    /// Son hata (sunucuya bağlanılamadı vb.).
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ContactDto {
    pub name: String,
    pub peer_id: String,
    pub nickname: Option<String>,
    pub verified: bool,
    pub online: bool,
}

impl ContactDto {
    pub fn new(c: &Contact, online: bool) -> Self {
        Self {
            name: c.name.clone(),
            peer_id: c.peer_id().to_string(),
            nickname: c.nickname.clone(),
            verified: c.verified,
            online,
        }
    }
}

/// Sohbet geçmişindeki bir mesaj.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MsgDto {
    pub id: String,
    /// `"in"` gelen, `"out"` giden.
    pub dir: &'static str,
    pub text: String,
    /// Yazıldığı an (ms, Unix).
    pub at_ms: u64,
    /// Giden mesajın durumu: `"queued"` ⏳, `"sent"` ✓, `"delivered"` ✓✓.
    pub status: Option<&'static str>,
    /// Yanıtladığı mesaj.
    pub reply: Option<ReplyDto>,
    /// Silineceği an (ms, Unix; Faz 5.2). `None`: teslim bekleniyor ya da süresiz.
    pub expires_ms: Option<u64>,
}

fn status_name(s: OutStatus) -> &'static str {
    match s {
        OutStatus::Queued => "queued",
        OutStatus::Sent => "sent",
        OutStatus::Delivered => "delivered",
    }
}

/// Gelen ve giden kutusunu zamana göre birleştirir.
/// Düğümün geçmişi (zaten sıralı) → arayüz.
pub fn history(h: Vec<HistMsg>) -> Vec<MsgDto> {
    h.into_iter()
        .map(|m| MsgDto {
            id: id_hex(&m.id),
            dir: if m.incoming { "in" } else { "out" },
            text: m.text,
            at_ms: m.at_ms,
            status: m.status.map(status_name),
            reply: m.reply.as_ref().map(ReplyDto::from),
            expires_ms: m.expires_ms,
        })
        .collect()
}

/// `send` komutunun sonucu.
pub fn send_outcome(o: SendOutcome) -> &'static str {
    match o {
        SendOutcome::Sent(_) => "sent",
        SendOutcome::Queued { delivering: true } => "delivering",
        SendOutcome::Queued { delivering: false } => "queued",
    }
}

/// Bir oturumun anlık yol bilgisi (`path_status` komutu).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PathDto {
    pub step: u64,
    pub transport: String,
    pub local_port: Option<u16>,
    pub peer_addr: String,
    pub rtt_ms: Option<u64>,
    pub emergency_level: u8,
    pub peer_loss_permille: Option<u16>,
}

impl From<Status> for PathDto {
    fn from(s: Status) -> Self {
        Self {
            step: s.step,
            transport: format!("{:?}", s.transport).to_lowercase(),
            local_port: s.local_port,
            peer_addr: s.peer_addr.to_string(),
            rtt_ms: s.srtt_ms,
            emergency_level: s.emergency_level,
            peer_loss_permille: s.peer_stats.map(|p| p.loss_permille),
        }
    }
}

/// Arayüze giden olay (`hop://event`).
fn kind_name(k: hop_core::app::FileKind) -> &'static str {
    match k {
        hop_core::app::FileKind::File => "file",
        hop_core::app::FileKind::Voice => "voice",
    }
}

/// Arayüzden gelen yanıt: alıntılanan mesajın kimliği (hex) ve metni (çekirdek kısaltır).
#[derive(Debug, Clone, serde::Deserialize, PartialEq, Eq)]
pub struct ReplyIn {
    pub id: String,
    pub text: String,
}

impl ReplyIn {
    pub fn into_reply(self) -> Result<hop_core::app::Reply, String> {
        let id: hop_core::app::MsgId = data_encoding::HEXLOWER
            .decode(self.id.as_bytes())
            .ok()
            .and_then(|v| v.try_into().ok())
            .ok_or("yanıtlanan mesajın kimliği geçersiz")?;
        Ok(hop_core::app::Reply::new(id, &self.text))
    }
}

/// Yanıtlanan mesaj (arayüz).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ReplyDto {
    pub id: String,
    pub snippet: String,
}

impl From<&hop_core::app::Reply> for ReplyDto {
    fn from(r: &hop_core::app::Reply) -> Self {
        Self {
            id: id_hex(&r.id),
            snippet: r.snippet.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiEvent {
    Online {
        peer_id: String,
        nickname: Option<String>,
    },
    ServerLost {
        error: String,
    },
    ServerBack,
    Stopped {
        reason: String,
    },
    FriendRequest {
        peer_id: String,
        nickname: Option<String>,
    },
    FriendAdded {
        name: String,
    },
    Presence {
        peer: String,
        name: String,
        online: bool,
    },
    Warning {
        text: String,
    },
    Delivering {
        peer: String,
        name: String,
        pending: usize,
    },
    SessionUp {
        peer: String,
        name: String,
        incoming: bool,
    },
    SessionDown {
        peer: String,
        name: String,
    },
    ConnectFailed {
        peer: String,
        name: String,
        error: String,
    },
    /// Port değiştirme aralığı bu oturumda değişti (iki tarafta aynı adımdan itibaren).
    Interval {
        peer: String,
        interval_ms: u32,
    },
    /// Karşı taraf aralığı değiştirdi (birkaç adım sonra geçerli; son değiştiren kazanır).
    PeerInterval {
        peer: String,
        name: String,
        interval_ms: u32,
    },
    /// Oturum başladı: yol türü (`"direct"` / `"relay"`), karşı IP, adım aralığı.
    Started {
        peer: String,
        path: &'static str,
        peer_ip: String,
        relay: Option<String>,
        interval_ms: u32,
    },
    Message {
        peer: String,
        name: String,
        id: String,
        text: String,
        at_ms: u64,
        /// Teslimden sonra ömür (sn); 0 = süresiz.
        ttl_s: u32,
        /// Yanıtladığı mesaj (kimlik + alıntı).
        reply: Option<ReplyDto>,
        /// Silineceği an (ms, Unix; ömür makbuzla şimdi başlar).
        expires_ms: Option<u64>,
    },
    Delivered {
        peer: String,
        id: String,
        /// Silineceği an (ms, Unix).
        expires_ms: Option<u64>,
    },
    /// Karşı taraf dosya gönderiyor (Faz 5.6): kabul ya da ret.
    FileOffered {
        peer: String,
        name: String,
        fid: String,
        file: String,
        size: u64,
        /// `"file"` ya da `"voice"` (sesli mesaj: düğüm kendiliğinden alır).
        kind: &'static str,
        ttl_s: u32,
    },
    FileSending {
        peer: String,
        fid: String,
        file: String,
        size: u64,
        kind: &'static str,
    },
    FileProgress {
        peer: String,
        fid: String,
        incoming: bool,
        done: u64,
        size: u64,
    },
    FileDone {
        peer: String,
        fid: String,
        incoming: bool,
        file: String,
        /// Gelen dosyanın kaydedildiği yer.
        path: Option<String>,
    },
    FileFailed {
        peer: String,
        fid: String,
        incoming: bool,
        reason: String,
    },
    /// Ömrü dolan mesajlar silindi (Faz 5.2).
    Expired {
        peer: String,
        ids: Vec<String>,
    },
    /// Port değişti (her adımda).
    Step {
        peer: String,
        step: u64,
        transport: String,
        local_port: Option<u16>,
        peer_port: u16,
    },
    Silent {
        peer: String,
        silent: bool,
    },
    Emergency {
        peer: String,
        step: u64,
        level: u8,
    },
    /// Relay'e geçiş: `"requested"`, `"active"`, `"error"`.
    Relay {
        peer: String,
        state: &'static str,
        detail: Option<String>,
    },
    Closed {
        peer: String,
        reason: &'static str,
    },
    NetworkChanged,
    Woke {
        slept_s: u64,
    },
    Reconnecting {
        peer: String,
        name: String,
        attempt: u32,
    },
    ReconnectGaveUp {
        peer: String,
        name: String,
    },
    /// QR ile eşleşildi (Faz 4.4).
    Paired {
        peer: String,
        name: String,
    },
}

/// Gösterilecek QR daveti (`pair_offer` komutu).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PairOfferDto {
    pub uri: String,
    /// `<img src>` için `data:image/svg+xml;base64,...`
    pub qr_data_url: String,
    pub expires_ms: u64,
}

fn close_reason(r: CloseReason) -> &'static str {
    match r {
        CloseReason::Local => "local",
        CloseReason::Remote => "remote",
        CloseReason::IdleTimeout => "idle_timeout",
        CloseReason::BindFailed => "bind_failed",
        CloseReason::ProtocolError => "protocol_error",
        CloseReason::Expired => "expired",
    }
}

impl UiEvent {
    /// Düğüm olayından; arayüzü ilgilendirmeyenler (`None`) gönderilmez.
    pub fn from_node(e: &NodeEvent) -> Option<Self> {
        Some(match e {
            NodeEvent::Online { peer_id, nickname } => UiEvent::Online {
                peer_id: peer_id.to_string(),
                nickname: nickname.clone(),
            },
            NodeEvent::ServerLost(error) => UiEvent::ServerLost {
                error: error.clone(),
            },
            NodeEvent::ServerBack => UiEvent::ServerBack,
            NodeEvent::Stopped(reason) => UiEvent::Stopped {
                reason: reason.clone(),
            },
            NodeEvent::FriendRequest(p) => UiEvent::FriendRequest {
                peer_id: p.peer_id.clone(),
                nickname: p.nickname.clone(),
            },
            NodeEvent::FriendAdded { name, .. } => UiEvent::FriendAdded { name: name.clone() },
            NodeEvent::Presence { peer, name, online } => UiEvent::Presence {
                peer: peer.clone(),
                name: name.clone(),
                online: *online,
            },
            NodeEvent::Warning(text) | NodeEvent::UnknownRejected(text) => {
                UiEvent::Warning { text: text.clone() }
            }
            NodeEvent::Delivering {
                peer,
                name,
                pending,
            } => UiEvent::Delivering {
                peer: peer.clone(),
                name: name.clone(),
                pending: *pending,
            },
            NodeEvent::SessionUp {
                peer,
                name,
                incoming,
                ..
            } => UiEvent::SessionUp {
                peer: peer.clone(),
                name: name.clone(),
                incoming: *incoming,
            },
            NodeEvent::SessionDown { peer, name } => UiEvent::SessionDown {
                peer: peer.clone(),
                name: name.clone(),
            },
            NodeEvent::ConnectFailed { peer, name, error } => UiEvent::ConnectFailed {
                peer: peer.clone(),
                name: name.clone(),
                error: error.clone(),
            },
            NodeEvent::NetworkChanged { .. } => UiEvent::NetworkChanged,
            NodeEvent::Woke { slept } => UiEvent::Woke {
                slept_s: slept.as_secs(),
            },
            NodeEvent::Reconnecting {
                peer,
                name,
                attempt,
            } => UiEvent::Reconnecting {
                peer: peer.clone(),
                name: name.clone(),
                attempt: *attempt,
            },
            NodeEvent::ReconnectGaveUp { peer, name } => UiEvent::ReconnectGaveUp {
                peer: peer.clone(),
                name: name.clone(),
            },
            NodeEvent::Paired { peer, name } => UiEvent::Paired {
                peer: peer.clone(),
                name: name.clone(),
            },
            NodeEvent::Expired { peer, ids } => UiEvent::Expired {
                peer: peer.clone(),
                ids: ids.iter().map(id_hex).collect(),
            },
            NodeEvent::Session { peer, name, event } => {
                return Self::from_session(peer, name, event)
            }
        })
    }

    fn from_session(peer: &str, name: &str, e: &SessionEvent) -> Option<Self> {
        let peer = peer.to_string();
        Some(match e {
            SessionEvent::Started {
                peer_ip,
                relay,
                interval_ms,
                ..
            } => UiEvent::Started {
                peer,
                path: if relay.is_some() { "relay" } else { "direct" },
                peer_ip: peer_ip.to_string(),
                relay: relay.map(|r| r.to_string()),
                interval_ms: *interval_ms,
            },
            SessionEvent::Message {
                id,
                text,
                sent_at_ms,
                ttl_s,
                reply,
                new: true,
            } => UiEvent::Message {
                peer,
                name: name.to_string(),
                id: id_hex(id),
                text: text.clone(),
                at_ms: *sent_at_ms,
                ttl_s: *ttl_s,
                reply: reply.as_ref().map(ReplyDto::from),
                expires_ms: (*ttl_s > 0).then(|| now_ms() + u64::from(*ttl_s) * 1000),
            },
            SessionEvent::Legacy(text) => UiEvent::Message {
                peer,
                name: name.to_string(),
                id: String::new(),
                text: text.clone(),
                ttl_s: 0,
                reply: None,
                expires_ms: None,
                at_ms: hop_app::messages::now_ms(),
            },
            SessionEvent::Delivered { id, expires_ms, .. } => UiEvent::Delivered {
                peer,
                id: id_hex(id),
                expires_ms: *expires_ms,
            },
            SessionEvent::Step {
                step,
                transport,
                local_port,
                peer_port,
            } => UiEvent::Step {
                peer,
                step: *step,
                transport: format!("{transport:?}").to_lowercase(),
                local_port: *local_port,
                peer_port: *peer_port,
            },
            SessionEvent::Silent(s) => UiEvent::Silent { peer, silent: *s },
            SessionEvent::Emergency { step, level, .. } => UiEvent::Emergency {
                peer,
                step: *step,
                level: *level,
            },
            SessionEvent::Relay(n) => match n {
                WanNotice::RelayRequested => UiEvent::Relay {
                    peer,
                    state: "requested",
                    detail: None,
                },
                WanNotice::RelayActive(s) => UiEvent::Relay {
                    peer,
                    state: "active",
                    detail: Some(s.to_string()),
                },
                WanNotice::RelayError(e) => UiEvent::Relay {
                    peer,
                    state: "error",
                    detail: Some(e.clone()),
                },
            },
            SessionEvent::Closed(r) => UiEvent::Closed {
                peer,
                reason: close_reason(*r),
            },
            SessionEvent::Config(ConfigEvent::Applied {
                changes:
                    ConfigChanges {
                        interval_ms: Some(i),
                        ..
                    },
                ..
            }) => UiEvent::Interval {
                peer,
                interval_ms: *i,
            },
            SessionEvent::Config(ConfigEvent::PeerProposed {
                changes:
                    ConfigChanges {
                        interval_ms: Some(i),
                        ..
                    },
                ..
            }) => UiEvent::PeerInterval {
                peer,
                name: name.to_string(),
                interval_ms: *i,
            },
            // Tekrar gelen mesaj, kuyruk bilgisi, anahtar yenileme vb.: arayüz göstermez.
            SessionEvent::Message { new: false, .. }
            | SessionEvent::PendingResent(_)
            | SessionEvent::DeliverTimeout(_)
            | SessionEvent::Rekeyed { .. }
            | SessionEvent::Config(_)
            | SessionEvent::BadMessage(_) => return None,
            SessionEvent::FileOffered {
                fid,
                name: file,
                size,
                kind,
                ttl_s,
            } => UiEvent::FileOffered {
                peer,
                name: name.to_string(),
                fid: id_hex(fid),
                file: file.clone(),
                size: *size,
                kind: kind_name(*kind),
                ttl_s: *ttl_s,
            },
            SessionEvent::FileSending {
                fid,
                name: file,
                size,
                kind,
            } => UiEvent::FileSending {
                peer,
                fid: id_hex(fid),
                file: file.clone(),
                size: *size,
                kind: kind_name(*kind),
            },
            SessionEvent::FileProgress {
                fid,
                incoming,
                done,
                size,
            } => UiEvent::FileProgress {
                peer,
                fid: id_hex(fid),
                incoming: *incoming,
                done: *done,
                size: *size,
            },
            SessionEvent::FileDone {
                fid,
                incoming,
                name: file,
                path,
            } => UiEvent::FileDone {
                peer,
                fid: id_hex(fid),
                incoming: *incoming,
                file: file.clone(),
                path: path.as_ref().map(|p| p.display().to_string()),
            },
            SessionEvent::FileFailed {
                fid,
                incoming,
                reason,
            } => UiEvent::FileFailed {
                peer,
                fid: id_hex(fid),
                incoming: *incoming,
                reason: reason.clone(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn j<T: Serialize>(v: &T) -> serde_json::Value {
        serde_json::to_value(v).unwrap()
    }

    /// Arayüzün dayandığı biçimler (değişirse arayüz de güncellenmeli).
    #[test]
    fn event_contract() {
        assert_eq!(
            j(&UiEvent::Message {
                peer: "P".into(),
                name: "ali".into(),
                id: "ab".into(),
                text: "merhaba".into(),
                at_ms: 5,
                ttl_s: 300,
                reply: Some(ReplyDto {
                    id: "cd".into(),
                    snippet: "selam".into(),
                }),
                expires_ms: Some(9),
            }),
            json!({"type": "message", "peer": "P", "name": "ali", "id": "ab", "text": "merhaba", "at_ms": 5,
                   "ttl_s": 300, "reply": {"id": "cd", "snippet": "selam"}, "expires_ms": 9})
        );
        assert_eq!(
            j(&UiEvent::Step {
                peer: "P".into(),
                step: 7,
                transport: "udp".into(),
                local_port: Some(40000),
                peer_port: 41000,
            }),
            json!({"type": "step", "peer": "P", "step": 7, "transport": "udp", "local_port": 40000, "peer_port": 41000})
        );
        assert_eq!(j(&UiEvent::ServerBack), json!({"type": "server_back"}));
        assert_eq!(
            j(&UiEvent::Relay {
                peer: "P".into(),
                state: "active",
                detail: Some("1.2.3.4:3478".into()),
            }),
            json!({"type": "relay", "peer": "P", "state": "active", "detail": "1.2.3.4:3478"})
        );
        assert_eq!(
            j(&UiEvent::Closed {
                peer: "P".into(),
                reason: close_reason(CloseReason::IdleTimeout),
            }),
            json!({"type": "closed", "peer": "P", "reason": "idle_timeout"})
        );
        assert_eq!(
            j(&UiEvent::Interval {
                peer: "P".into(),
                interval_ms: 15_000,
            }),
            json!({"type": "interval", "peer": "P", "interval_ms": 15000})
        );
        assert_eq!(
            j(&UiEvent::PeerInterval {
                peer: "P".into(),
                name: "ali".into(),
                interval_ms: 5_000,
            }),
            json!({"type": "peer_interval", "peer": "P", "name": "ali", "interval_ms": 5000})
        );
    }

    #[test]
    fn reply_in_parses_and_truncates() {
        let r = ReplyIn {
            id: "ab".repeat(16),
            text: "ş".repeat(300),
        }
        .into_reply()
        .unwrap();
        assert_eq!(r.id, [0xab; 16]);
        assert_eq!(r.snippet.chars().count(), hop_core::app::MAX_SNIPPET_CHARS);
        for bad in ["", "zz", &"ab".repeat(15)] {
            assert!(ReplyIn {
                id: bad.into(),
                text: "x".into()
            }
            .into_reply()
            .is_err());
        }
        let v: ReplyIn = serde_json::from_value(json!({"id": "00", "text": "t"})).unwrap();
        assert_eq!(v.text, "t");
    }

    #[test]
    fn history_dto() {
        let h = history(vec![
            HistMsg {
                id: [2; 16],
                incoming: false,
                text: "ilk".into(),
                at_ms: 10,
                status: Some(OutStatus::Delivered),
                reply: None,
                ttl_s: 300,
                expires_ms: Some(310_010),
            },
            HistMsg {
                id: [1; 16],
                incoming: true,
                text: "gelen".into(),
                at_ms: 20,
                status: None,
                reply: Some(hop_core::app::Reply::new([2; 16], "ilk")),
                ttl_s: 300,
                expires_ms: Some(320_000),
            },
        ]);
        assert_eq!(
            j(&h[0]),
            json!({"id": "02".repeat(16), "dir": "out", "text": "ilk", "at_ms": 10, "status": "delivered",
                   "reply": null, "expires_ms": 310010})
        );
        assert_eq!(
            j(&h[1]),
            json!({"id": "01".repeat(16), "dir": "in", "text": "gelen", "at_ms": 20, "status": null,
                   "reply": {"id": "02".repeat(16), "snippet": "ilk"}, "expires_ms": 320000})
        );
        assert_eq!(
            j(&UiEvent::FileProgress {
                peer: "P".into(),
                fid: "ab".into(),
                incoming: true,
                done: 5,
                size: 10
            }),
            json!({"type": "file_progress", "peer": "P", "fid": "ab", "incoming": true, "done": 5, "size": 10})
        );
        assert_eq!(
            j(&UiEvent::FileDone {
                peer: "P".into(),
                fid: "ab".into(),
                incoming: true,
                file: "a.txt".into(),
                path: Some("/x/a.txt".into())
            }),
            json!({"type": "file_done", "peer": "P", "fid": "ab", "incoming": true, "file": "a.txt", "path": "/x/a.txt"})
        );
        assert_eq!(
            j(&UiEvent::Expired {
                peer: "P".into(),
                ids: vec!["ab".into()]
            }),
            json!({"type": "expired", "peer": "P", "ids": ["ab"]})
        );
    }
}
