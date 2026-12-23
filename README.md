# SSH-Connect

SSH-Verbindungen, Schlüssel und Tunnel verwalten, unter Linux, macOS und Windows.
SSH-Connect arbeitet direkt mit `~/.ssh`: Was du hier einträgst, gilt auch für `ssh`
auf der Kommandozeile, und umgekehrt.

- **Verbindungen** in `~/.ssh/config` anlegen, bearbeiten und löschen. Kommentare,
  Reihenfolge und unbekannte Optionen bleiben erhalten; vor dem Speichern siehst du die Änderung.
- **Terminals** als Tabs in der App, wahlweise über deine lokale Shell oder im
  Terminalprogramm deiner Wahl.
- **Tunnel** (lokal, remote, SOCKS) mit automatischem Neuaufbau.
- **Schlüssel** erzeugen, Passphrase ändern, auf Server übertragen, in den Agent laden.
- **Sync** des Ordners `~/.ssh` über Nextcloud oder OpenCloud, Ende-zu-Ende-verschlüsselt.

## Installation

Fertige Pakete hängen an den [Releases](https://github.com/schultesdev/ssh-manager/releases):
`.deb`, `.rpm` und `.tar.gz` für Linux, `.dmg` für macOS, Installer und portables Archiv
für Windows. Der OpenSSH-Client muss installiert sein; unter Windows ist er ein optionales
Feature („OpenSSH-Client“).

Aus dem Quelltext:

```sh
cargo build --release -p sc-app -p sc-helper
./target/release/ssh-connect
```

`ssh-connect` und `ssh-connect-helper` müssen im selben Ordner liegen. Unter Linux werden zum
Bauen die Entwicklungspakete von D-Bus und Fontconfig benötigt. Zum Ausprobieren ohne
Zugriff auf das eigene `~/.ssh`: `ssh-connect --sandbox /tmp/versuch`.

## Sync

Der erste Rechner erzeugt einen Sync-Schlüssel. Auf jedem weiteren Rechner gibst du ihn
einmal ein, als Text oder Datei. Er liegt im Schlüsselbund des Systems und wird nie
hochgeladen. **Bewahre eine Kopie sicher auf:** Ohne ihn sind die Daten in der Cloud nicht
lesbar, und wer ihn hat, kann deine privaten Schlüssel lesen.

Der Cloud-Anbieter sieht nur, wie viele Rechner teilnehmen, wie groß die Daten sind und
wann sie sich ändern. Nicht abgeglichen werden `known_hosts`, `config.local` (Verbindungen
nur für diesen Rechner), Sockets, symbolische Links und Dateien über 1 MB;
`authorized_keys` nur, wenn du es einschaltest. Ändern zwei Rechner dieselbe Verbindung
unterschiedlich, fragt SSH-Connect nach. Vor jedem Überschreiben entsteht ein Backup,
das 30 Tage aufbewahrt wird.

## Entwicklung

Aufbau und Regeln stehen in [CLAUDE.md](CLAUDE.md) und [docs/PLAN.md](docs/PLAN.md),
Änderungen in [CHANGELOG.md](CHANGELOG.md).

## Lizenz

Apache-2.0, siehe [LICENSE](LICENSE).
