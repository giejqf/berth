//! Per-window model: everything the views of one repo window draw. Fed by
//! backend events; views only read it and send commands.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use berth_core::activity::RoundActivity;
use berth_core::transcript::TranscriptEntry;
use berth_core::{
    FleetRole, ManualStatus, MemberStatus, ReviewCommentRow, SlotState, ViewedFile, WorkflowState,
    WorkflowView,
};
use berth_protocol::{DiffPreset, SlotRequest};
use gpui::{Context, Entity, EntityId, EventEmitter};

use super::terminal::TerminalView;
use crate::backend::{
    BackendHandle, Command, ConnectorInfo, DiffRequest, DiffResult, HistoryEntry, OriginChoice,
    OriginSource, RepoSnapshot, SlotEntry, TerminalSpec, ToastLevel, UiEvent,
};

/// One-shot things the window reacts to (dialogs, sheets, toasts).
#[derive(Debug, Clone)]
pub enum RepoEvent {
    OpenReview,
    /// A review arrived in the selected workflow: open its findings.
    ShowFindings,
    /// Sending this answer or these review decisions failed (by id).
    AnswerFailed(String),
    /// A terminal's spec arrived: the window starts it (it needs a window).
    TerminalSpec {
        slot_id: String,
        result: Result<TerminalSpec, String>,
    },
    SlotRequest {
        workflow_id: String,
        request: SlotRequest,
    },
    /// The workflow's agent stopped waiting on its slot requests.
    SlotRequestsGone {
        workflow_id: String,
    },
    Details {
        /// What the transcript is behind: "Summary", "Latest round".
        subject: String,
        entries: Vec<TranscriptEntry>,
    },
    Toast {
        level: ToastLevel,
        message: String,
    },
    /// Put text into the composer (e.g. "ask agent about this hunk").
    Compose(String),
    /// The selected workflow was rewound: its dropped message, back in the
    /// composer with its attachments.
    Rewound {
        text: String,
        attachments: Vec<std::path::PathBuf>,
    },
}

/// Why a workflow's diff isn't shown.
#[derive(Clone)]
pub struct DiffError {
    pub message: String,
    /// Nothing to diff yet (no checkout or start snapshot): said quietly,
    /// and asked again once the workflow has a snapshot.
    pub pending: bool,
}

pub struct RepoState {
    pub backend: BackendHandle,
    pub snapshot: RepoSnapshot,
    /// The window this state belongs to: it shows the repo's slots of that
    /// window (ADR 0011).
    pub window_id: String,
    /// This window's slots.
    pub slots: Vec<SlotEntry>,
    /// Every live slot of the repo, whichever window shows it.
    pub repo_slots: Vec<SlotEntry>,
    pub selected_slot: Option<String>,
    pub views: HashMap<String, Arc<WorkflowView>>,
    pub(super) pulls: HashMap<String, Arc<super::pulls::Watch>>,
    /// The open round's activity, per workflow.
    pub activity: HashMap<String, RoundActivity>,
    pub diffs: HashMap<String, Arc<DiffResult>>,
    pub diff_loading: HashMap<String, DiffRequest>,
    pub diff_errors: HashMap<String, DiffError>,
    /// The latest diff request's ticket per workflow, and the next ticket.
    diff_wanted: HashMap<String, u64>,
    diff_tickets: u64,
    pub comments: HashMap<String, Vec<ReviewCommentRow>>,
    /// Per workflow: the file changes its review marked viewed.
    pub viewed: HashMap<String, HashSet<ViewedFile>>,
    /// Files' text by blob id, the last few read, for the lines a hunk
    /// leaves out (`None`: not text, too large, or unreadable).
    pub blobs: HashMap<String, Option<Arc<str>>>,
    blob_order: VecDeque<String>,
    blobs_loading: HashSet<String>,
    /// Each source's last list, shown while a newer one loads.
    pub origins: HashMap<OriginSource, Result<Vec<OriginChoice>, String>>,
    /// Sources being listed now.
    pub origins_loading: HashSet<OriginSource>,
    /// The flow's width as the window last laid it out.
    pub flow_width: f32,
    pub connectors: Vec<ConnectorInfo>,
    /// The preset the review pane shows, per workflow.
    pub review_preset: HashMap<String, (DiffPreset, Option<u32>)>,
    /// Loaded app settings (`None` until the backend answers `LoadSettings`).
    pub model_setting: Option<String>,
    /// The slash commands the repo's sessions offer (ADR 0015).
    pub commands: berth_core::commands::Commands,
    /// A predicted next prompt per idle workflow (ADR 0016).
    pub suggestions: HashMap<String, String>,
    /// The tasks each workflow's session runs: subagents, commands, in the
    /// foreground or background (ADR 0022).
    pub tasks: HashMap<String, Vec<berth_protocol::SessionTask>>,
    /// The end of each task's output read last, by task id.
    pub task_output: HashMap<String, berth_protocol::TaskOutput>,
    /// Tasks asked to stop that Claude Code hasn't reported stopped yet.
    pub stopping: HashSet<String>,
    pub theme_setting: Option<String>,
    /// Whether the window shows the review pane (mirrored from the window).
    pub review_open: bool,
    /// Whether the rail shows the Archived group's slots; folded at first.
    pub show_archived: bool,
    /// The list the rail shows. It follows the selected slot.
    pub rail_tab: RailTab,
    /// Each slot's terminals, kept while the app runs (§11).
    pub terminals: HashMap<String, SlotTerminals>,
    /// Slots with a terminal on its way.
    pub terminal_pending: HashSet<String>,
    /// The repo's session history (ADR 0010), once loaded; `None` while it loads.
    pub history: Option<History>,
}

/// The repo's history, and why Claude Code's sessions are missing from it.
pub struct History {
    pub entries: Vec<HistoryEntry>,
    pub unlisted: Option<String>,
}

/// A slot's terminals: newest last, and the one the panel shows.
#[derive(Default)]
pub struct SlotTerminals {
    pub list: Vec<Entity<TerminalView>>,
    pub active: usize,
}

impl SlotTerminals {
    pub fn active(&self) -> Option<&Entity<TerminalView>> {
        self.list.get(self.active).or_else(|| self.list.last())
    }
}

/// Where a slot sits in the rail (design: grouped by state), in the rail's
/// order. TODO and Archived are only ever set by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RailGroup {
    NeedsYou,
    Working,
    Review,
    Todo,
    Done,
    Archived,
}

impl RailGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Working => "Working",
            Self::Review => "Ready to review",
            Self::Todo => "TODO",
            Self::Done => "Done",
            Self::Archived => "Archived",
        }
    }
}

impl From<ManualStatus> for RailGroup {
    fn from(s: ManualStatus) -> Self {
        match s {
            ManualStatus::Todo => Self::Todo,
            ManualStatus::NeedsYou => Self::NeedsYou,
            ManualStatus::Review => Self::Review,
            ManualStatus::Done => Self::Done,
            ManualStatus::Archived => Self::Archived,
        }
    }
}

/// The rail's two lists, side by side in its header: the slots that work on
/// their own, and the fleets, each stack owner with the slots it manages
/// (ADR 0043).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RailTab {
    Slots,
    Fleets,
}

impl RailTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Slots => "Slots",
            Self::Fleets => "Fleets",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Slots => Self::Fleets,
            Self::Fleets => Self::Slots,
        }
    }
}

/// The fleet a slot is in, by its stack owner's slot id.
pub fn fleet_of(entry: &SlotEntry) -> Option<&str> {
    match &entry.fleet.role {
        FleetRole::None => None,
        FleetRole::Owner => Some(&entry.slot.id),
        FleetRole::Managed(owner) => Some(owner),
    }
}

/// The rail's list a slot is in.
pub fn rail_tab(entry: &SlotEntry) -> RailTab {
    match fleet_of(entry) {
        None => RailTab::Slots,
        Some(_) => RailTab::Fleets,
    }
}

/// Whether `entry` is in the rail's Archived section, among a window's
/// `slots`. A fleet goes there whole with its stack owner, once none of its
/// slots works or needs the user.
pub fn put_away(slots: &[SlotEntry], entry: &SlotEntry) -> bool {
    let whole = |owner: &SlotEntry| {
        rail_group(owner) == RailGroup::Archived
            && !slots.iter().any(|m| {
                m.fleet.role.owner() == Some(owner.slot.id.as_str())
                    && matches!(rail_group(m), RailGroup::NeedsYou | RailGroup::Working)
            })
    };
    if entry.fleet.role.is_owner() {
        return whole(entry);
    }
    rail_group(entry) == RailGroup::Archived
        || entry
            .fleet
            .role
            .owner()
            .and_then(|id| slots.iter().find(|e| e.slot.id == id))
            .is_some_and(whole)
}

/// The stack owner `entry`'s row stands under in the rail: in the same
/// window, and either both archived or neither.
fn above<'a>(slots: &'a [SlotEntry], entry: &SlotEntry) -> Option<&'a SlotEntry> {
    let owner = entry.fleet.role.owner()?;
    slots
        .iter()
        .find(|o| o.slot.id == owner)
        .filter(|o| put_away(slots, o) == put_away(slots, entry))
}

/// The rows the rail shows of a window's `slots`, in its order, both its
/// lists. Archived slots are left out unless `archived` are shown, and so
/// are those of a folded fleet; never the `selected` one.
fn rail_rows<'a>(
    slots: &'a [SlotEntry],
    selected: Option<&str>,
    archived: bool,
) -> Vec<&'a SlotEntry> {
    let mut v = in_rail_order(slots);
    v.retain(|e| {
        let folded = above(slots, e).is_some_and(|o| o.folded);
        selected == Some(e.slot.id.as_str()) || !folded && (archived || !put_away(slots, e))
    });
    v
}

/// A window's `slots` in the rail's order: those on their own, by what they
/// need, then the fleets by their stack owners' numbers, each stack owner
/// followed by its slots. By number within each, archived ones after the
/// rest of their list.
fn in_rail_order(slots: &[SlotEntry]) -> Vec<&SlotEntry> {
    let mut v: Vec<&SlotEntry> = slots.iter().collect();
    v.sort_by_cached_key(|e| {
        let place = match (fleet_of(e), &e.fleet.owner) {
            (None, _) => (rail_group(e) as u32, false),
            (Some(_), Some(owner)) => (owner.number, true),
            (Some(_), None) => (e.slot.number, false),
        };
        (
            rail_tab(e),
            put_away(slots, e),
            place,
            e.slot.number,
            e.slot.created_at,
        )
    });
    v
}

/// Whether the slot has something for the user: it is under Needs you, or
/// its stack owner left them a decision and goes on working.
pub fn needs_user(entry: &SlotEntry) -> bool {
    rail_group(entry) == RailGroup::NeedsYou || decisions(entry) > 0
}

/// The slots `window_id` shows.
fn in_window(slots: &[SlotEntry], window_id: &str) -> Vec<SlotEntry> {
    slots
        .iter()
        .filter(|s| s.window_id.as_deref() == Some(window_id))
        .cloned()
        .collect()
}

/// The rail group a slot belongs to: the status the user set by hand while
/// it holds (never over a busy or failed slot), else what its state says.
pub fn rail_group(entry: &SlotEntry) -> RailGroup {
    match manual_status(entry) {
        Some(s) => s.into(),
        None => state_group(entry),
    }
}

/// The status the user set by hand, when it applies: the slot's agent isn't
/// busy and nothing newer happened in the conversation.
pub fn manual_status(entry: &SlotEntry) -> Option<ManualStatus> {
    let wf = entry.workflow.as_ref()?;
    if ManualStatus::locked(entry.slot.state, wf.state).is_some() {
        return None;
    }
    entry.facts.status
}

/// Why the slot's conversation can't take a status by hand now; `None` when
/// it can.
pub fn status_locked(entry: &SlotEntry) -> Option<&'static str> {
    match &entry.workflow {
        Some(wf) => ManualStatus::locked(entry.slot.state, wf.state),
        None => Some("The slot has no conversation yet."),
    }
}

/// What `entry`'s slot has for the user to decide, raised by its stack owner
/// (ADR 0043): in the owner's flow for its whole fleet, and in a slot's own
/// once no stack owner stands for it.
pub fn decisions(entry: &SlotEntry) -> usize {
    match entry.fleet.owner {
        Some(_) => 0,
        None => entry.facts.raised,
    }
}

/// Whether the agent's last reply went to the slot's stack owner, able to
/// take it, rather than to the user.
pub fn replied_to_owner(entry: &SlotEntry) -> bool {
    entry.facts.reply_at.is_some()
        && !entry.facts.reply_to_user
        && entry
            .fleet
            .owner
            .as_ref()
            .is_some_and(|o| !matches!(o.status, MemberStatus::Done | MemberStatus::Failed))
}

/// The rail group the slot's state gives it, whatever was set by hand.
pub fn state_group(entry: &SlotEntry) -> RailGroup {
    if entry.slot.state == SlotState::Failed {
        return RailGroup::NeedsYou;
    }
    if matches!(
        entry.slot.state,
        SlotState::Creating | SlotState::Destroying
    ) {
        return RailGroup::Working;
    }
    let fleet = &entry.fleet;
    match entry.workflow.as_ref().map(|w| w.state) {
        Some(WorkflowState::Running | WorkflowState::Starting) => RailGroup::Working,
        // Another slot's message waits on the user (ADR 0021).
        Some(_) if entry.facts.held_message.is_some() => RailGroup::NeedsYou,
        // The stack owner answers this one (ADR 0043).
        Some(WorkflowState::AwaitingAnswer) if entry.facts.with_owner => RailGroup::Working,
        // What a stack owner left to the user, whatever else it is up to.
        Some(_) if decisions(entry) > 0 => RailGroup::NeedsYou,
        // Between rounds while its slots work: their reports wake it.
        Some(WorkflowState::Idle) if fleet.at_work() > 0 => RailGroup::Working,
        // Its stack owner heard the reply and says what comes next.
        Some(WorkflowState::Idle)
            if replied_to_owner(entry)
                && fleet.owner.as_ref().is_some_and(|o| o.status.at_work()) =>
        {
            RailGroup::Working
        }
        // After a summary, unless the agent answered something since.
        Some(WorkflowState::Idle)
            if entry.facts.summary_at.is_some() && entry.facts.reply_at.is_none() =>
        {
            RailGroup::Review
        }
        // A question, or an idle workflow waiting for the next prompt.
        Some(WorkflowState::AwaitingAnswer | WorkflowState::Idle) => RailGroup::NeedsYou,
        Some(WorkflowState::Closed) | None => RailGroup::Done,
    }
}

impl EventEmitter<RepoEvent> for RepoState {}

impl RepoState {
    pub fn new(snapshot: RepoSnapshot, window_id: String, backend: BackendHandle) -> Self {
        let repo_slots = snapshot.slots.clone();
        let slots = in_window(&repo_slots, &window_id);
        let connectors = snapshot.connectors.clone();
        // Start where the user is needed, else the newest open workflow
        // that isn't archived (its group starts folded).
        let selected_slot = slots
            .iter()
            .find(|s| rail_group(s) == RailGroup::NeedsYou)
            .or_else(|| {
                slots.iter().rev().find(|s| {
                    rail_group(s) != RailGroup::Archived
                        && s.workflow.as_ref().is_some_and(|w| w.state.is_open())
                })
            })
            .or(slots.last())
            .map(|s| s.slot.id.clone());
        let mut this = Self {
            backend,
            snapshot,
            window_id,
            slots,
            repo_slots,
            selected_slot,
            views: HashMap::new(),
            pulls: HashMap::new(),
            activity: HashMap::new(),
            diffs: HashMap::new(),
            diff_loading: HashMap::new(),
            diff_errors: HashMap::new(),
            diff_wanted: HashMap::new(),
            diff_tickets: 0,
            comments: HashMap::new(),
            viewed: HashMap::new(),
            blobs: HashMap::new(),
            blob_order: VecDeque::new(),
            blobs_loading: HashSet::new(),
            origins: HashMap::new(),
            origins_loading: HashSet::new(),
            flow_width: 0.,
            connectors,
            review_preset: HashMap::new(),
            model_setting: None,
            commands: berth_core::commands::Commands::default(),
            suggestions: HashMap::new(),
            tasks: HashMap::new(),
            task_output: HashMap::new(),
            stopping: HashSet::new(),
            theme_setting: None,
            terminals: HashMap::new(),
            terminal_pending: HashSet::new(),
            history: None,
            review_open: false,
            show_archived: false,
            rail_tab: RailTab::Slots,
        };
        this.follow_selection();
        this.refresh_pulls();
        if let Some(wf) = this.selected_workflow_id() {
            this.backend.send(Command::LoadWorkflow { workflow_id: wf });
        }
        this
    }

    pub fn repo_id(&self) -> &str {
        &self.snapshot.repo.id
    }

    pub fn selected(&self) -> Option<&SlotEntry> {
        let id = self.selected_slot.as_ref()?;
        self.slots.iter().find(|s| &s.slot.id == id)
    }

    /// Ask the workflow's session to stop task `task_id` (ADR 0022); it
    /// shows "Stopping…" until Claude Code reports it stopped.
    pub fn stop_task(&mut self, workflow_id: &str, task_id: &str, cx: &mut Context<'_, Self>) {
        self.backend.send(Command::StopTask {
            workflow_id: workflow_id.to_owned(),
            task_id: task_id.to_owned(),
        });
        self.stopping.insert(task_id.to_owned());
        cx.notify();
    }

    /// Ask for the end of a command's or monitor's output.
    pub fn read_task(&self, workflow_id: &str, task_id: &str) {
        self.backend.send(Command::ReadTask {
            workflow_id: workflow_id.to_owned(),
            task_id: task_id.to_owned(),
        });
    }

    pub fn selected_workflow_id(&self) -> Option<String> {
        self.selected()
            .and_then(|s| s.workflow.as_ref())
            .map(|w| w.id.clone())
    }

    pub fn selected_view(&self) -> Option<Arc<WorkflowView>> {
        self.selected_workflow_id()
            .and_then(|id| self.views.get(&id).cloned())
    }

    // ---- commands ----

    pub fn select_slot(&mut self, slot_id: String, cx: &mut Context<'_, Self>) {
        self.selected_slot = Some(slot_id);
        self.follow_selection();
        self.refresh_pulls();
        if let Some(wf) = self.selected_workflow_id() {
            self.backend.send(Command::LoadWorkflow { workflow_id: wf });
        }
        cx.notify();
    }

    /// Every slot in the rail's order, both its lists, one after the other;
    /// folded ones too (see [`Self::rail_shown`]).
    pub fn rail_order(&self) -> Vec<&SlotEntry> {
        in_rail_order(&self.slots)
    }

    /// The rows the rail shows, in its order, both its lists: without the
    /// slots of a folded fleet, and of the Archived group while it is folded,
    /// but for the selected one.
    pub fn rail_shown(&self) -> Vec<&SlotEntry> {
        rail_rows(
            &self.slots,
            self.selected_slot.as_deref(),
            self.show_archived,
        )
    }

    /// The slots whose rows stand under this stack owner's (its slot id), and
    /// fold away with its fleet.
    pub fn under(&self, owner: &str) -> Vec<&SlotEntry> {
        self.slots
            .iter()
            .filter(|e| above(&self.slots, e).is_some_and(|o| o.slot.id == owner))
            .collect()
    }

    /// The fleet of the selected slot, by its stack owner, when it can fold:
    /// the stack owner is here, with slots under it.
    pub fn selected_fleet(&self) -> Option<&SlotEntry> {
        let entry = self.selected()?;
        let owner = above(&self.slots, entry).unwrap_or(entry);
        (!self.under(&owner.slot.id).is_empty()).then_some(owner)
    }

    /// Fold the selected slot's fleet in the rail, or open it.
    pub fn toggle_fleet(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(owner) = self.selected_fleet() {
            let (ids, folded) = (vec![owner.slot.id.clone()], !owner.folded);
            self.show_tab(RailTab::Fleets, cx);
            self.fold_fleets(ids, folded, cx);
        }
    }

    /// Fold every fleet the rail lists, or open them all when none is open.
    pub fn toggle_fleets(&mut self, cx: &mut Context<'_, Self>) {
        let fleets: Vec<&SlotEntry> = self
            .slots
            .iter()
            .filter(|e| !self.put_away(e) && !self.under(&e.slot.id).is_empty())
            .collect();
        let folded = fleets.iter().any(|e| !e.folded);
        let ids: Vec<String> = fleets.iter().map(|e| e.slot.id.clone()).collect();
        self.show_tab(RailTab::Fleets, cx);
        self.fold_fleets(ids, folded, cx);
    }

    /// Fold these stack owners' fleets in the rail, or open them.
    pub fn fold_fleets(&mut self, ids: Vec<String>, folded: bool, cx: &mut Context<'_, Self>) {
        if ids.is_empty() {
            return;
        }
        // At once; the slots the backend sends then say the same.
        for entry in self.slots.iter_mut().chain(&mut self.repo_slots) {
            if ids.contains(&entry.slot.id) {
                entry.folded = folded;
            }
        }
        self.backend.send(Command::FoldFleets {
            slot_ids: ids,
            folded,
        });
        cx.notify();
    }

    /// Whether the slot is in the rail's Archived section ([`put_away`]).
    pub fn put_away(&self, entry: &SlotEntry) -> bool {
        put_away(&self.slots, entry)
    }

    /// Show one of the rail's lists; the selected slot stays selected.
    pub fn show_tab(&mut self, tab: RailTab, cx: &mut Context<'_, Self>) {
        self.rail_tab = tab;
        cx.notify();
    }

    /// How many slots of a list have something for the user.
    pub fn needing_in(&self, tab: RailTab) -> usize {
        self.slots
            .iter()
            .filter(|e| rail_tab(e) == tab && needs_user(e) && !self.put_away(e))
            .count()
    }

    /// Show the list the selected slot is in.
    fn follow_selection(&mut self) {
        if let Some(tab) = self.selected().map(rail_tab) {
            self.rail_tab = tab;
        }
    }

    /// Fold or unfold the rail's Archived group.
    pub fn toggle_archived(&mut self, cx: &mut Context<'_, Self>) {
        self.show_archived = !self.show_archived;
        cx.notify();
    }

    /// The slot `delta` rows down the rail from the selected one (wrapping),
    /// among the rows it shows.
    pub fn relative(&self, delta: isize) -> Option<&SlotEntry> {
        let order = self.rail_shown();
        if order.is_empty() {
            return None;
        }
        let len = order.len() as isize;
        let current = self
            .selected_slot
            .as_ref()
            .and_then(|id| order.iter().position(|e| &e.slot.id == id))
            .map_or(0, |i| i as isize);
        Some(order[(current + delta).rem_euclid(len) as usize])
    }

    /// Move the selection `delta` rows down the rail (wrapping), from one of
    /// its lists into the other.
    pub fn select_relative(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        if let Some(id) = self.relative(delta).map(|e| e.slot.id.clone()) {
            self.select_slot(id, cx);
        }
    }

    /// ↑↓ in the rail: as [`Self::select_relative`], but a list that hasn't
    /// the selected slot is entered at its near end.
    pub fn select_in_rail(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let tab = self.rail_tab;
        if self.selected().is_some_and(|e| rail_tab(e) == tab) {
            return self.select_relative(delta, cx);
        }
        let mut rows = self.rail_shown().into_iter().filter(|e| rail_tab(e) == tab);
        let row = if delta > 0 {
            rows.next()
        } else {
            rows.next_back()
        };
        if let Some(id) = row.map(|e| e.slot.id.clone()) {
            self.select_slot(id, cx);
        }
    }

    /// ⌘1–9: the repo's slot numbered `n`, whichever window shows it.
    pub fn numbered(&self, n: u32) -> Option<String> {
        self.repo_slots
            .iter()
            .find(|e| e.slot.number == n)
            .map(|e| e.slot.id.clone())
    }

    /// ⌘⇧A: the first slot that needs the user.
    pub fn select_needing(&mut self, cx: &mut Context<'_, Self>) {
        let id = self
            .rail_order()
            .into_iter()
            .find(|e| needs_user(e))
            .map(|e| e.slot.id.clone());
        if let Some(id) = id {
            self.select_slot(id, cx);
        }
    }

    pub fn load_diff(
        &mut self,
        workflow_id: &str,
        preset: DiffPreset,
        section: Option<u32>,
        cx: &mut Context<'_, Self>,
    ) {
        self.request_diff(
            DiffRequest {
                workflow_id: workflow_id.to_owned(),
                preset,
                section,
                custom: None,
                ticket: 0,
            },
            cx,
        );
    }

    /// Diff two arbitrary snapshots or refs (Custom preset, branch diffs).
    pub fn load_custom_diff(
        &mut self,
        workflow_id: &str,
        from: String,
        to: String,
        cx: &mut Context<'_, Self>,
    ) {
        self.request_diff(
            DiffRequest {
                workflow_id: workflow_id.to_owned(),
                preset: DiffPreset::Custom,
                section: None,
                custom: Some((from, to)),
                ticket: 0,
            },
            cx,
        );
        cx.emit(RepoEvent::OpenReview);
    }

    fn request_diff(&mut self, mut req: DiffRequest, cx: &mut Context<'_, Self>) {
        self.diff_tickets += 1;
        req.ticket = self.diff_tickets;
        self.diff_wanted.insert(req.workflow_id.clone(), req.ticket);
        let (workflow_id, preset, section) = (req.workflow_id.clone(), req.preset, req.section);
        self.review_preset
            .insert(workflow_id.clone(), (preset, section));
        self.diff_loading.insert(workflow_id.clone(), req.clone());
        self.diff_errors.remove(&workflow_id);
        self.backend.send(Command::LoadDiff(req));
        cx.notify();
    }

    /// Whether `req` is the workflow's latest diff request (not one replaced).
    fn wants_diff(&self, req: &DiffRequest) -> bool {
        self.knows(&req.workflow_id) && self.diff_wanted.get(&req.workflow_id) == Some(&req.ticket)
    }

    /// Read the history again (it is shown loading until it arrives).
    pub fn load_history(&mut self, cx: &mut Context<'_, Self>) {
        self.history = None;
        self.backend.send(Command::LoadHistory {
            repo_id: self.repo_id().to_owned(),
        });
        cx.notify();
    }

    pub fn set_history(
        &mut self,
        entries: Vec<HistoryEntry>,
        unlisted: Option<String>,
        cx: &mut Context<'_, Self>,
    ) {
        self.history = Some(History { entries, unlisted });
        cx.notify();
    }

    /// Whether `workflow_id`'s review marked this file change viewed.
    pub fn is_viewed(&self, workflow_id: &str, path: &str, change: &str) -> bool {
        self.viewed.get(workflow_id).is_some_and(|v| {
            v.contains(&ViewedFile {
                path: path.to_owned(),
                change: change.to_owned(),
            })
        })
    }

    /// Mark a file change viewed, or not: shown at once, kept by the backend.
    pub fn set_viewed(
        &mut self,
        workflow_id: &str,
        path: &str,
        change: &str,
        viewed: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let file = ViewedFile {
            path: path.to_owned(),
            change: change.to_owned(),
        };
        let set = self.viewed.entry(workflow_id.to_owned()).or_default();
        if viewed {
            set.insert(file);
        } else {
            set.remove(&file);
        }
        self.backend.send(Command::SetViewed {
            workflow_id: workflow_id.to_owned(),
            path: path.to_owned(),
            change: change.to_owned(),
            viewed,
        });
        cx.notify();
    }

    /// Read a file's text at `oid` (in `workflow_id`'s slot), unless it is
    /// here or on its way.
    pub fn load_blob(&mut self, workflow_id: &str, oid: &str) {
        if self.blobs.contains_key(oid) || !self.blobs_loading.insert(oid.to_owned()) {
            return;
        }
        self.backend.send(Command::LoadBlob {
            workflow_id: workflow_id.to_owned(),
            oid: oid.to_owned(),
        });
    }

    pub fn compose(&mut self, text: String, cx: &mut Context<'_, Self>) {
        cx.emit(RepoEvent::Compose(text));
    }

    // ---- backend events ----

    pub fn refresh_snapshot(&mut self, snapshot: RepoSnapshot, cx: &mut Context<'_, Self>) {
        self.connectors = snapshot.connectors.clone();
        let slots = snapshot.slots.clone();
        self.snapshot = snapshot;
        self.set_slots(slots, cx);
    }

    pub fn toast(&mut self, level: ToastLevel, message: String, cx: &mut Context<'_, Self>) {
        cx.emit(RepoEvent::Toast { level, message });
    }

    pub fn set_slots(&mut self, slots: Vec<SlotEntry>, cx: &mut Context<'_, Self>) {
        let known: HashSet<String> = self.repo_slots.iter().map(|e| e.slot.id.clone()).collect();
        let place = |s: &Self| s.selected().map(|e| (e.slot.id.clone(), rail_tab(e)));
        let was = place(self);
        self.slots = in_window(&slots, &self.window_id);
        self.repo_slots = slots;
        // A newly created slot becomes the selection; one moved in from another
        // window is not new (its move picks the selection itself). Nor does one
        // a stack owner started: the user stays where they are.
        if let Some(newest) = self
            .slots
            .iter()
            .filter(|e| !known.contains(&e.slot.id) && e.fleet.role.owner().is_none())
            .max_by_key(|s| s.slot.created_at)
        {
            self.selected_slot = Some(newest.slot.id.clone());
        }
        if self.selected().is_none() {
            self.selected_slot = self.slots.last().map(|s| s.slot.id.clone());
        }
        // Another slot is selected, or this one joined a fleet or left it.
        if place(self) != was {
            self.follow_selection();
        }
        // A destroyed slot's terminals go with it (dropping one hangs up its shell).
        // Not one this list puts in another window: a move hands them over, and
        // an update sent before the move landed must not hang them up.
        let live: HashSet<&str> = self
            .repo_slots
            .iter()
            .filter(|s| !matches!(s.slot.state, SlotState::Destroying | SlotState::Destroyed))
            .map(|s| s.slot.id.as_str())
            .collect();
        self.terminals.retain(|id, _| live.contains(id.as_str()));
        self.pulls.retain(|id, _| {
            self.slots.iter().any(|e| {
                e.workflow
                    .as_ref()
                    .is_some_and(|w| &w.id == id && w.state == WorkflowState::Closed)
            })
        });
        self.refresh_pulls();
        cx.notify();
    }

    /// Show `slot_id` in window `window_id` now, before the backend confirms
    /// it (a drag between windows; every window of the repo hears of it).
    pub fn reassign(&mut self, slot_id: &str, window_id: &str, cx: &mut Context<'_, Self>) {
        let mut all = std::mem::take(&mut self.repo_slots);
        for e in &mut all {
            if e.slot.id == slot_id {
                e.window_id = Some(window_id.to_owned());
            }
        }
        if window_id == self.window_id {
            self.selected_slot = Some(slot_id.to_owned());
        }
        self.set_slots(all, cx);
    }

    /// Hand a slot's terminals to the window it moves to (their shells live on).
    pub fn take_terminals(&mut self, slot_id: &str) -> Option<SlotTerminals> {
        self.terminal_pending.remove(slot_id);
        self.terminals.remove(slot_id)
    }

    /// Terminals a slot brought from another window.
    pub fn put_terminals(&mut self, slot_id: String, t: SlotTerminals, cx: &mut Context<'_, Self>) {
        self.terminals.insert(slot_id, t);
        cx.notify();
    }

    /// Whether a slot has a checkout a shell can start in.
    pub fn terminal_ready(entry: &SlotEntry) -> bool {
        entry.slot.checkout_path.is_some()
            && matches!(entry.slot.state, SlotState::Ready | SlotState::Running)
    }

    /// Ask the backend what a new terminal in `slot_id` runs.
    pub fn request_terminal(&mut self, slot_id: &str, cx: &mut Context<'_, Self>) {
        if self.terminal_pending.insert(slot_id.to_owned()) {
            self.backend.send(Command::TerminalSpec {
                repo_id: self.repo_id().to_owned(),
                slot_id: slot_id.to_owned(),
            });
            cx.notify();
        }
    }

    pub fn terminal_spec(
        &mut self,
        slot_id: String,
        result: Result<TerminalSpec, String>,
        cx: &mut Context<'_, Self>,
    ) {
        self.terminal_pending.remove(&slot_id);
        cx.emit(RepoEvent::TerminalSpec { slot_id, result });
        cx.notify();
    }

    pub fn add_terminal(
        &mut self,
        slot_id: &str,
        view: Entity<TerminalView>,
        cx: &mut Context<'_, Self>,
    ) {
        let slot = self.terminals.entry(slot_id.to_owned()).or_default();
        slot.list.push(view);
        slot.active = slot.list.len() - 1;
        cx.notify();
    }

    /// Close a terminal, wherever it is; returns its slot.
    pub fn remove_terminal(&mut self, id: EntityId, cx: &mut Context<'_, Self>) -> Option<String> {
        let (slot_id, terms) = self
            .terminals
            .iter_mut()
            .find(|(_, t)| t.list.iter().any(|v| v.entity_id() == id))?;
        let slot_id = slot_id.clone();
        if let Some(i) = terms.list.iter().position(|v| v.entity_id() == id) {
            terms.list.remove(i);
            if terms.active >= i && terms.active > 0 {
                terms.active -= 1;
            }
        }
        cx.notify();
        Some(slot_id)
    }

    /// The selected slot's terminals.
    pub fn slot_terminals(&self) -> Option<&SlotTerminals> {
        self.selected_slot
            .as_ref()
            .and_then(|id| self.terminals.get(id))
    }

    /// Show another of the selected slot's terminals (wrapping).
    pub fn cycle_terminal(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let Some(terms) = self
            .selected_slot
            .as_ref()
            .and_then(|id| self.terminals.get_mut(id))
        else {
            return;
        };
        let n = terms.list.len();
        if n > 1 {
            let i = isize::try_from(terms.active).unwrap_or(0) + step;
            terms.active =
                usize::try_from(i.rem_euclid(isize::try_from(n).unwrap_or(1))).unwrap_or(0);
            cx.notify();
        }
    }

    pub fn show_terminal(&mut self, id: EntityId, cx: &mut Context<'_, Self>) {
        for terms in self.terminals.values_mut() {
            if let Some(i) = terms.list.iter().position(|v| v.entity_id() == id) {
                terms.active = i;
                cx.notify();
            }
        }
    }

    pub fn set_workflow(&mut self, view: Arc<WorkflowView>, cx: &mut Context<'_, Self>) {
        let id = view.workflow.id.clone();
        // Keep the slot lists' copies of the workflow current too.
        for entry in self.slots.iter_mut().chain(&mut self.repo_slots) {
            if entry.workflow.as_ref().is_some_and(|w| w.id == id) {
                entry.workflow = Some(view.workflow.clone());
            }
        }
        // A suggestion is for the workflow's next prompt, while it waits for one.
        if view.workflow.state != berth_core::WorkflowState::Idle {
            self.suggestions.remove(&id);
        }
        // A diff that waited for a starting point is asked for again once
        // the workflow has a new snapshot.
        let snapshots = |v: &WorkflowView| v.snapshots.len();
        if self.views.get(&id).map(|v| snapshots(v)) != Some(snapshots(&view))
            && self.diff_errors.get(&id).is_some_and(|e| e.pending)
        {
            self.diff_errors.remove(&id);
        }
        self.views.insert(id, view);
        cx.notify();
    }

    pub fn slot_request(
        &mut self,
        workflow_id: String,
        request: SlotRequest,
        cx: &mut Context<'_, Self>,
    ) {
        cx.emit(RepoEvent::SlotRequest {
            workflow_id,
            request,
        });
    }

    pub fn slot_requests_gone(&mut self, workflow_id: String, cx: &mut Context<'_, Self>) {
        cx.emit(RepoEvent::SlotRequestsGone { workflow_id });
    }

    /// Lists `source` again: issues, PRs and tickets move on between visits.
    pub fn list_origins(&mut self, source: &OriginSource, cx: &mut Context<'_, Self>) {
        if self.origins_loading.insert(source.clone()) {
            self.backend.send(Command::ListOrigins {
                repo_id: self.repo_id().to_owned(),
                source: source.clone(),
            });
            cx.notify();
        }
    }

    pub fn set_origins(
        &mut self,
        source: OriginSource,
        result: Result<Vec<OriginChoice>, String>,
        cx: &mut Context<'_, Self>,
    ) {
        self.origins_loading.remove(&source);
        self.origins.insert(source, result);
        cx.notify();
    }

    fn knows(&self, workflow_id: &str) -> bool {
        self.views.contains_key(workflow_id)
            || self
                .slots
                .iter()
                .any(|s| s.workflow.as_ref().is_some_and(|w| w.id == workflow_id))
    }

    /// Events that name a workflow but not a repo.
    pub fn apply_scoped(&mut self, event: UiEvent, cx: &mut Context<'_, Self>) {
        match event {
            UiEvent::Activity {
                workflow_id,
                activity,
            } if self.knows(&workflow_id) => {
                match activity {
                    Some(a) => self.activity.insert(workflow_id, a),
                    None => self.activity.remove(&workflow_id),
                };
                cx.notify();
            }
            UiEvent::OpenReview { workflow_id } if self.knows(&workflow_id) => {
                if self.selected_workflow_id().as_deref() == Some(workflow_id.as_str()) {
                    self.load_diff(&workflow_id, DiffPreset::Section, None, cx);
                    cx.emit(RepoEvent::OpenReview);
                }
            }
            UiEvent::Rewound {
                workflow_id,
                text,
                attachments,
            } if self.knows(&workflow_id) => {
                if self.selected_workflow_id().as_deref() == Some(workflow_id.as_str()) {
                    cx.emit(RepoEvent::Rewound { text, attachments });
                }
            }
            UiEvent::AnswerFailed { workflow_id, id } if self.knows(&workflow_id) => {
                cx.emit(RepoEvent::AnswerFailed(id));
            }
            UiEvent::Suggestion { workflow_id, text } if self.knows(&workflow_id) => {
                self.suggestions.insert(workflow_id, text);
                cx.notify();
            }
            UiEvent::Tasks { workflow_id, tasks } if self.knows(&workflow_id) => {
                let before = self.tasks.remove(&workflow_id).unwrap_or_default();
                // A task that ended takes its output and its "Stopping…" along.
                for gone in before
                    .iter()
                    .filter(|b| !tasks.iter().any(|t| t.task_id == b.task_id))
                {
                    self.stopping.remove(&gone.task_id);
                    self.task_output.remove(&gone.task_id);
                }
                if !tasks.is_empty() {
                    self.tasks.insert(workflow_id, tasks);
                }
                cx.notify();
            }
            UiEvent::TaskOutput {
                workflow_id,
                output,
            } if self.knows(&workflow_id) => {
                self.task_output.insert(output.task_id.clone(), output);
                cx.notify();
            }
            UiEvent::ShowFindings { workflow_id } if self.knows(&workflow_id) => {
                if self.selected_workflow_id().as_deref() == Some(workflow_id.as_str()) {
                    cx.emit(RepoEvent::ShowFindings);
                }
            }
            UiEvent::Diff(diff) if self.wants_diff(&diff.request) => {
                let wf = diff.request.workflow_id.clone();
                self.diff_loading.remove(&wf);
                self.diff_errors.remove(&wf);
                self.diffs.insert(wf, diff);
                cx.notify();
            }
            UiEvent::DiffFailed {
                request,
                message,
                pending,
            } if self.wants_diff(&request) => {
                self.diff_loading.remove(&request.workflow_id);
                self.diff_errors
                    .insert(request.workflow_id, DiffError { message, pending });
                cx.notify();
            }
            UiEvent::ReviewComments {
                workflow_id,
                comments,
            } if self.knows(&workflow_id) => {
                self.comments.insert(workflow_id, comments);
                cx.notify();
            }
            UiEvent::Viewed { workflow_id, files } if self.knows(&workflow_id) => {
                self.viewed.insert(workflow_id, files.into_iter().collect());
                cx.notify();
            }
            UiEvent::Blob { oid, text } if self.blobs_loading.remove(&oid) => {
                /// Files kept: one diff's worth of expanded files.
                const KEEP: usize = 32;
                self.blob_order.push_back(oid.clone());
                self.blobs.insert(oid, text);
                while self.blob_order.len() > KEEP {
                    if let Some(old) = self.blob_order.pop_front() {
                        self.blobs.remove(&old);
                    }
                }
                cx.notify();
            }
            UiEvent::Details {
                workflow_id,
                node_id,
                entries,
                ..
            } if self.knows(&workflow_id) => {
                let subject = self
                    .views
                    .get(&workflow_id)
                    .and_then(|v| v.nodes.iter().find(|n| n.id == node_id))
                    .map_or_else(
                        || "Latest round".to_owned(),
                        |n| {
                            let kind = n.payload.kind().as_str().replace('_', " ");
                            let mut chars = kind.chars();
                            chars.next().map_or_else(String::new, |c| {
                                c.to_uppercase().chain(chars).collect()
                            })
                        },
                    );
                cx.emit(RepoEvent::Details { subject, entries });
            }
            UiEvent::Connectors(connectors) => {
                self.connectors = connectors;
                cx.notify();
            }
            UiEvent::Settings { model, theme, .. } => {
                self.model_setting = Some(model);
                self.theme_setting = Some(theme);
                cx.notify();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::slot_links::tests::{entry, fleet};

    fn set(entry: &mut SlotEntry, state: WorkflowState) {
        if let Some(w) = &mut entry.workflow {
            w.state = state;
        }
    }

    #[test]
    fn a_question_with_the_stack_owner_doesnt_need_the_user() {
        let mut all = fleet(vec![(entry(2, Some(1), &[]), MemberStatus::AskedOwner)]);
        set(&mut all[1], WorkflowState::AwaitingAnswer);
        all[1].facts.with_owner = true;
        assert_eq!(state_group(&all[1]), RailGroup::Working);
        // The stack owner waits for its slots; their reports wake it.
        assert_eq!(state_group(&all[0]), RailGroup::Working);
        // Returned to the user, it needs them.
        all[1].facts.with_owner = false;
        assert_eq!(state_group(&all[1]), RailGroup::NeedsYou);
    }

    #[test]
    fn what_the_stack_owner_raises_shows_on_it_alone() {
        let mut all = fleet(vec![(entry(2, Some(1), &[]), MemberStatus::Working)]);
        set(&mut all[1], WorkflowState::Running);
        all[0].facts.raised = 1;
        all[1].facts.raised = 1;
        // The slot went on with the suggestion.
        assert_eq!((decisions(&all[0]), decisions(&all[1])), (1, 0));
        assert_eq!(state_group(&all[0]), RailGroup::NeedsYou);
        assert_eq!(state_group(&all[1]), RailGroup::Working);
        // Nor does it take the stack owner from its work.
        set(&mut all[0], WorkflowState::Running);
        assert_eq!(state_group(&all[0]), RailGroup::Working);
        // Out of its fleet, its slot has the decision.
        all[1].fleet = berth_core::FleetView::default();
        assert_eq!(decisions(&all[1]), 1);
    }

    #[test]
    fn a_reply_to_the_stack_owner_is_its_to_take_up() {
        let mut all = fleet(vec![(entry(2, Some(1), &[]), MemberStatus::Idle)]);
        let slot = &mut all[1];
        slot.facts.reply_at = Some(1);
        let owner = |slot: &mut SlotEntry, status| {
            if let Some(o) = &mut slot.fleet.owner {
                o.status = status;
            }
        };
        owner(slot, MemberStatus::Working);
        assert!(replied_to_owner(slot));
        assert_eq!(state_group(slot), RailGroup::Working);
        // One to the user is theirs, whatever the stack owner does.
        slot.facts.reply_to_user = true;
        assert!(!replied_to_owner(slot));
        assert_eq!(state_group(slot), RailGroup::NeedsYou);
        // A stack owner that is done heard nothing.
        slot.facts.reply_to_user = false;
        owner(slot, MemberStatus::Done);
        assert!(!replied_to_owner(slot));
    }

    fn numbers(slots: &[SlotEntry]) -> Vec<u32> {
        in_rail_order(slots).iter().map(|e| e.slot.number).collect()
    }

    fn archive(entry: &mut SlotEntry) {
        entry.facts.status = Some(ManualStatus::Archived);
    }

    #[test]
    fn fleets_stand_together_after_the_slots_on_their_own() {
        // Slot 1 manages 3 (done) and 5; 2 and 4 are on their own.
        let mut all = fleet(vec![
            (entry(5, Some(1), &[]), MemberStatus::Idle),
            (entry(3, Some(1), &[]), MemberStatus::Done),
        ]);
        set(&mut all[2], WorkflowState::Closed);
        all.extend([entry(2, None, &[]), entry(4, None, &[])]);
        set(&mut all[3], WorkflowState::Closed);
        assert_eq!(numbers(&all), [4, 2, 1, 3, 5]);
        assert_eq!(rail_tab(&all[0]), RailTab::Fleets);
        assert_eq!(rail_tab(&all[1]), RailTab::Fleets);
        assert_eq!(rail_tab(&all[3]), RailTab::Slots);
        // Out of its fleet, a slot stands on its own again.
        all[1].fleet = berth_core::FleetView::default();
        assert_eq!(numbers(&all), [4, 5, 2, 1, 3]);
    }

    #[test]
    fn a_fleet_is_archived_whole_with_its_stack_owner() {
        let mut all = fleet(vec![
            (entry(2, Some(1), &[]), MemberStatus::Done),
            (entry(3, Some(1), &[]), MemberStatus::Working),
        ]);
        set(&mut all[1], WorkflowState::Closed);
        set(&mut all[2], WorkflowState::Running);
        let away = |all: &[SlotEntry]| -> Vec<u32> {
            all.iter()
                .filter(|e| put_away(all, e))
                .map(|e| e.slot.number)
                .collect()
        };
        // One of its slots alone.
        archive(&mut all[1]);
        assert_eq!(away(&all), [2]);
        assert_eq!(numbers(&all), [1, 3, 2]);
        // The stack owner stays while a slot of its works,
        archive(&mut all[0]);
        assert_eq!(away(&all), [2]);
        // and takes them all with it once they are done.
        set(&mut all[2], WorkflowState::Closed);
        assert_eq!(away(&all), [1, 2, 3]);
    }

    #[test]
    fn a_folded_fleet_is_its_stack_owners_row_alone() {
        let mut all = fleet(vec![
            (entry(2, Some(1), &[]), MemberStatus::Done),
            (entry(3, Some(1), &[]), MemberStatus::Working),
        ]);
        all.push(entry(4, None, &[]));
        let rows = |all: &[SlotEntry], selected: Option<&str>, archived: bool| -> Vec<u32> {
            rail_rows(all, selected, archived)
                .iter()
                .map(|e| e.slot.number)
                .collect()
        };
        assert_eq!(rows(&all, None, false), [4, 1, 2, 3]);
        all[0].folded = true;
        assert_eq!(rows(&all, None, false), [4, 1]);
        // The selected slot stays in sight.
        assert_eq!(rows(&all, Some("s3"), false), [4, 1, 3]);
        // One archived by itself is in the Archived group, not under its
        // stack owner: opening that group shows it.
        set(&mut all[1], WorkflowState::Closed);
        archive(&mut all[1]);
        assert_eq!(rows(&all, None, false), [4, 1]);
        assert_eq!(rows(&all, None, true), [4, 1, 2]);
        // Without its stack owner here, nothing could open the fleet: its
        // slots show.
        all.remove(0);
        assert_eq!(rows(&all, None, false), [4, 3]);
    }

    #[test]
    fn a_stack_owner_whose_slots_are_done_waits_for_the_user() {
        let mut all = fleet(vec![(entry(2, Some(1), &[]), MemberStatus::Done)]);
        assert_eq!(state_group(&all[0]), RailGroup::NeedsYou);
        all[0].facts.summary_at = Some(1);
        assert_eq!(state_group(&all[0]), RailGroup::Review);
    }
}
