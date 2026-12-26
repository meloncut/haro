#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ICONS_DIR="$ROOT_DIR/crates/desktop/icons"
UI_DIR="$ROOT_DIR/ui"
BUNDLE_DIR="$ROOT_DIR/target/release/bundle/macos"
APP_NAME="Haro.app"
APP_PATH="$BUNDLE_DIR/$APP_NAME"
INSTALL_PATH="/Applications/$APP_NAME"
BINARY_SRC="$ROOT_DIR/target/release/wecom-desktop"
MCP_SRC="$ROOT_DIR/target/release/wecom-hub-mcp"

INSTALL_TO_APPS=1
SKIP_BUILD=0

for arg in "$@"; do
  case "$arg" in
    --no-install) INSTALL_TO_APPS=0 ;;
    --skip-build) SKIP_BUILD=1 ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

refresh_icons() {
  local generator="$ROOT_DIR/scripts/generate_haro_icons.py"

  if command -v python3 >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1 && [ -f "$generator" ]; then
    python3 "$generator"
    return
  fi

  local svg="$ICONS_DIR/haro-icon.svg"
  local tray_svg="$ICONS_DIR/trayTemplate.svg"

  if command -v rsvg-convert >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1 && [ -f "$svg" ]; then
    local tmp_iconset
    tmp_iconset="$(mktemp -d /tmp/HaroIconset.XXXXXX)/Haro.iconset"
    mkdir -p "$tmp_iconset"

    rsvg-convert -w 16 -h 16 "$svg" -o "$tmp_iconset/icon_16x16.png"
    rsvg-convert -w 32 -h 32 "$svg" -o "$tmp_iconset/icon_16x16@2x.png"
    rsvg-convert -w 32 -h 32 "$svg" -o "$tmp_iconset/icon_32x32.png"
    rsvg-convert -w 64 -h 64 "$svg" -o "$tmp_iconset/icon_32x32@2x.png"
    rsvg-convert -w 128 -h 128 "$svg" -o "$tmp_iconset/icon_128x128.png"
    rsvg-convert -w 256 -h 256 "$svg" -o "$tmp_iconset/icon_128x128@2x.png"
    rsvg-convert -w 256 -h 256 "$svg" -o "$tmp_iconset/icon_256x256.png"
    rsvg-convert -w 512 -h 512 "$svg" -o "$tmp_iconset/icon_256x256@2x.png"
    rsvg-convert -w 512 -h 512 "$svg" -o "$tmp_iconset/icon_512x512.png"
    rsvg-convert -w 1024 -h 1024 "$svg" -o "$tmp_iconset/icon_512x512@2x.png"

    iconutil -c icns "$tmp_iconset" -o "$ICONS_DIR/icon.icns"
    cp "$tmp_iconset/icon_32x32.png" "$ICONS_DIR/32x32.png"
    cp "$tmp_iconset/icon_128x128.png" "$ICONS_DIR/128x128.png"
    cp "$tmp_iconset/icon_128x128@2x.png" "$ICONS_DIR/128x128@2x.png"
    cp "$tmp_iconset/icon_512x512@2x.png" "$ICONS_DIR/icon.png"

    if [ -f "$tray_svg" ]; then
      rsvg-convert -w 44 -h 44 "$tray_svg" -o "$ICONS_DIR/trayTemplate.png"
    fi

    local tight_svg
    tight_svg="$(mktemp /tmp/haro-tight.XXXXXX.svg)"
    sed 's/viewBox="0 0 1024 1024"/viewBox="74 74 876 876"/' "$svg" > "$tight_svg"
    rsvg-convert -w 128 -h 128 "$tight_svg" -o "$UI_DIR/logo.png"
    rsvg-convert -w 64 -h 64 "$tight_svg" -o "$UI_DIR/favicon.png"
    cp "$tight_svg" "$UI_DIR/haro-logo.svg"
    rm -f "$tight_svg"
    rm -rf "$(dirname "$tmp_iconset")"
  fi
}

refresh_icons

if [ "$SKIP_BUILD" -eq 0 ]; then
  echo "==> Building release workspace binaries..."
  (cd "$ROOT_DIR" && cargo build --release --workspace)
fi

if [ ! -x "$BINARY_SRC" ]; then
  echo "Missing compiled binary: $BINARY_SRC" >&2
  exit 1
fi

if [ ! -x "$MCP_SRC" ]; then
  echo "Missing compiled MCP binary: $MCP_SRC" >&2
  exit 1
fi

if [ ! -f "$ICONS_DIR/icon.icns" ]; then
  echo "Missing macOS icon bundle: $ICONS_DIR/icon.icns" >&2
  exit 1
fi

echo "==> Assembling $APP_PATH..."
STAGE_DIR="$(mktemp -d /tmp/HaroBundle.XXXXXX)"
STAGE_APP="$STAGE_DIR/$APP_NAME"
mkdir -p "$STAGE_APP/Contents/MacOS" "$STAGE_APP/Contents/Resources"

cp "$BINARY_SRC" "$STAGE_APP/Contents/MacOS/wecom-desktop"
chmod +x "$STAGE_APP/Contents/MacOS/wecom-desktop"
cp "$MCP_SRC" "$STAGE_APP/Contents/MacOS/wecom-hub-mcp"
chmod +x "$STAGE_APP/Contents/MacOS/wecom-hub-mcp"
cp "$ICONS_DIR/icon.icns" "$STAGE_APP/Contents/Resources/icon.icns"
printf 'APPL????' > "$STAGE_APP/Contents/PkgInfo"

cat > "$STAGE_APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Haro</string>
  <key>CFBundleExecutable</key>
  <string>wecom-desktop</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>com.mafty.wecom-digital-employee</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Haro</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.productivity</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$STAGE_APP"
codesign --verify --deep --strict "$STAGE_APP"

mkdir -p "$BUNDLE_DIR"
rm -rf "$APP_PATH"
mv "$STAGE_APP" "$APP_PATH"
rm -rf "$STAGE_DIR"
touch "$APP_PATH"

LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister"
if [ -x "$LSREGISTER" ]; then
  "$LSREGISTER" -f "$APP_PATH" || true
fi

if [ "$INSTALL_TO_APPS" -eq 1 ]; then
  echo "==> Syncing to $INSTALL_PATH..."
  INSTALL_STAGE="$(mktemp -d /tmp/HaroInstall.XXXXXX)/$APP_NAME"
  ditto "$APP_PATH" "$INSTALL_STAGE"
  rm -rf "$INSTALL_PATH"
  mv "$INSTALL_STAGE" "$INSTALL_PATH"
  rmdir "$(dirname "$INSTALL_STAGE")" 2>/dev/null || true
  touch "$INSTALL_PATH"
  if [ -x "$LSREGISTER" ]; then
    "$LSREGISTER" -f "$INSTALL_PATH" || true
  fi
fi

echo "==> Done:"
echo "  Bundle : $APP_PATH"
if [ "$INSTALL_TO_APPS" -eq 1 ]; then
  echo "  Install: $INSTALL_PATH"
fi
echo "  Binary : $BINARY_SRC"
