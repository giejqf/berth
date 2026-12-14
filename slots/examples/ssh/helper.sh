#!/usr/bin/env bash
# The remote end of the slot contract. No daemon or local
# checkout. The sidecar and PTY inherit the SSH channel directly.
set -euo pipefail
umask 077
bundle=$(cd "$(dirname "$0")" && pwd -P)
export BERTH_SIDECAR_BUNDLE=$bundle BERTH_LOG_DIR="$HOME/.berth/logs"
export BERTH_CLAUDE_PATH="$bundle/claude-code/claude"
export PATH="$bundle/claude-code:$HOME/.local/bin:$PATH:$bundle/node/bin"
export BERTH_SKIP_PRUNE=1
if [[ ! -t 0 ]]; then
    export GH_PROMPT_DISABLED=1 GH_NO_UPDATE_NOTIFIER=1 GIT_TERMINAL_PROMPT=0
fi
export BERTH_REPO=$1 BERTH_SLOT_ID=$2 BERTH_BRANCH=$3 BERTH_BASE_REF=$4
shift 4
if [[ -z $BERTH_SLOT_ID ]]; then
    # Repo-level Git and GitHub queries before a slot exists.
    [[ $1 == exec && $2 == -- ]]
    shift 2
    cd "$BERTH_REPO"
    exec "$@"
fi
[[ $BERTH_SLOT_ID =~ ^[a-f0-9-]{36}$ ]] || exit 64
export BERTH_SLOT_STATE="$HOME/.berth/slots/$BERTH_SLOT_ID"
case $1 in
    sidecar|pi-sidecar)
        if [[ $1 == pi-sidecar ]]; then
            read -r digest < "$bundle/ssh-pi"
            export BERTH_PI_DIR="$HOME/.berth/pi/$digest"
            export BERTH_PI_AGENT_DIR="$HOME/.berth/pi-agent"
            if [[ ! -d $BERTH_PI_DIR ]]; then
                bash "$bundle/install-pi.sh" </dev/null >&2
            fi
            # Consume the one-session relay token before handing the rest of
            # stdin to the NDJSON reader. Never pass it as a command argument.
            IFS= read -r BERTH_PI_API_KEY
            export BERTH_PI_API_KEY
        fi
        cd "$BERTH_SLOT_STATE/checkout"
        exec "$bundle/node/bin/node" "$bundle/sidecar.mjs"
        ;;
    destroy)
        # Only let Git remove this slot's registered worktree. Preserve
        # branches and never prune unrelated or temporarily missing trees.
        checkout=$BERTH_SLOT_STATE/checkout
        if [[ -e $checkout ]]; then
            git -C "$BERTH_REPO" worktree remove --force "$checkout" >&2
        fi
        rmdir "$BERTH_SLOT_STATE" 2>/dev/null || true
        ;;
    *)
        exec bash "$bundle/slot.sh" "$@"
        ;;
esac
