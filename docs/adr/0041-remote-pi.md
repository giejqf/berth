# 0041. Run Pi in an SSH workspace

**Accepted** · Amends ADR 0033 and ADR 0040

## Context

Pi needs the checkout, shell and session history on the SSH host. The
OpenAI-compatible provider may be reachable only from the Mac, and its
credential belongs in the Mac's Keychain.

## Decision

Use the Model provider agent setting for new SSH conversations. Each keeps
its agent when resumed. Claude Code continues to use the host's sign-in.
Other inside placements keep their existing behavior.

Generate a Linux manifest from the same Pi lockfile used on macOS. On first
use the helper installs the matching packages under `~/.berth/pi/<digest>`,
checking SHA-512 before extraction and skipping package scripts. Test the
import before publishing the directory. Sessions live in `~/.berth/pi-agent`
across helper upgrades.

Each SSH Pi session owns a Mac loopback HTTP relay and a dedicated OpenSSH
connection with one reverse loopback forward. Pass a fresh bearer token as
the first line of SSH stdin. The helper consumes that line and starts the
normal sidecar with the token as Pi's runtime key. The sidecar protocol is
unchanged. The relay accepts only the selected OpenAI endpoint and configured
models, rebuilds headers with the Mac's credentials, disables redirects and
streams the response. Provider changes retire the session once quiet.

## Consequences

The host must allow remote TCP forwarding. The tunnel closes with the
sidecar and the relay closes its active connections. A trusted remote user
can spend model tokens through the relay during the session. Berth sends
neither the provider key nor the configured provider URL to that host.
Codex remains available only on the Mac.
