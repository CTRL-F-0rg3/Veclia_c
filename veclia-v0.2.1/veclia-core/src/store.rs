//! Lokalne dane: katalog aplikacji, tozsamosc (klucz Noise) i przypiete klucze serwerow (TOFU).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use veclia_proto::{Identity, fingerprint, hex, unhex};

/// Katalog danych: `$VECLIA_HOME/<app>` albo `~/.veclia/<app>` (Windows: `%APPDATA%\veclia\<app>`).
pub fn data_dir(app: &str) -> PathBuf {
    let base = std::env::var_os("VECLIA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("veclia")))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".veclia")))
        .unwrap_or_else(|| PathBuf::from(".veclia"));
    let dir = base.join(app);
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data).with_context(|| format!("zapis {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).with_context(|| format!("zapis {}", path.display()))?;
    Ok(())
}

/// Wczytuje klucz `identity.key` (dwie linie hex: prywatny, publiczny) albo tworzy nowy.
pub fn load_or_create_identity(dir: &Path) -> Result<Identity> {
    let path = dir.join("identity.key");
    if let Ok(text) = fs::read_to_string(&path) {
        let mut lines = text.lines();
        if let (Some(p), Some(q)) = (lines.next().and_then(unhex), lines.next().and_then(unhex)) {
            if p.len() == 32 && q.len() == 32 {
                return Ok(Identity { private: p, public: q });
            }
        }
        bail!("uszkodzony plik {} (usun go, aby wygenerowac nowa tozsamosc)", path.display());
    }
    let id = Identity::generate()?;
    write_private(&path, format!("{}\n{}\n", hex(&id.private), hex(&id.public)).as_bytes())?;
    Ok(id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostTrust {
    /// Pierwsze polaczenie - klucz zostal przypiety.
    New,
    Known,
}

/// Przypina klucz serwera przy pierwszym polaczeniu i odrzuca pozniejsza zmiane.
pub fn verify_host(dir: &Path, target: &str, public: &[u8]) -> Result<HostTrust> {
    let path = dir.join("known_hosts.json");
    let mut map: BTreeMap<String, String> = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let key = target.trim().to_lowercase();
    let now = hex(public);
    match map.get(&key) {
        Some(old) if *old == now => Ok(HostTrust::Known),
        Some(old) => bail!(
            "UWAGA: klucz serwera '{key}' sie zmienil (byl {}, jest {}). Mozliwy atak podszywania! \
             Jesli zmiana jest zamierzona, usun wpis z {}",
            fingerprint(&unhex(old).unwrap_or_default()),
            fingerprint(public),
            path.display()
        ),
        None => {
            map.insert(key, now);
            write_private(&path, serde_json::to_string_pretty(&map)?.as_bytes())?;
            Ok(HostTrust::New)
        }
    }
}
