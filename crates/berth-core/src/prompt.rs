//! Text the app sends to the agent (AGENTS.md §5.5).

use std::fmt::Write as _;

use crate::fleet::Standing;
use berth_protocol::{
    AnsweredBy, DiffPreset, FindingAction, FleetItem, FollowUp, Handover, MessageDirection,
    NodePayload, Origin, OriginKind, Prompt, Reopened, Review, ReviewComment, Routed, RoutedStatus,
};

/// Serialize a Prompt as the next user turn, with review comments grouped by preset:
///
/// ```text
/// Review comments on <preset> diff:
/// - <path>:<line> (<old|new>): <comment>
/// ```
#[must_use]
pub fn serialize_prompt(prompt: &Prompt) -> String {
    let mut out = prompt.text.trim().to_owned();
    let mut presets: Vec<DiffPreset> = Vec::new();
    for c in &prompt.review_comments {
        if !presets.contains(&c.preset) {
            presets.push(c.preset);
        }
    }
    for preset in presets {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let _ = write!(out, "Review comments on {} diff:", preset.as_str());
        for c in prompt.review_comments.iter().filter(|c| c.preset == preset) {
            let _ = write!(out, "\n- {}", comment_line(c));
        }
    }
    if !prompt.attachments.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("Attached files:");
        for f in &prompt.attachments {
            let _ = write!(
                out,
                "\n- {} ({}, {}): {}",
                f.name,
                f.mime,
                crate::files::human_size(f.size_bytes),
                f.slot_path.as_deref().unwrap_or("not copied into the slot")
            );
        }
    }
    out
}

fn comment_line(c: &ReviewComment) -> String {
    format!(
        "{}:{} ({}): {}",
        c.path,
        c.line,
        c.side.as_str(),
        c.body.trim().replace('\n', " ")
    )
}

/// Leads the first prompt after a rewind (ADR 0009): the agent's memory went
/// back, the checkout did not.
pub const REWIND_NOTE: &str = "(The conversation was rewound to this point; what came after it \
was dropped. Files were not rewound: changes made after this point may still be in the checkout, \
so check `git status` and `git diff` before relying on what you remember.)";

/// Leads the first prompt after a session was opened from the history (ADR
/// 0010): where the conversation is now, and where it ran before.
#[must_use]
pub fn reopen_note(r: &Reopened) -> String {
    let here = format!(
        "slot `{}`, checkout `{}` on branch `{}`",
        r.slot, r.checkout, r.branch
    );
    match (&r.from_checkout, &r.from_branch) {
        (Some(from), branch) => format!(
            "(This conversation was reopened in another checkout: {here}. Earlier messages ran in \
             `{from}`{}; changes made there are here only if this branch has them. Work in this \
             checkout, and check `git status` and `git log` before relying on what you remember.)",
            branch
                .as_deref()
                .map(|b| format!(" (branch `{b}`)"))
                .unwrap_or_default()
        ),
        (None, _) => format!(
            "(This conversation was reopened after a pause, in {here}; the checkout may have \
             changed since. Check `git status` and `git log` before relying on what you remember.)"
        ),
    }
}

/// What a handover's note keeps of each thing said in the flow, at most.
const HANDOVER_ITEM: usize = 1_500;
/// What it keeps of the whole flow, at most: the origin and the latest.
const HANDOVER_FLOW: usize = 24_000;

/// Leads the first prompt after the conversation was handed to another agent
/// (ADR 0039): who it comes from, that the checkout is as that agent left it,
/// and the flow so far as the user followed it (`before`: the nodes ahead of
/// the handover), the latest kept when it runs long.
#[must_use]
pub fn handover_note(h: &Handover, before: &[crate::Node]) -> String {
    let (from, to) = (h.from.label(), h.to.label());
    let clip = |s: &str| -> String {
        let s = s.trim();
        match s.char_indices().nth(HANDOVER_ITEM) {
            Some((at, _)) => format!("{}…", &s[..at]),
            None => s.to_owned(),
        }
    };
    let list = |items: &[String]| {
        items
            .iter()
            .map(|i| format!("\n  - {}", clip(i)))
            .collect::<String>()
    };
    let mut origin = String::new();
    let mut said: Vec<String> = Vec::new();
    for n in before.iter().filter(|n| n.branch_id.is_none()) {
        let item = match &n.payload {
            NodePayload::Origin(o) => {
                origin = format!("What the workflow is for: {}", clip(&o.title));
                if !o.body.trim().is_empty() {
                    let _ = write!(origin, "\n{}", clip(&o.body));
                }
                continue;
            }
            NodePayload::Prompt(p) if !p.text.trim().is_empty() => {
                format!("The user: {}", clip(&p.text))
            }
            NodePayload::Decision(d) => format!(
                "{from} decided: {} ({})",
                clip(&d.title),
                clip(&d.rationale)
            ),
            NodePayload::Question(q) => match &q.answer {
                Some(a) => {
                    let mut t = format!(
                        "{from} asked: {}\n{} answered: {}",
                        clip(&q.question),
                        answered_by(q.routed.as_ref()),
                        clip(a)
                    );
                    if let Some(d) = q.routed.as_ref().and_then(|r| r.decision.as_deref()) {
                        let _ = write!(t, "\nThe user decided otherwise later: {}", clip(d));
                    }
                    t
                }
                None => format!("{from} asked: {}", clip(&q.question)),
            },
            NodePayload::Summary(s) => {
                let mut t = format!("{from} summed up the section. Done:{}", list(&s.done));
                if !s.remaining.is_empty() {
                    let _ = write!(t, "\nRemaining:{}", list(&s.remaining));
                }
                if !s.follow_ups.is_empty() {
                    let titles: Vec<String> =
                        s.follow_ups.iter().map(|f| f.title.clone()).collect();
                    let _ = write!(t, "\nFollow-ups:{}", list(&titles));
                }
                if let Some(notes) = s.notes.as_deref().filter(|n| !n.trim().is_empty()) {
                    let _ = write!(t, "\nNotes: {}", clip(notes));
                }
                t
            }
            NodePayload::Reply(r) => format!("{from} replied: {}", clip(&r.message)),
            NodePayload::Outcome(o) => format!(
                "{from} recorded the outcome ({}{}): {}",
                o.kind.as_str(),
                if o.r#ref.is_empty() {
                    String::new()
                } else {
                    format!(" {}", o.r#ref)
                },
                clip(&o.summary)
            ),
            NodePayload::Review(r) => {
                let findings: Vec<String> = r
                    .findings
                    .iter()
                    .map(|f| match (f.choice, f.note.as_deref()) {
                        (Some(c), Some(note)) => {
                            format!("{} — the user: {} ({note})", f.title, c.label())
                        }
                        (Some(c), None) => format!("{} — the user: {}", f.title, c.label()),
                        (None, _) => f.title.clone(),
                    })
                    .collect();
                format!("{from} presented a code review:{}", list(&findings))
            }
            NodePayload::Message(m) => match m.direction {
                MessageDirection::Sent => format!("{from} told {}: {}", m.peer_name, clip(&m.text)),
                MessageDirection::Received => {
                    format!("{} told {from}: {}", m.peer_name, clip(&m.text))
                }
            },
            // What the slots it managed sent up (ADR 0043).
            NodePayload::Fleet(f) => match &f.item {
                FleetItem::Question(q) => match &q.answer {
                    Some(a) => format!(
                        "{} asked {from}: {}\n{} answered: {}",
                        f.peer_name,
                        clip(&q.question),
                        answered_by(q.routed.as_ref()),
                        clip(a)
                    ),
                    None => format!("{} asked {from}: {}", f.peer_name, clip(&q.question)),
                },
                FleetItem::Review(r) => {
                    format!(
                        "{} showed {from} {}",
                        f.peer_name,
                        crate::fleet::review_line(r)
                    )
                }
                FleetItem::Report(r) => {
                    format!("{} reported to {from}: {}", f.peer_name, clip(&r.text))
                }
            },
            NodePayload::Artifact(a) => {
                format!("{from} showed the user a file: {}", clip(&a.title))
            }
            NodePayload::Handover(earlier) => format!(
                "(Handed over from {} to {} here.)",
                earlier.from.label(),
                earlier.to.label()
            ),
            _ => continue,
        };
        said.push(item);
    }
    // The latest, as much as fits.
    let mut kept: Vec<&str> = Vec::new();
    let mut size = origin.len();
    for item in said.iter().rev() {
        if size + item.len() > HANDOVER_FLOW {
            kept.push("(Earlier parts of the conversation are left out.)");
            break;
        }
        size += item.len();
        kept.push(item);
    }
    kept.reverse();
    let mut note = format!(
        "(This conversation was handed over to you from {from}. You are {to}, and you go on with it in the same checkout, \
         where the files are as {from} left them; check `git status` and `git diff` before relying on this. You don't have \
         {from}'s transcript: here is the conversation so far, as the user followed it.\n\n{origin}"
    );
    for item in kept {
        let _ = write!(note, "\n\n{item}");
    }
    note.push(')');
    note
}

/// Who answered a question, by where it stood with a stack owner.
fn answered_by(routed: Option<&Routed>) -> &'static str {
    match routed.map(|r| r.status) {
        None | Some(RoutedStatus::Returned) => "The user",
        Some(_) => "The stack owner",
    }
}

/// The first turn of a workflow, built from its Origin.
#[must_use]
pub fn origin_turn(origin: &Origin) -> String {
    let mut out = match origin.kind {
        OriginKind::GhIssue => format!(
            "Work on GitHub issue {}: {}",
            display_ref(&origin.r#ref),
            origin.title
        ),
        OriginKind::GhPr => format!(
            "Continue GitHub pull request {}: {}",
            display_ref(&origin.r#ref),
            origin.title
        ),
        OriginKind::Linear => format!("Work on Linear issue {}: {}", origin.r#ref, origin.title),
        OriginKind::Posthog => format!(
            "Investigate PostHog error {}: {}",
            origin.r#ref, origin.title
        ),
        OriginKind::FollowUp => format!("Follow-up: {}", origin.title),
        OriginKind::Session => format!("Continue: {}", origin.title),
        OriginKind::Thought => origin.title.clone(),
    };
    if !origin.body.trim().is_empty() {
        out.push_str("\n\n");
        out.push_str(origin.body.trim());
    }
    if let Some(extra) = origin
        .custom_prompt
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        out.push_str("\n\n");
        out.push_str(extra.trim());
    }
    out
}

fn display_ref(r: &str) -> String {
    if r.chars().all(|c| c.is_ascii_digit()) && !r.is_empty() {
        format!("#{r}")
    } else {
        r.to_owned()
    }
}

/// Context the app appends to the sidecar's system prompt.
#[must_use]
pub fn session_context(ctx: &SessionContext<'_>) -> String {
    let mut out = String::from("## Berth context\n");
    let _ = writeln!(out, "- Repository: {}", ctx.repo_name);
    let _ = writeln!(
        out,
        "- Slot {}: {} (type `{}`, agent placement `{}`)",
        ctx.slot_number, ctx.slot_name, ctx.slot_type, ctx.placement
    );
    if ctx.reused {
        let _ = writeln!(
            out,
            "- This slot is reused: the checkout is as earlier work left it, on branch `{}` (based on `{}`), \
             with any uncommitted changes and build output. Check `git status` before assuming a clean tree, \
             and don't reset it or switch branches unless the task asks for it.",
            ctx.branch, ctx.base_ref
        );
    } else {
        let _ = writeln!(
            out,
            "- Work on branch `{}` (based on `{}`).",
            ctx.branch, ctx.base_ref
        );
    }
    let _ = writeln!(
        out,
        "- Workflow origin: {} — {}",
        ctx.origin.kind.label(),
        ctx.origin.title
    );
    match ctx.fleet {
        Standing::None => {}
        Standing::Owner { managed, .. } if managed.is_empty() => {
            let _ = writeln!(
                out,
                "- You are the stack owner of a fleet. You manage no other slot yet: start them with \
                 `request_slot`."
            );
        }
        Standing::Owner { managed, .. } => {
            let _ = writeln!(
                out,
                "- You are the stack owner of a fleet. The slots you manage:"
            );
            for s in managed {
                let _ = writeln!(out, "  - {s}");
            }
        }
        Standing::Managed { owner, .. } => {
            let _ = writeln!(
                out,
                "- This slot is part of a fleet. Your stack owner is the agent in {owner}."
            );
        }
    }
    if !ctx.other_slots.is_empty() {
        let _ = writeln!(
            out,
            "- Other slots in this repository, each with its own agent (reach them with `message_slot`, \
             by number or name):"
        );
        for s in ctx.other_slots {
            let _ = writeln!(out, "  - {s}");
        }
    }
    if let Some(exec) = ctx.slot_exec {
        let _ = writeln!(
            out,
            "- Gates (tests, lint, builds) run inside the slot environment: `{exec} exec -- <command>`. \
             Edit files directly in the checkout."
        );
    }
    out
}

pub struct SessionContext<'a> {
    pub repo_name: &'a str,
    pub slot_name: &'a str,
    /// The slot's number in the repo, as the user sees it in the rail.
    pub slot_number: u32,
    pub slot_type: &'a str,
    pub placement: &'a str,
    pub branch: &'a str,
    pub base_ref: &'a str,
    pub origin: &'a Origin,
    /// The slot hosted an earlier workflow; its checkout is kept as is.
    pub reused: bool,
    /// `slot.sh` path when gates must go through `exec` (host placement).
    pub slot_exec: Option<&'a str>,
    /// The repo's other slots when the session starts, one line each
    /// (`messages::slot_line`: "Slot 2: \"Build the API\" (branch `berth/api`)").
    /// Those of its fleet are in `fleet`.
    pub other_slots: &'a [String],
    /// The slot's part in a fleet (ADR 0043).
    pub fleet: &'a Standing,
}

/// Origin for "Create slot from this" on a follow-up.
#[must_use]
pub fn follow_up_origin(follow_up: &FollowUp) -> Origin {
    Origin {
        kind: OriginKind::FollowUp,
        r#ref: follow_up.id.clone(),
        title: follow_up.title.clone(),
        body: follow_up.description.clone(),
        custom_prompt: None,
        url: None,
    }
}

/// How to deliver an answer when the question's tool call no longer exists
/// (the sidecar restarted while it was pending).
#[must_use]
pub fn answer_as_turn(question: &str, answer: &str, by: AnsweredBy) -> String {
    format!(
        "Earlier you asked: \"{}\"\n{}: {}",
        question.trim(),
        crate::fleet::answer_lead(by),
        answer.trim()
    )
}

/// The user's decisions on a review, one numbered line per finding:
///
/// ```text
/// 1. [high] Unchecked unwrap in the parser (src/parse.rs:42): fix it
/// 2. [low] Magic number (src/config.rs): my call: make it a setting
/// ```
#[must_use]
pub fn review_decisions(review: &Review) -> String {
    let mut out = String::new();
    for (i, f) in review.findings.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let _ = write!(out, "{}. [{}] {}", i + 1, f.level.as_str(), f.title.trim());
        match (&f.path, f.line) {
            (Some(path), Some(line)) => {
                let _ = write!(out, " ({path}:{line})");
            }
            (Some(path), None) => {
                let _ = write!(out, " ({path})");
            }
            _ => {}
        }
        let note = f.note.as_deref().unwrap_or("").trim().replace('\n', " ");
        let what = match f.choice.unwrap_or(f.suggested) {
            FindingAction::Fix => "fix it".to_owned(),
            FindingAction::Dismiss => "dismissed, leave it as it is".to_owned(),
            FindingAction::Decide => format!("my call: {note}"),
        };
        let _ = write!(out, ": {what}");
    }
    out
}

/// How to deliver review decisions when the `present_review` call no longer
/// exists (the sidecar restarted while it was pending).
#[must_use]
pub fn review_as_turn(review: &Review, by: AnsweredBy) -> String {
    let whose = match by {
        AnsweredBy::User => "My decisions",
        AnsweredBy::Owner => "The stack owner's decisions",
        AnsweredBy::Suggestion => {
            "What the stack owner suggests, to go on with (the user may still decide otherwise)"
        }
    };
    format!(
        "Earlier you presented code review findings. {whose}:\n{}",
        review_decisions(review)
    )
}

/// A git branch name for a new workflow: `berth/<slug>-<short id>`.
#[must_use]
pub fn branch_name(title: &str, id: &str) -> String {
    let mut slug = String::new();
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let short = crate::ids::short(id);
    if slug.is_empty() {
        format!("berth/{short}")
    } else {
        format!("berth/{slug}-{short}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use berth_protocol::DiffSide;

    #[test]
    fn prompt_with_review_comments_matches_spec() {
        let p = Prompt {
            text: "Please fix these".into(),
            attachments: vec![],
            review_comments: vec![
                ReviewComment {
                    preset: DiffPreset::Section,
                    path: "src/a.rs".into(),
                    line: 12,
                    side: DiffSide::New,
                    body: "rename this".into(),
                },
                ReviewComment {
                    preset: DiffPreset::Branch,
                    path: "b.rs".into(),
                    line: 3,
                    side: DiffSide::Old,
                    body: "why removed?\nreally".into(),
                },
                ReviewComment {
                    preset: DiffPreset::Section,
                    path: "src/c.rs".into(),
                    line: 1,
                    side: DiffSide::New,
                    body: "ok".into(),
                },
            ],
            decision: false,
        };
        assert_eq!(
            serialize_prompt(&p),
            "Please fix these\n\nReview comments on section diff:\n- src/a.rs:12 (new): rename this\n\
             - src/c.rs:1 (new): ok\n\nReview comments on branch diff:\n- b.rs:3 (old): why removed? really"
        );
        assert_eq!(
            serialize_prompt(&Prompt {
                text: "plain".into(),
                review_comments: vec![],
                attachments: vec![],
                decision: false,
            }),
            "plain"
        );
    }

    #[test]
    fn attachments_are_listed_with_slot_paths() {
        let p = Prompt {
            text: "What is wrong here?".into(),
            review_comments: vec![],
            attachments: vec![berth_protocol::FileRef {
                id: "f1".into(),
                name: "shot.png".into(),
                mime: "image/png".into(),
                size_bytes: 2048,
                slot_path: Some("/repo/.git/berth-attachments/f1/shot.png".into()),
                stored: None,
                thumbnail: None,
            }],
            decision: false,
        };
        assert_eq!(
            serialize_prompt(&p),
            "What is wrong here?\n\nAttached files:\n- shot.png (image/png, 2 KB): /repo/.git/berth-attachments/f1/shot.png"
        );
    }

    #[test]
    fn origin_turns() {
        let o = Origin {
            kind: OriginKind::GhIssue,
            r#ref: "42".into(),
            title: "Crash on start".into(),
            body: "Steps…".into(),
            custom_prompt: Some("Keep it small.".into()),
            url: None,
        };
        assert_eq!(
            origin_turn(&o),
            "Work on GitHub issue #42: Crash on start\n\nSteps…\n\nKeep it small."
        );
    }

    #[test]
    fn a_reused_slot_tells_the_agent_its_tree_is_kept() {
        let origin = Origin {
            kind: OriginKind::Thought,
            r#ref: String::new(),
            title: "Next task".into(),
            body: String::new(),
            custom_prompt: None,
            url: None,
        };
        let ctx = |reused| SessionContext {
            repo_name: "demo",
            slot_name: "fix",
            slot_number: 1,
            slot_type: "worktree",
            placement: "host",
            branch: "berth/fix",
            base_ref: "main",
            origin: &origin,
            reused,
            slot_exec: None,
            other_slots: &[],
            fleet: &Standing::None,
        };
        let fresh = session_context(&ctx(false));
        assert!(fresh.contains("Work on branch `berth/fix` (based on `main`)."));
        assert!(!fresh.contains("message_slot"));
        assert!(fresh.contains("- Slot 1: fix (type `worktree`"), "{fresh}");
        let others = ["Slot 2: \"Build the API\" (branch `berth/api`)".to_owned()];
        let with = session_context(&SessionContext {
            other_slots: &others,
            ..ctx(false)
        });
        assert!(
            with.contains(
                "by number or name):\n  - Slot 2: \"Build the API\" (branch `berth/api`)\n"
            ),
            "{with}"
        );
        let owner = session_context(&SessionContext {
            fleet: &Standing::Owner {
                ids: vec!["s2".into()],
                managed: others.to_vec(),
            },
            ..ctx(false)
        });
        assert!(
            owner.contains("The slots you manage:\n  - Slot 2: \"Build the API\""),
            "{owner}"
        );
        let managed = session_context(&SessionContext {
            fleet: &Standing::Managed {
                id: "s2".into(),
                owner: others[0].clone(),
            },
            ..ctx(false)
        });
        assert!(
            managed.contains("Your stack owner is the agent in Slot 2: \"Build the API\""),
            "{managed}"
        );
        let reused = session_context(&ctx(true));
        assert!(reused.contains("This slot is reused"));
        assert!(reused.contains("`git status`"));
        assert!(reused.contains("branch `berth/fix`"));
        assert!(!reused.contains("Work on branch"));
    }

    #[test]
    fn review_decisions_are_numbered_lines() {
        use berth_protocol::{Finding, FindingLevel};
        let finding =
            |level, title: &str, path: Option<&str>, line, choice, note: Option<&str>| Finding {
                level,
                title: title.into(),
                detail: "why".into(),
                path: path.map(Into::into),
                line,
                suggested: FindingAction::Fix,
                choice: Some(choice),
                note: note.map(Into::into),
            };
        let review = Review {
            review_id: "r".into(),
            summary: None,
            findings: vec![
                finding(
                    FindingLevel::High,
                    "Unchecked unwrap",
                    Some("src/a.rs"),
                    Some(42),
                    FindingAction::Fix,
                    None,
                ),
                finding(
                    FindingLevel::Mid,
                    "Shadows std",
                    Some("src/lib.rs"),
                    None,
                    FindingAction::Dismiss,
                    None,
                ),
                finding(
                    FindingLevel::Low,
                    "Magic number",
                    None,
                    None,
                    FindingAction::Decide,
                    Some(" make it\na setting "),
                ),
            ],
            answered_at: None,
            routed: None,
        };
        assert_eq!(
            review_decisions(&review),
            "1. [high] Unchecked unwrap (src/a.rs:42): fix it\n\
             2. [mid] Shadows std (src/lib.rs): dismissed, leave it as it is\n\
             3. [low] Magic number: my call: make it a setting"
        );
        assert!(
            review_as_turn(&review, AnsweredBy::User)
                .starts_with("Earlier you presented code review findings. My decisions:\n1. ")
        );
    }

    #[test]
    fn branch_names_are_slugged() {
        assert_eq!(
            branch_name("Fix: the  login bug!", "0193abcd-ffff"),
            "berth/fix-the-login-bug-0193abcd"
        );
        assert_eq!(branch_name("???", "0193abcd-ffff"), "berth/0193abcd");
    }
}
