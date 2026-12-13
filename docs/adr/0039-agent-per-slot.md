# ADR 0039: An agent per slot, and handing a conversation over

- Status: accepted
- Date: 2026-12-13
- Touches: AGENTS.md §1.2, §2, §5.1, §11; amends ADR 0038 decision 2

## Context

With Codex (ADR 0038) a conversation kept the agent it started on. The model
and effort are already the slot's (ADR 0007), changed any time from the
composer's chip. The user wants the agent chosen the same way, per slot, and
to switch it in the middle of the work: when one agent's plan limit runs out,
or when the other suits the next step better.

A conversation can't move between agents' sessions: Claude Code's
transcript means nothing to Codex, and the other way round. What both agents
can read is Berth's own flow: the origin, the user's messages, the decisions,
the questions and their answers, the summaries, the replies and the outcome.

## Decisions

1. **A slot's agent is its conversation's.** Agent, model and effort
   (⌘⇧M, the composer's chip) has an Agent row above the model: Claude Code
   (or Pi, as Settings › Model provider has it) or Codex. Each agent keeps its
   own model and effort for the slot (ADR 0038), and the list switches with
   the row. There is no slot column for the agent: it is the slot's latest
   workflow's (`workflows.agent`). A new conversation in a reused slot starts
   on that agent unless New workflow picks the other.
2. **Changing it hands the conversation over.** The old agent's session
   stops and is forgotten (`claude_session_id`, a pending rewind, the
   context). A `Handover { from, to }` node marks the place in the flow, and
   the next prompt starts a fresh session of the new agent. That prompt is
   led by a note (`prompt::handover_note`): who the conversation comes from,
   that the checkout is as that agent left it (check `git status` and
   `git diff`), and the flow so far as the user followed it. Each item is
   kept to 1,500 characters and the whole to about 24,000; when it runs
   longer, the origin and the latest items stay. The old agent's transcript
   stays in Details.
3. **Not while the agent works, nor while a question or review waits on
   it.** Those belong to the old agent's session. The Agent row says so and
   stays locked. Codex runs only in slots on this Mac, so a slot type whose
   agent runs inside offers Claude Code alone.
4. **A rewind goes back no further than the latest handover.** The agent
   before it has no session here any more. Rewinding to the first message
   after the handover starts the new agent afresh, told the flow again.
5. **Switching back before anything happened undoes it.** If no prompt or
   round came after a handover, switching back removes the marker and takes
   up the old agent's session (and a rewind it had pending) again. The
   Handover node keeps them for that.
6. Messages from other slots after a handover start the new agent with their
   own text. The flow comes with the user's next prompt.

## Consequences

- Protocol: `Handover` node (`from`, `to`, optional `session` and
  `resume_at`). `session.start` is unchanged: the new agent's session starts
  as any first one does.
- No migration: the agent stays `workflows.agent`, now changed by a
  handover too.
- The notes that lead a prompt (after a rewind, a reopen, a handover) count
  a round that ended on a reply as a prompt the agent read. Before, they came
  again after every reply.
