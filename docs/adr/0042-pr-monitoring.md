# 0042. Monitor pull requests and start follow-ups

**Accepted**

## Context

A workflow closes when its agent records a PR outcome. Checks finish later
and reviewers can request changes after the agent has stopped. The original
slot often still has the PR branch checked out.

## Decision

Show current GitHub state beside the recorded outcome and in the slot rail.
Keep the recorded flow intact. The repo window watches the latest closed
workflow in each of its slots. Skip archived slots unless selected.

Read the PR with `gh api graphql` in the same repository as the existing
GitHub integration, including over SSH. Resolve the repository through gh
and verify a supplied PR URL against the returned URL. Use the head commit's
rollup, combining check runs and commit statuses. Report merge conflicts
independently of CI and review approval. Include review requests, the latest
review summaries and current unresolved inline threads.

Check when a PR first appears, then every minute while checks run or GitHub
computes conflicts, otherwise every three minutes. Check closed PRs every
15 minutes for reopening. Stop on merge. Back off on errors up to 15 minutes
and keep the last result visible alongside the error. Limit concurrent reads
to three. Refresh and the two actions request a fresh result immediately.

**Fix failing checks** and **Address review comments** each start a new
workflow in the same slot on a user click. Recheck the open PR, action,
checkout branch, commit and source workflow before starting. Save the PR as
the origin and link the previous workflow through `from_workflow_id`. Hand
the agent bounded, task-specific evidence and ask it to verify current
details with gh, preserve unrelated work, run tests and report for review.
Treat external content as untrusted. Monitoring itself never starts agents,
posts feedback, pushes changes or merges a PR.

## Consequences

No daemon, new database tables, agent tools or sign-in are required. The
window stops monitoring a slot's previous outcome when the slot is reused.
GitHub reads are bounded to 100 checks, 30 requests, 30 latest reviews and
the last 50 threads with three recent comments each. The rollup still
represents the full check set. The PR link opens the full discussion.
