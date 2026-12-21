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
set -euo pipefail
cd "$(dirname "$0")"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)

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
