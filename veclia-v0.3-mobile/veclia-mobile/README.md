# Veclia Mobile (Android / iOS)

Osobna aplikacja mobilna: Tauri 2 (Rust + lekki interfejs HTML). Używa **tego samego kodu protokołu**
co wersja na PC (`veclia-core` / `veclia-proto`): szyfrowanie Noise XX, przypinanie klucza serwera, konta per pokój.
Łączy się z serwerem uruchomionym na PC (`veclia-server` albo zakładka „SERWER” w `veclia-gui`).

## Jak się połączyć z PC
- **Ta sama sieć Wi‑Fi:** wpisz adres „TCP (siec lokalna)” z panelu serwera, np. `192.168.0.10:7777`.
  Jeśli nie działa, zezwól na port 7777 w zaporze PC.
- **Internet:** ustaw na serwerze adres publiczny (`--public domena` / pole w GUI) i przekieruj port 7777 na routerze.
- **Tor (.onion):** zainstaluj **Orbot**, uruchom go, zaznacz „przez Tor (Orbot)” (proxy `127.0.0.1:9050`)
  i wpisz adres `.onion:7777` z panelu. Aplikacja nie ma wbudowanego Tora, korzysta z Orbota przez SOCKS5.
- Przy pierwszym połączeniu porównaj **odcisk serwera** z odciskiem w panelu zarządcy.
- Konto: „ZAŁÓŻ KONTO” → (zależnie od pokoju) kod zaproszenia / zatwierdzenie zarządcy → „ZALOGUJ”.

## Budowanie (Android)
Wymagane: Rust, Android Studio (SDK + NDK), zmienne `JAVA_HOME`, `ANDROID_HOME`, `NDK_HOME`.
```
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
cargo install tauri-cli --version "^2"
cd veclia-mobile/src-tauri
cargo tauri icon ../app-icon.png          # generuje komplet ikon (w tym androidowe)
cargo tauri android init
cargo tauri android dev                   # telefon z debugowaniem USB lub emulator
cargo tauri android build --apk           # gotowy APK (podpisz go do instalacji poza debugiem)
```
iOS: ten sam proces na macOS (`cargo tauri ios init` / `ios dev` / `ios build`).
Podgląd na PC: `cargo tauri dev` (wymaga bibliotek WebKitGTK na Linuksie).

## Ograniczenia
- Połączenie działa tylko gdy aplikacja jest aktywna (brak powiadomień push i pracy w tle).
- Awatar: wybierasz zdjęcie, zmniejszane do 64×64 PNG i wysyłane na serwer jak w GUI na PC.
- Powłoka Tauri (`src-tauri/src/lib.rs`) nie była kompilowana w środowisku, w którym powstała
  (brak bibliotek systemowych); logika sieciowa (`engine.rs`) jest przetestowana na żywo z serwerem.
