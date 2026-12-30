//! Fleets (ADR 0043): a stack owner's agent starts and manages other slots.
//! Which slot is what, whether the stack owner can take a question now, and
//! what each agent reads. The state changes are the engine's (`engine/fleet`).

use std::fmt::Write as _;

use berth_protocol::{
    Agent, AnsweredBy, FindingAction, FleetPart, FleetReport, FleetReportKind, Outcome, Question,
    Review, RoutedStatus, Summary,
};

use crate::error::Result;
use crate::messages::{slot_line, slot_name};
use crate::model::{Slot, SlotState, Workflow, WorkflowFacts, WorkflowState};
use crate::store::Store;

/// What a slot is in its repo's fleets. A managed slot is never a stack
/// owner itself: fleets don't nest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FleetRole {
    #[default]
    None,
    /// Its agent starts and manages other slots.
    Owner,
    /// Another slot's agent, the stack owner's (its slot id), manages it.
    Managed(String),
}

impl FleetRole {
    /// What the slot's session is told, for an agent that can be in a fleet.
    #[must_use]
    pub fn part(&self) -> Option<FleetPart> {
        match self {
            Self::None => None,
            Self::Owner => Some(FleetPart::Owner),
            Self::Managed(_) => Some(FleetPart::Managed),
        }
    }

    #[must_use]
    pub fn is_owner(&self) -> bool {
        *self == Self::Owner
    }

    /// The stack owner's slot id, for a managed slot.
    #[must_use]
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Managed(owner) => Some(owner),
            _ => None,
        }
    }
}

/// Only Claude Code's agents take part, for now.
#[must_use]
pub fn supports(agent: Agent) -> bool {
    agent == Agent::Claude
}

/// Why a slot whose conversation runs on `agent` can't join a fleet, said to
/// the user.
#[must_use]
pub fn unsupported(agent: Agent) -> String {
    format!(
        "Fleets run on Claude Code for now; this slot's agent is {}.",
        agent.label()
    )
}

/// Another slot of a fleet, as the views name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetMember {
    pub slot_id: String,
    pub workflow_id: Option<String>,
    pub number: u32,
    pub name: String,
    pub status: MemberStatus,
}

/// What a slot of a fleet is up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemberStatus {
    /// Its environment or its agent is starting.
    Starting,
    Working,
    /// Its question or review findings wait for the stack owner.
    AskedOwner,
    /// It waits for the user.
    NeedsYou,
    /// Between rounds, nothing to review.
    Idle,
    /// It finished a section.
    Summarized,
    /// Its workflow has an outcome (or was closed).
    Done,
    /// Its slot failed.
    Failed,
}

impl MemberStatus {
    /// Under way without the user: the stack owner may wait for it.
    #[must_use]
    pub fn at_work(self) -> bool {
        matches!(self, Self::Starting | Self::Working | Self::AskedOwner)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting",
            Self::Working => "Working",
            Self::AskedOwner => "Asked the owner",
            Self::NeedsYou => "Needs you",
            Self::Idle => "Idle",
            Self::Summarized => "Section done",
            Self::Done => "Done",
            Self::Failed => "Failed",
        }
    }
}

impl FleetMember {
    #[must_use]
    pub fn new(slot: &Slot, workflow: Option<&Workflow>, facts: &WorkflowFacts) -> Self {
        Self {
            slot_id: slot.id.clone(),
            workflow_id: workflow.map(|w| w.id.clone()),
            number: slot.number,
            name: slot_name(slot, workflow),
            status: member_status(slot, workflow, facts),
        }
    }
}

fn member_status(slot: &Slot, workflow: Option<&Workflow>, facts: &WorkflowFacts) -> MemberStatus {
    match slot.state {
        SlotState::Creating => return MemberStatus::Starting,
        SlotState::Failed => return MemberStatus::Failed,
        SlotState::Destroying | SlotState::Destroyed => return MemberStatus::Done,
        SlotState::Ready | SlotState::Running => {}
    }
    match workflow.map(|w| w.state) {
        None | Some(WorkflowState::Starting) => MemberStatus::Starting,
        Some(WorkflowState::Running) => MemberStatus::Working,
        Some(WorkflowState::AwaitingAnswer) if facts.with_owner => MemberStatus::AskedOwner,
        Some(WorkflowState::AwaitingAnswer) => MemberStatus::NeedsYou,
        Some(WorkflowState::Closed) => MemberStatus::Done,
        Some(WorkflowState::Idle) if facts.held_message.is_some() => MemberStatus::NeedsYou,
        Some(WorkflowState::Idle) if facts.summary_at.is_some() && facts.reply_at.is_none() => {
            MemberStatus::Summarized
        }
        Some(WorkflowState::Idle) => MemberStatus::Idle,
    }
}

/// What the views say about a slot's fleet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetView {
    pub role: FleetRole,
    /// For a stack owner: the slots it manages, by number.
    pub members: Vec<FleetMember>,
    /// For a managed slot: its stack owner.
    pub owner: Option<FleetMember>,
}

impl FleetView {
    /// How many of the slots a stack owner manages are under way.
    #[must_use]
    pub fn at_work(&self) -> usize {
        self.members.iter().filter(|m| m.status.at_work()).count()
    }
}

/// A slot's part in a fleet as its agent is told it: the slots it manages, or
/// its stack owner, each a line (`messages::slot_line`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Standing {
    #[default]
    None,
    Owner {
        /// The managed slots' ids, by number, and their lines.
        ids: Vec<String>,
        managed: Vec<String>,
    },
    Managed {
        id: String,
        owner: String,
    },
}

/// The slot's part, for a conversation that runs on `agent`.
pub fn standing(store: &Store, slot_id: &str, agent: Agent) -> Result<Standing> {
    if !supports(agent) {
        return Ok(Standing::None);
    }
    let line = |slot: &Slot| -> Result<String> {
        let latest = store.workflows_for_slot(&slot.id)?.pop();
        Ok(slot_line(slot, latest.as_ref()))
    };
    Ok(match store.fleet_role(slot_id)? {
        FleetRole::None => Standing::None,
        FleetRole::Owner => {
            let slots = store.managed_slots(slot_id)?;
            Standing::Owner {
                managed: slots.iter().map(line).collect::<Result<_>>()?,
                ids: slots.into_iter().map(|s| s.id).collect(),
            }
        }
        FleetRole::Managed(id) => Standing::Managed {
            owner: line(&store.slot(&id)?)?,
            id,
        },
    })
}

impl Standing {
    #[must_use]
    pub fn part(&self) -> Option<FleetPart> {
        match self {
            Self::None => None,
            Self::Owner { .. } => Some(FleetPart::Owner),
            Self::Managed { .. } => Some(FleetPart::Managed),
        }
    }

    /// The slots of its fleet it is told about by name.
    #[must_use]
    pub fn knows(&self, slot_id: &str) -> bool {
        match self {
            Self::None => false,
            Self::Owner { ids, .. } => ids.iter().any(|i| i == slot_id),
            Self::Managed { id, .. } => id == slot_id,
        }
    }

    /// What tells one part from another: a conversation told this knows its
    /// part (`workflows.fleet_told`).
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::None => "none".to_owned(),
            Self::Owner { ids, .. } => format!("owner:{}", ids.join(",")),
            Self::Managed { id, .. } => format!("managed:{id}"),
        }
    }

    /// Whether a conversation last told `told` has news to hear; one never
    /// told anything believes it is in no fleet.
    #[must_use]
    pub fn differs(&self, told: Option<&str>) -> bool {
        told.unwrap_or("none") != self.key()
    }

    /// What a conversation last told `told` has to hear now.
    #[must_use]
    pub fn news(&self, told: Option<&str>) -> Option<String> {
        if !self.differs(told) {
            return None;
        }
        let was = told.unwrap_or("none");
        Some(match self {
            Self::None if was.starts_with("owner") => {
                "This slot is no stack owner any more. The slots it managed work for the user \
                 again: their questions go to the user, `answer_slot` is gone, and a new slot \
                 needs the user's approval."
                    .to_owned()
            }
            Self::None => {
                "This slot is in no fleet any more: what you ask, and your review findings, go to \
                 the user, and nothing you finish is reported to another slot."
                    .to_owned()
            }
            Self::Owner { managed, .. } => {
                let mut out = if was.starts_with("owner") {
                    "The slots you manage changed.".to_owned()
                } else {
                    "The user made this slot the stack owner of a fleet.".to_owned()
                };
                if managed.is_empty() {
                    out.push_str(" You manage no other slot now.");
                } else {
                    out.push_str(" You manage:");
                    for m in managed {
                        let _ = write!(out, "\n- {m}");
                    }
                    out.push('\n');
                }
                out
            }
            Self::Managed { owner, .. } => format!(
                "This slot is part of a fleet now. Your stack owner is the agent in {owner}."
            ),
        })
    }
}

/// The stack owner of a managed slot, able to take what its agent asks.
#[derive(Debug, Clone, PartialEq)]
pub struct StackOwner {
    pub slot: Slot,
    pub workflow: Workflow,
}

impl StackOwner {
    #[must_use]
    pub fn name(&self) -> String {
        slot_name(&self.slot, Some(&self.workflow))
    }
}

/// The stack owner that workflow `workflow_id`'s agent answers to: `None`
/// when its slot isn't managed; `Some(Err)` says why the stack owner can't
/// take anything now, as the end of "the stack owner …".
pub fn stack_owner(
    store: &Store,
    workflow_id: &str,
) -> Result<Option<std::result::Result<StackOwner, String>>> {
    let wf = store.workflow(workflow_id)?;
    let FleetRole::Managed(owner) = store.fleet_role(&wf.slot_id)? else {
        return Ok(None);
    };
    if !supports(store.workflow_agent(workflow_id)?) {
        return Ok(None);
    }
    let cannot = |why: &str| Ok(Some(Err(why.to_owned())));
    let slot = store.slot(&owner)?;
    match slot.state {
        SlotState::Ready | SlotState::Running => {}
        SlotState::Creating => return cannot("hasn't started yet"),
        SlotState::Failed => return cannot("failed to start"),
        SlotState::Destroying | SlotState::Destroyed => return cannot("is gone"),
    }
    let Some(workflow) = store.workflows_for_slot(&owner)?.pop() else {
        return cannot("hasn't started yet");
    };
    match workflow.state {
        WorkflowState::Starting => return cannot("hasn't started yet"),
        WorkflowState::Closed => return cannot("closed its workflow"),
        WorkflowState::Running | WorkflowState::AwaitingAnswer | WorkflowState::Idle => {}
    }
    let agent = store.workflow_agent(&workflow.id)?;
    if !supports(agent) {
        return cannot(&format!("runs on {}, not Claude Code", agent.label()));
    }
    Ok(Some(Ok(StackOwner { slot, workflow })))
}

// ---- what the agents read ----

/// How the stack owner's agent reads one of its slots: its number, name and
/// branch, and its checkout when both see the same files.
fn heading(slot: &Slot, name: &str) -> String {
    format!(
        "Slot {} (\"{name}\", branch `{}`)",
        slot.number, slot.branch
    )
}

/// `1. [high] Unchecked unwrap (src/parse.rs:42)`, the way decisions number them.
fn finding_line(i: usize, f: &berth_protocol::Finding) -> String {
    let mut line = format!("{}. [{}] {}", i + 1, f.level.as_str(), f.title.trim());
    match (&f.path, f.line) {
        (Some(path), Some(n)) => {
            let _ = write!(line, " ({path}:{n})");
        }
        (Some(path), None) => {
            let _ = write!(line, " ({path})");
        }
        _ => {}
    }
    line
}

const HOW_TO_RAISE: &str = "If the call is the user's and not yours to make, still give the answer you \
     would suggest, and say in `raise_to_user` what they have to decide: the slot goes on with \
     your suggestion, and the user decides later.";

/// A managed slot's question, as the stack owner's agent reads it.
#[must_use]
pub fn question_turn(slot: &Slot, name: &str, q: &Question) -> String {
    let mut out = format!(
        "{} asks you, its stack owner:\n\n{}",
        heading(slot, name),
        q.question.trim()
    );
    if !q.options.is_empty() {
        out.push_str("\n\nIts options:");
        for (i, o) in q.options.iter().enumerate() {
            let _ = write!(out, "\n{}. {}", i + 1, o.trim());
        }
        if q.allow_free_text {
            out.push_str("\n(Or an answer in your own words.)");
        }
    }
    let _ = write!(
        out,
        "\n\nIts agent waits for you: answer with answer_slot (slot: \"{}\"). {HOW_TO_RAISE}",
        slot.number
    );
    out
}

/// A managed slot's review findings, as the stack owner's agent reads them.
#[must_use]
pub fn review_turn(slot: &Slot, name: &str, r: &Review) -> String {
    let mut out = format!(
        "{} presents code review findings to you, its stack owner.",
        heading(slot, name)
    );
    if let Some(s) = r.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        let _ = write!(out, "\n\n{}", s.trim());
    }
    for (i, f) in r.findings.iter().enumerate() {
        let _ = write!(
            out,
            "\n\n{}\n{}\nIts agent suggests: {}",
            finding_line(i, f),
            f.detail.trim(),
            f.suggested.as_str()
        );
    }
    let _ = write!(
        out,
        "\n\nIts agent waits for your decision on each: answer with answer_slot (slot: \"{}\", \
         `decisions`). {HOW_TO_RAISE}",
        slot.number
    );
    out
}

/// The stack owner ended its round and left these waiting, each as
/// `Slot 3 ("Backend"): <what it asked>`.
#[must_use]
pub fn reminder_turn(waiting: &[String]) -> String {
    let mut out = String::from("You ended your round while slots you manage still wait for you:");
    for w in waiting {
        let _ = write!(out, "\n- {w}");
    }
    let _ = write!(
        out,
        "\n\nAnswer each with answer_slot now. {HOW_TO_RAISE} What you leave again goes to the user."
    );
    out
}

/// One line for a question or review in [`reminder_turn`].
#[must_use]
pub fn waiting_line(number: u32, name: &str, what: &str) -> String {
    let what = what.trim().lines().next().unwrap_or_default();
    format!("Slot {number} (\"{name}\"): {what}")
}

/// A review in one line: its summary, or how many findings.
#[must_use]
pub fn review_line(r: &Review) -> String {
    let n = r.findings.len();
    let count = format!("{n} review finding{}", if n == 1 { "" } else { "s" });
    match r
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => format!("{count}: {}", s.lines().next().unwrap_or_default()),
        None => count,
    }
}

/// What a managed slot reports, as the stack owner's agent reads it.
#[must_use]
pub fn report_turn(slot: &Slot, name: &str, report: &FleetReport) -> String {
    let who = heading(slot, name);
    let text = report.text.trim();
    let more = format!(
        "If there is more for it to do, tell it with message_slot (to: \"{}\").",
        slot.number
    );
    match report.kind {
        FleetReportKind::Summary => {
            let mut out = format!("{who} finished a section:\n\n{text}\n\n");
            if let Some(path) = slot
                .checkout_path
                .as_deref()
                .filter(|_| slot.placement == "host")
            {
                let _ = write!(out, "Its work is in `{path}`. ");
            }
            out + &more
        }
        FleetReportKind::Reply => format!("{who} replied:\n\n{text}\n\n{more}"),
        FleetReportKind::Outcome => format!(
            "{who} recorded its outcome and closed its workflow:\n\n{text}\n\nA message to it opens the workflow again."
        ),
        FleetReportKind::Failed => format!(
            "{who} stopped: {text}\n\nTell the user if they have to act on it; otherwise go on without it, or try again (a message to it, or a new slot)."
        ),
        FleetReportKind::Decision => format!(
            "The user decided what you raised for {who} otherwise than you suggested.\n\n{text}\n\n\
             Its agent is told; tell the other slots if their work depends on it."
        ),
    }
}

/// A section's summary as a report (Markdown).
#[must_use]
pub fn summary_text(s: &Summary) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut list = |title: &str, items: Vec<&str>| {
        if !items.is_empty() {
            let items: String = items.iter().map(|i| format!("\n- {}", i.trim())).collect();
            parts.push(format!("**{title}**{items}"));
        }
    };
    list("Done", s.done.iter().map(String::as_str).collect());
    list(
        "Remaining",
        s.remaining.iter().map(String::as_str).collect(),
    );
    list(
        "Follow-ups",
        s.follow_ups.iter().map(|f| f.title.as_str()).collect(),
    );
    if let Some(notes) = s.notes.as_deref().filter(|n| !n.trim().is_empty()) {
        parts.push(notes.trim().to_owned());
    }
    parts.join("\n\n")
}

/// An outcome as a report (Markdown).
#[must_use]
pub fn outcome_text(o: &Outcome) -> String {
    let mut out = o.summary.trim().to_owned();
    if !o.r#ref.is_empty() {
        let _ = write!(out, "\n\n{} ({})", o.r#ref, o.kind.as_str());
    }
    out
}

/// The option `text` picks, if it is one: the option as written, its label
/// (before " — "), or its number.
#[must_use]
pub fn matching_option(options: &[String], text: &str) -> Option<usize> {
    let want = text.trim().to_lowercase();
    let label = |o: &str| o.split(" — ").next().unwrap_or(o).trim().to_lowercase();
    options
        .iter()
        .position(|o| o.trim().to_lowercase() == want || label(o) == want)
        .or_else(|| {
            want.parse::<usize>()
                .ok()
                .filter(|n| (1..=options.len()).contains(n))
                .map(|n| n - 1)
        })
}

/// What `answer_slot` tells the stack owner's agent.
#[must_use]
pub fn answered_text(number: u32, raised: bool) -> String {
    if raised {
        format!(
            "Slot {number} goes on with your suggestion, and the user sees what you raised. If they \
             decide otherwise, slot {number} and you are told. Carry on; don't wait for them."
        )
    } else {
        format!("Slot {number} goes on with your answer.")
    }
}

/// What the stack owner reads about a message to a slot it manages that
/// can't take it yet.
#[must_use]
pub fn later_text(number: u32, why: &str) -> String {
    format!(
        "Slot {number} can't read it yet: {why}. Your message reaches its agent as soon as it can; \
         no need to send it again."
    )
}

/// What the stack owner reads when it messages a slot that waits for its
/// answer.
#[must_use]
pub fn answer_first(number: u32) -> String {
    format!(
        "Not sent: slot {number} waits for your answer. Give it with answer_slot (slot: \
         \"{number}\"); a message would only be read after that."
    )
}

/// The user decided a raised question otherwise, as the slot's agent reads
/// it. The decision leads: the flow shows a long message's first lines.
#[must_use]
pub fn changed_question_turn(q: &Question, decision: &str) -> String {
    format!(
        "I decided otherwise: {}\n\nYou asked: \"{}\"\n\n\
         You went on with the stack owner's suggestion: {}\n\nChange what depends on it.",
        decision.trim(),
        q.question.trim(),
        q.answer.as_deref().unwrap_or_default().trim()
    )
}

/// The user decided some of a raised review's findings otherwise.
#[must_use]
pub fn changed_review_turn(decision: &str) -> String {
    format!(
        "I decided otherwise on these findings of your code review:\n\n{}\n\nThe others stay as \
         the stack owner suggested. Change what depends on it.",
        decision.trim()
    )
}

/// The findings whose decision differs between `before` and `after`, one
/// numbered line each, as the slot's agent reads them.
#[must_use]
pub fn changed_findings(before: &Review, after: &Review) -> Option<String> {
    let lines: Vec<String> = before
        .findings
        .iter()
        .zip(&after.findings)
        .enumerate()
        .filter(|(_, (b, a))| {
            b.choice.unwrap_or(b.suggested) != a.choice.unwrap_or(a.suggested) || b.note != a.note
        })
        .map(|(i, (_, a))| {
            let what = match a.choice.unwrap_or(a.suggested) {
                FindingAction::Fix => "fix it".to_owned(),
                FindingAction::Dismiss => "leave it as it is".to_owned(),
                FindingAction::Decide => a.note.as_deref().unwrap_or_default().replace('\n', " "),
            };
            format!("{}: {what}", finding_line(i, a))
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The user answered a raised question otherwise than suggested (Markdown).
#[must_use]
pub fn changed_question_text(question: &str, suggested: &str, decision: &str) -> String {
    format!(
        "{}\n\n- Suggested: {}\n- Decided: {}",
        question.trim(),
        suggested.trim(),
        decision.trim()
    )
}

/// The user decided some of a raised review's findings otherwise (Markdown):
/// `changed` as [`changed_findings`] has it.
#[must_use]
pub fn changed_review_text(r: &Review, changed: &str) -> String {
    format!(
        "{}\n\nDecided otherwise:\n\n{}",
        review_line(r),
        changed.trim()
    )
}

/// How an answer that comes as a turn of its own opens: the tool call that
/// waited for it is gone.
#[must_use]
pub fn answer_lead(by: AnsweredBy) -> &'static str {
    match by {
        AnsweredBy::User => "My answer",
        AnsweredBy::Owner => "The stack owner's answer",
        AnsweredBy::Suggestion => {
            "The stack owner's suggestion, to go on with (the user may still decide otherwise)"
        }
    }
}

/// The status that says whose answer it was.
#[must_use]
pub fn answered_status(by: AnsweredBy) -> RoutedStatus {
    match by {
        AnsweredBy::User => RoutedStatus::Returned,
        AnsweredBy::Owner => RoutedStatus::Answered,
        AnsweredBy::Suggestion => RoutedStatus::Raised,
    }
}
