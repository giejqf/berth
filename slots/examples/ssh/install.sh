#!/usr/bin/env bash
# Run inside a private staging directory on the SSH host. Publish only a
# complete helper. Versions share the large, immutable runtime packages.
set -euo pipefail
umask 077
case "$(uname -sm)" in
    "Linux x86_64") cpu=x64 ;;
    "Linux aarch64") cpu=arm64 ;;
    *) echo "Berth SSH needs a Linux x86_64 or arm64 host with glibc." >&2; exit 1 ;;
esac

cache=$HOME/.berth/packages
mkdir -p "$cache"
while read -r arch name hash url; do
    [[ $arch == all || $arch == "$cpu" ]] || continue
    if [[ ! -d $cache/$hash ]]; then
        curl -fsSL --proto '=https' --connect-timeout 15 --max-time 180 --retry 2 "$url" -o package.tgz
        printf '%s  package.tgz\n' "$hash" | sha512sum -c - >&2
        mkdir package
        tar -xzf package.tgz --strip-components=1 -C package
        rm package.tgz
        mv -Tn package "$cache/$hash"
        # Another connection may have finished the same download first.
        rm -rf package
    fi
    ln -s "$cache/$hash" "$name"
done < <(tail -n +2 ssh-runtime)
node/bin/node --version >&2
claude-code/claude --version >&2
node/bin/node -e 'import("./claude-agent-sdk/sdk.mjs")'
