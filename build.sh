#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --locked
mkdir -p dist
stage="$(mktemp -d dist/stage.XXXXXXXX)"
app="$stage/PaperShift.app"
mkdir -p "$app/Contents/"{Resources,MacOS,Helpers}
cp target/release/papershift "$app/Contents/MacOS/PaperShift"
cp "$(target/release/papershift --renderer-path)" "$app/Contents/Helpers/PaperShiftRender"
cp Info.plist "$app/Contents/"
cp App.icns "$app/Contents/Resources/"
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app/Contents/Helpers/PaperShiftRender"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
# Always install a fresh bundle. No previous runtime or stale helpers carry over.
if [[ -e dist/PaperShift.app ]]; then
    mv dist/PaperShift.app "$stage/previous.app"
fi
mv "$app" dist/PaperShift.app
if [[ -d "$stage/previous.app" ]]; then
    /bin/rm -rf -- "$stage/previous.app"
fi
rmdir "$stage"
echo "Built dist/PaperShift.app"
