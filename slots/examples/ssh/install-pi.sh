#!/usr/bin/env bash
# Install npm's locked layout without running package scripts. Each worker
# verifies its tarball before unpacking, including nested dependencies.
set -euo pipefail
umask 077
mkdir -p "$HOME/.berth/pi"
stage=$(mktemp -d "$HOME/.berth/pi/.install.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
cd "$stage"
cpu=$(uname -m)
awk -v cpu="$cpu" '$1 == "all" || $1 == cpu { print $2, $3, $4 }' "$BERTH_SIDECAR_BUNDLE/ssh-pi" |
    xargs -P 6 -n 3 bash -euc '
        dir=$1 hash=$2 url=$3
        archive=$(mktemp -p .)
        trap '\''rm -f "$archive"'\'' EXIT
        curl -fsSL --proto "=https" --connect-timeout 15 --max-time 120 --retry 2 "$url" -o "$archive"
        printf "%s  %s\n" "$hash" "$archive" | sha512sum -c --quiet -
        mkdir -p "$dir"
        tar --warning=no-unknown-keyword -xzf "$archive" --strip-components=1 -C "$dir"
    ' pi-package
"$BERTH_SIDECAR_BUNDLE/node/bin/node" -e 'import("./node_modules/@mariozechner/pi-coding-agent/dist/index.js")'
mv -Tn "$stage" "$BERTH_PI_DIR"
