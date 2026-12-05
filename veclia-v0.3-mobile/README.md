# Veclia 0.2

Prywatny komunikator w stylu retro. Konta są **per pokój**, a wstęp kontroluje **zarządca** (host serwera).

## Uruchomienie
- Serwer (panel zarządcy w terminalu):  `cargo run -p veclia-server -- --onion`
  opcje: `--bind IP:PORT` (domyślnie 0.0.0.0:7777), `--no-tcp` (tylko .onion), `--public ADRES` (domena/IP WAN do pokazania innym), `--name NAZWA`, `--data KATALOG`
  Klawisze panelu: TAB panel, `a` zatwierdź, `p` adres publiczny, `o` .onion, `n` nowy pokój, `m` tryb wstępu, `i` nowy kod
  Adresy (LAN / .onion) i odcisk klucza wyświetlają się u góry panelu — przekaż je znajomym.
- GUI (klient + zakładka „SERWER / ZARZĄDCA” z wbudowanym serwerem): `cargo run -p veclia-gui`
- Klient TUI: `cargo run -p veclia-tui`   |   Klient liniowy: `cargo run -p veclia-client -- adres pokój login`

- Aplikacja mobilna (Android/iOS): zobacz `veclia-mobile/README.md`

## Dostęp do pokoi (ustawia zarządca per pokój)
otwarty · za zgodą zarządcy · kod zaproszenia · zamknięty. Zarządca zatwierdza/odrzuca prośby,
wyrzuca, banuje (konto + klucze urządzeń), usuwa konta, tworzy/usuwa/ukrywa pokoje.

## Bezpieczeństwo
- Każde połączenie (także zwykły TCP) szyfruje Noise_XX_25519_ChaChaPoly_BLAKE2s.
- Klient przypina klucz serwera przy pierwszym połączeniu (TOFU) i alarmuje przy zmianie.
  Przy pierwszym kontakcie porównaj odcisk z tym z panelu zarządcy.
- Hasła: Argon2id po stronie serwera, przesyłane tylko wewnątrz kanału Noise.
- Historia czatu (ostatnie 100 wiadomości) jest tylko w pamięci serwera. Konta/awatary w `state.json`.
- Dane lokalne: `~/.veclia/<server|gui|tui|client>` (zmienna `VECLIA_HOME` zmienia lokalizację).

Test dymny: `cargo test -p veclia-server --no-default-features --test smoke`
