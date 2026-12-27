#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
export MACOSX_DEPLOYMENT_TARGET=14.0

echo "==> [1/5] Building Rust byteward-core static library (release, LTO)..."
cargo build --release

echo "==> [2/5] Building Swift ByteWard macOS executable (release)..."
# Swift Build can stamp the deployment target as the linked SDK, opting the
# app into legacy AppKit chrome. Keep the minimum OS and the actual SDK distinct.
SDK_VERSION="$(xcrun --sdk macosx --show-sdk-version)"
swift build -c release --build-path "$ROOT_DIR/.build" \
    -Xlinker -platform_version -Xlinker macos \
    -Xlinker "$MACOSX_DEPLOYMENT_TARGET" -Xlinker "$SDK_VERSION"

BIN_PATH="$ROOT_DIR/.build/release/ByteWard"
APP_DIR="$ROOT_DIR/dist/ByteWard.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

echo "==> [3/5] Packaging macOS Application Bundle -> dist/ByteWard.app..."
rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"

cp "$BIN_PATH" "$MACOS_DIR/ByteWard"
chmod +x "$MACOS_DIR/ByteWard"
cp "$ROOT_DIR/macos/ByteWardApp/Info.plist" "$CONTENTS_DIR/Info.plist"

# The source plist is an Xcode template. SwiftPM doesn't expand these fields.
PLIST="$CONTENTS_DIR/Info.plist"
plutil -replace CFBundleDevelopmentRegion -string zh_CN "$PLIST"
plutil -replace CFBundleExecutable -string ByteWard "$PLIST"
plutil -replace CFBundleName -string ByteWard "$PLIST"
plutil -replace CFBundleIdentifier -string com.byteward.macos "$PLIST"
plutil -replace LSMinimumSystemVersion -string "$MACOSX_DEPLOYMENT_TARGET" "$PLIST"

# Generate native Retina AppIcon.icns
ICONSET_TMP="$ROOT_DIR/target/AppIcon.iconset"
rm -rf "$ICONSET_TMP"
swift "$ROOT_DIR/scripts/generate_icon.swift" "$ICONSET_TMP"
if command -v iconutil >/dev/null 2>&1; then
    iconutil -c icns "$ICONSET_TMP" -o "$RESOURCES_DIR/AppIcon.icns"
    # Inject CFBundleIconFile into packaged Info.plist
    /usr/libexec/PlistBuddy -c "Add :CFBundleIconFile string AppIcon" "$CONTENTS_DIR/Info.plist" 2>/dev/null || \
    /usr/libexec/PlistBuddy -c "Set :CFBundleIconFile AppIcon" "$CONTENTS_DIR/Info.plist"
fi

echo "==> [4/5] Ad-hoc codesigning ByteWard.app..."
codesign --force --deep --sign - "$APP_DIR"

if command -v xcodegen >/dev/null 2>&1; then
    echo "==> [5/5] Generating ByteWard.xcodeproj via XcodeGen..."
    xcodegen generate --quiet || true
fi

APP_SIZE="$(du -sh "$APP_DIR" | awk '{print $1}')"
echo ""
echo "Build succeeded! ByteWard.app ($APP_SIZE) is ready at:"
echo "  $APP_DIR"
echo "Run with: open \"$APP_DIR\""
