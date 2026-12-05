use tokio::io::{AsyncRead, AsyncWrite};

pub mod session;
pub mod socks;
pub mod store;

/// Wbudowany Tor (arti) - wylaczony w buildzie mobilnym (tam: SOCKS5 do Orbota).
#[cfg(feature = "tor")]
mod tor;
#[cfg(feature = "tor")]
pub use tor::*;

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

