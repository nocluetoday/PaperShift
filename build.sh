#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --locked
app="dist/PaperShift.app"
assets="$app/Contents/Resources"
mkdir -p "$assets" "$app/Contents/MacOS"
cp target/release/papershift "$app/Contents/MacOS/PaperShift"
cp Info.plist "$app/Contents/"
cp App.icns "$assets/"
# A normal build uses the installed Homebrew Pandoc and LibreOffice.app.
# Set OFFICE_BUNDLE to embed a private copy of a headless office runtime.
if [[ -n "${OFFICE_BUNDLE:-}" ]]; then
    test -x "$OFFICE_BUNDLE/Contents/MacOS/soffice"
    ditto "$OFFICE_BUNDLE" "$assets/Office.app"
fi
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "Built $app"
