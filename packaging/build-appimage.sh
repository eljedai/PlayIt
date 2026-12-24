#!/usr/bin/env bash
# Build a self-contained PlayIt AppImage (libmpv + ffmpeg bundled).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/crates/playit/Cargo.toml" | head -n1)"
ARCH_NAME="x86_64"
OUT_DIR="$ROOT/dist"
OUT_FILE="$OUT_DIR/PlayIt-${VERSION}-${ARCH_NAME}.AppImage"
TOOLS_DIR="${PLAYIT_APPIMAGE_TOOLS:-${TMPDIR:-/tmp}/playit-appimage-tools}"
FFMPEG_BIN="${FFMPEG_BIN:-$(command -v ffmpeg || true)}"

if [[ -z "$FFMPEG_BIN" || ! -x "$FFMPEG_BIN" ]]; then
  echo "error: no se encontró ffmpeg; instálalo antes de empaquetar" >&2
  exit 1
fi

mkdir -p "$TOOLS_DIR"
APPIMAGETOOL="$TOOLS_DIR/appimagetool-x86_64.AppImage"
LINUXDEPLOY="$TOOLS_DIR/linuxdeploy-x86_64.AppImage"

if [[ ! -x "$APPIMAGETOOL" ]]; then
  echo "Descargando appimagetool..."
  curl -fL --retry 3 \
    "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage" \
    -o "$APPIMAGETOOL"
  chmod +x "$APPIMAGETOOL"
fi
if [[ ! -x "$LINUXDEPLOY" ]]; then
  echo "Descargando linuxdeploy..."
  curl -fL --retry 3 \
    "https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage" \
    -o "$LINUXDEPLOY"
  chmod +x "$LINUXDEPLOY"
fi

echo "Compilando PlayIt ${VERSION}..."
cargo build --release -p playit --manifest-path "$ROOT/Cargo.toml"

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/playit-appimage.XXXXXX")"
trap 'rm -rf "$WORK_DIR"' EXIT
APPDIR="$WORK_DIR/AppDir"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/doc/playit"

cp "$ROOT/target/release/playit" "$APPDIR/usr/bin/playit"
strip --strip-unneeded "$APPDIR/usr/bin/playit"
cp "$FFMPEG_BIN" "$APPDIR/usr/bin/ffmpeg"
strip --strip-unneeded "$APPDIR/usr/bin/ffmpeg" 2>/dev/null || true
cp "$ROOT/LICENSE" "$APPDIR/usr/share/doc/playit/LICENSE"

echo "Reuniendo dependencias con linuxdeploy..."
APPIMAGE_EXTRACT_AND_RUN=1 "$LINUXDEPLOY" \
  --appdir "$APPDIR" \
  --executable "$APPDIR/usr/bin/playit" \
  --executable "$APPDIR/usr/bin/ffmpeg" \
  --desktop-file "$ROOT/packaging/playit.desktop" \
  --icon-file "$ROOT/packaging/playit.png" \
  --custom-apprun "$ROOT/packaging/AppRun"

test -f "$APPDIR/usr/lib/libmpv.so.2"
test -x "$APPDIR/usr/bin/ffmpeg"
LD_LIBRARY_PATH="$APPDIR/usr/lib" "$APPDIR/usr/bin/ffmpeg" -version >/dev/null 2>&1

mkdir -p "$OUT_DIR"
echo "Generando AppImage..."
APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$ARCH_NAME" "$APPIMAGETOOL" --no-appstream "$APPDIR" "$OUT_FILE"

echo "Listo: $OUT_FILE ($(du -h "$OUT_FILE" | cut -f1))"
