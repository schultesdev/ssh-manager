# SSH-Connect Mobile: Android- und iOS-App mit Kotlin Multiplatform

## Context

Es soll eine Mobile-App für Android und iOS entstehen, die den Funktionsumfang von SSH-Connect
abbildet: Verbindungen verwalten, SSH-Sitzungen im Terminal als Hauptfläche, Tunnel mit
Neuaufbau, Schlüssel verwalten und den Ende-zu-Ende-verschlüsselten Sync über
Nextcloud/OpenCloud. Die App ist biometrisch gesichert; SSH-Schlüssel und Sync-Schlüssel
werden nur verschlüsselt gespeichert.

**Von dir entschieden**
- Rust-Kern über UniFFI: `russh` als SSH-Client, dazu Wiederverwendung von `sc-sshdir`
  (Config-Kern, Schlüssel) und `sc-sync` (Vault, Merge) — eine Implementierung für beide
  Plattformen, garantiert kompatibel zum Desktop-Sync. Klartext-Schlüssel liegen nur im
  Rust-Speicher (zeroize), nie im Kotlin-Heap.
- UI mit Compose Multiplatform, gemeinsam für Android und iOS (iOS-seitig seit CMP 1.8
  stabil). Plattform-Details über `expect/actual`.
- Eigenes Repository `ssh-manager-mobile`; die Desktop-Crates werden per `rev` gepinnt,
  genau wie hier die `oc-*`-Crates.

**Was auf dem Handy anders ist** (kein `~/.ssh`, kein System-OpenSSH, kein lokaler Prozess):
- Die App bringt ihren eigenen SSH-Client mit (`russh`). Die Startarten „lokale Shell im
  Tab“ und „externes Terminal“ entfallen — alle Sitzungen laufen in der App.
- Der SSH-Ordner ist ein eigener, verschlüsselt gespeicherter Bereich der App mit
  gleichem Aufbau wie `~/.ssh` (`config`, `ssh-connect.yaml`, `known_hosts`,
  `config.local`, Schlüssel). Derselbe Sync-Motor aus `sc-sync` läuft darauf; die App ist
  ein weiteres Gerät in demselben E2E-Sync.
- `ssh -G` gibt es nicht; die Vorschau rechnet der Config-Kern selbst (`sc-sshdir`).
- FIDO-Schlüssel (`sk-*`) später: USB/NFC-Integration ist eigener Aufwand. Import alter
  PEM/RSA-Formate über die `ssh-key`-Crate wie am Desktop.
- Hintergründe sind knapp: Android hält Tunnel über einen Vordergrunddienst am Leben,
  iOS beendet Sitzungen im Hintergrund (kurzes Übergangsfenster ausgenommen). Die
  Grenzen werden in der UI ehrlich benannt, nicht verschwiegen.

## Architektur

Neues Repo `ssh-manager-mobile` mit Cargo- und Gradle-Wurzel:

| Baustein | Aufgabe |
|---|---|
| `core/` (Rust, `sc-mobile-core`) | russh-Sitzungen, Tunnel, Terminal-Emulator (`alacritty_terminal::Term` ohne PTY), Container-Speicher, Config/Schlüssel/Sync via FFI; UniFFI-Schnittstelle |
| `core`-Abhängigkeiten | `sc-sshdir`, `sc-sync` per Git-`rev` aus diesem Repo (daraus transitiv `oc-storage`, `oc-auth`, `oc-api`), `russh`, `ssh-key`, `tokio` |
| `shared/` (Kotlin commonMain) | Domain-Modelle, ViewModels, App-Lock-Zustand, `expect` für Biometrie, Keystore, Kamera (QR-Scan), Teilen, Benachrichtigungen (Android 13+: `POST_NOTIFICATIONS`), Dateiauswahl |
| `composeApp/` | Compose-Multiplatform-UI: Verbindungen, Terminal, Tunnel, Schlüssel, Sync, Einstellungen |
| `androidApp/` | Launcher, BiometricPrompt + CryptoObject, Keystore, Vordergrunddienst, FLAG_SECURE |
| `iosApp/` | Launcher, LAContext + Keychain-ACL, NSFileProtection, App-Targets, Entitlements |

**Versionsvertrag:** Das Mobile-Repo pinnt `sc-sshdir`/`sc-sync` per `rev`; Pin-Punkte sind
die Release-Tags (`vX.Y.Z`) dieses Repos. Jede Änderung an Vault-Format oder
`ssh-connect.yaml` entsteht hier, wird hier getestet, und das Mobile-Repo zieht den neuen
Stand. Jeder Pin-Tag löst hier auch den Desktop-Release-Workflow aus (Pakete am
Release-Entwurf) — beabsichtigt, beim Pinnen mitbedacht. Der CI-Job des Mobile-Repos
checkt dieses Repo beim gepinnten Stand aus (das Repo ist öffentlich, kein Deploy-Key
nötig) und prüft die Kompatibilität: gleiche Eingaben müssen entschlüsselt identische
Vault-Inhalte ergeben (byteidentisch geht nicht, die Vault-Verschlüsselung zieht
zufällige Nonces). Benötigt die App kleine API-Erweiterungen (z. B. am Resolver;
`ConfigTree::load` nimmt SSH-Ordner und `HOME` bereits als Parameter), entstehen sie
hier zuerst.

**UniFFI-Schnittstelle:** prozedurale API (Sitzungen, Tunnel, Config, Schlüssel, Sync) mit
typisierten Fehlern, Callback-Schnittstellen für Ereignisse (Terminal-Daten, Rückfragen,
Tunnel-Status) und UniFFI-Futures für asynchrone Aufrufe. Grid-Diffs des Terminals als
binäre Zellenläufe, nicht als einzelne Objekte. Build: für Android `cargo-ndk` oder
Mozillas `rust-android-gradle` (aktiv gepflegt; Phase 1 evaluiert die Wahl), Xcode-Build-Phase
plus XCFramework für iOS (`aarch64-apple-ios`, Simulator). Phase 0 entscheidet zwischen
Standard-UniFFI (Kotlin für Android, Swift für iOS, `expect/actual` in `shared`) und dem
KMP-Bindungsgenerator `uniffi-kotlin-multiplatform-bindings` (commonMain direkt;
Generator und UniFFI-Version gemeinsam pinnen, der Generator folgt bestimmten
UniFFI-Ständen).

## Bausteine

### 1. App-Lock und Biometrie
- Die App startet gesperrt. Entsperren per Biometrie — Android `BIOMETRIC_STRONG` über
  `BiometricPrompt` mit `CryptoObject`, iOS Face ID/Touch ID über `LAContext` — mit
  Geräte-PIN als Fallback. Einstellung „nach X Minuten im Hintergrund sperren“, Vorgabe 0.
- Kryptografisch gebunden, nicht nur abfragend (OWASP MASTG): Android
  `setUserAuthenticationRequired(true)` auf dem Schlüssel, iOS `SecAccessControl` mit
  `biometryCurrentSet`. Neue Fingerabdrücke/Gesichter invalidieren den Schlüssel; die App
  merkt das und führt zur Neuanlage der Umschlag-Verschlüsselung (siehe Baustein 2).
  Android: `minSdk 30` (entschieden) — `BiometricPrompt` mit `CryptoObject` und
  Geräte-PIN-Fallback (`BIOMETRIC_STRONG | DEVICE_CREDENTIAL`) wird erst ab API 30
  unterstützt; darunter wäre ein zweigleisiger Fallback nötig.
- Android: `FLAG_SECURE` gegen Screenshots und Vorschaubilder. iOS erzwingt das nicht;
  die App sperrt aber ohnehin sofort im Hintergrund.
- Display wachhalten: Bei aktiver Verbindung bleibt das Display an, solange die App im
  Vordergrund ist — Android `FLAG_KEEP_SCREEN_ON` am Fenster, iOS `isIdleTimerDisabled`,
  jeweils über `expect/actual` in `shared`; beides ohne Sonderberechtigung und mit
  `FLAG_SECURE` vereinbar. Einstellung „Display wachhalten bei aktiver Verbindung“,
  Vorgabe an, mit Hinweis auf den Akkuverbrauch; je Sitzung im Terminal zuschaltbar.
  Android-Tunnel laufen im Vordergrunddienst und brauchen das Display nicht, auf iOS
  gilt die Einstellung auch für Tunnel, weil nur der Vordergrund sie am Leben hält.
  Endet die Verbindung oder verlässt die App den Vordergrund, sperrt das Gerät wieder
  wie gewohnt; der App-Lock greift davon unberührt.
- Beim Sperren: offene Sitzungen trennen, Klartext-Schlüssel im Rust-Kern nullen,
  Container-Arbeitsverzeichnis löschen. Optional „Bei jedem Schlüsselzugriff fragen“.

### 2. Sicherer Speicher
- Umschlag-Verschlüsselung: Jedes Geheimnis (Sync-Schlüssel, Cloud-Login, geöffnete
  Schlüssel) bekommt einen zufälligen DEK; die DEKs wickelt ein KEK aus dem Android
  Keystore (StrongBox, wo vorhanden) bzw. der iOS-Keychain (Secure Enclave, wo
  unterstützt), hinter der Biometrie-ACL aus Baustein 1.
- Ed25519 passt nicht in die Secure Enclave (nur P-256): Klartext-Schlüssel existieren
  nur im Rust-Speicher mit Zeroize. Signieren geschieht im Rust-Kern, damit keine
  Klartextkopie in den Kotlin-Heap (GC) gelangt.
- Container-Speicher: Der SSH-Ordner liegt als verschlüsselter Container
  (`store.scvault`: Index plus je Datei AEAD) im App-Speicher. Beim Entsperren wird er
  atomar in ein Arbeitsverzeichnis entpackt (0700, iOS `NSFileProtectionComplete`);
  beim Sperren und nach Änderungen zurückgeschrieben und gelöscht. Config-Editor,
  Schlüsselverwaltung und Sync-Motor arbeiten nur auf diesem Arbeitsverzeichnis —
  dieselbe Schreibroutine-Logik wie am Desktop.
- Mount schlägt fehl oder Container ist beschädigt ⇒ kein Abgleich, keine
  Löschmarker (Regel „unlesbar ist keine Löschung“ und die Löschbremse fangen es ab);
  dedizierter Test dafür. Zeigt der Container einen Bruch (MAC), hält die App an und
  warnt, statt halb zu starten.
- Keine Cloud-Backups: Android `allowBackup=false`, iOS `excludesFromBackup`.
  Export nur verschlüsselt (Passphrase) über die Teilen-Funktion, mit demselben
  Warnhinweis wie beim Sync-Schlüssel.
- Sync-Schlüssel und Cloud-Login liegen im KEK-Umschlag, nie im Container und nie in
  Klartext-Preferences. Logging wie am Desktop: keine Inhalte, nur Metadaten.

### 3. Verbindungen
- `sc-sshdir` per FFI: Formular (mehrere Aliase, `!`-Muster), Rohtext mit Diff-Vorschau
  vor jedem Speichern, unbekannte Optionen bleiben, Include-Auflösung, Sortierung,
  erste-Wert-gewinnt-Regeln — identisch zum Desktop.
- Vorschau statt `ssh -G`: der Resolver aus `sc-sshdir` (`ConfigTree::effective` wertet
  wie `readconf.c`; nicht auswertbare Bedingungen wie `Match exec` markiert er als
  `uncertain`). Seine Grenzen nennt die UI deutlich; `Match exec` läuft nicht und kann
  auf dem Handy auch nichts Sinnvolles bewirken.
- `config.local` nur für dieses Gerät, nie gesynct — wie am Desktop. Ordner/Dateien
  fehlend gilt als leer und entsteht erst beim Speichern.

### 4. Terminal (Hauptfläche)
- Rust: russh-Kanal → Byte-Strom → `alacritty_terminal::Term` (derselbe Emulator wie am
  Desktop, ohne PTY-Modul). Rendering in Compose als Zellen-Grid auf Canvas; je Frame
  nur der Diff (geänderte Zellen, Cursor, Scroll) über die FFI.
- Tastatur: zwei Eingangswege. Hardwaretastaturen liefern Compose-Key-Events → Rust
  (Zuordnung adaptiert aus `sc-term::keys`). Soft-Tastaturen liefern **keine** KeyEvents,
  sie übergeben Text über `InputConnection` (Android) bzw. `UITextInput` (iOS) — dafür
  liegt ein verstecktes Textfeld über dem Terminal, das IME-Text aufnimmt (Spike in
  Phase 0). Extra-Tastenreihe (Esc, Tab, Strg, Pfeile, Bild auf/ab), Pinch-Zoom auf
  Schriftgröße, Auswahl/Kopieren/Einfügen, Bracketed Paste, OSC 52 aus. Deutsche
  Belegung inkl. AltGr auf Hardwaretastaturen (Android, iPad) — Testmatrix wie am
  Desktop.
- Sitzungen als Tabs, Angebot zum Wiederverbinden, Benachrichtigung bei Abbruch
  (Android, ab 13 mit Laufzeit-Erlaubnis `POST_NOTIFICATIONS`). Absturz der App
  beendet die Sitzungen sauber (Rust-Kern räumt auf).

### 5. SSH-Sitzungen
- russh: KEX- und Cipher-Auswahl auf OpenSSH-Niveau prüfen (Curve25519, ChaCha20-Poly1305
  und AES-GCM; in Phase 0 per Test gegen OpenSSH festgehalten). Crypto-Backend `ring`
  vorsehen — für Cross-Compile nach iOS/Android pragmatischer als `aws-lc-rs`
  (braucht CMake je Target); in Phase 0 festnageln. Auth per Passwort oder Schlüssel
  aus dem Container; Signieren nur nach Freigabe (Baustein 2).
- Rückfragen der Gegenstelle als In-App-Dialoge (Passwort, Passphrase, FIDO-Hinweis)
  über Callback-Schnittstellen — statt Askpass-Helper am Desktop, aber dieselben Texte
  und dieselbe Vorgabe. Host-Key-Prüfung mit Fingerprint, Vorgabe Ablehnen;
  `known_hosts` im Container, nie gesynct.
- ProxyJump als Kettenverbindung über russh. Optionen, die der Resolver oder russh
  nicht beherrscht, werden vor dem Verbinden benannt; `ProxyCommand` auf dem Handy nicht
  ausführbar — die Warnung vor heiklen Zeilen greift hier besonders.

### 6. Tunnel
- Profile in `ssh-connect.yaml` wie am Desktop: Host, Liste lokal/remote/dynamisch,
  Autostart. Typisierte Felder, Bindung an 127.0.0.1, alles andere nur mit Bestätigung.
- Lokal: `direct-tcpip`; remote: `forwarded-tcpip`; dynamisch: SOCKS5-Schleife im
  Rust-Kern. Die Bindung an 127.0.0.1 ist geräteweit nutzbar (localhost wird von allen
  Apps des Geräts geteilt); ein geräteweiter Tunnel per Android-`VpnService` wäre
  späterer eigener Aufwand. Bereit-Meldung: gebundene Ports plus erster erfolgreicher
  Kanal statt `SC_READY`. Neuaufbau mit Backoff wie am Desktop; Auth-, Host-Key- und
  lokale Port-Fehler endgültig, belegte Remote-Ports begrenzt wiederholt.
- Android: Vordergrunddienst (Typ `dataSync`, Deklaration für Android 14+) mit
  Dauermeldung und Stop-Knopf. **Entschieden: `dataSync` mit seiner Grenze** — ab
  targetSdk 35 auf 6 h pro 24 h kumuliert gedeckelt (`onTimeout`, sonst
  `ForegroundServiceStartNotAllowedException`; Android 16/API 36 verschärft die
  Startregeln, Play verlangt targetSdk 36). Die App geht ehrlich damit um: `onTimeout`
  beendet den Dienst kontrolliert mit klarer Meldung, die UI kündigt die Grenze vorher
  an, und beim nächsten Öffnen im Vordergrund baut sie die Tunnel neu auf (der
  Vordergrund setzt den Timer zurück). `specialUse` für Dauer-Tunnel wäre die
  Alternative, ist aber nicht gewählt (Play-Console-Deklaration). iOS: Tunnel laufen
  nur, solange die App offen ist; beim Hintergrundwechsel kurzes Fenster, dann Ende —
  die UI sagt das vorher. Network Extension für dauerhafte iOS-Tunnel ist eigener
  Aufwand, später.

### 7. Schlüssel
- `sc-sshdir::keys` per FFI: Liste, Fingerabdruck, Verschlüsselungsstatus, verwendende
  Hosts; Ed25519/ECDSA erzeugen und Passphrase ändern — im Rust-Speicher, mit
  Kontrolllesen wie am Desktop. RSA und alte PEM-Formate beim Import prüfen.
  **RSA-Erzeugung ist entschieden:** Die App erzeugt RSA selbst — `rsa`-Feature der
  `ssh-key`-Crate aktivieren (im Workspace noch nicht aktiviert), im Rust-Kern erzeugen
  und gegen `sshd` im Docker auf OpenSSH-Kompatibilität testen. Am Desktop läuft sie
  vorerst weiter über interaktives `ssh-keygen` (auf dem Handy unmöglich).
- Public Key auf Host übertragen: exec-Kanal mit demselben festen Skript wie am
  Desktop; Schlüssel vorher parsen und neu serialisieren.
- Agent: kein `ssh-add` auf dem Handy. Der Rust-Kern ist der Agent: freigegebene
  Schlüssel liegen entsperrt im Speicher („in den Agent geladen“), optional mit
  Biometrie je Signatur. Agent-Weiterleitung in der Sitzung (auth-agent-Kanal) wird in
  Phase 5 geprüft; hält russh sie nicht her, wird sie später gebaut.
- Import/Export über die Dateiauswahl und Teilen-Funktion; Löschen mit Backup im
  Container, analog zum Desktop.

### 8. Sync
- `sc-sync` unverändert per FFI: Mobile ist ein weiteres Gerät
  (`devices/<geräte-id>.vault`), gleiche Merge-Regeln, Löschbremse, Konflikt-UI,
  Vorschau vor dem ersten Abgleich, Geräteübersicht, Schlüsselwechsel mit Hinweis auf
  getauschte SSH-Schlüssel. `authorized_keys` schließt die App dauerhaft vom Sync aus
  (Flag in `sc-sync`; die App ist ein reines Client-Gerät) — sonst entstünden
  Löschmarker, wenn ein Desktop die Datei mitsynct. Synchronisierte `sk-*`-FIDO-Schlüssel
  sind auf dem Handy unbenutzbar (kein USB/NFC); die UI warnt beim Verbinden mit
  solchen Hosts.
- Sync-Schlüssel eingeben als Text, Datei oder QR — neu: QR-Scannen mit der Kamera;
  QR-Anzeige bleibt. Prüsumme und Warnhinweise wie am Desktop.
- Cloud-Login: Login-URL-Hook aus `sc-app/src/cloud.rs` im Rust-Kern, Browser darüber
  per Custom Tabs (Android) bzw. ASWebAuthenticationSession (iOS); Tokens im
  KEK-Umschlag. Die `oc-*`-Crates laufen im Rust-Kern (reqwest/rustls) — identisches
  Verhalten wie am Desktop, keine zweite Implementierung.
- Auslöser: App-Start, Öffnen aus dem Hintergrund, manuell, Abfrage alle 60 s im
  Vordergrund. Geplante Hintergrundaufgaben laden höchstens Vault-Blobs herunter
  (verschlüsselt, ohne Schlüssel möglich) und mergen beim nächsten Entsperren.
- Warnungen vor heiklen oder unbekannten Zeilen anderer Geräte bleiben stehen, bis sie
  bestätigt oder behoben sind — wie am Desktop.

## Phasen

Jede Phase endet lauffähig, mit Tests, CHANGELOG-Eintrag und lokalem Commit. Gleiche
Regeln wie hier: Code englisch, UI und Doku deutsch, keine `unwrap`/`expect` bzw. `!!`,
Tests nie gegen echte Daten oder Konten. Grobe Ordnung bei einer Person Vollzeit:
Phasen 0–2 rund zwei Monate, 3–6 drei Monate, 7–8 ein Monat; die Spikes in Phase 0
können das verschieben.

0. **Risiken klären:** zuerst `alacritty_terminal` allein für beide Ziele `cargo check`en
   (`aarch64-linux-android`, `aarch64-apple-ios`, `default-features = false`) — das
   Hauptrisiko sind die unbedingten Unix-Abhängigkeiten (`piper`, `polling`, `rustix`),
   nicht terminfo (Fallback: `vte` plus portierte Grid-Logik); russh-Sitzung auf
   iOS-Simulator und Android-Gerät gegen echtes `sshd` (Docker), Crypto-Backend `ring`
   festnageln; UniFFI-Bindings, beide Generator-Varianten; Biometrie-PoCs (CryptoObject
   mit PIN-Fallback ab API 30 — minSdk 30 ist entschieden —, Keychain-ACL, Re-Enroll);
   Terminal-Spike in Compose (Ziel 60 FPS, FFI-Last) **plus Soft-Tastatur-Input**
   (verstecktes Textfeld, `InputConnection`/`UITextInput`); `dataSync`-Verhalten an der
   6-h-Grenze testen (`onTimeout` auf targetSdk 35/36); `oc-*`/reqwest/tokio für iOS;
   Container-Mount gegen die Engine inklusive Löschbremse; CI-Matrix (Linux + macOS,
   Android-Emulator, iOS-Simulator).
1. Gerüst: Gradle-KMP-Projekt, Rust-Build integriert (Android: Wahl zwischen `cargo-ndk`
   und Mozillas `rust-android-gradle` nach Evaluierung; Xcode-Phase), Compose-Gerüst mit
   Navigation, App-Lock, Container-Speicher, erste FFI-Anbindung (Verbindungen
   schreibgeschützt anzeigen).
2. Verbindungen: Formular, Rohtext, Diff-Vorschau, `config.local`, Resolver-Grenzen.
3. Terminal und Sitzungen: russh-Client, Auth-Dialoge, Host-Key-Prüfung, Extra-Tasten,
   Auswahl, Zoom, Tab-Verwaltung, Wiederverbinden, Display wachhalten, Soft-Tastatur-
   Input. Schlüssel-Auth gehört hier schon dazu: entsperren und signieren via FFI
   (Bausteine 2 und 7) — die Verwaltungs-UI folgt erst in Phase 5.
4. Tunnel: alle drei Arten, Neuaufbau, Android-Vordergrunddienst (`dataSync`) mit
   kontrolliertem `onTimeout` an der 6-h-Grenze, ehrlicher UI und Neuaufbau im
   Vordergrund, Benachrichtigungen, iOS-Grenzen in der UI, dort gilt das
   Display-Wachhalten auch für Tunnel.
5. Schlüssel: erzeugen, Passphrase ändern, übertragen, In-Memory-Agent mit
   Signaturdialog, Import/Export; Bewertung Agent-Weiterleitung (russh Issue #774 zeigt,
   dass auth-agent-Antworten dort nicht kanalgerecht beantwortet werden); RSA-Erzeugung
   mit dem `rsa`-Feature der `ssh-key`-Crate (Baustein 7), gegen `sshd` getestet.
6. Sync: Konto, QR-Scan, Vorschau, Konflikt-UI, Geräte, Schlüsselwechsel;
   Kompatibilitätstests gegen den gepinnten Desktop-Stand.
7. Pakete: AAB und Play-Build, F-Droid-Rezept, TestFlight; Onboarding,
   Datenschutzerklärung, Metadaten, Export-Compliance: **entschieden
   `ITSAppUsesNonExemptEncryption=true`** (gebündeltes russh/ring, SSH sichert
   Vertraulichkeit — nicht exempt); App-Store-Connect-Fragen beantworten,
   Compliance-Unterlagen einplanen und mit Apples aktueller Anleitung gegenprüfen.
8. Härten: OWASP-MASVS-Check, Security-Review mit fremden Augen, Update-Pfad für das
   FFI-Pinning, Release-Ablauf.

## Verifikation

- Rust: `cargo fmt`/`clippy`/`test` für den Kern plus `cargo check` für
  `aarch64-linux-android`, `aarch64-apple-ios` und den iOS-Simulator.
- Kotlin: detekt/ktlint, Unit-Tests in commonMain; Instrumentierungstests auf dem
  Android-Emulator und dem iOS-Simulator in der CI.
- Vault-Kompatibilität: CI checkt dieses Repo beim gepinnten Rev aus (öffentlich, kein
  Deploy-Key nötig); gleiche Eingaben müssen **entschlüsselt identische** Vault-Inhalte
  ergeben — byteidentisch geht nicht, die Vault-Verschlüsselung zieht zufällige Nonces
  (`crates/sc-sync/src/vault.rs`), also Snapshots nach dem Entschlüsseln vergleichen
  oder einen deterministischen RNG injizieren. Die Test-Suiten von `sc-sshdir` und
  `sc-sync` laufen gegen den mobilen Kern.
- russh gegen `sshd` im Docker (OpenSSH 10.x): KEX, Auth per Passwort und Schlüssel,
  Host-Key-Wechsel, ProxyJump, alle drei Weiterleitungen, Agent-Signatur, Key-Deploy.
- Terminal: aufgezeichnete Byte-Ströme laufen gegen Grid-Referenzbilder — dieselben
  Aufnahmen prüfen `sc-term` am Desktop und den mobilen Kern.
- Container: abgebrochener Mount, halber Container, Re-Enroll während der Laufzeit ⇒
  kein Datenverlust, keine Löschmarker, klare Meldung.
- Biometrie manuell: Re-Enroll, Geräte-PIN-Fallback, StrongBox und Nicht-StrongBox,
  Face ID/Touch ID und Nur-PIN-Geräte.
- Display wachhalten: das Gerät sperrt nicht, solange eine Sitzung im Vordergrund
  läuft — auch nach Minuten ohne Eingabe; nach dem Verlassen der App sperrt es normal.
  Die Einstellung „aus“ beendet das Wachhalten, ohne die Sitzung zu berühren.
- Android-Tunnel im Hintergrund: der `dataSync`-Dienst endet an der 6-h/24-h-Grenze
  kontrolliert mit `onTimeout` und klarer Meldung; die UI kündigt die Grenze vorher an,
  der Neuaufbau erfolgt im Vordergrund (setzt den Timer zurück). Auf targetSdk 35 und
  36 testen.
- Manuell: deutsche Hardwaretastatur (AltGr), vim/htop/tmux auf beiden Plattformen,
  Handy plus Desktop gegen dieselben Nextcloud- und OpenCloud-Konten.

## Von dir nötig

- Apple-Developer- und Google-Play-Konto; ein iPhone mit Face ID und ein Android-Gerät
  mit StrongBox (z. B. Pixel) für die manuellen Tests.
- Entscheidungen zu App-Name, Bundle-IDs, Icons und Store-Texten; TestFlight-Tester.
- Dieses Repo per Tag veröffentlichen, wenn der Mobile-Stand pinnt; Desktop-Änderungen
  (kleine API-Erweiterungen) hier zuerst entwickeln und testen.
