//! Çevrimiçi bağlantılar (yalnızca bellekte; veritabanına yazılmaz).
//!
//! Her kimliği doğrulanmış bağlantı bir kanalla kaydolur; başka bağlantılar ona
//! bildirim (`friend_request_in`, `friend_added`, …) gönderebilir. Faz 2'de bir hesap =
//! bir cihaz: aynı hesap yeniden bağlanırsa eski bağlantı kapatılır.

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
        let mut conns = self.server.online.lock();
        if conns
            .get(&self.peer_id)
            .is_some_and(|(id, _)| *id == self.id)
        {
            conns.remove(&self.peer_id);
        }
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
        if let Some((_, old)) = server.online.lock().insert(peer_id.to_string(), (id, tx)) {
            let _ = old.try_send(Event::Kick);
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

    /// Çevrimiçiyse bildirimi kuyruğa koyar; teslim edildiyse `true`.
    pub fn notify(&self, peer_id: &str, msg: ServerMsg) -> bool {
        match self.lock().get(peer_id) {
            Some((_, tx)) => tx.try_send(Event::Msg(msg)).is_ok(),
            None => false,
        }
    }

    pub fn is_online(&self, peer_id: &str) -> bool {
        self.lock().contains_key(peer_id)
    }
}
