# SSH-Connect: SSH-Manager in Rust mit verschlüsseltem Cloud-Sync

## Context

Es soll eine Desktop-App für Linux, macOS und Windows entstehen, die direkt mit `~/.ssh` arbeitet: Verbindungen in `~/.ssh/config` pflegen, Schlüssel verwalten, Port-Weiterleitungen und Terminal-Sessions betreiben. Optional wird `~/.ssh` Ende-zu-Ende-verschlüsselt über Nextcloud oder OpenCloud automatisch abgeglichen, damit jeder Rechner denselben Stand samt Schlüsseln hat.

**Von dir entschieden**
- UI mit egui, Terminal-Sessions als Tabs in der App; optional über die lokale Shell im Tab oder im externen Terminal
- `oc-storage`, `oc-auth`, `oc-api` aus `OpenCloud-Rust-Client` als Git-Abhängigkeit
- Generierter Sync-Schlüssel, je Rechner einmal hinterlegt
- `authorized_keys` standardmäßig nicht im Sync, zuschaltbar
- `known_hosts` wird nie gesynct
- CI auf GitHub Actions; manuelle Tests auf Windows, macOS, Nextcloud und OpenCloud möglich

**Ausgangslage:** Projektordner leer, kein Git. Rust 1.100, OpenSSH 10.6, Docker, Secret Service vorhanden. `~/.ssh/config` existiert hier noch nicht.

## Architektur

Cargo-Workspace mit Lints, CI-Befehlen und Sprachregeln des OpenCloud-Clients (Code englisch; UI, CHANGELOG, Commits deutsch; `unsafe_code = forbid`).

| Crate | Aufgabe |
|---|---|
| `sc-sshdir` | verlustfreier `ssh_config`-Parser, YAML, einzige Schreibroutine für `~/.ssh` (atomar, Rechte), Schlüssel |
| `sc-ssh` | ssh-Aufrufe, Tunnel-Überwachung, Askpass-Kanal, `ssh-add` |
| `sc-term` | Terminal-Widget für egui 0.38 über `alacritty_terminal` 0.26 |
| `sc-sync` | Verschlüsselung, Merge, Engine; kennt nur `oc_storage::RemoteStorage` |
| `sc-app` | eframe-App, tokio-Backend über Kanäle, Tray |
| `sc-helper` | kleines Konsolenprogramm: Askpass und (Unix) Tunnel-Aufseher |

**System-OpenSSH statt Rust-SSH-Bibliothek:** Nur `ssh` selbst beachtet die ganze Config (ProxyJump, Match, Agent, FIDO). Fehlt `ssh.exe`, zeigt die App einen Installationshinweis.

**Speicherorte**

| Ort | Inhalt |
|---|---|
| `~/.ssh/config` | Verbindungen |
| `~/.ssh/ssh-connect.yaml` | Gruppen, Tags, Notizen, Tunnel, Terminal-Optionen; gesynct, ohne Geheimnisse |
| `~/.ssh/config.local` | Hosts nur für diesen Rechner, per `Include` eingebunden, nie gesynct |
| App-Config-Ordner | Geräte-ID, Sync-Konto, Ausschlüsse. Rechnerspezifisch und schon vor dem ersten Sync nötig, deshalb nicht in `.ssh` |
| App-Datenordner (0700) | Merge-Basis, Journal, Backups (30 Tage, löschbar), Logs |
| System-Schlüsselbund | Sync-Schlüssel und Cloud-Login, Dienstname `ssh-connect` (`keyring` 3 wie in `oc-auth`) |

## Bausteine

### 1. Config-Editor
- Zeilenbasiertes Dokument; nur geänderte Zeilen werden neu erzeugt, alles andere bleibt bytegleich (CRLF, `=`, Quotes, unbekannte Optionen). Quoting exakt nach `argv_split` aus OpenSSH.
- `Host` per Formular (mehrere Aliase und `!`-Muster beachten), `Match` nur als Rohtext. `Include` relativ zu `~/.ssh`, sortiert, Tiefe max. 16; geschrieben wird in die Herkunftsdatei.
- Der erste Wert gewinnt: Neue Hosts kommen vor den ersten Catch-all. Eigener Matcher warnt „überschrieben durch Datei F, Zeile N“.
- Speichern und Löschen mit Diff-Vorschau, Hash-Prüfung gegen Fremdänderung, Symlink-Auflösung, Backup. Rechte 0600 schon beim Anlegen, unter Windows `icacls` (absoluter Pfad, SIDs).
- Fehlende Ordner/Dateien gelten als leer und werden erst beim Speichern angelegt.
- `ssh -G` nur auf Knopfdruck, weil es `Match exec` ausführt.

### 2. Terminal
- Die Terminals sind die Hauptfläche des Fensters. Links steht eine Icon-Leiste, die die Liste der Verbindungen oder der Tunnel auf- und zuklappt; Schlüssel, Sync und Einstellungen liegen in ihrem Menü. Formulare öffnen sich als Dialog, nie durch bloßes Auswählen.
- PTY über `alacritty_terminal::tty` mit `ssh -- <alias>`; `TERM`/`COLORTERM` über `Options.env`, `drain_on_exit = true`, `PtyWrite`-Antworten zurückschreiben, OSC 52 aus. Windows: absoluter, gequoteter Pfad und `escape_args = true`.
- Selbst zu bauen: Tasten→Escape-Sequenzen, Maus, Auswahl, Bracketed Paste, IME, Scrollback, Rendering in Läufen außerhalb des Locks.
- `clipboard_shortcuts = false`; `raw_input_hook` erzeugt Copy/Cut/Paste nur, wenn kein Terminal den Fokus hat. egui-Kürzel für Beenden (Strg+Q) und Zoom abschalten.
- **Startarten:** Vorgabe global, je Host in der YAML änderbar, beim einzelnen Start über das Menü der Verbindung („Startart“):
  - *Direkt* (Standard): `ssh` läuft unmittelbar im Tab.
  - *Lokale Shell im Tab*: startet die Shell des Nutzers und darin `ssh -- <alias>`; nach dem Trennen bleibt die lokale Shell offen. POSIX-Shells/fish über `-i -c "…; exec <shell> -i"`, PowerShell über `-NoExit -Command`, cmd über `/K`.
  - *Externes Terminal*: Linux `xdg-terminal-exec`, sonst bekannte Terminals; macOS Terminal.app; Windows `wt.exe`, sonst neues Konsolenfenster. Programm oder eigene Befehlszeile einstellbar, gespeichert in der App-Config, da rechnerspezifisch. Diese Sitzungen laufen unabhängig von der App weiter und erscheinen dort nicht als Tab.
  - Bei Shell und externem Terminal nur Aliase aus unkritischen Zeichen zulassen, da der Befehl durch eine Shell läuft.
- AltGr: erst auf Windows und Linux testen. Nur falls Zeichen fehlen, `egui-winit` per `[patch.crates-io]` korrigieren.

### 3. Tunnel
- Profil in YAML: Host, Liste lokal/remote/dynamisch, Autostart. Typisierte Felder, keine freien ssh-Optionen; Bindung an 127.0.0.1, alles andere nur mit Bestätigung.
- Je Profil ein Prozess: `ssh -N -T -v -o ExitOnForwardFailure=yes -o ForkAfterAuthentication=no -o ControlMaster=no -o ControlPath=none -o ConnectTimeout=15 -o ServerAliveInterval=15 -o PermitLocalCommand=yes -o "LocalCommand=echo SC_READY" -L … -- <alias>`.
- Bereit: `SC_READY` auf stdout, bei Remote-Forwards zusätzlich `remote forward success` auf stderr.
- Neuaufbau mit Backoff. Endgültig sind Auth-, Host-Key- und lokale Port-Fehler; ein belegter Remote-Port wird begrenzt wiederholt, weil die alte Sitzung nach Abbruch oft noch hängt.
- `LocalForward` in der Config öffnet auch der Tunnel mit: warnen und Übernahme ins Profil anbieten.
- Aufräumen, auch bei App-Absturz: Unix über den Aufseher (stdin-Pipe zu → Prozessgruppe beenden), Windows über Job Object (`win32job`) und `CREATE_NO_WINDOW`.
- Rückfragen: `sc-helper` als `SSH_ASKPASS` mit `SSH_ASKPASS_REQUIRE=force`, Socket/Named Pipe nur für den Nutzer, Einmal-Token. Host-Key-Dialog zeigt den Fingerprint, Vorgabe Ablehnen. FIDO-Hinweise (`SSH_ASKPASS_PROMPT=none`) nur als Meldung.

### 4. Schlüssel
- Auflisten, Fingerprint, Verschlüsselungsstatus, verwendende Hosts; Ed25519/ECDSA erzeugen und Passphrase ändern im Prozess mit der `ssh-key`-Crate, danach Kontrolllesen.
- RSA, FIDO und alte PEM-Formate über interaktives `ssh-keygen` im Terminal-Tab. Bewusst nicht über Askpass: Dort speichert ein abgebrochener Dialog den Schlüssel ohne Passphrase.
- Public Key auf Host übertragen (stdin an festes Skript, Schlüssel vorher geparst und neu serialisiert), Agent über `ssh-add`, Löschen mit Backup.

### 5. Sync

**Ablage:** Nutzer wählt Root (Vorgabe: persönlicher Space) und Ordner (`ssh-connect`). Jeder Rechner schreibt nur `devices/<geräte-id>.vault` mit seinem vollständigen Stand und liest alle anderen. So gibt es keine konkurrierenden Schreiber. Das ist nötig, weil Nextcloud `If-Match` laut Quellcode nicht atomar prüft, und passt auch für SFTP/SMB ohne ETag.

**Verschlüsselung:** zufälliger 256-Bit-Schlüssel, daraus per HKDF Datei-Schlüssel und Schlüssel-ID; XChaCha20-Poly1305; AAD = Format, Vault-ID, Schlüssel-ID, Gerät, Zähler. Export als Text mit Prüfsumme, QR-Code oder Datei. „Schlüssel wechseln“ für verlorene Rechner: neuer Schlüssel, alte Vaults löschen, Hinweis auf Tausch der SSH-Schlüssel.

**Merge-Regeln**
1. Je Pfad Versionsvektor und Hash, keine Uhrzeiten. Gleicher Inhalt: Vektoren vereinen, Zähler nicht erhöhen (sonst Ping-Pong).
2. Textdateien führen ihre letzten 20 Versionen im Vault mit; gemeinsamer Vorfahr ist die neueste Version, die beide Seiten enthalten. Ohne Vorfahr nur ergänzen, nie löschen.
3. 3-Wege-Merge: `config` je Host-Block, YAML je Schlüssel, andere Textdateien als Ganzes (sonst Konflikt). Ergebnis unabhängig von der Seite.
4. Private Schlüssel werden vollständig gesynct, aber nie inhaltlich gemischt; Schlüssel und `.pub` gelten als Einheit. Warnung bei Schlüsseln ohne Passphrase.
5. Löschmarker entsteht nur, wenn eine zuvor gesyncte, nicht ausgeschlossene Datei nachweislich fehlt. Ausgeschlossen, unlesbar, zu groß oder Symlink ist keine Löschung. Marker bleiben dauerhaft.
6. **Löschbremse:** Ist `~/.ssh` leer/nicht vorhanden oder verschwinden mehrere Dateien oder ein privater Schlüssel, hält der Sync an und fragt.
7. Konflikt friert den Pfad ein. Auswahl: lokal, remote, unter neuem Namen, nur dieser Rechner. Die Lösung dominiert alle beteiligten Versionen. Typischer Fall: jeder Rechner hat schon ein eigenes `id_ed25519`.
8. Fehlt die lokale Basis oder ist der eigene Vault in der Cloud neuer (Neuinstallation, Klon, Backup): neue Geräte-ID und wieder Vorschau wie beim ersten Abgleich.

**Anwenden:** Journal → Backup → Hash erneut prüfen → Schreibroutine aus `sc-sshdir` → Basis sichern → Upload. Eine Sperre für Editor, Schlüssel und Sync. Eingehende Config wird vorher auf unbekannte Optionen geprüft, da eine einzige falsche Zeile jeden ssh-Aufruf blockiert; für `UseKeychain` wird `IgnoreUnknown` angeboten.

**Pfadprüfung:** Teilpfade nur aus erlaubten Zeichen, keine Windows-Sondernamen, keine Kollision bei Groß-/Kleinschreibung.

**Nicht gesynct:** `known_hosts` (samt `known_hosts.old`; jeder Rechner bestätigt Host-Keys selbst), `authorized_keys` (zuschaltbar), `config.local`, `rc`, `environment`, `agent/`, Sockets, `*.old`, Temp-/Lock-Dateien, Symlinks, Dateien > 1 MB.

**Auslöser:** Dateiüberwachung (`notify`), Start, Abfrage alle 60 s, manuell. Lokale Änderungen gesammelt nach ca. 10 s, da OpenCloud jede Version aufhebt. Offline mit Backoff.

**Grenze des Schutzes:** Cloud-Anbieter und gestohlene Cloud-Zugänge sehen nur Geräteanzahl, Größe und Zeiten. Wer den Sync-Schlüssel hat, kann lesen und auch Config-Befehle wie `ProxyCommand` verteilen; neue Zeilen dieser Art meldet die App deutlich. Ohne System-Schlüsselbund kein Sync, mit klarer Meldung.

### 6. Änderungen im OpenCloud-Rust-Client (eigenes Repo)
Eine Options-Struktur mit den heutigen Werten als Vorgabe, damit sich dort nichts ändert:
- Gerätename (`oc-auth/src/nextcloud.rs:25,122`)
- OIDC-Client-ID (`oc-api/src/opencloud.rs:30`)
- Texte der Callback-Seiten (`oc-auth/src/callback.rs:157`)
- Login-URL an die UI geben, falls sich kein Browser öffnen lässt (`oc-auth/src/client.rs`, `nextcloud.rs:201`)

Eingebunden per `rev` statt Tag, weil ein `vX.Y.Z`-Tag dort den Release-Workflow auslöst. Zertifikate eigener CAs aktiviert die neue App selbst über das reqwest-Feature `rustls-tls-native-roots`.

**Als Vorlage portiert** (dort egui 0.32, hier 0.38): aus `crates/oc-app/src/` `gui/theme.rs`, `gui/backend.rs`, `gui/tray.rs`, `gui/autostart.rs`, `provider.rs`; `atomic_write` aus `oc-config/src/store.rs`; `packaging/` und Workflows.

## Phasen

Jede Phase endet lauffähig, mit Tests, CHANGELOG-Eintrag und lokalem Commit. Gepusht wird nur durch dich oder auf deine Ansage.

0. **Risiken klären:** `git init`, Workspace, CI auf drei Systemen mit der unveränderten Git-Abhängigkeit; Probe-Login samt Upload/Liste gegen echte Nextcloud und OpenCloud; Terminal-Prototyp mit AltGr-Test auf Windows und Linux
1. `sc-sshdir`
2. App-Gerüst, Hosts anlegen/bearbeiten/löschen
3. Terminal-Tabs und alle drei Startarten
4. Tunnel, Askpass, Tray
5. Schlüsselverwaltung
6. `sc-sync` gegen ein Verzeichnis als Storage
7. Änderungen aus 6. im OpenCloud-Client; Konten, Automatik, Konflikt-UI, Einrichtung weiterer Rechner
8. Pakete für alle Systeme, README

SFTP/SMB später als weitere `RemoteStorage`-Implementierung (`russh-sftp`, `smb2`).

**Von dir nötig:** OpenCloud-Client auf GitHub aktuell halten (bei privatem Repo Deploy-Key), ein GitHub-Repo für dieses Projekt, Logins und manuelle Tests auf Windows/macOS.

## Verifikation

- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`; Windows/macOS nur über CI, da hier kein `rustup` installiert ist.
- Parser: Property-Test „ungeändert = bytegleich“, Vergleich mit `ssh -G` an Beispieldateien.
- Tunnel/Askpass/Schlüsselübertragung: Integrationstests gegen `sshd` im Docker-Container (nur Linux), inkl. ProxyJump, belegtem Port, App-Absturz.
- Sync: Zufallssimulation mit 2–4 Geräten, Abbrüchen und Offline-Phasen. Geprüft wird: alle konvergieren, kein Inhalt geht ohne Backup verloren. Dazu ein Test je Merge-Regel.
- Alle Tests nutzen Temp-Verzeichnisse, nie das echte `~/.ssh`.
- Startarten: Unit-Tests für die erzeugten Befehlszeilen je Shell und Terminal.
- Manuell: vim, htop, tmux, deutsche Tastatur und die drei Startarten auf allen drei Systemen; zwei Rechner gegen beide Cloud-Dienste.
