//! Çevrimiçi düğüm (Faz 4.1, `docs/FAZ4-PLAN.md` §4.1).
//!
//! Sunucuya bağlı kalır ve **aynı anda birden çok kişiyle** oturum yönetir:
//!
//! - arkadaşlardan gelen bağlantıları kabul eder (kişi listesinde olmayanı reddeder);
//! - kişi başına en fazla bir oturum: zaten oturum varsa ya da kurulurken ikinci istek
//!   gelirse `peer_id`'si büyük olan taraf geri çekilir (iki taraf aynı anda bağlanınca
//!   kilitlenmez; önceki `establish` kuralı);
//! - arkadaş çevrimiçi olunca kuyruktaki mesajları teslim eder (teslim kipi, makbuzlar
//!   gelince kapanır);
//! - mesaj gönderilirken oturum varsa ondan, yoksa kuyruğa alır ve karşı çevrimiçiyse bağlanır.
//!
//! Arayüz [`Node`] ile komut gönderir, [`NodeEvent`] akışını dinler. `Store` her işlemde
//! klasörden yeniden okunur (CLI komutlarıyla aynı anda değişebilir).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use hop_core::handshake::LocalHello;
use hop_core::identity::{Identity, PeerId, PublicIdentity};
use hop_net::lan::Connected;
use hop_net::rendezvous::{Incoming, Rendezvous, SignalLink, WanError};
use hop_net::signaling::{ConnState, Event as SigEvent, SignalClient};
use hop_net::MonoClock;
use hop_proto::msg::PeerInfo;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::chat::{self, ChatMode, SessionCtl, SessionEvent, SessionOpts};
use crate::messages::{id_hex, now_ms, Draft, Mailbox, OutItem, Status};
use crate::netwatch::NetChange;
use crate::store::Store;
use crate::wan::{self, NatPlan, Wan};
use hop_core::app::MsgId;
use hop_core::control::ConfigChanges;
use hop_core::session::{CloseReason, ConfigEvent, ProposeError};
use zeroize::Zeroize;

/// Düğüm seçenekleri.
#[derive(Clone)]
pub struct NodeOpts {
    /// Oturum parametreleri (adım aralığı, taşıma modu); `caps.ipv6` kendiliğinden açılır.
    pub hello: LocalHello,
    pub session: SessionOpts,
    /// Arkadaşlardan gelen bağlantılar kabul edilsin mi (`hop online`, masaüstü: evet).
    pub accept_incoming: bool,
    /// Arkadaş çevrimiçi olunca kuyruktakiler kendiliğinden teslim edilsin mi.
    pub auto_deliver: bool,
    /// Ağ değişimi ve uyku/uyanma kendiliğinden izlensin mi ([`crate::netwatch`]). Kapalıysa
    /// kabuk [`Node::network_changed`] ile bildirir (testler, işletim sistemi bildirimleri).
    pub watch_network: bool,
    /// Gönderilen mesajların teslimden sonraki ömrü (sn; Faz 5, K12). 0 = süresiz.
    pub msg_ttl_s: u32,
    /// Verilirse gelen dosyalar sormadan bu klasöre kaydedilir (CLI `--accept-files`);
    /// yoksa `FileOffered` olayıyla arayüz sorar (Faz 5.5).
    pub accept_files_dir: Option<PathBuf>,
}

/// Kopan sohbetin yeniden kurulması için en fazla deneme (1, 2, 4, 8, 16, 30… sn arayla).
const RECONNECT_TRIES: u32 = 8;
/// Ağ değişince sinyal bağlantısının sınanma süresi.
const SIGNAL_CHECK: std::time::Duration = std::time::Duration::from_secs(3);

/// Sohbet geçmişindeki bir mesaj (Faz 5.2). Gelenler yalnızca bellekte, gidenler şifreli
/// giden kutusunda; ömrü dolunca ya da uygulamadan çıkınca silinir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistMsg {
    pub id: MsgId,
    pub incoming: bool,
    pub text: String,
    /// Gönderenin yazdığı an (Unix ms).
    pub at_ms: u64,
    /// Giden mesajın durumu.
    pub status: Option<Status>,
    pub reply: Option<hop_core::app::Reply>,
    pub ttl_s: u32,
    /// Silineceği an (Unix ms); `None`: henüz başlamadı (teslim bekleniyor) ya da süresiz.
    pub expires_ms: Option<u64>,
}

impl HistMsg {
    fn outgoing(o: &OutItem) -> Self {
        Self {
            id: o.id,
            incoming: false,
            text: o.text.clone(),
            at_ms: o.created_ms,
            status: Some(o.status),
            reply: o.reply.clone(),
            ttl_s: o.ttl_s,
            expires_ms: o.expires_ms(),
        }
    }
}

/// Düğümden bildirimler.
#[derive(Debug, Clone)]
pub enum NodeEvent {
    /// Sunucuya bağlanıldı ve arkadaş listesi eşitlendi.
    Online {
        peer_id: PeerId,
        nickname: Option<String>,
    },
    ServerLost(String),
    ServerBack,
    /// Sunucu oturumu kalıcı olarak durdu (başka yerden girildi, kimlik reddi…); düğüm biter.
    Stopped(String),
    FriendRequest(PeerInfo),
    /// Arkadaşlık kabul edildi ve kişi sabitlendi (`name`: kişi listesindeki ad).
    FriendAdded {
        name: String,
        info: PeerInfo,
    },
    Presence {
        peer: String,
        name: String,
        online: bool,
    },
    /// Uyarı (ör. sunucunun bildirdiği kimlik kişi listesindekiyle uyuşmuyor).
    Warning(String),
    /// Kişi listesinde olmayan biri bağlanmak istedi, reddedildi.
    UnknownRejected(String),
    /// Kuyruktaki mesajlar için bağlanılıyor.
    Delivering {
        peer: String,
        name: String,
        pending: usize,
    },
    SessionUp {
        peer: String,
        name: String,
        mode: ChatMode,
        incoming: bool,
    },
    Session {
        peer: String,
        name: String,
        event: SessionEvent,
    },
    SessionDown {
        peer: String,
        name: String,
    },
    /// Bağlantı kurulamadı (gelen ya da giden).
    ConnectFailed {
        peer: String,
        name: String,
        error: String,
    },
    /// Ağ değişti (Faz 4.2): oturumlar yollarını hemen sınıyor.
    NetworkChanged {
        before: Vec<std::net::IpAddr>,
        after: Vec<std::net::IpAddr>,
    },
    /// Cihaz uyudu ve uyandı: oturumlar yeniden kuruluyor.
    Woke {
        slept: std::time::Duration,
    },
    /// Kopan sohbet yeniden kuruluyor (`attempt`: kaçıncı deneme).
    Reconnecting {
        peer: String,
        name: String,
        attempt: u32,
    },
    /// Yeniden kurma denemeleri tükendi.
    ReconnectGaveUp {
        peer: String,
        name: String,
    },
    /// QR ile eşleşildi (Faz 4.4): karşı taraf kodumuzu kullandı, istek kendiliğinden kabul
    /// edildi ve kişi doğrulanmış kaydedildi.
    Paired {
        peer: String,
        name: String,
    },
    /// Ömrü dolan mesajlar iki tarafta da silindi (Faz 5.2); arayüz kaldırır.
    Expired {
        peer: String,
        ids: Vec<MsgId>,
    },
}

/// [`Node::send`] sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// Açık oturumdan gönderildi; makbuz `Session { Delivered }` ile gelir.
    Sent(MsgId),
    /// Kuyruğa alındı; karşı çevrimiçiyse teslim için bağlanılıyor.
    Queued { delivering: bool },
}

enum NodeCmd {
    Connect {
        peer: String,
        mode: ChatMode,
        reply: oneshot::Sender<Result<SessionCtl>>,
    },
    Send {
        peer: String,
        text: String,
        /// Yanıtlanan mesaj.
        quote: Option<hop_core::app::Reply>,
        reply: oneshot::Sender<Result<SendOutcome>>,
    },
    Session {
        peer: String,
        reply: oneshot::Sender<Option<SessionCtl>>,
    },
    Online {
        peer: String,
        reply: oneshot::Sender<bool>,
    },
    /// Taşıma tercihi (yeni oturumlar için).
    SetMode(hop_core::config::Mode),
    /// Port değiştirme aralığı: yeni oturumlar için varsayılan + açık oturumlara öneri.
    SetInterval {
        interval_ms: u32,
        reply: oneshot::Sender<usize>,
    },
    /// Arkadaşlık bu düğümün sunucu bağlantısından yapılan bir istekle kuruldu
    /// (kabul ya da karşılıklı istek); sunucunun bildirdiği çevrimiçi durumu.
    FriendAdded {
        peer: String,
        online: bool,
    },
    Network(NetChange),
    /// Bir kişiyle sohbet geçmişi (bellekteki gelenler + giden kutusu).
    History {
        peer: String,
        reply: oneshot::Sender<Vec<HistMsg>>,
    },
    /// Yeni mesajların ömrü (sn).
    SetMsgTtl(u32),
    MsgTtl(oneshot::Sender<u32>),
    /// Gönderilen sesli mesajı kaydet (silme ve oynatma için).
    VoiceSent {
        peer: String,
        fid: MsgId,
        path: PathBuf,
        ttl_s: u32,
    },
    VoicePath {
        fid: MsgId,
        reply: oneshot::Sender<Option<PathBuf>>,
    },
    Shutdown,
}

/// Çalışan düğümün tutamağı.
#[derive(Clone)]
pub struct Node {
    cmds: mpsc::Sender<NodeCmd>,
    sig: SignalClient,
    identity: Arc<Identity>,
    home: PathBuf,
}

/// Gösterilecek QR eşleştirme daveti.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairOffer {
    /// QR'ın içeriği (`hop2://pair?...`).
    pub uri: String,
    /// Geçerlilik sonu (ms, Unix).
    pub expires_ms: u64,
}

impl Node {
    /// Sunucuya bağlanır, arkadaş listesini eşitler ve düğümü başlatır.
    pub async fn start(
        home: PathBuf,
        opts: NodeOpts,
    ) -> Result<(Self, mpsc::UnboundedReceiver<NodeEvent>)> {
        let store = Store::new(home.clone());
        let home_copy = home.clone();
        let r = wan::connect(&store).await?;
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let friends = r.sig.friends().await?;
        let mut online = HashSet::new();
        for f in &friends {
            if let Err(e) = wan::pin(&store, &f.info) {
                let _ = ev_tx.send(NodeEvent::Warning(format!("{e:#}")));
            }
            if f.online {
                online.insert(f.info.peer_id.clone());
            }
        }
        let plan = wan::nat_plan(&r.sig).await;
        let (rv, incoming) =
            Rendezvous::new(r.sig.clone(), r.identity.clone(), wan::wan_options(&plan)?);
        let nickname = match r.sig.state() {
            ConnState::Connected { nickname, .. } => nickname,
            _ => None,
        };
        let _ = ev_tx.send(NodeEvent::Online {
            peer_id: r.identity.peer_id(),
            nickname,
        });
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (int_tx, int_rx) = mpsc::unbounded_channel();
        let mut opts = opts;
        opts.hello = wan::wan_hello(opts.hello);
        let watch_network = opts.watch_network;
        let mailbox = Mailbox::new(&home, &r.identity);
        // Önceki çalışmanın teslim edilmiş mesajları kalmaz (K12: çıkışta silinir; çökme
        // ya da kapanma sırasında silinemediyse burada).
        // Önceki çalışmanın sesli mesajları kalmaz.
        let _ = std::fs::remove_dir_all(voice_dir(&home));
        if let Err(e) = mailbox.purge_delivered() {
            tracing::warn!("teslim edilmiş mesajlar silinemedi: {e:#}");
        }
        let core = Core {
            home,
            mailbox,
            inbox: HashMap::new(),
            out_expiry: Vec::new(),
            voice: HashMap::new(),
            voice_expiry: Vec::new(),
            opts,
            me: r.identity.peer_id().to_string(),
            clock: MonoClock::new(),
            plan,
            rv,
            sig: r.sig.clone(),
            out: ev_tx,
            int: int_tx,
            sessions: HashMap::new(),
            gens: HashMap::new(),
            session_gen: 0,
            want_interval: HashMap::new(),
            dialing: HashMap::new(),
            accepting: HashSet::new(),
            online,
            reconnect: HashMap::new(),
            woken: HashMap::new(),
            woke_closing: HashSet::new(),
        };
        if watch_network {
            let mut changes = crate::netwatch::spawn(crate::netwatch::POLL);
            let tx = cmd_tx.clone();
            tokio::spawn(async move {
                while let Some(c) = changes.recv().await {
                    if tx.send(NodeCmd::Network(c)).await.is_err() {
                        break;
                    }
                }
            });
        }
        // Şu an çevrimiçi olan arkadaşlar için teslim.
        let initial: Vec<String> = core.online.iter().cloned().collect();
        tokio::spawn(core.run(cmd_rx, int_rx, r.events, incoming, initial));
        Ok((
            Self {
                cmds: cmd_tx,
                sig: r.sig,
                identity: r.identity,
                home: home_copy,
            },
            ev_rx,
        ))
    }

    pub fn peer_id(&self) -> PeerId {
        self.identity.peer_id()
    }

    /// Kendi kimliğimiz (açık kısmı arayüze; gizli anahtar düğümden çıkmaz).
    pub fn identity(&self) -> Arc<Identity> {
        self.identity.clone()
    }

    /// Sunucu istemcisi (arkadaşlık işlemleri, arama).
    pub fn signal(&self) -> &SignalClient {
        &self.sig
    }

    /// Kişiye bağlanır (oturum varsa onu döner). Oturum kurulana kadar bekler.
    pub async fn connect(&self, peer: &str, mode: ChatMode) -> Result<SessionCtl> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(NodeCmd::Connect {
                peer: peer.to_string(),
                mode,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("düğüm kapandı"))?;
        rx.await.map_err(|_| anyhow!("düğüm kapandı"))?
    }

    /// Mesaj: açık oturum varsa ondan, yoksa kuyruğa (karşı çevrimiçiyse teslim edilir).
    /// Varsayılan ömürle (`NodeOpts::msg_ttl_s`), yanıtsız metin.
    pub async fn send(&self, peer: &str, text: &str) -> Result<SendOutcome> {
        self.send_reply(peer, text, None).await
    }

    /// Bir mesaja yanıt (ya da `reply: None` ile düz metin).
    pub async fn send_reply(
        &self,
        peer: &str,
        text: &str,
        reply: Option<hop_core::app::Reply>,
    ) -> Result<SendOutcome> {
        anyhow::ensure!(!text.trim().is_empty(), "boş mesaj");
        anyhow::ensure!(
            text.len() <= hop_core::app::MAX_TEXT,
            "mesaj en fazla {} bayt olabilir",
            hop_core::app::MAX_TEXT
        );
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(NodeCmd::Send {
                peer: peer.to_string(),
                text: text.to_string(),
                quote: reply,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("düğüm kapandı"))?;
        rx.await.map_err(|_| anyhow!("düğüm kapandı"))?
    }

    /// Kişiyle açık oturum (varsa).
    pub async fn session(&self, peer: &str) -> Option<SessionCtl> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(NodeCmd::Session {
                peer: peer.to_string(),
                reply: tx,
            })
            .await
            .ok()?;
        rx.await.ok().flatten()
    }

    /// Taşıma tercihini değiştirir; yeni oturumlarda geçerli.
    pub async fn set_mode(&self, mode: hop_core::config::Mode) {
        let _ = self.cmds.send(NodeCmd::SetMode(mode)).await;
    }

    /// Port değiştirme aralığını değiştirir: yeni oturumlar bununla kurulur, açık
    /// oturumlara öneri gider (karşı kabul edince iki tarafta aynı adımda geçerli; sonuç
    /// `SessionEvent::Config` olaylarıyla gelir). Dönüş: öneri giden oturum sayısı.
    pub async fn set_interval(&self, interval_ms: u32) -> usize {
        let (tx, rx) = oneshot::channel();
        if self
            .cmds
            .send(NodeCmd::SetInterval {
                interval_ms,
                reply: tx,
            })
            .await
            .is_err()
        {
            return 0;
        }
        rx.await.unwrap_or(0)
    }

    /// Bu düğümün sunucu bağlantısıyla kurulan arkadaşlığı bildirir (`account::respond` /
    /// `account::request` sonrası). Sunucu bu durumda ayrıca varlık bildirimi göndermez;
    /// bildirilmezse kişi yeniden başlatana kadar çevrimdışı sanılır, mesajlar kuyrukta kalır.
    pub async fn friend_added(&self, peer: &str, online: bool) {
        let _ = self
            .cmds
            .send(NodeCmd::FriendAdded {
                peer: peer.to_string(),
                online,
            })
            .await;
    }

    /// Kişi sunucuya göre çevrimiçi mi?
    pub async fn is_online(&self, peer: &str) -> bool {
        let (tx, rx) = oneshot::channel();
        if self
            .cmds
            .send(NodeCmd::Online {
                peer: peer.to_string(),
                reply: tx,
            })
            .await
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    /// QR eşleştirme daveti üretir (10 dk geçerli, tek kullanımlık). Davet, bu düğüm
    /// çalışırken kullanılırsa istek kendiliğinden kabul edilir.
    pub fn pair_offer(&self) -> Result<PairOffer> {
        let store = Store::new(self.home.clone());
        let (server, pin) = store.server()?;
        let (token, expires_ms) =
            crate::pair::Offers::new(&self.home).create(crate::messages::now_ms())?;
        let nickname = match self.sig.state() {
            ConnState::Connected { nickname, .. } => nickname,
            _ => None,
        };
        Ok(PairOffer {
            uri: crate::pair::make_uri(
                self.identity.public(),
                &server,
                &pin,
                &token,
                nickname.as_deref(),
            ),
            expires_ms,
        })
    }

    /// QR'dan okunan davetle eşleşir: karşının kimliği QR'dan alınır ve doğrulanmış
    /// kaydedilir, arkadaşlık isteği kanıtla gönderilir. Dönüş: kişi listesindeki ad.
    pub async fn pair_join(&self, uri: &str) -> Result<String> {
        let inv = crate::pair::parse_uri(uri)?;
        let store = Store::new(self.home.clone());
        let (server, pin) = store.server()?;
        crate::pair::check_server(&inv, &server, &pin)?;
        let peer = inv.identity.peer_id();
        anyhow::ensure!(peer != self.identity.peer_id(), "bu senin kendi QR'ın");
        let name = match store.contact_name_for(&inv.identity)? {
            Some(n) => {
                store.set_verified(&n, true)?;
                n
            }
            None => {
                let base = inv.nickname.clone().unwrap_or_else(|| {
                    format!("peer-{}", peer.to_string()[..6].to_ascii_lowercase())
                });
                let name = (1..100)
                    .map(|i| {
                        if i == 1 {
                            base.clone()
                        } else {
                            format!("{base}{i}")
                        }
                    })
                    .find(|n| store.check_new_name(n).is_ok())
                    .context("kişi adı bulunamadı")?;
                store.add_contact_with(
                    &name,
                    &inv.identity,
                    crate::store::Source::Qr,
                    true,
                    inv.nickname.as_deref(),
                )?;
                name
            }
        };
        let proof = crate::pair::proof(&inv.token, self.identity.public());
        self.sig
            .friend_request_with(&peer.to_string(), Some(proof.to_vec()))
            .await
            .context("arkadaşlık isteği gönderilemedi")?;
        Ok(name)
    }

    /// Ağ değişikliği ya da uyanma bildirir (izleyici kapalıysa kabuk, ya da testler).
    pub async fn network_changed(&self, change: NetChange) {
        let _ = self.cmds.send(NodeCmd::Network(change)).await;
    }

    /// Tüm oturumları kapatır ve sunucudan ayrılır.
    /// Kişiye dosya gönderir (oturum yoksa kurulur; iki taraf da çevrimiçi olmalı).
    /// Dönüş: aktarım kimliği; ilerleme `SessionEvent::File*` olaylarıyla.
    pub async fn send_file(
        &self,
        peer: &str,
        path: PathBuf,
        kind: hop_core::app::FileKind,
    ) -> Result<hop_core::app::FileId> {
        anyhow::ensure!(
            self.is_online(peer).await,
            "karşı taraf çevrimdışı; dosyalar yalnızca iki taraf da çevrimiçiyken gider"
        );
        let ctl = self.connect(peer, ChatMode::Chat).await?;
        let ttl = self.msg_ttl().await;
        ctl.send_file(path, kind, ttl).await
    }

    /// Sesli mesaj gönderir (WAV baytları; Faz 5.7). Dosya `~/.hop/voice` altında ömrü
    /// boyunca (oynatmak için) durur, sonra silinir.
    pub async fn send_voice(&self, peer: &str, wav: &[u8]) -> Result<hop_core::app::FileId> {
        anyhow::ensure!(!wav.is_empty(), "boş kayıt");
        anyhow::ensure!(
            wav.len() as u64 <= MAX_VOICE_BYTES,
            "sesli mesaj en fazla 5 dakika olabilir"
        );
        let dir = voice_dir(&self.home);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("out-{}.wav", id_hex(&crate::messages::new_id())));
        std::fs::write(&path, wav)?;
        let ttl = self.msg_ttl().await;
        anyhow::ensure!(
            self.is_online(peer).await,
            "karşı taraf çevrimdışı; sesli mesaj iki taraf da çevrimiçiyken gider"
        );
        let ctl = self.connect(peer, ChatMode::Chat).await?;
        match ctl
            .send_file(path.clone(), hop_core::app::FileKind::Voice, ttl)
            .await
        {
            Ok(fid) => {
                let _ = self
                    .cmds
                    .send(NodeCmd::VoiceSent {
                        peer: peer.to_string(),
                        fid,
                        path,
                        ttl_s: ttl,
                    })
                    .await;
                Ok(fid)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
        }
    }

    /// Sesli mesajın dosyası (oynatmak için; silindiyse `None`).
    pub async fn voice_path(&self, fid: hop_core::app::FileId) -> Option<PathBuf> {
        let (tx, rx) = oneshot::channel();
        self.cmds
            .send(NodeCmd::VoicePath { fid, reply: tx })
            .await
            .ok()?;
        rx.await.ok().flatten()
    }

    async fn session_ctl(&self, peer: &str) -> Result<SessionCtl> {
        self.session(peer)
            .await
            .ok_or_else(|| anyhow!("bu kişiyle açık oturum yok"))
    }

    /// Gelen dosyayı `dest`'e kaydetmek üzere kabul eder.
    pub async fn accept_file(
        &self,
        peer: &str,
        fid: hop_core::app::FileId,
        dest: PathBuf,
    ) -> Result<()> {
        self.session_ctl(peer).await?.accept_file(fid, dest).await
    }

    pub async fn reject_file(&self, peer: &str, fid: hop_core::app::FileId) -> Result<()> {
        self.session_ctl(peer).await?.reject_file(fid).await;
        Ok(())
    }

    pub async fn cancel_file(&self, peer: &str, fid: hop_core::app::FileId) -> Result<()> {
        self.session_ctl(peer).await?.cancel_file(fid).await;
        Ok(())
    }

    async fn msg_ttl(&self) -> u32 {
        let (tx, rx) = oneshot::channel();
        if self.cmds.send(NodeCmd::MsgTtl(tx)).await.is_err() {
            return crate::messages::DEFAULT_TTL_S;
        }
        rx.await.unwrap_or(crate::messages::DEFAULT_TTL_S)
    }

    /// Bir kişiyle sohbet geçmişi, zamana göre sıralı (Faz 5.2: yalnızca bu çalışmanın,
    /// ömrü dolmamış mesajları).
    pub async fn history(&self, peer: &str) -> Vec<HistMsg> {
        let (tx, rx) = oneshot::channel();
        if self
            .cmds
            .send(NodeCmd::History {
                peer: peer.to_string(),
                reply: tx,
            })
            .await
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    /// Bundan sonra gönderilecek mesajların teslimden sonraki ömrü (sn).
    pub async fn set_msg_ttl(&self, ttl_s: u32) {
        let _ = self.cmds.send(NodeCmd::SetMsgTtl(ttl_s)).await;
    }

    pub async fn shutdown(&self) {
        let _ = self.cmds.send(NodeCmd::Shutdown).await;
        // Oturumların CLOSE göndermesi için kısa süre.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        self.sig.shutdown().await;
    }
}

type Established = std::result::Result<(Connected, SignalLink), WanError>;

/// Düğüm görevine iç bildirimler.
enum Internal {
    Dialed {
        peer: String,
        result: Established,
    },
    Accepted {
        peer: String,
        result: Established,
    },
    Session {
        peer: String,
        /// Oturum kuşağı: yerini yenisine bırakmış eski oturumun olayları ayırt edilir.
        gen: u64,
        event: SessionEvent,
    },
    DeliverLater(String),
    /// Kopan sohbeti yeniden kurma zamanı (`u64`: zamanlayıcı kuşağı; eskiyse yok sayılır,
    /// `u64::MAX`: hemen dene).
    Reconnect(String, u64),
    /// Geri çekilen taraf karşının bağlantısını bekledi ama gelmedi.
    YieldTimeout(String),
    /// Ağ değişiminden sonra NAT yeniden ölçüldü (Faz 6.4).
    Plan(NatPlan),
}

/// Aynı anda karşılıklı bağlanmada geri çekilen tarafın karşıdan gelecek bağlantıyı en
/// fazla bekleyeceği süre.
const YIELD_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Aynı çevrimdışı arkadaşı en sık bu aralıkla uyandır (Faz 6.6).
const WAKE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

struct Dial {
    task: JoinHandle<()>,
    mode: ChatMode,
    waiters: Vec<oneshot::Sender<Result<SessionCtl>>>,
}

/// Yeniden kurulacak bir sohbetin durumu.
#[derive(Clone, Copy)]
struct Recon {
    /// Sayılan başarısız deneme (yalnızca ağ ve sunucu ayaktayken).
    failures: u32,
    /// Bekleyen zamanlayıcının kuşağı (üst üste binen zamanlayıcıları ayırmak için).
    timer: u64,
}

struct Core {
    home: PathBuf,
    mailbox: Mailbox,
    /// Gelen mesajlar (yalnızca bellekte).
    inbox: HashMap<String, Vec<HistMsg>>,
    /// Teslim edilmiş giden mesajların silinme zamanları: (kişi, silinme_ms).
    out_expiry: Vec<(String, u64)>,
    /// Sesli mesajlar (Faz 5.7): aktarım kimliği → (kişi, dosya, ömür sn).
    voice: HashMap<MsgId, (String, PathBuf, u32)>,
    /// (kişi, aktarım kimliği, silinme_ms).
    voice_expiry: Vec<(String, MsgId, u64)>,
    opts: NodeOpts,
    me: String,
    clock: MonoClock,
    plan: NatPlan,
    rv: Rendezvous,
    sig: SignalClient,
    out: mpsc::UnboundedSender<NodeEvent>,
    int: mpsc::UnboundedSender<Internal>,
    /// Açık oturumlar: peer_id → (tutamaç, kip).
    sessions: HashMap<String, (SessionCtl, ChatMode)>,
    /// Kişinin şu anki oturumunun kuşağı (bkz. `Internal::Session::gen`).
    gens: HashMap<String, u64>,
    session_gen: u64,
    /// Kullanıcının istediği, henüz uygulanmamış aralık (oturum başına). Öneri reddedilirse
    /// (ör. iki taraf aynı anda değiştirdi) yeniden denenir.
    want_interval: HashMap<String, (u32, u8)>,
    /// Kurulmakta olan giden bağlantılar.
    dialing: HashMap<String, Dial>,
    /// Kabul edilmekte olan gelen bağlantılar.
    accepting: HashSet<String>,
    online: HashSet<String>,
    /// Yeniden kurulacak sohbetler.
    reconnect: HashMap<String, Recon>,
    /// Son uyandırma isteği (kişi başına; sunucu da sınırlar).
    woken: HashMap<String, std::time::Instant>,
    /// Uyanınca kapatılan sohbetler (kapanınca yeniden kurulur).
    woke_closing: HashSet<String>,
}

impl Core {
    fn store(&self) -> Store {
        Store::new(self.home.clone())
    }

    fn mailbox(&self) -> Mailbox {
        self.mailbox.clone()
    }

    /// Oturum olayından geçmişi günceller (Faz 5.2).
    fn record(&mut self, peer: &str, event: &SessionEvent) {
        match event {
            SessionEvent::Message {
                id,
                text,
                sent_at_ms,
                ttl_s,
                reply,
                new: true,
            } => {
                // Ömür, alıcıda makbuzun gönderildiği an (şimdi) başlar.
                let expires_ms = (*ttl_s > 0).then(|| now_ms() + u64::from(*ttl_s) * 1000);
                self.inbox
                    .entry(peer.to_string())
                    .or_default()
                    .push(HistMsg {
                        id: *id,
                        incoming: true,
                        text: text.clone(),
                        at_ms: *sent_at_ms,
                        status: None,
                        reply: reply.clone(),
                        ttl_s: *ttl_s,
                        expires_ms,
                    });
            }
            SessionEvent::Delivered {
                expires_ms: Some(at),
                ..
            } => self.out_expiry.push((peer.to_string(), *at)),
            // Sesli mesaj (Faz 5.7): sormadan özel klasöre alınır, ömrü dolunca silinir.
            SessionEvent::FileOffered {
                fid,
                kind: hop_core::app::FileKind::Voice,
                size,
                ttl_s,
                ..
            } => {
                if let Some((ctl, _)) = self.sessions.get(peer) {
                    let (ctl, fid) = (ctl.clone(), *fid);
                    if *size > MAX_VOICE_BYTES {
                        tokio::spawn(async move { ctl.reject_file(fid).await });
                        return;
                    }
                    let dest = voice_dir(&self.home).join(format!("in-{}.wav", id_hex(&fid)));
                    let _ = std::fs::create_dir_all(voice_dir(&self.home));
                    self.voice
                        .insert(fid, (peer.to_string(), dest.clone(), *ttl_s));
                    tokio::spawn(async move {
                        if let Err(e) = ctl.accept_file(fid, dest).await {
                            tracing::warn!("sesli mesaj alınamadı: {e:#}");
                        }
                    });
                }
            }
            SessionEvent::FileDone { fid, .. } => {
                if let Some((p, _, ttl)) = self.voice.get(fid) {
                    if *ttl > 0 {
                        self.voice_expiry.push((
                            p.clone(),
                            *fid,
                            now_ms() + u64::from(*ttl) * 1000,
                        ));
                    }
                }
            }
            SessionEvent::FileFailed { fid, .. } => {
                if let Some((_, path, _)) = self.voice.remove(fid) {
                    let _ = std::fs::remove_file(path);
                }
            }
            // Otomatik kabul (CLI `--accept-files`).
            SessionEvent::FileOffered { fid, name, .. } => {
                if let (Some(dir), Some((ctl, _))) =
                    (self.opts.accept_files_dir.clone(), self.sessions.get(peer))
                {
                    let (ctl, fid) = (ctl.clone(), *fid);
                    let dest = crate::files::unique_path(&dir, name);
                    tokio::spawn(async move {
                        if let Err(e) = ctl.accept_file(fid, dest).await {
                            tracing::warn!("dosya kabul edilemedi: {e:#}");
                        }
                    });
                }
            }
            _ => {}
        }
    }

    /// Ömrü dolan mesajları siler ve bildirir.
    fn expire(&mut self) {
        let now = now_ms();
        let mut gone: HashMap<String, Vec<MsgId>> = HashMap::new();
        // Sesli mesajlar (kimlikleri aktarım kimliği; arayüz aynı olayla kaldırır).
        let due: Vec<(String, MsgId)> = self
            .voice_expiry
            .iter()
            .filter(|(_, _, at)| *at <= now)
            .map(|(p, f, _)| (p.clone(), *f))
            .collect();
        self.voice_expiry.retain(|(_, _, at)| *at > now);
        for (peer, fid) in due {
            if let Some((_, path, _)) = self.voice.remove(&fid) {
                let _ = std::fs::remove_file(path);
            }
            gone.entry(peer).or_default().push(fid);
        }
        for (peer, msgs) in self.inbox.iter_mut() {
            for m in msgs.iter_mut() {
                if m.expires_ms.is_some_and(|e| e <= now) {
                    m.text.zeroize();
                    gone.entry(peer.clone()).or_default().push(m.id);
                }
            }
            msgs.retain(|m| !m.expires_ms.is_some_and(|e| e <= now));
        }
        self.inbox.retain(|_, v| !v.is_empty());
        let due: Vec<String> = self
            .out_expiry
            .iter()
            .filter(|(_, at)| *at <= now)
            .map(|(p, _)| p.clone())
            .collect();
        self.out_expiry.retain(|(_, at)| *at > now);
        for peer in due {
            match self.mailbox.purge_expired(&peer, now) {
                Ok(ids) => gone.entry(peer).or_default().extend(ids),
                Err(e) => tracing::warn!("süresi dolan mesajlar silinemedi: {e:#}"),
            }
        }
        for (peer, mut ids) in gone {
            ids.sort();
            ids.dedup();
            if !ids.is_empty() {
                self.emit(NodeEvent::Expired { peer, ids });
            }
        }
    }

    fn emit(&self, e: NodeEvent) {
        let _ = self.out.send(e);
    }

    /// Kişi listesindeki ad (yoksa peer_id).
    fn name_of(&self, peer: &str) -> String {
        self.store()
            .load_contacts()
            .ok()
            .and_then(|l| l.into_iter().find(|c| c.peer_id().to_string() == peer))
            .map(|c| c.name)
            .unwrap_or_else(|| peer.to_string())
    }

    fn contact_identity(&self, peer: &str) -> Option<PublicIdentity> {
        wan::contact_by_peer(&self.store(), peer)
            .ok()
            .flatten()
            .map(|c| c.identity)
    }

    async fn run(
        mut self,
        mut cmds: mpsc::Receiver<NodeCmd>,
        mut int: mpsc::UnboundedReceiver<Internal>,
        mut sig_events: mpsc::UnboundedReceiver<SigEvent>,
        mut incoming: mpsc::UnboundedReceiver<Incoming>,
        initial: Vec<String>,
    ) {
        for peer in initial {
            self.maybe_deliver(&peer);
        }
        // Süre dolan mesajlar saniyede bir silinir (duvar saatine göre: uykudan sonra da).
        let mut expiry = tokio::time::interval(std::time::Duration::from_secs(1));
        expiry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(NodeCmd::Shutdown) | None => break,
                    Some(c) => self.on_cmd(c),
                },
                Some(i) = int.recv() => self.on_internal(i),
                Some(inc) = incoming.recv() => self.on_incoming(inc).await,
                _ = expiry.tick() => self.expire(),
                e = sig_events.recv() => match e {
                    Some(e) => if self.on_signal(e) { break },
                    None => break,
                },
            }
        }
        // K12: çıkışta sohbetler silinir (gelenler zaten yalnızca bellekte).
        for msgs in self.inbox.values_mut() {
            for m in msgs.iter_mut() {
                m.text.zeroize();
            }
        }
        let _ = std::fs::remove_dir_all(voice_dir(&self.home));
        if let Err(e) = self.mailbox.purge_delivered() {
            tracing::warn!("teslim edilmiş mesajlar silinemedi: {e:#}");
        }
        for (_, (ctl, _)) in self.sessions.drain() {
            ctl.close().await;
        }
        for (_, d) in self.dialing.drain() {
            d.task.abort();
        }
    }

    fn on_cmd(&mut self, cmd: NodeCmd) {
        match cmd {
            NodeCmd::Connect { peer, mode, reply } => {
                if let Some((ctl, _)) = self.sessions.get(&peer) {
                    let _ = reply.send(Ok(ctl.clone()));
                    return;
                }
                if let Some(d) = self.dialing.get_mut(&peer) {
                    d.waiters.push(reply);
                    return;
                }
                if self.contact_identity(&peer).is_none() {
                    let _ = reply.send(Err(anyhow!("{peer} kişi listesinde yok")));
                    return;
                }
                self.dial(&peer, mode, vec![reply]);
            }
            NodeCmd::Send {
                peer,
                text,
                quote,
                reply,
            } => {
                let draft = Draft {
                    text,
                    ttl_s: self.opts.msg_ttl_s,
                    reply: quote,
                };
                if let Some((ctl, ChatMode::Chat)) = self.sessions.get(&peer) {
                    let ctl = ctl.clone();
                    tokio::spawn(async move {
                        let _ = reply.send(ctl.send_draft(draft).await.map(SendOutcome::Sent));
                    });
                    return;
                }
                if self.contact_identity(&peer).is_none() {
                    let _ = reply.send(Err(anyhow!("{peer} kişi listesinde yok")));
                    return;
                }
                if let Err(e) = self.mailbox().enqueue(&peer, &draft) {
                    let _ = reply.send(Err(e));
                    return;
                }
                // Teslim kipindeki oturum zaten açıksa yeni mesaj bir sonraki oturumda gider.
                let delivering = self.maybe_deliver(&peer);
                if !delivering && !self.online.contains(&peer) {
                    // Karşı çevrimdışı: telefonuysa FCM ile uyandırılsın (Faz 6.6).
                    self.wake(&peer);
                }
                let _ = reply.send(Ok(SendOutcome::Queued { delivering }));
            }
            NodeCmd::Session { peer, reply } => {
                let _ = reply.send(self.sessions.get(&peer).map(|(c, _)| c.clone()));
            }
            NodeCmd::Online { peer, reply } => {
                let _ = reply.send(self.online.contains(&peer));
            }
            NodeCmd::SetMode(m) => self.opts.hello.params.mode = m,
            NodeCmd::SetMsgTtl(t) => self.opts.msg_ttl_s = t.min(hop_core::app::MAX_TTL_S),
            NodeCmd::MsgTtl(reply) => {
                let _ = reply.send(self.opts.msg_ttl_s);
            }
            NodeCmd::VoiceSent {
                peer,
                fid,
                path,
                ttl_s,
            } => {
                self.voice.insert(fid, (peer, path, ttl_s));
            }
            NodeCmd::VoicePath { fid, reply } => {
                let _ = reply.send(self.voice.get(&fid).map(|(_, p, _)| p.clone()));
            }
            NodeCmd::History { peer, reply } => {
                let mut out: Vec<HistMsg> = self.inbox.get(&peer).cloned().unwrap_or_default();
                match self.mailbox.outbox(&peer) {
                    Ok(items) => out.extend(items.iter().map(HistMsg::outgoing)),
                    Err(e) => tracing::warn!("giden kutusu okunamadı: {e:#}"),
                }
                out.sort_by_key(|m| m.at_ms);
                let _ = reply.send(out);
            }
            NodeCmd::SetInterval { interval_ms, reply } => {
                self.opts.hello.params.interval_ms = interval_ms;
                let _ = reply.send(self.sessions.len());
                for (peer, (ctl, _)) in &self.sessions {
                    self.want_interval.insert(peer.clone(), (interval_ms, 0));
                    tokio::spawn(propose_interval(ctl.clone(), interval_ms, 0));
                }
            }
            NodeCmd::FriendAdded { peer, online } => {
                if online && !self.online.contains(&peer) {
                    self.presence(peer, true);
                }
            }
            NodeCmd::Network(c) => self.on_network(c),
            NodeCmd::Shutdown => {}
        }
    }

    /// Ağ değişti ya da cihaz uyandı (Faz 4.2).
    fn on_network(&mut self, c: NetChange) {
        // Sinyal bağlantısı eski ağın adresiyle sessizce ölmüş olabilir.
        self.sig.check(SIGNAL_CHECK);
        match c {
            NetChange::Addresses { before, after } => {
                self.emit(NodeEvent::NetworkChanged { before, after });
                self.refresh_plan();
                self.kick_reconnects();
                for (ctl, _) in self.sessions.values() {
                    let ctl = ctl.clone();
                    tokio::spawn(async move { ctl.network_changed().await });
                }
            }
            NetChange::Woke { slept } => {
                self.emit(NodeEvent::Woke { slept });
                // Uykuda monoton saat durdu, karşı tarafınki işledi: adım çizelgeleri kaymış.
                // Oturumları kapat; sohbetler yeni el sıkışmayla kurulur.
                for (peer, (ctl, mode)) in &self.sessions {
                    if *mode == ChatMode::Chat {
                        self.woke_closing.insert(peer.clone());
                    }
                    let ctl = ctl.clone();
                    tokio::spawn(async move { ctl.close().await });
                }
            }
        }
    }

    /// Çevrimdışı arkadaşı sunucu üzerinden uyandırır (Faz 6.6): sunucu onun telefonuna
    /// içeriksiz FCM bildirimi gönderir; telefon bağlanınca kuyruk teslim edilir. Aynı kişi
    /// en sık [`WAKE_EVERY`]'de bir.
    fn wake(&mut self, peer: &str) {
        let now = std::time::Instant::now();
        if self
            .woken
            .get(peer)
            .is_some_and(|t| now.duration_since(*t) < WAKE_EVERY)
        {
            return;
        }
        self.woken.insert(peer.to_string(), now);
        let (sig, p) = (self.sig.clone(), peer.to_string());
        tokio::spawn(async move {
            match sig.wake(&p).await {
                Ok(status) => tracing::debug!(peer = %p, %status, "uyandırma"),
                // Eski sunucu bu isteği tanımaz: sessizce geç.
                Err(e) => tracing::debug!(peer = %p, "uyandırılamadı: {e}"),
            }
        });
    }

    /// NAT'ı yeni ağda yeniden ölçer (Faz 6.4). Açılışta ölçülen plan ağ değişince bayatlar:
    /// ev ağında (port koruyan NAT) adım başı STUN gerekmez, operatör NAT'ında gerekir. Bayat
    /// planla kurulan oturum ilk port değişiminden sonra susar (telefon Wi‑Fi → mobil). Sonuç
    /// `Internal::Plan` ile gelir; plan değiştiyse oturumlar yeni planla yeniden kurulur.
    fn refresh_plan(&self) {
        let (sig, tx) = (self.sig.clone(), self.int.clone());
        tokio::spawn(async move {
            // Sinyal bağlantısı yeni ağda kurulmadan STUN adresleri bilinmez.
            if sig
                .wait_connected(std::time::Duration::from_secs(20))
                .await
                .is_err()
            {
                return;
            }
            let _ = tx.send(Internal::Plan(wan::nat_plan(&sig).await));
        });
    }

    fn on_plan(&mut self, plan: NatPlan) {
        if plan == self.plan || plan.stun.is_none() {
            return;
        }
        tracing::info!(
            old_per_step = self.plan.per_step,
            new_per_step = plan.per_step,
            "ağ değişti: NAT planı güncellendi; oturumlar yeniden kuruluyor"
        );
        self.plan = plan;
        // Eski planla kurulmuş oturumlar (ağ değişiminden hemen sonra karşıdan gelenler dahil)
        // kapatılır; sohbetler yeni planla yeniden kurulur, teslim kuyruğu yeniden denenir.
        for (peer, (ctl, mode)) in &self.sessions {
            if *mode == ChatMode::Chat {
                self.woke_closing.insert(peer.clone());
            }
            let ctl = ctl.clone();
            tokio::spawn(async move { ctl.close().await });
        }
    }

    /// Kopan sohbeti `attempt` denemeden sonra yeniden kurmayı planlar.
    fn schedule_reconnect(&mut self, peer: &str, failures: u32) {
        if failures >= RECONNECT_TRIES {
            self.reconnect.remove(peer);
            self.emit(NodeEvent::ReconnectGaveUp {
                peer: peer.to_string(),
                name: self.name_of(peer),
            });
            return;
        }
        let timer = self.reconnect.get(peer).map_or(0, |r| r.timer + 1);
        self.reconnect
            .insert(peer.to_string(), Recon { failures, timer });
        let wait = std::time::Duration::from_secs((1u64 << failures).min(30));
        let (tx, p) = (self.int.clone(), peer.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = tx.send(Internal::Reconnect(p, timer));
        });
    }

    /// Ağ, sunucu ya da karşı taraf geri geldi: bekleyen yeniden kurmaları hemen dene.
    fn kick_reconnects(&mut self) {
        for peer in self.reconnect.keys() {
            let _ = self.int.send(Internal::Reconnect(peer.clone(), u64::MAX));
        }
    }

    /// Bağlantı denemesi başarısız: yeniden kurma bekleniyorsa sonraki denemeyi planla.
    /// Yerel sebepler (ağ yok, sunucuya bağlı değiliz) sayılmaz; ağ/sunucu geri gelince
    /// [`Self::kick_reconnects`] dener.
    fn reconnect_failed(&mut self, peer: &str, local: bool) {
        let Some(r) = self.reconnect.get(peer).copied() else {
            return;
        };
        if local {
            return;
        }
        self.schedule_reconnect(peer, r.failures + 1);
    }

    /// Kuyrukta mesaj varsa ve karşı çevrimiçiyse teslim için bağlanır. Bağlanılıyorsa `true`.
    fn maybe_deliver(&mut self, peer: &str) -> bool {
        if self.reconnect.contains_key(peer) {
            // Yeniden kurulan sohbet kuyruktakileri zaten gönderir.
            return true;
        }
        if !self.opts.auto_deliver
            || !self.online.contains(peer)
            || self.sessions.contains_key(peer)
            || self.dialing.contains_key(peer)
            || self.accepting.contains(peer)
        {
            // Karşıyla şu an açık/kurulmakta olan bir oturum varsa (ör. karşı kendi kuyruğunu
            // teslim ediyor) yeni mesaj o oturum kapanınca gider: yine "teslim ediliyor" sayılır.
            // (Önceden false dönüyordu; `hop send` hemen "kuyrukta" diyordu — CI'da ara sıra.)
            let session_open = self.sessions.contains_key(peer) || self.accepting.contains(peer);
            return self.dialing.contains_key(peer)
                || (self.opts.auto_deliver && self.online.contains(peer) && session_open);
        }
        let pending = self
            .mailbox()
            .undelivered(peer)
            .map(|v| v.len())
            .unwrap_or(0);
        if pending == 0 || self.contact_identity(peer).is_none() {
            return false;
        }
        if self.me.as_str() > peer {
            // Karşı taraf da teslim için bağlanacaksa ona fırsat ver.
            let (tx, p) = (self.int.clone(), peer.to_string());
            tokio::spawn(async move {
                tokio::time::sleep(wan::YIELD_DELAY).await;
                let _ = tx.send(Internal::DeliverLater(p));
            });
            return true;
        }
        self.emit(NodeEvent::Delivering {
            peer: peer.to_string(),
            name: self.name_of(peer),
            pending,
        });
        self.dial(peer, ChatMode::Deliver, Vec::new());
        true
    }

    fn dial(
        &mut self,
        peer: &str,
        mode: ChatMode,
        waiters: Vec<oneshot::Sender<Result<SessionCtl>>>,
    ) {
        let Some(identity) = self.contact_identity(peer) else {
            return;
        };
        let (rv, hello, clock, tx, p) = (
            self.rv.clone(),
            self.opts.hello,
            self.clock,
            self.int.clone(),
            peer.to_string(),
        );
        let task = tokio::spawn(async move {
            let result = rv.connect(&identity, hello, &clock).await;
            let _ = tx.send(Internal::Dialed { peer: p, result });
        });
        self.dialing.insert(
            peer.to_string(),
            Dial {
                task,
                mode,
                waiters,
            },
        );
    }

    async fn on_incoming(&mut self, inc: Incoming) {
        let peer = inc.from.clone();
        if !self.opts.accept_incoming {
            self.rv.reject(inc, "gelen bağlantı kabul edilmiyor").await;
            return;
        }
        if self.accepting.contains(&peer) {
            self.rv.reject(inc, "meşgul").await;
            return;
        }
        // Zaten oturumumuz varken karşıdan yeni el sıkışma: karşı taraf eski oturumu
        // kaybetmiş (uyku, ağ değişimi, kapanış paketi yolda kaybolmuş). Bir taraf yalnızca
        // oturumu yokken bağlanır; bu yüzden bizdeki eski oturum bayattır: kapatılır ve
        // yenisi kabul edilir. (Önceden "meşgul" denip karşı taraf bayat oturum zaman
        // aşımına uğrayana kadar bekletiliyordu.)
        if let Some((old, _)) = self.sessions.remove(&peer) {
            tracing::info!(%peer, "karşı taraf yeniden bağlanıyor; eski oturum bırakılıyor");
            self.gens.remove(&peer);
            tokio::spawn(async move { old.close().await });
        }
        let mut waiters = Vec::new();
        let mut mode = ChatMode::Chat;
        if self.dialing.contains_key(&peer) {
            if self.me.as_str() > peer.as_str() {
                // Biz geri çekiliriz: kendi denememizi bırakıp geleni kabul ederiz.
                let d = self.dialing.remove(&peer).expect("var");
                d.task.abort();
                waiters = d.waiters;
                mode = d.mode;
            } else {
                // Karşı taraf geri çekilecek ve bizimkini kabul edecek.
                self.rv.reject(inc, "meşgul").await;
                return;
            }
        }
        let known: Vec<PublicIdentity> = self
            .store()
            .load_contacts()
            .map(|l| l.into_iter().map(|c| c.identity).collect())
            .unwrap_or_default();
        self.accepting.insert(peer.clone());
        let (rv, hello, clock, tx, p) = (
            self.rv.clone(),
            self.opts.hello,
            self.clock,
            self.int.clone(),
            peer.clone(),
        );
        // Bekleyenler kabul sonucunu alsın: geçici olarak sahte bir "dial" kaydıyla tutulur.
        if !waiters.is_empty() || mode == ChatMode::Deliver {
            self.dialing.insert(
                peer.clone(),
                Dial {
                    task: tokio::spawn(async {}),
                    mode,
                    waiters,
                },
            );
        }
        tokio::spawn(async move {
            let result = rv.accept(inc, &known, hello, &clock).await;
            let _ = tx.send(Internal::Accepted { peer: p, result });
        });
    }

    fn on_internal(&mut self, i: Internal) {
        match i {
            Internal::Dialed { peer, result } => {
                let Some(d) = self.dialing.remove(&peer) else {
                    return; // iptal edildi (gelen bağlantı kabul edildi)
                };
                // Karşılıklı bağlanmada küçük taraf bizimkini "meşgul" diye reddeder ve kendi
                // bağlantısını bekler; o istek bizimkinden sonra da gelebilir. Hata verme, bekle.
                let busy = matches!(&result, Err(WanError::Aborted(r)) if r == "meşgul");
                if busy && self.me.as_str() > peer.as_str() {
                    let (tx, p) = (self.int.clone(), peer.clone());
                    let task = tokio::spawn(async move {
                        tokio::time::sleep(YIELD_WAIT).await;
                        let _ = tx.send(Internal::YieldTimeout(p));
                    });
                    self.dialing.insert(
                        peer,
                        Dial {
                            task,
                            mode: d.mode,
                            waiters: d.waiters,
                        },
                    );
                    return;
                }
                self.established(peer, result, d.mode, d.waiters, false);
            }
            Internal::Plan(plan) => self.on_plan(plan),
            Internal::YieldTimeout(peer) => {
                if let Some(d) = self.dialing.remove(&peer) {
                    self.reconnect_failed(&peer, false);
                    self.emit(NodeEvent::ConnectFailed {
                        name: self.name_of(&peer),
                        peer,
                        error: "karşı taraf meşgul".into(),
                    });
                    for w in d.waiters {
                        let _ = w.send(Err(anyhow!("karşı taraf meşgul")));
                    }
                }
            }
            Internal::Accepted { peer, result } => {
                self.accepting.remove(&peer);
                let (mode, waiters) = match self.dialing.remove(&peer) {
                    Some(d) => (ChatMode::Chat, d.waiters),
                    None => (ChatMode::Chat, Vec::new()),
                };
                if let Err(WanError::UnknownPeer(id)) = &result {
                    self.emit(NodeEvent::UnknownRejected(id.clone()));
                    for w in waiters {
                        let _ = w.send(Err(anyhow!("bilinmeyen kişi")));
                    }
                    return;
                }
                self.established(peer, result, mode, waiters, true);
            }
            Internal::Session { peer, gen, event } => {
                // Yerini yenisine bırakmış (karşı taraf yeniden bağlandı) eski oturum: gelen
                // mesajları kaydedilir ama durum olayları yeni oturumu etkilemez.
                if self.gens.get(&peer) != Some(&gen) {
                    if matches!(
                        event,
                        SessionEvent::Message { .. } | SessionEvent::Delivered { .. }
                    ) {
                        self.record(&peer, &event);
                        let name = self.name_of(&peer);
                        self.emit(NodeEvent::Session { peer, name, event });
                    }
                    return;
                }
                self.record(&peer, &event);
                // Bir oturumda aralık değişti (bizim ya da karşının önerisi): son değiştiren
                // kazanır, yeni oturumlar da bu değerle kurulur.
                if let SessionEvent::Config(ConfigEvent::Applied {
                    changes:
                        ConfigChanges {
                            interval_ms: Some(i),
                            ..
                        },
                    ..
                }) = &event
                {
                    self.opts.hello.params.interval_ms = *i;
                    if self.want_interval.get(&peer).map(|w| w.0) == Some(*i) {
                        self.want_interval.remove(&peer);
                    }
                }
                if let SessionEvent::Config(ConfigEvent::Rejected { .. }) = &event {
                    if let (Some(want), Some((ctl, _))) =
                        (self.want_interval.get_mut(&peer), self.sessions.get(&peer))
                    {
                        want.1 += 1;
                        if want.1 <= MAX_INTERVAL_RETRIES {
                            tokio::spawn(propose_interval(ctl.clone(), want.0, jitter_ms()));
                        } else {
                            self.want_interval.remove(&peer);
                        }
                    }
                }
                if matches!(event, SessionEvent::Closed(_)) {
                    self.want_interval.remove(&peer);
                }
                let reason = match &event {
                    SessionEvent::Closed(r) => Some(*r),
                    _ => None,
                };
                let name = self.name_of(&peer);
                self.emit(NodeEvent::Session {
                    peer: peer.clone(),
                    name: name.clone(),
                    event,
                });
                let Some(reason) = reason else {
                    return;
                };
                if let Some((_, mode)) = self.sessions.remove(&peer) {
                    self.emit(NodeEvent::SessionDown {
                        peer: peer.clone(),
                        name,
                    });
                    // Kendiliğinden kopan (ya da uyanınca kapatılan) sohbet yeniden kurulur;
                    // kullanıcı ya da karşı taraf kapattıysa kurulmaz.
                    let woke = self.woke_closing.remove(&peer);
                    let lost = matches!(
                        reason,
                        CloseReason::IdleTimeout | CloseReason::BindFailed | CloseReason::Expired
                    );
                    if mode == ChatMode::Chat && (woke || lost) {
                        self.schedule_reconnect(&peer, 0);
                    } else {
                        // Oturum sırasında kuyruğa giren mesajlar için.
                        self.maybe_deliver(&peer);
                    }
                }
            }
            Internal::Reconnect(peer, timer) => {
                let Some(r) = self.reconnect.get(&peer).copied() else {
                    return;
                };
                if timer != u64::MAX && timer != r.timer {
                    return; // eski zamanlayıcı
                }
                if self.sessions.contains_key(&peer)
                    || self.dialing.contains_key(&peer)
                    || self.accepting.contains(&peer)
                    || !self.online.contains(&peer)
                {
                    // Karşıdan bağlantı geliyor ya da karşı çevrimdışı (gelince denenir).
                    return;
                }
                self.emit(NodeEvent::Reconnecting {
                    name: self.name_of(&peer),
                    peer: peer.clone(),
                    attempt: r.failures + 1,
                });
                self.dial(&peer, ChatMode::Chat, Vec::new());
            }
            Internal::DeliverLater(peer) => {
                if self.sessions.contains_key(&peer) || self.dialing.contains_key(&peer) {
                    return;
                }
                let pending = self
                    .mailbox()
                    .undelivered(&peer)
                    .map(|v| v.len())
                    .unwrap_or(0);
                if pending == 0 || !self.online.contains(&peer) {
                    return; // bu arada karşıdan gelen oturumda teslim edildi
                }
                self.emit(NodeEvent::Delivering {
                    peer: peer.clone(),
                    name: self.name_of(&peer),
                    pending,
                });
                self.dial(&peer, ChatMode::Deliver, Vec::new());
            }
        }
    }

    fn established(
        &mut self,
        peer: String,
        result: Established,
        mode: ChatMode,
        waiters: Vec<oneshot::Sender<Result<SessionCtl>>>,
        incoming: bool,
    ) {
        let name = self.name_of(&peer);
        // Bizim tarafta ağ ya da sunucu yok: karşıya ulaşılamadığı anlamına gelmez.
        let local = matches!(
            &result,
            Err(WanError::NoCandidates | WanError::Io(_) | WanError::Signal(_))
        );
        let started = result
            .map_err(anyhow::Error::from)
            .with_context(|| format!("{name} ile oturum kurulamadı"))
            .and_then(|(c, link)| {
                let w = Wan::new(&c, link, &self.plan, self.sig.clone());
                chat::start(
                    c,
                    self.clock,
                    self.opts.session,
                    self.mailbox(),
                    mode,
                    Some(w),
                )
            });
        match started {
            Ok((ctl, mut events)) => {
                self.reconnect.remove(&peer);
                self.session_gen += 1;
                let gen = self.session_gen;
                self.gens.insert(peer.clone(), gen);
                self.sessions.insert(peer.clone(), (ctl.clone(), mode));
                self.emit(NodeEvent::SessionUp {
                    peer: peer.clone(),
                    name,
                    mode,
                    incoming,
                });
                let (tx, p) = (self.int.clone(), peer);
                tokio::spawn(async move {
                    while let Some(event) = events.recv().await {
                        if tx
                            .send(Internal::Session {
                                peer: p.clone(),
                                gen,
                                event,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                for w in waiters {
                    let _ = w.send(Ok(ctl.clone()));
                }
            }
            Err(e) => {
                self.reconnect_failed(&peer, local);
                self.emit(NodeEvent::ConnectFailed {
                    peer,
                    name,
                    error: format!("{e:#}"),
                });
                for w in waiters {
                    let _ = w.send(Err(anyhow!("{e:#}")));
                }
            }
        }
    }

    /// QR kanıtıyla gelen istek: kanıt geçerli bir koda uyuyorsa kabul et ve doğrulanmış
    /// kaydet; uymuyorsa sıradan bir istek gibi kullanıcıya bırak.
    fn on_pair_request(&mut self, from: PeerInfo, proof: Vec<u8>) {
        let identity = match hop_net::signaling::verify_peer(&from.peer_id, &from.identity.0) {
            Ok(i) => i,
            Err(e) => {
                self.emit(NodeEvent::Warning(format!(
                    "geçersiz eşleştirme isteği: {e}"
                )));
                return;
            }
        };
        let ok = crate::pair::Offers::new(&self.home)
            .take_matching(&identity, &proof, crate::messages::now_ms())
            .unwrap_or(false);
        if !ok {
            // Eski/yanlış kod: otomatik kabul yok, normal istek.
            self.emit(NodeEvent::FriendRequest(from));
            return;
        }
        let store = self.store();
        let name = match wan::pin(&store, &from) {
            Ok(c) => {
                if let Err(e) = store.set_verified(&c.name, true) {
                    self.emit(NodeEvent::Warning(format!("{e:#}")));
                }
                c.name
            }
            Err(e) => {
                self.emit(NodeEvent::Warning(format!("{e:#}")));
                return;
            }
        };
        let (sig, peer) = (self.sig.clone(), from.peer_id.clone());
        tokio::spawn(async move {
            if let Err(e) = sig.respond(&peer, true).await {
                tracing::warn!("eşleştirme isteği kabul edilemedi: {e}");
            }
        });
        self.emit(NodeEvent::Paired {
            peer: from.peer_id,
            name,
        });
    }

    /// Bir arkadaşın çevrimiçi durumu değişti (sunucu bildirimi ya da yeni arkadaşlık).
    fn presence(&mut self, peer_id: String, online: bool) {
        if online {
            self.online.insert(peer_id.clone());
        } else {
            self.online.remove(&peer_id);
        }
        self.emit(NodeEvent::Presence {
            name: self.name_of(&peer_id),
            peer: peer_id.clone(),
            online,
        });
        if online {
            if self.reconnect.contains_key(&peer_id) {
                let _ = self
                    .int
                    .send(Internal::Reconnect(peer_id.clone(), u64::MAX));
            } else {
                self.maybe_deliver(&peer_id);
            }
        }
    }

    /// Sunucu olayı. Düğüm bitmeliyse `true`.
    fn on_signal(&mut self, e: SigEvent) -> bool {
        match e {
            SigEvent::SignalIn { from, blob } => {
                self.rv.handle_signal(&from, &blob);
            }
            SigEvent::FriendRequestIn(p) => self.emit(NodeEvent::FriendRequest(p)),
            SigEvent::PairRequest { from, proof } => self.on_pair_request(from, proof),
            SigEvent::FriendAdded(f) => match wan::pin(&self.store(), &f.info) {
                Ok(c) => {
                    let peer = f.info.peer_id.clone();
                    self.emit(NodeEvent::FriendAdded {
                        name: c.name,
                        info: f.info,
                    });
                    // Yeni arkadaş için ayrı bir varlık bildirimi gelmez; durum bu mesajda.
                    if f.online {
                        self.presence(peer, true);
                    }
                }
                Err(e) => self.emit(NodeEvent::Warning(format!("{e:#}"))),
            },
            SigEvent::Presence { peer_id, online } => self.presence(peer_id, online),
            SigEvent::Disconnected { error } => self.emit(NodeEvent::ServerLost(error)),
            SigEvent::Connected { .. } => {
                self.emit(NodeEvent::ServerBack);
                self.kick_reconnects();
            }
            SigEvent::Stopped(r) => {
                self.emit(NodeEvent::Stopped(wan::stop_text(&r)));
                return true;
            }
        }
        false
    }
}

/// Açık bir oturuma aralık önerir. Bekleyen başka bir değişiklik varsa (ör. iki taraf aynı
/// anda değiştirdi) kısa aralarla yeniden dener; böylece en son istenen değer uygulanır.
async fn propose_interval(ctl: SessionCtl, interval_ms: u32, delay_ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    let changes = ConfigChanges {
        interval_ms: Some(interval_ms),
        ..ConfigChanges::default()
    };
    for _ in 0..10 {
        match ctl.propose(changes).await {
            Some(Err(ProposeError::Busy | ProposeError::QueueFull)) => {
                tokio::time::sleep(std::time::Duration::from_millis(jitter_ms())).await;
            }
            _ => return,
        }
    }
}

/// Reddedilen aralık önerisi en çok bu kadar yeniden denenir.
const MAX_INTERVAL_RETRIES: u8 = 6;

/// 0,5–2,5 sn rastgele bekleme: iki taraf aynı anda yeniden denerse yine çakışmasın.
fn jitter_ms() -> u64 {
    let mut b = [0u8; 2];
    let _ = getrandom::fill(&mut b);
    500 + u64::from(u16::from_le_bytes(b)) % 2_000
}

/// Sesli mesajın en büyük boyu: 5 dk, 16 kHz, 16 bit, tek kanal WAV ≈ 9,6 MB (+ pay).
pub const MAX_VOICE_BYTES: u64 = 12 * 1024 * 1024;

fn voice_dir(home: &std::path::Path) -> PathBuf {
    home.join("voice")
}
