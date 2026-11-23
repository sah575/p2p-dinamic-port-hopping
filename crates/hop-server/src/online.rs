//! Çevrimiçi bağlantılar (yalnızca bellekte; veritabanına yazılmaz).
//!
//! Her kimliği doğrulanmış bağlantı bir kanalla kaydolur; başka bağlantılar ona
//! bildirim (`friend_request_in`, `friend_added`, …) gönderebilir. Faz 2'de bir hesap =
//! bir cihaz: aynı hesap yeniden bağlanırsa eski bağlantı kapatılır.
//!
//! Bir hesap çevrimiçi olunca ya da bağlantısı bitince **yalnızca çevrimiçi arkadaşlarına**
//! `presence` bildirilir.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hop_proto::msg::ServerMsg;
use tokio::sync::mpsc;

/// Bir bağlantının kuyruğunda en fazla bekleyen bildirim. Dolarsa yenileri düşer;
/// istemci `requests` / `friends` ile durumu her zaman yeniden alabilir.
const QUEUE: usize = 64;

#[derive(Debug)]
pub enum Event {
    Msg(ServerMsg),
    /// Aynı hesap başka bir bağlantıdan girdi.
    Kick,
}

#[derive(Default)]
pub struct Online {
    conns: Mutex<HashMap<String, (u64, mpsc::Sender<Event>)>>,
    next_id: AtomicU64,
}

/// Bağlantı bitince (hata ya da panik dahil) kaydı siler.
pub struct OnlineGuard {
    server: Arc<crate::server::Server>,
    peer_id: String,
    id: u64,
}

impl Drop for OnlineGuard {
    fn drop(&mut self) {
        let removed = {
            let mut conns = self.server.online.lock();
            let mine = conns
                .get(&self.peer_id)
                .is_some_and(|(id, _)| *id == self.id);
            if mine {
                conns.remove(&self.peer_id);
            }
            mine
        };
        // Yerine yeni bağlantı geçtiyse hesap hâlâ çevrimiçi: bildirim yok.
        if removed {
            announce(&self.server, &self.peer_id, false);
        }
    }
}

/// Teslim sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    Offline,
    /// Alıcının kuyruğu dolu.
    Full,
}

/// `peer_id`'nin durumunu çevrimiçi arkadaşlarına bildirir.
fn announce(server: &crate::server::Server, peer_id: &str, online: bool) {
    let friends = match server.db.friends(peer_id) {
        Ok(f) => f,
        Err(e) => {
            tracing::error!("varlık bildirimi için arkadaşlar okunamadı: {e}");
            return;
        }
    };
    for f in friends {
        server.online.deliver(
            &f.peer_id,
            ServerMsg::Presence {
                peer_id: peer_id.to_string(),
                online,
            },
        );
    }
}

impl Online {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, mpsc::Sender<Event>)>> {
        self.conns.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bağlantıyı kaydeder; varsa aynı hesabın eski bağlantısına `Kick` gönderir.
    pub fn register(
        server: &Arc<crate::server::Server>,
        peer_id: &str,
    ) -> (OnlineGuard, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let id = server.online.next_id.fetch_add(1, Ordering::Relaxed);
        let old = server.online.lock().insert(peer_id.to_string(), (id, tx));
        match old {
            Some((_, old)) => {
                let _ = old.try_send(Event::Kick);
            }
            None => announce(server, peer_id, true),
        }
        (
            OnlineGuard {
                server: server.clone(),
                peer_id: peer_id.to_string(),
                id,
            },
            rx,
        )
    }

    /// Çevrimiçiyse mesajı bağlantının kuyruğuna koyar.
    pub fn deliver(&self, peer_id: &str, msg: ServerMsg) -> Delivery {
        match self.lock().get(peer_id) {
            Some((_, tx)) => match tx.try_send(Event::Msg(msg)) {
                Ok(()) => Delivery::Delivered,
                Err(mpsc::error::TrySendError::Full(_)) => Delivery::Full,
                Err(mpsc::error::TrySendError::Closed(_)) => Delivery::Offline,
            },
            None => Delivery::Offline,
        }
    }

    pub fn is_online(&self, peer_id: &str) -> bool {
        self.lock().contains_key(peer_id)
    }
}
