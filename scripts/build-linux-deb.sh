#!/bin/sh
# Modified Oink, 2026-12-20. Package an existing custom-protocol release on Ubuntu.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
VERSION=${VERSION:-0.3.7-1~wayland1}
OUT=${OUT:-"$ROOT/dist/oink_${VERSION}_amd64.deb"}
test "$(dpkg --print-architecture)" = amd64
BIN=${BIN:-"${CARGO_TARGET_DIR:-$ROOT/target}/release/oink"}
test -x "$BIN"
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/oink-deb.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT
chmod 755 "$STAGE"
RES="$STAGE/usr/lib/Oink"
DOC="$STAGE/usr/share/doc/oink"
mkdir -p "$RES" "$DOC" "$STAGE/DEBIAN" "$STAGE/usr/share/applications"
install -Dm755 "$BIN" "$STAGE/usr/bin/oink"
ln -s Oink "$STAGE/usr/lib/oink"
ln -s Oink "$STAGE/usr/lib/oink-ui"
cp LICENSE LICENSE-ADDITIONAL-TERMS.md NOTICE THIRD_PARTY_LICENSES.md third-party-licenses.json "$RES/"
cp -R licenses "$RES/"
cp LICENSE "$DOC/copyright"
cp docs/LINUX-WAYLAND.zh-CN.md NOTICE LICENSE-ADDITIONAL-TERMS.md "$DOC/"
for size in 32 128 256; do
    icon=${size}x${size}
    if [ "$size" = 256 ]; then icon=128x128@2x; fi
    install -Dm644 "apps/oink/src-tauri/icons/$icon.png" "$STAGE/usr/share/icons/hicolor/${size}x${size}/apps/oink.png"
done
cargo metadata --locked --offline --format-version 1 --filter-platform x86_64-unknown-linux-gnu > "$STAGE/metadata.json"
python3 - "$STAGE/metadata.json" "$RES/licenses/linux" <<'PY'
import json, pathlib, shutil, sys
out = pathlib.Path(sys.argv[2]); out.mkdir()
with (out / 'inventory.txt').open('w') as inventory:
    for pkg in json.loads(pathlib.Path(sys.argv[1]).read_text())['packages']:
        if not pkg.get('source'): continue
        name = pkg['name'] + '-' + pkg['version']
        print(name, pkg.get('license'), pkg.get('repository'), file=inventory)
        root = pathlib.Path(pkg['manifest_path']).parent
        for f in root.iterdir():
            if f.name.upper().startswith(('LICENSE','LICENCE','COPYING','NOTICE','COPYRIGHT')) and f.is_file():
                (out/name).mkdir(exist_ok=True)
                shutil.copyfile(f, out/name/f.name)
PY
rm "$STAGE/metadata.json"
cat > "$STAGE/usr/share/applications/oink.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Oink (Linux Wayland preview)
Name[zh_CN]=Oink（Linux Wayland 修改预览版）
Comment=Oink Is Not only a KVM
Exec=/usr/bin/oink
Icon=oink
Terminal=false
Categories=Utility;Network;
StartupNotify=true
EOF
cat > "$STAGE/DEBIAN/control" <<EOF
Package: oink
Version: $VERSION
Section: net
Priority: optional
Architecture: amd64
Maintainer: Local Linux build <oink@localhost.invalid>
Depends: libgtk-3-0t64, libwebkit2gtk-4.1-0, libayatana-appindicator3-1, libdbus-1-3, libei1, libxkbcommon0, libpipewire-0.3-0t64, pipewire-bin, libsoup-3.0-0, libssl3t64, libglib2.0-0t64, libpango-1.0-0, libpangocairo-1.0-0, libcairo2, libgdk-pixbuf-2.0-0, libjavascriptcoregtk-4.1-0, libc6, libgcc-s1, xdg-desktop-portal-gnome, xdg-utils
Recommends: xwayland
Description: Modified Oink Linux Wayland preview
 Oink shares keyboard, pointer and clipboard between paired devices.
 This unofficial build targets GNOME on Ubuntu 26.04.
EOF
mkdir -p "$(dirname -- "$OUT")"
dpkg-deb --build --root-owner-group "$STAGE" "$OUT"
sha256sum "$OUT"
