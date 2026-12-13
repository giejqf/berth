# ADR 0038: Codex, a third agent on its own sign-in

- Status: accepted
- Date: 2026-12-13
- Touches: AGENTS.md §1.2, §2, §3, §4, §5.4, §9, §10, §11, §12.1, §13

## Context

Berth's agents are Claude Code, and Pi under an OpenAI-compatible provider
(ADR 0033). Many users also have OpenAI's Codex (`@openai/codex`, Apache-2.0)
and a ChatGPT plan that pays for it. They want to choose, conversation by
conversation, which of the two does the work, with the flow, review and slots
staying Berth's.

Codex embeds through its app-server (`codex app-server`): JSON-RPC over stdio,
what OpenAI's own editors use. It has threads with resume and revert, turns
that can be steered mid-way or interrupted, compaction, a model list, the
account and its plan limits, and client-defined tools ("dynamic tools") that
Codex calls back for. Those tools are kept with the thread: a resumed thread
still has them. Codex signs itself in (`codex login`: ChatGPT, or an API key)
and keeps the sign-in in the user's `~/.codex`.

§1.2 named Claude Code and Pi as the only agents. This ADR adds Codex, and
only Codex.

## Decisions

1. **§1.2 changes.** Codex is a third agent, on its own sign-in. It is not a
   model provider: Settings › Model provider still decides between Claude
   Code's account and an OpenAI-compatible API (Claude Code or Pi). There is
   no agent abstraction in the app. The sidecar has a third session class
   behind the same protocol (`session.start.agent` = `codex`), and the app
   knows a workflow's agent only where the agents differ.
2. **Chosen per conversation.** New workflow has an Agent row: Claude Code (or
   Pi, as Model provider has it) or Codex, starting from Settings' "New
   workflows start on" (`settings.default_agent`). The pick is stored when the
   workflow is created (`workflows.agent` = `codex`). A follow-up or a slot an
   agent asked for starts on Codex when its source did, else on the default.
   Any other agent is still decided at the first session, as before. A
   conversation keeps its agent. Codex runs only in slots on this Mac: for an
   `inside` slot type the row offers Claude Code alone. (Amended by ADR 0039:
   the agent is the slot's, changed like its model, and changing it hands the
   conversation over.)
3. **Downloaded on first use, pinned.** `@openai/codex` is a sidecar
   devDependency pinned exactly (tests and `just dev` use it). `build.mjs`
   writes `codex.json`: its native package for each Mac CPU (npm publishes
   them as versions `<v>-darwin-arm64`, `<v>-darwin-x64`) with
   `pnpm-lock.yaml`'s SHA-512, and the binary's path in it. The app installs
   it into `Application Support/Berth/codex/<version>/` with Pi's installer
   (now `backend/npm_install.rs`), when Codex becomes the default, when the
   user signs in, and before a Codex session starts. The sidecar runs it from
   `BERTH_CODEX_PATH`. Pinning also makes the app-server's experimental API
   (dynamic tools) safe to use: it is the version Berth was built against.
4. **Codex signs itself in** (as ADR 0030 has Claude Code do). Settings ›
   Connections has a Codex row: its download, then whether it is signed in
   (`codex login status`) and as whom, on what plan. Sign in… (or Switch
   account…) downloads Codex if needed and opens `codex login` in Terminal.
   Berth never handles the credential. A Codex the user installed shares
   `~/.codex`, and its sign-in, with Berth's. When Codex's own `config.toml`
   names another `model_provider` (Ollama, a gateway), nothing is signed in
   and nothing is blocked: that provider's errors say what it needs. A Codex
   conversation is blocked only by Node.js missing (the sidecar) or Codex
   signed out. Claude Code's sign-in doesn't matter to it, nor Codex's to
   Claude Code's.
5. **The sidecar's `CodexSession`** (`sidecar/src/codex.ts`) implements the
   protocol on the app-server:
   - Berth's tools are the thread's dynamic tools, with the same names,
     descriptions and schemas. Codex calls back (`item/tool/call`), and the
     arguments are checked against the schemas before a tool runs. The round
     rules are the shared ones (`host.ts`): one terminal call, nudges, a stub
     summary.
   - Threads start with approval `never` and full access (§1.6), Berth's
     prompt as developer instructions, and the connector skills' folder as an
     extra skill root. Codex's own goals are off, and so are its subagents
     when Settings turns subagents off. Otherwise the user's Codex config
     applies.
   - Its items reach the app as raw events in the SDK's envelope
     (`codex-events.ts`), named as Claude Code's tools that do the same: a
     command is `Bash` (or `Read`, `Grep`, `ls`, as Codex parsed it); a file
     change is `Write` or `Edit` per file, its diff as the edit; Berth's tools
     are `mcp__berth__*`. So the transcript, the live card and Details need
     nothing new, and Details names the text "Codex". Each event's `uuid` is
     its turn's id.
   - A prompt sent mid-turn steers it (`turn/steer`). Interrupt interrupts the
     turn. A rewind resumes the thread and reverts it to the turn the rewind
     goes back to (`thread/revert`). `/compact` compacts the thread. A model or
     effort switch applies from the next turn (Codex takes them per turn).
     Codex's own question tool, if it asks, goes through the question card.
   - Context usage comes from Codex's token counts, against the model's
     window.
6. **Codex's models, plan limits and account are its own.** A Codex session
   reports them as Claude Code's do. The app keeps them apart
   (`settings.codex_models`, `codex_quota`, `codex_account`) and shows them
   for Codex conversations: the model picker, the usage ring's plan arc, the
   Codex row. A slot keeps a model and effort for Codex
   (`slots.codex_model`, `slots.codex_effort`) apart from Claude's; none is
   Codex's own default. The composer's chip reads "Codex · model · effort".
7. **What Codex doesn't do in Berth, Berth doesn't show for it**: Background
   and tasks, slash commands other than `/compact`, prompt suggestions, cost.
   Its own subagents show as tool steps in the parent's flow, without lanes.
   Codex workflows are Berth's own in Open from History; Codex's own threads
   aren't listed there. Renaming a slot doesn't rename the thread in Codex's
   history (a new thread takes the workflow's title).

## Consequences

- Protocol: `Agent::Codex`. No new messages: the session speaks the same
  protocol, and its binary is in its environment, not in a message.
- Migration: `slots.codex_model`, `slots.codex_effort`.
- Codex's version is a deliberate bump, like the SDK's. The devDependency
  pins it, and the app-server's types are checked against that version
  (`codex app-server generate-ts --experimental`; `sidecar/src/codex-types.ts`
  keeps the slice Berth reads).
- Tests run the real app-server against a scripted Responses API in a
  `CODEX_HOME` of their own: no account, no tokens, nothing in the user's
  Codex history (`sidecar/test/codex.test.ts`).
- Whatever Codex's protocol changes, only `sidecar/src/codex*.ts` follow.
