#!/usr/bin/env bash
# Build a release then collect it into dist/tubruk/: tubruk.exe + node/ (Node.js for npm language
# servers, like VS Code's bundled Node). All grammars are already inside the exe (the
# `bundled-grammars` feature in crates/app), so no grammars/ folder is needed.
# Node.js is downloaded once to target/release/node/; delete that folder to bump its version.
# If Inno Setup 6 is installed, dist/tubruk/ is also packaged into dist/tubruk-setup.exe
# (installer.iss).
#   ./release.sh            build + collect (+ installer)
#   ./release.sh run [arg]  build + collect + run (arg is passed to the editor)
#   ./release.sh publish    build + installer, then create GitHub Release v<version> containing
#                           tubruk-setup.exe; the app's updater reads the latest release there.
#                           Bump `version` in Cargo.toml (workspace.package) first.
# On macOS: dist/Tubruk.app (binary in Contents/MacOS, node/ in Contents/Resources, Info.plist
# and icon from crates/app/resources/) + dist/Tubruk.dmg. Ad-hoc signing: runs on this Mac,
# but Gatekeeper rejects it on other Macs until it is signed with a Developer ID and notarized.
# `publish` uploads Tubruk.dmg to release v<version> (created if missing); the app's updater installs it
# from there, so don't rename the asset or the app inside it.
set -euo pipefail
cd "$(dirname "$0")"

# API key for crash reports (crates/ui/src/crash_reports.rs), compiled into the exe: from the environment
# (GitHub Actions secret) or the gitignored `.release.env`. Without it the build doesn't record reports.
[[ ! -f .release.env ]] || source ./.release.env
export TUBRUK_REPORT_KEY="${TUBRUK_REPORT_KEY:-}"
[[ -n "$TUBRUK_REPORT_KEY" ]] || echo "warning: TUBRUK_REPORT_KEY is not set, crash reports are disabled in this build" >&2

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)

if [[ "$(uname)" == Darwin ]]; then
    cargo build --release
    [[ -d target/release/node ]] || cargo run -q -p xtask -- node target/release

    app=dist/Tubruk.app
    rm -rf "$app" dist/Tubruk.dmg
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp target/release/tubruk "$app/Contents/MacOS/"
    cp -R target/release/node "$app/Contents/Resources/"
    cp crates/app/resources/tubruk.icns "$app/Contents/Resources/"
    sed "s/@VERSION@/$version/g" crates/app/resources/Info.plist > "$app/Contents/Info.plist"
    # ponytail: ad-hoc (`-`). To distribute: `--sign "Developer ID Application: ..." --options
    # runtime`, then `xcrun notarytool submit dist/Tubruk.dmg --wait` and `xcrun stapler staple`.
    codesign --force --sign - "$app"
    echo "Done: $app ($version)"

    staging=$(mktemp -d)
    cp -R "$app" "$staging/"
    ln -s /Applications "$staging/Applications"
    hdiutil create -quiet -volname Tubruk -srcfolder "$staging" -ov -format UDZO dist/Tubruk.dmg
    rm -rf "$staging"
    echo "DMG: dist/Tubruk.dmg"

    case "${1:-}" in
        run)
            shift
            open "$app" --args "$@"
            ;;
        publish)
            if gh release view "v$version" >/dev/null 2>&1; then
                gh release upload "v$version" dist/Tubruk.dmg --clobber
            else
                gh release create "v$version" dist/Tubruk.dmg --title "Tubruk $version" --generate-notes
            fi
            ;;
    esac
    exit 0
fi

cargo build --release
[[ -d target/release/node ]] || cargo run -q -p xtask -- node target/release

out=dist/tubruk
rm -rf "$out"
mkdir -p "$out"
cp target/release/tubruk.exe "$out/"
cp -r target/release/node "$out/"
echo "Done: $out ($version)"

iscc=$(command -v iscc || true)
for candidate in "${LOCALAPPDATA:-}/Programs/Inno Setup 6/ISCC.exe" "/c/Program Files (x86)/Inno Setup 6/ISCC.exe"; do
    [[ -n "$iscc" ]] || [[ ! -f "$candidate" ]] || iscc=$candidate
done
if [[ -n "$iscc" ]]; then
    echo "Building installer (compression ~1 minute)..."
    # -Qp: quiet except for progress percentage; -D form because Git Bash turns /x arguments into paths.
    "$iscc" -Qp "-DVersion=$version" installer.iss
    echo "Installer: dist/tubruk-setup.exe"
elif [[ "${1:-}" == "publish" ]]; then
    echo "Inno Setup 6 not found (winget install JRSoftware.InnoSetup)" >&2
    exit 1
fi

case "${1:-}" in
    run)
        shift
        "$out/tubruk.exe" "$@" &
        ;;
    publish)
        gh release create "v$version" dist/tubruk-setup.exe --title "Tubruk $version" --generate-notes
        ;;
esac
