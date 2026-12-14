#!/bin/bash
# Local transport for an SSH repository. Bash 3.2 on macOS.
set -euo pipefail
die() { echo "Berth SSH: $*" >&2; exit 1; }
# OpenSSH joins its trailing arguments into one shell command. Quote each
# word for the remote login shell, including empty args and embedded quotes.
quote() {
    local apostrophe="'\"'\"'"
    printf "'%s'" "${1//\'/$apostrophe}"
}

address=${BERTH_REPO#ssh://}
authority=${address%%/*}
repo=/${address#*/}
pattern='^([a-zA-Z0-9_][a-zA-Z0-9._-]*@)?[a-zA-Z0-9_][a-zA-Z0-9._-]*(:[0-9]{1,5})?$'
[[ $BERTH_REPO == ssh://*/* && $authority =~ $pattern && $repo != *[[:cntrl:]]* ]] ||
    die "Use ssh://[user@]host[:port]/absolute/repository/path"
host=${authority%:*}
# Keep the socket path short enough for macOS, including OpenSSH's
# temporary suffix. Never share the control directory with another user.
temp=/tmp/berth-ssh-$UID
mkdir -m 700 "$temp" 2>/dev/null || {
    [[ -d $temp && ! -L $temp && -O $temp && $(stat -f %Lp "$temp") == 700 ]] ||
        die "Unsafe SSH control directory $temp"
}
ssh=(/usr/bin/ssh -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=12
    -o ForwardAgent=no -o ForwardX11=no -o ServerAliveInterval=15 -o ServerAliveCountMax=3)
if [[ $# == 4 && $1 == exec && $2 == -- && $3 == node && $4 == "$BERTH_SIDECAR_BUNDLE/sidecar.mjs" ]]; then
    set -- sidecar
    if [[ -n ${BERTH_PI_RELAY_PORT:-} ]]; then
        port=$BERTH_PI_RELAY_PORT
        [[ $port =~ ^[0-9]{1,5}$ ]] || die "Invalid Pi relay port"
        # A dedicated connection owns this one session's reverse forward.
        # It must vanish with the sidecar, even when the Git master lives on.
        ssh+=(-S none -o ControlMaster=no -o ExitOnForwardFailure=yes
            -R "127.0.0.1:$port:127.0.0.1:$port")
        set -- pi-sidecar
    fi
fi
if [[ $1 != pi-sidecar ]]; then
    ssh+=(-o ClearAllForwardings=yes -o ControlMaster=auto -o ControlPersist=60 -o "ControlPath=$temp/%C")
fi
if [[ $host != "$authority" ]]; then
    port=${authority##*:}
    (( 10#$port > 0 && 10#$port <= 65535 )) || die "Invalid SSH port"
    ssh+=(-p "$port")
fi
bundle=${BERTH_SIDECAR_BUNDLE:?}
read -r version < "$bundle/ssh-runtime" || die "Missing SSH runtime. Rebuild the sidecar."
[[ $version =~ ^[0-9a-f]{64}$ ]] || die "Invalid SSH runtime"
remote=".berth/helpers/$version"

if [[ $1 == open ]]; then
    # Validate the repository before installing anything. Only transfer the
    # bundle on a cache miss. stdout is reserved for the canonical URI.
    result=$("${ssh[@]}" -T "$host" "set -e
        root=\$(git -C $(quote "$repo") rev-parse --show-toplevel)
        if test -x \"\$HOME/$remote/node/bin/node\"; then printf 'ready '; else printf 'install '; fi
        printf '%s\n' \"\$root\"") || die "Check the repository path and verify SSH access in Terminal first."
    root=${result#* }
    [[ $root == /* && $root != *[[:cntrl:]]* ]] || die "Unexpected SSH output. Check your login scripts."
    if [[ $result == 'install '* ]]; then
        here=$(cd "$(dirname "$0")" && pwd)
        COPYFILE_DISABLE=1 tar -czf - -C "$bundle" sidecar.mjs ssh-runtime ssh-pi \
            -C "$here" helper.sh install.sh install-pi.sh -C "$here/../worktree" slot.sh |
            "${ssh[@]}" -T "$host" "set -eu
                umask 077
                mkdir -p \"\$HOME/.berth/helpers\"
                cd \"\$HOME/.berth/helpers\"
                staging=\$(mktemp -d .install.XXXXXXXX)
                trap 'rm -rf \"\$staging\"' EXIT
                (cd \"\$staging\" && tar xzf - && bash install.sh)
                mv -Tn \"\$staging\" $version
                mkdir -p ../bin
                ln -sfnT ../helpers/$version/claude-code/claude ../bin/claude" >&2
    elif [[ $result != 'ready '* ]]; then
        die "Unexpected SSH output. Check your login scripts."
    fi
    printf 'ssh://%s%s\n' "$authority" "$root"
    exit
fi

tty=-T
if [[ $1 == exec && -t 0 && -t 1 ]]; then tty=-tt; fi
command="exec bash \"\$HOME/$remote/helper.sh\""
for arg in "$repo" "${BERTH_SLOT_ID:-}" "${BERTH_BRANCH:-}" "${BERTH_BASE_REF:-}" "$@"; do
    command="$command $(quote "$arg")"
done
exec "${ssh[@]}" "$tty" "$host" "$command"
