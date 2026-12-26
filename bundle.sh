#!/bin/sh
# Builds target/Earshot.app from a release build and signs it.
#
# EARSHOT_SIGN_ID names a code-signing certificate in the login keychain. With one, macOS keeps
# the app's permissions across rebuilds. Without it the signature is ad hoc and macOS asks for
# them again after every build.
set -eu
cd "$(dirname "$0")"
cargo build --release --locked
app=target/Earshot.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp bundle/Info.plist "$app/Contents/Info.plist"
cp bundle/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cp target/release/earshot "$app/Contents/MacOS/earshot"
if [ -z "${EARSHOT_SIGN_ID:-}" ]; then
    echo "bundle.sh: EARSHOT_SIGN_ID is not set, signing ad hoc" >&2
fi
codesign --force --sign "${EARSHOT_SIGN_ID:--}" "$app"
echo "$app"
