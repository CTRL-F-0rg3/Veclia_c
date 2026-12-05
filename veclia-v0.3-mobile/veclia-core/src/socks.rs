//! Minimalny klient SOCKS5 (bez uwierzytelniania, nazwa hosta rozwiazywana przez proxy).
//! Uzywany na telefonie do laczenia z adresami .onion przez Orbot (domyslnie 127.0.0.1:9050).

use anyhow::{Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub async fn socks5_connect(proxy: &str, host: &str, port: u16) -> Result<TcpStream> {
    if host.len() > 255 {
        bail!("nazwa hosta za dluga");
    }
    let mut s = TcpStream::connect(proxy)
        .await
        .map_err(|e| anyhow::anyhow!("nie mozna polaczyc z proxy SOCKS5 {proxy}: {e} (czy Orbot dziala?)"))?;
    s.set_nodelay(true).ok();

    s.write_all(&[5, 1, 0]).await?;
    let mut r = [0u8; 2];
    s.read_exact(&mut r).await?;
    if r != [5, 0] {
        bail!("proxy SOCKS5 odrzucilo uwierzytelnianie bez hasla");
    }

    let mut req = vec![5, 1, 0, 3, host.len() as u8];
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await?;

    let mut h = [0u8; 4];
    s.read_exact(&mut h).await?;
    if h[0] != 5 {
        bail!("niepoprawna odpowiedz proxy SOCKS5");
    }
    if h[1] != 0 {
        let why = match h[1] {
            1 => "ogolny blad proxy",
            2 => "zabronione przez proxy",
            3 => "siec niedostepna",
            4 => "host niedostepny (usluga .onion offline lub jeszcze niepublikowana?)",
            5 => "polaczenie odrzucone",
            6 => "TTL wygasl",
            7 => "komenda nieobslugiwana",
            8 => "typ adresu nieobslugiwany",
            _ => "nieznany blad",
        };
        bail!("SOCKS5: {why} (kod {})", h[1]);
    }
    let skip = match h[3] {
        1 => 4 + 2,
        4 => 16 + 2,
        3 => {
            let mut l = [0u8; 1];
            s.read_exact(&mut l).await?;
            l[0] as usize + 2
        }
        _ => bail!("niepoprawny typ adresu w odpowiedzi SOCKS5"),
    };
    let mut buf = vec![0u8; skip];
    s.read_exact(&mut buf).await?;
    Ok(s)
}
