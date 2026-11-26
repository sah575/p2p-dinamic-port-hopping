//! CLI'nin metin arayüzü: `hop_app` olaylarını ekrana yazar, klavye satırlarını oturuma
//! iletir (Faz 4.1'den önce `main.rs: chat_loop` içindeydi; metinler aynı).

use anyhow::Result;
use hop_app::chat::{SessionCtl, SessionEvent};
use hop_app::messages::now_ms;
use hop_app::node::NodeEvent;
use hop_app::wan::WanNotice;
use hop_core::config::Mode;
use hop_core::session::{CloseReason, ConfigEvent};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::{changes_text, parse_config_command, print_help, reject_text};

/// Oturum olayını yazar. `interactive`: sohbet (teslim kipinde bağlantı satırları yazılmaz).
pub fn print_session_event(peer: &str, ev: &SessionEvent, interactive: bool) {
    match ev {
        SessionEvent::FileOffered { name, size, .. } => {
            println!("[{peer}] 📎 dosya gönderiyor: {name} ({})", hop_app::files::human(*size))
        }
        SessionEvent::FileSending { name, size, .. } => {
            println!("📎 {name} ({}) teklif edildi; karşı tarafın kabulü bekleniyor", hop_app::files::human(*size))
        }
        SessionEvent::FileProgress { done, size, incoming, .. } => {
            let pct = done * 100 / (*size).max(1);
            if pct % 10 == 0 || done == size {
                println!("  {} %{pct} ({} / {})", if *incoming { "↓" } else { "↑" }, hop_app::files::human(*done), hop_app::files::human(*size));
            }
        }
        SessionEvent::FileDone { name, incoming: true, path, .. } => println!(
            "[{peer}] ✓ dosya alındı ve doğrulandı: {}",
            path.as_ref().map_or(name.clone(), |p| p.display().to_string())
        ),
        SessionEvent::FileDone { name, incoming: false, .. } => {
            println!("✓ {name} karşıya ulaştı ve doğrulandı")
        }
        SessionEvent::FileFailed { reason, incoming, .. } => println!(
            "✗ dosya {}: {reason}",
            if *incoming { "alınamadı" } else { "gönderilemedi" }
        ),
        SessionEvent::Started {
            peer: id,
            wan,
            mode,
            interval_ms,
            peer_ip,
            relay,
        } => {
            if !interactive {
                return;
            }
            let transport = match mode {
                Mode::Auto => "AUTO",
                Mode::Udp => "UDP",
                Mode::Tcp => "TCP",
            };
            match relay {
                None if *wan => println!("  yol: {peer_ip} (doğrudan)"),
                _ => {}
            }
            println!(
                "Bağlandı: {peer} ({}) · {transport} · her {} sn'de port değişir · /help",
                id.grouped(),
                interval_ms / 1000
            );
            if let Some(server) = relay {
                println!(
                    "  doğrudan yol bulunamadı: relay üzerinden ({server}); içerik uçtan uca \
                     şifreli, relay portu da her adımda değişir"
                );
            }
        }
        SessionEvent::PendingResent(n) => {
            println!("✓ {peer}: bekleyen {n} mesaj gönderildi, makbuz bekleniyor")
        }
        SessionEvent::Message {
            text,
            sent_at_ms,
            new,
            reply,
            ..
        } => {
            if let (true, Some(r)) = (*new, reply) {
                println!("[{peer}] ↪ “{}”", r.snippet);
            }
            if *new {
                let age_s = now_ms().saturating_sub(*sent_at_ms) / 1000;
                if age_s >= 60 {
                    println!("[{peer}] {text}  ({} önce yazıldı)", ago(age_s));
                } else {
                    println!("[{peer}] {text}");
                }
            }
        }
        SessionEvent::Legacy(t) => println!("[{peer}] {t}"),
        SessionEvent::Delivered { text: Some(t), .. } => {
            println!("✓✓ {peer} aldı: {}", snippet(t))
        }
        SessionEvent::Delivered { text: None, .. } => {}
        SessionEvent::DeliverTimeout(n) => println!(
            "… {peer}: {n} mesajın makbuzu gelmedi; sonraki bağlantıda yeniden gönderilecek"
        ),
        SessionEvent::Step {
            step,
            transport,
            local_port,
            peer_port,
        } => tracing::info!(
            "↻ adım {step} · {transport:?} · yerel port {} · karşı port {peer_port}",
            local_port.map_or("—".into(), |p| p.to_string())
        ),
        SessionEvent::Silent(true) => tracing::warn!("{peer} bir süredir sessiz..."),
        SessionEvent::Silent(false) => tracing::info!("{peer} tekrar ulaşılabilir"),
        SessionEvent::Emergency {
            step,
            level,
            initiated_by_us,
        } => tracing::warn!(
            "⚠ acil durum: adım {step} · seviye {level} · {}",
            match (
                *level >= hop_core::session::WAN_RELAY_LEVEL,
                initiated_by_us
            ) {
                (true, _) => "relay'e geçildi",
                (false, true) => "sessizlik algılandı, acil porta geçildi",
                (false, false) => "karşı taraf acil porta geçti, uyuldu",
            }
        ),
        SessionEvent::Rekeyed { step, epoch } => tracing::info!(
            "🔑 oturum anahtarları yenilendi (adım {step}'ten itibaren, #{epoch})"
        ),
        SessionEvent::Config(ev) => match ev {
            ConfigEvent::Accepted { effective_step, .. } => {
                println!("  ✓ {peer} öneriyi kabul etti; adım {effective_step}'te geçerli")
            }
            ConfigEvent::Rejected { reason, .. } => {
                println!("  ✗ öneri uygulanmadı: {}", reject_text(*reason))
            }
            ConfigEvent::PeerProposed {
                effective_step,
                changes,
                ..
            } => println!(
                "  ⚙ {peer} ayar değişikliği önerdi ve kabul edildi: {} (adım {effective_step}'ten itibaren)",
                changes_text(changes)
            ),
            ConfigEvent::Applied { step, changes, .. } => tracing::info!(
                "⚙ yeni ayarlar yürürlükte (adım {step}): {}",
                changes_text(changes)
            ),
        },
        SessionEvent::Relay(WanNotice::RelayRequested) => {
            println!("  ↯ doğrudan yol kurtarılamadı, relay'e geçiliyor…")
        }
        SessionEvent::Relay(WanNotice::RelayActive(server)) => {
            println!("  ↯ relay üzerinden devam ({server})")
        }
        SessionEvent::Relay(WanNotice::RelayError(e)) => println!("  ✗ relay alınamadı: {e}"),
        SessionEvent::BadMessage(e) => {
            tracing::warn!("{peer}: çözülemeyen uygulama mesajı ({e})")
        }
        SessionEvent::Closed(reason) => {
            if interactive {
                println!("Bağlantı bitti: {}", close_text(*reason));
            }
        }
    }
}

pub fn close_text(r: CloseReason) -> &'static str {
    match r {
        CloseReason::Local => "oturum kapatıldı",
        CloseReason::Remote => "karşı taraf oturumu kapattı",
        CloseReason::IdleTimeout => "karşı taraftan uzun süre haber alınamadı",
        CloseReason::BindFailed => "port açılamadı",
        CloseReason::ProtocolError => "karşı taraf protokol hatası yaptı",
        CloseReason::Expired => "oturum süresi doldu",
    }
}

/// Düğüm olayını yazar (oturum olayları dahil).
pub fn print_node_event(ev: &NodeEvent) {
    match ev {
        NodeEvent::Online { peer_id, nickname } => println!(
            "Çevrimiçi {} (PeerId {}). Arkadaşlarından gelen bağlantılar kabul edilir, \
             kuyruktaki mesajlar çevrimiçi olunca teslim edilir. Çıkış: Ctrl+C",
            nickname
                .as_ref()
                .map(|n| format!("@{n}"))
                .unwrap_or_default(),
            peer_id.grouped()
        ),
        NodeEvent::ServerLost(e) => println!("… sunucu bağlantısı koptu ({e}); yeniden deneniyor"),
        NodeEvent::ServerBack => println!("✓ sunucuya yeniden bağlanıldı"),
        NodeEvent::Stopped(r) => println!("✗ sunucu oturumu durdu: {r}"),
        NodeEvent::FriendRequest(p) => println!(
            "📨 {} arkadaşlık isteği gönderdi: `hop accept {}`",
            label(p),
            p.nickname
                .clone()
                .unwrap_or_else(|| p.peer_id[..8].to_string())
        ),
        NodeEvent::FriendAdded { name, info } => {
            println!("✓ {} artık arkadaşın ('{name}')", label(info))
        }
        NodeEvent::Presence { name, online, .. } => println!(
            "{} {name} {}",
            if *online { "●" } else { "○" },
            if *online {
                "çevrimiçi"
            } else {
                "çevrimdışı"
            }
        ),
        NodeEvent::Warning(w) => println!("⚠ {w}"),
        NodeEvent::UnknownRejected(id) => println!("✗ kişi listesinde olmayan {id} reddedildi"),
        NodeEvent::Delivering { name, pending, .. } => {
            println!("→ {name} çevrimiçi; {pending} bekleyen mesaj teslim ediliyor")
        }
        NodeEvent::SessionUp { .. } => {}
        NodeEvent::Session { name, event, .. } => print_session_event(name, event, true),
        NodeEvent::SessionDown { name, .. } => {
            println!("… beklemeye devam ({name} ile oturum bitti)")
        }
        NodeEvent::ConnectFailed { name, error, .. } => {
            println!("✗ {name}: bağlantı kurulamadı ({error}); sonra yeniden denenecek")
        }
        NodeEvent::NetworkChanged { after, .. } => {
            let a: Vec<String> = after.iter().map(|ip| ip.to_string()).collect();
            println!("↯ ağ değişti ({}); bağlantılar sınanıyor", a.join(", "))
        }
        NodeEvent::Woke { slept } => println!(
            "↯ cihaz uyandı ({} sn uyudu); bağlantılar yeniden kuruluyor",
            slept.as_secs()
        ),
        NodeEvent::Reconnecting { name, attempt, .. } => {
            println!("↻ {name} ile yeniden bağlanılıyor (deneme {attempt})")
        }
        NodeEvent::Paired { name, .. } => {
            println!("✓ QR ile eşleşildi: '{name}'")
        }
        NodeEvent::Expired { ids, .. } => {
            println!("· {} mesajın süresi doldu, silindi", ids.len())
        }
        NodeEvent::ReconnectGaveUp { name, .. } => {
            println!("✗ {name} ile bağlantı yeniden kurulamadı; mesajlar kuyrukta bekleyecek")
        }
    }
}

fn label(info: &hop_proto::msg::PeerInfo) -> String {
    match &info.nickname {
        Some(n) => format!("@{n}"),
        None => info.peer_id.clone(),
    }
}

/// Klavye satırı → oturum. `false`: oturum kapatılmak istendi (`/quit`).
pub async fn handle_line(ctl: &SessionCtl, line: &str) -> Result<bool> {
    let l = line.trim();
    match l {
        "" => {}
        "/quit" | "/q" => {
            ctl.close().await;
            return Ok(false);
        }
        "/help" => print_help(),
        "/status" => print_status(ctl).await,
        cmd if cmd.starts_with('/') => match parse_config_command(cmd) {
            Ok(changes) => match ctl.propose(changes).await {
                Some(Ok((_, step))) => println!(
                    "  → öneri gönderildi; karşı taraf kabul ederse adım {step}'te geçerli olacak"
                ),
                Some(Err(e)) => println!("  ✗ öneri yapılamadı: {e}"),
                None => {}
            },
            Err(msg) => println!("  {msg}"),
        },
        text => {
            ctl.send(text).await?;
        }
    }
    Ok(true)
}

async fn print_status(ctl: &SessionCtl) {
    let Some(s) = ctl.status().await else {
        return;
    };
    println!(
        "  adım {} · {:?} · yerel port {} · karşı {} · RTT {} · son paket {} ms önce{}",
        s.step,
        s.transport,
        s.local_port.map_or("—".into(), |p| p.to_string()),
        s.peer_addr,
        s.srtt_ms.map_or("—".into(), |r| format!("{r} ms")),
        s.last_recv_ago_ms,
        if s.unacked {
            " · onay bekleyen var"
        } else {
            ""
        },
    );
    if let Some(off) = s.clock_offset_ms {
        println!(
            "  saat: karşıyla fark {off:+} ms{}",
            if s.clock_reference {
                " · (saat referansı bu taraf)".to_string()
            } else {
                format!(" · bu oturumda {:+} ms düzeltildi", s.clock_adjusted_ms)
            }
        );
    }
    println!("  anahtar yenileme: {} kez", s.key_epoch);
    if s.emergency_level > 0 {
        println!(
            "  ⚠ bu adımda acil yol kullanılıyor (seviye {})",
            s.emergency_level
        );
    }
    println!(
        "  ağ durumu: {}",
        match s.net_state {
            hop_core::auto::NetState::Stable => "stabil",
            hop_core::auto::NetState::Congested => "tıkanık (UDP ağırlıklı)",
        }
    );
    if let Some(p) = s.peer_stats {
        println!(
            "  karşı tarafın ölçümü (adım {}): RTT {} · kayıp ‰{} · {} parça",
            p.step,
            if p.rtt_ms == hop_core::control::RTT_UNKNOWN {
                "—".into()
            } else {
                format!("{} ms", p.rtt_ms)
            },
            p.loss_permille,
            p.samples,
        );
    }
}

/// Tek oturumla klavyeden sohbet: satırlar oturuma, olaylar ekrana. Oturum kapanınca döner.
/// `close_on_eof`: stdin kapanınca oturumu kapat.
pub async fn chat_front(
    ctl: SessionCtl,
    mut events: mpsc::UnboundedReceiver<SessionEvent>,
    peer: &str,
    close_on_eof: bool,
) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdin_open = true;
    loop {
        tokio::select! {
            line = lines.next_line(), if stdin_open => match line? {
                Some(l) => { handle_line(&ctl, &l).await?; }
                None => {
                    stdin_open = false;
                    if close_on_eof {
                        ctl.close().await;
                    }
                }
            },
            ev = events.recv() => match ev {
                Some(ev) => {
                    print_session_event(peer, &ev, true);
                    if matches!(ev, SessionEvent::Closed(_)) {
                        return Ok(());
                    }
                }
                None => return Ok(()),
            },
            _ = tokio::signal::ctrl_c() => ctl.close().await,
        }
    }
}

pub fn ago(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} dk", s / 60),
        s if s < 86_400 => format!("{} sa", s / 3600),
        s => format!("{} gün", s / 86_400),
    }
}

pub fn snippet(t: &str) -> String {
    let mut s: String = t.chars().take(40).collect();
    if t.chars().count() > 40 {
        s.push('…');
    }
    s
}
