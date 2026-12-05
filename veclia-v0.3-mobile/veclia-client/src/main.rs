//! Minimalny klient liniowy.
//! Uzycie: veclia-client <adres[:port]|xxx.onion:port> <pokoj> <login> [--register] [--invite KOD] [--tor]
//! Haslo: zmienna VECLIA_PASSWORD albo pytanie przy starcie.

use anyhow::{Result, bail};
use tokio::io::{AsyncBufReadExt, BufReader};
use veclia_core::session::connect;
use veclia_core::store::{data_dir, load_or_create_identity};
use veclia_core::{TorManager, TransportMode};
use veclia_proto::{ClientMsg, DEFAULT_PORT, ServerMsg};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        bail!("uzycie: veclia-client <adres> <pokoj> <login> [--register] [--invite KOD] [--tor]");
    }
    let mut target = args[0].clone();
    if !target.contains(':') {
        target = format!("{target}:{DEFAULT_PORT}");
    }
    let register = args.iter().any(|a| a == "--register");
    let invite = args.iter().position(|a| a == "--invite").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
    let mode = if args.iter().any(|a| a == "--tor") || target.contains(".onion") { TransportMode::Tor } else { TransportMode::Standard };
    let password = match std::env::var("VECLIA_PASSWORD") {
        Ok(p) => p,
        Err(_) => rpassword::prompt_password("haslo: ")?,
    };

    let home = data_dir("client");
    let identity = load_or_create_identity(&home)?;
    let tor = TorManager::new();
    eprintln!("laczenie z {target} ({})...", mode.label());
    let mut c = connect(mode, &target, &tor, &home, &identity).await?;
    eprintln!(
        "polaczono, odcisk serwera: {}{}",
        c.fingerprint,
        if c.first_contact { "  (PIERWSZE polaczenie - sprawdz odcisk z zarzadca!)" } else { "" }
    );
    c.handle.send(ClientMsg::Auth {
        room: args[1].clone(),
        login: args[2].clone(),
        password,
        register,
        display: args[2].clone(),
        invite,
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            ev = c.events.recv() => {
                let Some(ev) = ev else { eprintln!("rozlaczono"); break };
                match ev {
                    ServerMsg::Hello { server, rooms } => {
                        eprintln!("serwer '{server}', pokoje: {}", rooms.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", "));
                    }
                    ServerMsg::AuthOk { room, history, .. } => {
                        eprintln!("zalogowano w #{room}");
                        for h in history { println!("<{}> {}", h.display, h.text); }
                    }
                    ServerMsg::AuthErr { reason } => { eprintln!("odmowa: {reason}"); break }
                    ServerMsg::Pending { reason } => { eprintln!("{reason}"); break }
                    ServerMsg::Chat(e) => println!("<{}> {}", e.display, e.text),
                    ServerMsg::System { text } => eprintln!("* {text}"),
                    ServerMsg::Kicked { reason } => { eprintln!("wyrzucono: {reason}"); break }
                    ServerMsg::Members { .. } | ServerMsg::Avatar { .. } => {}
                }
            }
            line = lines.next_line() => {
                match line? {
                    Some(t) => { c.handle.send(ClientMsg::Chat { text: t }); }
                    None => break,
                }
            }
        }
    }
    Ok(())
}
