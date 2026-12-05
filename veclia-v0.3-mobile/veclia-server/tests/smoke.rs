use std::time::Duration;
use tokio::time::timeout;
use veclia_core::session::{Connected, connect};
use veclia_core::store::load_or_create_identity;
use veclia_core::{TorManager, TransportMode};
use veclia_proto::{ClientMsg, JoinMode, ServerMsg};
use veclia_server::{Server, ServerConfig};

async fn next(c: &mut Connected) -> ServerMsg {
    timeout(Duration::from_secs(10), c.events.recv()).await.expect("timeout").expect("closed")
}

async fn wait_for<F: Fn(&ServerMsg) -> bool>(c: &mut Connected, f: F) -> ServerMsg {
    loop {
        let m = next(c).await;
        if f(&m) {
            return m;
        }
    }
}

fn auth(login: &str, register: bool) -> ClientMsg {
    ClientMsg::Auth { room: "lobby".into(), login: login.into(), password: "supersecret1".into(), register, display: login.into(), invite: String::new() }
}

#[tokio::test]
async fn approval_chat_and_ban() {
    let dir = std::env::temp_dir().join(format!("veclia-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let server = Server::start(ServerConfig {
        data_dir: dir.join("srv"),
        name: "T".into(),
        tcp_bind: Some("127.0.0.1:0".parse().unwrap()),
        onion: false,
        public_addr: Some("czat.example.com".into()),
    })
    .await
    .unwrap();
    let addrs = server.snapshot().await.addrs;
    assert!(addrs[0].1.starts_with("czat.example.com:"));
    let addr = addrs[1].1.clone();

    let home = dir.join("cli");
    std::fs::create_dir_all(&home).unwrap();
    let id = load_or_create_identity(&home).unwrap();
    let tor = TorManager::new();

    let mut c = connect(TransportMode::Standard, &addr, &tor, &home, &id).await.unwrap();
    assert!(c.first_contact);
    assert!(matches!(next(&mut c).await, ServerMsg::Hello { .. }));

    // rejestracja w pokoju "za zgoda" -> oczekiwanie
    c.handle.send(auth("ala", true));
    assert!(matches!(next(&mut c).await, ServerMsg::Pending { .. }));
    // logowanie przed zatwierdzeniem nadal czeka
    c.handle.send(auth("ala", false));
    assert!(matches!(next(&mut c).await, ServerMsg::Pending { .. }));
    // zle haslo
    c.handle.send(ClientMsg::Auth { room: "lobby".into(), login: "ala".into(), password: "zlehaslo123".into(), register: false, display: "".into(), invite: "".into() });
    assert!(matches!(next(&mut c).await, ServerMsg::AuthErr { .. }));

    server.approve("lobby", "ala").unwrap();
    // klient z zaznaczona rejestracja nadal sie loguje (to byl blad "login zajety")
    c.handle.send(auth("ala", true));
    wait_for(&mut c, |m| matches!(m, ServerMsg::AuthOk { .. })).await;

    c.handle.send(ClientMsg::Chat { text: "czesc".into() });
    let m = wait_for(&mut c, |m| matches!(m, ServerMsg::Chat(_))).await;
    assert!(matches!(m, ServerMsg::Chat(e) if e.text == "czesc" && e.from == "ala"));

    // ponowne polaczenie wykrywa ten sam klucz serwera
    let c2 = connect(TransportMode::Standard, &addr, &tor, &home, &id).await.unwrap();
    assert!(!c2.first_contact);

    // ban wyrzuca i blokuje
    server.toggle_ban("lobby", "ala").unwrap();
    wait_for(&mut c, |m| matches!(m, ServerMsg::Kicked { .. })).await;
    let mut c3 = connect(TransportMode::Standard, &addr, &tor, &home, &id).await.unwrap();
    let _ = next(&mut c3).await;
    c3.handle.send(auth("ala", false));
    assert!(matches!(next(&mut c3).await, ServerMsg::AuthErr { .. }));

    server.set_join_mode("lobby", JoinMode::Closed).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sciezka mobilna: polaczenie przez proxy SOCKS5 (jak Orbot) bez wbudowanego Tora.
#[tokio::test]
async fn connect_through_socks5_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    let dir = std::env::temp_dir().join(format!("veclia-socks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let server = Server::start(ServerConfig {
        data_dir: dir.join("srv"),
        name: "S".into(),
        tcp_bind: Some("127.0.0.1:0".parse().unwrap()),
        onion: false,
        public_addr: None,
    })
    .await
    .unwrap();
    let addr = server.snapshot().await.addrs[0].1.clone();

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut s, _) = proxy.accept().await.unwrap();
        let mut g = [0u8; 3];
        s.read_exact(&mut g).await.unwrap();
        s.write_all(&[5, 0]).await.unwrap();
        let mut h = [0u8; 5];
        s.read_exact(&mut h).await.unwrap();
        let mut rest = vec![0u8; h[4] as usize + 2];
        s.read_exact(&mut rest).await.unwrap();
        let host = String::from_utf8(rest[..h[4] as usize].to_vec()).unwrap();
        let port = u16::from_be_bytes([rest[h[4] as usize], rest[h[4] as usize + 1]]);
        let mut up = TcpStream::connect(format!("{host}:{port}")).await.unwrap();
        s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
    });

    let home = dir.join("cli");
    std::fs::create_dir_all(&home).unwrap();
    let id = load_or_create_identity(&home).unwrap();
    let mut c = veclia_core::session::connect_socks(&proxy_addr, &addr, &home, &id).await.unwrap();
    assert!(matches!(next(&mut c).await, ServerMsg::Hello { .. }));
    let _ = std::fs::remove_dir_all(&dir);
}
