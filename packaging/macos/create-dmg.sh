#!/bin/bash
# Erzeugt das macOS-DMG mit Installationslayout: App links, Verknüpfung auf
# den Programme-Ordner rechts, dazwischen die Pfeil-Grafik aus
# dmg-background.png. Fenstergröße, Symbolgröße und -positionen werden über
# den Finder in das Image geschrieben.
#
# Aufruf: create-dmg.sh <pfad/zu/SSH-Connect.app> <ausgabe.dmg>
set -euo pipefail

APP="${1:?Aufruf: create-dmg.sh <app> <ausgabe.dmg>}"
OUT="${2:?Aufruf: create-dmg.sh <app> <ausgabe.dmg>}"
VOLNAME="SSH-Connect"
APP_NAME="$(basename "$APP")"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MOUNT="/Volumes/$VOLNAME"

WORK="$(mktemp -d)"
STAGING="$WORK/root"
cleanup() {
    hdiutil detach "$MOUNT" -quiet -force 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

# Inhalt: App, Verknüpfung auf den Programme-Ordner, versteckte Hintergrundgrafik.
mkdir "$STAGING"
cp -R "$APP" "$STAGING/$APP_NAME"
ln -s /Applications "$STAGING/Applications"
mkdir "$STAGING/.background"
cp "$SCRIPT_DIR/dmg-background.png" "$SCRIPT_DIR/dmg-background@2x.png" \
    "$STAGING/.background/"

hdiutil create -volname "$VOLNAME" -srcfolder "$STAGING" -ov -format UDRW \
    "$WORK/rw.dmg"
hdiutil attach "$WORK/rw.dmg" -mountpoint "$MOUNT" -quiet

# Finder-Layout setzen. Positionen sind Symbolmittelpunkte in Punkten,
# Fensterinhalt 640x400 plus Titelleiste, Symbolgröße 128.
osascript - "$VOLNAME" "$APP_NAME" <<'EOF'
on run argv
    set volName to item 1 of argv
    set appName to item 2 of argv
    tell application "Finder"
        delay 2
        tell disk volName
            open
            set current view of container window to icon view
            set toolbar visible of container window to false
            set statusbar visible of container window to false
            set bounds of container window to {100, 100, 740, 528}
            set opts to the icon view options of container window
            tell opts
                set icon size to 128
                set arrangement to not arranged
                set background picture to POSIX file ("/Volumes/" & volName & "/.background/dmg-background.png")
            end tell
            delay 1
            set position of item appName of container window to {160, 195}
            set position of item "Applications" of container window to {480, 195}
            delay 1
            close
            open
            update without registering applications
            delay 1
        end tell
    end tell
end run
EOF

hdiutil detach "$MOUNT" -quiet
# Finder hält das Volume gelegentlich noch kurz offen.
for _ in 1 2 3 4 5; do
    if ! hdiutil info | grep -q "$MOUNT"; then break; fi
    sleep 1
    hdiutil detach "$MOUNT" -quiet 2>/dev/null || true
done

hdiutil convert "$WORK/rw.dmg" -format UDZO -o "$OUT"
