#!/bin/sh
# Builds target/Huss.app from a release build and signs it.
#
# HUSS_SIGN_ID names a code-signing certificate in the login keychain. With one, macOS keeps
# the app's permissions across rebuilds. When it is unset and the keychain has exactly one
# identity named "Huss Local Dev" (or "Earshot Local Dev", from before the rename), that one is
# used; without any the signature is ad hoc and macOS asks for the permissions again after every
# build.
#
# "bundle.sh install" then puts it in /Applications in place of the one there, and opens it.
# "bundle.sh release" packs it as target/Huss.zip, with its checksum in target/SHA256SUMS.
set -eu
cd "$(dirname "$0")"
# The oldest macOS it runs on. llama.cpp then asks at run time what the Mac it is on can do, with a
# function from clang's own library that Rust does not link by itself.
export MACOSX_DEPLOYMENT_TARGET=14.0
runtime=$(xcrun clang -print-resource-dir)/lib/darwin/libclang_rt.osx.a
# And no paths of the Mac it was built on.
export RUSTFLAGS="-Clink-arg=$runtime --remap-path-prefix=$HOME=~ ${RUSTFLAGS:-}"
export CFLAGS="-ffile-prefix-map=$HOME=~ ${CFLAGS:-}" CXXFLAGS="-ffile-prefix-map=$HOME=~ ${CXXFLAGS:-}"
cargo build --release --locked
built=target/Huss.app
# Made beside the old one, so there is never half an app where another program expects one.
app=target/Huss.new/Huss.app
rm -rf target/Huss.new
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp bundle/Info.plist "$app/Contents/Info.plist"
cp bundle/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cp target/release/huss "$app/Contents/MacOS/huss"
if [ -z "${HUSS_SIGN_ID:-}" ]; then
    for name in "Huss Local Dev" "Earshot Local Dev"; do
        found=$(security find-identity -v -p codesigning 2>/dev/null | grep -c "\"$name\"\$" || true)
        if [ "$found" -eq 1 ]; then
            HUSS_SIGN_ID="$name"
            echo "bundle.sh: using the $name signing identity" >&2
            break
        fi
    done
    [ -n "${HUSS_SIGN_ID:-}" ] || echo "bundle.sh: HUSS_SIGN_ID is not set, signing ad hoc" >&2
fi
codesign --force --sign "${HUSS_SIGN_ID:--}" "$app"
rm -rf "$built"
mv "$app" "$built"
rmdir target/Huss.new
echo "$built"

case "${1:-}" in
    install) exec ./install.sh --app "$built" ;;
    release)
        rm -f target/Huss.zip
        ditto -c -k --norsrc --noextattr --keepParent "$built" target/Huss.zip
        (cd target && shasum -a 256 Huss.zip | tee SHA256SUMS)
        ;;
esac
