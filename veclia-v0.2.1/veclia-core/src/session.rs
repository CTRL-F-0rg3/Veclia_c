//! Wspolna logika klienta: polaczenie, handshake Noise, przypiecie klucza serwera, kanaly zdarzen.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::sync::mpsc;
use veclia_proto::{ClientMsg, Identity, ServerMsg, fingerprint, secure_handshake};

use crate::store::{HostTrust, verify_host};
use crate::{TorManager, TransportMode, connect_target};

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

pub async fn connect(
    mode: TransportMode,
    target: &str,
    tor: &TorManager,
    home: &Path,
    identity: &Identity,
) -> Result<Connected> {
    let link = connect_target(mode, target, tor).await?;
    let (r, w) = link.split();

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
