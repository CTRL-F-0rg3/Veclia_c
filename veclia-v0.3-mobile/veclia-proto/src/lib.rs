//! Protokol Veclia v2: handshake Noise XX + zaszyfrowane ramki JSON.
//!
//! Kazde polaczenie (takze zwykly TCP) jest szyfrowane i uwierzytelniane kluczami
//! statycznymi X25519. Klucz serwera klient przypina (TOFU), klucz klienta sluzy
//! serwerowi do banow. Hasla nigdy nie ida jawnie po sieci - tylko wewnatrz kanalu Noise.

use std::io;
use std::sync::Arc;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use snow::{Builder, StatelessTransportState};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const PROLOGUE: &[u8] = b"veclia/2";
pub const DEFAULT_PORT: u16 = 7777;
/// Maksymalny rozmiar jawnej ramki (szyfrogram + 16 B tagu miesci sie w limicie Noise 65535).
pub const MAX_PLAIN: usize = 60_000;
pub const MAX_CHAT_CHARS: usize = 2000;
pub const MAX_AVATAR_BYTES: usize = 24 * 1024;

// ---------------------------------------------------------------- typy domenowe

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum JoinMode {
    /// Kazdy moze zalozyc konto w pokoju.
    Open,
    /// Konto powstaje, ale czeka na zatwierdzenie zarzadcy.
    #[default]
    Approval,
    /// Rejestracja wymaga kodu zaproszenia (zarzadca go generuje).
    Invite,
    /// Nowe konta niemozliwe; loguja sie tylko istniejace.
    Closed,
}

impl JoinMode {
    pub const ALL: [JoinMode; 4] = [JoinMode::Open, JoinMode::Approval, JoinMode::Invite, JoinMode::Closed];

    pub fn label(self) -> &'static str {
        match self {
            JoinMode::Open => "otwarty",
            JoinMode::Approval => "za zgoda zarzadcy",
            JoinMode::Invite => "kod zaproszenia",
            JoinMode::Closed => "zamkniety",
        }
    }

    pub fn next(self) -> Self {
        match self {
            JoinMode::Open => JoinMode::Approval,
            JoinMode::Approval => JoinMode::Invite,
            JoinMode::Invite => JoinMode::Closed,
            JoinMode::Closed => JoinMode::Open,
        }
    }
}

impl std::fmt::Display for JoinMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RoomInfo {
    pub id: String,
    pub title: String,
    pub join_mode: JoinMode,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MemberInfo {
    pub login: String,
    pub display: String,
    pub online: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChatEntry {
    pub from: String,
    pub display: String,
    pub text: String,
    pub ts: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    Auth {
        room: String,
        login: String,
        password: String,
        register: bool,
        display: String,
        invite: String,
    },
    Chat { text: String },
    SetAvatar { png_b64: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Hello { server: String, rooms: Vec<RoomInfo> },
    AuthOk {
        room: String,
        login: String,
        display: String,
        members: Vec<MemberInfo>,
        history: Vec<ChatEntry>,
    },
    AuthErr { reason: String },
    Pending { reason: String },
    Chat(ChatEntry),
    System { text: String },
    Members { members: Vec<MemberInfo> },
    Avatar { login: String, png_b64: String },
    Kicked { reason: String },
}

// ---------------------------------------------------------------- narzedzia

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub fn b64_encode(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

/// Czytelny odcisk klucza publicznego: `ab12-cd34-...` (8 grup, 128 bitow).
pub fn fingerprint(public: &[u8]) -> String {
    let digest = Sha256::digest(public);
    let h = hex(&digest[..16]);
    h.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("-")
}

// ---------------------------------------------------------------- kanal Noise

#[derive(Clone)]
pub struct Identity {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

impl Identity {
    pub fn generate() -> io::Result<Self> {
        let params = NOISE_PARAMS.parse().map_err(nerr)?;
        let kp = Builder::new(params).generate_keypair().map_err(nerr)?;
        Ok(Self { private: kp.private, public: kp.public })
    }

    pub fn public_hex(&self) -> String {
        hex(&self.public)
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public)
    }
}

fn nerr<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

async fn write_hs<W: AsyncWrite + Unpin>(w: &mut W, msg: &[u8]) -> io::Result<()> {
    w.write_all(&(msg.len() as u16).to_be_bytes()).await?;
    w.write_all(msg).await?;
    w.flush().await
}

async fn read_hs<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut l = [0u8; 2];
    r.read_exact(&mut l).await?;
    let n = u16::from_be_bytes(l) as usize;
    if n > 1024 {
        return Err(nerr("zbyt dluga wiadomosc handshake"));
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b).await?;
    Ok(b)
}

pub struct SecureReader<R> {
    r: R,
    st: Arc<StatelessTransportState>,
    nonce: u64,
}

pub struct SecureWriter<W> {
    w: W,
    st: Arc<StatelessTransportState>,
    nonce: u64,
}

/// Wykonuje handshake Noise XX. Zwraca zaszyfrowane polowki i klucz publiczny drugiej strony.
pub async fn secure_handshake<R, W>(
    mut r: R,
    mut w: W,
    id: &Identity,
    initiator: bool,
) -> io::Result<(SecureReader<R>, SecureWriter<W>, Vec<u8>)>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let params = NOISE_PARAMS.parse().map_err(nerr)?;
    let b = Builder::new(params).prologue(PROLOGUE).local_private_key(&id.private);
    let mut hs = if initiator { b.build_initiator() } else { b.build_responder() }.map_err(nerr)?;
    let mut buf = vec![0u8; 1024];

    if initiator {
        let n = hs.write_message(&[], &mut buf).map_err(nerr)?;
        write_hs(&mut w, &buf[..n]).await?;
        let m = read_hs(&mut r).await?;
        hs.read_message(&m, &mut buf).map_err(nerr)?;
        let n = hs.write_message(&[], &mut buf).map_err(nerr)?;
        write_hs(&mut w, &buf[..n]).await?;
    } else {
        let m = read_hs(&mut r).await?;
        hs.read_message(&m, &mut buf).map_err(nerr)?;
        let n = hs.write_message(&[], &mut buf).map_err(nerr)?;
        write_hs(&mut w, &buf[..n]).await?;
        let m = read_hs(&mut r).await?;
        hs.read_message(&m, &mut buf).map_err(nerr)?;
    }

    let remote = hs.get_remote_static().ok_or_else(|| nerr("brak klucza drugiej strony"))?.to_vec();
    let st = Arc::new(hs.into_stateless_transport_mode().map_err(nerr)?);
    Ok((
        SecureReader { r, st: Arc::clone(&st), nonce: 0 },
        SecureWriter { w, st, nonce: 0 },
        remote,
    ))
}

impl<W: AsyncWrite + Unpin> SecureWriter<W> {
    pub async fn send<T: Serialize>(&mut self, msg: &T) -> io::Result<()> {
        let plain = serde_json::to_vec(msg).map_err(nerr)?;
        if plain.len() > MAX_PLAIN {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "za duza ramka"));
        }
        let mut out = vec![0u8; plain.len() + 16];
        let n = self.st.write_message(self.nonce, &plain, &mut out).map_err(nerr)?;
        self.nonce += 1;
        self.w.write_all(&(n as u16).to_be_bytes()).await?;
        self.w.write_all(&out[..n]).await?;
        self.w.flush().await
    }
}

impl<R: AsyncRead + Unpin> SecureReader<R> {
    /// `Ok(None)` = czyste zamkniecie polaczenia.
    pub async fn recv<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        let mut l = [0u8; 2];
        match self.r.read_exact(&mut l).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let n = u16::from_be_bytes(l) as usize;
        if n < 16 {
            return Err(nerr("niepoprawna dlugosc ramki"));
        }
        let mut ct = vec![0u8; n];
        self.r.read_exact(&mut ct).await?;
        let mut plain = vec![0u8; n];
        let len = self.st.read_message(self.nonce, &ct, &mut plain).map_err(nerr)?;
        self.nonce += 1;
        serde_json::from_slice(&plain[..len]).map(Some).map_err(nerr)
    }
}
