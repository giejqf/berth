//! Fleets (ADR 0043): what a managed slot's agent asks goes to its stack
//! owner's, answers and decisions come back, and what it finishes is
//! reported up. The rules are `berth_core::fleet` and the engine's.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use berth_core::fleet::{self, stack_owner};
use berth_core::messages::{self, Delivery};
use berth_core::{
    AskAnswer, Engine, FleetRole, FleetView, MessagePolicy, Slot, Store, Workflow, WorkflowState,
};
use berth_protocol::{
    Agent, AnswerSlotInput, AppToSidecar, FleetReport, FleetReportKind, RoutedStatus, SessionTurn,
    SlotAnswer, SlotMessageSent,
};

use super::{FleetChange, Shared, SlotEntry, ToastLevel, lock};

/// A stack owner's round that ended with slots waiting for it may go on by
/// itself: an ask that came as it ended opens the next one.
const REMIND_AFTER: Duration = Duration::from_secs(3);

impl Shared {
    // ---- up: asks and reports ----

    /// A managed slot's question or review goes to its stack owner's agent,
    /// or to the user when that one can't take it.
    pub(super) async fn ask_owner(self: Arc<Self>, workflow_id: String, ask_id: String) {
        let owner = stack_owner(&self.core().store, &workflow_id);
        let failed = match owner {
            Ok(Some(Ok(owner))) => {
                let sent = self
                    .bring(&owner.workflow.id, |engine, store, delivery| {
                        let turn = engine.ask_owner(store, &workflow_id, &ask_id, delivery)?;
                        Ok(turn.map(|(_, turn)| turn))
                    })
                    .await;
                match sent {
                    Ok(Ok(())) => None,
                    Ok(Err(why)) => Some(format!("The stack owner wasn't asked: {why}.")),
                    Err(e) => Some(format!("The stack owner wasn't asked: {e:#}")),
                }
            }
            Ok(Some(Err(why))) => Some(format!("The stack owner {why}.")),
            Ok(None) => Some("This slot is in no fleet any more.".to_owned()),
            Err(e) => Some(format!("The stack owner wasn't asked: {e:#}")),
        };
        if let Some(why) = failed {
            tracing::info!(workflow_id, why, "a question goes to the user");
            self.settle(&workflow_id, |store| {
                Engine::return_ask(store, &workflow_id, &ask_id, Some(&why))
            });
        }
        self.refresh(&workflow_id);
    }

    /// Tell a managed slot's stack owner what it finished. An agent that
    /// can't be reached finds it in its flow.
    pub(super) async fn report_to_owner(self: Arc<Self>, workflow_id: String, report: FleetReport) {
        let owner = match stack_owner(&self.core().store, &workflow_id) {
            Ok(Some(Ok(owner))) => owner.workflow.id,
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(error = %e, workflow_id, "no report to the stack owner");
                return;
            }
        };
        let sent = self
            .bring(&owner, |engine, store, delivery| {
                engine.report_to_owner(store, &workflow_id, &owner, &report, delivery)
            })
            .await;
        let why = match sent {
            Ok(Ok(())) => return,
            Ok(Err(why)) => why,
            Err(e) => format!("{e:#}"),
        };
        tracing::warn!(workflow_id, why, "the stack owner didn't hear a report");
        let kept = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.report_to_owner(store, &workflow_id, &owner, &report, &Delivery::Hold(why))
        };
        if let Err(e) = kept {
            tracing::warn!(error = %e, "keeping a report failed");
        }
        self.refresh(&owner);
    }

    /// A managed slot failed outside a round (its environment, its agent's
    /// start): its stack owner hears it.
    pub(super) fn report_failed(self: &Arc<Self>, workflow_id: &str, why: &str) {
        let report = FleetReport {
            kind: FleetReportKind::Failed,
            text: why.to_owned(),
        };
        tokio::spawn(self.clone().report_to_owner(workflow_id.to_owned(), report));
    }

    /// A stack owner's round ended while slots wait for its answer: once it
    /// stays idle, remind it; what it leaves again goes to the user.
    pub(super) async fn remind_owner(self: Arc<Self>, workflow_id: String) {
        tokio::time::sleep(REMIND_AFTER).await;
        let idle = |shared: &Self| {
            shared
                .core()
                .store
                .workflow(&workflow_id)
                .is_ok_and(|w| w.state == WorkflowState::Idle)
        };
        if !idle(&self) {
            return;
        }
        let session = match self.ensure_session(&workflow_id).await {
            Ok(session) => session,
            Err(e) => {
                let why = format!("The stack owner's agent could not start: {e:#}");
                self.settle(&workflow_id, |store| {
                    Engine::return_asks(store, &workflow_id, &why)
                });
                return;
            }
        };
        let reminded = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.remind_owner(store, &workflow_id)
        };
        match reminded {
            Ok((turn, fx)) => {
                if let Some((text, uuid)) = turn
                    && let Err(e) = session.send(turn_of(text, uuid))
                {
                    tracing::warn!(error = %e, "reminding a stack owner failed");
                }
                self.run_effects(&workflow_id, fx);
                self.settle_if_gone(&workflow_id, &session);
                self.refresh(&workflow_id);
            }
            Err(e) => tracing::warn!(error = %e, workflow_id, "reminding a stack owner failed"),
        }
    }

    // ---- down: answers and decisions ----

    /// The stack owner's `answer_slot`: deliver it to the slot, then answer
    /// the call.
    pub(super) async fn answer_slot(self: Arc<Self>, from: String, request: SlotAnswer) {
        let (ok, text) = match self.give_slot_answer(&from, &request.input).await {
            Ok(Ok(text)) => (true, text),
            Ok(Err(why)) => (false, why),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "a stack owner's answer failed");
                (false, format!("The slot didn't get your answer: {e:#}"))
            }
        };
        let session = lock(&self.sessions).get(&from).cloned();
        if let Some(s) = session {
            let _ = s.send(AppToSidecar::SlotMessageSent(SlotMessageSent {
                request_id: request.request_id,
                ok,
                text,
            }));
        }
    }

    /// `Ok(Err(why))` when it answers nothing, in words for the agent.
    async fn give_slot_answer(
        self: &Arc<Self>,
        from: &str,
        input: &AnswerSlotInput,
    ) -> Result<Result<String, String>> {
        let (plan, number) = {
            let core = self.core();
            let owner = core.store.workflow(from)?.slot_id;
            if !core.store.fleet_role(&owner)?.is_owner() {
                return Ok(Err("This slot is no stack owner any more.".to_owned()));
            }
            let managed = with_workflows(&core.store, core.store.managed_slots(&owner)?)?;
            if managed.is_empty() {
                return Ok(Err("You manage no other slot.".to_owned()));
            }
            let slot = match messages::find_slot(&managed, &owner, &input.slot) {
                Ok((slot, _)) => slot,
                Err(why) => return Ok(Err(why)),
            };
            match Engine::check_slot_answer(&core.store, slot, input)? {
                Ok(plan) => (plan, slot.number),
                Err(why) => return Ok(Err(why)),
            }
        };
        let session = self.ensure_session(&plan.workflow_id).await?;
        let (delivery, fx) = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.answer_slot(store, &plan)?
        };
        Self::deliver(&session, delivery)?;
        self.run_effects(&plan.workflow_id, fx);
        self.settle_if_gone(&plan.workflow_id, &session);
        self.refresh(&plan.workflow_id);
        self.catch_up_soon(&plan.workflow_id);
        Ok(Ok(fleet::answered_text(number, plan.raise.is_some())))
    }

    /// The user takes a question over from the stack owner.
    pub(super) fn take_over_ask(self: &Arc<Self>, workflow_id: &str, ask_id: &str) -> Result<()> {
        let fx = Engine::return_ask(&self.core().store, workflow_id, ask_id, None)?;
        self.run_effects(workflow_id, fx);
        Ok(())
    }

    /// The user decides what a stack owner raised: keeps its suggestion
    /// (`None`), or decides otherwise, which the slot and its owner hear.
    pub(super) async fn decide_raised(
        self: &Arc<Self>,
        workflow_id: &str,
        ask_id: &str,
        decision: Option<&AskAnswer>,
    ) -> Result<()> {
        let decided = Engine::decide_raised(&self.core().store, workflow_id, ask_id, decision)?;
        self.run_effects(workflow_id, decided.effects);
        self.refresh(workflow_id);
        let Some(report) = decided.report else {
            return Ok(());
        };
        tokio::spawn(self.clone().report_to_owner(workflow_id.to_owned(), report));
        // A slot that is done takes it up again, as it would a prompt.
        let told = match self.continue_closed(workflow_id).await {
            Ok(()) => self.tell_decisions(workflow_id).await?,
            Err(e) => Err(format!("{e:#}")),
        };
        if let Err(why) = told {
            self.toast(
                self.repo_of_workflow(workflow_id).ok(),
                ToastLevel::Info,
                format!("Its agent hears your decision with your next message to it: {why}"),
            );
        }
        Ok(())
    }

    /// Bring the user's decisions a slot's agent hasn't heard to it.
    async fn tell_decisions(
        self: &Arc<Self>,
        workflow_id: &str,
    ) -> Result<std::result::Result<(), String>> {
        let mut fx = Vec::new();
        let told = self
            .bring(workflow_id, |engine, store, delivery| {
                let (turn, effects) = engine.tell_decisions(store, workflow_id, delivery)?;
                fx = effects;
                Ok(turn)
            })
            .await;
        self.run_effects(workflow_id, fx);
        told
    }

    /// What waited for a managed slot's agent to be able to read it: its
    /// stack owner's messages, the user's decisions.
    pub(super) fn catch_up_soon(self: &Arc<Self>, workflow_id: &str) {
        let owed = {
            let core = self.core();
            let held = Engine::held_from_owner(&core.store, workflow_id).unwrap_or_default();
            let decisions = Engine::owes_decisions(&core.store, workflow_id).unwrap_or_default();
            (!held.is_empty() || decisions).then_some((held, decisions))
        };
        if let Some((held, decisions)) = owed {
            tokio::spawn(
                self.clone()
                    .catch_up(workflow_id.to_owned(), held, decisions),
            );
        }
    }

    async fn catch_up(self: Arc<Self>, workflow_id: String, held: Vec<String>, decisions: bool) {
        for message_id in held {
            let sent = self
                .bring(&workflow_id, |engine, store, delivery| {
                    engine.deliver_held(store, &workflow_id, &message_id, delivery)
                })
                .await;
            match sent {
                Ok(Ok(())) => self.refresh_message(&message_id, &workflow_id),
                Ok(Err(why)) => tracing::debug!(workflow_id, why, "a message still waits"),
                // Delivered or dismissed meanwhile.
                Err(e) => tracing::debug!(error = %format!("{e:#}"), "a held message"),
            }
        }
        if decisions && let Err(e) = self.tell_decisions(&workflow_id).await {
            tracing::warn!(error = %format!("{e:#}"), workflow_id, "telling a decision failed");
        }
    }

    // ---- delivery ----

    /// Bring something to workflow `workflow_id`'s agent: into its round, or
    /// one of its own, its session started first. `put` records it and says
    /// the turn. `Ok(Err(why))` when the agent can't take it now; `put` wasn't
    /// called then.
    async fn bring<F>(
        self: &Arc<Self>,
        workflow_id: &str,
        put: F,
    ) -> Result<std::result::Result<(), String>>
    where
        F: FnOnce(&mut Engine, &Store, &Delivery) -> berth_core::Result<Option<(String, String)>>,
    {
        let plan = |store: &Store, live: bool| -> Result<Delivery> {
            let wf = store.workflow(workflow_id)?;
            let slot = store.slot(&wf.slot_id)?;
            // Within a fleet nothing holds a message back, whatever Settings
            // says (ADR 0043).
            let policy = MessagePolicy::Always;
            Ok(messages::plan(wf.state, slot.state, 0, live, policy))
        };
        let live = lock(&self.sessions).get(workflow_id).cloned();
        let first = plan(&self.core().store, live.is_some())?;
        let session = match (first, live) {
            (Delivery::Hold(why), _) => return Ok(Err(why)),
            (Delivery::Join, Some(session)) => session,
            _ => match self.ensure_session(workflow_id).await {
                Ok(session) => session,
                Err(e) => return Ok(Err(format!("its agent could not start: {e:#}"))),
            },
        };
        let turn = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            // Things may have moved on while its agent started: two asks at
            // once are one round.
            match plan(store, true)? {
                Delivery::Hold(why) => return Ok(Err(why)),
                delivery => put(engine, store, &delivery)?,
            }
        };
        if let Some((text, uuid)) = turn {
            session.send(turn_of(text, uuid))?;
            self.settle_if_gone(workflow_id, &session);
        }
        self.refresh(workflow_id);
        Ok(Ok(()))
    }

    /// Run what `change` does to a workflow; its failure is only logged.
    fn settle(
        self: &Arc<Self>,
        workflow_id: &str,
        change: impl FnOnce(&Store) -> berth_core::Result<Vec<berth_core::Effect>>,
    ) {
        let fx = change(&self.core().store);
        match fx {
            Ok(fx) => self.run_effects(workflow_id, fx),
            Err(e) => tracing::warn!(error = %e, workflow_id, "settling a fleet's asks failed"),
        }
    }

    /// The workflow's flow, and the rail.
    fn refresh(&self, workflow_id: &str) {
        self.emit_workflow(workflow_id);
        if let Ok(repo) = self.repo_of_workflow(workflow_id) {
            self.emit_slots(&repo);
        }
    }

    // ---- roles ----

    /// The user makes a slot a stack owner, puts one in a fleet, or ends
    /// either.
    pub(super) fn change_fleet(
        self: &Arc<Self>,
        slot_id: &str,
        change: &FleetChange,
    ) -> Result<()> {
        let (slot, latest, role) = {
            let core = self.core();
            let slot = core.store.slot(slot_id)?;
            let latest = core.store.workflows_for_slot(slot_id)?.pop();
            (slot, latest, core.store.fleet_role(slot_id)?)
        };
        let mut fx = Vec::new();
        let role = match change {
            FleetChange::Own => {
                self.fleet_agent(&slot, latest.as_ref())?;
                if role.owner().is_some() {
                    return Err(anyhow!(
                        "Another slot manages this one. Take it out of that fleet first."
                    ));
                }
                FleetRole::Owner
            }
            FleetChange::Join(owner) => {
                self.fleet_agent(&slot, latest.as_ref())?;
                let core = self.core();
                if role.is_owner() {
                    return Err(anyhow!(
                        "This slot is a stack owner, and fleets don't nest. End its fleet first."
                    ));
                }
                if core.store.slot(owner)?.repo_id != slot.repo_id
                    || !core.store.fleet_role(owner)?.is_owner()
                {
                    return Err(anyhow!("That slot is no stack owner any more."));
                }
                FleetRole::Managed(owner.clone())
            }
            FleetChange::Leave => {
                if let Some(wf) = &latest {
                    let core = self.core();
                    if role.is_owner() {
                        fx = Engine::return_asks(&core.store, &wf.id, "You ended the fleet.")?;
                    } else {
                        for node in core.store.routed_asks(&wf.id, RoutedStatus::WithOwner)? {
                            let id = match &node.payload {
                                berth_protocol::NodePayload::Question(q) => &q.question_id,
                                berth_protocol::NodePayload::Review(r) => &r.review_id,
                                _ => continue,
                            };
                            let why = Some("You took the slot out of its fleet.");
                            fx.extend(Engine::return_ask(&core.store, &wf.id, id, why)?);
                        }
                    }
                }
                FleetRole::None
            }
        };
        self.core().store.set_fleet_role(slot_id, &role)?;
        if let Some(wf) = &latest {
            self.run_effects(&wf.id, fx);
        }
        self.emit_slots(&slot.repo_id);
        self.restart_for_fleet(&slot.repo_id);
        Ok(())
    }

    /// Fold these stack owners' fleets in the rail, or open them: every
    /// window of the repo shows it, and the next launch.
    pub(super) fn fold_fleets(&self, slot_ids: &[String], folded: bool) -> Result<()> {
        let Some(first) = slot_ids.first() else {
            return Ok(());
        };
        let repo_id = {
            let core = self.core();
            for id in slot_ids {
                core.store.fold_fleet(id, folded)?;
            }
            core.store.slot(first)?.repo_id
        };
        self.emit_slots(&repo_id);
        Ok(())
    }

    /// Whether the slot's agent can be in a fleet, else why not.
    fn fleet_agent(&self, slot: &Slot, latest: Option<&Workflow>) -> Result<()> {
        let repo = self.core().store.repo(&slot.repo_id)?;
        let agent = match latest {
            Some(wf) => self.agent_of(wf, slot, &repo.path)?,
            None => Agent::Claude,
        };
        if fleet::supports(agent) {
            Ok(())
        } else {
            Err(anyhow!(fleet::unsupported(agent)))
        }
    }

    /// Who is in which fleet changed: every live session of the repo told
    /// something else restarts once it is quiet, and hears it with its next
    /// turn.
    pub(super) fn restart_for_fleet(self: &Arc<Self>, repo_id: &str) {
        let live: Vec<_> = lock(&self.sessions)
            .iter()
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect();
        for (workflow_id, session) in live {
            let stale = {
                let core = self.core();
                core.store.workflow(&workflow_id).and_then(|wf| {
                    if core.store.slot(&wf.slot_id)?.repo_id != repo_id {
                        return Ok(false);
                    }
                    let agent = core.store.workflow_agent(&workflow_id)?;
                    let now = fleet::standing(&core.store, &wf.slot_id, agent)?;
                    Ok(now.differs(Some(session.told_fleet().as_str())))
                })
            };
            if stale.unwrap_or(false) {
                self.restart_when_quiet(&workflow_id);
            }
        }
    }

    /// The stack owner's agent started a slot itself, so it knows of it.
    pub(super) fn knows_its_slots(&self, workflow_id: &str) {
        let session = lock(&self.sessions).get(workflow_id).cloned();
        let Some(session) = session else { return };
        let core = self.core();
        let standing = core
            .store
            .workflow(workflow_id)
            .and_then(|wf| fleet::standing(&core.store, &wf.slot_id, Agent::Claude));
        if let Ok(standing) = standing {
            session.tell_fleet(standing.key());
        }
    }
}

fn turn_of(text: String, uuid: String) -> AppToSidecar {
    AppToSidecar::SessionTurn(SessionTurn {
        text,
        attachments: vec![],
        uuid: Some(uuid),
    })
}

/// Each slot with the workflow it shows.
pub(super) fn with_workflows(
    store: &Store,
    slots: Vec<Slot>,
) -> Result<Vec<(Slot, Option<Workflow>)>> {
    slots
        .into_iter()
        .map(|s| {
            let w = store.workflows_for_slot(&s.id)?.pop();
            Ok((s, w))
        })
        .collect()
}

/// What each of a repo's slots shows of its fleet, once all are known.
pub(super) fn fill_views(store: &Store, entries: &mut [SlotEntry]) -> Result<()> {
    let members: Vec<_> = entries
        .iter()
        .map(|e| {
            let member = berth_core::FleetMember::new(&e.slot, e.workflow.as_ref(), &e.facts);
            Ok((store.fleet_role(&e.slot.id)?, member))
        })
        .collect::<Result<_>>()?;
    for (i, entry) in entries.iter_mut().enumerate() {
        let role = members[i].0.clone();
        let id = entry.slot.id.as_str();
        entry.fleet = FleetView {
            members: members
                .iter()
                .filter(|(r, _)| r.owner() == Some(id))
                .map(|(_, m)| m.clone())
                .collect(),
            owner: role.owner().and_then(|owner| {
                let of = |(_, m): &&(FleetRole, berth_core::FleetMember)| m.slot_id == owner;
                members.iter().find(of).map(|(_, m)| m.clone())
            }),
            role,
        };
    }
    Ok(())
}
