//! `hop_core::turn::TurnClient`'ı bir UDP soketi üzerinde çalıştıran küçük async yardımcı
//! (Faz 3.6). Oturum sürücüsüne entegrasyon 3.7'de; burada tanılama ve testler için tek bir
//! allocation yönetilir.

use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use hop_core::turn::{TurnClient, TurnEvent};
use tokio::net::UdpSocket;

/// Soket + TURN istemcisi.
pub struct TurnSocket {
    sock: UdpSocket,
    client: TurnClient,
    start: Instant,
}

impl TurnSocket {
    /// Allocation alır; `timeout` içinde gelmezse hata.
    pub async fn allocate(
        server: SocketAddr,
        username: &str,
        password: &str,
        timeout: Duration,
    ) -> io::Result<(Self, SocketAddr)> {
        let bind: SocketAddr = if server.is_ipv4() {
            "0.0.0.0:0".parse().expect("sabit")
        } else {
            "[::]:0".parse().expect("sabit")
        };
        let mut t = Self {
            sock: UdpSocket::bind(bind).await?,
            client: TurnClient::new(server, username, password),
            start: Instant::now(),
        };
        let now = t.now();
        t.client.allocate(now);
        let relayed = t
            .drive_until(timeout, |e| match e {
                TurnEvent::Allocated { relayed, .. } => Some(Ok(*relayed)),
                TurnEvent::Failed(m) => Some(Err(io::Error::other(m.clone()))),
                _ => None,
            })
            .await??;
        Ok((t, relayed))
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// `peer` için kanal bağlar ve bağlanmasını bekler.
    pub async fn bind(&mut self, peer: SocketAddr, timeout: Duration) -> io::Result<()> {
        let now = self.now();
        self.client.bind_channel(peer, now);
        self.drive_until(timeout, |e| match e {
            TurnEvent::ChannelBound(p) if *p == peer => Some(()),
            _ => None,
        })
        .await
    }

    pub async fn send_to(&self, peer: SocketAddr, data: &[u8]) -> io::Result<()> {
        let packet = self.client.encode_send(peer, data);
        self.sock.send_to(&packet, self.client.server()).await?;
        Ok(())
    }

    /// Relay üzerinden gelen sıradaki veri.
    pub async fn recv(&mut self, timeout: Duration) -> io::Result<(SocketAddr, Vec<u8>)> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = [0u8; 1500];
        loop {
            self.flush().await?;
            let wake = self
                .client
                .poll_timeout()
                .map(|t| tokio::time::Instant::from_std(self.start + Duration::from_millis(t)))
                .unwrap_or(deadline)
                .min(deadline);
            tokio::select! {
                _ = tokio::time::sleep_until(wake) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "relay'den veri gelmedi"));
                    }
                    let now = self.now();
                    self.client.handle_timeout(now);
                }
                r = self.sock.recv_from(&mut buf) => {
                    let (n, from) = r?;
                    if from != self.client.server() {
                        continue;
                    }
                    let now = self.now();
                    if let Some(got) = self.client.handle_packet(&buf[..n], now) {
                        return Ok(got);
                    }
                }
            }
        }
    }

    pub async fn release(mut self) -> io::Result<()> {
        let now = self.now();
        self.client.release(now);
        self.flush().await
    }

    async fn flush(&mut self) -> io::Result<()> {
        while let Some(p) = self.client.poll_transmit() {
            self.sock.send_to(&p, self.client.server()).await?;
        }
        Ok(())
    }

    /// Olay `f` bir değer döndürene kadar istemciyi yürütür.
    async fn drive_until<T>(
        &mut self,
        timeout: Duration,
        mut f: impl FnMut(&TurnEvent) -> Option<T>,
    ) -> io::Result<T> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = [0u8; 1500];
        loop {
            self.flush().await?;
            while let Some(ev) = self.client.poll_event() {
                if let Some(v) = f(&ev) {
                    return Ok(v);
                }
            }
            let wake = self
                .client
                .poll_timeout()
                .map(|t| tokio::time::Instant::from_std(self.start + Duration::from_millis(t)))
                .unwrap_or(deadline)
                .min(deadline);
            tokio::select! {
                _ = tokio::time::sleep_until(wake) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "TURN sunucusu zamanında cevap vermedi"));
                    }
                    let now = self.now();
                    self.client.handle_timeout(now);
                }
                r = self.sock.recv_from(&mut buf) => {
                    let (n, from) = r?;
                    if from == self.client.server() {
                        let now = self.now();
                        self.client.handle_packet(&buf[..n], now);
                    }
                }
            }
        }
    }
}
