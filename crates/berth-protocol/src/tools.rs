//! Inputs of the agent-facing "berth" MCP tools (AGENTS.md §5.2).
//!
//! These structs are the single source of truth for the tool schemas. The sidecar's
//! zod schemas are type-checked against the generated TypeScript.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::nodes::{FindingAction, FindingLevel, OutcomeKind};

/// MCP server name; tools surface to the agent as `mcp__berth__<tool>`.
pub const MCP_SERVER_NAME: &str = "berth";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ToolName {
    RecordDecision,
    AskUser,
    WriteSummary,
    RecordOutcome,
    RequestSlot,
    PresentArtifact,
    PresentReview,
    Reply,
    MessageSlot,
    AnswerSlot,
}

impl ToolName {
    pub const ALL: [ToolName; 10] = [
        Self::RecordDecision,
        Self::AskUser,
        Self::WriteSummary,
        Self::RecordOutcome,
        Self::RequestSlot,
        Self::PresentArtifact,
        Self::PresentReview,
        Self::Reply,
        Self::MessageSlot,
        Self::AnswerSlot,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecordDecision => "record_decision",
            Self::AskUser => "ask_user",
            Self::WriteSummary => "write_summary",
            Self::RecordOutcome => "record_outcome",
            Self::RequestSlot => "request_slot",
            Self::PresentArtifact => "present_artifact",
            Self::PresentReview => "present_review",
            Self::Reply => "reply",
            Self::MessageSlot => "message_slot",
            Self::AnswerSlot => "answer_slot",
        }
    }

    /// Terminal tools end a round (§5.3).
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::AskUser
                | Self::PresentReview
                | Self::WriteSummary
                | Self::RecordOutcome
                | Self::Reply
        )
    }

    /// Only `record_decision` is callable inside a subagent branch (§5.4).
    #[must_use]
    pub fn allowed_in_subagent(self) -> bool {
        matches!(self, Self::RecordDecision)
    }

    /// Description shown to the model.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::RecordDecision => {
                "Announce a decision the moment you make it: an approach chosen, a trade-off \
                 accepted, a convention adopted. One decision per call. Non-blocking."
            }
            Self::AskUser => {
                "Ask the user a question and wait for the answer. Use when you are blocked on a \
                 choice that is genuinely theirs. Offer `options` when the answer is one of a few \
                 choices; write each as \"Short label — one-line consequence\". Ends the round \
                 while waiting; the answer resumes it."
            }
            Self::WriteSummary => {
                "End the round with a summary of what was done and what remains. Ends the current \
                 section; the user reviews the section diff next. List follow-ups that deserve \
                 their own workflow."
            }
            Self::RecordOutcome => {
                "Record how the workflow ended (usually the PR you opened with `gh`). Ends the \
                 workflow. Use kind=pr with the PR URL as ref. When the result is a page you \
                 published with the Artifact tool, use kind=claude_artifact with its claude.ai \
                 link as ref."
            }
            Self::RequestSlot => {
                "Ask the app to create a new slot with its own workflow (for example to pursue a \
                 follow-up in parallel). The current workflow continues here. The user must \
                 approve, unless you are the stack owner of a fleet: then the slot starts at \
                 once, managed by you, and `purpose` is all its agent knows of the task."
            }
            Self::PresentArtifact => {
                "Show the user a file you made: a screenshot, a screen recording, a rendered chart or \
                 page, a report. Save it first, then pass its path and a short title. The app copies \
                 it and shows it as a card in the event flow. Non-blocking."
            }
            Self::PresentReview => {
                "Present code review findings and wait for the user's decision on each. One \
                 finding per issue: its level (high: a bug, data loss or a security hole; mid: \
                 worth fixing before merge; low: a nit), a one-line title, the detail (why it \
                 matters, what a fix would be), where it is, and what you suggest: fix, dismiss \
                 (not worth changing), or decide (a judgment call that is theirs). The user picks \
                 for each and the decisions come back as the result: fix what they marked fix, \
                 leave the dismissed ones, follow their words on the rest. Ends the round while \
                 waiting; the decisions resume it."
            }
            Self::Reply => {
                "End the round with your answer to the user, when you answered a question or \
                 discussed something and changed nothing for them to review. The message is \
                 Markdown and shows in the flow under their message: answer fully there, since \
                 they don't read your other text. Does not end the section. When you changed \
                 files, use write_summary instead."
            }
            Self::MessageSlot => {
                "Send a message to the agent in another slot of this repository, when its work \
                 needs to know something: a bug you found in the part it builds, an interface \
                 you need from it or changed for it, an answer to its message. Name the slot as \
                 the user or its message did: its number (\"slot 2\"), name or title. Its agent \
                 reads the message at its next step, or starts on it if it was idle; the user \
                 sees it in both slots. Don't fix the other slot's code yourself. Any answer comes back to you \
                 as a message. The result says whether it was delivered or is held for the \
                 user. Non-blocking; not a terminal tool."
            }
            Self::AnswerSlot => {
                "Answer what a slot you manage asked: its agent waits for you. For a question, \
                 give `answer`: one of its options, or your own words. For code review findings, \
                 give `decisions`, one per finding by its number: fix, dismiss, or decide with a \
                 `note` that says what to do; a finding you leave out goes as its agent suggests. \
                 When the call is the user's and not yours to make, still give the answer you \
                 would suggest, and say in `raise_to_user` what they have to decide and why: the \
                 slot goes on with your suggestion at once, and the user confirms or changes it \
                 when they like. Non-blocking; not a terminal tool."
            }
        }
    }
}

/// A follow-up as the agent writes it. The sidecar assigns `id` when omitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FollowUpInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub id: Option<String>,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RecordDecisionInput {
    pub title: String,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub affects: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reversible: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AskUserInput {
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub allow_free_text: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WriteSummaryInput {
    pub done: Vec<String>,
    pub remaining: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub follow_ups: Option<Vec<FollowUpInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ReplyInput {
    /// The answer, in Markdown.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RecordOutcomeInput {
    pub kind: OutcomeKind,
    pub r#ref: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub follow_ups: Option<Vec<FollowUpInput>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RequestSlotInput {
    pub name: String,
    pub purpose: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub from_follow_up: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MessageSlotInput {
    /// The slot: its number ("2", "slot 2"), name or title.
    pub to: String,
    /// Markdown.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PresentArtifactInput {
    /// Path to the file, absolute or relative to the checkout.
    pub path: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
}

/// One finding as the agent writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FindingInput {
    pub level: FindingLevel,
    pub title: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub line: Option<u32>,
    pub suggested: FindingAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PresentReviewInput {
    pub findings: Vec<FindingInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub summary: Option<String>,
}

/// A stack owner's decision on one of a review's findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FindingDecision {
    /// The finding's number, from 1.
    pub finding: u32,
    pub action: FindingAction,
    /// What to do, for `decide`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnswerSlotInput {
    /// The managed slot that asked: its number ("2", "slot 2"), name or title.
    pub slot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub decisions: Option<Vec<FindingDecision>>,
    /// What the user has to decide, and why: the answer is a suggestion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub raise_to_user: Option<String>,
}

/// What `request_slot` returns to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RequestSlotResult {
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub slot_id: Option<String>,
    /// The new slot's number, which the other tools take ("slot 4").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub number: Option<u32>,
}
