use std::sync::Arc;

use anyhow::{Context, Result, bail};
use arti_client::{TorClient, TorClientConfig};
use futures::StreamExt;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{RwLock, mpsc};
use tor_rtcompat::PreferredRuntime;

pub mod session;
pub mod store;

pub type BoxRead = Box<dyn AsyncRead + Unpin + Send>;
pub type BoxWrite = Box<dyn AsyncWrite + Unpin + Send>;

/// Tryb pracy wezla / klienta: standardowy TCP, tylko Tor (.onion / obwody) albo oba naraz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    Standard,
    Tor,
    Hybrid,
}

impl TransportMode {
    pub fn label(self) -> &'static str {
        match self {
            TransportMode::Standard => "Standard",
            TransportMode::Tor => "Tor",
            TransportMode::Hybrid => "Tor+Standard",
        }
    }

    pub fn next(self) -> Self {
        match self {
            TransportMode::Standard => TransportMode::Tor,
            TransportMode::Tor => TransportMode::Hybrid,
            TransportMode::Hybrid => TransportMode::Standard,
        }
    }

    pub fn uses_tor(self) -> bool {
        !matches!(self, TransportMode::Standard)
    }
}

/// Spokojny menedzer Tor (arti-client) bez blokowania startu aplikacji.
#[derive(Clone)]
pub struct TorManager {
    client: Arc<RwLock<Option<Arc<TorClient<PreferredRuntime>>>>>,
    status: Arc<RwLock<String>>,
}

impl TorManager {
    pub fn new() -> Self {
        Self {
            client: Arc::new(RwLock::new(None)),
            status: Arc::new(RwLock::new("tor: bezczynny".to_string())),
        }
    }

    pub async fn status(&self) -> String {
        self.status.read().await.clone()
    }

    /// Uruchamia bootstrap w tle, aby start UI/serwera nie zawieszal sie na budowaniu obwodow.
    pub fn spawn_calm_bootstrap(&self) {
        let mgr = self.clone();
        tokio::spawn(async move {
            if let Err(err) = mgr.ensure_bootstrapped().await {
                let mut st = mgr.status.write().await;
                *st = format!("tor: blad bootstrapu ({err})");
            }
        });
    }

    pub async fn ensure_bootstrapped(&self) -> Result<Arc<TorClient<PreferredRuntime>>> {
        {
            let guard = self.client.read().await;
            if let Some(existing) = guard.as_ref() {
                return Ok(Arc::clone(existing));
            }
        }

        {
            let mut st = self.status.write().await;
            *st = "tor: bootstrap obwodow...".to_string();
        }

        let config = TorClientConfig::default();
        let client = TorClient::create_bootstrapped(config)
            .await
            .context("nie udalo sie uruchomic i zbootstrapowac TorClient (arti-client)")?;

        {
            let mut guard = self.client.write().await;
            *guard = Some(Arc::clone(&client));
            let mut st = self.status.write().await;
            *st = "tor: gotowy".to_string();
        }

        Ok(client)
    }


    /// Uruchamia ukryta usluge (.onion) i zwraca jej adres `xxx.onion:port` oraz strumien polaczen.
    /// Adres jest stabilny (klucz uslugi zapisuje arti w swoim katalogu stanu, per `service_name`).
    pub async fn start_onion_service(
        &self,
        service_name: &str,
        virtual_port: u16,
    ) -> Result<(String, mpsc::Receiver<arti_client::DataStream>)> {
        let client = self.ensure_bootstrapped().await?;

        let nickname = tor_hsservice::HsNickname::new(service_name.to_string())
            .context("niepoprawna nazwa uslugi .onion (uzyj malych liter, cyfr i myslnikow)")?;

        let config = tor_hsservice::config::OnionServiceConfigBuilder::default()
            .nickname(nickname)
            .build()
            .context("blad budowania OnionServiceConfig")?;

        let launched = client
            .launch_onion_service(config)
            .context("blad wywolania launch_onion_service")?;

        let Some((service, mut rend_requests)) = launched else {
            bail!("usluga .onion nie zostala uruchomiona (brak konfiguracji)");
        };

        let onion_addr = match service.onion_address() {
            Some(addr) => {
                use safelog::DisplayRedacted;
                let host = addr.display_unredacted().to_string();
                let host = if host.ends_with(".onion") { host } else { format!("{host}.onion") };
                format!("{host}:{virtual_port}")
            }
            None => bail!("brak wygenerowanego adresu .onion dla uslugi"),
        };

        let (tx_streams, rx_streams) = mpsc::channel::<arti_client::DataStream>(64);

        tokio::spawn(async move {
            // trzymamy uchwyt uslugi, zeby nie zostala zatrzymana
            let _service = service;
            while let Some(rend_req) = rend_requests.next().await {
                // kazdy klient (rendezvous) obslugiwany rownolegle
                let tx = tx_streams.clone();
                tokio::spawn(async move {
                    let Ok(mut stream_requests) = rend_req.accept().await else { return };
                    while let Some(stream_req) = stream_requests.next().await {
                        if let Ok(ds) = stream_req.accept(tor_cell::relaycell::msg::Connected::new_empty()).await {
                            if tx.send(ds).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });

        Ok((onion_addr, rx_streams))
    }

    /// Laczy z adresem .onion (np. "twojadminpokoj.onion:7777") lub hostem przez siec Tor.
    pub async fn connect_onion(&self, target: &str) -> Result<arti_client::DataStream> {
        let client = self.ensure_bootstrapped().await?;
        let stream = client
            .connect(target.trim())
            .await
            .with_context(|| format!("blad polaczenia Tor do '{target}'"))?;
        Ok(stream)
    }
}

impl Default for TorManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Polaczenie wychodzace: zwykly TCP albo strumien Tor (.onion).
pub enum OutgoingLink {
    Standard(TcpStream),
    Tor(arti_client::DataStream),
}

pub async fn connect_target(
    mode: TransportMode,
    target: &str,
    tor: &TorManager,
) -> Result<OutgoingLink> {
    let clean = target.trim();
    let is_onion = clean.to_lowercase().contains(".onion");

    match mode {
        TransportMode::Standard => {
            if is_onion {
                bail!("adres .onion wymaga trybu Tor lub Hybrid");
            }
            let tcp = TcpStream::connect(clean)
                .await
                .with_context(|| format!("blad polaczenia TCP do '{clean}'"))?;
            Ok(OutgoingLink::Standard(tcp))
        }
        TransportMode::Tor => {
            let stream = tor.connect_onion(clean).await?;
            Ok(OutgoingLink::Tor(stream))
        }
        TransportMode::Hybrid => {
            if is_onion {
                let stream = tor.connect_onion(clean).await?;
                Ok(OutgoingLink::Tor(stream))
            } else {
                match TcpStream::connect(clean).await {
                    Ok(tcp) => Ok(OutgoingLink::Standard(tcp)),
                    Err(tcp_err) => {
                        let stream = tor.connect_onion(clean).await.with_context(|| {
                            format!("TCP nieudane ({tcp_err}), fallback Tor rowniez nieudany")
                        })?;
                        Ok(OutgoingLink::Tor(stream))
                    }
                }
            }
        }
    }
}

impl OutgoingLink {
    /// Dzieli polaczenie na polowki odczytu i zapisu.
    pub fn split(self) -> (BoxRead, BoxWrite) {
        match self {
            OutgoingLink::Standard(tcp) => {
                let (r, w) = tcp.into_split();
                (Box::new(r), Box::new(w))
            }
            OutgoingLink::Tor(s) => {
                let (r, w) = tokio::io::split(s);
                (Box::new(r), Box::new(w))
            }
        }
    }
}

