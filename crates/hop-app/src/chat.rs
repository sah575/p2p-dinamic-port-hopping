//! Tek bir oturumun yürütülmesi (Faz 4.1; önceden CLI'deki `run_chat` / `chat_loop`).
//!
//! Arayüzden bağımsızdır: komutlar [`SessionCtl`] ile gelir, her şey [`SessionEvent`] olarak
//! bildirilir. Uygulama mesajları (`AppMsg`: TEXT, RECEIPT) posta kutusuna işlenir:
//! oturum başında makbuzu gelmemiş mesajlar yeniden gönderilir, gelen her mesaja makbuz
//! dönülür, gelen makbuzlar giden kutusunda ✓✓ yapılır.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::{bail, Result};
use hop_core::app::{AppMsg, FileId, FileKind, MsgId, Reply};
use hop_core::config::Mode;
use hop_core::control::{ConfigChanges, Transport};
use hop_core::session::{CloseReason, ConfigEvent, ProposeError, Session, Status};
use hop_net::driver::{self, Command, Event};
use hop_net::lan::Connected;
use hop_net::MonoClock;
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot};

use crate::files::{self, Action, Prepared, Transfers};
use crate::messages::{Draft, Mailbox, OutItem};
use crate::wan::{Wan, WanCtl, WanNotice};

/// Teslim kipinde makbuzlar en fazla bu kadar beklenir.
pub const DELIVER_TIMEOUT: Duration = Duration::from_secs(20);
/// Teslim kipinde kendi makbuzlarımız bitince karşının da kuyruğunu göndermesi için kısa bir
/// süre daha açık kalınır (karşı taraf da oturum başında kendi bekleyenlerini yollar).
const DELIVER_GRACE: Duration = Duration::from_millis(1500);

/// Oturumun amacı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatMode {
    /// Sohbet: kapatılana kadar açık.
    Chat,
    /// Yalnızca bekleyen mesajları teslim et; makbuzlar gelince (ya da süre dolunca) kapan.
    Deliver,
}

/// Oturum seçenekleri.
#[derive(Debug, Clone, Copy)]
pub struct SessionOpts {
    /// Anahtar yenileme aralığı (sn; yenilemeyi A tarafı başlatır).
    pub rekey_interval_s: u64,
}

impl Default for SessionOpts {
    fn default() -> Self {
        Self {
            rekey_interval_s: 1800,
        }
    }
}

/// Oturuma komutlar.
pub enum SessionCmd {
    /// Metin mesajı (makbuz gelene kadar giden kutusunda ✓).
    Send {
        draft: Draft,
        reply: oneshot::Sender<Result<MsgId>>,
    },
    Status(oneshot::Sender<Status>),
    Propose(
        ConfigChanges,
        oneshot::Sender<std::result::Result<(u32, u64), ProposeError>>,
    ),
    /// Ağ değişti (Faz 4.2).
    NetworkChanged,
    /// Dosya gönder (Faz 5.5); cevap: aktarım kimliği (teklif gidince).
    SendFile {
        path: PathBuf,
        kind: FileKind,
        ttl_s: u32,
        reply: oneshot::Sender<Result<FileId>>,
    },
    /// Gelen dosyayı `dest`'e kaydetmek üzere kabul et.
    AcceptFile {
        fid: FileId,
        dest: PathBuf,
        reply: oneshot::Sender<Result<()>>,
    },
    RejectFile(FileId),
    CancelFile(FileId),
    Close,
    /// Test: CLOSE göndermeden bırak (çökme / kaybolan kapanış paketi benzetimi).
    #[doc(hidden)]
    Abandon,
}

/// Oturumdan bildirimler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Oturum başladı.
    Started {
        peer: hop_core::identity::PeerId,
        /// Sunucu üzerinden kuruldu (LAN değil).
        wan: bool,
        mode: Mode,
        interval_ms: u32,
        peer_ip: IpAddr,
        /// Relay modunda TURN sunucusu.
        relay: Option<SocketAddr>,
    },
    /// Oturum başında makbuzu gelmemiş bu kadar mesaj yeniden gönderildi.
    PendingResent(usize),
    /// Gelen mesaj. `new`: daha önce alınmamış (yeniden gönderimde tekrar gelebilir).
    Message {
        id: MsgId,
        text: String,
        sent_at_ms: u64,
        /// Teslimden sonra ömür (sn); 0 = süresiz (eski sürüm).
        ttl_s: u32,
        /// Yanıtladığı mesaj.
        reply: Option<Reply>,
        new: bool,
    },
    /// Eski sürümden gelen yalın metin.
    Legacy(String),
    /// Gönderdiğimiz mesaj karşıya ulaştı (makbuz). `text`: giden kutusundaki metin.
    Delivered {
        id: MsgId,
        text: Option<String>,
        /// Mesajın iki tarafta silineceği an (ömrü varsa; Faz 5.2).
        expires_ms: Option<u64>,
    },
    /// Teslim kipinde bu kadar mesajın makbuzu süresinde gelmedi.
    DeliverTimeout(usize),
    Step {
        step: u64,
        transport: Transport,
        local_port: Option<u16>,
        peer_port: u16,
    },
    Silent(bool),
    Emergency {
        step: u64,
        level: u8,
        initiated_by_us: bool,
    },
    Rekeyed {
        step: u64,
        epoch: u32,
    },
    Config(ConfigEvent),
    Relay(WanNotice),
    /// Karşı taraf dosya gönderiyor (kabul ya da ret bekleniyor; Faz 5.5).
    FileOffered {
        fid: FileId,
        name: String,
        size: u64,
        kind: FileKind,
        ttl_s: u32,
    },
    /// Dosya teklifimiz gitti.
    FileSending {
        fid: FileId,
        name: String,
        size: u64,
        kind: FileKind,
    },
    /// Aktarım ilerlemesi (yüzde adımlarıyla).
    FileProgress {
        fid: FileId,
        incoming: bool,
        done: u64,
        size: u64,
    },
    /// Aktarım bitti; gelen dosyanın kaydedildiği yer.
    FileDone {
        fid: FileId,
        incoming: bool,
        name: String,
        path: Option<PathBuf>,
    },
    FileFailed {
        fid: FileId,
        incoming: bool,
        reason: String,
    },
    /// Çözülemeyen uygulama mesajı (uyarı).
    BadMessage(String),
    Closed(CloseReason),
}

/// Çalışan bir oturumun tutamağı.
#[derive(Clone)]
pub struct SessionCtl {
    cmds: mpsc::Sender<SessionCmd>,
}

impl std::fmt::Debug for SessionCtl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCtl")
            .field("closed", &self.cmds.is_closed())
            .finish()
    }
}

impl SessionCtl {
    /// Varsayılan ömürle, yanıtsız metin.
    pub async fn send(&self, text: &str) -> Result<MsgId> {
        self.send_draft(Draft::new(text)).await
    }

    pub async fn send_draft(&self, draft: Draft) -> Result<MsgId> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(SessionCmd::Send { draft, reply: tx })
            .await
            .map_err(|_| anyhow::anyhow!("oturum kapandı"))?;
        rx.await.map_err(|_| anyhow::anyhow!("oturum kapandı"))?
    }

    pub async fn status(&self) -> Option<Status> {
        let (tx, rx) = oneshot::channel();
        self.cmds.send(SessionCmd::Status(tx)).await.ok()?;
        rx.await.ok()
    }

    pub async fn propose(
        &self,
        changes: ConfigChanges,
    ) -> Option<std::result::Result<(u32, u64), ProposeError>> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(SessionCmd::Propose(changes, tx))
            .await
            .ok()?;
        rx.await.ok()
    }

    pub async fn close(&self) {
        let _ = self.cmds.send(SessionCmd::Close).await;
    }

    /// Ağ değişti: yol hemen sınanır (Faz 4.2).
    pub async fn network_changed(&self) {
        let _ = self.cmds.send(SessionCmd::NetworkChanged).await;
    }

    /// Dosya gönderir (özet hesaplanıp teklif gidince döner).
    pub async fn send_file(&self, path: PathBuf, kind: FileKind, ttl_s: u32) -> Result<FileId> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(SessionCmd::SendFile {
                path,
                kind,
                ttl_s,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("oturum kapandı"))?;
        rx.await.map_err(|_| anyhow::anyhow!("oturum kapandı"))?
    }

    pub async fn accept_file(&self, fid: FileId, dest: PathBuf) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(SessionCmd::AcceptFile {
                fid,
                dest,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("oturum kapandı"))?;
        rx.await.map_err(|_| anyhow::anyhow!("oturum kapandı"))?
    }

    /// Test: oturumu karşıya haber vermeden bırakır (çökme benzetimi).
    #[doc(hidden)]
    pub async fn abandon(&self) {
        let _ = self.cmds.send(SessionCmd::Abandon).await;
    }

    pub async fn reject_file(&self, fid: FileId) {
        let _ = self.cmds.send(SessionCmd::RejectFile(fid)).await;
    }

    pub async fn cancel_file(&self, fid: FileId) {
        let _ = self.cmds.send(SessionCmd::CancelFile(fid)).await;
    }

    pub fn is_closed(&self) -> bool {
        self.cmds.is_closed()
    }
}

/// Oturumu arka planda başlatır.
pub fn start(
    c: Connected,
    clock: MonoClock,
    opts: SessionOpts,
    mailbox: Mailbox,
    mode: ChatMode,
    wan: Option<Wan>,
) -> Result<(SessionCtl, mpsc::UnboundedReceiver<SessionEvent>)> {
    let e = c.established;
    if e.params.mode == Mode::Tcp && !e.remote_caps.tcp_direct {
        bail!("TCP modu seçildi ama karşı taraf doğrudan TCP desteklemiyor");
    }
    let peer_id = e.remote_peer_id.to_string();
    let mut session = Session::new(
        &e.secret,
        e.local_index,
        e.params,
        c.peer_ip,
        c.epoch_ms,
        clock.now_ms(),
    );
    // K1: sunucu üzerinden kurulan oturumda TCP yalnızca doğrudan erişilen yolda (LAN,
    // global IPv6). Genel IPv4 bir NAT'ın dış adresi olabilir; AUTO orada TCP seçerse yol
    // kurulamaz (gerçek WAN denemesinde görüldü).
    let tcp_ok =
        e.remote_caps.tcp_direct && (wan.is_none() || hop_core::probe::is_direct_path(c.peer_ip));
    session.set_tcp_allowed(tcp_ok);
    session.set_rekey_interval(opts.rekey_interval_s.saturating_mul(1000));
    let (dopts, link, sig) = match wan {
        Some(w) => (w.opts, Some(w.link), Some(w.sig)),
        None => (driver::DriverOptions::default(), None, None),
    };
    let relay = dopts.relay.as_ref().map(|r| r.server);
    if link.is_some() {
        // Sunucu üzerinden kurulan oturum: WAN acil durumu sinyal bağından (3.8).
        session.set_signal(true);
    }
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let _ = ev_tx.send(SessionEvent::Started {
        peer: e.remote_peer_id,
        wan: link.is_some(),
        mode: e.params.mode,
        interval_ms: e.params.interval_ms,
        peer_ip: c.peer_ip,
        relay,
    });
    let handle = driver::spawn_with(session, c.peer_ip, clock, dopts);
    let (notice_tx, notice_rx) = mpsc::unbounded_channel();
    let wan_ctl = match (link, sig) {
        (Some(l), Some(sig)) => Some(WanCtl::new(
            l,
            sig,
            handle.commands.clone(),
            relay.is_some(),
            notice_tx,
        )),
        _ => None,
    };
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    tokio::spawn(run(
        handle,
        peer_id,
        mailbox,
        mode,
        wan_ctl,
        notice_rx,
        cmd_rx,
        ev_tx,
        relay.is_some(),
    ));
    Ok((SessionCtl { cmds: cmd_tx }, ev_rx))
}

#[allow(clippy::too_many_arguments)]
async fn run(
    mut h: driver::SessionHandle,
    peer_id: String,
    mailbox: Mailbox,
    mode: ChatMode,
    mut wan: Option<WanCtl>,
    mut notices: mpsc::UnboundedReceiver<WanNotice>,
    mut cmds: mpsc::Receiver<SessionCmd>,
    out: mpsc::UnboundedSender<SessionEvent>,
    on_relay: bool,
) {
    let emit = |e: SessionEvent| {
        let _ = out.send(e);
    };
    // Dosya aktarımları (Faz 5.5): özet arka planda hesaplanır, sonuç buraya döner.
    let mut files = Transfers::new(on_relay);
    type Ready = (Result<Prepared>, oneshot::Sender<Result<FileId>>);
    let (prep_tx, mut prep_rx) = mpsc::unbounded_channel::<Ready>();
    async fn apply(
        files: &mut Transfers,
        commands: &mpsc::Sender<Command>,
        out: &mpsc::UnboundedSender<SessionEvent>,
    ) {
        for a in files.take() {
            match a {
                Action::Send(b) => {
                    commands.send(Command::Send(b)).await.ok();
                }
                Action::Emit(e) => {
                    let _ = out.send(e);
                }
            }
        }
    }
    // Oturum başında bu kişi için bekleyen (makbuzu gelmemiş) mesajları gönder.
    let mut awaiting: HashSet<MsgId> = HashSet::new();
    match mailbox.undelivered(&peer_id) {
        Ok(pending) => {
            for m in &pending {
                h.commands
                    .send(Command::Send(m.to_msg().encode()))
                    .await
                    .ok();
                awaiting.insert(m.id);
            }
            let ids: Vec<MsgId> = pending.iter().map(|m| m.id).collect();
            if let Err(e) = mailbox.mark_sent(&peer_id, &ids) {
                tracing::warn!("giden kutusu güncellenemedi: {e:#}");
            }
            if !pending.is_empty() {
                emit(SessionEvent::PendingResent(pending.len()));
            }
        }
        Err(e) => tracing::warn!("giden kutusu okunamadı: {e:#}"),
    }
    let deliver_deadline = tokio::time::Instant::now() + DELIVER_TIMEOUT;
    let mut close_at = (mode == ChatMode::Deliver && awaiting.is_empty())
        .then(|| tokio::time::Instant::now() + DELIVER_GRACE);
    let mut cmds_open = true;

    loop {
        tokio::select! {
            _ = async { tokio::time::sleep_until(close_at.expect("koşul")).await }, if close_at.is_some() => {
                close_at = None;
                h.commands.send(Command::Close).await.ok();
            }
            _ = tokio::time::sleep_until(deliver_deadline), if mode == ChatMode::Deliver && !awaiting.is_empty() => {
                emit(SessionEvent::DeliverTimeout(awaiting.len()));
                awaiting.clear();
                h.commands.send(Command::Close).await.ok();
            }
            Some(n) = notices.recv() => {
                if matches!(n, WanNotice::RelayActive(_)) {
                    files.set_relay(true);
                    apply(&mut files, &h.commands, &out).await;
                }
                emit(SessionEvent::Relay(n))
            }
            Some((prepared, reply)) = prep_rx.recv() => {
                let r = prepared.and_then(|p| {
                    let fid = p.fid;
                    files.offer(p).map(|_| fid)
                });
                apply(&mut files, &h.commands, &out).await;
                let _ = reply.send(r);
            }
            cmd = cmds.recv(), if cmds_open => match cmd {
                Some(SessionCmd::Send { draft, reply }) => {
                    match mailbox.record_sent(&peer_id, &draft) {
                        Ok(item) => {
                            h.commands.send(Command::Send(item.to_msg().encode())).await.ok();
                            let _ = reply.send(Ok(item.id));
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
                Some(SessionCmd::Status(reply)) => {
                    h.commands.send(Command::Status(reply)).await.ok();
                }
                Some(SessionCmd::Propose(changes, reply)) => {
                    h.commands.send(Command::ProposeConfig(changes, reply)).await.ok();
                }
                Some(SessionCmd::Close) => {
                    h.commands.send(Command::Close).await.ok();
                }
                Some(SessionCmd::Abandon) => {
                    h.task.abort();
                    emit(SessionEvent::Closed(CloseReason::Local));
                    return;
                }
                Some(SessionCmd::NetworkChanged) => {
                    h.commands.send(Command::NetworkChanged).await.ok();
                }
                Some(SessionCmd::SendFile { path, kind, ttl_s, reply }) => {
                    if mode != ChatMode::Chat {
                        let _ = reply.send(Err(anyhow::anyhow!("bu oturumda dosya gönderilemez")));
                    } else {
                        let tx = prep_tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let _ = tx.send((files::prepare(&path, kind, ttl_s), reply));
                        });
                    }
                }
                Some(SessionCmd::AcceptFile { fid, dest, reply }) => {
                    let r = files.accept(fid, &dest);
                    apply(&mut files, &h.commands, &out).await;
                    let _ = reply.send(r);
                }
                Some(SessionCmd::RejectFile(fid)) => {
                    files.reject(fid);
                    apply(&mut files, &h.commands, &out).await;
                }
                Some(SessionCmd::CancelFile(fid)) => {
                    files.cancel(fid);
                    apply(&mut files, &h.commands, &out).await;
                }
                // Tüm tutamaçlar bırakıldı: oturum kendi kendine (teslim kipi) ya da karşı
                // kapatana kadar sürer.
                None => cmds_open = false,
            },
            ev = h.events.recv() => {
                if let (Some(w), Some(e)) = (wan.as_mut(), ev.as_ref()) {
                    w.on_event(e);
                }
                match ev {
                    Some(Event::Message(m)) => match AppMsg::decode(&m) {
                        Ok(AppMsg::Text { id, sent_at_ms, ttl_s, reply, text }) => {
                            // İçerik saklanmaz; yalnızca kimlik (yeniden gönderimde çift göstermemek için).
                            let new = match mailbox.mark_seen(&peer_id, &id) {
                                Ok(n) => n,
                                Err(e) => {
                                    tracing::warn!("görülen mesaj kaydedilemedi: {e:#}");
                                    true
                                }
                            };
                            h.commands.send(Command::Send(AppMsg::Receipt { id }.encode())).await.ok();
                            if let Some(t) = close_at.as_mut() {
                                *t = tokio::time::Instant::now() + DELIVER_GRACE;
                            }
                            emit(SessionEvent::Message { id, text, sent_at_ms, ttl_s, reply, new });
                        }
                        Ok(AppMsg::Receipt { id }) => {
                            let item = mailbox.mark_delivered(&peer_id, &id).ok().flatten();
                            let was_waiting = awaiting.remove(&id);
                            emit(SessionEvent::Delivered { id, expires_ms: item.as_ref().and_then(OutItem::expires_ms), text: item.map(|i| i.text) });
                            if was_waiting && mode == ChatMode::Deliver && awaiting.is_empty() {
                                close_at = Some(tokio::time::Instant::now() + DELIVER_GRACE);
                            }
                        }
                        Ok(AppMsg::File(m)) => {
                            files.on_msg(m);
                            apply(&mut files, &h.commands, &out).await;
                        }
                        Ok(AppMsg::Legacy(t)) => emit(SessionEvent::Legacy(t)),
                        Err(e) => emit(SessionEvent::BadMessage(e.to_string())),
                    },
                    Some(Event::StepStarted { step, transport, local_port, peer_port }) => {
                        emit(SessionEvent::Step { step, transport, local_port, peer_port })
                    }
                    Some(Event::PeerSilent(s)) => emit(SessionEvent::Silent(s)),
                    Some(Event::Emergency { step, level, initiated_by_us }) => {
                        emit(SessionEvent::Emergency { step, level, initiated_by_us })
                    }
                    Some(Event::Rekeyed { step, epoch }) => emit(SessionEvent::Rekeyed { step, epoch }),
                    Some(Event::Config(c)) => emit(SessionEvent::Config(c)),
                    Some(Event::LocalCandidates { step, candidates }) => {
                        tracing::debug!("adım {step} yerel adayları: {candidates:?}");
                    }
                    Some(Event::Signal(_) | Event::NeedRelay | Event::RelayFailed) => {}
                    Some(Event::Closed(reason)) => {
                        files.close();
                        apply(&mut files, &h.commands, &out).await;
                        emit(SessionEvent::Closed(reason));
                        return;
                    }
                    None => {
                        files.close();
                        apply(&mut files, &h.commands, &out).await;
                        emit(SessionEvent::Closed(CloseReason::Local));
                        return;
                    }
                }
            }
        }
    }
}
