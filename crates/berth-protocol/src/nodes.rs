//! Event-flow node payloads (AGENTS.md §5.1).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// What sparked a workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    GhIssue,
    GhPr,
    Linear,
    Posthog,
    Thought,
    FollowUp,
    /// A Claude Code session from the repo's history, resumed (ADR 0010).
    Session,
}

impl OriginKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GhIssue => "gh_issue",
            Self::GhPr => "gh_pr",
            Self::Linear => "linear",
            Self::Posthog => "posthog",
            Self::Thought => "thought",
            Self::FollowUp => "follow_up",
            Self::Session => "session",
        }
    }

    /// Human label for UI chips.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::GhIssue => "GitHub issue",
            Self::GhPr => "GitHub PR",
            Self::Linear => "Linear",
            Self::Posthog => "PostHog",
            Self::Thought => "Thought",
            Self::FollowUp => "Follow-up",
            Self::Session => "Claude Code session",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Origin {
    pub kind: OriginKind,
    /// Issue/PR number or URL, Linear key, follow-up id, … Empty for a thought.
    #[serde(default)]
    pub r#ref: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// Extra instructions the user typed when creating the workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub custom_prompt: Option<String>,
    /// Where the origin lives (the issue, PR or error page), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FollowUp {
    pub id: String,
    pub title: String,
    pub description: String,
}

/// Which side of a diff a review comment is anchored to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    Old,
    New,
}

impl DiffSide {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }
}

/// Review-view diff presets (AGENTS.md §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DiffPreset {
    Section,
    Workflow,
    Branch,
    Custom,
}

impl DiffPreset {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Section => "section",
            Self::Workflow => "workflow",
            Self::Branch => "branch",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ReviewComment {
    pub preset: DiffPreset,
    pub path: String,
    pub line: u32,
    pub side: DiffSide,
    pub body: String,
}

/// A file shown in the flow: a user's attachment or an agent's artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FileRef {
    pub id: String,
    /// File name (no directories).
    pub name: String,
    pub mime: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// Where the agent sees the file, inside the slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub slot_path: Option<String>,
    /// The app's own copy, which the UI renders (set by the app).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stored: Option<String>,
    /// A preview image for files that are not images (set by the app).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thumbnail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Prompt {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<Vec<ReviewComment>>")]
    pub review_comments: Vec<ReviewComment>,
    /// Files the user attached (dragged onto the composer, picked, or pasted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<Vec<FileRef>>")]
    pub attachments: Vec<FileRef>,
    /// The user decided something a stack owner had raised otherwise than it
    /// suggested: Berth wrote this to the slot for them (ADR 0043).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub decision: bool,
}

/// Something the agent made for the user to see (`present_artifact`): a
/// screenshot, a screen recording, a rendered report, …
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Artifact {
    pub artifact_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
    pub file: FileRef,
    /// Why the app could not copy the file out of the slot, if it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Question {
    pub question_id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    pub allow_free_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub answer: Option<String>,
    /// Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub answered_at: Option<i64>,
    /// In a managed slot: where it stands with the stack owner (ADR 0043).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub routed: Option<Routed>,
}

/// Where a managed slot's question or review stands with its stack owner
/// (ADR 0043).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RoutedStatus {
    /// The stack owner has it; the slot's agent waits for its answer.
    WithOwner,
    /// The stack owner answered it.
    Answered,
    /// The stack owner couldn't decide: the slot's agent goes on with its
    /// suggestion, and the user decides when they like.
    Raised,
    /// Raised; the user kept the suggestion.
    Kept,
    /// Raised; the user decided otherwise (`Routed::decision`).
    Changed,
    /// The user's to answer, as any slot's question is (`Routed::why`).
    Returned,
    /// The slot's agent went on without an answer (its round ended first).
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Routed {
    pub owner_slot_id: String,
    pub owner_workflow_id: String,
    /// The stack owner's name when it was asked.
    pub owner_name: String,
    pub status: RoutedStatus,
    /// Raised: what the stack owner leaves to the user, in its words.
    /// Returned: why the stack owner doesn't answer it, said to the user
    /// (absent when they took it over).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub why: Option<String>,
    /// Changed: what the user decided instead, as the agents read it. The
    /// question's `answer` stays the suggestion the agent went on with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub decision: Option<String>,
    /// When the user kept or changed the suggestion (unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub decided_at: Option<i64>,
    /// Changed: the slot's agent hasn't heard of it yet; its next turn says it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub untold: bool,
    /// The stack owner ended a round without answering and was reminded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional, as = "Option<bool>")]
    pub reminded: bool,
}

/// How much a review finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FindingLevel {
    Low,
    Mid,
    High,
}

impl FindingLevel {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Mid => "mid",
            Self::High => "high",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Mid => "Mid",
            Self::High => "High",
        }
    }
}

/// What to do about a finding: the agent suggests one, the user picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FindingAction {
    /// Change the code.
    Fix,
    /// Leave it as it is.
    Dismiss,
    /// The user says what to do, in their own words.
    Decide,
}

impl FindingAction {
    pub const ALL: [Self; 3] = [Self::Fix, Self::Dismiss, Self::Decide];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fix => "fix",
            Self::Dismiss => "dismiss",
            Self::Decide => "decide",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Fix => "Fix",
            Self::Dismiss => "Dismiss",
            Self::Decide => "Decide",
        }
    }
}

/// One code review finding, and what the user chose to do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Finding {
    pub level: FindingLevel,
    /// One line: what is wrong.
    pub title: String,
    /// Why it matters and what a fix would be.
    pub detail: String,
    /// Where it is, relative to the checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub line: Option<u32>,
    /// What the agent recommends; the user's choice starts here.
    pub suggested: FindingAction,
    /// What the user chose, once the decisions are sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub choice: Option<FindingAction>,
    /// The user's own words, for `decide`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub note: Option<String>,
}

/// Code review findings the agent presented (`present_review`); the round
/// waits for the user's decision on each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Review {
    pub review_id: String,
    /// What was reviewed, and the overall verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub summary: Option<String>,
    pub findings: Vec<Finding>,
    /// When the user sent their decisions (unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub answered_at: Option<i64>,
    /// In a managed slot: where it stands with the stack owner (ADR 0043).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub routed: Option<Routed>,
}

/// What a managed slot's agent reports to its stack owner by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FleetReportKind {
    /// It ended a section.
    Summary,
    /// It answered (`reply`), in a round the user didn't start.
    Reply,
    /// It recorded its workflow's outcome.
    Outcome,
    /// Its slot or its agent failed.
    Failed,
    /// The user decided one of its raised questions otherwise.
    Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FleetReport {
    pub kind: FleetReportKind,
    /// Markdown.
    pub text: String,
}

/// What reached the stack owner. A question or review is a copy of the one
/// in the managed slot's flow; both say the same as it is answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum FleetItem {
    Question(Question),
    Review(Review),
    Report(FleetReport),
}

/// In a stack owner's flow: something one of its managed slots sent up
/// (ADR 0043).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Fleet {
    /// The managed slot, its workflow, and its name then.
    pub peer_slot_id: String,
    pub peer_workflow_id: String,
    pub peer_name: String,
    pub item: FleetItem,
}

impl Fleet {
    /// Where the question or review stands; a report has no such thing.
    #[must_use]
    pub fn routed(&self) -> Option<&Routed> {
        match &self.item {
            FleetItem::Question(q) => q.routed.as_ref(),
            FleetItem::Review(r) => r.routed.as_ref(),
            FleetItem::Report(_) => None,
        }
    }

    /// The id of the question or review.
    #[must_use]
    pub fn ask_id(&self) -> Option<&str> {
        match &self.item {
            FleetItem::Question(q) => Some(&q.question_id),
            FleetItem::Review(r) => Some(&r.review_id),
            FleetItem::Report(_) => None,
        }
    }
}

/// A slash command Claude Code ran by itself, without the model (`/context`,
/// `/usage`), and what it printed (ADR 0015).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Command {
    /// As the user typed it: `/context`.
    pub command: String,
    /// What it printed, markdown; empty when it printed nothing.
    #[serde(default)]
    pub output: String,
}

/// The model refused a request (ADR 0016): Claude Code went on with its
/// fallback model, or the round stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Refusal {
    /// The model that refused.
    pub model: String,
    /// The model that answered instead, if one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fallback_model: Option<String>,
    /// The refusal's category (`cyber`, `bio`, …), when the API gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub category: Option<String>,
    /// The API's explanation, for display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub explanation: Option<String>,
    /// A subagent's request, not the main conversation's.
    #[serde(default)]
    pub subagent: bool,
}

/// Who compacted the conversation: the user (`/compact`) or Claude Code, as
/// the context window filled up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CompactTrigger {
    Manual,
    Auto,
}

/// Claude Code compacted the conversation: what came before is a summary now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Compacted {
    pub trigger: CompactTrigger,
    /// The context before, in tokens.
    #[ts(type = "number")]
    pub pre_tokens: u64,
    /// The context after, when Claude Code says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub post_tokens: Option<u64>,
}

/// The user rewound the conversation to here: the Prompt that stood here and
/// everything after it were dropped, and the agent resumes from the moment
/// before it. Files were not rewound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Rewind {
    /// Rounds dropped, the rewound prompt's included.
    pub dropped_rounds: u32,
    /// When the first dropped round started and the last one ended (unix ms).
    #[ts(type = "number")]
    pub from: i64,
    #[ts(type = "number")]
    pub to: i64,
}

/// A session from the repo's history was opened in this slot (ADR 0010): the
/// conversation goes on here, in this checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Reopened {
    /// The slot's name and checkout, as the agent sees it, and its branch.
    pub slot: String,
    pub checkout: String,
    pub branch: String,
    /// Where the conversation ran before, when it was another checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub from_checkout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub from_branch: Option<String>,
}

/// The conversation went on with another agent (ADR 0039): from here a fresh
/// session of `to`, told the flow so far; `from`'s session ended here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Handover {
    pub from: crate::Agent,
    pub to: crate::Agent,
    /// `from`'s session as it ended, and a rewind it had pending: a switch
    /// back before anything else happened takes them up again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resume_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Decision {
    pub title: String,
    pub rationale: String,
    #[serde(default)]
    pub affects: Vec<String>,
    pub reversible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Summary {
    pub done: Vec<String>,
    pub remaining: Vec<String>,
    #[serde(default)]
    pub follow_ups: Vec<FollowUp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    Pr,
    Commit,
    Branch,
    /// A page published to claude.ai with Claude Code's Artifact tool (ADR 0020).
    ClaudeArtifact,
    None,
}

impl OutcomeKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pr => "pr",
            Self::Commit => "commit",
            Self::Branch => "branch",
            Self::ClaudeArtifact => "claude_artifact",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Outcome {
    pub kind: OutcomeKind,
    /// PR URL/number, commit SHA, branch name, or the Claude artifact's
    /// claude.ai link. Empty for `none`.
    #[serde(default)]
    pub r#ref: String,
    pub summary: String,
    #[serde(default)]
    pub follow_ups: Vec<FollowUp>,
    /// A Claude artifact's title, from the Artifact tool's publish result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubagentSpawn {
    pub branch_id: String,
    pub agent_name: String,
    pub description: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parallel_group: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BranchStatus {
    Ok,
    Error,
    Cancelled,
}

impl BranchStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct CollectResults {
    pub branch_id: String,
    pub result_text: String,
    #[ts(type = "number")]
    pub duration_ms: u64,
    /// `None` when the SDK does not report per-subagent cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cost_usd: Option<f64>,
    pub tool_calls: u32,
    #[serde(default)]
    pub touched_files: Vec<String>,
    pub status: BranchStatus,
}

/// The agent's answer to the user (`reply`, ADR 0019): a round that answered
/// or discussed something and changed nothing to review. Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Reply {
    pub message: String,
}

/// Which side of a slot-to-slot message a flow shows (ADR 0021).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    Sent,
    Received,
}

/// Where a slot-to-slot message stands. Both sides show the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    /// It started the recipient's agent, in a round of its own.
    Woke,
    /// It joined the round the recipient's agent was in.
    Joined,
    /// It waits for the user in the recipient's slot.
    Held,
    /// The user sent it on to the agent after it was held.
    Released,
    /// The user dismissed it.
    Dismissed,
}

/// A message one slot's agent sent another's (`message_slot`, ADR 0021).
/// The sender's flow and the recipient's each have a node for it, with the
/// same `message_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SlotMessage {
    pub message_id: String,
    pub direction: MessageDirection,
    /// The other side: the slot it went to, or came from, and its workflow.
    pub peer_slot_id: String,
    pub peer_workflow_id: String,
    /// The other slot's name when it was sent.
    pub peer_name: String,
    /// Markdown, as the agent wrote it.
    pub text: String,
    /// How many agent messages in a row led to it without the user; one
    /// past the limit is held (the loop guard).
    pub hop: u32,
    pub status: MessageStatus,
    /// Why it is held, said to the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub held_because: Option<String>,
    /// When the user released or dismissed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub settled_at: Option<i64>,
}

/// Node discriminant; matches the `nodes.kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Origin,
    Prompt,
    Question,
    Decision,
    Summary,
    Outcome,
    SubagentSpawn,
    CollectResults,
    Artifact,
    Review,
    Rewind,
    Reopened,
    Handover,
    Command,
    Compacted,
    Refusal,
    Reply,
    Message,
    Fleet,
}

impl NodeKind {
    pub const ALL: [NodeKind; 19] = [
        Self::Origin,
        Self::Prompt,
        Self::Question,
        Self::Decision,
        Self::Summary,
        Self::Outcome,
        Self::SubagentSpawn,
        Self::CollectResults,
        Self::Artifact,
        Self::Review,
        Self::Rewind,
        Self::Reopened,
        Self::Handover,
        Self::Command,
        Self::Compacted,
        Self::Refusal,
        Self::Reply,
        Self::Message,
        Self::Fleet,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Origin => "origin",
            Self::Prompt => "prompt",
            Self::Question => "question",
            Self::Decision => "decision",
            Self::Summary => "summary",
            Self::Outcome => "outcome",
            Self::SubagentSpawn => "subagent_spawn",
            Self::CollectResults => "collect_results",
            Self::Artifact => "artifact",
            Self::Review => "review",
            Self::Rewind => "rewind",
            Self::Reopened => "reopened",
            Self::Handover => "handover",
            Self::Command => "command",
            Self::Compacted => "compacted",
            Self::Refusal => "refusal",
            Self::Reply => "reply",
            Self::Message => "message",
            Self::Fleet => "fleet",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// A node's payload, discriminated by kind.
///
/// Stored as `nodes.kind` + `nodes.payload_json` (the inner struct).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum NodePayload {
    Origin(Origin),
    Prompt(Prompt),
    Question(Question),
    Decision(Decision),
    Summary(Summary),
    Outcome(Outcome),
    SubagentSpawn(SubagentSpawn),
    CollectResults(CollectResults),
    Artifact(Artifact),
    Review(Review),
    Rewind(Rewind),
    Reopened(Reopened),
    Handover(Handover),
    Command(Command),
    Compacted(Compacted),
    Refusal(Refusal),
    Reply(Reply),
    Message(SlotMessage),
    Fleet(Fleet),
}

impl NodePayload {
    #[must_use]
    pub fn kind(&self) -> NodeKind {
        match self {
            Self::Origin(_) => NodeKind::Origin,
            Self::Prompt(_) => NodeKind::Prompt,
            Self::Question(_) => NodeKind::Question,
            Self::Decision(_) => NodeKind::Decision,
            Self::Summary(_) => NodeKind::Summary,
            Self::Outcome(_) => NodeKind::Outcome,
            Self::SubagentSpawn(_) => NodeKind::SubagentSpawn,
            Self::CollectResults(_) => NodeKind::CollectResults,
            Self::Artifact(_) => NodeKind::Artifact,
            Self::Review(_) => NodeKind::Review,
            Self::Rewind(_) => NodeKind::Rewind,
            Self::Reopened(_) => NodeKind::Reopened,
            Self::Handover(_) => NodeKind::Handover,
            Self::Command(_) => NodeKind::Command,
            Self::Compacted(_) => NodeKind::Compacted,
            Self::Refusal(_) => NodeKind::Refusal,
            Self::Reply(_) => NodeKind::Reply,
            Self::Message(_) => NodeKind::Message,
            Self::Fleet(_) => NodeKind::Fleet,
        }
    }

    /// Serialize the inner payload (without the kind tag).
    pub fn payload_json(&self) -> serde_json::Result<String> {
        match self {
            Self::Origin(p) => serde_json::to_string(p),
            Self::Prompt(p) => serde_json::to_string(p),
            Self::Question(p) => serde_json::to_string(p),
            Self::Decision(p) => serde_json::to_string(p),
            Self::Summary(p) => serde_json::to_string(p),
            Self::Outcome(p) => serde_json::to_string(p),
            Self::SubagentSpawn(p) => serde_json::to_string(p),
            Self::CollectResults(p) => serde_json::to_string(p),
            Self::Artifact(p) => serde_json::to_string(p),
            Self::Review(p) => serde_json::to_string(p),
            Self::Rewind(p) => serde_json::to_string(p),
            Self::Reopened(p) => serde_json::to_string(p),
            Self::Handover(p) => serde_json::to_string(p),
            Self::Command(p) => serde_json::to_string(p),
            Self::Compacted(p) => serde_json::to_string(p),
            Self::Refusal(p) => serde_json::to_string(p),
            Self::Reply(p) => serde_json::to_string(p),
            Self::Message(p) => serde_json::to_string(p),
            Self::Fleet(p) => serde_json::to_string(p),
        }
    }

    /// Inverse of [`NodePayload::kind`] + [`NodePayload::payload_json`].
    pub fn from_parts(kind: NodeKind, json: &str) -> serde_json::Result<Self> {
        Ok(match kind {
            NodeKind::Origin => Self::Origin(serde_json::from_str(json)?),
            NodeKind::Prompt => Self::Prompt(serde_json::from_str(json)?),
            NodeKind::Question => Self::Question(serde_json::from_str(json)?),
            NodeKind::Decision => Self::Decision(serde_json::from_str(json)?),
            NodeKind::Summary => Self::Summary(serde_json::from_str(json)?),
            NodeKind::Outcome => Self::Outcome(serde_json::from_str(json)?),
            NodeKind::SubagentSpawn => Self::SubagentSpawn(serde_json::from_str(json)?),
            NodeKind::CollectResults => Self::CollectResults(serde_json::from_str(json)?),
            NodeKind::Artifact => Self::Artifact(serde_json::from_str(json)?),
            NodeKind::Review => Self::Review(serde_json::from_str(json)?),
            NodeKind::Rewind => Self::Rewind(serde_json::from_str(json)?),
            NodeKind::Reopened => Self::Reopened(serde_json::from_str(json)?),
            NodeKind::Handover => Self::Handover(serde_json::from_str(json)?),
            NodeKind::Command => Self::Command(serde_json::from_str(json)?),
            NodeKind::Compacted => Self::Compacted(serde_json::from_str(json)?),
            NodeKind::Refusal => Self::Refusal(serde_json::from_str(json)?),
            NodeKind::Reply => Self::Reply(serde_json::from_str(json)?),
            NodeKind::Message => Self::Message(serde_json::from_str(json)?),
            NodeKind::Fleet => Self::Fleet(serde_json::from_str(json)?),
        })
    }
}
