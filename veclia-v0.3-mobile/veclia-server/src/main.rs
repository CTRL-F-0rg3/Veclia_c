//! Veclia - serwer z panelem zarzadcy w terminalu (TUI).
//!
//! Uzycie: veclia-server [--bind IP:PORT] [--no-tcp] [--onion] [--public ADRES] [--name NAZWA] [--data KATALOG]

use std::net::SocketAddr;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::Frame;
use veclia_core::store::data_dir;
use veclia_proto::{DEFAULT_PORT, JoinMode};
use veclia_server::{Server, ServerConfig, Snapshot};

const BG: Color = Color::Rgb(0, 0, 0);
const PANEL: Color = Color::Rgb(3, 13, 6);
const DIM: Color = Color::Rgb(20, 102, 48);
const HI: Color = Color::Rgb(57, 255, 122);
const TXT: Color = Color::Rgb(76, 255, 138);
const SYS: Color = Color::Rgb(24, 143, 66);
const WARN: Color = Color::Rgb(255, 200, 60);

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Rooms,
    Pending,
    Members,
}

enum Prompt {
    NewRoom(String),
    Public(String),
    ConfirmDelete,
}

struct Ui {
    server: Server,
    snap: Snapshot,
    room: usize,
    pending: usize,
    member: usize,
    focus: Focus,
    prompt: Option<Prompt>,
    notice: String,
    quit: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let val = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("veclia-server [--bind IP:PORT] [--no-tcp] [--onion] [--public ADRES] [--name NAZWA] [--data KATALOG]");
        return Ok(());
    }
    let tcp_bind = if args.iter().any(|a| a == "--no-tcp") {
        None
    } else {
        let b = val("--bind").unwrap_or_else(|| format!("0.0.0.0:{DEFAULT_PORT}"));
        Some(b.parse::<SocketAddr>()?)
    };
    let cfg = ServerConfig {
        data_dir: val("--data").map(Into::into).unwrap_or_else(|| data_dir("server")),
        name: val("--name").unwrap_or_else(|| "Veclia".into()),
        tcp_bind,
        onion: args.iter().any(|a| a == "--onion"),
        public_addr: val("--public"),
    };
    let server = Server::start(cfg).await?;
    let snap = server.snapshot().await;
    let mut ui = Ui {
        server,
        snap,
        room: 0,
        pending: 0,
        member: 0,
        focus: Focus::Rooms,
        prompt: None,
        notice: String::new(),
        quit: false,
    };

    let mut terminal = ratatui::init();
    let res = run(&mut terminal, &mut ui).await;
    ratatui::restore();
    res
}

async fn run(term: &mut ratatui::DefaultTerminal, ui: &mut Ui) -> anyhow::Result<()> {
    while !ui.quit {
        ui.snap = ui.server.snapshot().await;
        ui.clamp();
        term.draw(|f| draw(f, ui))?;
        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    ui.key(k.code, k.modifiers);
                }
            }
        }
    }
    Ok(())
}

impl Ui {
    fn clamp(&mut self) {
        self.room = self.room.min(self.snap.rooms.len().saturating_sub(1));
        if let Some(r) = self.snap.rooms.get(self.room) {
            self.pending = self.pending.min(r.pending.len().saturating_sub(1));
            self.member = self.member.min(r.members.len().saturating_sub(1));
        }
    }

    fn report<T>(&mut self, r: anyhow::Result<T>, ok: &str) {
        self.notice = match r {
            Ok(_) => ok.to_string(),
            Err(e) => format!("blad: {e}"),
        };
    }

    fn key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if mods.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if let Some(p) = &mut self.prompt {
            match (p, code) {
                (_, KeyCode::Esc) => self.prompt = None,
                (Prompt::NewRoom(s) | Prompt::Public(s), KeyCode::Char(c)) => s.push(c),
                (Prompt::NewRoom(s) | Prompt::Public(s), KeyCode::Backspace) => {
                    s.pop();
                }
                (Prompt::Public(s), KeyCode::Enter) => {
                    let v = s.clone();
                    self.prompt = None;
                    let r = self.server.set_public_addr(&v);
                    self.report(r, "zapisano adres publiczny");
                }
                (Prompt::NewRoom(s), KeyCode::Enter) => {
                    let id = s.clone();
                    self.prompt = None;
                    let r = self.server.create_room(&id, &id, JoinMode::Approval);
                    self.report(r, "pokoj utworzony");
                }
                (Prompt::ConfirmDelete, KeyCode::Char('y' | 'Y')) => {
                    self.prompt = None;
                    if let Some(id) = self.cur_room_id() {
                        let r = self.server.delete_room(&id);
                        self.report(r, "pokoj usuniety");
                    }
                }
                (Prompt::ConfirmDelete, _) => self.prompt = None,
                _ => {}
            }
            return;
        }

        let room = self.cur_room_id();
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('o') => {
                self.server.start_onion();
                self.notice = "uruchamiam .onion - adres pojawi sie u gory".into();
            }
            KeyCode::Char('n') => self.prompt = Some(Prompt::NewRoom(String::new())),
            KeyCode::Char('p') => self.prompt = Some(Prompt::Public(String::new())),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Rooms => Focus::Pending,
                    Focus::Pending => Focus::Members,
                    Focus::Members => Focus::Rooms,
                }
            }
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            _ => {}
        }
        let Some(room) = room else { return };
        match (self.focus, code) {
            (Focus::Rooms, KeyCode::Char('m')) => {
                let next = self.snap.rooms[self.room].join_mode.next();
                let r = self.server.set_join_mode(&room, next);
                self.report(r, "zmieniono tryb wstepu");
            }
            (Focus::Rooms, KeyCode::Char('h')) => {
                let r = self.server.toggle_hidden(&room);
                self.report(r, "przelaczono widocznosc na liscie");
            }
            (Focus::Rooms, KeyCode::Char('i')) => {
                let r = self.server.regen_invite(&room);
                self.report(r, "nowy kod zaproszenia");
            }
            (Focus::Rooms, KeyCode::Char('x')) => self.prompt = Some(Prompt::ConfirmDelete),
            (Focus::Pending, KeyCode::Char('a') | KeyCode::Enter) => {
                if let Some(p) = self.snap.rooms[self.room].pending.get(self.pending).cloned() {
                    let r = self.server.approve(&room, &p.login);
                    self.report(r, "zatwierdzono");
                }
            }
            // 'a' zatwierdza pierwsza prosbe w pokoju z dowolnego panelu
            (_, KeyCode::Char('a')) => {
                if let Some(p) = self.snap.rooms[self.room].pending.first().cloned() {
                    let r = self.server.approve(&room, &p.login);
                    self.report(r, &format!("zatwierdzono {}", p.login));
                }
            }
            (Focus::Pending, KeyCode::Char('d')) => {
                if let Some(p) = self.snap.rooms[self.room].pending.get(self.pending).cloned() {
                    let r = self.server.remove_account(&room, &p.login);
                    self.report(r, "odrzucono");
                }
            }
            (Focus::Members, KeyCode::Char(c @ ('k' | 'b' | 'd'))) => {
                if let Some(m) = self.snap.rooms[self.room].members.get(self.member).cloned() {
                    match c {
                        'k' => {
                            self.server.kick(&room, &m.login);
                            self.notice = format!("wyrzucono {}", m.login);
                        }
                        'b' => {
                            let r = self.server.toggle_ban(&room, &m.login);
                            self.report(r, "zmieniono ban");
                        }
                        _ => {
                            let r = self.server.remove_account(&room, &m.login);
                            self.report(r, "konto usuniete");
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn cur_room_id(&self) -> Option<String> {
        self.snap.rooms.get(self.room).map(|r| r.id.clone())
    }

    fn step(&mut self, d: i32) {
        let apply = |v: &mut usize| *v = (*v as i32 + d).max(0) as usize;
        match self.focus {
            Focus::Rooms => {
                apply(&mut self.room);
                self.pending = 0;
                self.member = 0;
            }
            Focus::Pending => apply(&mut self.pending),
            Focus::Members => apply(&mut self.member),
        }
    }
}

fn block(title: &str, active: bool) -> Block<'_> {
    Block::default()
        .title(format!(" {title} "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if active { HI } else { DIM }))
        .style(Style::default().bg(PANEL).fg(TXT))
}

fn items<'a>(rows: Vec<String>, sel: usize, active: bool) -> Vec<ListItem<'a>> {
    rows.into_iter()
        .enumerate()
        .map(|(i, r)| {
            let style = if i == sel && active {
                Style::default().fg(BG).bg(HI).add_modifier(Modifier::BOLD)
            } else if i == sel {
                Style::default().fg(HI)
            } else {
                Style::default().fg(TXT)
            };
            ListItem::new(r).style(style)
        })
        .collect()
}

fn draw(f: &mut Frame, ui: &Ui) {
    let area = f.area();
    f.render_widget(Block::default().style(Style::default().bg(BG)), area);

    let waiting: usize = ui.snap.rooms.iter().map(|r| r.pending.len()).sum();
    let top_h = 4 + ui.snap.addrs.len().max(1) as u16 + u16::from(waiting > 0);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(8), Constraint::Length(7), Constraint::Length(3)])
        .split(area);

    // --- naglowek z adresami
    let mut lines = vec![Line::from(vec![
        Span::styled(" VECLIA ", Style::default().fg(BG).bg(HI).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  panel zarzadcy :: {}", ui.snap.server_name), Style::default().fg(HI)),
    ])];
    if ui.snap.addrs.is_empty() {
        lines.push(Line::styled("adres: (brak - uruchom .onion klawiszem 'o' lub podaj --bind)", Style::default().fg(WARN)));
    }
    for (label, addr) in &ui.snap.addrs {
        lines.push(Line::from(vec![
            Span::styled(format!("{label:<20}"), Style::default().fg(SYS)),
            Span::styled(addr.clone(), Style::default().fg(HI).add_modifier(Modifier::BOLD)),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled(format!("{:<20}", "odcisk serwera"), Style::default().fg(SYS)),
        Span::styled(ui.snap.fingerprint.clone(), Style::default().fg(TXT)),
    ]));
    lines.push(Line::styled(format!("tor: {}", ui.snap.tor_status), Style::default().fg(SYS)));
    if waiting > 0 {
        lines.push(Line::styled(
            format!("!! {waiting} prosb o dostep czeka - 'a' zatwierdza pierwsza w biezacym pokoju, TAB -> panel prosb"),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        ));
    }
    f.render_widget(Paragraph::new(lines).block(block("ADRESY DO PRZEKAZANIA", false)), rows[0]);

    // --- srodek
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(28), Constraint::Percentage(72)])
        .split(rows[1]);
    let room_rows: Vec<String> = ui
        .snap
        .rooms
        .iter()
        .map(|r| {
            let p = if r.pending.is_empty() { String::new() } else { format!(" [{} czeka]", r.pending.len()) };
            format!("{}{}{}", if r.hidden { "~" } else { "#" }, r.id, p)
        })
        .collect();
    f.render_widget(
        List::new(items(room_rows, ui.room, ui.focus == Focus::Rooms)).block(block("POKOJE (n: nowy)", ui.focus == Focus::Rooms)),
        cols[0],
    );

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(5), Constraint::Percentage(40), Constraint::Min(3)])
        .split(cols[1]);
    if let Some(r) = ui.snap.rooms.get(ui.room) {
        let invite = if r.join_mode == JoinMode::Invite {
            r.invite.clone()
        } else {
            format!("{} (dziala w trybie 'kod zaproszenia')", r.invite)
        };
        let info = vec![
            Line::from(format!("wstep: {}   [m: zmien]", r.join_mode)),
            Line::from(format!("kod zaproszenia: {invite}   [i: nowy]")),
            Line::from(format!("na liscie pokoi: {}   [h: przelacz]   [x: usun pokoj]", if r.hidden { "ukryty" } else { "widoczny" })),
        ];
        f.render_widget(Paragraph::new(info).block(block(&format!("POKOJ #{}", r.id), ui.focus == Focus::Rooms)), right[0]);

        let pend: Vec<String> = r.pending.iter().map(|p| format!("{} ({})", p.login, p.display)).collect();
        f.render_widget(
            List::new(items(pend, ui.pending, ui.focus == Focus::Pending))
                .block(block("PROSBY O DOSTEP  a/Enter: zatwierdz  d: odrzuc", ui.focus == Focus::Pending)),
            right[1],
        );
        let mem: Vec<String> = r
            .members
            .iter()
            .map(|m| {
                format!(
                    "{} {} ({}){}",
                    if m.online { "*" } else { " " },
                    m.login,
                    m.display,
                    if m.banned { "  [BAN]" } else { "" }
                )
            })
            .collect();
        f.render_widget(
            List::new(items(mem, ui.member, ui.focus == Focus::Members)).block(block("CZLONKOWIE  k: wyrzuc  b: ban/odban  d: usun", ui.focus == Focus::Members)),
            right[2],
        );
    }

    // --- log
    let n = rows[2].height.saturating_sub(2) as usize;
    let log: Vec<Line> = ui.snap.log.iter().rev().take(n).rev().map(|l| Line::styled(l.clone(), Style::default().fg(SYS))).collect();
    f.render_widget(Paragraph::new(log).block(block("DZIENNIK", false)), rows[2]);

    // --- pomoc
    let help = if ui.notice.is_empty() {
        "TAB panel | ↑↓ wybor | a: zatwierdz | p: adres publiczny | o: .onion | n: nowy pokoj | q: wyjscie".to_string()
    } else {
        format!("{}  |  TAB panel | o: .onion | q: wyjscie", ui.notice)
    };
    f.render_widget(
        Paragraph::new(help).wrap(Wrap { trim: true }).style(Style::default().fg(HI)).block(block("", false)),
        rows[3],
    );

    // --- okna dialogowe
    if let Some(p) = &ui.prompt {
        let w = centered(area, 64, 5);
        f.render_widget(Clear, w);
        let (title, body) = match p {
            Prompt::NewRoom(s) => ("NOWY POKOJ (id: a-z 0-9 _ -)", format!("{s}_")),
            Prompt::Public(s) => ("ADRES PUBLICZNY (np. czat.example.com; pusty = usun)", format!("{s}_")),
            Prompt::ConfirmDelete => ("USUNAC POKOJ?", "y = tak, inny klawisz = anuluj".to_string()),
        };
        f.render_widget(Paragraph::new(body).block(block(title, true)), w);
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    Rect {
        x: area.x + area.width.saturating_sub(w) / 2,
        y: area.y + area.height.saturating_sub(h) / 2,
        width: w.min(area.width),
        height: h.min(area.height),
    }
}
