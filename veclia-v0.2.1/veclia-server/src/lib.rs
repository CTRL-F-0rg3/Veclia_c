//! Silnik serwera Veclia: pokoje, konta per pokoj, kontrola wstepu przez zarzadce, szyfrowane polaczenia.
//! Interfejsy zarzadcy (TUI / GUI) korzystaja z metod `Server` (approve, kick, ban, ...) i `snapshot()`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use veclia_core::store::{load_or_create_identity, write_private};
use veclia_core::{BoxRead, BoxWrite, TorManager};
use veclia_proto::*;

const HISTORY_LEN: usize = 100;
const LOG_LEN: usize = 200;
const MAX_AUTH_FAILS: u32 = 8;

// ------------------------------------------------------------------ stan trwaly

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Account {
    login: String,
    display: String,
    pass_hash: String,
    approved: bool,
    banned: bool,
    /// Klucze urzadzen (Noise), z ktorych konto sie logowalo - do banowania.
    keys: Vec<String>,
    avatar_b64: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Room {
    id: String,
    title: String,
    join_mode: JoinMode,
    hidden: bool,
    invite: String,
    accounts: BTreeMap<String, Account>,
    banned_keys: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct State {
    server_name: String,
    /// Publiczny adres (domena / IP WAN) podany przez zarzadce - tylko do wyswietlania innym.
    #[serde(default)]
    public_addr: String,
    rooms: BTreeMap<String, Room>,
}

struct Conn {
    tx: mpsc::Sender<ServerMsg>,
    kill: Arc<Notify>,
    room: Option<String>,
    login: Option<String>,
}

// ------------------------------------------------------------------ publiczne typy

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub name: String,
    /// `None` = bez nasluchu TCP (tylko .onion).
    pub tcp_bind: Option<SocketAddr>,
    pub onion: bool,
    /// Publiczny adres serwera (np. `czat.example.com` albo `203.0.113.5:7777`) - pokazywany w panelu.
    pub public_addr: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PendingSnap {
    pub login: String,
    pub display: String,
}

#[derive(Clone, Debug)]
pub struct MemberSnap {
    pub login: String,
    pub display: String,
    pub online: bool,
    pub banned: bool,
}

#[derive(Clone, Debug)]
pub struct RoomSnap {
    pub id: String,
    pub title: String,
    pub join_mode: JoinMode,
    pub hidden: bool,
    pub invite: String,
    pub pending: Vec<PendingSnap>,
    pub members: Vec<MemberSnap>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub server_name: String,
    /// (etykieta, adres do przekazania innym)
    pub addrs: Vec<(String, String)>,
    pub fingerprint: String,
    pub tor_status: String,
    pub onion_started: bool,
    pub rooms: Vec<RoomSnap>,
    pub log: Vec<String>,
}

// ------------------------------------------------------------------ serwer

struct Inner {
    state: Mutex<State>,
    conns: Mutex<HashMap<u64, Conn>>,
    history: Mutex<HashMap<String, VecDeque<ChatEntry>>>,
    addrs: Mutex<Vec<(String, String)>>,
    log: Mutex<VecDeque<String>>,
    tor: TorManager,
    identity: Identity,
    data_dir: PathBuf,
    next_id: AtomicU64,
    onion_started: AtomicBool,
    tcp_port: AtomicU16,
}

#[derive(Clone)]
pub struct Server {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Server")
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?; // UDP: nic nie jest wysylane
    Some(s.local_addr().ok()?.ip())
}

fn gen_invite() -> String {
    let mut b = [0u8; 5];
    OsRng.fill_bytes(&mut b);
    hex(&b)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn norm_login(s: &str) -> Option<String> {
    let l = s.trim().to_lowercase();
    let ok = (2..=24).contains(&l.len())
        && l.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    ok.then_some(l)
}

fn norm_room_id(s: &str) -> Option<String> {
    let l = s.trim().to_lowercase();
    let ok = (1..=24).contains(&l.len())
        && l.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    ok.then_some(l)
}

fn clean_display(s: &str, fallback: &str) -> String {
    let d: String = s.chars().filter(|c| !c.is_control()).take(32).collect();
    let d = d.trim().to_string();
    if d.is_empty() { fallback.to_string() } else { d }
}

fn hash_password(pw: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hash: {e}"))
}

fn verify_password(hash: &str, pw: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

fn dummy_hash() -> &'static str {
    static D: OnceLock<String> = OnceLock::new();
    D.get_or_init(|| hash_password("veclia-dummy").unwrap_or_default())
}

impl Server {
    pub async fn start(cfg: ServerConfig) -> Result<Server> {
        std::fs::create_dir_all(&cfg.data_dir)?;
        let identity = load_or_create_identity(&cfg.data_dir)?;

        let state_path = cfg.data_dir.join("state.json");
        let mut state: State = std::fs::read_to_string(&state_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        if state.server_name.is_empty() {
            state.server_name = cfg.name.clone();
        }
        if state.rooms.is_empty() {
            state.rooms.insert("lobby".into(), new_room("lobby", "Lobby", JoinMode::Approval));
        }

        let inner = Arc::new(Inner {
            state: Mutex::new(state),
            conns: Mutex::default(),
            history: Mutex::default(),
            addrs: Mutex::default(),
            log: Mutex::default(),
            tor: TorManager::new(),
            identity,
            data_dir: cfg.data_dir.clone(),
            next_id: AtomicU64::new(1),
            onion_started: AtomicBool::new(false),
            tcp_port: AtomicU16::new(DEFAULT_PORT),
        });
        let server = Server { inner };
        if let Some(p) = &cfg.public_addr {
            server.set_public_addr(p)?;
        }
        server.persist();

        if let Some(bind) = cfg.tcp_bind {
            let listener = TcpListener::bind(bind).await.with_context(|| format!("bind {bind}"))?;
            let port = listener.local_addr()?.port();
            server.inner.tcp_port.store(port, Ordering::Relaxed);
            {
                let mut a = server.inner.addrs.lock().unwrap();
                if bind.ip().is_unspecified() {
                    if let Some(ip) = lan_ip() {
                        a.push(("TCP (siec lokalna)".into(), format!("{ip}:{port}")));
                    }
                    a.push(("TCP (ten komputer)".into(), format!("127.0.0.1:{port}")));
                } else {
                    a.push(("TCP".into(), format!("{}:{port}", bind.ip())));
                }
            }
            server.log(format!("nasluch TCP na {bind}"));
            let s = server.clone();
            tokio::spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok((sock, peer)) => {
                            let _ = sock.set_nodelay(true);
                            let (r, w) = sock.into_split();
                            s.spawn_conn(Box::new(r), Box::new(w), format!("tcp {}", peer.ip()));
                        }
                        Err(e) => {
                            s.log(format!("blad accept: {e}"));
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                    }
                }
            });
        }

        server.log(format!("odcisk serwera: {}", server.inner.identity.fingerprint()));
        if cfg.onion {
            server.start_onion();
        }
        Ok(server)
    }

    /// Uruchamia ukryta usluge .onion (idempotentne). Adres pojawi sie w `snapshot().addrs`.
    pub fn start_onion(&self) {
        if self.inner.onion_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let s = self.clone();
        self.log("start Tor / .onion (bootstrap moze potrwac)...");
        tokio::spawn(async move {
            match s.inner.tor.start_onion_service("veclia-room", DEFAULT_PORT).await {
                Ok((addr, mut rx)) => {
                    s.inner.addrs.lock().unwrap().push(("Tor (.onion)".into(), addr.clone()));
                    s.log(format!("adres .onion: {addr} (publikacja w sieci Tor moze potrwac kilka minut)"));
                    while let Some(stream) = rx.recv().await {
                        let (r, w) = tokio::io::split(stream);
                        s.spawn_conn(Box::new(r), Box::new(w), "onion".into());
                    }
                }
                Err(e) => {
                    s.inner.onion_started.store(false, Ordering::SeqCst);
                    s.log(format!("blad .onion: {e:#}"));
                }
            }
        });
    }

    pub fn fingerprint(&self) -> String {
        self.inner.identity.fingerprint()
    }

    /// Ustawia publiczny adres (pusty tekst = usuniecie). Bez portu dopisujemy port TCP serwera.
    /// Pamietaj o przekierowaniu portu (port forwarding) na routerze, jesli serwer jest za NAT.
    pub fn set_public_addr(&self, addr: &str) -> Result<()> {
        let a = addr.trim().trim_start_matches("veclia://").trim_end_matches('/').to_string();
        if !a.is_empty() && (a.len() > 253 || a.chars().any(|c| c.is_whitespace() || c.is_control())) {
            bail!("niepoprawny adres publiczny");
        }
        let a = if a.is_empty() || a.contains(':') || a.ends_with(']') {
            a
        } else {
            format!("{a}:{}", self.inner.tcp_port.load(Ordering::Relaxed))
        };
        self.inner.state.lock().unwrap().public_addr = a.clone();
        self.persist();
        self.log(if a.is_empty() { "usunieto adres publiczny".to_string() } else { format!("adres publiczny: {a}") });
        Ok(())
    }

    pub fn log(&self, text: impl Into<String>) {
        let t = now_secs() % 86400;
        let line = format!("{:02}:{:02}:{:02} {}", t / 3600, t / 60 % 60, t % 60, text.into());
        let mut l = self.inner.log.lock().unwrap();
        if l.len() >= LOG_LEN {
            l.pop_front();
        }
        l.push_back(line);
    }

    fn persist(&self) {
        let json = {
            let st = self.inner.state.lock().unwrap();
            serde_json::to_string_pretty(&*st)
        };
        if let Ok(j) = json {
            if let Err(e) = write_private(&self.inner.data_dir.join("state.json"), j.as_bytes()) {
                self.log(format!("blad zapisu stanu: {e}"));
            }
        }
    }

    pub async fn snapshot(&self) -> Snapshot {
        let tor_status = self.inner.tor.status().await;
        let online: HashSet<(String, String)> = self
            .inner
            .conns
            .lock()
            .unwrap()
            .values()
            .filter_map(|c| Some((c.room.clone()?, c.login.clone()?)))
            .collect();
        let st = self.inner.state.lock().unwrap();
        let rooms = st
            .rooms
            .values()
            .map(|r| RoomSnap {
                id: r.id.clone(),
                title: r.title.clone(),
                join_mode: r.join_mode,
                hidden: r.hidden,
                invite: r.invite.clone(),
                pending: r
                    .accounts
                    .values()
                    .filter(|a| !a.approved && !a.banned)
                    .map(|a| PendingSnap { login: a.login.clone(), display: a.display.clone() })
                    .collect(),
                members: r
                    .accounts
                    .values()
                    .filter(|a| a.approved)
                    .map(|a| MemberSnap {
                        login: a.login.clone(),
                        display: a.display.clone(),
                        online: online.contains(&(r.id.clone(), a.login.clone())),
                        banned: a.banned,
                    })
                    .collect(),
            })
            .collect();
        let server_name = st.server_name.clone();
        let public = st.public_addr.clone();
        drop(st);
        let mut addrs = self.inner.addrs.lock().unwrap().clone();
        if !public.is_empty() {
            addrs.insert(0, ("Publiczny (WAN)".into(), public));
        }
        Snapshot {
            server_name,
            addrs,
            fingerprint: self.fingerprint(),
            tor_status,
            onion_started: self.inner.onion_started.load(Ordering::SeqCst),
            rooms,
            log: self.inner.log.lock().unwrap().iter().cloned().collect(),
        }
    }

    // -------------------------------------------------------------- komendy zarzadcy

    fn with_room<T>(&self, room: &str, f: impl FnOnce(&mut Room) -> Result<T>) -> Result<T> {
        let mut st = self.inner.state.lock().unwrap();
        let r = st.rooms.get_mut(room).with_context(|| format!("brak pokoju '{room}'"))?;
        f(r)
    }

    pub fn create_room(&self, id: &str, title: &str, mode: JoinMode) -> Result<()> {
        let Some(id) = norm_room_id(id) else { bail!("id pokoju: 1-24 znaki a-z 0-9 _ -") };
        {
            let mut st = self.inner.state.lock().unwrap();
            if st.rooms.contains_key(&id) {
                bail!("pokoj '{id}' juz istnieje");
            }
            let title = if title.trim().is_empty() { id.clone() } else { title.trim().to_string() };
            st.rooms.insert(id.clone(), new_room(&id, &title, mode));
        }
        self.persist();
        self.log(format!("utworzono pokoj '{id}'"));
        Ok(())
    }

    pub fn delete_room(&self, id: &str) -> Result<()> {
        {
            let mut st = self.inner.state.lock().unwrap();
            if st.rooms.remove(id).is_none() {
                bail!("brak pokoju '{id}'");
            }
        }
        self.kick_where(|c| c.room.as_deref() == Some(id), "pokoj zostal usuniety");
        self.inner.history.lock().unwrap().remove(id);
        self.persist();
        self.log(format!("usunieto pokoj '{id}'"));
        Ok(())
    }

    pub fn set_join_mode(&self, room: &str, mode: JoinMode) -> Result<()> {
        self.with_room(room, |r| Ok(r.join_mode = mode))?;
        self.persist();
        self.log(format!("pokoj '{room}': wstep = {mode}"));
        Ok(())
    }

    pub fn toggle_hidden(&self, room: &str) -> Result<()> {
        self.with_room(room, |r| Ok(r.hidden = !r.hidden))?;
        self.persist();
        Ok(())
    }

    pub fn regen_invite(&self, room: &str) -> Result<()> {
        self.with_room(room, |r| Ok(r.invite = gen_invite()))?;
        self.persist();
        self.log(format!("pokoj '{room}': nowy kod zaproszenia"));
        Ok(())
    }

    pub fn approve(&self, room: &str, login: &str) -> Result<()> {
        self.with_room(room, |r| {
            let a = r.accounts.get_mut(login).context("brak konta")?;
            a.approved = true;
            Ok(())
        })?;
        self.persist();
        self.log(format!("[{room}] zatwierdzono konto '{login}'"));
        Ok(())
    }

    /// Odrzuca prosbe albo usuwa konto (razem z wyrzuceniem z pokoju).
    pub fn remove_account(&self, room: &str, login: &str) -> Result<()> {
        self.with_room(room, |r| r.accounts.remove(login).map(|_| ()).context("brak konta"))?;
        self.kick_where(|c| c.room.as_deref() == Some(room) && c.login.as_deref() == Some(login), "konto usuniete przez zarzadce");
        self.persist();
        self.log(format!("[{room}] usunieto konto '{login}'"));
        self.push_members(room);
        Ok(())
    }

    pub fn kick(&self, room: &str, login: &str) {
        self.kick_where(|c| c.room.as_deref() == Some(room) && c.login.as_deref() == Some(login), "wyrzucono przez zarzadce");
        self.log(format!("[{room}] wyrzucono '{login}'"));
    }

    /// Blokuje konto i wszystkie klucze urzadzen, z ktorych sie logowalo. Ponowne wywolanie odblokowuje.
    pub fn toggle_ban(&self, room: &str, login: &str) -> Result<()> {
        let banned = self.with_room(room, |r| {
            let (banned, keys) = {
                let a = r.accounts.get_mut(login).context("brak konta")?;
                a.banned = !a.banned;
                (a.banned, a.keys.clone())
            };
            if banned {
                for k in keys {
                    if !r.banned_keys.contains(&k) {
                        r.banned_keys.push(k);
                    }
                }
            } else {
                r.banned_keys.retain(|k| !keys.contains(k));
            }
            Ok(banned)
        })?;
        if banned {
            self.kick_where(|c| c.room.as_deref() == Some(room) && c.login.as_deref() == Some(login), "zablokowano przez zarzadce");
        }
        self.persist();
        self.log(format!("[{room}] {} '{login}'", if banned { "zbanowano" } else { "odbanowano" }));
        self.push_members(room);
        Ok(())
    }

    fn kick_where(&self, pred: impl Fn(&Conn) -> bool, reason: &str) {
        let conns = self.inner.conns.lock().unwrap();
        for c in conns.values().filter(|c| pred(c)) {
            let _ = c.tx.try_send(ServerMsg::Kicked { reason: reason.into() });
            c.kill.notify_one();
        }
    }

    // -------------------------------------------------------------- polaczenia

    fn spawn_conn(&self, r: BoxRead, w: BoxWrite, origin: String) {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let s = self.clone();
        tokio::spawn(async move { s.handle_conn(id, r, w, origin).await });
    }

    fn send_to(&self, id: u64, msg: ServerMsg) {
        if let Some(c) = self.inner.conns.lock().unwrap().get(&id) {
            let _ = c.tx.try_send(msg);
        }
    }

    fn broadcast(&self, room: &str, msg: ServerMsg) {
        let conns = self.inner.conns.lock().unwrap();
        for c in conns.values().filter(|c| c.login.is_some() && c.room.as_deref() == Some(room)) {
            let _ = c.tx.try_send(msg.clone());
        }
    }

    fn members_info(&self, room: &str) -> Vec<MemberInfo> {
        let online: HashSet<String> = self
            .inner
            .conns
            .lock()
            .unwrap()
            .values()
            .filter(|c| c.room.as_deref() == Some(room))
            .filter_map(|c| c.login.clone())
            .collect();
        let st = self.inner.state.lock().unwrap();
        st.rooms
            .get(room)
            .map(|r| {
                r.accounts
                    .values()
                    .filter(|a| a.approved && !a.banned)
                    .map(|a| MemberInfo { login: a.login.clone(), display: a.display.clone(), online: online.contains(&a.login) })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn push_members(&self, room: &str) {
        let members = self.members_info(room);
        self.broadcast(room, ServerMsg::Members { members });
    }

    fn identity_of(&self, id: u64) -> Option<(String, String)> {
        let c = self.inner.conns.lock().unwrap();
        let c = c.get(&id)?;
        Some((c.room.clone()?, c.login.clone()?))
    }

    async fn handle_conn(self, id: u64, r: BoxRead, w: BoxWrite, origin: String) {
        let hs = tokio::time::timeout(Duration::from_secs(20), secure_handshake(r, w, &self.inner.identity, false)).await;
        let (mut rd, mut wr, remote) = match hs {
            Ok(Ok(x)) => x,
            _ => {
                self.log(format!("[{origin}] nieudany handshake"));
                return;
            }
        };
        let key = hex(&remote);

        let (tx, mut rx) = mpsc::channel::<ServerMsg>(512);
        let kill = Arc::new(Notify::new());
        self.inner.conns.lock().unwrap().insert(
            id,
            Conn { tx: tx.clone(), kill: Arc::clone(&kill), room: None, login: None },
        );
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                let last = matches!(m, ServerMsg::Kicked { .. });
                if wr.send(&m).await.is_err() || last {
                    break;
                }
            }
        });

        let rooms: Vec<RoomInfo> = {
            let st = self.inner.state.lock().unwrap();
            st.rooms
                .values()
                .filter(|r| !r.hidden)
                .map(|r| RoomInfo { id: r.id.clone(), title: r.title.clone(), join_mode: r.join_mode })
                .collect()
        };
        let server_name = self.inner.state.lock().unwrap().server_name.clone();
        let _ = tx.try_send(ServerMsg::Hello { server: server_name, rooms });

        let mut fails = 0u32;
        loop {
            let msg = tokio::select! {
                r = rd.recv::<ClientMsg>() => match r { Ok(Some(m)) => m, _ => break },
                _ = kill.notified() => break,
            };
            match msg {
                ClientMsg::Auth { room, login, password, register, display, invite } => {
                    if self.identity_of(id).is_some() {
                        continue;
                    }
                    match self.do_auth(id, &key, &room, &login, &password, register, &display, &invite).await {
                        Ok(None) => fails = 0,
                        Ok(Some(reason)) => self.send_to(id, ServerMsg::Pending { reason }),
                        Err(reason) => {
                            fails += 1;
                            self.send_to(id, ServerMsg::AuthErr { reason });
                            if fails >= MAX_AUTH_FAILS {
                                self.log(format!("[{origin}] zbyt wiele nieudanych prob logowania"));
                                break;
                            }
                        }
                    }
                }
                ClientMsg::Chat { text } => {
                    let Some((room, login)) = self.identity_of(id) else { continue };
                    let text: String = text.trim().chars().take(MAX_CHAT_CHARS).collect();
                    if text.is_empty() {
                        continue;
                    }
                    let display = {
                        let st = self.inner.state.lock().unwrap();
                        st.rooms.get(&room).and_then(|r| r.accounts.get(&login)).map(|a| a.display.clone()).unwrap_or_else(|| login.clone())
                    };
                    let entry = ChatEntry { from: login, display, text, ts: now_secs() };
                    {
                        let mut h = self.inner.history.lock().unwrap();
                        let q = h.entry(room.clone()).or_default();
                        if q.len() >= HISTORY_LEN {
                            q.pop_front();
                        }
                        q.push_back(entry.clone());
                    }
                    self.broadcast(&room, ServerMsg::Chat(entry));
                }
                ClientMsg::SetAvatar { png_b64 } => {
                    let Some((room, login)) = self.identity_of(id) else { continue };
                    let ok = b64_decode(&png_b64)
                        .map(|b| b.len() <= MAX_AVATAR_BYTES && b.starts_with(&[0x89, b'P', b'N', b'G']))
                        .unwrap_or(false);
                    if !ok {
                        self.send_to(id, ServerMsg::System { text: "avatar odrzucony (tylko PNG do 24 KB)".into() });
                        continue;
                    }
                    let _ = self.with_room(&room, |r| {
                        if let Some(a) = r.accounts.get_mut(&login) {
                            a.avatar_b64 = Some(png_b64.clone());
                        }
                        Ok(())
                    });
                    self.persist();
                    self.broadcast(&room, ServerMsg::Avatar { login, png_b64 });
                }
            }
        }

        // sprzatanie
        let who = self.inner.conns.lock().unwrap().remove(&id).and_then(|c| Some((c.room?, c.login?)));
        if let Some((room, login)) = who {
            self.broadcast(&room, ServerMsg::System { text: format!("{login} opuscil pokoj") });
            self.push_members(&room);
            self.log(format!("[{room}] '{login}' rozlaczony"));
        }
        drop(tx);
        let _ = writer.await;
    }

    /// `Ok(None)` = zalogowano, `Ok(Some)` = konto czeka na zatwierdzenie, `Err` = odmowa.
    #[allow(clippy::too_many_arguments)]
    async fn do_auth(
        &self,
        id: u64,
        key: &str,
        room_in: &str,
        login_in: &str,
        password: &str,
        register: bool,
        display_in: &str,
        invite: &str,
    ) -> Result<Option<String>, String> {
        const BAD: &str = "zly login lub haslo";
        let room_id = room_in.trim().to_lowercase();
        let login = norm_login(login_in).ok_or("login: 2-24 znaki a-z 0-9 _ . -")?;
        if password.len() > 256 {
            return Err("haslo za dlugie".into());
        }
        {
            let st = self.inner.state.lock().unwrap();
            let room = st.rooms.get(&room_id).ok_or("nie ma takiego pokoju")?;
            if room.banned_keys.iter().any(|k| k == key) {
                return Err("dostep zablokowany przez zarzadce".into());
            }
        }

        // rejestracja istniejacego konta (np. po zatwierdzeniu) traktowana jest jak logowanie
        let exists = {
            let st = self.inner.state.lock().unwrap();
            st.rooms.get(&room_id).is_some_and(|r| r.accounts.contains_key(&login))
        };
        if register && !exists {
            if password.chars().count() < 8 {
                return Err("haslo musi miec co najmniej 8 znakow".into());
            }
            let pw = password.to_string();
            let hash = tokio::task::spawn_blocking(move || hash_password(&pw))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let approved = {
                let mut st = self.inner.state.lock().unwrap();
                let room = st.rooms.get_mut(&room_id).ok_or("nie ma takiego pokoju")?;
                match room.join_mode {
                    JoinMode::Closed => return Err("pokoj jest zamkniety dla nowych kont".into()),
                    JoinMode::Invite if !ct_eq(invite.trim(), &room.invite) => return Err("zly kod zaproszenia".into()),
                    _ => {}
                }
                if room.accounts.contains_key(&login) {
                    return Err("login jest juz zajety w tym pokoju".into());
                }
                let approved = room.join_mode != JoinMode::Approval;
                room.accounts.insert(
                    login.clone(),
                    Account {
                        display: clean_display(display_in, &login),
                        login: login.clone(),
                        pass_hash: hash,
                        approved,
                        banned: false,
                        keys: vec![],
                        avatar_b64: None,
                    },
                );
                approved
            };
            self.persist();
            if !approved {
                self.log(format!("[{room_id}] PROSBA O DOSTEP: '{login}' czeka na zatwierdzenie"));
                return Ok(Some("konto utworzone - czeka na zatwierdzenie zarzadcy; zaloguj sie pozniej".into()));
            }
            self.log(format!("[{room_id}] nowe konto '{login}'"));
        } else {
            let acc = {
                let st = self.inner.state.lock().unwrap();
                st.rooms.get(&room_id).and_then(|r| r.accounts.get(&login).cloned())
            };
            let hash = acc.as_ref().map(|a| a.pass_hash.clone()).unwrap_or_else(|| dummy_hash().to_string());
            let pw = password.to_string();
            let ok = tokio::task::spawn_blocking(move || verify_password(&hash, &pw)).await.map_err(|e| e.to_string())?;
            let acc = match acc {
                Some(a) if ok => a,
                _ if register => return Err("login jest zajety w tym pokoju (albo zle haslo)".into()),
                _ => return Err(BAD.into()),
            };
            if acc.banned {
                return Err("konto zablokowane przez zarzadce".into());
            }
            if !acc.approved {
                return Ok(Some("konto nadal czeka na zatwierdzenie zarzadcy".into()));
            }
        }
        self.finalize_login(id, &room_id, &login, key)
    }

    fn finalize_login(&self, id: u64, room: &str, login: &str, key: &str) -> Result<Option<String>, String> {
        let (display, avatars) = {
            let mut st = self.inner.state.lock().unwrap();
            let r = st.rooms.get_mut(room).ok_or("pokoj zniknal")?;
            let a = r.accounts.get_mut(login).ok_or("konto zniknelo")?;
            if !a.keys.iter().any(|k| k == key) {
                a.keys.push(key.to_string());
                if a.keys.len() > 8 {
                    a.keys.remove(0);
                }
            }
            let display = a.display.clone();
            let avatars: Vec<(String, String)> = r
                .accounts
                .values()
                .filter(|x| x.approved && !x.banned)
                .filter_map(|x| Some((x.login.clone(), x.avatar_b64.clone()?)))
                .collect();
            (display, avatars)
        };
        self.persist();

        {
            // jedna sesja na konto - starsza zostaje wyrzucona
            let mut conns = self.inner.conns.lock().unwrap();
            for (cid, c) in conns.iter() {
                if *cid != id && c.room.as_deref() == Some(room) && c.login.as_deref() == Some(login) {
                    let _ = c.tx.try_send(ServerMsg::Kicked { reason: "zalogowano z innego miejsca".into() });
                    c.kill.notify_one();
                }
            }
            if let Some(c) = conns.get_mut(&id) {
                c.room = Some(room.to_string());
                c.login = Some(login.to_string());
            }
        }

        let history: Vec<ChatEntry> =
            self.inner.history.lock().unwrap().get(room).map(|q| q.iter().cloned().collect()).unwrap_or_default();
        self.send_to(
            id,
            ServerMsg::AuthOk {
                room: room.into(),
                login: login.into(),
                display,
                members: self.members_info(room),
                history,
            },
        );
        for (l, png_b64) in avatars {
            self.send_to(id, ServerMsg::Avatar { login: l, png_b64 });
        }
        self.broadcast(room, ServerMsg::System { text: format!("{login} dolaczyl do pokoju") });
        self.push_members(room);
        self.log(format!("[{room}] '{login}' zalogowany"));
        Ok(None)
    }
}

fn new_room(id: &str, title: &str, mode: JoinMode) -> Room {
    Room {
        id: id.into(),
        title: title.into(),
        join_mode: mode,
        hidden: false,
        invite: gen_invite(),
        accounts: BTreeMap::new(),
        banned_keys: vec![],
    }
}
