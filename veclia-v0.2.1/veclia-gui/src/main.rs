//! Veclia GUI - retro klient graficzny z awatarami + panel zarzadcy (wbudowany serwer).

use std::collections::HashMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::futures::SinkExt;
use iced::widget::image::Handle;
use iced::widget::{
    button, checkbox, column, container, horizontal_rule, horizontal_space, pick_list, row, scrollable, text,
    text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Size, Subscription, Task, Theme};
use tokio::sync::Mutex as TokioMutex;
use tokio::sync::mpsc::Receiver;
use veclia_core::session::{Connected, SessionHandle, connect};
use veclia_core::store::{data_dir, load_or_create_identity};
use veclia_core::{TorManager, TransportMode};
use veclia_proto::*;
use veclia_server::{Server, ServerConfig, Snapshot};

const BG: Color = Color::from_rgb(0.0, 0.0, 0.0);
const PANEL: Color = Color::from_rgb(0.012, 0.05, 0.025);
const DIM: Color = Color::from_rgb(0.08, 0.40, 0.19);
const HI: Color = Color::from_rgb(0.22, 1.0, 0.48);
const TXT: Color = Color::from_rgb(0.30, 1.0, 0.54);
const SYS: Color = Color::from_rgb(0.09, 0.56, 0.26);
const WARN: Color = Color::from_rgb(1.0, 0.78, 0.24);

fn main() -> iced::Result {
    iced::application("Veclia", App::update, App::view)
        .subscription(App::subscription)
        .theme(|_| {
            Theme::custom(
                "Veclia".to_string(),
                iced::theme::Palette { background: BG, text: TXT, primary: HI, success: HI, danger: Color::from_rgb(1.0, 0.35, 0.35) },
            )
        })
        .default_font(Font::MONOSPACE)
        .window_size(Size::new(1040.0, 720.0))
        .run_with(App::new)
}

// ------------------------------------------------------------------ typy

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Client,
    Host,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Connect,
    Auth,
    Chat,
}

struct ChatLine {
    login: Option<String>,
    display: String,
    text: String,
}

#[derive(Clone)]
struct ConnBox(Arc<Mutex<Option<Connected>>>);
impl std::fmt::Debug for ConnBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnBox")
    }
}

#[derive(Debug, Clone)]
enum Message {
    Tab(Tab),
    // klient
    Addr(String),
    Mode(TransportMode),
    Connect,
    Connected(Result<ConnBox, String>),
    Room(String),
    Login(String),
    Display(String),
    Pass(String),
    Invite(String),
    Auth(bool),
    Event(ServerMsg),
    Closed,
    Draft(String),
    Send,
    Disconnect,
    PickAvatar,
    AvatarReady(Result<Option<Vec<u8>>, String>),
    // zarzadca
    HostBind(String),
    HostTcp(bool),
    HostOnion(bool),
    HostPublic(String),
    PublicInput(String),
    PublicSet,
    HostStart,
    HostStarted(Result<Server, String>),
    HostTick,
    HostSnap(Snapshot),
    EnableOnion,
    SelRoom(String),
    NewRoomInput(String),
    NewRoomCreate,
    SetMode(JoinMode),
    ToggleHidden,
    RegenInvite,
    DeleteRoom,
    Approve(String),
    Deny(String),
    Kick(String),
    Ban(String),
    Copy(String),
}

struct App {
    tab: Tab,
    // klient
    mode: TransportMode,
    tor: Arc<TorManager>,
    identity: Identity,
    home: PathBuf,
    stage: Stage,
    busy: bool,
    status: String,
    addr: String,
    room: String,
    login: String,
    display: String,
    password: String,
    invite: String,
    handle: Option<SessionHandle>,
    events: Option<Arc<TokioMutex<Receiver<ServerMsg>>>>,
    session_id: u64,
    rooms: Vec<RoomInfo>,
    members: Vec<MemberInfo>,
    lines: Vec<ChatLine>,
    avatars: HashMap<String, Handle>,
    my_login: String,
    draft: String,
    // zarzadca
    server: Option<Server>,
    snap: Option<Snapshot>,
    host_tcp: bool,
    host_bind: String,
    host_onion: bool,
    host_public: String,
    public_input: String,
    host_status: String,
    sel_room: Option<String>,
    new_room: String,
}

fn chat_id() -> scrollable::Id {
    scrollable::Id::new("chat")
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let home = data_dir("gui");
        let identity = load_or_create_identity(&home).unwrap_or_else(|_| Identity::generate().expect("klucz"));
        let app = App {
            tab: Tab::Client,
            mode: TransportMode::Standard,
            tor: Arc::new(TorManager::new()),
            identity,
            home,
            stage: Stage::Connect,
            busy: false,
            status: "Wpisz adres serwera (host:port lub xxx.onion:7777).".into(),
            addr: String::new(),
            room: "lobby".into(),
            login: String::new(),
            display: String::new(),
            password: String::new(),
            invite: String::new(),
            handle: None,
            events: None,
            session_id: 0,
            rooms: vec![],
            members: vec![],
            lines: vec![],
            avatars: HashMap::new(),
            my_login: String::new(),
            draft: String::new(),
            server: None,
            snap: None,
            host_tcp: true,
            host_bind: format!("0.0.0.0:{DEFAULT_PORT}"),
            host_onion: false,
            host_public: String::new(),
            public_input: String::new(),
            host_status: String::new(),
            sel_room: None,
            new_room: String::new(),
        };
        (app, Task::none())
    }

    fn refresh(&self) -> Task<Message> {
        match &self.server {
            Some(s) => {
                let s = s.clone();
                Task::perform(async move { s.snapshot().await }, Message::HostSnap)
            }
            None => Task::none(),
        }
    }

    fn note(&mut self, r: anyhow::Result<()>, ok: &str) {
        self.host_status = match r {
            Ok(()) => ok.to_string(),
            Err(e) => format!("błąd: {e}"),
        };
    }

    fn host_action(&mut self, f: impl FnOnce(&Server, &str) -> anyhow::Result<()>, ok: &str) -> Task<Message> {
        if let (Some(s), Some(r)) = (&self.server, self.sel_room.clone()) {
            let res = f(s, &r);
            self.note(res, ok);
        }
        self.refresh()
    }

    fn disconnect(&mut self, why: &str) {
        self.handle = None;
        self.events = None;
        self.stage = Stage::Connect;
        self.members.clear();
        self.avatars.clear();
        self.status = why.to_string();
    }

    fn push_line(&mut self, login: Option<String>, display: String, text: String) -> Task<Message> {
        self.lines.push(ChatLine { login, display, text });
        scrollable::snap_to(chat_id(), scrollable::RelativeOffset::END)
    }

    // ------------------------------------------------------------------ update

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Tab(t) => self.tab = t,
            Message::Addr(s) => self.addr = s,
            Message::Mode(m) => {
                self.mode = m;
                if m.uses_tor() {
                    self.tor.spawn_calm_bootstrap();
                }
            }
            Message::Connect => {
                let mut a = self.addr.trim().to_string();
                if self.busy || a.is_empty() {
                    return Task::none();
                }
                if !a.contains(':') {
                    a = format!("{a}:{DEFAULT_PORT}");
                }
                if a.contains(".onion") && self.mode == TransportMode::Standard {
                    self.mode = TransportMode::Tor;
                    self.tor.spawn_calm_bootstrap();
                }
                self.busy = true;
                self.status = format!("Łączenie z {a} ({})…", self.mode.label());
                let (mode, tor, home, id) = (self.mode, Arc::clone(&self.tor), self.home.clone(), self.identity.clone());
                return Task::perform(
                    async move {
                        connect(mode, &a, &tor, &home, &id)
                            .await
                            .map(|c| ConnBox(Arc::new(Mutex::new(Some(c)))))
                            .map_err(|e| format!("{e:#}"))
                    },
                    Message::Connected,
                );
            }
            Message::Connected(res) => {
                self.busy = false;
                match res {
                    Ok(b) => {
                        if let Some(c) = b.0.lock().unwrap().take() {
                            self.status = format!(
                                "Połączono (szyfrowane). Odcisk serwera: {}{}",
                                c.fingerprint,
                                if c.first_contact { "  — PIERWSZY KONTAKT, zweryfikuj odcisk u zarządcy!" } else { "" }
                            );
                            self.handle = Some(c.handle);
                            self.events = Some(Arc::new(TokioMutex::new(c.events)));
                            self.session_id += 1;
                            self.stage = Stage::Auth;
                        }
                    }
                    Err(e) => self.status = format!("Błąd: {e}"),
                }
            }
            Message::Room(s) => self.room = s,
            Message::Login(s) => self.login = s,
            Message::Display(s) => self.display = s,
            Message::Pass(s) => self.password = s,
            Message::Invite(s) => self.invite = s,
            Message::Auth(register) => {
                if let Some(h) = &self.handle {
                    h.send(ClientMsg::Auth {
                        room: self.room.clone(),
                        login: self.login.clone(),
                        password: self.password.clone(),
                        register,
                        display: if self.display.trim().is_empty() { self.login.clone() } else { self.display.clone() },
                        invite: self.invite.clone(),
                    });
                    self.status = "Wysyłam dane…".into();
                }
            }
            Message::Event(m) => return self.on_server(m),
            Message::Closed => self.disconnect("Połączenie zamknięte."),
            Message::Disconnect => self.disconnect("Rozłączono."),
            Message::Draft(s) => self.draft = s,
            Message::Send => {
                if !self.draft.trim().is_empty() {
                    if let Some(h) = &self.handle {
                        h.send(ClientMsg::Chat { text: std::mem::take(&mut self.draft) });
                    }
                }
            }
            Message::PickAvatar => {
                return Task::perform(pick_avatar(), Message::AvatarReady);
            }
            Message::AvatarReady(res) => match res {
                Ok(Some(png)) => {
                    if let Some(h) = &self.handle {
                        h.send(ClientMsg::SetAvatar { png_b64: b64_encode(&png) });
                    }
                }
                Ok(None) => {}
                Err(e) => self.status = format!("Awatar: {e}"),
            },

            // ---- zarzadca
            Message::HostBind(s) => self.host_bind = s,
            Message::HostTcp(b) => self.host_tcp = b,
            Message::HostOnion(b) => self.host_onion = b,
            Message::HostPublic(s) => self.host_public = s,
            Message::PublicInput(s) => self.public_input = s,
            Message::PublicSet => {
                if let Some(s) = &self.server {
                    let r = s.set_public_addr(&self.public_input);
                    self.note(r, "Zapisano adres publiczny.");
                }
                return self.refresh();
            }
            Message::HostStart => {
                let tcp_bind = if self.host_tcp {
                    match self.host_bind.trim().parse::<SocketAddr>() {
                        Ok(a) => Some(a),
                        Err(_) => {
                            self.host_status = "Niepoprawny adres nasłuchu (np. 0.0.0.0:7777)".into();
                            return Task::none();
                        }
                    }
                } else {
                    None
                };
                if tcp_bind.is_none() && !self.host_onion {
                    self.host_status = "Włącz TCP i/lub .onion.".into();
                    return Task::none();
                }
                self.host_status = "Uruchamianie serwera…".into();
                let cfg = ServerConfig {
                    data_dir: data_dir("server"),
                    name: "Veclia".into(),
                    tcp_bind,
                    onion: self.host_onion,
                    public_addr: Some(self.host_public.trim().to_string()).filter(|s| !s.is_empty()),
                };
                return Task::perform(
                    async move { Server::start(cfg).await.map_err(|e| format!("{e:#}")) },
                    Message::HostStarted,
                );
            }
            Message::HostStarted(res) => match res {
                Ok(s) => {
                    self.server = Some(s);
                    self.host_status = "Serwer działa.".into();
                    return self.refresh();
                }
                Err(e) => self.host_status = format!("Błąd: {e}"),
            },
            Message::HostTick => return self.refresh(),
            Message::HostSnap(s) => {
                if self.sel_room.as_ref().is_none_or(|r| !s.rooms.iter().any(|x| &x.id == r)) {
                    self.sel_room = s.rooms.first().map(|r| r.id.clone());
                }
                self.snap = Some(s);
            }
            Message::EnableOnion => {
                if let Some(s) = &self.server {
                    s.start_onion();
                    self.host_status = "Uruchamiam .onion — adres pojawi się na liście.".into();
                }
                return self.refresh();
            }
            Message::SelRoom(r) => self.sel_room = Some(r),
            Message::NewRoomInput(s) => self.new_room = s,
            Message::NewRoomCreate => {
                if let Some(s) = &self.server {
                    let id = std::mem::take(&mut self.new_room);
                    let r = s.create_room(&id, &id, JoinMode::Approval);
                    if r.is_ok() {
                        self.sel_room = Some(id.trim().to_lowercase());
                    }
                    self.note(r, "Pokój utworzony.");
                }
                return self.refresh();
            }
            Message::SetMode(m) => {
                if let (Some(s), Some(r)) = (&self.server, self.sel_room.clone()) {
                    let res = s.set_join_mode(&r, m);
                    self.note(res, "Zmieniono tryb wstępu.");
                }
                return self.refresh();
            }
            Message::ToggleHidden => {
                if let (Some(s), Some(r)) = (&self.server, self.sel_room.clone()) {
                    let res = s.toggle_hidden(&r);
                    self.note(res, "Zmieniono widoczność pokoju.");
                }
                return self.refresh();
            }
            Message::RegenInvite => {
                if let (Some(s), Some(r)) = (&self.server, self.sel_room.clone()) {
                    let res = s.regen_invite(&r);
                    self.note(res, "Nowy kod zaproszenia.");
                }
                return self.refresh();
            }
            Message::DeleteRoom => {
                if let (Some(s), Some(r)) = (&self.server, self.sel_room.clone()) {
                    let res = s.delete_room(&r);
                    self.note(res, "Pokój usunięty.");
                }
                return self.refresh();
            }
            Message::Approve(l) => return self.host_action(|s, r| s.approve(r, &l), "Zatwierdzono."),
            Message::Deny(l) => return self.host_action(|s, r| s.remove_account(r, &l), "Konto usunięte / odrzucone."),
            Message::Kick(l) => return self.host_action(|s, r| Ok(s.kick(r, &l)), "Wyrzucono."),
            Message::Ban(l) => return self.host_action(|s, r| s.toggle_ban(r, &l), "Zmieniono blokadę."),
            Message::Copy(s) => return iced::clipboard::write(s),
        }
        Task::none()
    }

    fn on_server(&mut self, m: ServerMsg) -> Task<Message> {
        match m {
            ServerMsg::Hello { server, rooms } => {
                self.status = format!("Serwer „{server}”. Wybierz pokój i zaloguj się lub zarejestruj.");
                self.rooms = rooms;
            }
            ServerMsg::AuthOk { room, login, members, history, .. } => {
                self.stage = Stage::Chat;
                self.my_login = login;
                self.members = members;
                self.lines.clear();
                self.status = format!("Pokój #{room}");
                for h in history {
                    self.lines.push(ChatLine { login: Some(h.from), display: h.display, text: h.text });
                }
                return self.push_line(None, String::new(), format!("zalogowano w #{room}"));
            }
            ServerMsg::AuthErr { reason } => self.status = format!("Odmowa: {reason}"),
            ServerMsg::Pending { reason } => {
                self.status = format!("{reason}. Po zatwierdzeniu kliknij ZALOGUJ.");
            }
            ServerMsg::Chat(e) => return self.push_line(Some(e.from), e.display, e.text),
            ServerMsg::System { text } => return self.push_line(None, String::new(), text),
            ServerMsg::Members { members } => self.members = members,
            ServerMsg::Avatar { login, png_b64 } => {
                if let Some(b) = b64_decode(&png_b64) {
                    self.avatars.insert(login, Handle::from_bytes(b));
                }
            }
            ServerMsg::Kicked { reason } => self.disconnect(&format!("Rozłączono: {reason}")),
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![];
        if let Some(rx) = &self.events {
            let rx = Arc::clone(rx);
            subs.push(Subscription::run_with_id(
                self.session_id,
                iced::stream::channel(64, move |mut out| async move {
                    loop {
                        let m = rx.lock().await.recv().await;
                        match m {
                            Some(m) => {
                                let _ = out.send(Message::Event(m)).await;
                            }
                            None => {
                                let _ = out.send(Message::Closed).await;
                                std::future::pending::<()>().await;
                            }
                        }
                    }
                }),
            ));
        }
        if self.server.is_some() {
            subs.push(iced::time::every(Duration::from_millis(700)).map(|_| Message::HostTick));
        }
        Subscription::batch(subs)
    }
}

// ------------------------------------------------------------------ awatar

async fn pick_avatar() -> Result<Option<Vec<u8>>, String> {
    let Some(file) = rfd::AsyncFileDialog::new()
        .add_filter("Obrazy", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let bytes = file.read().await;
    tokio::task::spawn_blocking(move || {
        let img = ::image::load_from_memory(&bytes).map_err(|e| format!("nie można odczytać obrazu: {e}"))?;
        let img = img.resize_to_fill(64, 64, ::image::imageops::FilterType::Lanczos3);
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ::image::ImageFormat::Png).map_err(|e| e.to_string())?;
        let png = out.into_inner();
        if png.len() > MAX_AVATAR_BYTES {
            return Err("obraz po zmniejszeniu nadal za duży".to_string());
        }
        Ok(Some(png))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ------------------------------------------------------------------ style

fn panel_style(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(PANEL)),
        border: Border { color: DIM, width: 1.0, radius: 0.0.into() },
        text_color: Some(TXT),
        ..Default::default()
    }
}

fn btn_style(_: &Theme, status: button::Status) -> button::Style {
    let (bg, fg) = match status {
        button::Status::Hovered | button::Status::Pressed => (HI, BG),
        button::Status::Disabled => (PANEL, DIM),
        button::Status::Active => (PANEL, HI),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border { color: if status == button::Status::Disabled { DIM } else { HI }, width: 1.0, radius: 0.0.into() },
        ..Default::default()
    }
}

fn btn<'a>(label: impl Into<String>, msg: Option<Message>) -> iced::widget::Button<'a, Message> {
    button(text(label.into()).size(14)).padding([4, 10]).style(btn_style).on_press_maybe(msg)
}

fn boxed<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content).padding(12).width(Length::Fill).style(panel_style).into()
}

fn title<'a>(s: &str) -> iced::widget::Text<'a> {
    text(s.to_string()).size(15).color(HI)
}

// ------------------------------------------------------------------ widok

impl App {
    fn view(&self) -> Element<'_, Message> {
        let tab_btn = |label: &str, t: Tab| {
            let label = if self.tab == t { format!("[ {label} ]") } else { format!("  {label}  ") };
            btn(label, Some(Message::Tab(t)))
        };
        let header = row![
            text("▓▒░ VECLIA ░▒▓").size(26).color(HI),
            horizontal_space(),
            tab_btn("KLIENT", Tab::Client),
            tab_btn("SERWER / ZARZĄDCA", Tab::Host),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let body = match self.tab {
            Tab::Client => self.client_view(),
            Tab::Host => self.host_view(),
        };
        container(column![header, horizontal_rule(1), body].spacing(10))
            .padding(14)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style { background: Some(Background::Color(BG)), ..Default::default() })
            .into()
    }

    fn avatar(&self, login: &str, display: &str, size: f32) -> Element<'_, Message> {
        if let Some(h) = self.avatars.get(login) {
            iced::widget::image(h.clone()).width(size).height(size).into()
        } else {
            let initial = display.chars().next().or(login.chars().next()).unwrap_or('?').to_uppercase().to_string();
            container(text(initial).size(size * 0.5).color(HI))
                .width(size)
                .height(size)
                .center_x(size)
                .center_y(size)
                .style(panel_style)
                .into()
        }
    }

    fn client_view(&self) -> Element<'_, Message> {
        match self.stage {
            Stage::Connect => {
                let modes = row![
                    mode_btn(self.mode, TransportMode::Standard),
                    mode_btn(self.mode, TransportMode::Tor),
                    mode_btn(self.mode, TransportMode::Hybrid),
                ]
                .spacing(6);
                let connect_btn = btn(if self.busy { "łączenie…" } else { "POŁĄCZ" }, (!self.busy).then_some(Message::Connect));
                column![
                    boxed(
                        column![
                            title("Adres serwera"),
                            text_input("192.168.0.10:7777  lub  xxxxxxxx.onion:7777", &self.addr)
                                .on_input(Message::Addr)
                                .on_submit(Message::Connect),
                            title("Transport"),
                            modes,
                            connect_btn,
                        ]
                        .spacing(8)
                    ),
                    text(self.status.clone()).color(SYS),
                ]
                .spacing(10)
                .into()
            }
            Stage::Auth => {
                let rooms = self.rooms.iter().fold(row![].spacing(6), |r, info| {
                    r.push(btn(format!("#{} · {}", info.id, info.join_mode), Some(Message::Room(info.id.clone()))))
                });
                let mut form = column![
                    title("Pokoje na serwerze (kliknij, aby wybrać)"),
                    rooms,
                    title("Pokój"),
                    text_input("lobby", &self.room).on_input(Message::Room),
                    title("Login"),
                    text_input("login", &self.login).on_input(Message::Login),
                ]
                .spacing(8);
                let needs_invite = self.rooms.iter().any(|r| r.id == self.room.trim().to_lowercase() && r.join_mode == JoinMode::Invite);
                form = form
                    .push(title("Hasło"))
                    .push(
                        text_input("hasło (min. 8 znaków przy zakładaniu konta)", &self.password)
                            .secure(true)
                            .on_input(Message::Pass)
                            .on_submit(Message::Auth(false)),
                    )
                    .push(title("Nazwa wyświetlana (tylko przy zakładaniu konta)"))
                    .push(text_input("jak mają Cię widzieć inni", &self.display).on_input(Message::Display));
                form = form.push(if needs_invite {
                    text("Ten pokój wymaga KODU ZAPROSZENIA przy zakładaniu konta:").size(14).color(WARN)
                } else {
                    title("Kod zaproszenia (tylko jeśli pokój go wymaga)")
                });
                form = form.push(text_input("kod zaproszenia od zarządcy", &self.invite).on_input(Message::Invite));
                form = form.push(
                    row![
                        btn("ZALOGUJ", Some(Message::Auth(false))),
                        btn("ZAŁÓŻ KONTO", Some(Message::Auth(true))),
                        btn("Rozłącz", Some(Message::Disconnect)),
                    ]
                    .spacing(8),
                );
                column![boxed(form), text(self.status.clone()).color(WARN)].spacing(10).into()
            }
            Stage::Chat => {
                let mut msgs = column![].spacing(8).width(Length::Fill);
                for l in &self.lines {
                    msgs = match &l.login {
                        Some(login) => msgs.push(
                            row![
                                self.avatar(login, &l.display, 34.0),
                                column![text(l.display.clone()).size(13).color(HI), text(l.text.clone()).size(15)]
                                    .spacing(2)
                                    .width(Length::Fill)
                            ]
                            .spacing(8),
                        ),
                        None => msgs.push(text(format!("* {}", l.text)).size(13).color(SYS)),
                    };
                }
                let chat = column![
                    container(scrollable(msgs).id(chat_id()).height(Length::Fill)).padding(10).height(Length::Fill).width(Length::Fill).style(panel_style),
                    row![
                        text_input("napisz wiadomość…", &self.draft).on_input(Message::Draft).on_submit(Message::Send),
                        btn("WYŚLIJ", Some(Message::Send)),
                    ]
                    .spacing(8),
                ]
                .spacing(8);

                let mut people = column![].spacing(6);
                for m in &self.members {
                    let color = if m.online { HI } else { DIM };
                    people = people.push(
                        row![self.avatar(&m.login, &m.display, 28.0), text(format!("{} {}", if m.online { "●" } else { "○" }, m.display)).size(13).color(color)]
                            .spacing(6)
                            .align_y(Alignment::Center),
                    );
                }
                let me = row![
                    self.avatar(&self.my_login, &self.my_login, 48.0),
                    column![text(self.my_login.clone()).color(HI), btn("Zmień awatar", Some(Message::PickAvatar))].spacing(4)
                ]
                .spacing(8)
                .align_y(Alignment::Center);
                let side = column![
                    boxed(me),
                    container(scrollable(people)).padding(10).height(Length::Fill).width(Length::Fill).style(panel_style),
                    btn("Rozłącz", Some(Message::Disconnect)),
                ]
                .spacing(8)
                .width(250);
                column![
                    row![chat, side].spacing(10).height(Length::Fill),
                    text(self.status.clone()).size(12).color(SYS),
                ]
                .spacing(6)
                .into()
            }
        }
    }

    fn host_view(&self) -> Element<'_, Message> {
        let Some(snap) = &self.snap else {
            let start = btn("URUCHOM SERWER", self.server.is_none().then_some(Message::HostStart));
            return column![
                boxed(
                    column![
                        title("Uruchom własny serwer — Ty jesteś zarządcą pokoi i decydujesz, kto wchodzi."),
                        checkbox("Nasłuchuj TCP (sieć lokalna / internet)", self.host_tcp).on_toggle(Message::HostTcp),
                        text_input("0.0.0.0:7777", &self.host_bind).on_input(Message::HostBind),
                        checkbox("Ukryta usługa Tor (.onion) — adres bez ujawniania IP", self.host_onion).on_toggle(Message::HostOnion),
                        title("Adres publiczny (opcjonalnie): domena lub IP WAN, jeśli serwer jest dostępny z internetu"),
                        text_input("czat.example.com  lub  203.0.113.5:7777", &self.host_public).on_input(Message::HostPublic),
                        start,
                    ]
                    .spacing(8)
                ),
                text(self.host_status.clone()).color(WARN),
            ]
            .spacing(10)
            .into();
        };

        // --- adresy
        let mut addrs = column![title("Adresy do przekazania znajomym")].spacing(6);
        if snap.addrs.is_empty() {
            addrs = addrs.push(text("(brak adresu — włącz .onion lub TCP)").color(WARN));
        }
        for (label, addr) in &snap.addrs {
            addrs = addrs.push(
                row![
                    text(format!("{label:<20}")).size(13).color(SYS),
                    text(addr.clone()).size(15).color(HI),
                    horizontal_space(),
                    btn("Kopiuj", Some(Message::Copy(addr.clone()))),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        addrs = addrs.push(
            row![
                text(format!("{:<20}", "odcisk serwera")).size(13).color(SYS),
                text(snap.fingerprint.clone()).size(13),
                horizontal_space(),
                btn("Kopiuj", Some(Message::Copy(snap.fingerprint.clone()))),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        addrs = addrs.push(
            row![
                text_input("adres publiczny (domena / IP WAN), np. czat.example.com", &self.public_input)
                    .on_input(Message::PublicInput)
                    .on_submit(Message::PublicSet),
                btn("Ustaw adres publiczny", Some(Message::PublicSet)),
            ]
            .spacing(8),
        );
        let onion_btn = btn(".onion", (!snap.onion_started).then_some(Message::EnableOnion)).width(Length::Shrink);
        addrs = addrs.push(
            row![text(format!("Tor: {}", snap.tor_status)).size(12).color(SYS), horizontal_space(), if snap.onion_started { btn("Tor włączony", None) } else { onion_btn.into() }]
                .align_y(Alignment::Center),
        );

        // --- pokoje (lewa kolumna)
        let mut rooms = column![title("Pokoje")].spacing(6);
        for r in &snap.rooms {
            let sel = self.sel_room.as_deref() == Some(&r.id);
            let pend = if r.pending.is_empty() { String::new() } else { format!("  ({} czeka)", r.pending.len()) };
            rooms = rooms.push(btn(format!("{}{}{}{}", if sel { "▶ " } else { "  " }, if r.hidden { "~" } else { "#" }, r.id, pend), Some(Message::SelRoom(r.id.clone()))).width(Length::Fill));
        }
        rooms = rooms.push(
            row![
                text_input("nowy-pokój", &self.new_room).on_input(Message::NewRoomInput).on_submit(Message::NewRoomCreate),
                btn("+", Some(Message::NewRoomCreate)),
            ]
            .spacing(6),
        );

        // --- szczegoly pokoju (prawa kolumna)
        let mut detail = column![].spacing(8);
        if let Some(r) = self.sel_room.as_ref().and_then(|id| snap.rooms.iter().find(|x| &x.id == id)) {
            detail = detail.push(
                row![
                    title(&format!("#{} — wstęp:", r.id)),
                    pick_list(JoinMode::ALL, Some(r.join_mode), Message::SetMode),
                    horizontal_space(),
                    btn(if r.hidden { "ukryty (pokaż)" } else { "widoczny (ukryj)" }, Some(Message::ToggleHidden)),
                    btn("Usuń pokój", Some(Message::DeleteRoom)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            let active = r.join_mode == JoinMode::Invite;
            detail = detail.push(
                row![
                    text("kod zaproszenia:").size(13).color(SYS),
                    text(r.invite.clone()).size(18).color(if active { HI } else { DIM }),
                    btn("Kopiuj", Some(Message::Copy(r.invite.clone()))),
                    btn("Nowy kod", Some(Message::RegenInvite)),
                    text(if active { "(aktywny)" } else { "(działa po wybraniu wstępu „kod zaproszenia”)" }).size(12).color(SYS),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            detail = detail.push(title(&format!("Prośby o dostęp ({})", r.pending.len())));
            if r.pending.is_empty() {
                detail = detail.push(text("brak").size(13).color(DIM));
            }
            for p in &r.pending {
                detail = detail.push(
                    row![
                        text(format!("{} ({})", p.login, p.display)),
                        horizontal_space(),
                        btn("Zatwierdź", Some(Message::Approve(p.login.clone()))),
                        btn("Odrzuć", Some(Message::Deny(p.login.clone()))),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            detail = detail.push(title(&format!("Członkowie ({})", r.members.len())));
            for m in &r.members {
                detail = detail.push(
                    row![
                        text(format!("{} {} ({}){}", if m.online { "●" } else { "○" }, m.login, m.display, if m.banned { "  [BAN]" } else { "" }))
                            .color(if m.online { HI } else { DIM }),
                        horizontal_space(),
                        btn("Wyrzuć", m.online.then(|| Message::Kick(m.login.clone()))),
                        btn(if m.banned { "Odbanuj" } else { "Ban" }, Some(Message::Ban(m.login.clone()))),
                        btn("Usuń konto", Some(Message::Deny(m.login.clone()))),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
        }

        let log = snap.log.iter().rev().take(40).rev().fold(column![].spacing(2), |c, l| c.push(text(l.clone()).size(12).color(SYS)));
        column![
            boxed(addrs),
            row![
                container(rooms).padding(10).width(240).style(panel_style),
                container(scrollable(detail)).padding(10).width(Length::Fill).height(Length::Fill).style(panel_style),
            ]
            .spacing(10)
            .height(Length::FillPortion(3)),
            container(scrollable(log).anchor_bottom()).padding(8).width(Length::Fill).height(Length::FillPortion(1)).style(panel_style),
            text(self.host_status.clone()).size(12).color(WARN),
        ]
        .spacing(10)
        .into()
    }
}

fn mode_btn<'a>(current: TransportMode, m: TransportMode) -> iced::widget::Button<'a, Message> {
    let label = if current == m { format!("[ {} ]", m.label()) } else { m.label().to_string() };
    btn(label, Some(Message::Mode(m)))
}
