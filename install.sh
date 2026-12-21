#!/bin/sh
# Install (or update) Tubruk on macOS from the latest GitHub Release:
#   curl -fsSL https://raw.githubusercontent.com/mardiansyah17/tubruk/main/install.sh | sh
# Installs to /Applications; another folder: `... | TUBRUK_DIR="$HOME/Applications" sh`.
#
# Tubruk isn't notarized by Apple. Browsers mark downloads as quarantined, which makes Gatekeeper block the
# first launch; curl doesn't set that mark. The signature check below is ad-hoc: it proves that the
# app is intact, not who made it (that rests on HTTPS to GitHub).
set -eu

fail() {
    echo "tubruk: $*" >&2
    exit 1
}

cleanup() {
    [ ! -d "$tmp/mount/Tubruk.app" ] || hdiutil detach -quiet -force "$tmp/mount" || true
    rm -rf "$tmp" "$staged"
}

# Everything runs from a function called on the last line, so a truncated download does nothing.
main() {
    [ "$(uname -s)" = Darwin ] || fail "this script is for macOS; on Windows use tubruk-setup.exe from the Releases page"
    # Not `uname -m`: it says x86_64 in a terminal running under Rosetta.
    [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ] || fail "only Macs with Apple Silicon are supported"

    dir=${TUBRUK_DIR:-/Applications}
    mkdir -p "$dir" 2>/dev/null || true
    [ -w "$dir" ] || fail "can't write to $dir; set TUBRUK_DIR to another folder, such as \$HOME/Applications"
    dir=$(cd "$dir" && pwd)
    app=$dir/Tubruk.app
    if pgrep -f "$app/Contents/MacOS/tubruk" >/dev/null; then
        fail "Tubruk is running; quit it first, then run this again"
    fi

    # Staged next to the target, so replacing the app is only a rename.
    staged=$dir/.Tubruk.app.install.$$
    old=$dir/.Tubruk.app.previous.$$
    tmp=$(mktemp -d)
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading Tubruk..."
    curl -fL --progress-bar --proto '=https' -o "$tmp/Tubruk.dmg" \
        https://github.com/mardiansyah17/tubruk/releases/latest/download/Tubruk.dmg ||
        fail "download failed (the latest release may not have a macOS build yet)"

    mkdir "$tmp/mount"
    hdiutil attach -quiet -nobrowse -readonly -noautoopen -mountpoint "$tmp/mount" "$tmp/Tubruk.dmg" </dev/null ||
        fail "can't open the disk image"
    ditto "$tmp/mount/Tubruk.app" "$staged" || fail "can't copy the app to $dir"

    codesign --verify --deep --strict "$staged" || fail "the downloaded app is damaged"
    id=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$staged/Contents/Info.plist")
    [ "$id" = app.tubruk.Tubruk ] || fail "unexpected app in the disk image: $id"
    version=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$staged/Contents/Info.plist")

    if [ -e "$app" ]; then
        mv "$app" "$old" || fail "can't replace $app"
    fi
    if ! mv "$staged" "$app"; then
        [ ! -e "$old" ] || mv "$old" "$app"
        fail "can't install to $app"
    fi
    rm -rf "$old"

    echo "Installed Tubruk $version to $app"
    echo "Open it from Applications, or run: open \"$app\""
}

main "$@"
