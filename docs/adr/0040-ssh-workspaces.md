# 0040. Open a Git repository over SSH

**Accepted**

## Context

A repository and its build environment may live entirely on another
machine. Copying a local checkout would miss remote-only branches, tools
and configuration. Berth already knows how to run every operation on a
slot checkout through a script.

## Decision

Use the SSH address with the remote Git root as the repo identity. Keep
Berth, SQLite and window state on the Mac. A remote repo offers only the
bundled SSH slot type with inside placement. Ignore remote slot definitions
and repo defaults so opening a remote repo cannot install a local script.
The Mac's OpenSSH handles aliases, credentials, known hosts and connection
sharing. Require a trusted host key and noninteractive authentication.
Disable forwarding of the agent, X11 and ports.

Before opening the workspace, resolve the Git root and install a helper in
the remote user's home. The helper version covers its scripts, sidecar
and package manifest. Stage the installation in a private directory and
publish it by rename. Reuse verified packages across versions. The remote
installer downloads Node and the matching Claude SDK and binary from npm,
checks SHA-512 before extracting and runs no npm install hooks.

The helper runs Git and gh in the source repo for repository queries.
For slot operations it binds the slot environment to a dedicated remote
worktree and invokes the worktree script. Destruction goes through Git and
is limited to that slot. An agent session runs the installed sidecar and
Claude Code on the SSH channel for its lifetime. A terminal requests a PTY.
Other channels preserve byte streams and exit status. No separate network
service, port or protocol is needed.

## Consequences

The remote account must be trusted with auto-approved commands and any
prompts or attachments sent there. It supplies its own Git, GitHub and
Claude credentials. Berth keeps Mac connector keys and agent credentials
local. A dropped connection can interrupt a round. Reopening the repo
reuses its worktrees and the next prompt resumes the remote session.
Reconnecting through a different host alias creates a separate repo entry.
The first helper targets Linux hosts with glibc on x86_64 and arm64.
