//! SQLite persistence (AGENTS.md §9). One database, embedded migrations.

use std::path::Path;

use berth_protocol::{
    CollectResults, DiffPreset, DiffSide, NodeKind, NodePayload, Origin, TerminalKind,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::{CoreError, Result};
use crate::fleet::FleetRole;
use crate::ids::{new_id, now_ms};
use crate::model::{
    Branch, BranchState, ConnectorRow, Dropped, GhEntityRow, ManualStatus, MessagePeer, Node,
    RawEventRow, Repo, ReviewCommentRow, Round, Slot, SlotState, Snapshot, SnapshotKind,
    ViewedFile, Workflow, WorkflowFacts, WorkflowState, WorkflowView,
};

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_slot_custom_name.sql"),
    include_str!("../migrations/0003_slot_agent.sql"),
    include_str!("../migrations/0004_workflow_resume_at.sql"),
    include_str!("../migrations/0005_workflow_opened_at.sql"),
    include_str!("../migrations/0006_slot_window.sql"),
    include_str!("../migrations/0007_workflow_context.sql"),
    include_str!("../migrations/0008_turn_uuids.sql"),
    include_str!("../migrations/0009_message_hops.sql"),
    include_str!("../migrations/0010_slot_numbers.sql"),
    include_str!("../migrations/0011_workflow_status.sql"),
    include_str!("../migrations/0012_viewed_files.sql"),
    include_str!("../migrations/0013_workflow_from.sql"),
    include_str!("../migrations/0014_workflow_agent.sql"),
    include_str!("../migrations/0015_slot_codex.sql"),
    include_str!("../migrations/0016_fleet.sql"),
];

pub struct Store {
    conn: Connection,
}

fn corrupt(what: &'static str, value: impl Into<String>) -> CoreError {
    CoreError::Corrupt {
        what,
        value: value.into(),
    }
}

fn not_found(kind: &'static str, id: &str) -> CoreError {
    CoreError::NotFound {
        kind,
        id: id.to_owned(),
    }
}

/// The setting that says a stack owner's fleet is folded in the rail.
fn fold_key(slot_id: &str) -> String {
    format!("fleet_folded:{slot_id}")
}

fn u32_col(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

const SLOT_COLS: &str = "id, repo_id, type, name, state, state_detail, checkout_path, placement, branch, base_ref, created_at, custom_name, model, effort, number, codex_model, codex_effort";
const WORKFLOW_COLS: &str = "id, slot_id, origin_json, state, claude_session_id, section_no, total_cost_usd, \
                             last_error, created_at, closed_at";
const ROUND_COLS: &str = "id, workflow_id, section_no, started_at, ended_at, terminal_kind, nudges, cost_usd, duration_ms";
const BRANCH_COLS: &str = "id, workflow_id, spawn_round_id, collect_round_id, parent_branch_id, \
                           parent_tool_use_id, agent_name, description, parallel_group, status, spawned_at, \
                           collected_at, cost_usd, spawn_tree, collect_tree, result_json";
const NODE_COLS: &str = "id, workflow_id, round_id, branch_id, seq, kind, payload_json, raw_first, raw_last, created_at";
const COMMENT_COLS: &str = "id, workflow_id, from_snapshot, to_snapshot, preset, path, side, line, body, \
                            sent_in_node, posted_to_pr, created_at";

fn slot_row(r: &Row<'_>) -> rusqlite::Result<(Slot, String)> {
    let state: String = r.get(4)?;
    let effort: Option<String> = r.get(13)?;
    let codex_effort: Option<String> = r.get(16)?;
    Ok((
        Slot {
            id: r.get(0)?,
            repo_id: r.get(1)?,
            slot_type: r.get(2)?,
            name: r.get(3)?,
            state: SlotState::Failed,
            state_detail: r.get(5)?,
            checkout_path: r.get(6)?,
            placement: r.get(7)?,
            branch: r.get(8)?,
            base_ref: r.get(9)?,
            created_at: r.get(10)?,
            custom_name: r.get(11)?,
            model: r.get(12)?,
            // An effort this version doesn't know falls back to the default.
            effort: effort.as_deref().and_then(berth_protocol::Effort::parse),
            number: r.get(14)?,
            codex_model: r.get(15)?,
            codex_effort: codex_effort
                .as_deref()
                .and_then(berth_protocol::Effort::parse),
        },
        state,
    ))
}

fn finish_slot((mut slot, state): (Slot, String)) -> Result<Slot> {
    slot.state = SlotState::parse(&state).ok_or_else(|| corrupt("slot state", state))?;
    Ok(slot)
}

type WorkflowRaw = (
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    f64,
    Option<String>,
    i64,
    Option<i64>,
);

fn workflow_row(r: &Row<'_>) -> rusqlite::Result<WorkflowRaw> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
    ))
}

fn finish_workflow(raw: WorkflowRaw) -> Result<Workflow> {
    let (
        id,
        slot_id,
        origin_json,
        state,
        claude_session_id,
        section_no,
        total_cost_usd,
        last_error,
        created_at,
        closed_at,
    ) = raw;
    Ok(Workflow {
        origin: serde_json::from_str::<Origin>(&origin_json)?,
        state: WorkflowState::parse(&state).ok_or_else(|| corrupt("workflow state", state))?,
        id,
        slot_id,
        claude_session_id,
        section_no: u32_col(section_no),
        total_cost_usd,
        last_error,
        created_at,
        closed_at,
    })
}

fn round_row(r: &Row<'_>) -> rusqlite::Result<(Round, Option<String>)> {
    Ok((
        Round {
            id: r.get(0)?,
            workflow_id: r.get(1)?,
            section_no: u32_col(r.get(2)?),
            started_at: r.get(3)?,
            ended_at: r.get(4)?,
            terminal_kind: None,
            nudges: u32_col(r.get(6)?),
            cost_usd: r.get(7)?,
            duration_ms: r.get(8)?,
        },
        r.get(5)?,
    ))
}

fn finish_round((mut round, kind): (Round, Option<String>)) -> Result<Round> {
    round.terminal_kind = match kind {
        Some(k) => Some(TerminalKind::parse(&k).ok_or_else(|| corrupt("terminal kind", k))?),
        None => None,
    };
    Ok(round)
}

fn branch_row(r: &Row<'_>) -> rusqlite::Result<(Branch, String, Option<String>)> {
    Ok((
        Branch {
            id: r.get(0)?,
            workflow_id: r.get(1)?,
            spawn_round_id: r.get(2)?,
            collect_round_id: r.get(3)?,
            parent_branch_id: r.get(4)?,
            parent_tool_use_id: r.get(5)?,
            agent_name: r.get(6)?,
            description: r.get(7)?,
            parallel_group: r.get(8)?,
            status: BranchState::Running,
            spawned_at: r.get(10)?,
            collected_at: r.get(11)?,
            cost_usd: r.get(12)?,
            spawn_tree: r.get(13)?,
            collect_tree: r.get(14)?,
            result: None,
        },
        r.get(9)?,
        r.get(15)?,
    ))
}

fn finish_branch((mut b, status, result): (Branch, String, Option<String>)) -> Result<Branch> {
    b.status = BranchState::parse(&status).ok_or_else(|| corrupt("branch status", status))?;
    b.result = match result {
        Some(json) => Some(serde_json::from_str::<CollectResults>(&json)?),
        None => None,
    };
    Ok(b)
}

type NodeRaw = (
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
    String,
    String,
    Option<i64>,
    Option<i64>,
    i64,
);

fn node_row(r: &Row<'_>) -> rusqlite::Result<NodeRaw> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
    ))
}

fn finish_node(raw: NodeRaw) -> Result<Node> {
    let (
        id,
        workflow_id,
        round_id,
        branch_id,
        seq,
        kind,
        payload_json,
        raw_first,
        raw_last,
        created_at,
    ) = raw;
    let kind = NodeKind::parse(&kind).ok_or_else(|| corrupt("node kind", kind))?;
    Ok(Node {
        payload: NodePayload::from_parts(kind, &payload_json)?,
        id,
        workflow_id,
        round_id,
        branch_id,
        seq,
        raw_first,
        raw_last,
        created_at,
    })
}

fn snapshot_row(r: &Row<'_>) -> rusqlite::Result<(Snapshot, String)> {
    Ok((
        Snapshot {
            id: r.get(0)?,
            workflow_id: r.get(1)?,
            section_no: u32_col(r.get(2)?),
            kind: SnapshotKind::Start,
            tree_sha: r.get(4)?,
            created_at: r.get(5)?,
        },
        r.get(3)?,
    ))
}

fn finish_snapshot((mut s, kind): (Snapshot, String)) -> Result<Snapshot> {
    s.kind = SnapshotKind::parse(&kind).ok_or_else(|| corrupt("snapshot kind", kind))?;
    Ok(s)
}

type CommentRaw = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    Option<String>,
    bool,
    i64,
);

fn comment_row(r: &Row<'_>) -> rusqlite::Result<CommentRaw> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
    ))
}

fn finish_comment(raw: CommentRaw) -> Result<ReviewCommentRow> {
    let (
        id,
        workflow_id,
        from_snapshot,
        to_snapshot,
        preset,
        path,
        side,
        line,
        body,
        sent_in_node,
        posted_to_pr,
        created_at,
    ) = raw;
    let preset: DiffPreset = serde_json::from_value(serde_json::Value::String(preset))?;
    let side: DiffSide = serde_json::from_value(serde_json::Value::String(side))?;
    Ok(ReviewCommentRow {
        id,
        workflow_id,
        from_snapshot,
        to_snapshot,
        preset,
        path,
        side,
        line: u32_col(line),
        body,
        sent_in_node,
        posted_to_pr,
        created_at,
    })
}

fn collect<T, R>(
    rows: impl Iterator<Item = rusqlite::Result<R>>,
    finish: impl Fn(R) -> Result<T>,
) -> Result<Vec<T>> {
    rows.map(|r| finish(r?)).collect()
}

/// Fields for a new review comment.
#[derive(Debug, Clone)]
pub struct NewReviewComment {
    pub workflow_id: String,
    pub from_snapshot: String,
    pub to_snapshot: String,
    pub preset: DiffPreset,
    pub path: String,
    pub side: DiffSide,
    pub line: u32,
    pub body: String,
}

/// Fields for a new raw event row.
#[derive(Debug, Clone)]
pub struct NewRawEvent<'a> {
    pub workflow_id: &'a str,
    pub round_id: Option<&'a str>,
    pub branch_id: Option<&'a str>,
    pub seq: i64,
    pub kind: &'a str,
    pub json: &'a str,
}

impl Store {
    /// Open (creating if needed) and migrate.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let applied = usize::try_from(version).unwrap_or(0);
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(
                None,
                "user_version",
                i64::try_from(i + 1).unwrap_or(i64::MAX),
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Run `f` in a transaction.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    // ---- repos ----

    /// Find or create the repo at `path`.
    pub fn upsert_repo(&self, path: &Path) -> Result<Repo> {
        if let Some(repo) = self.repo_by_path(path)? {
            return Ok(repo);
        }
        let repo = Repo {
            id: new_id(),
            path: path.to_path_buf(),
            default_slot_type: None,
            created_at: now_ms(),
        };
        self.conn.execute(
            "INSERT INTO repos (id, path, default_slot_type, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                repo.id,
                repo.path.to_string_lossy(),
                repo.default_slot_type,
                repo.created_at
            ],
        )?;
        Ok(repo)
    }

    pub fn repo_by_path(&self, path: &Path) -> Result<Option<Repo>> {
        self.conn
            .query_row(
                "SELECT id, path, default_slot_type, created_at FROM repos WHERE path = ?1",
                [path.to_string_lossy()],
                |r| {
                    Ok(Repo {
                        id: r.get(0)?,
                        path: r.get::<_, String>(1)?.into(),
                        default_slot_type: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn repo(&self, id: &str) -> Result<Repo> {
        self.conn
            .query_row(
                "SELECT id, path, default_slot_type, created_at FROM repos WHERE id = ?1",
                [id],
                |r| {
                    Ok(Repo {
                        id: r.get(0)?,
                        path: r.get::<_, String>(1)?.into(),
                        default_slot_type: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| not_found("repo", id))
    }

    pub fn set_repo_default_slot(&self, id: &str, slot_type: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE repos SET default_slot_type = ?2 WHERE id = ?1",
            params![id, slot_type],
        )?;
        Ok(())
    }

    // ---- slots ----

    /// Insert slot `s`, numbering it first when it has no number yet: the
    /// lowest one no other live slot of its repo holds.
    pub fn insert_slot(&self, s: &mut Slot) -> Result<()> {
        if s.number == 0 {
            s.number = self.free_slot_number(&s.repo_id)?;
        }
        self.conn.execute(
            &format!("INSERT INTO slots ({SLOT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"),
            params![
                s.id,
                s.repo_id,
                s.slot_type,
                s.name,
                s.state.as_str(),
                s.state_detail,
                s.checkout_path,
                s.placement,
                s.branch,
                s.base_ref,
                s.created_at,
                s.custom_name,
                s.model,
                s.effort.map(berth_protocol::Effort::as_str),
                s.number,
                s.codex_model,
                s.codex_effort.map(berth_protocol::Effort::as_str)
            ],
        )?;
        Ok(())
    }

    fn free_slot_number(&self, repo_id: &str) -> Result<u32> {
        let mut stmt = self.conn.prepare(
            "SELECT number FROM slots WHERE repo_id = ?1 AND state != 'destroyed' AND number > 0",
        )?;
        let taken = stmt
            .query_map([repo_id], |r| r.get::<_, u32>(0))?
            .collect::<rusqlite::Result<std::collections::HashSet<u32>>>()?;
        Ok((1..).find(|n| !taken.contains(n)).unwrap_or(1))
    }

    pub fn slot(&self, id: &str) -> Result<Slot> {
        let raw = self
            .conn
            .query_row(
                &format!("SELECT {SLOT_COLS} FROM slots WHERE id = ?1"),
                [id],
                slot_row,
            )
            .optional()?
            .ok_or_else(|| not_found("slot", id))?;
        finish_slot(raw)
    }

    /// Slots of a repo that are not destroyed, oldest first.
    pub fn live_slots(&self, repo_id: &str) -> Result<Vec<Slot>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SLOT_COLS} FROM slots WHERE repo_id = ?1 AND state != 'destroyed' ORDER BY created_at"
        ))?;
        collect(stmt.query_map([repo_id], slot_row)?, finish_slot)
    }

    /// The window that shows the slot (ADR 0011).
    pub fn slot_window(&self, slot_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT window_id FROM slots WHERE id = ?1",
                [slot_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_slot_window(&self, slot_id: &str, window_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE slots SET window_id = ?2 WHERE id = ?1",
            params![slot_id, window_id],
        )?;
        Ok(())
    }

    /// What the slot is in a fleet (ADR 0043). One whose stack owner is gone
    /// is in none.
    pub fn fleet_role(&self, slot_id: &str) -> Result<FleetRole> {
        let row: Option<(bool, Option<String>)> = self
            .conn
            .query_row(
                "SELECT s.fleet, o.id FROM slots s LEFT JOIN slots o ON o.id = s.owner_slot_id \
                 AND o.fleet = 1 AND o.state != 'destroyed' WHERE s.id = ?1",
                [slot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((true, _)) => FleetRole::Owner,
            Some((false, Some(owner))) => FleetRole::Managed(owner),
            _ => FleetRole::None,
        })
    }

    /// Set what the slot is in a fleet. One that stops being a stack owner
    /// lets go of the slots it managed.
    pub fn set_fleet_role(&self, slot_id: &str, role: &FleetRole) -> Result<()> {
        self.conn.execute(
            "UPDATE slots SET fleet = ?2, owner_slot_id = ?3 WHERE id = ?1",
            params![slot_id, role.is_owner(), role.owner()],
        )?;
        if !role.is_owner() {
            self.conn.execute(
                "UPDATE slots SET owner_slot_id = NULL WHERE owner_slot_id = ?1",
                [slot_id],
            )?;
            self.fold_fleet(slot_id, false)?;
        }
        Ok(())
    }

    /// Whether the user folded this stack owner's fleet in the rail.
    pub fn fleet_folded(&self, slot_id: &str) -> Result<bool> {
        Ok(self.setting(&fold_key(slot_id))?.is_some())
    }

    /// Fold this stack owner's fleet in the rail, or open it.
    pub fn fold_fleet(&self, slot_id: &str, folded: bool) -> Result<()> {
        if folded {
            self.set_setting(&fold_key(slot_id), "1")
        } else {
            self.delete_setting(&fold_key(slot_id))
        }
    }

    /// What the workflow's conversation was last told of its slot's part in
    /// a fleet ([`crate::fleet::Standing::key`]).
    pub fn fleet_told(&self, workflow_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT fleet_told FROM workflows WHERE id = ?1",
                [workflow_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_fleet_told(&self, workflow_id: &str, told: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET fleet_told = ?2 WHERE id = ?1",
            params![workflow_id, told],
        )?;
        Ok(())
    }

    /// A rewind may have dropped what the conversation was told of its part
    /// in a fleet: its next session says it again.
    pub(crate) fn forget_fleet_told(&self, workflow_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET fleet_told = '' WHERE id = ?1 AND fleet_told IS NOT NULL",
            [workflow_id],
        )?;
        Ok(())
    }

    /// The live slots a stack owner manages, by number.
    pub fn managed_slots(&self, owner_slot_id: &str) -> Result<Vec<Slot>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SLOT_COLS} FROM slots WHERE owner_slot_id = ?1 AND state != 'destroyed' ORDER BY number"
        ))?;
        collect(stmt.query_map([owner_slot_id], slot_row)?, finish_slot)
    }

    /// Every slot of window `from` goes to window `into`.
    pub fn merge_windows(&self, repo_id: &str, from: &str, into: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE slots SET window_id = ?3 WHERE repo_id = ?1 AND window_id = ?2",
            params![repo_id, from, into],
        )?;
        Ok(())
    }

    /// The repo's windows, in the order their first slots were created; slots
    /// without one (made before windows were) join the first, or `fallback`.
    pub fn repo_windows(&self, repo_id: &str, fallback: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT window_id FROM slots WHERE repo_id = ?1 AND state != 'destroyed' \
             AND window_id IS NOT NULL GROUP BY window_id ORDER BY MIN(created_at)",
        )?;
        let mut windows = stmt
            .query_map([repo_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let first = windows
            .first()
            .cloned()
            .unwrap_or_else(|| fallback.to_owned());
        self.conn.execute(
            "UPDATE slots SET window_id = ?2 WHERE repo_id = ?1 AND window_id IS NULL",
            params![repo_id, first],
        )?;
        if windows.is_empty() {
            windows.push(first);
        }
        Ok(windows)
    }

    /// Move a slot along its lifecycle (§6.3); rejects invalid edges.
    pub fn transition_slot(&self, id: &str, to: SlotState, detail: Option<&str>) -> Result<Slot> {
        let slot = self.slot(id)?;
        if slot.state != to && !slot.state.can_transition(to) {
            return Err(CoreError::InvalidTransition(format!(
                "slot {id}: {} -> {to}",
                slot.state
            )));
        }
        self.conn.execute(
            "UPDATE slots SET state = ?2, state_detail = ?3 WHERE id = ?1",
            params![id, to.as_str(), detail],
        )?;
        self.slot(id)
    }

    /// Rename the slot, or with `None` go back to showing its workflow's title.
    pub fn set_slot_custom_name(&self, id: &str, name: Option<&str>) -> Result<Slot> {
        let n = self.conn.execute(
            "UPDATE slots SET custom_name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        if n == 0 {
            return Err(not_found("slot", id));
        }
        self.slot(id)
    }

    /// The slot's agent model and effort (`None`: the default).
    pub fn set_slot_agent(
        &self,
        id: &str,
        model: Option<&str>,
        effort: Option<berth_protocol::Effort>,
    ) -> Result<Slot> {
        let n = self.conn.execute(
            "UPDATE slots SET model = ?2, effort = ?3 WHERE id = ?1",
            params![id, model, effort.map(berth_protocol::Effort::as_str)],
        )?;
        if n == 0 {
            return Err(not_found("slot", id));
        }
        self.slot(id)
    }

    /// The slot's model and effort for Codex conversations (ADR 0038;
    /// `None`: Codex's default).
    pub fn set_slot_codex(
        &self,
        id: &str,
        model: Option<&str>,
        effort: Option<berth_protocol::Effort>,
    ) -> Result<Slot> {
        let n = self.conn.execute(
            "UPDATE slots SET codex_model = ?2, codex_effort = ?3 WHERE id = ?1",
            params![id, model, effort.map(berth_protocol::Effort::as_str)],
        )?;
        if n == 0 {
            return Err(not_found("slot", id));
        }
        self.slot(id)
    }

    /// The branch the checkout is on (a reused slot may have moved).
    pub fn set_slot_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE slots SET branch = ?2 WHERE id = ?1",
            params![id, branch],
        )?;
        Ok(())
    }

    pub fn set_slot_checkout(&self, id: &str, path: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE slots SET checkout_path = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(())
    }

    // ---- workflows ----

    pub fn insert_workflow(&self, w: &Workflow) -> Result<()> {
        self.conn.execute(
            &format!("INSERT INTO workflows ({WORKFLOW_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
            params![
                w.id,
                w.slot_id,
                serde_json::to_string(&w.origin)?,
                w.state.as_str(),
                w.claude_session_id,
                w.section_no,
                w.total_cost_usd,
                w.last_error,
                w.created_at,
                w.closed_at
            ],
        )?;
        Ok(())
    }

    pub fn workflow(&self, id: &str) -> Result<Workflow> {
        let raw = self
            .conn
            .query_row(
                &format!("SELECT {WORKFLOW_COLS} FROM workflows WHERE id = ?1"),
                [id],
                workflow_row,
            )
            .optional()?
            .ok_or_else(|| not_found("workflow", id))?;
        finish_workflow(raw)
    }

    /// All workflows of a slot, oldest first.
    /// The slot's workflows in the order it hosted them: created there, or
    /// opened there from the history (ADR 0010). The last is the one it shows.
    pub fn workflows_for_slot(&self, slot_id: &str) -> Result<Vec<Workflow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_COLS} FROM workflows WHERE slot_id = ?1 \
             ORDER BY COALESCE(opened_at, created_at), opened_at IS NOT NULL, rowid"
        ))?;
        collect(stmt.query_map([slot_id], workflow_row)?, finish_workflow)
    }

    /// Every workflow of the repo's slots, destroyed ones included, with its
    /// slot: the Berth side of the history (ADR 0010).
    pub fn repo_workflows(&self, repo_id: &str) -> Result<Vec<(Workflow, Slot)>> {
        let mut out = Vec::new();
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SLOT_COLS} FROM slots WHERE repo_id = ?1 ORDER BY created_at"
        ))?;
        let slots = collect(stmt.query_map([repo_id], slot_row)?, finish_slot)?;
        for slot in slots {
            for wf in self.workflows_for_slot(&slot.id)? {
                out.push((wf, slot.clone()));
            }
        }
        Ok(out)
    }

    /// Host `workflow_id` in `slot_id` from now on (opened from the history).
    pub fn move_workflow(&self, workflow_id: &str, slot_id: &str, at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET slot_id = ?2, opened_at = ?3 WHERE id = ?1",
            params![workflow_id, slot_id, at],
        )?;
        Ok(())
    }

    /// Forget section `section_no`'s snapshots of `kind`.
    pub fn delete_snapshots(
        &self,
        workflow_id: &str,
        section_no: u32,
        kind: SnapshotKind,
    ) -> Result<()> {
        self.conn.execute(
            "DELETE FROM snapshots WHERE workflow_id = ?1 AND section_no = ?2 AND kind = ?3",
            params![workflow_id, section_no, kind.as_str()],
        )?;
        Ok(())
    }

    /// The slot's open workflow; a slot hosts at most one (§2).
    pub fn active_workflow(&self, slot_id: &str) -> Result<Option<Workflow>> {
        Ok(self
            .workflows_for_slot(slot_id)?
            .into_iter()
            .rev()
            .find(|w| w.state.is_open()))
    }

    /// Open workflows across all repos (for resume after restart).
    pub fn open_workflows(&self) -> Result<Vec<Workflow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_COLS} FROM workflows WHERE state != 'closed' ORDER BY created_at"
        ))?;
        collect(stmt.query_map([], workflow_row)?, finish_workflow)
    }

    pub fn set_workflow_state(&self, id: &str, state: WorkflowState) -> Result<()> {
        let closed_at = (state == WorkflowState::Closed).then(now_ms);
        self.conn.execute(
            "UPDATE workflows SET state = ?2, closed_at = COALESCE(?3, closed_at) WHERE id = ?1",
            params![id, state.as_str(), closed_at],
        )?;
        Ok(())
    }

    /// Where a rewound conversation resumes (ADR 0009); `None` once it has.
    pub fn workflow_resume_at(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT resume_at FROM workflows WHERE id = ?1", [id], |r| {
                r.get(0)
            })?)
    }

    /// Where the next session resumes; clearing it clears the turn it drops too.
    pub fn set_workflow_resume_at(&self, id: &str, at: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET resume_at = ?2, \
             resume_drops = CASE WHEN ?2 IS NULL THEN NULL ELSE resume_drops END WHERE id = ?1",
            params![id, at],
        )?;
        Ok(())
    }

    /// The one turn a pending rewind drops, when it is exactly one (ADR 0016).
    pub fn workflow_resume_drops(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row(
            "SELECT resume_drops FROM workflows WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn set_workflow_resume_drops(&self, id: &str, turn: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET resume_drops = ?2 WHERE id = ?1",
            params![id, turn],
        )?;
        Ok(())
    }

    /// The agent the workflow's conversation runs on (ADR 0033).
    pub fn workflow_agent(&self, id: &str) -> Result<berth_protocol::Agent> {
        let agent: String =
            self.conn
                .query_row("SELECT agent FROM workflows WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
        Ok(berth_protocol::Agent::parse(&agent))
    }

    /// Set when the workflow's first session starts.
    pub fn set_workflow_agent(&self, id: &str, agent: berth_protocol::Agent) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET agent = ?2 WHERE id = ?1",
            params![id, agent.as_str()],
        )?;
        Ok(())
    }

    /// The uuid of the user message that opened round `id`, when Berth sent one.
    pub fn round_turn(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT turn_uuid FROM rounds WHERE id = ?1", [id], |r| {
                r.get(0)
            })?)
    }

    pub fn set_round_turn(&self, id: &str, turn: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE rounds SET turn_uuid = ?2 WHERE id = ?1",
            params![id, turn],
        )?;
        Ok(())
    }

    /// How many agent messages in a row reached round `id` (ADR 0021).
    pub fn round_hop(&self, id: &str) -> Result<u32> {
        let hop: i64 = self
            .conn
            .query_row("SELECT hop FROM rounds WHERE id = ?1", [id], |r| r.get(0))?;
        Ok(u32::try_from(hop).unwrap_or(0))
    }

    /// A message `hop` long woke or joined round `id`: it keeps the highest.
    pub fn raise_round_hop(&self, id: &str, hop: u32) -> Result<()> {
        self.conn.execute(
            "UPDATE rounds SET hop = MAX(hop, ?2) WHERE id = ?1",
            params![id, hop],
        )?;
        Ok(())
    }

    /// Back open after a rewind dropped its Outcome.
    pub fn reopen_workflow(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET state = ?2, closed_at = NULL WHERE id = ?1",
            params![id, WorkflowState::Idle.as_str()],
        )?;
        Ok(())
    }

    /// Remove one node (a handover undone, ADR 0039).
    pub fn delete_node(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM nodes WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// The workflow's session is gone (handed to another agent, ADR 0039):
    /// the next one starts fresh, with no rewind pending and no context yet.
    pub fn forget_session(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET claude_session_id = NULL, resume_at = NULL, resume_drops = NULL, context_json = NULL WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    pub fn set_claude_session(&self, id: &str, session: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET claude_session_id = ?2 WHERE id = ?1",
            params![id, session],
        )?;
        Ok(())
    }

    pub fn set_workflow_error(&self, id: &str, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET last_error = ?2 WHERE id = ?1",
            params![id, error],
        )?;
        Ok(())
    }

    pub fn set_workflow_cost(&self, id: &str, total_usd: f64) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET total_cost_usd = ?2 WHERE id = ?1",
            params![id, total_usd],
        )?;
        Ok(())
    }

    /// The context window its session last reported (ADR 0014).
    pub fn workflow_context(&self, id: &str) -> Result<Option<crate::ContextUsage>> {
        let json: Option<String> = self.conn.query_row(
            "SELECT context_json FROM workflows WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn set_workflow_context(&self, id: &str, context: &crate::ContextUsage) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET context_json = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(context)?],
        )?;
        Ok(())
    }

    pub fn set_section_no(&self, id: &str, section_no: u32) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET section_no = ?2 WHERE id = ?1",
            params![id, section_no],
        )?;
        Ok(())
    }

    // ---- rounds ----

    pub fn insert_round(
        &self,
        workflow_id: &str,
        section_no: u32,
        started_at: i64,
    ) -> Result<Round> {
        let round = Round {
            id: new_id(),
            workflow_id: workflow_id.to_owned(),
            section_no,
            started_at,
            ended_at: None,
            terminal_kind: None,
            nudges: 0,
            cost_usd: 0.0,
            duration_ms: None,
        };
        self.conn.execute(
            "INSERT INTO rounds (id, workflow_id, section_no, started_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                round.id,
                round.workflow_id,
                round.section_no,
                round.started_at
            ],
        )?;
        Ok(round)
    }

    pub fn end_round(
        &self,
        id: &str,
        kind: TerminalKind,
        nudges: u32,
        cost_usd: f64,
        duration_ms: i64,
        ended_at: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE rounds SET ended_at = ?2, terminal_kind = ?3, nudges = ?4, cost_usd = ?5, duration_ms = ?6 \
             WHERE id = ?1",
            params![id, ended_at, kind.as_str(), nudges, cost_usd, duration_ms],
        )?;
        Ok(())
    }

    /// The workflow's unfinished round, if any.
    pub fn open_round(&self, workflow_id: &str) -> Result<Option<Round>> {
        let raw = self
            .conn
            .query_row(
                &format!(
                    "SELECT {ROUND_COLS} FROM rounds WHERE workflow_id = ?1 AND ended_at IS NULL \
                     ORDER BY started_at DESC LIMIT 1"
                ),
                [workflow_id],
                round_row,
            )
            .optional()?;
        raw.map(finish_round).transpose()
    }

    pub fn round(&self, id: &str) -> Result<Round> {
        let raw = self
            .conn
            .query_row(
                &format!("SELECT {ROUND_COLS} FROM rounds WHERE id = ?1"),
                [id],
                round_row,
            )
            .optional()?
            .ok_or_else(|| not_found("round", id))?;
        finish_round(raw)
    }

    /// Where a conversation rewound to round `round_id` goes on from: the
    /// `uuid` of the last entry the agent's transcript holds from the rounds
    /// before it (an assistant message, or a tool result). Subagents' messages
    /// are not in that transcript, and earlier rewinds detached the rounds
    /// they dropped. Rounds are ordered as they were opened (`rowid`).
    pub fn resume_point(&self, workflow_id: &str, round_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(json, '$.uuid') FROM raw_events \
                 WHERE workflow_id = ?1 AND branch_id IS NULL AND kind IN ('assistant', 'user') \
                 AND json_extract(json, '$.uuid') IS NOT NULL \
                 AND round_id IN (SELECT id FROM rounds WHERE workflow_id = ?1 \
                     AND rowid < (SELECT rowid FROM rounds WHERE id = ?2)) \
                 ORDER BY id DESC LIMIT 1",
                params![workflow_id, round_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Drop the flow from node `seq` and round `round_id` on (a rewind, ADR
    /// 0009): their nodes, rounds, branches and snapshots go, review comments
    /// sent with a dropped prompt are pending again. The raw events stay
    /// (append-only), detached from their dropped rounds. `section_no` is the
    /// section the rewind lands in.
    pub fn drop_from(
        &self,
        workflow_id: &str,
        seq: i64,
        round_id: &str,
        section_no: u32,
    ) -> Result<Dropped> {
        let tx = self.conn.unchecked_transaction()?;
        let from = "SELECT rowid FROM rounds WHERE id = ?2";
        let dropped = format!("SELECT id FROM rounds WHERE workflow_id = ?1 AND rowid >= ({from})");
        let (rounds, first, last): (i64, Option<i64>, Option<i64>) = tx.query_row(
            &format!(
                "SELECT COUNT(*), MIN(started_at), MAX(COALESCE(ended_at, started_at)) FROM rounds \
                 WHERE id IN ({dropped})"
            ),
            params![workflow_id, round_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        tx.execute(
            "UPDATE review_comments SET sent_in_node = NULL WHERE workflow_id = ?1 \
             AND sent_in_node IN (SELECT id FROM nodes WHERE workflow_id = ?1 AND seq >= ?2)",
            params![workflow_id, seq],
        )?;
        tx.execute(
            &format!(
                "DELETE FROM nodes WHERE workflow_id = ?1 AND (seq >= ?3 OR round_id IN ({dropped}))"
            ),
            params![workflow_id, round_id, seq],
        )?;
        // A branch spawned before but collected after keeps its spawn.
        tx.execute(
            &format!(
                "UPDATE branches SET collect_round_id = NULL WHERE workflow_id = ?1 \
                 AND collect_round_id IN ({dropped})"
            ),
            params![workflow_id, round_id],
        )?;
        tx.execute(
            &format!(
                "DELETE FROM branches WHERE workflow_id = ?1 AND spawn_round_id IN ({dropped})"
            ),
            params![workflow_id, round_id],
        )?;
        tx.execute(
            &format!("UPDATE raw_events SET round_id = NULL WHERE workflow_id = ?1 AND round_id IN ({dropped})"),
            params![workflow_id, round_id],
        )?;
        tx.execute(
            &format!("DELETE FROM rounds WHERE id IN ({dropped})"),
            params![workflow_id, round_id],
        )?;
        // The section's start snapshot stays; its end, and later sections, go.
        tx.execute(
            "DELETE FROM snapshots WHERE workflow_id = ?1 \
             AND (section_no > ?2 OR (section_no = ?2 AND kind = 'summary'))",
            params![workflow_id, section_no],
        )?;
        tx.commit()?;
        Ok(Dropped {
            rounds: u32::try_from(rounds).unwrap_or(0),
            from: first.unwrap_or_default(),
            to: last.unwrap_or_default(),
        })
    }

    pub fn rounds(&self, workflow_id: &str) -> Result<Vec<Round>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ROUND_COLS} FROM rounds WHERE workflow_id = ?1 ORDER BY started_at"
        ))?;
        collect(stmt.query_map([workflow_id], round_row)?, finish_round)
    }

    // ---- branches ----

    pub fn insert_branch(&self, b: &Branch) -> Result<()> {
        self.conn.execute(
            &format!(
                "INSERT INTO branches ({BRANCH_COLS}) VALUES \
                 (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"
            ),
            params![
                b.id,
                b.workflow_id,
                b.spawn_round_id,
                b.collect_round_id,
                b.parent_branch_id,
                b.parent_tool_use_id,
                b.agent_name,
                b.description,
                b.parallel_group,
                b.status.as_str(),
                b.spawned_at,
                b.collected_at,
                b.cost_usd,
                b.spawn_tree,
                b.collect_tree,
                b.result.as_ref().map(serde_json::to_string).transpose()?
            ],
        )?;
        Ok(())
    }

    pub fn branch(&self, id: &str) -> Result<Option<Branch>> {
        let raw = self
            .conn
            .query_row(
                &format!("SELECT {BRANCH_COLS} FROM branches WHERE id = ?1"),
                [id],
                branch_row,
            )
            .optional()?;
        raw.map(finish_branch).transpose()
    }

    pub fn branches(&self, workflow_id: &str) -> Result<Vec<Branch>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BRANCH_COLS} FROM branches WHERE workflow_id = ?1 ORDER BY spawned_at"
        ))?;
        collect(stmt.query_map([workflow_id], branch_row)?, finish_branch)
    }

    pub fn collect_branch(
        &self,
        id: &str,
        result: &CollectResults,
        round_id: Option<&str>,
        collected_at: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE branches SET status = ?2, collect_round_id = ?3, collected_at = ?4, cost_usd = ?5, \
             result_json = ?6 WHERE id = ?1",
            params![
                id,
                BranchState::from(result.status).as_str(),
                round_id,
                collected_at,
                result.cost_usd,
                serde_json::to_string(result)?
            ],
        )?;
        Ok(())
    }

    pub fn set_branch_tree(
        &self,
        id: &str,
        spawn: Option<&str>,
        collect: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE branches SET spawn_tree = COALESCE(?2, spawn_tree), collect_tree = COALESCE(?3, collect_tree) \
             WHERE id = ?1",
            params![id, spawn, collect],
        )?;
        Ok(())
    }

    // ---- nodes ----

    /// Append a node to the workflow's flow.
    pub fn insert_node(
        &self,
        workflow_id: &str,
        round_id: Option<&str>,
        branch_id: Option<&str>,
        payload: NodePayload,
        raw_span: Option<(i64, i64)>,
    ) -> Result<Node> {
        let seq: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM nodes WHERE workflow_id = ?1",
            [workflow_id],
            |r| r.get(0),
        )?;
        let node = Node {
            id: new_id(),
            workflow_id: workflow_id.to_owned(),
            round_id: round_id.map(str::to_owned),
            branch_id: branch_id.map(str::to_owned),
            seq,
            payload,
            raw_first: raw_span.map(|s| s.0),
            raw_last: raw_span.map(|s| s.1),
            created_at: now_ms(),
        };
        self.conn.execute(
            &format!(
                "INSERT INTO nodes ({NODE_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
            ),
            params![
                node.id,
                node.workflow_id,
                node.round_id,
                node.branch_id,
                node.seq,
                node.payload.kind().as_str(),
                node.payload.payload_json()?,
                node.raw_first,
                node.raw_last,
                node.created_at
            ],
        )?;
        Ok(node)
    }

    /// Backdate a node (imports and fixtures).
    pub fn set_node_created_at(&self, id: &str, created_at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE nodes SET created_at = ?2 WHERE id = ?1",
            params![id, created_at],
        )?;
        Ok(())
    }

    pub fn update_node_payload(&self, id: &str, payload: &NodePayload) -> Result<()> {
        self.conn.execute(
            "UPDATE nodes SET payload_json = ?2 WHERE id = ?1",
            params![id, payload.payload_json()?],
        )?;
        Ok(())
    }

    pub fn node(&self, id: &str) -> Result<Node> {
        let raw = self
            .conn
            .query_row(
                &format!("SELECT {NODE_COLS} FROM nodes WHERE id = ?1"),
                [id],
                node_row,
            )
            .optional()?
            .ok_or_else(|| not_found("node", id))?;
        finish_node(raw)
    }

    pub fn nodes(&self, workflow_id: &str) -> Result<Vec<Node>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NODE_COLS} FROM nodes WHERE workflow_id = ?1 ORDER BY seq"
        ))?;
        collect(stmt.query_map([workflow_id], node_row)?, finish_node)
    }

    /// Both sides of a slot-to-slot message: its node in each flow that still
    /// has it (a rewind may have dropped one).
    pub fn message_nodes(&self, message_id: &str) -> Result<Vec<Node>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NODE_COLS} FROM nodes WHERE kind = 'message' \
             AND json_extract(payload_json, '$.message_id') = ?1 ORDER BY created_at"
        ))?;
        collect(stmt.query_map([message_id], node_row)?, finish_node)
    }

    /// The question or review `ask_id` in the workflow's own flow.
    pub fn ask_node(&self, workflow_id: &str, ask_id: &str) -> Result<Option<Node>> {
        Ok(match self.question_node(workflow_id, ask_id)? {
            Some(node) => Some(node),
            None => self.review_node(workflow_id, ask_id)?,
        })
    }

    /// The workflow's own questions and reviews that stand at `status` with
    /// its stack owner (ADR 0043).
    pub fn routed_asks(
        &self,
        workflow_id: &str,
        status: berth_protocol::RoutedStatus,
    ) -> Result<Vec<Node>> {
        let nodes = self.nodes_where(
            workflow_id,
            "kind IN ('question', 'review') AND json_extract(payload_json, '$.routed') IS NOT NULL",
        )?;
        Ok(nodes
            .into_iter()
            .filter(|n| match &n.payload {
                NodePayload::Question(q) => q.routed.as_ref().is_some_and(|r| r.status == status),
                NodePayload::Review(r) => r.routed.as_ref().is_some_and(|r| r.status == status),
                _ => false,
            })
            .collect())
    }

    /// What managed slots sent up, in a stack owner's flow.
    pub fn fleet_nodes(&self, workflow_id: &str) -> Result<Vec<Node>> {
        self.nodes_where(workflow_id, "kind = 'fleet'")
    }

    fn nodes_where(&self, workflow_id: &str, clause: &'static str) -> Result<Vec<Node>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NODE_COLS} FROM nodes WHERE workflow_id = ?1 AND {clause} ORDER BY seq"
        ))?;
        collect(stmt.query_map([workflow_id], node_row)?, finish_node)
    }

    /// What the slot rail says about a workflow without loading its flow.
    pub fn workflow_facts(&self, workflow_id: &str) -> Result<WorkflowFacts> {
        let question_at: Option<i64> = self
            .conn
            .query_row(
                "SELECT created_at FROM nodes WHERE workflow_id = ?1 AND kind = 'question' \
                 AND json_extract(payload_json, '$.answer') IS NULL ORDER BY seq DESC LIMIT 1",
                [workflow_id],
                |r| r.get(0),
            )
            .optional()?;
        let review: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT created_at, json_array_length(payload_json, '$.findings') FROM nodes \
                 WHERE workflow_id = ?1 AND kind = 'review' \
                 AND json_extract(payload_json, '$.answered_at') IS NULL ORDER BY seq DESC LIMIT 1",
                [workflow_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let summary_at: Option<i64> = self.conn.query_row(
            "SELECT MAX(created_at) FROM nodes WHERE workflow_id = ?1 AND kind = 'summary'",
            [workflow_id],
            |r| r.get(0),
        )?;
        // The later of the last summary and the last reply, in flow order.
        let last: Option<(String, i64, bool)> = self
            .conn
            .query_row(
                "SELECT kind, created_at, EXISTS (SELECT 1 FROM nodes p \
                   WHERE p.workflow_id = n.workflow_id AND p.round_id = n.round_id \
                   AND p.kind = 'prompt' \
                   AND NOT COALESCE(json_extract(p.payload_json, '$.decision'), 0)) \
                 FROM nodes n WHERE workflow_id = ?1 \
                 AND kind IN ('summary', 'reply') ORDER BY seq DESC LIMIT 1",
                [workflow_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let reply = last.filter(|(kind, ..)| kind == "reply");
        let reply_at = reply.as_ref().map(|(_, at, _)| *at);
        let reply_to_user = reply.is_some_and(|(.., to_user)| to_user);
        let outcome: Option<String> = self
            .conn
            .query_row(
                "SELECT payload_json FROM nodes WHERE workflow_id = ?1 AND kind = 'outcome' \
                 ORDER BY seq DESC LIMIT 1",
                [workflow_id],
                |r| r.get(0),
            )
            .optional()?;
        let outcome = match outcome {
            Some(json) => Some(serde_json::from_str(&json)?),
            None => None,
        };
        let held_message: Option<(i64, String, String)> = self
            .conn
            .query_row(
                "SELECT created_at, json_extract(payload_json, '$.peer_name'), \
                 json_extract(payload_json, '$.peer_slot_id') FROM nodes \
                 WHERE workflow_id = ?1 AND kind = 'message' \
                 AND json_extract(payload_json, '$.direction') = 'received' \
                 AND json_extract(payload_json, '$.status') = 'held' ORDER BY seq DESC LIMIT 1",
                [workflow_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let rounds: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM rounds WHERE workflow_id = ?1",
            [workflow_id],
            |r| r.get(0),
        )?;
        let last_round_at: Option<i64> = self.conn.query_row(
            "SELECT MAX(started_at) FROM rounds WHERE workflow_id = ?1",
            [workflow_id],
            |r| r.get(0),
        )?;
        // The status set by hand, while nothing newer happened.
        let set: Option<(Option<String>, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT status, status_at FROM workflows WHERE id = ?1",
                [workflow_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let status = match set {
            Some((Some(status), Some(at))) => {
                let latest: Option<i64> = self.conn.query_row(
                    "SELECT MAX(at) FROM ( \
                       SELECT MAX(created_at) AS at FROM nodes WHERE workflow_id = ?1 \
                       UNION ALL SELECT MAX(started_at) FROM rounds WHERE workflow_id = ?1 \
                       UNION ALL SELECT MAX(ended_at) FROM rounds WHERE workflow_id = ?1)",
                    [workflow_id],
                    |r| r.get(0),
                )?;
                ManualStatus::parse(&status).filter(|_| latest.is_none_or(|l| at >= l))
            }
            _ => None,
        };
        let (from_workflow, agent): (Option<String>, String) = self
            .conn
            .query_row(
                "SELECT from_workflow_id, agent FROM workflows WHERE id = ?1",
                [workflow_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let mut stmt = self.conn.prepare(
            "SELECT json_extract(payload_json, '$.peer_workflow_id'), \
             SUM(json_extract(payload_json, '$.direction') = 'sent'), \
             SUM(json_extract(payload_json, '$.direction') = 'received') FROM nodes \
             WHERE workflow_id = ?1 AND kind = 'message' GROUP BY 1 ORDER BY MIN(seq)",
        )?;
        let peers = stmt
            .query_map([workflow_id], |r| {
                Ok(MessagePeer {
                    workflow_id: r.get(0)?,
                    sent: usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                    received: usize::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Asks of its own, and copies of the slots' it manages (ADR 0043).
        let (with_owner, raised): (bool, i64) = self.conn.query_row(
            "SELECT COALESCE(SUM(kind != 'fleet' AND at = 'with_owner'), 0) > 0, \
             COALESCE(SUM(at = 'raised'), 0) FROM ( \
               SELECT kind, json_extract(payload_json, CASE kind WHEN 'fleet' \
                 THEN '$.item.payload.routed.status' ELSE '$.routed.status' END) AS at \
               FROM nodes WHERE workflow_id = ?1 AND kind IN ('question', 'review', 'fleet'))",
            [workflow_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(WorkflowFacts {
            question_at,
            review: review.map(|(at, n)| (at, usize::try_from(n).unwrap_or(0))),
            summary_at,
            reply_at,
            reply_to_user,
            outcome,
            held_message,
            rounds: usize::try_from(rounds).unwrap_or(0),
            last_round_at,
            status,
            from_workflow,
            peers,
            agent: berth_protocol::Agent::parse(&agent),
            with_owner,
            raised: usize::try_from(raised).unwrap_or(0),
        })
    }

    /// Record the workflow `id` came from: one of `from`'s follow-ups, or a
    /// slot `from`'s agent asked for (ADR 0027).
    pub fn set_workflow_from(&self, id: &str, from: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET from_workflow_id = ?2 WHERE id = ?1",
            params![id, from],
        )?;
        Ok(())
    }

    /// Set the workflow's status by hand, or go back to what its state says
    /// (`None`). It holds until anything newer happens in the workflow.
    pub fn set_workflow_status(&self, id: &str, status: Option<ManualStatus>) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET status = ?2, status_at = ?3 WHERE id = ?1",
            params![
                id,
                status.map(ManualStatus::as_str),
                status.map(|_| crate::ids::now_ms())
            ],
        )?;
        Ok(())
    }

    /// The Question node with this question id.
    pub fn question_node(&self, workflow_id: &str, question_id: &str) -> Result<Option<Node>> {
        self.node_by_key(workflow_id, "question", "$.question_id", question_id)
    }

    /// The Review node with this review id.
    pub fn review_node(&self, workflow_id: &str, review_id: &str) -> Result<Option<Node>> {
        self.node_by_key(workflow_id, "review", "$.review_id", review_id)
    }

    /// The `kind` node whose payload has `key` (a JSON path) equal to `value`.
    fn node_by_key(
        &self,
        workflow_id: &str,
        kind: &str,
        key: &str,
        value: &str,
    ) -> Result<Option<Node>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NODE_COLS} FROM nodes WHERE workflow_id = ?1 AND kind = ?2 \
             AND json_extract(payload_json, ?3) = ?4"
        ))?;
        let mut nodes = collect(
            stmt.query_map(params![workflow_id, kind, key, value], node_row)?,
            finish_node,
        )?;
        Ok(nodes.pop())
    }

    // ---- raw events ----

    pub fn insert_raw_event(&self, e: &NewRawEvent<'_>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO raw_events (workflow_id, round_id, branch_id, seq, kind, json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![e.workflow_id, e.round_id, e.branch_id, e.seq, e.kind, e.json, now_ms()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Backdate a raw event (fixtures).
    pub fn set_raw_event_created_at(&self, id: i64, created_at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE raw_events SET created_at = ?2 WHERE id = ?1",
            params![id, created_at],
        )?;
        Ok(())
    }

    /// Raw events in `[first, last]`, optionally restricted to one lane
    /// (`Some(None)` = main lane, `Some(Some(id))` = that branch).
    /// The `[first, last]` raw event ids of a round, if it recorded any.
    pub fn round_raw_span(&self, round_id: &str) -> Result<Option<(i64, i64)>> {
        let span: (Option<i64>, Option<i64>) = self.conn.query_row(
            "SELECT MIN(id), MAX(id) FROM raw_events WHERE round_id = ?1",
            [round_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(span.0.zip(span.1))
    }

    pub fn raw_events(
        &self,
        workflow_id: &str,
        first: i64,
        last: i64,
        lane: Option<Option<&str>>,
    ) -> Result<Vec<RawEventRow>> {
        let base = "SELECT id, workflow_id, round_id, branch_id, seq, kind, json, created_at FROM raw_events \
                    WHERE workflow_id = ?1 AND id BETWEEN ?2 AND ?3";
        let map = |r: &Row<'_>| {
            Ok(RawEventRow {
                id: r.get(0)?,
                workflow_id: r.get(1)?,
                round_id: r.get(2)?,
                branch_id: r.get(3)?,
                seq: r.get(4)?,
                kind: r.get(5)?,
                json: r.get(6)?,
                created_at: r.get(7)?,
            })
        };
        let rows = match lane {
            None => {
                let mut stmt = self.conn.prepare(&format!("{base} ORDER BY id"))?;
                stmt.query_map(params![workflow_id, first, last], map)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            Some(None) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!("{base} AND branch_id IS NULL ORDER BY id"))?;
                stmt.query_map(params![workflow_id, first, last], map)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            Some(Some(branch)) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!("{base} AND branch_id = ?4 ORDER BY id"))?;
                stmt.query_map(params![workflow_id, first, last, branch], map)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        Ok(rows)
    }

    // ---- snapshots ----

    pub fn insert_snapshot(
        &self,
        workflow_id: &str,
        section_no: u32,
        kind: SnapshotKind,
        tree_sha: &str,
    ) -> Result<Snapshot> {
        let s = Snapshot {
            id: new_id(),
            workflow_id: workflow_id.to_owned(),
            section_no,
            kind,
            tree_sha: tree_sha.to_owned(),
            created_at: now_ms(),
        };
        self.conn.execute(
            "INSERT INTO snapshots (id, workflow_id, section_no, kind, tree_sha, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                s.id,
                s.workflow_id,
                s.section_no,
                s.kind.as_str(),
                s.tree_sha,
                s.created_at
            ],
        )?;
        Ok(s)
    }

    pub fn snapshots(&self, workflow_id: &str) -> Result<Vec<Snapshot>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, workflow_id, section_no, kind, tree_sha, created_at FROM snapshots \
             WHERE workflow_id = ?1 ORDER BY created_at, section_no",
        )?;
        collect(
            stmt.query_map([workflow_id], snapshot_row)?,
            finish_snapshot,
        )
    }

    // ---- review comments ----

    pub fn insert_review_comment(&self, c: &NewReviewComment) -> Result<ReviewCommentRow> {
        let row = ReviewCommentRow {
            id: new_id(),
            workflow_id: c.workflow_id.clone(),
            from_snapshot: c.from_snapshot.clone(),
            to_snapshot: c.to_snapshot.clone(),
            preset: c.preset,
            path: c.path.clone(),
            side: c.side,
            line: c.line,
            body: c.body.clone(),
            sent_in_node: None,
            posted_to_pr: false,
            created_at: now_ms(),
        };
        self.conn.execute(
            &format!(
                "INSERT INTO review_comments ({COMMENT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
            ),
            params![
                row.id,
                row.workflow_id,
                row.from_snapshot,
                row.to_snapshot,
                row.preset.as_str(),
                row.path,
                row.side.as_str(),
                row.line,
                row.body,
                row.sent_in_node,
                row.posted_to_pr,
                row.created_at
            ],
        )?;
        Ok(row)
    }

    pub fn review_comments(&self, workflow_id: &str) -> Result<Vec<ReviewCommentRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COMMENT_COLS} FROM review_comments WHERE workflow_id = ?1 ORDER BY created_at"
        ))?;
        collect(stmt.query_map([workflow_id], comment_row)?, finish_comment)
    }

    /// Comments not yet delivered to the agent.
    pub fn pending_review_comments(&self, workflow_id: &str) -> Result<Vec<ReviewCommentRow>> {
        Ok(self
            .review_comments(workflow_id)?
            .into_iter()
            .filter(|c| c.sent_in_node.is_none())
            .collect())
    }

    pub fn delete_review_comment(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM review_comments WHERE id = ?1 AND sent_in_node IS NULL",
            [id],
        )?;
        Ok(())
    }

    // ---- viewed files ----

    /// Mark `path`'s `change` (its blob ids, "<old>..<new>") viewed in a
    /// workflow's review, or not.
    pub fn set_viewed(&self, workflow_id: &str, path: &str, change: &str, on: bool) -> Result<()> {
        if on {
            self.conn.execute(
                "INSERT OR REPLACE INTO viewed_files (workflow_id, path, change, viewed_at) VALUES (?1, ?2, ?3, ?4)",
                params![workflow_id, path, change, now_ms()],
            )?;
        } else {
            self.conn.execute(
                "DELETE FROM viewed_files WHERE workflow_id = ?1 AND path = ?2 AND change = ?3",
                params![workflow_id, path, change],
            )?;
        }
        Ok(())
    }

    /// The changes a workflow's review marked viewed.
    pub fn viewed_files(&self, workflow_id: &str) -> Result<Vec<ViewedFile>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, change FROM viewed_files WHERE workflow_id = ?1 ORDER BY viewed_at, rowid",
        )?;
        let rows = stmt.query_map([workflow_id], |r| {
            Ok(ViewedFile {
                path: r.get(0)?,
                change: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn mark_comments_sent(&self, ids: &[String], node_id: &str) -> Result<()> {
        for id in ids {
            self.conn.execute(
                "UPDATE review_comments SET sent_in_node = ?2 WHERE id = ?1",
                params![id, node_id],
            )?;
        }
        Ok(())
    }

    pub fn mark_comments_posted(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            self.conn.execute(
                "UPDATE review_comments SET posted_to_pr = 1 WHERE id = ?1",
                [id],
            )?;
        }
        Ok(())
    }

    // ---- GitHub entities ----

    pub fn upsert_gh_entity(
        &self,
        repo_id: &str,
        kind: &str,
        key: &str,
        json: &str,
    ) -> Result<GhEntityRow> {
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO gh_entities (id, repo_id, kind, number_or_sha, json, synced_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(repo_id, kind, number_or_sha) DO UPDATE SET json = excluded.json, synced_at = excluded.synced_at",
            params![new_id(), repo_id, kind, key, json, now],
        )?;
        self.gh_entity(repo_id, kind, key)?
            .ok_or_else(|| not_found("gh entity", key))
    }

    pub fn gh_entity(&self, repo_id: &str, kind: &str, key: &str) -> Result<Option<GhEntityRow>> {
        self.conn
            .query_row(
                "SELECT id, repo_id, kind, number_or_sha, json, synced_at FROM gh_entities \
                 WHERE repo_id = ?1 AND kind = ?2 AND number_or_sha = ?3",
                params![repo_id, kind, key],
                |r| {
                    Ok(GhEntityRow {
                        id: r.get(0)?,
                        repo_id: r.get(1)?,
                        kind: r.get(2)?,
                        number_or_sha: r.get(3)?,
                        json: r.get(4)?,
                        synced_at: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn gh_entities(&self, repo_id: &str, kind: &str) -> Result<Vec<GhEntityRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, repo_id, kind, number_or_sha, json, synced_at FROM gh_entities \
             WHERE repo_id = ?1 AND kind = ?2 ORDER BY synced_at DESC",
        )?;
        let rows = stmt
            .query_map(params![repo_id, kind], |r| {
                Ok(GhEntityRow {
                    id: r.get(0)?,
                    repo_id: r.get(1)?,
                    kind: r.get(2)?,
                    number_or_sha: r.get(3)?,
                    json: r.get(4)?,
                    synced_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn link_workflow(&self, workflow_id: &str, entity_id: &str, role: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO workflow_links (workflow_id, entity_id, role) VALUES (?1, ?2, ?3)",
            params![workflow_id, entity_id, role],
        )?;
        Ok(())
    }

    /// `(role, entity)` pairs linked to a workflow.
    pub fn workflow_links(&self, workflow_id: &str) -> Result<Vec<(String, GhEntityRow)>> {
        let mut stmt = self.conn.prepare(
            "SELECT l.role, e.id, e.repo_id, e.kind, e.number_or_sha, e.json, e.synced_at \
             FROM workflow_links l JOIN gh_entities e ON e.id = l.entity_id WHERE l.workflow_id = ?1",
        )?;
        let rows = stmt
            .query_map([workflow_id], |r| {
                Ok((
                    r.get(0)?,
                    GhEntityRow {
                        id: r.get(1)?,
                        repo_id: r.get(2)?,
                        kind: r.get(3)?,
                        number_or_sha: r.get(4)?,
                        json: r.get(5)?,
                        synced_at: r.get(6)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---- connectors & settings ----

    pub fn upsert_connector(&self, name: &str, path: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO connectors (name, path, enabled) VALUES (?1, ?2, 1) \
             ON CONFLICT(name) DO UPDATE SET path = excluded.path",
            params![name, path],
        )?;
        Ok(())
    }

    pub fn connectors(&self) -> Result<Vec<ConnectorRow>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, path, enabled FROM connectors ORDER BY name")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ConnectorRow {
                    name: r.get(0)?,
                    path: r.get(1)?,
                    enabled: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn set_connector_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE connectors SET enabled = ?2 WHERE name = ?1",
            params![name, enabled],
        )?;
        Ok(())
    }

    /// Whether an agent works anywhere: a round in flight, or a slot being
    /// created or torn down. The Mac stays awake while one does.
    pub fn agents_working(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM workflows WHERE state = 'running')
                 OR EXISTS (SELECT 1 FROM slots WHERE state IN ('creating', 'destroying'))",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(Into::into)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    // ---- read models ----

    pub fn workflow_view(&self, workflow_id: &str) -> Result<WorkflowView> {
        Ok(WorkflowView {
            workflow: self.workflow(workflow_id)?,
            nodes: self.nodes(workflow_id)?,
            branches: self.branches(workflow_id)?,
            rounds: self.rounds(workflow_id)?,
            snapshots: self.snapshots(workflow_id)?,
            context: self.workflow_context(workflow_id)?,
        })
    }
}
