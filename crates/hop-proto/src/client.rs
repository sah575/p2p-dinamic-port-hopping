//! Sabitlenmiş sertifikayla WSS bağlantısı (istemci tarafı).

use std::time::Duration;

use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::WebSocketStream;

use crate::tls::{client_config, server_name, TlsError};
use crate::{MAX_MESSAGE_BYTES, WS_PATH};

pub type ClientStream = WebSocketStream<TlsStream<TcpStream>>;

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("ağ hatası: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Tls(#[from] TlsError),
    #[error("WebSocket hatası: {0}")]
    Ws(Box<tokio_tungstenite::tungstenite::Error>),
    #[error("bağlantı zaman aşımına uğradı")]
    Timeout,
}

impl From<tokio_tungstenite::tungstenite::Error> for ConnectError {
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::Ws(Box::new(e))
    }
}

pub fn ws_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(MAX_MESSAGE_BYTES),
        max_frame_size: Some(MAX_MESSAGE_BYTES),
        ..Default::default()
    }
}

/// `addr` (ör. `188.132.198.43:443`) adresindeki sunucuya, sertifikası `pin` ise bağlanır.
pub async fn connect(addr: &str, pin: [u8; 32]) -> Result<ClientStream, ConnectError> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let tcp = TcpStream::connect(addr).await?;
        tcp.set_nodelay(true)?;
        let tls = TlsConnector::from(client_config(pin)?)
            .connect(server_name(), tcp)
            .await?;
        let url = format!("wss://{addr}{WS_PATH}");
        let (ws, _) =
            tokio_tungstenite::client_async_with_config(url, tls, Some(ws_config())).await?;
        Ok(ws)
    })
    .await
    .map_err(|_| ConnectError::Timeout)?
}
