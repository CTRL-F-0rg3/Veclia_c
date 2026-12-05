//! Veclia TUI - retro klient terminalowy (zielony fosfor).
//!
//! Etapy: 1) adres serwera  2) pokoj / login / haslo (rejestracja lub logowanie)  3) czat.
//! Klawisze: Enter zaloguj, F2 zarejestruj, F1 tryb transportu, Tab kolejne pole, Esc rozlacz / wyjdz.

use std::sync::Arc;

use anyhow::Result;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::Frame;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use veclia_core::session::{Connected, SessionHandle, connect};
use veclia_core::store::{data_dir, load_or_create_identity};
use veclia_core::{TorManager, TransportMode};
use veclia_proto::{ClientMsg, DEFAULT_PORT, MemberInfo, RoomInfo, ServerMsg};

const BG: Color = Color::Rgb(0, 0, 0);
const PANEL: Color = Color::Rgb(3, 13, 6);
const DIM: Color = Color::Rgb(20, 102, 48);
const HI: Color = Color::Rgb(57, 255, 122);
const TXT: Color = Color::Rgb(76, 255, 138);
const SYS: Color = Color::Rgb(24, 143, 66);
const WARN: Color = Color::Rgb(255, 200, 60);

#[derive(PartialEq, Clone, Copy)]
enum Stage {
    Connect,
    Auth,
    Chat,
}

struct App {
    stage: Stage,
    mode: TransportMode,
    tor: Arc<TorManager>,
    addr: String,
    room: String,
    login: String,
    password: String,
    invite: String,
    field: usize,
    rooms: Vec<RoomInfo>,
    members: Vec<MemberInfo>,
    lines: Vec<(Color, String)>,
    input: String,
    status: String,
    busy: bool,
    handle: Option<SessionHandle>,
    events: Option<mpsc::Receiver<ServerMsg>>,
    quit: bool,
}

async fn recv_opt<T>(rx: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let tor = Arc::new(TorManager::new());
    let mut app = App {
        stage: Stage::Connect,
        mode: TransportMode::Tor,
        tor: Arc::clone(&tor),
        addr: String::new(),
        room: "lobby".into(),
        login: String::new(),
        password: String::new(),
        invite: String::new(),
        field: 0,
        rooms: vec![],
        members: vec![],
        lines: vec![],
        input: String::new(),
        status: "Wpisz adres serwera (host:port albo xxx.onion:7777)".into(),
        busy: false,
        handle: None,
        events: None,
        quit: false,
    };
    tor.spawn_calm_bootstrap();

    let home = data_dir("tui");
    let identity = load_or_create_identity(&home)?;
    let (conn_tx, mut conn_rx) = mpsc::channel::<Result<Connected, String>>(1);

    let mut terminal = ratatui::init();
    let mut keys = EventStream::new();
    while !app.quit {
        terminal.draw(|f| draw(f, &app))?;
        tokio::select! {
            k = keys.next() => {
                if let Some(Ok(Event::Key(k))) = k {
                    if k.kind == KeyEventKind::Press {
                        if let Some(target) = app.key(k.code, k.modifiers) {
                            app.busy = true;
                            app.status = format!("laczenie z {target} ({})...", app.mode.label());
                            let (mode, tor, home, id, tx) = (app.mode, Arc::clone(&app.tor), home.clone(), identity.clone(), conn_tx.clone());
                            tokio::spawn(async move {
                                let r = connect(mode, &target, &tor, &home, &id).await.map_err(|e| format!("{e:#}"));
                                let _ = tx.send(r).await;
                            });
                        }
                    }
                }
            }
            Some(r) = conn_rx.recv() => {
                app.busy = false;
                match r {
                    Ok(c) => {
                        app.status = format!(
                            "polaczono. Odcisk serwera: {}{}",
                            c.fingerprint,
                            if c.first_contact { "  [PIERWSZY KONTAKT - zweryfikuj odcisk u zarzadcy]" } else { "" }
                        );
                        app.handle = Some(c.handle);
                        app.events = Some(c.events);
                        app.stage = Stage::Auth;
                        app.field = 1;
                    }
                    Err(e) => app.status = format!("blad: {e}"),
                }
            }
            ev = recv_opt(&mut app.events) => {
                match ev {
                    Some(m) => app.on_server(m),
                    None => app.disconnect("polaczenie zamkniete"),
                }
            }
        }
    }
    ratatui::restore();
    Ok(())
}

impl App {
    fn disconnect(&mut self, why: &str) {
        self.handle = None;
        self.events = None;
        self.stage = Stage::Connect;
        self.members.clear();
        self.status = why.to_string();
    }

    fn sys(&mut self, t: String) {
        self.lines.push((SYS, format!("* {t}")));
    }

    fn on_server(&mut self, m: ServerMsg) {
        match m {
            ServerMsg::Hello { server, rooms } => {
                self.status = format!("serwer '{server}' - pokoje: {}", rooms.iter().map(|r| format!("{} [{}]", r.id, r.join_mode)).collect::<Vec<_>>().join(", "));
                if let Some(r) = rooms.first() {
                    if self.room.is_empty() {
                        self.room = r.id.clone();
                    }
                }
                self.rooms = rooms;
            }
            ServerMsg::AuthOk { room, members, history, .. } => {
                self.stage = Stage::Chat;
                self.members = members;
                self.lines.clear();
                self.sys(format!("zalogowano w #{room}"));
                for h in history {
                    self.lines.push((TXT, format!("<{}> {}", h.display, h.text)));
                }
            }
            ServerMsg::AuthErr { reason } => self.status = format!("odmowa: {reason}"),
            ServerMsg::Pending { reason } => self.status = reason,
            ServerMsg::Chat(e) => self.lines.push((TXT, format!("<{}> {}", e.display, e.text))),
            ServerMsg::System { text } => self.sys(text),
            ServerMsg::Members { members } => self.members = members,
            ServerMsg::Kicked { reason } => self.disconnect(&format!("rozlaczono: {reason}")),
            ServerMsg::Avatar { .. } => {}
        }
    }

    fn send_auth(&mut self, register: bool) {
        if let Some(h) = &self.handle {
            h.send(ClientMsg::Auth {
                room: self.room.clone(),
                login: self.login.clone(),
                password: self.password.clone(),
                register,
                display: self.login.clone(),
                invite: self.invite.clone(),
            });
            self.status = "wysylam dane...".into();
        }
    }

    /// Zwraca adres, jesli trzeba rozpoczac laczenie.
    fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> Option<String> {
        if mods.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            self.quit = true;
            return None;
        }
        match code {
            KeyCode::F(1) if self.stage == Stage::Connect => {
                self.mode = self.mode.next();
                if self.mode.uses_tor() {
                    self.tor.spawn_calm_bootstrap();
                }
                self.status = format!("tryb: {}", self.mode.label());
                return None;
            }
            KeyCode::F(2) if self.stage == Stage::Auth => {
                self.send_auth(true);
                return None;
            }
            KeyCode::Esc => {
                match self.stage {
                    Stage::Connect => self.quit = true,
                    _ => self.disconnect("rozlaczono"),
                }
                return None;
            }
            _ => {}
        }
        if self.busy {
            return None;
        }
        match self.stage {
            Stage::Connect => match code {
                KeyCode::Char(c) => self.addr.push(c),
                KeyCode::Backspace => {
                    self.addr.pop();
                }
                KeyCode::Enter if !self.addr.trim().is_empty() => {
                    let mut a = self.addr.trim().to_string();
                    if !a.contains(':') {
                        a = format!("{a}:{DEFAULT_PORT}");
                    }
                    return Some(a);
                }
                _ => {}
            },
            Stage::Auth => {
                let n = 4;
                let f = match self.field {
                    0 => &mut self.room,
                    1 => &mut self.login,
                    2 => &mut self.password,
                    _ => &mut self.invite,
                };
                match code {
                    KeyCode::Char(c) => f.push(c),
                    KeyCode::Backspace => {
                        f.pop();
                    }
                    KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % n,
                    KeyCode::Up => self.field = (self.field + n - 1) % n,
                    KeyCode::Enter => self.send_auth(false),
                    _ => {}
                }
            }
            Stage::Chat => match code {
                KeyCode::Char(c) => self.input.push(c),
                KeyCode::Backspace => {
                    self.input.pop();
                }
                KeyCode::Enter if !self.input.trim().is_empty() => {
                    if let Some(h) = &self.handle {
                        h.send(ClientMsg::Chat { text: std::mem::take(&mut self.input) });
                    }
                }
                _ => {}
            },
        }
        None
    }
}

fn block(title: &str, active: bool) -> Block<'_> {
    Block::default()
        .title(format!(" {title} "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if active { HI } else { DIM }))
        .style(Style::default().bg(PANEL).fg(TXT))
}

fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(Block::default().style(Style::default().bg(BG)), area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(5), Constraint::Length(3)])
        .split(area);

    let title = Line::from(vec![
        Span::styled(" VECLIA ", Style::default().fg(BG).bg(HI).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  tryb: {}  ", app.mode.label()), Style::default().fg(HI)),
        Span::styled(if app.handle.is_some() { "[szyfrowane: Noise XX]" } else { "[offline]" }, Style::default().fg(SYS)),
    ]);
    f.render_widget(Paragraph::new(title).block(block("", false)), rows[0]);

    match app.stage {
        Stage::Connect => {
            let t = vec![
                Line::raw(""),
                Line::from(format!("  adres: {}_", app.addr)),
                Line::raw(""),
                Line::styled("  Enter: polacz   F1: tryb transportu   Esc: wyjscie", Style::default().fg(SYS)),
            ];
            f.render_widget(Paragraph::new(t).block(block("SERWER", true)), rows[1]);
        }
        Stage::Auth => {
            let mask = "*".repeat(app.password.chars().count());
            let fields = [("pokoj", app.room.clone()), ("login", app.login.clone()), ("haslo", mask), ("kod zaproszenia", app.invite.clone())];
            let needs_invite = app.rooms.iter().any(|r| r.id == app.room.trim().to_lowercase() && r.join_mode == veclia_proto::JoinMode::Invite);
            let mut t = vec![Line::styled(
                if needs_invite { "  Ten pokoj wymaga KODU ZAPROSZENIA przy rejestracji (pole ponizej)" } else { "  Enter: zaloguj   F2: zaloz nowe konto (kod zaproszenia tylko gdy pokoj go wymaga)" },
                Style::default().fg(WARN),
            )];
            for (i, (name, val)) in fields.iter().enumerate() {
                let cur = if app.field == i { "_" } else { "" };
                let style = if app.field == i { Style::default().fg(HI).add_modifier(Modifier::BOLD) } else { Style::default().fg(TXT) };
                t.push(Line::styled(format!("  {name:<16} {val}{cur}"), style));
            }
            t.push(Line::raw(""));
            t.push(Line::styled("  Tab: nastepne pole   Enter: zaloguj   F2: zarejestruj   Esc: rozlacz", Style::default().fg(SYS)));
            if !app.rooms.is_empty() {
                t.push(Line::raw(""));
                t.push(Line::styled("  dostepne pokoje:", Style::default().fg(SYS)));
                for r in &app.rooms {
                    t.push(Line::styled(format!("   #{:<16} {}", r.id, r.join_mode), Style::default().fg(TXT)));
                }
            }
            f.render_widget(Paragraph::new(t).block(block("DOSTEP DO POKOJU", true)), rows[1]);
        }
        Stage::Chat => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(20), Constraint::Length(24)])
                .split(rows[1]);
            let h = cols[0].height.saturating_sub(2) as usize;
            let msgs: Vec<ListItem> = app
                .lines
                .iter()
                .rev()
                .take(h)
                .rev()
                .map(|(c, l)| ListItem::new(l.clone()).style(Style::default().fg(*c)))
                .collect();
            f.render_widget(List::new(msgs).block(block(&format!("#{}", app.room), true)), cols[0]);
            let mem: Vec<ListItem> = app
                .members
                .iter()
                .map(|m| ListItem::new(format!("{} {}", if m.online { "*" } else { "." }, m.display)).style(Style::default().fg(if m.online { HI } else { DIM })))
                .collect();
            f.render_widget(List::new(mem).block(block("LUDZIE", false)), cols[1]);
        }
    }

    let bottom = if app.stage == Stage::Chat { format!("> {}_", app.input) } else { app.status.clone() };
    f.render_widget(Paragraph::new(bottom).wrap(Wrap { trim: true }).block(block(if app.stage == Stage::Chat { "WIADOMOSC" } else { "STATUS" }, false)), rows[2]);
    if app.busy {
        let r = Rect { x: area.width / 2 - 8.min(area.width / 2), y: area.height / 2, width: 16.min(area.width), height: 3 };
        f.render_widget(Clear, r);
        f.render_widget(Paragraph::new(" laczenie... ").block(block("", true)), r);
    }
}
