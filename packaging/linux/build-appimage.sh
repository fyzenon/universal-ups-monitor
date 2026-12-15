#!/usr/bin/env bash
set -euo pipefail

# AppImages are extracted and run, so FUSE is not required.
export APPIMAGE_EXTRACT_AND_RUN="${APPIMAGE_EXTRACT_AND_RUN:-1}"

ROOT="$(cd -- "$(dirname -- "$0")/../.." && pwd)"
APPDIR="$ROOT/target/appimage/ups-monitor.AppDir"
OUTDIR="$ROOT/release/linux"
OUT="$OUTDIR/ups-monitor-x86_64.AppImage"
BIN="$ROOT/target/release/ups-monitor"

if [[ "$(uname -s)" != "Linux" ]]; then
    echo "This script must run on Linux. Current system: $(uname -s)" >&2
    exit 1
fi

if [[ "$(uname -m)" != "x86_64" ]]; then
    echo "This script builds the x86_64 AppImage. Current machine: $(uname -m)" >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo was not found. Install Rust and add its bin folder to PATH." >&2
    exit 1
fi

print_tool_help() {
    cat >&2 <<'EOF'
The AppImage tools were not found.

Download the continuous AppImages:

  mkdir -p tools
  curl -fL -o tools/linuxdeploy-x86_64.AppImage \
    https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
  curl -fL -o tools/appimagetool-x86_64.AppImage \
    https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x tools/*.AppImage

Then run:

  LINUXDEPLOY="$PWD/tools/linuxdeploy-x86_64.AppImage" \
  APPIMAGETOOL="$PWD/tools/appimagetool-x86_64.AppImage" \
  bash packaging/linux/build-appimage.sh
EOF
}

LINUXDEPLOY_BIN="${LINUXDEPLOY:-}"
if [[ -z "$LINUXDEPLOY_BIN" ]]; then
    if command -v linuxdeploy >/dev/null 2>&1; then
        LINUXDEPLOY_BIN="$(command -v linuxdeploy)"
    elif [[ -x "$ROOT/tools/linuxdeploy-x86_64.AppImage" ]]; then
        LINUXDEPLOY_BIN="$ROOT/tools/linuxdeploy-x86_64.AppImage"
    elif [[ -x "$ROOT/packaging/linux/linuxdeploy-x86_64.AppImage" ]]; then
        LINUXDEPLOY_BIN="$ROOT/packaging/linux/linuxdeploy-x86_64.AppImage"
    else
        echo "linuxdeploy was not found." >&2
        print_tool_help
        exit 1
    fi
fi
if [[ ! -x "$LINUXDEPLOY_BIN" ]]; then
    echo "LINUXDEPLOY is not executable: $LINUXDEPLOY_BIN" >&2
    exit 1
fi

APPIMAGETOOL_BIN="${APPIMAGETOOL:-}"
if [[ -z "$APPIMAGETOOL_BIN" ]]; then
    if command -v appimagetool >/dev/null 2>&1; then
        APPIMAGETOOL_BIN="$(command -v appimagetool)"
    elif [[ -x "$ROOT/tools/appimagetool-x86_64.AppImage" ]]; then
        APPIMAGETOOL_BIN="$ROOT/tools/appimagetool-x86_64.AppImage"
    elif [[ -x "$ROOT/packaging/linux/appimagetool-x86_64.AppImage" ]]; then
        APPIMAGETOOL_BIN="$ROOT/packaging/linux/appimagetool-x86_64.AppImage"
    else
        echo "appimagetool was not found." >&2
        print_tool_help
        exit 1
    fi
fi
if [[ ! -x "$APPIMAGETOOL_BIN" ]]; then
    echo "APPIMAGETOOL is not executable: $APPIMAGETOOL_BIN" >&2
    exit 1
fi

run_tool() {
    local tool="$1"
    shift
    if [[ "$tool" == *.AppImage ]]; then
        "$tool" --appimage-extract-and-run "$@"
    else
        "$tool" "$@"
    fi
}

echo "==> Building ups-monitor"
(cd "$ROOT" && cargo build --release)

if [[ ! -x "$BIN" ]]; then
    echo "Release binary not found: $BIN" >&2
    exit 1
fi

echo "==> Creating AppDir"
rm -rf "$APPDIR"
mkdir -p \
    "$APPDIR/usr/bin" \
    "$APPDIR/usr/share/applications" \
    "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
    "$APPDIR/usr/share/icons/hicolor/256x256/apps"
install -m 755 "$BIN" "$APPDIR/usr/bin/ups-monitor"
install -m 644 "$ROOT/packaging/linux/ups-monitor.desktop" \
    "$APPDIR/usr/share/applications/ups-monitor.desktop"
install -m 644 "$ROOT/packaging/linux/ups-monitor.svg" \
    "$APPDIR/usr/share/icons/hicolor/scalable/apps/ups-monitor.svg"
install -m 644 "$ROOT/packaging/linux/ups-monitor.png" \
    "$APPDIR/usr/share/icons/hicolor/256x256/apps/ups-monitor.png"
install -m 755 "$ROOT/packaging/linux/AppRun" "$APPDIR/AppRun"

echo "==> Collecting libraries with linuxdeploy"
run_tool "$LINUXDEPLOY_BIN" \
    --appdir "$APPDIR" \
    --executable "$APPDIR/usr/bin/ups-monitor" \
    --desktop-file "$APPDIR/usr/share/applications/ups-monitor.desktop" \
    --icon-file "$APPDIR/usr/share/icons/hicolor/256x256/apps/ups-monitor.png" \
    --custom-apprun "$ROOT/packaging/linux/AppRun"

# appimagetool wants a PNG .DirIcon. linuxdeploy may leave an SVG link.
ln -sf "usr/share/icons/hicolor/256x256/apps/ups-monitor.png" "$APPDIR/.DirIcon"

mkdir -p "$OUTDIR"
rm -f "$OUT"
export ARCH=x86_64

echo "==> Creating AppImage"
run_tool "$APPIMAGETOOL_BIN" "$APPDIR" "$OUT"

install -m 644 "$ROOT/ups-monitor.conf.example" "$OUTDIR/ups-monitor.conf.example"
install -m 644 "$ROOT/packaging/linux/99-ups-monitor.rules" "$OUTDIR/99-ups-monitor.rules"
install -m 644 "$ROOT/LICENSE" "$OUTDIR/LICENSE"
install -m 644 "$ROOT/docs/LINUX.md" "$OUTDIR/README.md"
(cd "$OUTDIR" && sha256sum "$(basename "$OUT")" > "$(basename "$OUT").sha256")

echo "==> Done: $OUT"
ls -lh "$OUTDIR"
