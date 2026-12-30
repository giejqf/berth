//! Live GitHub status for the PR at the end of a workflow.

use std::sync::Arc;
use std::time::{Duration, Instant};

use berth_core::WorkflowState;
use berth_gh::PullReport;
use berth_protocol::OutcomeKind;
use gpui::{Context, Div, ParentElement as _, SharedString, Styled as _, div, px};

use super::RepoState;
use super::kit::{Btn, Tone, TypeExt as _, ago, link, now_ms, tag};
use super::nodes::{RowCtx, web_link};
use super::repo_state::{RailGroup, rail_group};
use crate::backend::{Command, PullAction};
use crate::theme::{Tokens, ty};

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Watch {
    report: Option<Arc<PullReport>>,
    error: Option<String>,
    updated: i64,
    due: Option<Instant>,
    failures: u32,
    busy: bool,
}

impl Watch {
    fn finish(&mut self, result: Result<Arc<PullReport>, String>) {
        self.busy = false;
        let seconds = match result {
            Ok(pr) => {
                let delay = match pr.state.as_str() {
                    "MERGED" => None,
                    "CLOSED" => Some(900),
                    _ if pr.running() || pr.mergeable == "UNKNOWN" => Some(60),
                    _ => Some(180),
                };
                self.updated = now_ms();
                self.report = Some(pr);
                self.error = None;
                self.failures = 0;
                delay
            }
            Err(error) => {
                self.error = Some(error);
                self.failures = (self.failures + 1).min(5);
                Some((30_u64 << self.failures).min(900))
            }
        };
        self.due = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    }

    pub(super) fn headline(&self) -> Option<String> {
        if self.error.is_some() {
            return Some("Status unavailable".into());
        }
        let p = self.report.as_ref()?;
        Some(if p.state == "MERGED" {
            "Merged".into()
        } else if p.state == "CLOSED" {
            "Closed".into()
        } else if p.failing() {
            "Checks failed".into()
        } else if p.mergeable == "CONFLICTING" {
            "Merge conflicts".into()
        } else if p.needs_review_work() {
            "Review feedback".into()
        } else if !p.requested.is_empty() {
            "Review requested".into()
        } else {
            checks(p).1
        })
    }
}

impl RepoState {
    /// Called on open, slot changes, focus and the window clock. Only the
    /// owning window checks each slot. Opening an archived slot opts it in.
    pub(super) fn refresh_pulls(&mut self) {
        let selected = self.selected_workflow_id();
        for entry in &self.slots {
            let Some(w) = &entry.workflow else { continue };
            if w.state != WorkflowState::Closed
                || !entry
                    .facts
                    .outcome
                    .as_ref()
                    .is_some_and(|o| o.kind == OutcomeKind::Pr && !o.r#ref.trim().is_empty())
                || (rail_group(entry) == RailGroup::Archived && selected.as_ref() != Some(&w.id))
            {
                continue;
            }
            let watch = self.pulls.entry(w.id.clone()).or_insert_with(|| {
                Arc::new(Watch {
                    due: Some(Instant::now()),
                    ..Watch::default()
                })
            });
            if !watch.busy && watch.due.is_some_and(|at| Instant::now() >= at) {
                Arc::make_mut(watch).busy = true;
                self.backend.send(Command::CheckPull {
                    workflow_id: w.id.clone(),
                    action: None,
                });
            }
        }
    }

    pub(super) fn pull_checked(
        &mut self,
        id: &str,
        result: Result<Arc<PullReport>, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(w) = self.pulls.get_mut(id) {
            Arc::make_mut(w).finish(result);
            cx.notify();
        }
    }
}

fn checks(pr: &PullReport) -> (Tone, String) {
    if pr.failing() {
        (Tone::Danger, "Checks failed".into())
    } else if pr.running() {
        (Tone::Accent, "Checks running".into())
    } else if pr.check_state.as_deref() == Some("SUCCESS") {
        (Tone::Done, "Checks passed".into())
    } else {
        (Tone::Neutral, "No checks".into())
    }
}

fn action(ctx: &RowCtx, which: Option<PullAction>) -> Btn {
    let id = ctx.view.workflow.id.clone();
    let state = ctx.state.clone();
    let label = which.map_or("Refresh", PullAction::label);
    let busy = ctx.pull.as_ref().is_some_and(|w| w.busy);
    Btn::new(label)
        .label(label)
        .medium()
        .disabled(busy)
        .tooltip(if which.is_some() {
            "Start a follow-up workflow in this slot"
        } else {
            "Check GitHub now"
        })
        .on_click(move |_, _, cx| {
            state.update(cx, |s, cx| {
                let w = s.pulls.entry(id.clone()).or_default();
                if !w.busy {
                    Arc::make_mut(w).busy = true;
                    s.backend.send(Command::CheckPull {
                        workflow_id: id.clone(),
                        action: which,
                    });
                    cx.notify();
                }
            });
        })
}

pub(super) fn panel(t: &Tokens, ctx: &RowCtx, reference: &str) -> Div {
    let watch = ctx.pull.as_deref();
    let mut header = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(8.))
        .child(div().medium().text_color(t.text).child("GitHub"));
    if let Some(w) = watch {
        if w.busy {
            header = header.child("Checking…");
        } else if w.updated > 0 {
            header = header.child(format!("Updated {}", ago(w.updated)));
        }
    }
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .border_t_1()
        .border_color(t.border)
        .pt(px(8.))
        .ty(ty::META)
        .text_color(t.text2)
        .child(header.child(div().ml_auto().child(action(ctx, None).ghost())));
    let Some(w) = watch else { return body };
    if let Some(error) = &w.error {
        let why = error
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(180)
            .collect::<String>();
        body = body.child(
            div()
                .text_color(t.danger)
                .child(format!("Couldn’t refresh GitHub. {why}")),
        );
    }
    let Some(pr) = &w.report else { return body };
    let row = || div().flex().flex_wrap().items_center().gap(px(6.));
    let mut status = row();
    if web_link(Some(reference)).is_none()
        && let Some(url) = web_link(Some(&pr.url))
    {
        status = status.child(link(
            "pr-url",
            format!("PR #{}", pr.number),
            t,
            move |_, _, cx| cx.open_url(&url),
        ));
    }
    if pr.state != "OPEN" {
        return body.child(status.child(tag(
            t,
            Tone::Neutral,
            if pr.state == "MERGED" {
                "Merged"
            } else {
                "Closed"
            },
        )));
    }
    if pr.draft {
        status = status.child(tag(t, Tone::Neutral, "Draft"));
    }
    let (tone, label) = checks(pr);
    status = status.child(tag(t, tone, label));
    let (tone, merge) = match pr.mergeable.as_str() {
        "MERGEABLE" => (Tone::Neutral, "No conflicts"),
        "CONFLICTING" => (Tone::Danger, "Merge conflicts"),
        _ => (Tone::Neutral, "Checking conflicts"),
    };
    status = status.child(tag(t, tone, merge));
    let review = match pr.decision.as_deref() {
        Some("APPROVED") => Some((Tone::Done, "Approved")),
        Some("CHANGES_REQUESTED") => Some((Tone::Danger, "Changes requested")),
        Some("REVIEW_REQUIRED") => Some((Tone::Neutral, "Review required")),
        _ => None,
    };
    if let Some((tone, label)) = review {
        status = status.child(tag(t, tone, label));
    }
    body = body.child(status);
    if !pr.requested.is_empty() {
        body = body.child(format!("Review requested from {}", pr.requested.join(", ")));
    }
    for (i, f) in pr.failed.iter().take(4).enumerate() {
        let mut check = row().child(div().min_w_0().truncate().child(format!(
            "{} · {}",
            f.name,
            f.result.to_lowercase()
        )));
        if let Some(url) = web_link(f.url.as_deref()) {
            check = check.child(link(
                SharedString::from(format!("check-{i}")),
                "Details",
                t,
                move |_, _, cx| cx.open_url(&url),
            ));
        }
        body = body.child(check);
    }
    if !pr.feedback.is_empty() {
        body = body.child(super::kit::plural(
            pr.feedback.len(),
            "review note",
            "review notes",
        ));
    }
    if pr.failed.len() > 4 || pr.checks > 100 || pr.more_threads {
        body = body.child("See the PR for the complete list.");
    }
    if pr.failing() || pr.needs_review_work() {
        let mut buttons = row();
        if pr.failing() {
            buttons = buttons.child(action(ctx, Some(PullAction::Checks)));
        }
        if pr.needs_review_work() {
            buttons = buttons.child(action(ctx, Some(PullAction::Reviews)));
        }
        body = body.child(buttons);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_checks_of_github_back_off_and_allow_manual_retry() {
        let mut watch = Watch::default();
        for seconds in [60, 120, 240, 480, 900, 900] {
            watch.busy = true;
            let start = Instant::now();
            watch.finish(Err("GitHub unavailable".into()));
            let delay = Duration::from_secs(seconds);
            assert!(!watch.busy);
            assert!(
                watch
                    .due
                    .is_some_and(|at| (start + delay..=Instant::now() + delay).contains(&at))
            );
            assert_eq!(watch.headline().as_deref(), Some("Status unavailable"));
        }
    }
}
