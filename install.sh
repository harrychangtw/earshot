#!/bin/sh
# Installs Huss on this Mac, or updates it:
#
#   curl -fsSL https://raw.githubusercontent.com/harrychangtw/huss/main/install.sh | sh
#
# It downloads the latest release and checks its SHA-256, fetches the speech model (1.83 GB, once),
# puts Huss.app in /Applications and opens it. It asks nothing, needs no sudo and is safe to run
# again. macOS then asks for the permissions; `huss doctor` tells which are still missing.
#
# "install.sh --app DIR/Huss.app" installs that build instead, which is what bundle.sh does.
# HUSS_RELEASE is the address the release is downloaded from.
set -eu

release=${HUSS_RELEASE:-https://github.com/harrychangtw/huss/releases/latest/download}
to=/Applications/Huss.app
old=/Applications/Earshot.app
new=/Applications/.Huss.new.app
running="^($to/Contents/MacOS/huss|$old/Contents/MacOS/earshot)\$"

say() { printf 'huss: %s\n' "$*" >&2; }
fail() { say "$*"; exit 1; }

fetch() {
    say "downloading the latest release"
    curl -fL --progress-bar -o "$tmp/Huss.zip" "$release/Huss.zip" || fail "could not download $release/Huss.zip"
    curl -fsSL -o "$tmp/SHA256SUMS" "$release/SHA256SUMS" || fail "could not download the checksum"
    (cd "$tmp" && shasum -a 256 -c SHA256SUMS >/dev/null) || fail "the download does not match its checksum"
    ditto -x -k "$tmp/Huss.zip" "$tmp/app"
    app=$tmp/app/Huss.app
}

# Asked to quit, Huss gives the clipboard back first. Questions on show are asked again by the next.
quit_running() {
    pkill -TERM -f "$running" || true
    tries=0
    while pgrep -f "$running" >/dev/null; do
        tries=$((tries + 1))
        [ "$tries" -le 50 ] || fail "Huss does not quit; quit it and run this again"
        sleep 0.1
    done
}

# The app had another name before 1.0. Claude sessions it started call its old program until they
# end, so a hidden folder with a link stays in its place for as long as one of them runs.
replace_old_name() {
    [ -e "$old" ] || return 0
    rm -rf "$old"
    if pgrep -f "^$old/Contents/MacOS/earshot " >/dev/null; then
        mkdir -p "$old/Contents/MacOS"
        ln -s "$to/Contents/MacOS/huss" "$old/Contents/MacOS/earshot"
        chflags hidden "$old"
    fi
}

main() {
    [ "$(uname -s)" = Darwin ] || fail "Huss runs on macOS only"
    [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ] || fail "Huss needs an Apple silicon Mac"
    [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 14 ] || fail "Huss needs macOS 14 or later"
    [ -w /Applications ] || fail "cannot write to /Applications; run this from an administrator's account"

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp" "$new"' EXIT
    case "${1:-}" in
        --app) app=${2:?"--app needs the path of Huss.app"} ;;
        "") fetch ;;
        *) fail "usage: install.sh [--app DIR/Huss.app]" ;;
    esac
    codesign --verify --strict "$app" || fail "the app's signature is broken"

    say "checking the speech model (1.83 GB, downloaded once)"
    "$app/Contents/MacOS/huss" download >&2 || fail "could not get the speech model; run this again"

    rm -rf "$new"
    cp -R "$app" "$new"
    quit_running
    rm -rf "$to"
    mv "$new" "$to"
    replace_old_name
    # macOS may need a moment to see that the old one is gone.
    tries=0
    until open "$to" 2>/dev/null; do
        tries=$((tries + 1))
        [ "$tries" -le 20 ] || fail "could not open $to"
        sleep 0.5
    done
    say "installed $to"
    say "allow Microphone and Accessibility when macOS asks, then hold right Option and talk"
    say "to check the setup: $to/Contents/MacOS/huss doctor"
}

main "$@"
