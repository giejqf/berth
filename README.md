<div align="center">

<img src="docs/images/logo.svg" alt="Berth logo" width="112" height="112">

# Berth

**Direct the agent. Review the result.**

[![CI](https://github.com/giejqf/berth/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/giejqf/berth/actions/workflows/ci.yml)
[![Version](docs/images/badges/version.svg)](https://github.com/giejqf/berth/releases)
[![macOS](docs/images/badges/macos.svg)](#install)
[![Claude Agent SDK](docs/images/badges/agent.svg)](docs/adr/0029-downloading-the-claude-agent-sdk.md)
[![License](docs/images/badges/license.svg)](LICENSE)

[Install](#install) ·
[How it works](#how-it-works) ·
[Releases](https://github.com/giejqf/berth/releases) ·
[Design](AGENTS.md)

</div>

![Berth's window: slots in the rail, an agent's decisions and section summaries in the flow, and the section's diff with review comments](docs/images/berth.png)

Berth is a macOS app for agentic coding where you never touch code. You talk to
Claude Code or Codex, follow its decisions in an event flow, answer its questions,
review read-only diffs, and ship a PR. Every workflow runs in a **slot**: a worktree, a
container, a VM, or anything a `slot.sh` script can produce.

## How it works

- **A slot** is an isolated checkout where one agent works. Run several at once;
  the rail sorts them by what they need from you: an answer, a review, nothing yet.
- **A workflow** takes an issue, a pull request, a Linear or PostHog item, or a
  thought to an outcome, usually a PR, in rounds that end with a question, a
  summary or an outcome.
- **The event flow, not a transcript.** The agent records its decisions as it
  makes them, asks you questions on a card, and sums up each section. Subagents
  run in lanes of their own; the raw transcript is a click away.
- **Review** happens one section at a time, as read-only diffs with line comments
  the agent picks up with your next prompt. Berth never shows you an editor.
- **Agents work together.** One agent can ask for a new slot or tell another
  slot's agent what it needs; follow-ups become slots of their own. A **stack
  owner** goes further: it [runs a fleet of slots](#run-a-fleet).
- **Claude Code or Codex**, picked for each workflow: both work in the same flow,
  slots and review, each signed in its own way.
- **Yours to shape**: slot types are scripts, connectors are a CLI and a skill,
  and agents can run on an OpenAI-compatible API through Berth's proxy.

## Install

Download the disk image for your Mac from
[Releases](https://github.com/giejqf/berth/releases) (`arm64` for Apple silicon,
`x86_64` for Intel), open it, and drag Berth into Applications. Berth is signed
and notarized by Apple. On first launch it downloads the Claude Agent SDK and
Claude Code (about 120 MB) from npm: they are Anthropic's, and not part of Berth.
Codex (about 150 MB, OpenAI's) downloads the first time you pick it.
From 0.4.4 on, Berth tells you when a newer release is out, shows what it changed,
and downloads its disk image for you (Settings › Updates turns the reminder off).

You need:

- macOS 13 or later, and [Node.js](https://nodejs.org) 22 or later, which runs
  Berth's agents
- a Claude account, the Anthropic Console or a cloud platform for Claude Code
  (Berth opens Claude Code's own sign-in), or an `ANTHROPIC_API_KEY`
- for Codex, a ChatGPT plan or an OpenAI API key (Berth opens `codex login`)
- the [GitHub CLI](https://cli.github.com), signed in (`gh auth login`), for
  issues, pull requests and comments

On first run Berth installs the `worktree` slot type into `~/.config/berth/slots/`.
More reference types (docker, Lima VM) live in [`slots/examples/`](slots/examples).

| Shortcut | Action |
|---|---|
| ⌥⌘O | Open a remote repository over SSH |
| ⌘N | New workflow: a thought, a GitHub issue or PR, a connector's item |
| ⌘↩ | Send a prompt or an answer |
| ⌘. | Interrupt the agent |
| ⌘\\ · ⌘⇧E | Show the review pane · expand it over the flow |
| J / K · N / P | Next / previous hunk · file, in the diff |
| ⌘1–9 · ⌘⇧] / ⌘⇧[ | Go to a slot · the next / previous one |
| ⌘⇧A | Jump to the slot that needs you |
| ⌘K | Command palette: every action and its keys |

## Run a fleet

For work that splits into parts, tick **Stack owner** in New workflow, or turn it
on for a slot you have (**⋯** in its header). Its agent starts slots for the parts
without asking you, gives each its task, and follows up on what they report.

- What those slots ask, and the findings of their code reviews, go to the stack
  owner first. It answers what it can.
- What only you can decide, it raises to you with a suggestion. The slot goes on
  with the suggestion meanwhile, so nothing waits: press **A** to go through your
  decisions when you like. Decide otherwise, and the slot changes its work.
- The rail's **Fleets** list keeps each fleet together, its slots under their stack
  owner, apart from the **Slots** you run yourself. A dot on either name says
  something there waits for you. The chevron on a stack owner's row folds its fleet
  away.
- You can still open any slot, talk to its agent, or answer a question yourself.

Fleets run on Claude Code for now. Berth doesn't limit how many slots a stack
owner starts, and each one uses your plan or API tokens.

## Follow a pull request

When an agent finishes a workflow with a PR, the slot rail shows its latest
status. Open the outcome card to see CI failures, requested reviewers and
merge conflicts. Berth checks GitHub while the repo window is open. Choose
**Refresh** to check immediately.

- **Fix failing checks** gives the agent the failed jobs and links to their logs.
- **Address review comments** includes review feedback and current unresolved
  threads, with file locations and replies.

Each button starts a fresh workflow in the same slot after Berth checks that
its branch and commit still match the open PR. The agent is asked to run tests
and bring changes back for review. Monitoring stops when the PR merges or
you reuse the slot. SSH workspaces use the host's signed-in GitHub CLI.

## Remote workspaces over SSH

1. Choose a trusted Linux host (x86_64 or arm64 with glibc) with Git, Bash,
   curl, tar, GNU coreutils and access to the npm registry. Verify the host key
   in Terminal and make sure SSH works without a password prompt. You can use
   a host alias from `~/.ssh/config`.
2. Choose **File › Open over SSH…** (⌥⌘O) or **Open over SSH…** on Welcome.
   Enter an existing Git checkout, for example
   `ssh://dev@build:2222/home/dev/project` or `ssh://build/home/dev/project`.
   Berth installs its helper, Node.js and Claude Code under `~/.berth` on
   that host. No sudo or local clone is needed.
3. Choose the agent before starting a workflow with ⌘N.
   - **Claude Code** uses the host's sign-in. Run
     `~/.berth/bin/claude auth login` there.
   - **Pi** uses the Mac's provider. In **Settings › Model provider**, choose
     an OpenAI-compatible API, configure a model and select **Pi**. Berth
     installs Pi on the host at first use. SSH must allow reverse TCP
     forwarding. The host also needs `awk` and `xargs` with parallel support.
     No Claude sign-in is needed for Pi.
4. For GitHub integration, install `gh` on the host and run `gh auth login`.

The agent, terminal, tests and Git operations run in a separate remote worktree
for each slot. Agents run with automatic approvals. Berth keeps the event flow
and review UI on your Mac. It does not forward the Mac's Claude sign-in, SSH
agent or connector keys. Pi sends model requests through an SSH tunnel to
Berth, which adds the provider key on the Mac. This works with a model server
on the Mac's localhost, too. Codex remains local.

Reopen the same address to reconnect. Existing conversations keep their agent.
Destroying a slot removes its remote worktree and keeps the branch.

## Development

[`AGENTS.md`](AGENTS.md) is the source of truth for design and conventions;
[`docs/adr/`](docs/adr) records decisions. You need Rust (stable), Node 22+, pnpm
and [`just`](https://github.com/casey/just).

```sh
just setup              # pnpm deps, connector CLIs, git hooks
just dev ~/code/myrepo  # run the app on a repository
just test               # Rust + sidecar tests
just lint               # fmt, clippy -D warnings, eslint + tsc
just test-e2e           # one real Claude Code round (spends tokens)
just bundle             # dist/Berth.app (signed ad hoc)
just dmg                # dist/Berth-<version>-<arch>.dmg, drag-to-install
just readme-images      # docs/images: the badges and the logo, from their sources
just readme-screenshot  # docs/images/berth.png, from a seeded demo
```

To sign and notarize a release build, name a Developer ID identity and a
`notarytool` keychain profile: `BERTH_SIGN_IDENTITY="Developer ID Application: …"
BERTH_NOTARY_PROFILE=<profile> just dmg` (see AGENTS.md §12.1).

`just dev-tools` builds with the `devtools` feature: set `BERTH_DEV_SCRIPT` to a
script of UI steps and `BERTH_DEV_SHOTS` to a directory for window screenshots
(see `crates/berth-app/src/devtools.rs`). Use `BERTH_HOME` and `BERTH_CONFIG_DIR` to
keep experiments out of your real data.

## License

MIT. The app also ships third-party software under its own licenses, listed in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). The Claude Agent SDK and Claude
Code are not part of it: Berth downloads them from npm, under Anthropic's terms
([ADR 0029](docs/adr/0029-downloading-the-claude-agent-sdk.md)).
