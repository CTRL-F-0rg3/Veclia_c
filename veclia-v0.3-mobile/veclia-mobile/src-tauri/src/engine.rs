//! Logika klienta bez zaleznosci od Tauri: polaczenie, sesja, zdarzenia jako JSON.
//! Zdarzenia maja dokladnie ksztalt `ServerMsg` z protokolu (`{"t":"chat", ...}`),
//! plus `{"t":"closed"}` po zamknieciu polaczenia.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use tokio::task::JoinHandle;
use veclia_core::session::{SessionHandle, connect_socks, connect_tcp};
use veclia_core::store::load_or_create_identity;
use veclia_proto::{ClientMsg, DEFAULT_PORT, Identity};

#[derive(Serialize, Clone, Debug)]
pub struct ConnectInfo {
    pub fingerprint: String,
    pub first_contact: bool,
}

pub struct Engine {
    home: PathBuf,
    identity: Identity,
    handle: Mutex<Option<SessionHandle>>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl Engine {
    pub fn new(home: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&home)?;
        let identity = load_or_create_identity(&home)?;
        Ok(Self { home, identity, handle: Mutex::new(None), pump: Mutex::new(None) })
    }

    /// `proxy`: adres SOCKS5 (np. Orbot `127.0.0.1:9050`). Wymagany dla adresow `.onion`.
    pub async fn connect(
        &self,
        target: String,
        proxy: Option<String>,
        emit: impl Fn(serde_json::Value) + Send + 'static,
    ) -> Result<ConnectInfo> {
        self.disconnect();
        let mut target = target.trim().to_lowercase();
        if target.is_empty() {
            bail!("podaj adres serwera");
        }
        if !target.contains(':') {
            target = format!("{target}:{DEFAULT_PORT}");
        }
        let proxy = proxy.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        let mut c = match &proxy {
            Some(p) => connect_socks(p, &target, &self.home, &self.identity).await?,
            None if target.contains(".onion") => {
                bail!("adres .onion wymaga Tora: wlacz Orbota i zaznacz „przez Tor (Orbot)”")
            }
            None => connect_tcp(&target, &self.home, &self.identity).await?,
        };

        let info = ConnectInfo { fingerprint: c.fingerprint.clone(), first_contact: c.first_contact };
        *self.handle.lock().unwrap() = Some(c.handle.clone());
        let pump = tokio::spawn(async move {
            while let Some(m) = c.events.recv().await {
                if let Ok(v) = serde_json::to_value(&m) {
                    emit(v);
                }
            }
            emit(serde_json::json!({ "t": "closed" }));
        });
        *self.pump.lock().unwrap() = Some(pump);
        Ok(info)
    }

    pub fn send(&self, msg: ClientMsg) -> Result<()> {
        let h = self.handle.lock().unwrap();
        let h = h.as_ref().ok_or_else(|| anyhow!("brak polaczenia"))?;
        if h.send(msg) { Ok(()) } else { Err(anyhow!("polaczenie zamkniete")) }
    }

    pub fn disconnect(&self) {
        *self.handle.lock().unwrap() = None;
        if let Some(p) = self.pump.lock().unwrap().take() {
            p.abort();
        }
    }
}
