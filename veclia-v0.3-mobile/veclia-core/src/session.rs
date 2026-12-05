//! Wspolna logika klienta: polaczenie, handshake Noise, przypiecie klucza serwera, kanaly zdarzen.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::sync::mpsc;
use veclia_proto::{ClientMsg, Identity, ServerMsg, fingerprint, secure_handshake};

use crate::socks::socks5_connect;
use crate::store::{HostTrust, verify_host};
use crate::{BoxRead, BoxWrite};

#[derive(Clone)]
pub struct SessionHandle {
    tx: mpsc::UnboundedSender<ClientMsg>,
}

impl SessionHandle {
    /// `false` gdy polaczenie juz nie istnieje.
    pub fn send(&self, msg: ClientMsg) -> bool {
        self.tx.send(msg).is_ok()
    }
}

pub struct Connected {
    pub handle: SessionHandle,
    /// Zdarzenia od serwera; zamkniecie kanalu = koniec polaczenia.
    pub events: mpsc::Receiver<ServerMsg>,
    pub fingerprint: String,
    pub first_contact: bool,
}

/// Laczy przez wbudowany Tor / TCP (PC).
#[cfg(feature = "tor")]
pub async fn connect(
    mode: crate::TransportMode,
    target: &str,
    tor: &crate::TorManager,
    home: &Path,
    identity: &Identity,
) -> Result<Connected> {
    let link = crate::connect_target(mode, target, tor).await?;
    let (r, w) = link.split();
    connect_stream(r, w, target, home, identity).await
}

/// Laczy przez proxy SOCKS5 (np. Orbot 127.0.0.1:9050 do adresow .onion).
pub async fn connect_socks(proxy: &str, target: &str, home: &Path, identity: &Identity) -> Result<Connected> {
    let (host, port) = target.rsplit_once(':').ok_or_else(|| anyhow!("adres musi miec postac host:port"))?;
    let port: u16 = port.parse().map_err(|_| anyhow!("niepoprawny port"))?;
    let tcp = tokio::time::timeout(Duration::from_secs(60), socks5_connect(proxy, host, port))
        .await
        .map_err(|_| anyhow!("przekroczono czas laczenia przez proxy"))??;
    let (r, w) = tcp.into_split();
    connect_stream(Box::new(r), Box::new(w), target, home, identity).await
}

/// Zwykle polaczenie TCP bez Tora (dziala tez w buildzie mobilnym).
pub async fn connect_tcp(target: &str, home: &Path, identity: &Identity) -> Result<Connected> {
    let tcp = tokio::time::timeout(Duration::from_secs(20), tokio::net::TcpStream::connect(target))
        .await
        .map_err(|_| anyhow!("przekroczono czas laczenia z {target}"))?
        .with_context(|| format!("nie mozna polaczyc z {target}"))?;
    tcp.set_nodelay(true).ok();
    let (r, w) = tcp.into_split();
    connect_stream(Box::new(r), Box::new(w), target, home, identity).await
}

/// Handshake Noise, przypiecie klucza serwera i uruchomienie petli odczytu/zapisu na dowolnym strumieniu.
pub async fn connect_stream(r: BoxRead, w: BoxWrite, target: &str, home: &Path, identity: &Identity) -> Result<Connected> {
    let (mut reader, mut writer, remote) =
        tokio::time::timeout(Duration::from_secs(45), secure_handshake(r, w, identity, true))
            .await
            .map_err(|_| anyhow!("przekroczono czas handshake"))?
            .context("handshake szyfrowania nieudany (to na pewno serwer Veclia 0.2?)")?;

    let trust = verify_host(home, target, &remote)?;

    let (tx_out, mut rx_out) = mpsc::unbounded_channel::<ClientMsg>();
    let (tx_ev, rx_ev) = mpsc::channel::<ServerMsg>(512);

    tokio::spawn(async move {
        while let Some(m) = rx_out.recv().await {
            if writer.send(&m).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Ok(Some(m)) = reader.recv::<ServerMsg>().await {
            if tx_ev.send(m).await.is_err() {
                break;
            }
        }
    });

    Ok(Connected {
        handle: SessionHandle { tx: tx_out },
        events: rx_ev,
        fingerprint: fingerprint(&remote),
        first_contact: trust == HostTrust::New,
    })
}
