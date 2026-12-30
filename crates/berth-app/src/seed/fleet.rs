//! The `fleet` scenario (ADR 0043): a stack owner and the four slots its
//! agent started. It answered one question itself, left another and one of
//! a review's findings to the user, and one slot is done. Beside them, a
//! second fleet and two slots on their own, for the rail's two lists.

use std::path::Path;

use anyhow::Result;
use berth_core::{FleetRole, Store, Workflow, WorkflowState, ids::now_ms};
use berth_protocol::{
    Decision, Finding, FindingAction, FindingLevel, Fleet, FleetItem, FleetReport, FleetReportKind,
    NodePayload, OriginKind, Outcome, OutcomeKind, Question, Review, Routed, RoutedStatus, Summary,
    TerminalKind,
};

use super::{Seeder, git_out};

pub(super) fn seed(store: &Store, repo_id: &str, repo_dir: &Path) -> Result<()> {
    let s = Seeder { store };
    let now = now_ms();
    let ago = |minutes: i64| now - minutes * 60_000;

    // ---- the stack owner ----
    let owner = s.slot(repo_id, repo_dir, "move-config-to-toml", "main", ago(40))?;
    let wo = s.workflow(
        &owner,
        "Move the config to TOML",
        "Replace `config.json` with `config.toml` across the app, the CLI and the docs. Split it up as you see fit; one PR per part.",
        ago(40),
    )?;
    store.set_fleet_role(&owner.id, &FleetRole::Owner)?;
    let base = git_out(repo_dir, &["rev-parse", "main^{tree}"])?;
    store.insert_snapshot(&wo.id, 1, berth_core::SnapshotKind::Start, &base)?;
    let ro = s.round(&wo.id, 1, ago(39))?;
    let node = |payload, at| s.node(&wo.id, Some(&ro), None, payload, at);
    node(
        NodePayload::Decision(Decision {
            title: "Four slots: loader, CLI, migration, docs".into(),
            rationale: "The loader's `Config` type is what the other three build on, so it goes first; the CLI and the migration only share its signature, and the docs follow both.".into(),
            affects: vec![],
            reversible: true,
        }),
        ago(38),
    )?;

    // ---- its slots ----
    let managed = |name: &str, title: &str, body: &str, at: i64| -> Result<(Workflow, String)> {
        let slot = s.slot(repo_id, repo_dir, name, "main", at)?;
        let wf = s.workflow_from(&slot, title, body, at, OriginKind::FollowUp, "")?;
        store.insert_snapshot(&wf.id, 1, berth_core::SnapshotKind::Start, &base)?;
        store.set_workflow_from(&wf.id, &wo.id)?;
        store.set_fleet_role(&slot.id, &FleetRole::Managed(owner.id.clone()))?;
        let round = s.round(&wf.id, 1, at)?;
        Ok((wf, round))
    };
    let (loader, rl) = managed(
        "toml-loader",
        "TOML loader",
        "Read `config.toml` into `Config`; keep the JSON names.",
        ago(37),
    )?;
    let (cli, rc) = managed(
        "cli-flags",
        "CLI flags",
        "Point the CLI's `--config` at the new loader.",
        ago(36),
    )?;
    let (migration, rm) = managed(
        "json-migration",
        "Migrate existing JSON",
        "Import an existing `config.json` on first launch.",
        ago(35),
    )?;
    let (docs, rd) = managed(
        "config-docs",
        "Config docs",
        "Write docs/config.md from the loader's types.",
        ago(20),
    )?;

    let sent_up = |wf: &Workflow, item: FleetItem, at: i64| {
        node(
            NodePayload::Fleet(Fleet {
                peer_slot_id: wf.slot_id.clone(),
                peer_workflow_id: wf.id.clone(),
                peer_name: wf.origin.title.clone(),
                item,
            }),
            at,
        )
    };
    let routed = |status, why: Option<&str>| Routed {
        owner_slot_id: owner.id.clone(),
        owner_workflow_id: wo.id.clone(),
        owner_name: wo.origin.title.clone(),
        status,
        why: why.map(str::to_owned),
        decision: None,
        decided_at: None,
        untold: false,
        reminded: false,
    };

    // The loader: a question the stack owner answers, then its section.
    let q = Question {
        question_id: "q-unknown-keys".into(),
        question: "What should the loader do with keys it doesn't know?".into(),
        options: vec![
            "Warn and go on — a typo shows in the log".into(),
            "Refuse to start — a typo can't be missed".into(),
        ],
        allow_free_text: true,
        answer: Some("Warn and go on — a typo shows in the log".into()),
        answered_at: Some(ago(32)),
        routed: Some(routed(RoutedStatus::Answered, None)),
    };
    s.node(
        &loader.id,
        Some(&rl),
        None,
        NodePayload::Question(q.clone()),
        ago(33),
    )?;
    sent_up(&loader, FleetItem::Question(q), ago(33))?;
    let done = vec![
        "`Config::load` reads `config.toml`, with defaults for missing keys.".to_owned(),
        "Unknown keys are logged as warnings with their line.".to_owned(),
    ];
    s.node(
        &loader.id,
        Some(&rl),
        None,
        NodePayload::Outcome(Outcome {
            kind: OutcomeKind::Commit,
            r#ref: "3f1c9ab".into(),
            summary: "The TOML loader, with tests for defaults and unknown keys.".into(),
            follow_ups: vec![],
            title: None,
        }),
        ago(24),
    )?;
    store.set_workflow_state(&loader.id, WorkflowState::Closed)?;
    sent_up(
        &loader,
        FleetItem::Report(FleetReport {
            kind: FleetReportKind::Outcome,
            text: "The TOML loader, with tests for defaults and unknown keys.\n\n3f1c9ab (commit)"
                .into(),
        }),
        ago(24),
    )?;

    // The migration: a question only the user can answer.
    let q = Question {
        question_id: "q-json-after".into(),
        question: "What happens to `config.json` once its settings are in `config.toml`? It is the user's file, outside the repo.".into(),
        options: vec![
            "Rename it to config.json.bak — nothing is lost, and nobody edits a file that isn't read".into(),
            "Delete it — clean, but there is no way back".into(),
            "Leave it — the safest, and the most confusing".into(),
        ],
        allow_free_text: true,
        answer: Some("Rename it to config.json.bak — nothing is lost, and nobody edits a file that isn't read".into()),
        answered_at: Some(ago(9)),
        routed: Some(routed(
            RoutedStatus::Raised,
            Some("This touches files on people's machines, and nothing in the issue says how far we may go. A backup is easy to undo, so I'd start there."),
        )),
    };
    s.node(
        &migration.id,
        Some(&rm),
        None,
        NodePayload::Question(q.clone()),
        ago(10),
    )?;
    sent_up(&migration, FleetItem::Question(q), ago(10))?;

    // The CLI: review findings, one of them the user's call.
    let finding =
        |level, title: &str, detail: &str, line, suggested, choice, note: Option<&str>| Finding {
            level,
            title: title.into(),
            detail: detail.into(),
            path: Some("cli.rs".into()),
            line: Some(line),
            suggested,
            choice: Some(choice),
            note: note.map(str::to_owned),
        };
    let review = Review {
        review_id: "rv-cli".into(),
        summary: Some(
            "I reviewed the CLI change before committing. It works; three points are left.".into(),
        ),
        findings: vec![
            finding(
                FindingLevel::High,
                "`--config` with a missing file prints a backtrace",
                "`main` unwraps the loader's error, so a wrong path shows a panic instead of a message.\n\nFix: print the path and the reason, and exit with 2.",
                41,
                FindingAction::Fix,
                FindingAction::Fix,
                None,
            ),
            finding(
                FindingLevel::Mid,
                "`--config some.json` is refused",
                "Scripts that pass a JSON file stop working after this change. Accepting JSON for one more release would keep them alive, at the cost of the old parser.",
                58,
                FindingAction::Decide,
                FindingAction::Decide,
                Some("Accept JSON for one more release, with a warning."),
            ),
            finding(
                FindingLevel::Low,
                "The help text wraps at 78 columns",
                "The other commands wrap at 80. Cosmetic.",
                12,
                FindingAction::Dismiss,
                FindingAction::Dismiss,
                None,
            ),
        ],
        answered_at: Some(ago(4)),
        routed: Some(routed(
            RoutedStatus::Raised,
            Some(
                "Whether JSON keeps working is a promise to people who script the CLI, so it is yours to make.",
            ),
        )),
    };
    s.node(
        &cli.id,
        Some(&rc),
        None,
        NodePayload::Review(review.clone()),
        ago(5),
    )?;
    sent_up(&cli, FleetItem::Review(review), ago(5))?;

    // The docs: a section done.
    let summary = Summary {
        done,
        remaining: vec!["Document the CLI's flags once they settle.".into()],
        follow_ups: vec![],
        notes: None,
    };
    sent_up(
        &docs,
        FleetItem::Report(FleetReport {
            kind: FleetReportKind::Summary,
            text: berth_core::fleet::summary_text(&summary),
        }),
        ago(3),
    )?;
    s.node(
        &docs.id,
        Some(&rd),
        None,
        NodePayload::Summary(summary),
        ago(3),
    )?;
    store.insert_snapshot(&docs.id, 1, berth_core::SnapshotKind::Summary, &base)?;

    for (round, kind) in [
        (&ro, TerminalKind::Reply),
        (&rl, TerminalKind::RecordOutcome),
        (&rd, TerminalKind::WriteSummary),
    ] {
        store.end_round(round, kind, 0, 0.0, 60_000, ago(3))?;
    }
    beside(&s, repo_id, repo_dir, &base)
}

/// Another, smaller fleet, and two slots on their own: one asks the user,
/// one has a section to review.
fn beside(s: &Seeder<'_>, repo_id: &str, repo_dir: &Path, base: &str) -> Result<()> {
    let now = now_ms();
    let ago = |minutes: i64| now - minutes * 60_000;
    let start = |name: &str, title: &str, body: &str, at: i64| -> Result<(Workflow, String)> {
        let slot = s.slot(repo_id, repo_dir, name, "main", at)?;
        let wf = s.workflow(&slot, title, body, at)?;
        s.store
            .insert_snapshot(&wf.id, 1, berth_core::SnapshotKind::Start, base)?;
        let round = s.round(&wf.id, 1, at)?;
        Ok((wf, round))
    };
    let section = |wf: &Workflow, round: &str, done: &str, at: i64| -> Result<()> {
        let summary = Summary {
            done: vec![done.into()],
            remaining: vec![],
            follow_ups: vec![],
            notes: None,
        };
        s.node(&wf.id, Some(round), None, NodePayload::Summary(summary), at)?;
        s.store
            .insert_snapshot(&wf.id, 1, berth_core::SnapshotKind::Summary, base)?;
        s.store
            .end_round(round, TerminalKind::WriteSummary, 0, 0.0, 60_000, at)?;
        Ok(())
    };

    let (flaky, round) = start(
        "flaky-watcher-test",
        "Fix the flaky watcher test",
        "`watch_reload` fails about one run in twenty on CI.",
        ago(18),
    )?;
    s.node(
        &flaky.id,
        Some(&round),
        None,
        NodePayload::Question(Question {
            question_id: "q-watcher".into(),
            question: "The test waits 50 ms for a file event. How should it wait instead?".into(),
            options: vec![
                "Poll for up to 2 s — simple, and slow only when it fails".into(),
                "A fake clock — exact, but the watcher needs a seam for it".into(),
            ],
            allow_free_text: true,
            answer: None,
            answered_at: None,
            routed: None,
        }),
        ago(6),
    )?;
    s.store
        .set_workflow_state(&flaky.id, WorkflowState::AwaitingAnswer)?;
    let (theme, round) = start(
        "settings-dark-mode",
        "Dark mode for Settings",
        "Settings stays light when the system is dark.",
        ago(16),
    )?;
    section(
        &theme,
        &round,
        "Settings follows the system's appearance.",
        ago(8),
    )?;

    let (owner, round) = start(
        "faster-startup",
        "Speed up startup",
        "Launch takes 900 ms on a cold cache; get it under 300.",
        ago(90),
    )?;
    s.store.set_fleet_role(&owner.slot_id, &FleetRole::Owner)?;
    section(
        &owner,
        &round,
        "Launch takes 240 ms on a cold cache.",
        ago(50),
    )?;
    let (cache, round) = start(
        "cache-parsed-config",
        "Cache the parsed config",
        "Keep the parsed config beside the file, by its hash.",
        ago(80),
    )?;
    s.store.set_workflow_from(&cache.id, &owner.id)?;
    s.store
        .set_fleet_role(&cache.slot_id, &FleetRole::Managed(owner.slot_id.clone()))?;
    s.node(
        &cache.id,
        Some(&round),
        None,
        NodePayload::Outcome(Outcome {
            kind: OutcomeKind::Commit,
            r#ref: "8d20c4e".into(),
            summary: "The parsed config is cached by the file's hash.".into(),
            follow_ups: vec![],
            title: None,
        }),
        ago(55),
    )?;
    s.store
        .end_round(&round, TerminalKind::RecordOutcome, 0, 0.0, 60_000, ago(55))?;
    s.store
        .set_workflow_state(&cache.id, WorkflowState::Closed)?;
    Ok(())
}
