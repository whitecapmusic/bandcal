# cargo-audit: verbleibende Warnungen

## Stand

- Datum: 2027-01-02
- cargo-audit 0.22.2, Advisory-Datenbank vom 2027-01-01
- Ergebnis: 0 Vulnerabilities, 15 Warnungen (12 unmaintained, 3 unsound, 0 yanked)

Im Dezember 2026 gemeldet und mit der Hebung auf `zbus` 5.19.3 und `zvariant` 5.15.3 behoben: RUSTSEC-2026-0724, RUSTSEC-2026-0740, RUSTSEC-2026-0752 (`zbus`) und RUSTSEC-2026-0741 (`zvariant`).

Es gibt bewusst keine Ignore-Einträge und kein `.cargo/audit.toml`. Die Warnungen bleiben in jedem Lauf und im CI-Log sichtbar.

## Spalte "im Windows-Build?"

Geprüft mit `cargo tree --target x86_64-pc-windows-msvc -i <crate>@<version>`.

- **ja**: Das Crate hängt über normale Abhängigkeiten an der App.
- **nur Build**: Es erscheint im Baum, aber nicht mehr mit `-e normal,no-proc-macro`.
- **nein**: Der Baum für Windows ist leer.

## Warnungen

| Crate              | Version | Advisory          | Art          | im Windows-Build? | Begründung                                                                                                                                                   | Erledigt sich durch                                                   |
| ------------------ | ------- | ----------------- | ------------ | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------- |
| chrono             | 0.4.43  | RUSTSEC-2026-0543 | unmaintained | ja                | Direkte Abhängigkeit, außerdem über `icalendar`, `rrule` und `chrono-tz`. Keine gepflegte Version. Ein Austausch ist ein eigener Umbau.                      | Umstieg auf `jiff` oder `time` (Empfehlung des Advisorys)             |
| chrono-tz          | 0.10.4  | RUSTSEC-2026-0555 | unmaintained | ja                | Direkte Abhängigkeit, außerdem über `rrule`. Keine gepflegte Version.                                                                                        | Umstieg auf `jiff`, zusammen mit `chrono`                             |
| fxhash             | 0.2.1   | RUSTSEC-2025-0057 | unmaintained | nur Build         | Über `selectors` 0.24 und `kuchikiki` aus `tauri-utils`. Keine gepflegte Version.                                                                            | Volles Tauri-Update, siehe unten                                      |
| unic-char-property | 0.9.0   | RUSTSEC-2025-0081 | unmaintained | ja                | Über `tauri-utils` 2.8.2 und `urlpattern` 0.3. Das Projekt rust-unic ist eingestellt.                                                                        | Tauri-Update (`tauri-utils` 2.11.1 nutzt `urlpattern` 0.6)            |
| unic-char-range    | 0.9.0   | RUSTSEC-2025-0075 | unmaintained | ja                | Wie `unic-char-property`.                                                                                                                                    | Tauri-Update, wie oben                                                |
| unic-common        | 0.9.0   | RUSTSEC-2025-0080 | unmaintained | ja                | Wie `unic-char-property`.                                                                                                                                    | Tauri-Update, wie oben                                                |
| unic-ucd-ident     | 0.9.0   | RUSTSEC-2025-0100 | unmaintained | ja                | Wie `unic-char-property`.                                                                                                                                    | Tauri-Update, wie oben                                                |
| unic-ucd-version   | 0.9.0   | RUSTSEC-2025-0098 | unmaintained | ja                | Wie `unic-char-property`.                                                                                                                                    | Tauri-Update, wie oben                                                |
| rand               | 0.7.3   | RUSTSEC-2026-0097 | unsound      | nur Build         | Über `phf_codegen` 0.8 (Build-Abhängigkeit von `selectors`). Für 0.7.x gibt es keinen Fix. Der Fehler setzt einen eigenen Logger voraus, der `rand` aufruft. | Wie `fxhash`                                                          |
| tao                | 0.34.5  | RUSTSEC-2026-0717 | unsound      | ja                | Laut Advisory sind nur Linux und die BSDs betroffen (X11-Display), Windows nicht. Fix ab 0.37.2; `tauri-runtime-wry` 2.10.0 verlangt `^0.34.5`.              | Volles Tauri-Update (`tauri-runtime-wry` 2.14.0 verlangt `tao ^0.38`) |
| glib               | 0.18.5  | RUSTSEC-2024-0429 | unsound      | nein              | Nur im GTK-Stack für Linux. Fix ab 0.20.0.                                                                                                                   | Volles Tauri-Update, siehe unten                                      |
| proc-macro-error   | 1.0.4   | RUSTSEC-2024-0370 | unmaintained | nein              | Nur über `glib-macros` und `gtk3-macros` im GTK-Stack für Linux.                                                                                             | Wie `glib`                                                            |
| zbus_names         | 4.3.5   | RUSTSEC-2026-0371 | unmaintained | nein              | Über `zbus` 5 aus `tauri-plugin-opener` und `tauri-plugin-single-instance`, nicht für Windows. In `zbus` 6 aufgegangen.                                      | Beide Plugins mit `zbus` 6                                            |
| zvariant           | 5.15.3  | RUSTSEC-2026-0370 | unmaintained | nein              | Wie `zbus_names`.                                                                                                                                            | Beide Plugins mit `zbus` 6                                            |
| zvariant_derive    | 5.15.1  | RUSTSEC-2026-0372 | unmaintained | nein              | Wie `zbus_names`.                                                                                                                                            | Beide Plugins mit `zbus` 6                                            |

## Tauri-Update

Zehn der 15 Warnungen hängen am Tauri-Stand: die fünf `unic-*`, `tao`, `glib`, `proc-macro-error`, `fxhash` und `rand` 0.7.3. Ein volles `cargo update` in einer Kopie (2026-12-25, `Cargo.toml` unverändert) löst auf `tauri` 2.13.1, `tauri-runtime-wry` 2.14.0 und `tao` 0.38.0 auf. Danach meldet `cargo audit` nur noch `chrono`, `chrono-tz`, `zbus_names`, `zvariant` und `zvariant_derive`.

Hebt man nur `tauri`, `tauri-build`, `tauri-utils` und `tauri-runtime-wry`, fallen dagegen nur die `unic-*` weg. Das volle Update bewegt über 400 Einträge im Lockfile und ist weder gebaut noch getestet. Es ist ein Framework-Update mit eigener Prüfung der Oberfläche und keine gezielte Einzelhebung.

## RUSTSEC-2023-0071 (rsa)

`rsa` steht nicht in `Cargo.lock`. Der frühere Ignore für RUSTSEC-2023-0071 ist damit gegenstandslos und kann aus der CI entfallen.
