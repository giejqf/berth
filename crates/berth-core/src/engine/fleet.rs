//! A fleet's state changes (ADR 0043): a managed slot's questions and review
//! findings go to its stack owner, who answers them or raises them to the
//! user with a suggestion; what the slot finishes is reported up.
//!
//! The question (or review) in the managed slot's flow is the truth; the
//! stack owner's flow has a copy, and both are written together.

use berth_protocol::{
    AnswerSlotInput, AnsweredBy, FindingAction, Fleet, FleetItem, FleetReport, FleetReportKind,
    MessageDirection, MessageStatus, NodePayload, Prompt, Routed, RoutedStatus,
};

use super::{AnswerDelivery, Effect, Engine};
use crate::error::{CoreError, Result};
use crate::fleet::{self, FleetRole, stack_owner};
use crate::ids::now_ms;
use crate::messages::{Delivery, message_turn, slot_name};
use crate::model::{Node, Slot, WorkflowState};
use crate::prompt::{answer_as_turn, review_as_turn, review_decisions};
use crate::store::Store;

/// An answer to a question, or a decision on each finding of a review
/// (`(choice, note)`, in the findings' order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskAnswer {
    Text(String),
    Findings(Vec<(FindingAction, Option<String>)>),
}

/// A stack owner's `answer_slot`, checked: what it answers, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotAnswerPlan {
    /// The managed slot's workflow, and its question or review.
    pub workflow_id: String,
    pub ask_id: String,
    pub answer: AskAnswer,
    /// What the user has to decide: the answer is a suggestion.
    pub raise: Option<String>,
}

/// What came of the user's decision on something a stack owner raised.
#[derive(Debug, Clone, PartialEq)]
pub struct Decided {
    /// They decided otherwise: the slot's agent has to hear it
    /// ([`Engine::tell_decisions`]), and the stack owner's this.
    pub report: Option<FleetReport>,
    pub effects: Vec<Effect>,
}

/// A turn to send: its text and its uuid in the transcript.
pub type Turn = (String, String);

/// The question's or review's id, and where it stands with a stack owner.
fn ask(payload: &NodePayload) -> Option<(&str, &Routed)> {
    match payload {
        NodePayload::Question(q) => q.routed.as_ref().map(|r| (q.question_id.as_str(), r)),
        NodePayload::Review(v) => v.routed.as_ref().map(|r| (v.review_id.as_str(), r)),
        _ => None,
    }
}

fn routed_mut(payload: &mut NodePayload) -> Option<&mut Routed> {
    match payload {
        NodePayload::Question(q) => q.routed.as_mut(),
        NodePayload::Review(v) => v.routed.as_mut(),
        _ => None,
    }
}

/// Unanswered, and with the stack owner.
fn is_with_owner(payload: &NodePayload) -> bool {
    ask(payload).is_some_and(|(_, r)| r.status == RoutedStatus::WithOwner)
}

fn flow_changed(fx: &mut Vec<Effect>, workflow_id: &str) {
    let changed = Effect::FlowChanged {
        workflow_id: workflow_id.to_owned(),
    };
    if !fx.contains(&changed) {
        fx.push(changed);
    }
}

impl Engine {
    /// Where a question or review that workflow `workflow_id`'s agent asks
    /// now goes first: its stack owner, or straight to the user when that one
    /// can't take it. `None` outside a fleet.
    pub(super) fn route_ask(store: &Store, workflow_id: &str) -> Result<Option<Routed>> {
        let Some(owner) = stack_owner(store, workflow_id)? else {
            return Ok(None);
        };
        let routed = |slot: &Slot, workflow_id: String, name: String| Routed {
            owner_slot_id: slot.id.clone(),
            owner_workflow_id: workflow_id,
            owner_name: name,
            status: RoutedStatus::WithOwner,
            why: None,
            decision: None,
            decided_at: None,
            untold: false,
            reminded: false,
        };
        Ok(Some(match owner {
            Ok(o) => routed(&o.slot, o.workflow.id.clone(), o.name()),
            Err(why) => {
                let slot_id = store.workflow(workflow_id)?.slot_id;
                let role = store.fleet_role(&slot_id)?;
                let Some(owner) = role.owner() else {
                    return Ok(None);
                };
                let slot = store.slot(owner)?;
                let latest = store.workflows_for_slot(owner)?.pop();
                Routed {
                    status: RoutedStatus::Returned,
                    why: Some(format!("The stack owner {why}.")),
                    ..routed(
                        &slot,
                        latest.as_ref().map(|w| w.id.clone()).unwrap_or_default(),
                        slot_name(&slot, latest.as_ref()),
                    )
                }
            }
        }))
    }

    /// Put a managed slot's question or review (`ask_id`, asked in
    /// `workflow_id`) in its stack owner's flow, and return the turn that
    /// brings it to that agent, with that workflow. `None` when it no longer
    /// waits for the stack owner. `delivery` is a Join or a Wake.
    pub fn ask_owner(
        &mut self,
        store: &Store,
        workflow_id: &str,
        ask_id: &str,
        delivery: &Delivery,
    ) -> Result<Option<(String, Turn)>> {
        let Some(node) = store
            .ask_node(workflow_id, ask_id)?
            .filter(|n| is_with_owner(&n.payload))
        else {
            return Ok(None);
        };
        let Some((_, routed)) = ask(&node.payload) else {
            return Ok(None);
        };
        let owner = routed.owner_workflow_id.clone();
        let wf = store.workflow(workflow_id)?;
        let slot = store.slot(&wf.slot_id)?;
        let name = slot_name(&slot, Some(&wf));
        let (item, turn) = match &node.payload {
            NodePayload::Question(q) => (
                FleetItem::Question(q.clone()),
                fleet::question_turn(&slot, &name, q),
            ),
            NodePayload::Review(r) => (
                FleetItem::Review(r.clone()),
                fleet::review_turn(&slot, &name, r),
            ),
            _ => return Ok(None),
        };
        let copy = NodePayload::Fleet(Fleet {
            peer_slot_id: slot.id,
            peer_workflow_id: wf.id,
            peer_name: name,
            item,
        });
        let turn = self.receive(store, &owner, Some(copy), 0, delivery, turn)?;
        Ok(turn.map(|t| (owner, t)))
    }

    /// Bring a managed slot's report to its stack owner's flow and agent.
    pub fn report_to_owner(
        &mut self,
        store: &Store,
        workflow_id: &str,
        owner_workflow_id: &str,
        report: &FleetReport,
        delivery: &Delivery,
    ) -> Result<Option<Turn>> {
        let wf = store.workflow(workflow_id)?;
        let slot = store.slot(&wf.slot_id)?;
        let name = slot_name(&slot, Some(&wf));
        let turn = fleet::report_turn(&slot, &name, report);
        let node = NodePayload::Fleet(Fleet {
            peer_slot_id: slot.id,
            peer_workflow_id: wf.id,
            peer_name: name,
            item: FleetItem::Report(report.clone()),
        });
        self.receive(store, owner_workflow_id, Some(node), 0, delivery, turn)
    }

    /// The report a managed slot's agent makes by finishing something, as an
    /// effect; nothing outside a fleet.
    pub(super) fn push_report(
        store: &Store,
        workflow_id: &str,
        kind: FleetReportKind,
        text: String,
        fx: &mut Vec<Effect>,
    ) -> Result<()> {
        if matches!(stack_owner(store, workflow_id)?, Some(Ok(_))) {
            fx.push(Effect::ReportToOwner {
                workflow_id: workflow_id.to_owned(),
                report: FleetReport { kind, text },
            });
        }
        Ok(())
    }

    /// Whether the user wrote to the agent in the workflow's open round: its
    /// answer is theirs, not its stack owner's. A decision on what the stack
    /// owner raised is no conversation: what comes of it is the fleet's.
    pub(super) fn user_in_round(store: &Store, workflow_id: &str) -> Result<bool> {
        let Some(round) = store.open_round(workflow_id)? else {
            return Ok(false);
        };
        Ok(store.nodes(workflow_id)?.iter().any(|n| {
            n.round_id.as_ref() == Some(&round.id)
                && matches!(&n.payload, NodePayload::Prompt(p) if !p.decision)
        }))
    }

    /// Write a question or review, and the copy in its stack owner's flow.
    pub(super) fn write_ask(
        store: &Store,
        node_id: &str,
        payload: &NodePayload,
        fx: &mut Vec<Effect>,
    ) -> Result<()> {
        store.update_node_payload(node_id, payload)?;
        let Some((id, routed)) = ask(payload) else {
            return Ok(());
        };
        for node in store.fleet_nodes(&routed.owner_workflow_id)? {
            let NodePayload::Fleet(mut f) = node.payload else {
                continue;
            };
            if f.ask_id() != Some(id) {
                continue;
            }
            f.item = match payload {
                NodePayload::Question(q) => FleetItem::Question(q.clone()),
                NodePayload::Review(r) => FleetItem::Review(r.clone()),
                _ => continue,
            };
            store.update_node_payload(&node.id, &NodePayload::Fleet(f))?;
            flow_changed(fx, &routed.owner_workflow_id);
        }
        Ok(())
    }

    /// Record an answer to a question, or the decisions on a review, whoever
    /// gave it, and decide how it reaches the agent.
    pub(super) fn settle_answer(
        &mut self,
        store: &Store,
        workflow_id: &str,
        ask_id: &str,
        answer: &AskAnswer,
        by: AnsweredBy,
        why: Option<&str>,
    ) -> Result<(AnswerDelivery, Vec<Effect>)> {
        let (node, mut payload) = match answer {
            AskAnswer::Text(text) => {
                let (node, mut q) = Self::open_question(store, workflow_id, ask_id)?;
                q.answer = Some(text.clone());
                q.answered_at = Some(now_ms());
                (node, NodePayload::Question(q))
            }
            AskAnswer::Findings(choices) => {
                let (node, mut r) = Self::decided_review(store, workflow_id, ask_id, choices)?;
                r.answered_at = Some(now_ms());
                (node, NodePayload::Review(r))
            }
        };
        if let Some(routed) = routed_mut(&mut payload) {
            // An answer of the user's is theirs, whoever had the question.
            if by != AnsweredBy::User || routed.status == RoutedStatus::WithOwner {
                routed.status = fleet::answered_status(by);
                routed.why = why.map(str::to_owned);
            }
        }
        let mut fx = Vec::new();
        Self::write_ask(store, &node.id, &payload, &mut fx)?;
        let delivery = if self.live(workflow_id).blocked.remove(ask_id) {
            match &payload {
                NodePayload::Review(r) => AnswerDelivery::Review {
                    review_id: ask_id.to_owned(),
                    text: review_decisions(r),
                    by,
                },
                _ => AnswerDelivery::Answer {
                    question_id: ask_id.to_owned(),
                    text: match answer {
                        AskAnswer::Text(text) => text.clone(),
                        AskAnswer::Findings(_) => String::new(),
                    },
                    by,
                },
            }
        } else {
            // The blocked tool call died with its sidecar; the answer starts a new round.
            if store.open_round(workflow_id)?.is_none() {
                let wf = store.workflow(workflow_id)?;
                store.insert_round(workflow_id, wf.section_no, now_ms())?;
            }
            let turn = match (&payload, answer) {
                (NodePayload::Question(q), AskAnswer::Text(text)) => {
                    answer_as_turn(&q.question, text, by)
                }
                (NodePayload::Review(r), _) => review_as_turn(r, by),
                _ => String::new(),
            };
            AnswerDelivery::Turn(match Self::take_untold(store, workflow_id, &mut fx)? {
                Some(told) => format!("{told}\n\n{turn}"),
                None => turn,
            })
        };
        store.set_workflow_state(workflow_id, WorkflowState::Running)?;
        Ok((delivery, fx))
    }

    /// Check a stack owner's `answer_slot` for the slot `slot` it manages.
    /// The inner error is what its agent reads.
    pub fn check_slot_answer(
        store: &Store,
        slot: &Slot,
        input: &AnswerSlotInput,
    ) -> Result<std::result::Result<SlotAnswerPlan, String>> {
        let n = slot.number;
        let Some(wf) = store.workflows_for_slot(&slot.id)?.pop() else {
            return Ok(Err(format!("Slot {n} hasn't asked anything.")));
        };
        let mut open = store.routed_asks(&wf.id, RoutedStatus::WithOwner)?;
        let Some(node) = open.pop() else {
            // The user may be answering it, or did.
            let with_user = wf.state == WorkflowState::AwaitingAnswer;
            return Ok(Err(if with_user {
                format!("The user has slot {n}'s question now; they answer it.")
            } else {
                format!(
                    "Slot {n} waits for no answer. To tell its agent something, use message_slot."
                )
            }));
        };
        let raise = input
            .raise_to_user
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_owned);
        let plan = |ask_id: &str, answer: AskAnswer| SlotAnswerPlan {
            workflow_id: wf.id.clone(),
            ask_id: ask_id.to_owned(),
            answer,
            raise: raise.clone(),
        };
        Ok(match &node.payload {
            NodePayload::Question(q) => {
                match input
                    .answer
                    .as_deref()
                    .map(str::trim)
                    .filter(|a| !a.is_empty())
                {
                    Some(text) => {
                        let text = fleet::matching_option(&q.options, text)
                            .map_or_else(|| text.to_owned(), |i| q.options[i].trim().to_owned());
                        Ok(plan(&q.question_id, AskAnswer::Text(text)))
                    }
                    None => Err(format!(
                        "Slot {n} asked a question: give `answer`, also when you raise it to the user \
                         (then it is what you suggest)."
                    )),
                }
            }
            NodePayload::Review(r) => match findings(r, input) {
                Ok(choices) => Ok(plan(&r.review_id, AskAnswer::Findings(choices))),
                Err(why) => Err(format!("Slot {n} presented review findings: {why}")),
            },
            _ => Err(format!("Slot {n} hasn't asked anything.")),
        })
    }

    /// Record a checked answer of the stack owner's, or its suggestion, and
    /// decide how it reaches the slot's agent.
    pub fn answer_slot(
        &mut self,
        store: &Store,
        plan: &SlotAnswerPlan,
    ) -> Result<(AnswerDelivery, Vec<Effect>)> {
        let open = store
            .ask_node(&plan.workflow_id, &plan.ask_id)?
            .is_some_and(|n| is_with_owner(&n.payload));
        if !open {
            return Err(CoreError::InvalidTransition(
                "it no longer waits for the stack owner".to_owned(),
            ));
        }
        let by = if plan.raise.is_some() {
            AnsweredBy::Suggestion
        } else {
            AnsweredBy::Owner
        };
        self.settle_answer(
            store,
            &plan.workflow_id,
            &plan.ask_id,
            &plan.answer,
            by,
            plan.raise.as_deref(),
        )
    }

    /// The question or review is the user's to answer after all: the stack
    /// owner can't (`why`), or they took it over.
    pub fn return_ask(
        store: &Store,
        workflow_id: &str,
        ask_id: &str,
        why: Option<&str>,
    ) -> Result<Vec<Effect>> {
        let mut fx = Vec::new();
        let Some(node) = store
            .ask_node(workflow_id, ask_id)?
            .filter(|n| is_with_owner(&n.payload))
        else {
            return Ok(fx);
        };
        let mut payload = node.payload;
        if let Some(r) = routed_mut(&mut payload) {
            r.status = RoutedStatus::Returned;
            r.why = why.map(str::to_owned);
        }
        Self::write_ask(store, &node.id, &payload, &mut fx)?;
        if matches!(payload, NodePayload::Review(_)) {
            fx.push(Effect::ShowFindings {
                workflow_id: workflow_id.to_owned(),
            });
        }
        // The rail groups the slot under Needs you now.
        fx.push(Effect::StateChanged {
            workflow_id: workflow_id.to_owned(),
            state: store.workflow(workflow_id)?.state,
        });
        flow_changed(&mut fx, workflow_id);
        Ok(fx)
    }

    /// The questions and reviews that wait for the stack owner in workflow
    /// `owner_workflow_id`: each asking workflow with its node.
    fn waiting_for(store: &Store, owner_workflow_id: &str) -> Result<Vec<(String, Node)>> {
        let slot_id = store.workflow(owner_workflow_id)?.slot_id;
        if store.fleet_role(&slot_id)? != FleetRole::Owner {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for slot in store.managed_slots(&slot_id)? {
            let Some(wf) = store.workflows_for_slot(&slot.id)?.pop() else {
                continue;
            };
            for node in store.routed_asks(&wf.id, RoutedStatus::WithOwner)? {
                if ask(&node.payload).is_some_and(|(_, r)| r.owner_workflow_id == owner_workflow_id)
                {
                    out.push((wf.id.clone(), node));
                }
            }
        }
        Ok(out)
    }

    /// The stack owner can't answer any more (`why`): what waits for it goes
    /// to the user.
    pub fn return_asks(store: &Store, owner_workflow_id: &str, why: &str) -> Result<Vec<Effect>> {
        let mut fx = Vec::new();
        for (workflow_id, node) in Self::waiting_for(store, owner_workflow_id)? {
            if let Some((id, _)) = ask(&node.payload) {
                fx.extend(Self::return_ask(store, &workflow_id, id, Some(why))?);
            }
        }
        Ok(fx)
    }

    /// The stack owner's round ended on its own; whether slots still wait
    /// for its answer ([`Self::remind_owner`] then sees to them).
    pub(super) fn left_waiting(store: &Store, owner_workflow_id: &str) -> Result<bool> {
        Ok(!Self::waiting_for(store, owner_workflow_id)?.is_empty())
    }

    /// The stack owner is idle while slots wait for its answer: remind it of
    /// each once; what it was reminded of before goes to the user. Not what
    /// hasn't reached it yet, nor while it works.
    pub fn remind_owner(
        &mut self,
        store: &Store,
        owner_workflow_id: &str,
    ) -> Result<(Option<Turn>, Vec<Effect>)> {
        let mut fx = Vec::new();
        if store.workflow(owner_workflow_id)?.state != WorkflowState::Idle {
            return Ok((None, fx));
        }
        let reached: Vec<String> = store
            .fleet_nodes(owner_workflow_id)?
            .into_iter()
            .filter_map(|n| match n.payload {
                NodePayload::Fleet(f) => f.ask_id().map(str::to_owned),
                _ => None,
            })
            .collect();
        let mut lines = Vec::new();
        for (workflow_id, node) in Self::waiting_for(store, owner_workflow_id)? {
            let mut payload = node.payload;
            let Some((id, routed)) = ask(&payload) else {
                continue;
            };
            if !reached.iter().any(|r| r == id) {
                continue;
            }
            if routed.reminded {
                let id = id.to_owned();
                fx.extend(Self::return_ask(
                    store,
                    &workflow_id,
                    &id,
                    Some("The stack owner ended its rounds without answering."),
                )?);
                continue;
            }
            let wf = store.workflow(&workflow_id)?;
            let slot = store.slot(&wf.slot_id)?;
            let what = match &payload {
                NodePayload::Question(q) => q.question.clone(),
                NodePayload::Review(r) => fleet::review_line(r),
                _ => continue,
            };
            lines.push(fleet::waiting_line(
                slot.number,
                &slot_name(&slot, Some(&wf)),
                &what,
            ));
            if let Some(r) = routed_mut(&mut payload) {
                r.reminded = true;
            }
            Self::write_ask(store, &node.id, &payload, &mut fx)?;
        }
        if lines.is_empty() {
            return Ok((None, fx));
        }
        let text = fleet::reminder_turn(&lines);
        let turn = self.receive(store, owner_workflow_id, None, 0, &Delivery::Wake, text)?;
        flow_changed(&mut fx, owner_workflow_id);
        Ok((turn, fx))
    }

    /// The slot's agent goes on without the answers it waited for (its round
    /// ended, or its workflow closed): the stack owner owes none.
    pub(super) fn withdraw_asks(
        store: &Store,
        workflow_id: &str,
        fx: &mut Vec<Effect>,
    ) -> Result<()> {
        for node in store.routed_asks(workflow_id, RoutedStatus::WithOwner)? {
            let mut payload = node.payload;
            if let Some(r) = routed_mut(&mut payload) {
                r.status = RoutedStatus::Withdrawn;
            }
            Self::write_ask(store, &node.id, &payload, fx)?;
        }
        Ok(())
    }

    /// After a rewind: asks whose other side it dropped. Those the rewound
    /// conversation asked are withdrawn; those it was to answer go to the user.
    pub(super) fn settle_rewound(
        store: &Store,
        workflow_id: &str,
        fx: &mut Vec<Effect>,
    ) -> Result<()> {
        let slot_id = store.workflow(workflow_id)?.slot_id;
        match store.fleet_role(&slot_id)? {
            FleetRole::None => {}
            FleetRole::Owner => {
                let kept: Vec<String> = store
                    .fleet_nodes(workflow_id)?
                    .into_iter()
                    .filter_map(|n| match n.payload {
                        NodePayload::Fleet(f) => f.ask_id().map(str::to_owned),
                        _ => None,
                    })
                    .collect();
                for (asker, node) in Self::waiting_for(store, workflow_id)? {
                    if let Some((id, _)) = ask(&node.payload)
                        && !kept.iter().any(|k| k == id)
                    {
                        fx.extend(Self::return_ask(
                            store,
                            &asker,
                            id,
                            Some("You rewound the stack owner to before it was asked."),
                        )?);
                    }
                }
            }
            FleetRole::Managed(owner) => {
                let Some(owner) = store.workflows_for_slot(&owner)?.pop() else {
                    return Ok(());
                };
                for node in store.fleet_nodes(&owner.id)? {
                    let NodePayload::Fleet(mut f) = node.payload else {
                        continue;
                    };
                    let open = f.peer_workflow_id == workflow_id
                        && f.routed().is_some_and(|r| {
                            matches!(r.status, RoutedStatus::WithOwner | RoutedStatus::Raised)
                        });
                    let gone = match f.ask_id() {
                        Some(id) if open => store.ask_node(workflow_id, id)?.is_none(),
                        _ => false,
                    };
                    if !gone {
                        continue;
                    }
                    match &mut f.item {
                        FleetItem::Question(q) => {
                            if let Some(r) = &mut q.routed {
                                r.status = RoutedStatus::Withdrawn;
                            }
                        }
                        FleetItem::Review(v) => {
                            if let Some(r) = &mut v.routed {
                                r.status = RoutedStatus::Withdrawn;
                            }
                        }
                        FleetItem::Report(_) => {}
                    }
                    store.update_node_payload(&node.id, &NodePayload::Fleet(f))?;
                    flow_changed(fx, &owner.id);
                }
            }
        }
        Ok(())
    }

    /// The user decides what a stack owner raised: keeps its suggestion
    /// (`None`, or the same again), or decides otherwise.
    pub fn decide_raised(
        store: &Store,
        workflow_id: &str,
        ask_id: &str,
        decision: Option<&AskAnswer>,
    ) -> Result<Decided> {
        let node = store
            .ask_node(workflow_id, ask_id)?
            .ok_or_else(|| CoreError::NotFound {
                kind: "question",
                id: ask_id.to_owned(),
            })?;
        let mut payload = node.payload;
        if !ask(&payload).is_some_and(|(_, r)| r.status == RoutedStatus::Raised) {
            return Err(CoreError::InvalidTransition(
                "there is nothing left to decide on this one".to_owned(),
            ));
        }
        // What changed, as the slot's agent reads it, and what its stack
        // owner is told.
        let (changed, told) = match (&mut payload, decision) {
            (_, None) => (None, String::new()),
            (NodePayload::Question(q), Some(AskAnswer::Text(text))) => {
                let text = text.trim();
                if text.is_empty() {
                    return Err(CoreError::InvalidTransition(
                        "say what you decide".to_owned(),
                    ));
                }
                let suggested = q.answer.clone().unwrap_or_default();
                let pick = fleet::matching_option(&q.options, text);
                let same = text == suggested.trim()
                    || (pick.is_some() && pick == fleet::matching_option(&q.options, &suggested));
                let text = pick.map_or(text, |i| q.options[i].trim()).to_owned();
                let told = fleet::changed_question_text(&q.question, &suggested, &text);
                ((!same).then_some(text), told)
            }
            (NodePayload::Review(r), Some(AskAnswer::Findings(choices))) => {
                let mut after = r.clone();
                Self::choose(&mut after, choices)?;
                let changed = fleet::changed_findings(r, &after);
                let told = fleet::changed_review_text(r, changed.as_deref().unwrap_or_default());
                *r = after;
                (changed, told)
            }
            _ => {
                return Err(CoreError::InvalidTransition(
                    "that is no answer to this".to_owned(),
                ));
            }
        };
        if let Some(r) = routed_mut(&mut payload) {
            r.status = if changed.is_some() {
                RoutedStatus::Changed
            } else {
                RoutedStatus::Kept
            };
            r.untold = changed.is_some();
            r.decision.clone_from(&changed);
            r.decided_at = Some(now_ms());
        }
        let mut effects = Vec::new();
        Self::write_ask(store, &node.id, &payload, &mut effects)?;
        flow_changed(&mut effects, workflow_id);
        let report = changed.map(|_| FleetReport {
            kind: FleetReportKind::Decision,
            text: told,
        });
        Ok(Decided { report, effects })
    }

    /// What the user decided otherwise and the slot's agent hasn't heard, as
    /// it reads it; told from here on.
    pub(super) fn take_untold(
        store: &Store,
        workflow_id: &str,
        fx: &mut Vec<Effect>,
    ) -> Result<Option<String>> {
        let mut parts = Vec::new();
        for node in store.routed_asks(workflow_id, RoutedStatus::Changed)? {
            let mut payload = node.payload;
            let Some((_, routed)) = ask(&payload) else {
                continue;
            };
            if !routed.untold {
                continue;
            }
            let decision = routed.decision.clone().unwrap_or_default();
            parts.push(match &payload {
                NodePayload::Question(q) => fleet::changed_question_turn(q, &decision),
                _ => fleet::changed_review_turn(&decision),
            });
            if let Some(r) = routed_mut(&mut payload) {
                r.untold = false;
            }
            Self::write_ask(store, &node.id, &payload, fx)?;
        }
        Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
    }

    /// Whether the user decided something otherwise that the slot's agent
    /// hasn't heard yet.
    pub fn owes_decisions(store: &Store, workflow_id: &str) -> Result<bool> {
        Ok(store
            .routed_asks(workflow_id, RoutedStatus::Changed)?
            .iter()
            .any(|n| ask(&n.payload).is_some_and(|(_, r)| r.untold)))
    }

    /// Bring the user's decisions the slot's agent hasn't heard to it, as a
    /// message of theirs. `delivery` is a Join or a Wake.
    pub fn tell_decisions(
        &mut self,
        store: &Store,
        workflow_id: &str,
        delivery: &Delivery,
    ) -> Result<(Option<Turn>, Vec<Effect>)> {
        let mut fx = Vec::new();
        let notes = Self::pending_notes(store, workflow_id)?;
        let Some(text) = Self::take_untold(store, workflow_id, &mut fx)? else {
            return Ok((None, fx));
        };
        let prompt = NodePayload::Prompt(Prompt {
            text: text.clone(),
            review_comments: vec![],
            attachments: vec![],
            decision: true,
        });
        let turn = if notes.is_empty() {
            text
        } else {
            format!("{}\n\n{text}", notes.join("\n\n"))
        };
        let turn = self.receive(store, workflow_id, Some(prompt), 0, delivery, turn)?;
        flow_changed(&mut fx, workflow_id);
        Ok((turn, fx))
    }

    /// The messages from its stack owner that a managed slot's workflow holds:
    /// they came before its agent could read them.
    pub fn held_from_owner(store: &Store, workflow_id: &str) -> Result<Vec<String>> {
        let slot_id = store.workflow(workflow_id)?.slot_id;
        let FleetRole::Managed(owner) = store.fleet_role(&slot_id)? else {
            return Ok(Vec::new());
        };
        Ok(store
            .nodes(workflow_id)?
            .into_iter()
            .filter_map(|n| match n.payload {
                NodePayload::Message(m)
                    if m.direction == MessageDirection::Received
                        && m.status == MessageStatus::Held
                        && m.peer_slot_id == owner =>
                {
                    Some(m.message_id)
                }
                _ => None,
            })
            .collect())
    }

    /// Deliver a held message of the stack owner's, without the user.
    pub fn deliver_held(
        &mut self,
        store: &Store,
        workflow_id: &str,
        message_id: &str,
        delivery: &Delivery,
    ) -> Result<Option<Turn>> {
        let status = match delivery {
            Delivery::Join => MessageStatus::Joined,
            Delivery::Wake => MessageStatus::Woke,
            Delivery::Hold(_) => return Ok(None),
        };
        let m = Self::held_message(store, workflow_id, message_id)?;
        let branch = store
            .slot(&m.peer_slot_id)
            .map(|s| s.branch)
            .unwrap_or_default();
        let turn = message_turn(&m.peer_name, &branch, &m.text, true);
        let turn = self.receive(store, workflow_id, None, 0, delivery, turn)?;
        Self::settle_message(store, message_id, status)?;
        Ok(turn)
    }
}

/// The stack owner's decision on every finding, in order: as it said, or as
/// the slot's agent suggests where it said nothing.
fn findings(
    r: &berth_protocol::Review,
    input: &AnswerSlotInput,
) -> std::result::Result<Vec<(FindingAction, Option<String>)>, String> {
    let Some(decisions) = &input.decisions else {
        return Err("give `decisions`, one per finding by its number".to_owned());
    };
    let mut out: Vec<(FindingAction, Option<String>)> = Vec::with_capacity(r.findings.len());
    if let Some(d) = decisions
        .iter()
        .find(|d| d.finding == 0 || d.finding as usize > r.findings.len())
    {
        return Err(format!(
            "there is no finding {}; they go from 1 to {}",
            d.finding,
            r.findings.len()
        ));
    }
    for (i, f) in r.findings.iter().enumerate() {
        let said = decisions.iter().rev().find(|d| d.finding as usize == i + 1);
        let (action, note) = said.map_or((f.suggested, None), |d| (d.action, d.note.clone()));
        let note = note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        if action == FindingAction::Decide && note.is_none() {
            return Err(format!(
                "finding {} (\"{}\") needs a decision: fix, dismiss, or decide with a `note` that says what to do",
                i + 1,
                f.title.trim()
            ));
        }
        out.push((action, note));
    }
    Ok(out)
}
