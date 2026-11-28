//! Sinyal sunucusu üzerinden çalışan komutlar (`docs/FAZ2-PLAN.md` §7, §8).
//!
//! Sunucudan gelen her kimlik önce doğrulanır (`signaling::verify_peer`: sertifika geçerli,
//! `peer_id` ondan türüyor), sonra kişi listesine göre kontrol edilir (TOFU,
//! [`crate::store::KeyChanged`]). Kişi listesinde kayıtlı bir nickname için sunucu başka
//! bir kimlik gösterirse işlem durur.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use hop_core::identity::safety_number;
use hop_net::signaling::RequestResult;
use hop_proto::msg::{ErrorCode, PeerInfo};
use tokio::sync::mpsc;

use crate::messages::Mailbox;
use crate::store::{Contact, Store, Trust};
use hop_app::chat::ChatMode;
use hop_app::node::{Node, NodeEvent, NodeOpts, SendOutcome};
use hop_app::wan::*;
use tokio::io::{AsyncBufReadExt, BufReader};

fn label(info: &PeerInfo) -> String {
    match &info.nickname {
        Some(n) => format!("@{n}"),
        None => info.peer_id.clone(),
    }
}

fn mark(c: &Contact) -> &'static str {
    if c.verified {
        "✓"
    } else {
        "· (doğrulanmamış)"
    }
}

pub async fn register(store: &Store, nickname: &str, invite: Option<&str>) -> Result<()> {
    let r = connect(store).await?;
    // Hesap zaten varsa (sunucu bağlanırken söyler) yalnızca nickname değiştirilir.
    if let hop_net::signaling::ConnState::Connected {
        registered: true, ..
    } = r.sig.state()
    {
        let res = r.sig.set_nickname(nickname).await;
        r.close().await;
        let n = res.map_err(|e| anyhow::anyhow!("nickname ayarlanamadı: {e}"))?;
        println!("Hesap zaten vardı; nickname @{n} olarak ayarlandı.");
        return Ok(());
    }
    let result = r.sig.register(invite, Some(nickname)).await;
    let out = match result {
        Ok(n) => {
            println!(
                "✓ Hesap açıldı: @{} (PeerId {})",
                n.unwrap_or_default(),
                r.identity.peer_id().grouped()
            );
            Ok(())
        }
        Err(e) if e.code() == Some(ErrorCode::AlreadyRegistered) => {
            // Hesap var: nickname'i güncelle.
            match r.sig.set_nickname(nickname).await {
                Ok(n) => {
                    println!("Hesap zaten vardı; nickname @{n} olarak ayarlandı.");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("nickname ayarlanamadı: {e}")),
            }
        }
        Err(e) if e.code() == Some(ErrorCode::InvalidInvite) => Err(anyhow::anyhow!(
            "davet kodu gerekli ya da geçersiz: {e} (`hop register <nick> --invite KOD`)"
        )),
        Err(e) => Err(anyhow::anyhow!("kayıt başarısız: {e}")),
    };
    r.close().await;
    out
}

/// `hop account delete`: `yes` değilse yalnızca ne olacağını yazar. Önce sunucudaki hesap,
/// sonra bu cihazdaki profil silinir; sunucuda silinemezse yerelde hiçbir şeye dokunulmaz.
pub async fn delete_account(store: &Store, yes: bool) -> Result<()> {
    let me = store.load_identity()?;
    let (addr, _) = store.server()?;
    let r = connect(store).await?;
    let (registered, nickname) = match r.sig.state() {
        hop_net::signaling::ConnState::Connected {
            registered,
            nickname,
            ..
        } => (registered, nickname),
        _ => (false, None),
    };
    let who = nickname
        .as_deref()
        .map(|n| format!("@{n}"))
        .unwrap_or_else(|| "(nickname yok)".into());
    let local = store.profile_entries();
    if !yes {
        r.close().await;
        println!("Hesap silme — GERİ ALINAMAZ:");
        if registered {
            println!(
                "  • {addr} sunucusunda {who} (PeerId {}) hesabı silinir; arkadaşlıkların ve",
                me.peer_id().grouped()
            );
            println!(
                "    bekleyen isteklerin kalkar, çevrimiçi arkadaşların seni çevrimdışı görür."
            );
            if nickname.is_some() {
                println!("  • {who} 30 gün boyunca kimseye verilmez (taklit edilemesin diye).");
            }
        } else {
            println!(
                "  • {addr} sunucusunda bu kimliğin hesabı yok (yalnızca yerel veriler silinir)."
            );
        }
        println!(
            "  • Bu cihazda silinecekler ({}): {}",
            store.dir().display(),
            if local.is_empty() {
                "—".to_string()
            } else {
                local.join(", ")
            }
        );
        println!("    Gizli anahtarlar da silinir; sunucu ayarı (`server`) kalır.");
        println!();
        println!("Onaylıyorsan: hop account delete --yes");
        return Ok(());
    }
    let res = r.sig.delete_account().await;
    r.close().await;
    res.map_err(|e| {
        anyhow::anyhow!("hesap sunucuda silinemedi ({e}); bu cihazda hiçbir şey silinmedi")
    })?;
    if registered {
        println!("✓ Sunucudaki hesap silindi: {who}");
    } else {
        println!("Sunucuda hesap yoktu.");
    }
    let removed = store.wipe_profile()?;
    println!(
        "✓ Bu cihazdaki profil silindi: {}",
        if removed.is_empty() {
            "—".to_string()
        } else {
            removed.join(", ")
        }
    );
    Ok(())
}

pub async fn find(store: &Store, nickname: &str) -> Result<()> {
    let r = connect(store).await?;
    let found = r.sig.lookup(nickname).await;
    r.sig.shutdown().await;
    let Some(f) = found? else {
        bail!("@{nickname} bulunamadı");
    };
    println!("@{}  PeerId {}", f.nickname, f.identity.peer_id().grouped());
    println!(
        "  Güvenlik numarası: {}",
        safety_number(r.identity.public(), &f.identity)
    );
    match store.check_server_identity(Some(&f.nickname), &f.identity)? {
        Ok(Trust::Known(c)) => println!("  Kişi listende: '{}' {}", c.name, mark(&c)),
        Ok(Trust::Unknown) => println!(
            "  Kişi listende yok. İstek için: `hop request {}`",
            f.nickname
        ),
        Err(changed) => println!("  {changed}"),
    }
    Ok(())
}

pub async fn request(store: &Store, nickname: &str) -> Result<()> {
    let r = connect(store).await?;
    let out = async {
        let f = r
            .sig
            .lookup(nickname)
            .await?
            .with_context(|| format!("@{nickname} bulunamadı"))?;
        let info = PeerInfo {
            peer_id: f.peer_id.clone(),
            nickname: Some(f.nickname.clone()),
            identity: hop_proto::msg::B64(f.identity.encode()),
            since: 0,
        };
        // Önce TOFU kontrolü: anahtar değiştiyse istek bile gönderilmez.
        check(store, &info)?;
        let res = r.sig.friend_request(&f.peer_id).await?;
        let c = pin(store, &info)?;
        match res {
            RequestResult::Sent => println!(
                "✓ @{} kullanıcısına arkadaşlık isteği gönderildi (kişi listende '{}').",
                f.nickname, c.name
            ),
            RequestResult::Added(_) => println!(
                "✓ @{} de sana istek göndermişti: artık arkadaşsınız ('{}').",
                f.nickname, c.name
            ),
        }
        println!(
            "  Güvenlik numarası: {}  (`hop verify {}` ile karşılaştırın)",
            safety_number(r.identity.public(), &f.identity),
            c.name
        );
        anyhow::Ok(())
    }
    .await;
    r.close().await;
    out
}

pub async fn requests(store: &Store) -> Result<()> {
    let r = connect(store).await?;
    let res = r.sig.requests().await;
    r.close().await;
    let (incoming, outgoing) = res?;
    if incoming.is_empty() && outgoing.is_empty() {
        println!("Bekleyen istek yok.");
    }
    for i in &incoming {
        let warn = match check(store, i) {
            Ok(_) => String::new(),
            Err(e) => format!("  ⚠ {e}"),
        };
        println!(
            "← {}  `hop accept {}` / `hop reject {}`{warn}",
            label(i),
            short(i),
            short(i)
        );
    }
    for o in &outgoing {
        println!("→ {}  (kabul bekleniyor)", label(o));
    }
    Ok(())
}

/// `hop accept/reject` argümanı: nickname ya da peer_id.
fn short(i: &PeerInfo) -> String {
    i.nickname.clone().unwrap_or_else(|| i.peer_id.clone())
}

pub async fn respond(store: &Store, who: &str, accept: bool) -> Result<()> {
    let r = connect(store).await?;
    let out = async {
        let (incoming, _) = r.sig.requests().await?;
        let who_l = who.trim_start_matches('@').to_ascii_lowercase();
        let info = incoming
            .iter()
            .find(|i| {
                i.nickname.as_deref() == Some(who_l.as_str()) || i.peer_id.eq_ignore_ascii_case(who)
            })
            .with_context(|| format!("{who} adlı bekleyen istek yok (`hop requests`)"))?;
        if accept {
            check(store, info)?;
            let friend = r
                .sig
                .respond(&info.peer_id, true)
                .await?
                .context("sunucu arkadaşı döndürmedi")?;
            let c = pin(store, &friend.info)?;
            println!(
                "✓ {} ile arkadaş oldunuz (kişi listende '{}').",
                label(info),
                c.name
            );
            println!(
                "  Güvenlik numarası: {}  (`hop verify {}`)",
                safety_number(r.identity.public(), &c.identity),
                c.name
            );
        } else {
            r.sig.respond(&info.peer_id, false).await?;
            println!(
                "{} isteği reddedildi (karşı tarafa bildirilmez).",
                label(info)
            );
        }
        anyhow::Ok(())
    }
    .await;
    r.close().await;
    out
}

/// Tanılama: bu ağın NAT davranışını sunucunun STUN adresleriyle ölçer.
pub async fn nat(store: &Store) -> Result<()> {
    let r = connect(store).await?;
    let stun = match r.sig.state() {
        hop_net::signaling::ConnState::Connected { stun, .. } => stun,
        _ => Vec::new(),
    };
    r.close().await;
    if stun.is_empty() {
        bail!("sunucu STUN adresi bildirmiyor (eski sunucu ya da `--stun-addr` ayarlanmamış)");
    }
    let rep = hop_net::nat::detect(&stun, Duration::from_secs(2)).await?;
    println!("yerel adres:  {}", rep.local);
    for s in &stun {
        match rep.mapped.iter().find(|(srv, _)| srv == s) {
            Some((_, m)) => println!("  {s:<22} → dış adres {m}"),
            None => println!("  {s:<22} → cevap yok"),
        }
    }
    println!("sonuç:        {}", rep.behavior.describe());
    use hop_net::nat::NatBehavior as B;
    let strategy = match rep.behavior {
        B::NoNat | B::PortPreserving => "doğrudan bağlantı kolay; adım başı STUN gerekmez",
        B::EndpointIndependent => "doğrudan bağlantı mümkün (her adımda STUN + delme)",
        B::EndpointDependent => {
            "doğrudan bağlantı ancak karşı taraf daha serbest bir NAT'taysa; yoksa relay"
        }
        B::Unknown => "kesin değil; doğrudan yol denenir, olmazsa relay",
        B::Blocked => "UDP engelli görünüyor; relay de çalışmayabilir",
    };
    println!("strateji:     {strategy}");
    Ok(())
}

/// Tanılama: sunucudan kısa ömürlü TURN kimlik bilgisi alır.
pub async fn turn(store: &Store, show_password: bool) -> Result<()> {
    let r = connect(store).await?;
    let res = r.sig.turn_credentials().await;
    r.close().await;
    let c = match res {
        Ok(c) => c,
        Err(e) if e.code() == Some(ErrorCode::NotFriends) => {
            bail!("TURN kimlik bilgisi için en az bir arkadaş gerekli")
        }
        Err(e) if e.code() == Some(ErrorCode::Unavailable) => bail!("bu sunucuda TURN yok"),
        Err(e) => return Err(e.into()),
    };
    for u in &c.urls {
        println!("adres:      {u}");
    }
    println!("kullanıcı:  {}", c.username);
    if show_password {
        println!("şifre:      {}", c.password);
    } else {
        println!("şifre:      (gizli; göstermek için --show-password)");
    }
    println!("geçerlilik: {} sn", c.ttl.as_secs());
    Ok(())
}

pub async fn friends(store: &Store) -> Result<()> {
    let r = connect(store).await?;
    let list = r.sig.friends().await;
    r.close().await;
    let list = list?;
    if list.is_empty() {
        println!("Arkadaş yok. `hop find <nick>` ve `hop request <nick>` ile ekle.");
    }
    for f in &list {
        let status = if f.online {
            "● çevrimiçi "
        } else {
            "○ çevrimdışı"
        };
        match pin(store, &f.info) {
            Ok(c) => println!(
                "{status}  {:<16} {:<20} {}",
                c.name,
                label(&f.info),
                mark(&c)
            ),
            Err(e) => println!("{status}  {}  ⚠ {e}", label(&f.info)),
        }
    }
    Ok(())
}

fn node_opts(args: crate::SessionArgs) -> Result<NodeOpts> {
    Ok(NodeOpts {
        hello: args.hello()?,
        session: args.session_opts(),
        accept_incoming: true,
        auto_deliver: true,
        watch_network: true,
        msg_ttl_s: hop_app::messages::DEFAULT_TTL_S,
        accept_files_dir: None,
    })
}

/// Sunucuya bağlı kalır: arkadaşlardan gelen bağlantıları kabul eder (sohbet), çevrimiçi
/// olan arkadaşlara kuyruktaki mesajları teslim eder. Aynı anda birden çok oturum olabilir;
/// klavyeden yazılanlar son açılan sohbet oturumuna gider.
pub async fn online(
    store: &Store,
    args: crate::SessionArgs,
    accept_files: Option<std::path::PathBuf>,
) -> Result<()> {
    if let Some(d) = &accept_files {
        std::fs::create_dir_all(d).with_context(|| format!("{} oluşturulamadı", d.display()))?;
    }
    let mut opts = node_opts(args)?;
    opts.accept_files_dir = accept_files.clone();
    let (node, mut events) = Node::start(store.dir().to_path_buf(), opts).await?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdin_open = true;
    // Klavyenin gittiği oturum: (peer_id, ad).
    let mut current: Option<(String, String)> = None;
    loop {
        tokio::select! {
            ev = events.recv() => {
                let Some(ev) = ev else { bail!("sunucu oturumu durdu") };
                crate::ui::print_node_event(&ev);
                // Kabul klasörü yoksa dosya teklifleri reddedilir.
                if accept_files.is_none() {
                    if let NodeEvent::Session {
                        peer,
                        event:
                            hop_app::chat::SessionEvent::FileOffered {
                                fid,
                                kind: hop_core::app::FileKind::File,
                                ..
                            },
                        ..
                    } = &ev
                    {
                        let _ = node.reject_file(peer, *fid).await;
                    }
                }
                match &ev {
                    NodeEvent::SessionUp { peer, name, mode: ChatMode::Chat, .. } => {
                        current = Some((peer.clone(), name.clone()));
                    }
                    NodeEvent::SessionDown { peer, .. } => {
                        if current.as_ref().is_some_and(|(p, _)| p == peer) {
                            current = None;
                        }
                    }
                    NodeEvent::Stopped(r) => bail!("sunucu oturumu durdu: {r}"),
                    _ => {}
                }
            }
            line = lines.next_line(), if stdin_open => match line? {
                Some(l) => {
                    let ctl = match &current {
                        Some((peer, _)) => node.session(peer).await,
                        None => None,
                    };
                    match ctl {
                        Some(ctl) => { crate::ui::handle_line(&ctl, &l).await?; }
                        None if l.trim().is_empty() => {}
                        None => println!("  açık sohbet yok; mesaj bırakmak için `hop send <kişi> <metin>`"),
                    }
                }
                None => stdin_open = false,
            },
            _ = tokio::signal::ctrl_c() => {
                println!("çıkılıyor");
                node.shutdown().await;
                return Ok(());
            }
        }
    }
}

/// Teslim için bekleme süresi (bağlanma + makbuzlar).
const SEND_WAIT: Duration = Duration::from_secs(40);

/// Mesajı kuyruğa alır; karşı taraf çevrimiçiyse hemen teslim eder.
pub async fn send(store: &Store, name: &str, text: &str) -> Result<()> {
    let contact = store
        .contact(name)?
        .with_context(|| format!("'{name}' adında kişi yok (`hop contacts`)"))?;
    anyhow::ensure!(!text.trim().is_empty(), "boş mesaj");
    anyhow::ensure!(
        text.len() <= hop_core::app::MAX_TEXT,
        "mesaj en fazla {} bayt olabilir",
        hop_core::app::MAX_TEXT
    );
    let peer = contact.peer_id().to_string();
    let mailbox = Mailbox::new(store.dir(), &store.load_identity()?);
    let queued = || {
        println!(
            "⏳ kuyrukta: {name} çevrimiçi olunca teslim edilecek (`hop online` açıkken otomatik; \
             durum: `hop outbox`)"
        )
    };
    let started = Node::start(
        store.dir().to_path_buf(),
        node_opts(crate::SessionArgs::default())?,
    )
    .await;
    let (node, mut events) = match started {
        Ok(x) => x,
        Err(e) => {
            mailbox.enqueue(&peer, &hop_app::messages::Draft::new(text))?;
            println!("Sunucuya bağlanılamadı ({e:#}).");
            queued();
            return Ok(());
        }
    };
    match node.send(&peer, text).await? {
        SendOutcome::Queued { delivering: false } => {
            node.shutdown().await;
            queued();
            return Ok(());
        }
        SendOutcome::Queued { delivering: true } | SendOutcome::Sent(_) => {}
    }
    // Teslim oturumu bitene (ya da karşıdan gelen oturumda makbuz gelene) kadar bekle.
    let deadline = tokio::time::Instant::now() + SEND_WAIT;
    loop {
        if mailbox.undelivered(&peer)?.is_empty() {
            break;
        }
        let ev = tokio::select! {
            ev = events.recv() => ev,
            _ = tokio::time::sleep_until(deadline) => None,
        };
        match ev {
            None => break,
            // Bir deneme başarısız olsa da arkadaş çevrimiçiyse beklemeye devam: aynı anda iki
            // taraf bağlanmaya çalıştığında biri geri çekilir ve mesaj karşının kurduğu oturumla
            // gider (önceden burada hemen "kuyrukta" deniyordu; CI'da ara sıra düşüyordu).
            Some(
                NodeEvent::SessionDown { peer: p, .. } | NodeEvent::ConnectFailed { peer: p, .. },
            ) if p == peer => {
                if mailbox.undelivered(&peer)?.is_empty() || !node.is_online(&peer).await {
                    break;
                }
            }
            Some(NodeEvent::ConnectFailed { error, .. }) => {
                println!("Bağlantı kurulamadı ({error}).");
            }
            // Bu kısa oturumda karşının kuyruğu da gelebilir: gelen mesajlar saklanmadığı
            // için (Faz 5.2) burada gösterilir.
            Some(
                e @ NodeEvent::Session {
                    event: hop_app::chat::SessionEvent::Message { new: true, .. },
                    ..
                },
            ) => crate::ui::print_node_event(&e),
            Some(_) => {}
        }
    }
    // Karşının bu oturumda gönderdikleri (kuyruğu) gelmeyi bitirsin: gelen mesajlar
    // saklanmadığı için (Faz 5.2) oturum kapanana ya da kısa süre dolana kadar gösterilir.
    let grace = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let ev = tokio::select! {
            ev = events.recv() => ev,
            _ = tokio::time::sleep_until(grace) => None,
        };
        match ev {
            None => break,
            Some(NodeEvent::SessionDown { peer: p, .. }) if p == peer => break,
            Some(
                e @ NodeEvent::Session {
                    event: hop_app::chat::SessionEvent::Message { new: true, .. },
                    ..
                },
            ) => crate::ui::print_node_event(&e),
            Some(_) => {}
        }
    }
    node.shutdown().await;
    if mailbox.undelivered(&peer)?.is_empty() {
        println!("✓✓ teslim edildi");
    } else {
        queued();
    }
    Ok(())
}

/// Dosya gönderir ve bitene kadar ilerlemeyi yazar.
pub async fn sendfile(store: &Store, name: &str, path: std::path::PathBuf) -> Result<()> {
    let contact = store
        .contact(name)?
        .with_context(|| format!("'{name}' adında kişi yok (`hop contacts`)"))?;
    let peer = contact.peer_id().to_string();
    let (node, mut events) = Node::start(
        store.dir().to_path_buf(),
        node_opts(crate::SessionArgs::default())?,
    )
    .await?;
    let fid = match node
        .send_file(&peer, path, hop_core::app::FileKind::File)
        .await
    {
        Ok(f) => f,
        Err(e) => {
            node.shutdown().await;
            return Err(e);
        }
    };
    let result = loop {
        let Some(ev) = events.recv().await else {
            break Err(anyhow::anyhow!("düğüm durdu"));
        };
        if let NodeEvent::Session { peer: p, event, .. } = &ev {
            if *p != peer {
                continue;
            }
            use hop_app::chat::SessionEvent as S;
            match event {
                S::FileDone { fid: f, .. } if *f == fid => break Ok(()),
                S::FileFailed { fid: f, reason, .. } if *f == fid => {
                    break Err(anyhow::anyhow!("dosya gönderilemedi: {reason}"))
                }
                S::Closed(_) => break Err(anyhow::anyhow!("oturum kapandı")),
                _ => crate::ui::print_node_event(&ev),
            }
        }
    };
    node.shutdown().await;
    result?;
    println!("✓ dosya karşıya ulaştı ve doğrulandı");
    Ok(())
}

/// Kişi listesindeki bir arkadaşla sunucu üzerinden sohbet (klavyeden).
pub async fn chat(store: &Store, contact: &Contact, args: crate::SessionArgs) -> Result<()> {
    let (node, mut events) = Node::start(store.dir().to_path_buf(), node_opts(args)?).await?;
    // İlk "Çevrimiçi" satırı burada yazılmaz.
    let _ = events.try_recv();
    if !contact.verified {
        println!(
            "Not: '{}' doğrulanmamış; `hop verify {}` ile güvenlik numarasını karşılaştır.",
            contact.name, contact.name
        );
    }
    let peer = contact.peer_id().to_string();
    let friend = node
        .signal()
        .friends()
        .await?
        .into_iter()
        .find(|f| f.info.peer_id == peer);
    match friend {
        None => {
            node.shutdown().await;
            bail!(
                "'{}' sunucuda arkadaşın değil (`hop request {}` ile istek gönder)",
                contact.name,
                contact.nickname.as_deref().unwrap_or(&contact.name)
            )
        }
        Some(f) if !f.online => {
            node.shutdown().await;
            bail!(
                "'{}' şu an çevrimiçi değil (`hop online` çalıştırmalı; mesaj bırakmak için `hop send`)",
                contact.name
            )
        }
        Some(_) => {}
    }
    println!(
        "{} ile sunucu üzerinden bağlantı kuruluyor...",
        contact.name
    );
    let ctl = match node.connect(&peer, ChatMode::Chat).await {
        Ok(c) => c,
        Err(e) => {
            node.shutdown().await;
            return Err(e);
        }
    };
    let r = chat_loop(&node, &mut events, ctl, &peer, &contact.name).await;
    node.shutdown().await;
    r
}

/// Sohbet döngüsü: klavye → oturum, olaylar → ekran. Oturum kendiliğinden koparsa düğüm
/// yeniden kurar (Faz 4.2) ve sohbet yeni oturumla sürer; bu arada yazılanlar kuyruğa girer
/// ve oturum kurulunca gider.
async fn chat_loop(
    node: &Node,
    events: &mut mpsc::UnboundedReceiver<NodeEvent>,
    ctl: hop_app::chat::SessionCtl,
    peer: &str,
    name: &str,
) -> Result<()> {
    use hop_app::chat::SessionEvent;
    use hop_core::session::CloseReason;
    let mut ctl = Some(ctl);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdin_open = true;
    let mut quitting = false;
    loop {
        tokio::select! {
            line = lines.next_line(), if stdin_open => match line? {
                Some(l) => match &ctl {
                    Some(c) => {
                        if !crate::ui::handle_line(c, &l).await? {
                            quitting = true;
                        }
                    }
                    None if l.trim() == "/quit" || l.trim() == "/q" => return Ok(()),
                    None if l.trim().is_empty() || l.trim().starts_with('/') => {}
                    None => {
                        node.send(peer, l.trim()).await?;
                        println!("  ⏳ bağlantı yeniden kuruluyor; mesaj kuyrukta, bağlanınca gidecek");
                    }
                },
                None => {
                    stdin_open = false;
                    quitting = true;
                    if let Some(c) = &ctl {
                        c.close().await;
                    } else {
                        return Ok(());
                    }
                }
            },
            ev = events.recv() => {
                let Some(ev) = ev else { return Ok(()) };
                match ev {
                    NodeEvent::Session { peer: p, event, .. } if p == peer => {
                        crate::ui::print_session_event(name, &event, true);
                        if let SessionEvent::Closed(reason) = event {
                            let lost = matches!(
                                reason,
                                CloseReason::IdleTimeout | CloseReason::BindFailed | CloseReason::Expired
                            );
                            if quitting || !lost {
                                return Ok(());
                            }
                            ctl = None;
                        }
                    }
                    NodeEvent::SessionUp { peer: p, .. } if p == peer => {
                        ctl = node.session(peer).await;
                    }
                    NodeEvent::SessionDown { peer: ref p, .. } if p == peer => {}
                    NodeEvent::ReconnectGaveUp { peer: ref p, .. } if p == peer && ctl.is_none() => {
                        crate::ui::print_node_event(&ev);
                        return Ok(());
                    }
                    NodeEvent::Woke { .. } => {
                        // Uyanınca düğüm oturumu kapatıp yeniden kurar.
                        crate::ui::print_node_event(&ev);
                    }
                    other => crate::ui::print_node_event(&other),
                }
            }
            _ = tokio::signal::ctrl_c() => {
                quitting = true;
                match &ctl {
                    Some(c) => c.close().await,
                    None => return Ok(()),
                }
            }
        }
    }
}

fn quiet_opts() -> Result<NodeOpts> {
    Ok(NodeOpts {
        watch_network: false,
        ..node_opts(crate::SessionArgs::default())?
    })
}

/// QR eşleştirme daveti gösterir ve kullanılmasını bekler (Faz 4.4).
pub async fn qr(store: &Store) -> Result<()> {
    let (node, mut events) = Node::start(store.dir().to_path_buf(), quiet_opts()?).await?;
    let _ = events.try_recv(); // "Çevrimiçi" satırı
    let offer = node.pair_offer()?;
    println!("{}", hop_app::pair::qr_text(&offer.uri)?);
    println!("Bağlantı (QR okutulamıyorsa karşı tarafa gönder):");
    println!("  {}", offer.uri);
    println!();
    println!(
        "Karşı taraf `hop scan <bağlantı>` ile kullanınca eşleşilir. 10 dk geçerli, tek \
         kullanımlık. Çıkış: Ctrl+C"
    );
    let left = offer.expires_ms.saturating_sub(hop_app::messages::now_ms());
    let deadline = tokio::time::Instant::now() + Duration::from_millis(left);
    let result = loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(NodeEvent::Paired { name, .. }) => {
                    println!("✓ '{name}' ile eşleşildi: arkadaş olundu, kimlik doğrulandı (güvenlik numarası gerekmez)");
                    break Ok(());
                }
                Some(NodeEvent::FriendRequest(p)) => println!(
                    "⚠ {} geçersiz ya da kullanılmış bir kodla istek gönderdi; kendiliğinden kabul edilmedi \
                     (`hop requests`)",
                    p.nickname.clone().map(|n| format!("@{n}")).unwrap_or(p.peer_id)
                ),
                Some(NodeEvent::Stopped(r)) => break Err(anyhow::anyhow!("sunucu oturumu durdu: {r}")),
                Some(_) => {}
                None => break Err(anyhow::anyhow!("sunucu bağlantısı kapandı")),
            },
            _ = tokio::time::sleep_until(deadline) => {
                println!("… davetin süresi doldu");
                break Ok(());
            }
            _ = tokio::signal::ctrl_c() => break Ok(()),
        }
    };
    node.shutdown().await;
    result
}

/// QR eşleştirme davetini kullanır (Faz 4.4).
pub async fn scan(store: &Store, link: &str) -> Result<()> {
    // Bağlantıyı sunucuya bağlanmadan önce denetle (bozuksa ağa çıkma).
    hop_app::pair::parse_uri(link)?;
    let (node, mut events) = Node::start(
        store.dir().to_path_buf(),
        NodeOpts {
            accept_incoming: false,
            ..quiet_opts()?
        },
    )
    .await?;
    let name = match node.pair_join(link).await {
        Ok(n) => n,
        Err(e) => {
            node.shutdown().await;
            return Err(e);
        }
    };
    println!("✓ '{name}' kişi listene doğrulanmış olarak eklendi; arkadaşlık isteği gönderildi");
    // Karşı taraf daveti gösteriyorsa istek hemen kabul edilir.
    let added = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(e) = events.recv().await {
            if matches!(e, NodeEvent::FriendAdded { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if added {
        println!("✓ eşleşildi: {name} ile artık arkadaşsınız");
    } else {
        println!(
            "… {name} henüz kabul etmedi (davet süresi dolmuş, kullanılmış ya da `hop qr` kapalı olabilir); \
             istek bekliyor"
        );
    }
    node.shutdown().await;
    Ok(())
}
