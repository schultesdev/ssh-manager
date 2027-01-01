# Changelog

Format nach [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
Versionierung nach [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Phase 0: Workspace, CI für Linux/Windows/macOS, Anbindung der
  Storage-Crates des OpenCloud-Clients.
- Phase 0: `cloud_probe` prüft einen echten Nextcloud-/OpenCloud-Server auf
  alles, worauf der Sync baut.
- Phase 1: `sc-sshdir` — verlustfreier `ssh_config`-Editor mit Auflösung von
  `Include`/`Host`, sichere Schreibroutine mit Backups und Rechten,
  Schlüsselverwaltung, `ssh-connect.yaml`.
- Phase 3: `sc-term` — Terminal-Widget für egui.
- Phase 4: `sc-ssh` und `sc-helper` — Startarten, Tunnel mit Neuaufbau,
  Askpass-Kanal, Agent, Übertragen von Public Keys.
- Phase 2: `sc-app` — Fenster, Navigation, Einstellungen je Rechner; `--sandbox`
  startet die App auf einem eigenen Ordner statt `~/.ssh`.
- Phase 2–5: Oberfläche für Verbindungen (Formular, Rohtext, Vorschau vor dem
  Speichern), Terminal-Tabs mit drei Startarten, Tunnel, Schlüssel, Rückfragen
  von ssh, Tray und Einstellungen.
- Phase 6: `sc-sync` — verschlüsselte Vaults je Gerät, Merge mit
  Versionsvektoren, Löschbremse, Konflikte, automatischer Abgleich.
- Phase 7: Sync-Ansicht — Einrichtung mit Nextcloud/OpenCloud, Sync-Schlüssel
  als Text, QR-Code oder Datei, Vorschau vor dem ersten Abgleich, Konflikte,
  gehaltene Löschungen, Geräte, Schlüsselwechsel.
- Phase 8: Pakete für Linux (deb, rpm, tar.gz), macOS (dmg) und Windows
  (Installer, portabel) als Release-Workflow; README.
- macOS: Das DMG zeigt jetzt neben der App eine Verknüpfung auf den
  Programme-Ordner, dazwischen eine Pfeil-Grafik („zum Installieren ziehen“);
  Fenstergröße und Symbolpositionen sind im Image hinterlegt
  (`packaging/macos/create-dmg.sh`).
- Sync: Hinweise auf heikle oder unbekannte Zeilen von anderen Rechnern bleiben
  stehen, bis sie bestätigt oder behoben sind, auch wenn der Upload scheitert
  oder der Sync währenddessen neu startet.
- Doku: Plan für eine Android- und iOS-App mit Kotlin Multiplatform, Rust-Kern
  via UniFFI, biometrischem App-Lock, verschlüsseltem Schlüsselspeicher und
  Display-Wachhalten bei aktiver Verbindung
  ([docs/PLAN-MOBILE.md](docs/PLAN-MOBILE.md)).
- Schlüssel: RSA-Schlüssel lassen sich jetzt auch im Prozess erzeugen
  (`KeyKind::Rsa { bits }` in `sc-sshdir::keys`, `rsa`-Feature der `ssh-key`-Crate);
  `ssh-keygen` liest die erzeugten Schlüssel, und von `ssh-keygen` erzeugte
  RSA-Schlüssel lassen sich im Prozess umverschlüsseln. Grundlage für die
  Mobile-App ohne interaktives `ssh-keygen`; die Desktop-Oberfläche bleibt
  vorerst beim interaktiven `ssh-keygen`.

### Changed

- Doku: Der Mobile-Plan ([docs/PLAN-MOBILE.md](docs/PLAN-MOBILE.md)) ist nach einem
  Review präzisiert: Android-Vordergrunddienst-Typ als Phase-0-Entscheidung
  (`dataSync` ist ab targetSdk 35 auf 6 h/24 h gedeckelt), Soft-Tastatur-Input über
  ein verstecktes Textfeld, minSdk 30 für den biometrischen PIN-Fallback,
  Schlüssel-Signieren bereits in Phase 3, Vault-Vergleich entschlüsselt statt
  byteidentisch, `authorized_keys` auf Mobile dauerhaft vom Sync ausgeschlossen,
  russh mit `ring`-Backend, RSA-Erzeugung und Export-Compliance als offene
  Entscheidungen.
- Doku: Die vier offenen Entscheidungen des Mobile-Plans sind getroffen: minSdk 30,
  Android-Tunnel über `dataSync` mit der 6-h/24-h-Grenze (`onTimeout`, Neuaufbau im
  Vordergrund statt `specialUse`), RSA-Erzeugung auf Mobile über das `rsa`-Feature der
  `ssh-key`-Crate, Export-Compliance mit `ITSAppUsesNonExemptEncryption=true`. Beide
  GitHub-Repos sind öffentlich, kein Deploy-Key nötig.
- Oberfläche: Die Terminals sind die Hauptfläche. Links öffnet eine Icon-Leiste
  die Liste der Verbindungen oder der Tunnel und schließt sie wieder;
  Schlüssel, Sync und Einstellungen liegen im Menü darunter. Fehlgeschlagene
  Tunnel und offene Fragen des Syncs sind an den Icons zu sehen.
- Verbindungen: Ein Klick markiert nur noch, ein Doppelklick verbindet. Das
  Formular öffnet sich über „Bearbeiten“ als Dialog und schließt sich nach dem
  Speichern. Startart, Duplizieren, Tunnel anlegen, `ssh -G` und Löschen stehen
  im Menü der Zeile, auch per Rechtsklick.

### Fixed

- Terminal: Ein Klick ins Terminal gibt ihm den Tastaturfokus. Ein Dialog über
  einem Terminal, etwa die Frage nach dem Passwort, behält den Fokus in seinem
  Eingabefeld.
- Verbindungen: Die Kopie eines Eintrags aus `config.local` wird für
  `config.local` vorgeschlagen, nicht für die synchronisierte Datei.
- Sync: Was ein anderer Rechner während eines laufenden Abgleichs hochlädt,
  wird beim nächsten Abfragen erkannt und nicht erst beim vollen Abgleich.
- Sync: Der vorgeschlagene Name des Rechners ist kurz genug für die
  Einrichtung, auch bei sehr langem Hostnamen (macOS), und endet nicht mehr
  auf `.local`.
- Windows: Der exportierte Sync-Schlüssel ist nur für den eigenen Benutzer
  lesbar; `wt.exe` wird gefunden; kurz gesperrte Dateien werden erneut
  geschrieben.
