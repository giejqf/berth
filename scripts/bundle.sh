#!/usr/bin/env bash
# Build dist/Berth.app: release binary, sidecar bundle, reference slot types,
# built-in connectors, the icon. Signed ad hoc, or with BERTH_SIGN_IDENTITY
# (a Developer ID Application identity, for a release; AGENTS.md §12.1).
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(cargo metadata --no-deps --format-version 1 |
    node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).packages.find(p=>p.name==="berth-app").version))')

cargo build --release -p berth-app
scripts/fetch-connectors.sh
pnpm -C sidecar install --frozen-lockfile
# Without the Claude Agent SDK and Claude Code: the app downloads them (ADR 0029).
pnpm -C sidecar build

app=dist/Berth.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/sidecar" "$app/Contents/Resources/slots" \
    "$app/Contents/Resources/connectors"
cp target/release/berth "$app/Contents/MacOS/Berth"
cp sidecar/dist/sidecar.mjs sidecar/dist/ssh-runtime sidecar/dist/ssh-pi sidecar/dist/claude-agent-sdk.json sidecar/dist/pi.json sidecar/dist/codex.json "$app/Contents/Resources/sidecar/"
cp -R slots/examples/worktree slots/examples/ssh slots/examples/docker slots/examples/vm "$app/Contents/Resources/slots/"
cp -R connectors/linear connectors/posthog "$app/Contents/Resources/connectors/"
cp LICENSE THIRD-PARTY-NOTICES.md "$app/Contents/Resources/"
rm -f "$app"/Contents/Resources/connectors/*/bin/.version
scripts/icon.sh "$app/Contents/Resources/Berth.icns"

cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Berth</string>
    <key>CFBundleDisplayName</key><string>Berth</string>
    <key>CFBundleIdentifier</key><string>com.berth.app</string>
    <key>CFBundleExecutable</key><string>Berth</string>
    <key>CFBundleIconFile</key><string>Berth</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${version}</string>
    <key>CFBundleVersion</key><string>${version}</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict>
</plist>
PLIST

# Seal the bundle (the linker signed only the binary), so it stays intact
# when it is copied out of the disk image. Notarization wants every
# executable in it signed, the connector CLIs first, with the hardened
# runtime and a secure timestamp.
identity=${BERTH_SIGN_IDENTITY:--}
sign=(codesign --force --options runtime --sign "$identity")
[ "$identity" = - ] || sign+=(--timestamp)
while IFS= read -r -d '' f; do
    if file -b "$f" | grep -q Mach-O; then
        "${sign[@]}" "$f"
    fi
done < <(find "$app/Contents/Resources" -type f -perm +111 -print0)
"${sign[@]}" "$app"
codesign --verify --strict "$app"

echo "built $app ($version)"
