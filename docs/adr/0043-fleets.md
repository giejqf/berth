# ADR 0043: Fleets: a stack owner manages other slots

- Status: accepted
- Date: 2026-12-30
- Touches: AGENTS.md §1.7, §2, §3.1, §5.1, §5.2, §5.3, §6.3, §9, §10, §11, §13

## Context

Work that splits into parts runs best in several slots, but until now the user
was the one who held them together: approving each `request_slot`, answering
every slot's questions, deciding on every review, and carrying news between
them. Most of those answers follow from the task, which one agent already
knows. The few that don't still need the user, but a slot that stops until they
are back loses the time the split was meant to win.

## Decisions

1. **A slot can be a stack owner.** Its agent starts and manages other slots:
   its fleet. The part is the slot's (`slots.fleet`, `slots.owner_slot_id`), so it
   outlives a workflow and is kept on reuse. A slot is a stack owner, managed
   by one, or neither. Fleets don't nest: one agent answers for a slot, and the
   user has one place to look. The user makes and ends stack owners, and puts
   existing slots in a fleet or takes them out; no agent changes a part.
2. **A stack owner starts slots without asking.** `request_slot` from it makes
   the slot at once, managed by it, on Claude Code, and returns its number. What
   protects the user otherwise stays: a repo's own slot type still has to be
   trusted (ADR 0028). One that can't be made is a tool error and a toast. A
   managed slot has no `request_slot`; it tells its stack owner.
3. **Its messages always arrive.** Between a stack owner and its slots neither
   Settings' limit nor the loop guard (ADR 0032) holds a message. One to a slot
   that is still starting is delivered once its agent can read it; one to a
   closed workflow opens it again. A slot that waits for an answer is answered
   with `answer_slot`, not messaged: the call says so.
4. **What a managed slot asks goes to its stack owner first.** `ask_user` and
   `present_review` still suspend the slot's round (§5.3); the app brings the
   question or the findings to the stack owner as a turn, into its round if it
   works. `answer_slot` answers. The agent reads whose answer it got.
5. **Raising is not blocking.** When the call is the user's, the stack owner
   still answers with what it suggests, and says in `raise_to_user` what they
   have to decide. The slot goes on with the suggestion at once. The user keeps
   it or decides otherwise whenever they like. Keeping it tells nobody. Deciding
   otherwise reaches the slot as a message of the user's (its closed workflow
   opens again) and its stack owner as a report.
6. **A question never gets lost.** If the stack owner can't take it (not
   started, closed, failed, gone, on another agent), it is the user's, as without
   a fleet, and says why. So is one it held when it is interrupted, fails, closes
   its workflow, is stopped or destroyed, is rewound to before it, leaves the
   fleet, or Berth restarts. A stack owner that ends its round with slots waiting
   is reminded once; what it leaves again goes to the user. The user can take a
   question over any time (**Answer it yourself**).
7. **What slots finish is reported up by the app.** Summaries, outcomes and
   failures reach the stack owner as turns without the slot's agent doing
   anything, and so do replies, except in rounds the user wrote to the agent in:
   those answer the user. A changed decision isn't such a round. So the stack
   owner ends its round while they work instead of polling, and the next report
   wakes it.
8. **Each flow tells its side.** The slot's Question or Review node carries
   `routed`: who has it, what they said, what the user decided. The stack owner's
   flow has a `Fleet` node with a copy, and one for each report.
9. **A part is told as news.** Claude Code keeps the system prompt a
   conversation began with, so a changed part restarts the session once it is
   quiet and leads its next turn (`fleet_news`). `workflows.fleet_told` is what the
   conversation was last told.
10. **Claude Code only, for now.** Codex and Pi conversations can't join a fleet,
    and a fleet's slot can't change its agent.

11. **The rail keeps fleets apart.** Grouped by state among the other slots, a
    fleet's slots were scattered over the rail, and those the user works with
    themselves were hard to find. So the rail has two lists, Slots and Fleets, and
    a fleet stands together in the second: the stack owner, its slots under it, in
    number order, which doesn't change as they work. The rail shows the list the
    selected slot is in; a dot on the other's name says something there waits for
    the user. A fleet folds to its stack owner's row, which then stands for it: how
    many slots it has, and a dot when one of them needs the user.

## Consequences

- What the stack owner raised counts on the stack owner alone, so a fleet asks for
  the user in one row. A question it is answering is work under way.
- With one list shown at a time, what the other one needs is a dot, not a row.
  ⌘⇧A still goes to the first slot that needs the user, in either.
- A changed decision can arrive after the slot built on the suggestion. The
  agents are told to keep such work easy to change; undoing it costs a round.
- Berth sets no limit on how many slots a stack owner starts. Each is a session
  that spends tokens, and the band under its header shows them all.
- A managed slot starts from the base branch, as other slots do. Basing one on
  another slot's branch isn't offered.
