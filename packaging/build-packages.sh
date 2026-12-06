#!/usr/bin/env bash
# Outcast — a Miracast sender for Linux.
# A project by Paolo Ciccone, written with Craft Anything.
# Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).
#
# Builds the release binary and packs it as a Debian package and an AppImage
# (x86-64). Results go to target/packages/.
#
#   packaging/build-packages.sh            both packages
#   packaging/build-packages.sh deb        only the Debian package
#   packaging/build-packages.sh appimage   only the AppImage (downloads the
#                                          pinned, checksum-verified appimagetool)
set -euo pipefail
WHAT=${1:-all}

cd "$(dirname "$0")/.."
ROOT=$PWD
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
OUT=$ROOT/target/packages
WORK=$ROOT/target/packaging
rm -rf "$WORK" && mkdir -p "$WORK" "$OUT"

cargo build --release --locked
BIN=$ROOT/target/release/outcast
strip "$BIN" 2>/dev/null || true

# ---- Debian package ----------------------------------------------------------
if [ "$WHAT" = all ] || [ "$WHAT" = deb ]; then
DEB=$WORK/deb
install -Dm755 "$BIN" "$DEB/usr/bin/outcast"
install -Dm644 packaging/outcast.desktop "$DEB/usr/share/applications/outcast.desktop"
for s in 48 64 128 256; do
    install -Dm644 "packaging/outcast-$s.png" "$DEB/usr/share/icons/hicolor/${s}x${s}/apps/outcast.png"
done
install -Dm644 LICENSE "$DEB/usr/share/doc/outcast/copyright"
install -Dm644 README.md "$DEB/usr/share/doc/outcast/README.md"
SIZE=$(du -sk "$DEB/usr" | cut -f1)
mkdir -p "$DEB/DEBIAN"
cat > "$DEB/DEBIAN/control" <<CTRL
Package: outcast
Version: $VERSION
Section: video
Priority: optional
Architecture: amd64
Installed-Size: $SIZE
Depends: libc6 (>= 2.39), ffmpeg, x11-xserver-utils
Recommends: libgl1, libegl1, libxkbcommon-x11-0, libxcursor1, libxrandr2, libxi6, pulseaudio-utils | pipewire-pulse, policykit-1 | pkexec
Suggests: dkms, wf-recorder, gstreamer1.0-pipewire
Maintainer: Paolo Ciccone <229319292+porpho@users.noreply.github.com>
Homepage: https://github.com/porpho/outcast
Description: cast your Linux desktop to Miracast displays
 Outcast finds Miracast receivers (wireless display adapters, smart TVs,
 Windows PCs set up to receive) and casts your screen to them, either as a
 copy of an existing screen or as an extra screen that extends the desktop.
 Video is H.264 up to 4K, with optional AAC sound.
CTRL
DEBFILE=$OUT/outcast_${VERSION}_amd64.deb
dpkg-deb --root-owner-group -Zxz --build "$DEB" "$DEBFILE" >/dev/null
echo "Debian package: $DEBFILE"
fi

# ---- AppImage ----------------------------------------------------------------
if [ "$WHAT" = all ] || [ "$WHAT" = appimage ]; then
APPIMAGETOOL_VERSION=1.9.1
APPIMAGETOOL_SHA256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
TOOL=${APPIMAGETOOL:-$ROOT/target/tools/appimagetool-$APPIMAGETOOL_VERSION-x86_64.AppImage}
if [ ! -x "$TOOL" ]; then
    mkdir -p "$(dirname "$TOOL")"
    curl -sSLf -o "$TOOL.part" \
        "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-x86_64.AppImage"
    echo "$APPIMAGETOOL_SHA256  $TOOL.part" | sha256sum -c --quiet -
    chmod +x "$TOOL.part" && mv "$TOOL.part" "$TOOL"
fi
APP=$WORK/Outcast.AppDir
install -Dm755 "$BIN" "$APP/usr/bin/outcast"
install -Dm644 packaging/outcast.desktop "$APP/usr/share/applications/outcast.desktop"
install -Dm644 packaging/outcast-256.png "$APP/usr/share/icons/hicolor/256x256/apps/outcast.png"
install -Dm644 LICENSE "$APP/usr/share/doc/outcast/LICENSE"
cp packaging/outcast.desktop "$APP/outcast.desktop"
cp packaging/outcast-256.png "$APP/outcast.png"
ln -s outcast.png "$APP/.DirIcon"
cat > "$APP/AppRun" <<'RUN'
#!/bin/sh
HERE=$(dirname "$(readlink -f "$0")")
exec "$HERE/usr/bin/outcast" "$@"
RUN
chmod +x "$APP/AppRun"
IMG=$OUT/Outcast-$VERSION-x86_64.AppImage
ARCH=x86_64 "$TOOL" --appimage-extract-and-run --no-appstream "$APP" "$IMG" >/dev/null 2>"$WORK/appimagetool.log" \
    || { cat "$WORK/appimagetool.log"; exit 1; }
echo "AppImage: $IMG"
fi

(cd "$OUT" && sha256sum ./*.deb ./*.AppImage 2>/dev/null | sed 's#  \./#  #' > SHA256SUMS) || true
