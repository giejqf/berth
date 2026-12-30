//! Fleets in the views (ADR 0043): what a stack owner's flow shows of the
//! slots it manages, where a managed slot's question or review stands with
//! its owner, and the band under the header that lists the fleet.

use berth_core::{FleetMember, MemberStatus, Node, WorkflowView};
use berth_protocol::{
    Finding, FindingAction, Fleet, FleetItem, FleetReport, FleetReportKind, NodePayload, Question,
    Review, Routed, RoutedStatus,
};
use gpui::{
    AnyElement, App, ClickEvent, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::tooltip::Tooltip;

use super::RepoState;
use super::answer_card::split_option;
use super::kit::{
    Btn, Tone, TypeExt as _, clock, dot, icon, kbd, link, plural, shrink, slot_number, spinner, tag,
};
use super::nodes::{CARD, RowCtx, details_link, glyph, row};
use super::review_pane::findings::level_counts;
use super::rich::{self, clamped, overflows, rich};
use crate::backend::{Command, SlotEntry};
use crate::keymap::{ShowDecisions, ShowReview};
use crate::theme::{Tokens, ty};

/// A managed slot's question or review findings, on either side of the fleet.
#[derive(Debug, Clone, Copy)]
pub enum Ask<'a> {
    Question(&'a Question),
    Review(&'a Review),
}

impl<'a> Ask<'a> {
    /// The one node `payload` holds: the managed slot's own, or its stack
    /// owner's copy.
    pub fn of(payload: &'a NodePayload) -> Option<Self> {
        match payload {
            NodePayload::Question(q) => Some(Self::Question(q)),
            NodePayload::Review(r) => Some(Self::Review(r)),
            NodePayload::Fleet(f) => match &f.item {
                FleetItem::Question(q) => Some(Self::Question(q)),
                FleetItem::Review(r) => Some(Self::Review(r)),
                FleetItem::Report(_) => None,
            },
            _ => None,
        }
    }

    pub fn id(self) -> &'a str {
        match self {
            Self::Question(q) => &q.question_id,
            Self::Review(r) => &r.review_id,
        }
    }

    pub fn routed(self) -> Option<&'a Routed> {
        match self {
            Self::Question(q) => q.routed.as_ref(),
            Self::Review(r) => r.routed.as_ref(),
        }
    }

    /// What the slot's agent went on with, in short: the option's label, or
    /// the decisions counted.
    fn answer(self) -> Option<String> {
        match self {
            Self::Question(q) => q.answer.as_deref().map(|a| split_option(a).0),
            Self::Review(r) => r.answered_at.map(|_| owner_counts(&r.findings)),
        }
    }

    fn answered_at(self) -> Option<i64> {
        match self {
            Self::Question(q) => q.answered_at,
            Self::Review(r) => r.answered_at,
        }
    }
}

/// What a stack owner decided on a review ("1 to fix · 1 answered in
/// words"): as `choice_counts`, for decisions that aren't the user's.
pub fn owner_counts(findings: &[Finding]) -> String {
    let count = |a| findings.iter().filter(|f| chosen(f) == a).count();
    [
        (count(FindingAction::Fix), "to fix"),
        (count(FindingAction::Dismiss), "dismissed"),
        (count(FindingAction::Decide), "answered in words"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect::<Vec<_>>()
    .join(" · ")
}

/// What was decided on a finding, or its agent's suggestion.
pub fn chosen(f: &Finding) -> FindingAction {
    f.choice.unwrap_or(f.suggested)
}

/// Whether the decisions on a review are its stack owner's.
pub fn owner_decided(r: &Review) -> bool {
    r.routed.as_ref().is_some_and(|r| {
        matches!(
            r.status,
            RoutedStatus::Answered | RoutedStatus::Raised | RoutedStatus::Kept
        )
    })
}

/// Something a stack owner left to the user, still undecided.
#[derive(Debug, Clone, PartialEq)]
pub struct Raised {
    /// The managed slot's workflow, and the slot.
    pub workflow_id: String,
    pub slot_id: String,
    pub slot_name: String,
    /// The question or review as the flow holds it.
    pub payload: NodePayload,
    pub at: i64,
}

/// What `view`'s flow holds for the user to decide, oldest first: a stack
/// owner's for all its slots, a managed slot's own.
pub fn raised(view: &WorkflowView) -> Vec<Raised> {
    view.nodes
        .iter()
        .filter(|n| {
            Ask::of(&n.payload)
                .and_then(Ask::routed)
                .is_some_and(|r| r.status == RoutedStatus::Raised)
        })
        .map(|n| {
            let (workflow_id, slot_id, slot_name) = match &n.payload {
                NodePayload::Fleet(f) => (
                    f.peer_workflow_id.clone(),
                    f.peer_slot_id.clone(),
                    f.peer_name.clone(),
                ),
                _ => (
                    view.workflow.id.clone(),
                    view.workflow.slot_id.clone(),
                    view.workflow.origin.title.clone(),
                ),
            };
            Raised {
                workflow_id,
                slot_id,
                slot_name,
                payload: n.payload.clone(),
                at: n.created_at,
            }
        })
        .collect()
}

/// Which flow a card is in.
#[derive(Clone, Copy)]
enum Side<'a> {
    /// The stack owner's: what the slot sent up.
    Owner(&'a Fleet),
    /// The managed slot's own.
    Slot,
}

/// Something one of a stack owner's slots sent up, in the owner's flow.
pub(super) fn fleet_row(t: &Tokens, node: &Node, f: &Fleet, ctx: &RowCtx, line: bool) -> Div {
    match &f.item {
        FleetItem::Question(q) => ask_row(t, node, Ask::Question(q), Side::Owner(f), ctx, line),
        FleetItem::Review(r) => ask_row(t, node, Ask::Review(r), Side::Owner(f), ctx, line),
        FleetItem::Report(r) => report_row(t, node, f, r, ctx, line),
    }
}

/// A managed slot's own question or review while its stack owner has it, or
/// after it was raised to the user: `None` when it stands as any slot's does.
pub(super) fn own_row(
    t: &Tokens,
    node: &Node,
    ask: Ask<'_>,
    ctx: &RowCtx,
    line: bool,
) -> Option<Div> {
    let r = ask.routed()?;
    matches!(r.status, RoutedStatus::WithOwner | RoutedStatus::Raised)
        .then(|| ask_row(t, node, ask, Side::Slot, ctx, line))
}

/// Who settled a managed slot's question or review, and when, after its
/// answer: "answered by the stack owner 12:03". `None` when it is an answer
/// like any slot's.
pub(super) fn settled_by(ask: Ask<'_>) -> Option<String> {
    let r = ask.routed()?;
    let verb = match ask {
        Ask::Question(_) => "answered",
        Ask::Review(_) => "decided",
    };
    let answered = ask.answered_at().map(clock).unwrap_or_default();
    let decided = r.decided_at.map(clock).unwrap_or_default();
    Some(match r.status {
        RoutedStatus::Answered => format!("{verb} by the stack owner {answered}"),
        RoutedStatus::Raised => format!("suggested by the stack owner {answered}"),
        RoutedStatus::Kept => format!("suggested by the stack owner, kept by you {decided}"),
        RoutedStatus::Changed => format!("decided by you {decided}"),
        _ => return None,
    })
}

/// [`settled_by`] for the Findings tab's last line.
pub fn decisions_by(r: &Review) -> Option<String> {
    let by = settled_by(Ask::Review(r))?;
    let mut chars = by.chars();
    let first = chars.next()?.to_uppercase();
    Some(first.chain(chars).collect())
}

/// "Go to slot": shows the other slot, in whichever window has it.
fn go_link(t: &Tokens, id: &str, slot_id: &str, state: &Entity<RepoState>) -> impl IntoElement {
    let (state, slot) = (state.clone(), slot_id.to_owned());
    link(
        SharedString::from(format!("go-{id}")),
        "Go to slot",
        t,
        move |_, _, cx| go_to(&state, &slot, cx),
    )
}

pub(super) fn go_to(state: &Entity<RepoState>, slot_id: &str, cx: &mut App) {
    let repo = state.read(cx).repo_id().to_owned();
    super::windows::reveal_slot(&repo, slot_id, cx);
}

/// A card's header, as a message's: "Question from [3] Backend", the time,
/// Details, and Go to slot.
fn card_header(
    t: &Tokens,
    node: &Node,
    (lead, slot_id, name, tail): (&str, &str, &str, &str),
    ctx: &RowCtx,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .flex()
                .items_baseline()
                .gap(px(5.))
                .when(!lead.is_empty(), |d| {
                    d.child(div().flex_none().text_color(t.text2).child(lead.to_owned()))
                })
                .when_some(ctx.numbers.get(slot_id), |d, &n| {
                    d.child(div().self_center().child(slot_number(t, n, 18., false)))
                })
                .child(
                    div()
                        .min_w_0()
                        .semibold()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(name.to_owned()),
                )
                .when(!tail.is_empty(), |d| {
                    d.child(div().flex_none().text_color(t.text2).child(tail.to_owned()))
                }),
        )
        .child(
            div()
                .ty(ty::META)
                .text_color(t.text3)
                .child(clock(node.created_at)),
        )
        .child(
            div()
                .ml_auto()
                .flex()
                .flex_none()
                .items_baseline()
                .gap(px(10.))
                .children(details_link(t, node, ctx))
                .when(ctx.numbers.contains_key(slot_id), |d| {
                    d.child(go_link(t, &node.id, slot_id, &ctx.state))
                }),
        )
}

/// `text` in a card, cut at `lines` until "Show more" opens it.
fn card_text(t: &Tokens, node: &Node, text: &str, lines: usize, ctx: &RowCtx) -> Div {
    let key = format!("more-{}", node.id);
    let long = overflows(&ctx.measure, text, ctx.width - CARD, lines);
    let open = ctx.more.contains(&key);
    let body = if long && !open {
        clamped(t, &ctx.measure, text, t.text, lines, ctx.width - CARD)
    } else {
        rich(t, text, t.text).into_any_element()
    };
    let flow = ctx.flow.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(body)
        .when(long, |d| {
            d.child(div().flex().child(link(
                SharedString::from(key.clone()),
                if open { "Show less" } else { "Show more" },
                t,
                move |_, _, cx| {
                    let _ = flow.update(cx, |f, cx| f.toggle(key.clone(), true, cx));
                },
            )))
        })
}

/// The card itself, with its glyph in the gutter.
fn card(t: &Tokens, mark: impl IntoElement, waits: bool, line: bool, content: Div) -> Div {
    row(
        t,
        mark,
        line,
        div().pb(px(if line { 20. } else { 12. })).child(
            content
                .flex()
                .flex_col()
                .gap(px(8.))
                .bg(t.card)
                .border_1()
                .border_color(if waits { t.attention } else { t.border })
                .rounded(px(6.))
                .px(px(14.))
                .py(px(10.)),
        ),
    )
}

/// A card's last line: what became of it, and what to do about it.
fn foot(t: &Tokens, status: impl IntoElement, actions: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .gap_y(px(6.))
        .pt(px(8.))
        .border_t_1()
        .border_color(t.border)
        .child(
            div()
                .min_w_0()
                .flex_1()
                .ty(ty::META)
                .text_color(t.text3)
                .child(status),
        )
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .ml_auto()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .children(actions),
            )
        })
}

/// "✓ Postgres · answered 12:03".
fn settled(t: &Tokens, answer: &str, who: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(icon("check-bold", 14., t.done))
        .child(
            shrink(
                div()
                    .text_color(t.text)
                    .medium()
                    .child(rich::para_plain(t, &rich::inlines(answer))),
            )
            .flex_initial(),
        )
        .child(div().flex_none().child(who.to_owned()))
}

/// What the stack owner leaves to the user, and what it suggests meanwhile.
fn raised_block(t: &Tokens, ask: Ask<'_>, why: &str) -> Div {
    let (label, note) = match ask {
        Ask::Question(q) => split_option(q.answer.as_deref().unwrap_or_default()),
        // With what it said on the findings it answered in words.
        Ask::Review(r) => {
            let said: Vec<String> = r
                .findings
                .iter()
                .filter(|f| chosen(f) == FindingAction::Decide)
                .filter_map(|f| Some(format!("{}: {}", f.title, f.note.as_deref()?.trim())))
                .collect();
            (
                owner_counts(&r.findings),
                (!said.is_empty()).then(|| said.join("\n")),
            )
        }
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(tag(t, Tone::Attention, "Your call"))
                .child(shrink(rich(t, why, t.text))),
        )
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(t.raised)
                .child(
                    div()
                        .flex_none()
                        .pt(px(2.))
                        .child(icon("lightbulb", 14., t.text2)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_x(px(6.))
                                .child(div().flex_none().text_color(t.text2).child("Suggested"))
                                .child(
                                    div()
                                        .min_w_0()
                                        .medium()
                                        .child(rich::para_plain(t, &rich::inlines(&label))),
                                ),
                        )
                        .children(note.iter().flat_map(|n| n.lines()).map(|n| {
                            div()
                                .ty(ty::META)
                                .text_color(t.text2)
                                .child(rich::para_plain(t, &rich::inlines(n)))
                        })),
                ),
        )
}

fn ask_row(t: &Tokens, node: &Node, ask: Ask<'_>, side: Side<'_>, ctx: &RowCtx, line: bool) -> Div {
    let Some(r) = ask.routed() else {
        return div();
    };
    let review = matches!(ask, Ask::Review(_));
    let (workflow_id, slot_id, name, lead) = match side {
        Side::Owner(f) => (
            f.peer_workflow_id.clone(),
            &f.peer_slot_id,
            &f.peer_name,
            if review {
                "Review findings from"
            } else {
                "Question from"
            },
        ),
        Side::Slot => (
            node.workflow_id.clone(),
            &r.owner_slot_id,
            &r.owner_name,
            if review {
                "Review findings to"
            } else {
                "Question to"
            },
        ),
    };
    let at_owner = matches!(side, Side::Owner(_));
    let raised = r.status == RoutedStatus::Raised;
    let returned = r.status == RoutedStatus::Returned && ask.answered_at().is_none();
    let body = match ask {
        Ask::Question(q) => card_text(t, node, &q.question, 8, ctx),
        Ask::Review(v) => {
            let open = {
                let id = v.review_id.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    window.dispatch_action(Box::new(ShowReview(id.clone())), cx);
                }
            };
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(px(10.))
                        .gap_y(px(4.))
                        .child(div().semibold().child(plural(
                            v.findings.len(),
                            "finding",
                            "findings",
                        )))
                        .child(level_counts(t, &v.findings))
                        // The review pane shows this workflow's own reviews.
                        .when(!at_owner, |d| {
                            d.child(link(
                                SharedString::from(format!("findings-{}", node.id)),
                                "Findings",
                                t,
                                open,
                            ))
                        }),
                )
                .children(
                    v.summary
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| card_text(t, node, s, 4, ctx)),
                )
        }
    };
    let take_over = {
        let (backend, state) = (ctx.backend.clone(), ctx.state.clone());
        let (wf, id, slot) = (
            workflow_id.clone(),
            ask.id().to_owned(),
            match side {
                Side::Owner(f) => Some(f.peer_slot_id.clone()),
                Side::Slot => None,
            },
        );
        Btn::new(SharedString::from(format!("take-over-{}", node.id)))
            .label("Answer it yourself")
            .medium()
            .on_click(move |_, _, cx| {
                backend.send(Command::TakeOverAsk {
                    workflow_id: wf.clone(),
                    ask_id: id.clone(),
                });
                // It is answered in the slot that asked.
                if let Some(slot) = &slot {
                    go_to(&state, slot, cx);
                }
            })
            .into_any_element()
    };
    let answer = ask.answer().unwrap_or_default();
    let when = |at: Option<i64>| at.map(clock).unwrap_or_default();
    let foot = match r.status {
        RoutedStatus::WithOwner => foot(
            t,
            if at_owner {
                "The slot waits for this agent’s answer."
            } else {
                "The round waits for the stack owner. What it can’t decide, it raises to you with a suggestion."
            },
            vec![take_over],
        ),
        RoutedStatus::Answered => foot(
            t,
            settled(t, &answer, &format!("answered {}", when(ask.answered_at()))),
            vec![],
        ),
        RoutedStatus::Raised => {
            let keep = {
                let backend = ctx.backend.clone();
                let (wf, id) = (workflow_id.clone(), ask.id().to_owned());
                move |_: &ClickEvent, _: &mut Window, _: &mut App| {
                    backend.send(Command::DecideRaised {
                        workflow_id: wf.clone(),
                        ask_id: id.clone(),
                        decision: None,
                    });
                }
            };
            let id = ask.id().to_owned();
            foot(
                t,
                if at_owner {
                    "Nothing waits on you: the slot went on with the suggestion."
                } else {
                    "Nothing waits on you: the agent went on with the suggestion."
                },
                vec![
                    Btn::new(SharedString::from(format!("keep-{}", node.id)))
                        .label("Keep suggestion")
                        .medium()
                        .on_click(keep)
                        .into_any_element(),
                    Btn::new(SharedString::from(format!("decide-{}", node.id)))
                        .label("Decide…")
                        .medium()
                        .primary()
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(ShowDecisions(Some(id.clone()))), cx);
                        })
                        .into_any_element(),
                ],
            )
        }
        RoutedStatus::Kept => foot(
            t,
            settled(
                t,
                &answer,
                &format!("suggestion kept by you {}", when(r.decided_at)),
            ),
            vec![],
        ),
        RoutedStatus::Changed => {
            let decided = match ask {
                Ask::Question(_) => split_option(r.decision.as_deref().unwrap_or_default()).0,
                Ask::Review(_) => answer.clone(),
            };
            let who = match ask {
                Ask::Question(_) => {
                    format!("decided by you {}, not “{answer}”", when(r.decided_at))
                }
                Ask::Review(_) => format!("decided by you {}", when(r.decided_at)),
            };
            foot(t, settled(t, &decided, &who), vec![])
        }
        RoutedStatus::Returned if returned => foot(
            t,
            div().text_color(t.attention).child(returned_text(
                r,
                "This one is yours to answer, in its slot.",
            )),
            vec![],
        ),
        RoutedStatus::Returned => foot(
            t,
            settled(
                t,
                &answer,
                &format!("answered by you {}", when(ask.answered_at())),
            ),
            vec![],
        ),
        RoutedStatus::Withdrawn => foot(t, "The slot went on without an answer.", vec![]),
    };
    let ico = match (review, raised) {
        (true, true) => "findings-bold",
        (true, false) => "findings",
        (false, true) => "question-bold",
        (false, false) => "question",
    };
    let mark = match r.status {
        RoutedStatus::Raised => glyph(t.attention, icon(ico, 14., t.on_attention)),
        RoutedStatus::WithOwner => glyph(t.accent_soft, icon(ico, 15., t.accent)),
        _ if returned => glyph(t.attention_soft, icon(ico, 15., t.attention)),
        _ => glyph(t.card, icon(ico, 15., t.text)),
    };
    card(
        t,
        mark,
        raised,
        line,
        div()
            .child(card_header(t, node, (lead, slot_id, name, ""), ctx))
            .child(body)
            .when(raised, |d| {
                d.child(raised_block(t, ask, r.why.as_deref().unwrap_or_default()))
            })
            .child(foot),
    )
}

/// "The stack owner is gone. This one is yours to answer."
pub(super) fn returned_text(r: &Routed, yours: &str) -> String {
    match r.why.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        Some(why) => format!("{}. {yours}", why.trim_end_matches('.')),
        None => yours.to_owned(),
    }
}

/// What a managed slot reported by itself: a section, a reply, its outcome,
/// or that it failed.
fn report_row(
    t: &Tokens,
    node: &Node,
    f: &Fleet,
    r: &FleetReport,
    ctx: &RowCtx,
    line: bool,
) -> Div {
    let (lead, tail, mark, lines) = match r.kind {
        FleetReportKind::Summary => (
            "",
            "finished a section",
            glyph(t.accent_soft, icon("flag", 14., t.accent)),
            8,
        ),
        FleetReportKind::Reply => (
            "Reply from",
            "",
            glyph(t.accent_soft, icon("comment", 14., t.accent)),
            8,
        ),
        FleetReportKind::Outcome => (
            "",
            "is done",
            glyph(t.done_soft, icon("circle-check", 15., t.done)),
            6,
        ),
        FleetReportKind::Failed => (
            "",
            "stopped",
            glyph(t.danger_soft, icon("alert", 14., t.danger)),
            4,
        ),
        FleetReportKind::Decision => (
            "Told of your decision for",
            "",
            glyph(t.card, icon("user", 14., t.text)),
            6,
        ),
    };
    card(
        t,
        mark,
        false,
        line,
        div()
            .child(card_header(
                t,
                node,
                (lead, &f.peer_slot_id, &f.peer_name, tail),
                ctx,
            ))
            .child(card_text(t, node, &r.text, lines, ctx)),
    )
}

// ---- the fleet, under the header ----

/// The mark of what a slot of the fleet is up to.
fn member_mark(t: &Tokens, m: &FleetMember) -> AnyElement {
    match m.status {
        MemberStatus::Starting | MemberStatus::Working => spinner(
            SharedString::from(format!("fleet-spin-{}", m.slot_id)),
            10,
            t.accent,
        ),
        MemberStatus::AskedOwner => icon("question", 12., t.accent).into_any_element(),
        MemberStatus::NeedsYou => dot(8., t.attention).into_any_element(),
        MemberStatus::Idle => dot(8., t.text3).into_any_element(),
        MemberStatus::Summarized => dot(8., t.accent).into_any_element(),
        MemberStatus::Done => icon("check-bold", 12., t.done).into_any_element(),
        MemberStatus::Failed => dot(8., t.danger).into_any_element(),
    }
}

/// How many slots the band names; more show by number alone.
const NAMED: usize = 4;

/// A slot of the fleet: its number, name and mark; a click goes to it.
fn member_chip(t: &Tokens, m: &FleetMember, named: bool, state: &Entity<RepoState>) -> AnyElement {
    let (state, slot) = (state.clone(), m.slot_id.clone());
    let tip = SharedString::from(format!(
        "Slot {} · {}\n{}",
        m.number,
        m.name,
        m.status.label()
    ));
    let hover = t.border_strong;
    div()
        .id(SharedString::from(format!("fleet-{}", m.slot_id)))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(26.))
        .pl(px(3.))
        .pr(px(8.))
        .max_w(px(200.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border)
        .bg(t.win)
        .cursor_pointer()
        .hover(move |s| s.border_color(hover))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .on_click(move |_, _, cx| go_to(&state, &slot, cx))
        .child(slot_number(t, m.number, 18., false))
        .when(named, |d| {
            d.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .ty(ty::META)
                    .text_color(t.text)
                    .child(m.name.clone()),
            )
        })
        .child(div().flex_none().child(member_mark(t, m)))
        .into_any_element()
}

/// Under a stack owner's header: the slots it manages, and what it left to
/// the user. `None` for any other slot.
pub(super) fn band(
    t: &Tokens,
    entry: &SlotEntry,
    raised: usize,
    state: &Entity<RepoState>,
) -> Option<AnyElement> {
    if !entry.fleet.role.is_owner() {
        return None;
    }
    let members = &entry.fleet.members;
    let named = members.len() <= NAMED;
    let slots = div()
        .flex()
        .flex_1()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .min_w_0()
        .children(members.iter().map(|m| member_chip(t, m, named, state)))
        .when(members.is_empty(), |d| {
            d.child(shrink(div().ty(ty::META).text_color(t.text3).child(
                "Its agent starts slots for the work as it needs them, and answers what they ask.",
            )))
        });
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .px(px(20.))
            .py(px(7.))
            .bg(t.card)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .id("fleet-label")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .ty(ty::META)
                    .tooltip(|w, cx| {
                        Tooltip::new(
                            "Stack owner: its agent starts and manages these slots, and answers what they ask first",
                        )
                        .build(w, cx)
                    })
                    .child(icon("layers", 14., t.accent))
                    .child(div().medium().child("Fleet")),
            )
            .child(slots)
            .when(raised > 0, |d| {
                let hover = t.attention;
                d.child(
                    div()
                        .id("fleet-decisions")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.attention_soft)
                        .bg(t.attention_soft)
                        .ty(ty::META)
                        .cursor_pointer()
                        .hover(move |s| s.border_color(hover))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ShowDecisions(None)), cx);
                        })
                        .child(dot(8., t.attention))
                        .child(div().medium().text_color(t.text).child(plural(
                            raised,
                            "decision for you",
                            "decisions for you",
                        )))
                        .child(kbd("A")),
                )
            })
            .into_any_element(),
    )
}

/// In a managed slot's header line: who manages it; a click goes there.
pub(super) fn managed_by(t: &Tokens, owner: &FleetMember, state: &Entity<RepoState>) -> AnyElement {
    let (state, slot) = (state.clone(), owner.slot_id.clone());
    let tip = SharedString::from(format!(
        "Managed by slot {} · {}\nIts questions and review findings go to the stack owner first",
        owner.number, owner.name
    ));
    let (text, hover) = (t.text2, t.text);
    div()
        .id("managed-by")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(20.))
        .px(px(6.))
        .rounded(px(4.))
        .bg(t.accent_soft)
        .ty(ty::META)
        .text_color(text)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .on_click(move |_, _, cx| go_to(&state, &slot, cx))
        .child(icon("layers", 12., t.accent))
        .child(format!("Managed by slot {}", owner.number))
        .into_any_element()
}
