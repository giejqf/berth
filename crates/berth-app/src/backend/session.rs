//! One sidecar per active workflow: start/resume, pump events through the
//! engine, and execute the resulting effects.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use berth_core::{AnswerDelivery, Effect, Engine, SlotState, WorkflowState, prompt};
use berth_protocol::{
    Agent, AnsweredBy, AppToSidecar, ConnectorSkill, FindingAction, PiApi, PiModel, PiProvider,
    QuestionAnswer, ReviewAnswer, SessionResume, SessionStart, SessionTurn, TurnAttachment,
};
use berth_sidecar_client::{Sidecar, SidecarEvent};
use berth_slot::Placement;
use tokio::sync::mpsc::UnboundedReceiver;

use super::npm_install::Bundle;
use super::{AgentFix, Shared, ToastLevel, UiEvent, lock};

pub(crate) struct Session {
    sidecar: Sidecar,
    pi_relay: Option<berth_proxy::Proxy>,
    /// What its agent was told of the slot's part in a fleet when the session
    /// started ([`berth_core::Standing::key`]); the workflow keeps it once a
    /// round has brought it to the conversation.
    told_fleet: std::sync::Mutex<String>,
}

impl Session {
    pub(super) fn told_fleet(&self) -> String {
        lock(&self.told_fleet).clone()
    }

    pub(super) fn tell_fleet(&self, key: String) {
        *lock(&self.told_fleet) = key;
    }

    pub(crate) fn send(&self, msg: AppToSidecar) -> Result<()> {
        self.sidecar.send(msg).map(|_| ()).map_err(Into::into)
    }

    pub(crate) async fn shutdown(&self) {
        self.sidecar.shutdown(Duration::from_secs(3)).await;
    }
}

impl Shared {
    /// The workflow's live session, starting (or resuming) one if needed.
    pub(super) async fn ensure_session(
        self: &Arc<Self>,
        workflow_id: &str,
    ) -> Result<Arc<Session>> {
        let gate = lock(&self.session_locks)
            .entry(workflow_id.to_owned())
            .or_default()
            .clone();
        let _guard = gate.lock().await;
        if let Some(s) = lock(&self.sessions).get(workflow_id) {
            return Ok(s.clone());
        }

        let (wf, slot, repo) = {
            let core = self.core();
            let wf = core.store.workflow(workflow_id)?;
            let slot = core.store.slot(&wf.slot_id)?;
            let repo = core.store.repo(&slot.repo_id)?;
            (wf, slot, repo)
        };
        // SSH can run Pi through a session-specific relay. Claude Code
        // still signs in independently in all inside slots.
        let host = slot.placement != Placement::Inside.as_str();
        let remote = super::is_ssh(&repo.path);
        let provider = self.provider();
        let agent = self.agent_of(&wf, &slot, &repo.path)?;
        let pi = agent == Agent::Pi;
        let codex = agent == Agent::Codex;
        if codex && !host {
            return Err(anyhow!(
                "This conversation runs on Codex, which runs only for slots on this Mac. Start a new workflow here."
            ));
        }
        if pi && !host && !remote {
            return Err(anyhow!(
                "This conversation ran on Pi, which needs a host or SSH slot. Start a new workflow here."
            ));
        }
        if pi && !provider.is_openai() {
            return Err(anyhow!(
                "This conversation ran on Pi, which needs the OpenAI-compatible API. Switch Settings › Model provider back to it, or start a new workflow."
            ));
        }
        let through_proxy = host && provider.is_openai() && !pi && !codex;
        // Codex's model and effort are the slot's own for it (ADR 0038).
        let (model, effort) = if codex {
            (slot.codex_model.clone(), slot.codex_effort)
        } else {
            (
                self.session_model(&provider, slot.model.as_deref(), through_proxy || pi)?,
                slot.effort,
            )
        };
        if !wf.state.is_open() {
            return Err(anyhow!("this workflow is closed"));
        }
        // Codex first downloads, so that it can say whether it is signed in.
        if codex {
            self.npm_installed(Bundle::Codex).await?;
        }
        // Up front, not as an authentication error from the first request.
        // An `inside` slot signs its own agent in (§6.1).
        let unavailable = if !host {
            None
        } else if codex {
            self.codex_unavailable().await
        } else {
            self.agents_unavailable().await
        };
        if let Some((why, fix)) = unavailable {
            return Err(match fix {
                AgentFix::SignIn => anyhow!(
                    "{why} Sign in from Settings › Claude Code, then send your message again."
                ),
                AgentFix::GetNode => anyhow!(
                    "{why} Install Node.js 22 or newer (nodejs.org, or `brew install node`), then send your message again."
                ),
                AgentFix::SetUpProvider => anyhow!(
                    "{why} Set it up in Settings › Model provider, then send your message again."
                ),
                AgentFix::CodexSignIn => {
                    anyhow!("{why} Sign in from Settings › Codex, then send your message again.")
                }
            });
        }
        // Berth.app's first agent waits for the SDK and Claude Code to
        // download; Pi's and Codex's, for the SDK (the sidecar loads it).
        if !remote {
            self.agent_installed(host && !pi && !codex).await?;
        }
        if pi && host {
            self.npm_installed(Bundle::Pi).await?;
        }
        let checkout = slot
            .checkout_path
            .clone()
            .ok_or_else(|| anyhow!("the slot has no checkout yet"))?;
        let script = self.slot_script(&slot)?;
        let pi_relay = if remote && pi {
            let upstream = self.upstream(&provider).ok_or_else(|| anyhow!(
                "Set the API URL and select a model in Settings › Model provider to run Pi over SSH."
            ))?;
            Some(berth_proxy::Proxy::start_pi(upstream).await?)
        } else {
            None
        };
        let connectors = if remote {
            if !pi {
                super::ssh::check_auth(&script).await?;
            }
            Vec::new()
        } else {
            self.enabled_connectors()
        };

        // Install connector skills into the checkout (§8.2).
        for c in &connectors {
            match c.skill_install() {
                Ok(Some(install)) => {
                    let out = script
                        .exec(
                            Some(&checkout),
                            "/bin/sh",
                            &["-c".to_owned(), install.script.clone()],
                            Some(install.stdin),
                        )
                        .await?;
                    if !out.success() {
                        tracing::warn!(connector = %c.name, stderr = %String::from_utf8_lossy(&out.stderr), "skill install failed");
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(connector = %c.name, error = %e, "skill unreadable"),
            }
        }

        let mut env: BTreeMap<String, String> = script.env.vars().into_iter().collect();
        let mut proxy_session = None;
        if through_proxy {
            let model = model
                .as_deref()
                .ok_or_else(|| anyhow!("No model is chosen for the OpenAI-compatible API."))?;
            let (provider_env, started) = self.provider_env(&wf.id, model, slot.effort).await?;
            env.extend(provider_env);
            proxy_session = Some(started);
        }
        if host {
            let base = std::env::var("PATH").unwrap_or_default();
            env.insert(
                "PATH".into(),
                berth_connectors::path_with_connectors(&connectors, &base),
            );
            env.insert(
                "BERTH_SLOT_SCRIPT".into(),
                script.ty.script().to_string_lossy().into_owned(),
            );
        }
        let slot_exec = host.then(|| script.ty.script().to_string_lossy().into_owned());
        let reused = self.core().store.workflows_for_slot(&slot.id)?.len() > 1;
        // What Settings lets the agent do beyond its slot (ADR 0032); without
        // messages, it doesn't hear of the other slots either.
        let limits = self.agent_limits();
        // Its fleet, which it hears of whatever Settings says (ADR 0043). A
        // conversation that began in another part hears the news with its
        // next turn: Claude Code keeps its first system prompt.
        let (standing, fleet_news) = {
            let core = self.core();
            let standing = berth_core::fleet::standing(&core.store, &slot.id, agent)?;
            let told = core.store.fleet_told(&wf.id)?;
            let news = wf
                .claude_session_id
                .is_some()
                .then(|| standing.news(told.as_deref()))
                .flatten();
            (standing, news)
        };
        let other_slots = if limits.messages.allows() {
            self.other_slots(&slot, &standing)
        } else {
            Vec::new()
        };
        let system_prompt = prompt::session_context(&prompt::SessionContext {
            repo_name: &repo.name(),
            slot_name: &slot.name,
            slot_number: slot.number,
            slot_type: &slot.slot_type,
            placement: &slot.placement,
            branch: &slot.branch,
            base_ref: &slot.base_ref,
            origin: &wf.origin,
            reused,
            slot_exec: slot_exec
                .as_deref()
                .filter(|_| slot.slot_type != "worktree"),
            other_slots: &other_slots,
            fleet: &standing,
        });

        let cmd = if host {
            let mut cmd = self.launch.command()?;
            cmd.current_dir(&checkout).envs(&env);
            // Pi's key: in the sidecar's environment, which it takes out
            // before the agent runs anything; never in a message (ADR 0033).
            if pi && let Some(key) = self.provider_key() {
                cmd.env("BERTH_PI_API_KEY", key);
            }
            if through_proxy {
                for name in super::provider::DISPLACED_ENV {
                    if !env.contains_key(name) {
                        cmd.env_remove(name);
                    }
                }
            }
            cmd
        } else {
            let (program, args) = super::SidecarLaunch::inside_args(&script.env.sidecar_bundle);
            script.exec_command(None, &program, &args)
        };
        let (sidecar, events) = if let Some(relay) = &pi_relay {
            let mut cmd = cmd;
            cmd.env("BERTH_PI_RELAY_PORT", relay.port().to_string());
            Sidecar::spawn_with_bootstrap(cmd, relay.token())?
        } else {
            Sidecar::spawn(cmd)?
        };
        let session = Arc::new(Session {
            sidecar,
            pi_relay,
            told_fleet: std::sync::Mutex::new(standing.key()),
        });

        let start = SessionStart {
            workflow_id: wf.id.clone(),
            cwd: checkout,
            system_prompt,
            env: if host { env } else { BTreeMap::new() },
            allowed_tools: vec![],
            connector_skills: connectors
                .iter()
                .map(|c| ConnectorSkill {
                    name: c.name.clone(),
                    description: c.description.clone(),
                })
                .collect(),
            model,
            effort,
            // What the rail shows; Claude Code's history shows it too (ADR 0016).
            title: Some(
                slot.custom_name
                    .clone()
                    .unwrap_or_else(|| wf.origin.title.clone()),
            ),
            slot_messages: limits.messages.allows(),
            max_subagents: limits.max_subagents,
            fleet: standing.part(),
            fleet_news,
            agent,
            pi: pi.then(|| PiProvider {
                // As the proxy goes: `/v1` for a bare host, an Azure
                // resource's v1 API.
                base_url: berth_proxy::Upstream {
                    base_url: session
                        .pi_relay
                        .as_ref()
                        .map_or_else(|| provider.base_url.clone(), berth_proxy::Proxy::base_url),
                    ..berth_proxy::Upstream::default()
                }
                .endpoint(""),
                api: match provider.api {
                    berth_core::ProviderApi::Responses => PiApi::Responses,
                    berth_core::ProviderApi::ChatCompletions => PiApi::Chat,
                },
                models: provider
                    .models
                    .iter()
                    .map(|m| PiModel {
                        id: m.clone(),
                        context_window: provider.context_of(m),
                    })
                    .collect(),
            }),
        };
        let (resume_at, drops_turn) = {
            let core = self.core();
            (
                core.store.workflow_resume_at(&wf.id)?,
                core.store.workflow_resume_drops(&wf.id)?,
            )
        };
        let msg = match wf.claude_session_id.clone() {
            Some(id) => AppToSidecar::SessionResume(SessionResume {
                claude_session_id: id,
                resume_at,
                drops_turn,
                start,
            }),
            None => AppToSidecar::SessionStart(start),
        };
        if wf.claude_session_id.is_none() {
            self.core().store.set_workflow_agent(&wf.id, agent)?;
        }
        self.core().engine.session_started(&wf.id);
        session.send(msg)?;
        lock(&self.sessions).insert(wf.id.clone(), session.clone());
        if let Some(started) = proxy_session {
            lock(&self.via_proxy).insert(wf.id.clone(), started);
        }
        lock(&self.session_limits).insert(wf.id.clone(), limits);
        tokio::spawn(
            self.clone()
                .pump(wf.id.clone(), agent, remote, session.clone(), events),
        );
        Ok(session)
    }

    /// The agent a workflow's conversation runs on, or will: it keeps the one
    /// it started on; one New workflow started on Codex has it from the start
    /// (ADR 0038).
    pub(super) fn agent_of(
        &self,
        wf: &berth_core::Workflow,
        slot: &berth_core::Slot,
        repo: &std::path::Path,
    ) -> Result<Agent> {
        let stored = self.core().store.workflow_agent(&wf.id)?;
        if wf.claude_session_id.is_some() || stored == Agent::Codex {
            return Ok(stored);
        }
        let host = slot.placement != Placement::Inside.as_str();
        Ok(self.provider().new_agent(host || super::is_ssh(repo)))
    }

    /// Whether `session` is still the workflow's live session (a newer one may
    /// have replaced it, or it was retired).
    fn is_current(&self, workflow_id: &str, session: &Arc<Session>) -> bool {
        lock(&self.sessions)
            .get(workflow_id)
            .is_some_and(|s| Arc::ptr_eq(s, session))
    }

    /// The workflow is done with its sidecar (closed, or moved): stop it.
    pub(super) fn retire_session(self: &Arc<Self>, workflow_id: &str) {
        if let Some(s) = self.take_session(workflow_id) {
            tokio::spawn(async move { s.shutdown().await });
        }
    }

    /// The workflow's live session, no longer its: what waited on it goes too.
    pub(super) fn take_session(&self, workflow_id: &str) -> Option<Arc<Session>> {
        lock(&self.restart_after_round).remove(workflow_id);
        lock(&self.tasks).remove(workflow_id);
        if lock(&self.via_proxy).remove(workflow_id).is_some() {
            self.end_proxy_session(workflow_id);
        }
        lock(&self.session_limits).remove(workflow_id);
        self.keep_awake();
        let taken = lock(&self.sessions).remove(workflow_id);
        if taken.is_some() {
            self.emit(UiEvent::SlotRequestsGone {
                workflow_id: workflow_id.to_owned(),
            });
        }
        taken
    }

    pub(super) fn restart_remote_pi(self: &Arc<Self>) {
        let live: Vec<_> = lock(&self.sessions)
            .iter()
            .filter(|(_, session)| session.pi_relay.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in live {
            self.restart_when_quiet(&id);
        }
    }

    /// Claude Code signs in as another account: stop every session on this
    /// Mac, so the next prompt resumes it on the new one. One that is
    /// working, waiting on an answer or running something in the background
    /// finishes that first (ADR 0017). `inside` slots sign in by themselves.
    pub(super) fn restart_host_sessions(self: &Arc<Self>) {
        let live: Vec<String> = lock(&self.sessions).keys().cloned().collect();
        for workflow_id in live {
            let host = {
                let core = self.core();
                core.store
                    .workflow(&workflow_id)
                    .and_then(|wf| core.store.slot(&wf.slot_id))
                    .is_ok_and(|slot| slot.placement != Placement::Inside.as_str())
            };
            if host {
                self.restart_when_quiet(&workflow_id);
            }
        }
    }

    /// What Settings lets agents do beyond their slot (ADR 0032).
    pub(super) fn agent_limits(&self) -> berth_core::AgentLimits {
        let core = self.core();
        let setting = |key| core.store.setting(key).ok().flatten();
        berth_core::AgentLimits::from_settings(
            setting("slot_messages").as_deref(),
            setting("max_subagents").as_deref(),
        )
    }

    /// Settings changed what agents may do: every session that started under
    /// other limits restarts as an account switch restarts it (ADR 0017), so
    /// its agent gets the new ones; `inside` slots' too, the sidecar enforces
    /// them (ADR 0032).
    pub(super) fn restart_for_limits(self: &Arc<Self>) {
        let now = self.agent_limits();
        let stale: Vec<String> = lock(&self.session_limits)
            .iter()
            .filter(|(_, was)| was.session_differs(now))
            .map(|(id, _)| id.clone())
            .collect();
        for workflow_id in stale {
            self.restart_when_quiet(&workflow_id);
        }
    }

    /// Restart the workflow's session once it is quiet: at once if it is
    /// already, else when its round ends (ADR 0017).
    pub(super) fn restart_when_quiet(self: &Arc<Self>, workflow_id: &str) {
        lock(&self.restart_after_round).insert(workflow_id.to_owned());
        self.restart_if_due(workflow_id);
    }

    /// Restart the workflow's session if it waits for that and is quiet now:
    /// idle, nothing in the background.
    fn restart_if_due(self: &Arc<Self>, workflow_id: &str) {
        let quiet = !lock(&self.tasks).contains(workflow_id)
            && self
                .core()
                .store
                .workflow(workflow_id)
                .is_ok_and(|wf| wf.state == WorkflowState::Idle);
        if !quiet || !lock(&self.restart_after_round).remove(workflow_id) {
            return;
        }
        tracing::info!(workflow_id, "restarting the session on the new settings");
        self.retire_session(workflow_id);
        let fx = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.sidecar_exited(store, workflow_id, None)
        };
        match fx {
            Ok(fx) => self.run_effects(workflow_id, fx),
            Err(e) => tracing::error!(error = %e, "settling a restarted session failed"),
        }
        self.emit(UiEvent::Tasks {
            workflow_id: workflow_id.to_owned(),
            tasks: Vec::new(),
        });
        self.emit_workflow(workflow_id);
    }

    /// After handing `session` a turn or an answer: if it died meanwhile (its
    /// exit was already settled), settle the round just opened too, or the
    /// workflow would stay Running with no agent behind it.
    pub(super) fn settle_if_gone(self: &Arc<Self>, workflow_id: &str, session: &Arc<Session>) {
        if self.is_current(workflow_id, session) {
            return;
        }
        let fx = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.sidecar_exited(
                store,
                workflow_id,
                Some("The agent session ended before your message reached it; send it again."),
            )
        };
        match fx {
            Ok(fx) => self.run_effects(workflow_id, fx),
            Err(e) => tracing::error!(error = %e, "settling a gone session failed"),
        }
    }

    /// The repo's other slots, as the agent's context lists them (ADR 0021);
    /// those it hears of as its fleet (`standing`) are left out.
    fn other_slots(&self, slot: &berth_core::Slot, standing: &berth_core::Standing) -> Vec<String> {
        let core = self.core();
        let Ok(slots) = core.store.live_slots(&slot.repo_id) else {
            return Vec::new();
        };
        slots
            .into_iter()
            .filter(|s| s.id != slot.id && !standing.knows(&s.id))
            .filter_map(|s| {
                let wf = core.store.workflows_for_slot(&s.id).ok()?.pop()?;
                Some(berth_core::messages::slot_line(&s, Some(&wf)))
            })
            .collect()
    }

    pub(super) async fn send_prompt(
        self: &Arc<Self>,
        workflow_id: &str,
        text: &str,
        attachments: &[std::path::PathBuf],
    ) -> Result<()> {
        self.continue_closed(workflow_id).await?;
        // Refused before an agent starts for it: a prompt the workflow can't
        // take now, or a command Berth does itself (ADR 0015).
        Engine::check_prompt(&self.core().store, workflow_id)?;
        let commands = self.commands(&self.repo_of_workflow(workflow_id)?);
        if let Some(name) = berth_core::commands::slash_command(text)
            && let Some(why) = commands.blocked(name)
        {
            return Err(anyhow::anyhow!("/{name}: {why}"));
        }
        let command = commands.is_command(text);
        let session = self.ensure_session(workflow_id).await?;
        let slot = {
            let core = self.core();
            core.store
                .slot(&core.store.workflow(workflow_id)?.slot_id)?
        };
        let mut files = Vec::with_capacity(attachments.len());
        for path in attachments {
            files.push(self.attach(&slot, workflow_id, path).await?);
        }
        let images: Vec<TurnAttachment> = files
            .iter()
            .filter(|f| berth_core::files::is_inline_image(&f.mime))
            .filter_map(|f| {
                Some(TurnAttachment {
                    path: f.slot_path.clone()?,
                    mime: f.mime.clone(),
                })
            })
            .collect();
        let submission = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.submit_prompt(store, workflow_id, text, files, command)?
        };
        session.send(AppToSidecar::SessionTurn(SessionTurn {
            text: submission.turn_text,
            attachments: images,
            uuid: Some(submission.turn_uuid),
        }))?;
        self.settle_if_gone(workflow_id, &session);
        self.emit_workflow(workflow_id);
        self.emit_comments(workflow_id);
        Ok(())
    }

    /// A prompt to a closed workflow continues it in its slot: it opens
    /// again in a new section, and the agent resumes the same conversation.
    pub(super) async fn continue_closed(self: &Arc<Self>, workflow_id: &str) -> Result<()> {
        let (wf, slot) = {
            let core = self.core();
            let wf = core.store.workflow(workflow_id)?;
            let slot = core.store.slot(&wf.slot_id)?;
            (wf, slot)
        };
        if wf.state != WorkflowState::Closed {
            return Ok(());
        }
        if !matches!(slot.state, SlotState::Ready | SlotState::Running) {
            return Err(anyhow!(
                "The slot is {}, so the workflow can't go on in it.",
                slot.state.as_str()
            ));
        }
        // The session that closed it stops once that round ends; the next
        // one resumes the conversation.
        if let Some(s) = self.take_session(workflow_id) {
            s.shutdown().await;
        }
        let slot = self.refresh_branch(&slot).await?;
        let fx = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.continue_closed(store, workflow_id)?
        };
        if slot.state == SlotState::Ready {
            self.core()
                .store
                .transition_slot(&slot.id, SlotState::Running, None)?;
        }
        self.run_effects(workflow_id, fx);
        self.emit_slots(&slot.repo_id);
        Ok(())
    }

    pub(super) async fn answer(
        self: &Arc<Self>,
        workflow_id: &str,
        question_id: &str,
        text: &str,
    ) -> Result<()> {
        Engine::open_question(&self.core().store, workflow_id, question_id)?;
        let session = self.ensure_session(workflow_id).await?;
        let (delivery, fx) = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.answer(store, workflow_id, question_id, text)?
        };
        Self::deliver(&session, delivery)?;
        self.run_effects(workflow_id, fx);
        self.settle_if_gone(workflow_id, &session);
        self.emit_workflow(workflow_id);
        self.catch_up_soon(workflow_id);
        Ok(())
    }

    pub(super) async fn answer_review(
        self: &Arc<Self>,
        workflow_id: &str,
        review_id: &str,
        choices: &[(FindingAction, Option<String>)],
    ) -> Result<()> {
        Engine::decided_review(&self.core().store, workflow_id, review_id, choices)?;
        let session = self.ensure_session(workflow_id).await?;
        let (delivery, fx) = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.answer_review(store, workflow_id, review_id, choices)?
        };
        Self::deliver(&session, delivery)?;
        self.run_effects(workflow_id, fx);
        self.settle_if_gone(workflow_id, &session);
        self.emit_workflow(workflow_id);
        self.catch_up_soon(workflow_id);
        Ok(())
    }

    /// Rewind the conversation to Prompt `node_id` (ADR 0009): the live
    /// session stops, the flow drops that prompt and what followed, and the
    /// prompt goes back to the composer. A workflow closed by a dropped
    /// Outcome takes its slot again.
    pub(super) async fn rewind(self: &Arc<Self>, workflow_id: &str, node_id: &str) -> Result<()> {
        let slot = {
            let core = self.core();
            let wf = core.store.workflow(workflow_id)?;
            if wf.state.is_busy() {
                return Err(anyhow!(
                    "The agent is working; interrupt it before rewinding."
                ));
            }
            let slot = core.store.slot(&wf.slot_id)?;
            if wf.state == WorkflowState::Closed {
                let latest = core.store.workflows_for_slot(&slot.id)?.pop();
                if latest.is_none_or(|l| l.id != wf.id) {
                    return Err(anyhow!(
                        "The slot has moved on to another workflow; this one can't be reopened."
                    ));
                }
                if !matches!(
                    slot.state,
                    berth_core::SlotState::Ready | berth_core::SlotState::Running
                ) {
                    return Err(anyhow!(
                        "The slot is not ready; this workflow can't be reopened."
                    ));
                }
            }
            slot
        };
        // Its sidecar goes first, so nothing it still sends lands after the rewind.
        let session = self.take_session(workflow_id);
        if let Some(s) = session {
            s.shutdown().await;
        }
        let (rewound, fx) = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.rewind(store, workflow_id, node_id)?
        };
        if rewound.reopened && slot.state == berth_core::SlotState::Ready {
            self.core()
                .store
                .transition_slot(&slot.id, berth_core::SlotState::Running, None)?;
        }
        self.run_effects(workflow_id, fx);
        self.emit_workflow(workflow_id);
        self.emit_comments(workflow_id);
        self.emit_slots(&slot.repo_id);
        self.emit(UiEvent::Rewound {
            workflow_id: workflow_id.to_owned(),
            text: rewound.prompt.text,
            attachments: rewound
                .prompt
                .attachments
                .iter()
                .filter_map(|f| f.stored.as_deref().map(std::path::PathBuf::from))
                .collect(),
        });
        Ok(())
    }

    /// Send an answer (or review decisions) to the blocked tool call, or as a
    /// new turn when that call died with an earlier sidecar.
    pub(super) fn deliver(session: &Session, delivery: AnswerDelivery) -> Result<()> {
        // The user's answer is an answer; another's says whose it is.
        let other = |by| (by != AnsweredBy::User).then_some(by);
        match delivery {
            AnswerDelivery::Answer {
                question_id,
                text,
                by,
            } => {
                session.send(AppToSidecar::QuestionAnswer(QuestionAnswer {
                    question_id,
                    text,
                    by: other(by),
                }))?;
            }
            AnswerDelivery::Review {
                review_id,
                text,
                by,
            } => {
                session.send(AppToSidecar::ReviewAnswer(ReviewAnswer {
                    review_id,
                    text,
                    by: other(by),
                }))?;
            }
            AnswerDelivery::Turn(text) => {
                session.send(AppToSidecar::SessionTurn(SessionTurn {
                    text,
                    attachments: vec![],
                    uuid: None,
                }))?;
            }
        }
        Ok(())
    }

    /// Apply what `session`'s sidecar sends. Once the session is no longer the
    /// workflow's (rewound, reused, moved, retired), what it still sends is
    /// dropped, and its exit settles nothing: a newer session owns the workflow.
    async fn pump(
        self: Arc<Self>,
        workflow_id: String,
        agent: Agent,
        remote: bool,
        session: Arc<Session>,
        mut events: UnboundedReceiver<SidecarEvent>,
    ) {
        while let Some(event) = events.recv().await {
            match event {
                SidecarEvent::Message(msg) => {
                    if !self.is_current(&workflow_id, &session) {
                        tracing::debug!(
                            kind = msg.body.type_name(),
                            "message from a retired sidecar"
                        );
                        continue;
                    }
                    match &msg.body {
                        // A remote account never replaces the Mac's. Through
                        // the proxy these reports do not apply either (ADR 0023).
                        berth_protocol::SidecarToApp::SessionModels(_)
                        | berth_protocol::SidecarToApp::SessionQuota(_)
                        | berth_protocol::SidecarToApp::SessionAccount(_)
                            if remote || lock(&self.via_proxy).contains_key(&workflow_id) => {}
                        // Codex's are its own, kept apart from Claude Code's (ADR 0038).
                        berth_protocol::SidecarToApp::SessionModels(m) if agent == Agent::Codex => {
                            self.remember_codex_models(&m.models);
                        }
                        berth_protocol::SidecarToApp::SessionQuota(q) if agent == Agent::Codex => {
                            self.remember_codex_quota(q);
                        }
                        berth_protocol::SidecarToApp::SessionAccount(a)
                            if agent == Agent::Codex =>
                        {
                            self.remember_codex_account(&a.account);
                        }
                        berth_protocol::SidecarToApp::SessionModels(m) => {
                            self.remember_models(&m.models);
                        }
                        berth_protocol::SidecarToApp::SessionQuota(q) => self.remember_quota(q),
                        berth_protocol::SidecarToApp::SessionCommands(c) => {
                            self.remember_commands(&workflow_id, c);
                        }
                        berth_protocol::SidecarToApp::SessionSuggestion(s) => {
                            self.emit(UiEvent::Suggestion {
                                workflow_id: workflow_id.clone(),
                                text: s.text.clone(),
                            });
                        }
                        berth_protocol::SidecarToApp::SessionTasks(t) => {
                            {
                                let mut running = lock(&self.tasks);
                                if t.tasks.is_empty() {
                                    running.remove(&workflow_id);
                                } else {
                                    running.insert(workflow_id.clone());
                                }
                            }
                            self.keep_awake();
                            self.emit(UiEvent::Tasks {
                                workflow_id: workflow_id.clone(),
                                tasks: t.tasks.clone(),
                            });
                            self.restart_if_due(&workflow_id);
                        }
                        berth_protocol::SidecarToApp::SessionAccount(a) => {
                            self.remember_account(&a.account);
                        }
                        berth_protocol::SidecarToApp::TaskOutput(o) => {
                            self.emit(UiEvent::TaskOutput {
                                workflow_id: workflow_id.clone(),
                                output: o.clone(),
                            });
                        }
                        _ => {}
                    }
                    let round_ended =
                        matches!(msg.body, berth_protocol::SidecarToApp::RoundEnded(_));
                    // What the session was told of its fleet is in the
                    // conversation now; a slash command's round leaves it to
                    // the next turn (ADR 0043).
                    if let berth_protocol::SidecarToApp::RoundEnded(r) = &msg.body
                        && r.terminal_kind != berth_protocol::TerminalKind::Command
                    {
                        self.remember_told_fleet(&workflow_id, &session.told_fleet());
                    }
                    let result = {
                        let mut core = self.core();
                        let super::Core { store, engine } = &mut *core;
                        engine.apply(store, &workflow_id, &msg.body)
                    };
                    match result {
                        Ok(fx) => self.run_effects(&workflow_id, fx),
                        Err(e) => {
                            tracing::error!(error = %e, kind = msg.body.type_name(), "apply failed");
                        }
                    }
                    // A slot request is asked mid-round: once the round is
                    // over, nothing waits on its dialog.
                    if round_ended {
                        self.emit(UiEvent::SlotRequestsGone {
                            workflow_id: workflow_id.clone(),
                        });
                    }
                    // The round that recorded the Outcome is over: a closed
                    // workflow keeps no agent running.
                    let closed = round_ended
                        && self
                            .core()
                            .store
                            .workflow(&workflow_id)
                            .is_ok_and(|w| w.state == WorkflowState::Closed);
                    if closed {
                        self.retire_session(&workflow_id);
                    } else if round_ended {
                        self.restart_if_due(&workflow_id);
                        self.catch_up_soon(&workflow_id);
                    }
                }
                SidecarEvent::ProtocolError { line, error } => {
                    tracing::warn!(%error, line = %line.chars().take(200).collect::<String>(), "sidecar protocol error");
                }
                SidecarEvent::Exited { code, stderr_tail } => {
                    let current = {
                        let mut sessions = lock(&self.sessions);
                        let current = sessions
                            .get(&workflow_id)
                            .is_some_and(|s| Arc::ptr_eq(s, &session));
                        if current {
                            sessions.remove(&workflow_id);
                        }
                        current
                    };
                    if current {
                        lock(&self.restart_after_round).remove(&workflow_id);
                        lock(&self.tasks).remove(&workflow_id);
                        self.keep_awake();
                        self.emit(UiEvent::SlotRequestsGone {
                            workflow_id: workflow_id.clone(),
                        });
                    }
                    if !current {
                        break;
                    }
                    // Its tasks die with the session.
                    self.emit(UiEvent::Tasks {
                        workflow_id: workflow_id.clone(),
                        tasks: Vec::new(),
                    });
                    let error = (code != Some(0)).then(|| {
                        let tail: String = stderr_tail
                            .lines()
                            .rev()
                            .take(5)
                            .collect::<Vec<_>>()
                            .join(" | ");
                        format!(
                            "Agent session exited ({}). {tail}",
                            code.map_or("signal".into(), |c| c.to_string())
                        )
                    });
                    let fx = {
                        let mut core = self.core();
                        let super::Core { store, engine } = &mut *core;
                        engine.sidecar_exited(store, &workflow_id, error.as_deref())
                    };
                    match fx {
                        Ok(fx) => self.run_effects(&workflow_id, fx),
                        Err(e) => tracing::error!(error = %e, "sidecar exit bookkeeping failed"),
                    }
                    self.emit(UiEvent::Activity {
                        workflow_id: workflow_id.clone(),
                        activity: None,
                    });
                    self.emit_workflow(&workflow_id);
                    break;
                }
            }
        }
    }

    pub(super) fn run_effects(self: &Arc<Self>, workflow_id: &str, fx: Vec<Effect>) {
        // Flows to show again: a fleet's effects reach its other slots' too.
        let mut flows: Vec<String> = Vec::new();
        let mut changed = |id: String| {
            if !flows.contains(&id) {
                flows.push(id);
            }
        };
        let mut refresh_slots = false;
        for effect in fx {
            match effect {
                Effect::Snapshot {
                    workflow_id,
                    section_no,
                    kind,
                } => {
                    tokio::spawn(self.clone().take_snapshot(workflow_id, section_no, kind));
                }
                Effect::BranchSnapshot {
                    workflow_id,
                    branch_id,
                    at_collect,
                } => {
                    tokio::spawn(self.clone().take_branch_snapshot(
                        workflow_id,
                        branch_id,
                        at_collect,
                    ));
                }
                Effect::OpenReview { workflow_id } => {
                    self.emit(UiEvent::OpenReview { workflow_id });
                }
                Effect::ShowFindings { workflow_id } => {
                    self.emit(UiEvent::ShowFindings { workflow_id });
                }
                Effect::FetchArtifact {
                    workflow_id,
                    node_id,
                    slot_path,
                    size_bytes,
                } => {
                    tokio::spawn(self.clone().fetch_artifact(
                        workflow_id,
                        node_id,
                        slot_path,
                        size_bytes,
                    ));
                }
                Effect::LinkOutcome {
                    workflow_id,
                    outcome,
                } => {
                    tokio::spawn(self.clone().link_outcome(workflow_id, outcome));
                }
                Effect::RouteSlotMessage {
                    workflow_id,
                    request,
                } => {
                    tokio::spawn(self.clone().route_slot_message(workflow_id, request));
                }
                Effect::ConfirmSlotRequest {
                    workflow_id,
                    request,
                } => {
                    // A stack owner starts its slots without asking (ADR 0043).
                    if self.is_stack_owner(&workflow_id) {
                        tokio::spawn(self.clone().start_managed(workflow_id, request));
                    } else if let Ok(repo_id) = self.repo_of_workflow(&workflow_id) {
                        self.emit(UiEvent::SlotRequest {
                            repo_id,
                            workflow_id,
                            request,
                        });
                    }
                }
                Effect::AskOwner {
                    workflow_id,
                    ask_id,
                } => {
                    tokio::spawn(self.clone().ask_owner(workflow_id, ask_id));
                }
                Effect::AnswerSlot {
                    workflow_id,
                    request,
                } => {
                    tokio::spawn(self.clone().answer_slot(workflow_id, request));
                }
                Effect::ReportToOwner {
                    workflow_id,
                    report,
                } => {
                    tokio::spawn(self.clone().report_to_owner(workflow_id, report));
                }
                Effect::OwnerLeftWaiting { workflow_id } => {
                    tokio::spawn(self.clone().remind_owner(workflow_id));
                }
                Effect::Error { message, fatal, .. } => {
                    let repo = self.repo_of_workflow(workflow_id).ok();
                    let level = if fatal {
                        ToastLevel::Error
                    } else {
                        ToastLevel::Info
                    };
                    self.toast(repo, level, message);
                }
                Effect::FlowChanged { workflow_id: id } => {
                    // Another slot's flow: a question asked or settled there.
                    refresh_slots |= id != workflow_id;
                    changed(id);
                }
                Effect::Cost { workflow_id, .. } => {
                    changed(workflow_id);
                    refresh_slots = true;
                }
                Effect::StateChanged { workflow_id, state } => {
                    changed(workflow_id.clone());
                    refresh_slots = true;
                    if state != WorkflowState::Running {
                        self.emit(UiEvent::Activity {
                            workflow_id: workflow_id.clone(),
                            activity: None,
                        });
                    }
                    if state == WorkflowState::Closed {
                        self.release_slot(&workflow_id);
                    }
                }
                Effect::Activity {
                    workflow_id,
                    activity,
                } => {
                    self.emit(UiEvent::Activity {
                        workflow_id,
                        activity,
                    });
                }
            }
        }
        for id in &flows {
            self.emit_workflow(id);
        }
        if refresh_slots && let Ok(repo) = self.repo_of_workflow(workflow_id) {
            self.emit_slots(&repo);
        }
    }

    fn is_stack_owner(&self, workflow_id: &str) -> bool {
        let core = self.core();
        core.store
            .workflow(workflow_id)
            .and_then(|wf| core.store.fleet_role(&wf.slot_id))
            .is_ok_and(|role| role.is_owner())
    }

    fn remember_told_fleet(&self, workflow_id: &str, told: &str) {
        let core = self.core();
        let known = core.store.fleet_told(workflow_id).ok().flatten();
        // Most slots are never in a fleet: nothing to keep.
        if known.as_deref().unwrap_or("none") != told
            && let Err(e) = core.store.set_fleet_told(workflow_id, told)
        {
            tracing::warn!(error = %e, workflow_id, "keeping what an agent was told failed");
        }
    }

    /// Save a slot's model and effort; its live session, if any, switches from
    /// the agent's next request on (mid-round too).
    pub(super) async fn set_slot_agent(
        self: &Arc<Self>,
        slot_id: &str,
        agent: Agent,
        model: Option<String>,
        effort: Option<berth_protocol::Effort>,
    ) -> Result<()> {
        let model = model.filter(|m| !m.trim().is_empty());
        // The slot's conversation goes on with the agent picked (ADR 0039).
        let latest = self.core().store.workflows_for_slot(slot_id)?.pop();
        if let Some(wf) = latest {
            self.hand_over(&wf.id, agent).await?;
        }
        if agent == Agent::Codex {
            return self.set_slot_codex(slot_id, model, effort);
        }
        let (slot, live) = {
            let core = self.core();
            let slot = core
                .store
                .set_slot_agent(slot_id, model.as_deref(), effort)?;
            let live = core.store.active_workflow(slot_id)?.map(|w| w.id);
            (slot, live)
        };
        let session = live.and_then(|wf| {
            let started = lock(&self.via_proxy).get(&wf).cloned();
            lock(&self.sessions)
                .get(&wf)
                .cloned()
                .map(|s| (wf, s, started))
        });
        if let Some((wf, session, started)) = session {
            let provider = self.provider();
            // Pi speaks the provider's API directly or over SSH (ADR 0041):
            // its model is the provider's, as at its start.
            let pi = self.core().store.workflow_agent(&wf).ok() == Some(Agent::Pi);
            let model = self.session_model(&provider, model.as_deref(), started.is_some() || pi)?;
            if let Some(started) = started {
                // Through the proxy, the effort is the provider's reasoning
                // effort (ADR 0037); a model with another window restarts
                // the session on it once it is quiet (Claude Code compacts
                // by the window it started with).
                self.set_proxy_effort(&wf, effort);
                if let Some(m) = &model {
                    let window = provider.context_of(m);
                    if window == started.window {
                        if let Some(s) = lock(&self.via_proxy).get_mut(&wf) {
                            s.model = m.clone();
                        }
                    } else {
                        self.restart_when_quiet(&wf);
                    }
                }
            }
            session.send(AppToSidecar::SessionConfigure(
                berth_protocol::SessionConfigure { model, effort },
            ))?;
        }
        self.emit_slots(&slot.repo_id);
        Ok(())
    }

    /// Hand the workflow's conversation to `picked` (ADR 0039) when it runs
    /// on the other one: its session stops, and the next prompt starts the
    /// new agent afresh, told the flow so far. Claude Code is what the model
    /// provider makes of it here (Pi). Codex runs only in slots on this Mac.
    pub(super) async fn hand_over(
        self: &Arc<Self>,
        workflow_id: &str,
        picked: Agent,
    ) -> Result<()> {
        let (wf, slot, from) = {
            let core = self.core();
            let wf = core.store.workflow(workflow_id)?;
            let slot = core.store.slot(&wf.slot_id)?;
            let from = core.store.workflow_agent(workflow_id)?;
            (wf, slot, from)
        };
        if (from == Agent::Codex) == (picked == Agent::Codex) {
            return Ok(());
        }
        let host = slot.placement != Placement::Inside.as_str();
        if picked == Agent::Codex && !host {
            return Err(anyhow!("Codex runs only in slots on this Mac."));
        }
        if picked == Agent::Codex
            && self.core().store.fleet_role(&slot.id)? != berth_core::FleetRole::None
        {
            return Err(anyhow!(
                "This slot is part of a fleet, and fleets run on Claude Code for now. Take it out of the fleet first."
            ));
        }
        if wf.state.is_busy() {
            return Err(anyhow!(
                "The agent is working; interrupt it before handing the conversation over."
            ));
        }
        if wf.state == WorkflowState::AwaitingAnswer {
            return Err(anyhow!(
                "The agent waits on your answer; answer it before handing the conversation over."
            ));
        }
        let to = if picked == Agent::Codex {
            Agent::Codex
        } else {
            self.provider().new_agent(host)
        };
        // Its sidecar goes first, so nothing it still sends lands after.
        if let Some(s) = self.take_session(workflow_id) {
            s.shutdown().await;
        }
        let fx = {
            let mut core = self.core();
            let super::Core { store, engine } = &mut *core;
            engine.hand_over(store, workflow_id, to)?
        };
        self.run_effects(workflow_id, fx);
        if to == Agent::Codex {
            self.install_soon(Bundle::Codex);
        }
        self.emit_workflow(workflow_id);
        Ok(())
    }

    /// A slot's Codex model and effort (ADR 0038); its live Codex session
    /// takes them from its next turn.
    fn set_slot_codex(
        self: &Arc<Self>,
        slot_id: &str,
        model: Option<String>,
        effort: Option<berth_protocol::Effort>,
    ) -> Result<()> {
        let (slot, live) = {
            let core = self.core();
            let slot = core
                .store
                .set_slot_codex(slot_id, model.as_deref(), effort)?;
            let live = core
                .store
                .active_workflow(slot_id)?
                .map(|w| w.id)
                .filter(|wf| core.store.workflow_agent(wf).ok() == Some(Agent::Codex));
            (slot, live)
        };
        if let Some(session) = live.and_then(|wf| lock(&self.sessions).get(&wf).cloned()) {
            session.send(AppToSidecar::SessionConfigure(
                berth_protocol::SessionConfigure { model, effort },
            ))?;
        }
        self.emit_slots(&slot.repo_id);
        Ok(())
    }

    /// The model a slot's session runs on. Through the proxy: the slot's
    /// own when the provider offers it, else the provider's default. On
    /// Claude Code's account: the slot's own unless it was chosen for the
    /// provider, else the app's setting (ADR 0007, ADR 0023).
    fn session_model(
        &self,
        provider: &berth_core::Provider,
        slot_model: Option<&str>,
        through_proxy: bool,
    ) -> Result<Option<String>> {
        if through_proxy {
            return Ok(provider.agent_model(slot_model));
        }
        match provider.slot_model_on(slot_model, false) {
            Some(m) => Ok(Some(m.to_owned())),
            None => Ok(self
                .core()
                .store
                .setting("model")?
                .filter(|m| !m.trim().is_empty())),
        }
    }

    /// Keep the models the SDK offers (they outlive the session) and show them.
    fn remember_models(&self, models: &[berth_protocol::ModelChoice]) {
        if let Ok(json) = serde_json::to_string(models) {
            let _ = self.core().store.set_setting("models", &json);
        }
        self.emit(UiEvent::Models(models.to_vec()));
    }

    /// The app's settings (the default model, the theme), for the windows.
    pub(super) fn emit_settings(&self) -> Result<()> {
        let provider = self.provider();
        let limits = self.agent_limits();
        let (model, theme, review_width, keep_awake) = {
            let core = self.core();
            (
                // The default model of the provider agents run on.
                if provider.is_openai() {
                    provider.default_model().unwrap_or_default().to_owned()
                } else {
                    core.store.setting("model")?.unwrap_or_default()
                },
                core.store.setting("theme")?.unwrap_or_default(),
                core.store
                    .setting("review_width")?
                    .and_then(|w| w.parse::<f32>().ok()),
                core.store.setting("keep_awake")?.as_deref() != Some("off"),
            )
        };
        self.emit(UiEvent::Settings {
            model,
            theme,
            review_width,
            keep_awake,
            limits,
        });
        Ok(())
    }

    /// Fold a session's report into the plan's limits, keep them for the
    /// next launch, and show them in every window. They are the account's,
    /// whichever session reported them.
    fn remember_quota(&self, report: &berth_protocol::SessionQuota) {
        let quota = {
            let core = self.core();
            let known = saved_quota(&core.store);
            let quota = berth_core::Quota::apply(known.as_ref(), report, berth_core::ids::now_ms());
            if let Ok(json) = serde_json::to_string(&quota) {
                let _ = core.store.set_setting("quota", &json);
            }
            quota
        };
        self.emit(UiEvent::Quota(Some(quota)));
    }

    /// Keep the commands a session offers, per repo: the last session to
    /// report decides (an `inside` slot's may differ from a host one's; the
    /// backend still checks each send), and show them to the repo's windows.
    fn remember_commands(&self, workflow_id: &str, report: &berth_protocol::SessionCommands) {
        let Ok(repo_id) = self.repo_of_workflow(workflow_id) else {
            return;
        };
        let commands = berth_core::commands::Commands {
            commands: report.commands.clone(),
            terminal: report.terminal.clone(),
        };
        if let Ok(json) = serde_json::to_string(&commands) {
            let _ = self
                .core()
                .store
                .set_setting(&format!("commands:{repo_id}"), &json);
        }
        self.emit(UiEvent::Commands { repo_id, commands });
    }

    /// Keep who Claude Code works as, for the rail's footer after a restart.
    fn remember_account(&self, account: &berth_protocol::Account) {
        if let Ok(json) = serde_json::to_string(account) {
            let _ = self.core().store.set_setting("account", &json);
        }
        self.emit(UiEvent::Account(Some(account.clone())));
    }

    /// The account as last reported, before a session of this run reports.
    pub(super) fn emit_account(&self) {
        if self.provider().is_openai() {
            self.emit(UiEvent::Account(None));
            return;
        }
        let saved = self.core().store.setting("account").ok().flatten();
        if let Some(account) =
            saved.and_then(|json| serde_json::from_str::<berth_protocol::Account>(&json).ok())
        {
            self.emit(UiEvent::Account(Some(account)));
        }
    }

    /// The repo's commands as a session last reported them.
    pub(super) fn commands(&self, repo_id: &str) -> berth_core::commands::Commands {
        self.core()
            .store
            .setting(&format!("commands:{repo_id}"))
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// The plan's limits as last known, before a session of this run reports.
    pub(super) fn emit_quota(&self) {
        // Claude Code's plan limits don't apply to another provider's models.
        if self.provider().is_openai() {
            self.emit(UiEvent::Quota(None));
            return;
        }
        let saved = saved_quota(&self.core().store);
        if let Some(quota) = saved {
            self.emit(UiEvent::Quota(Some(quota)));
        }
    }

    /// The models from the last session, before any session of this run reports them.
    pub(super) fn emit_models(&self) {
        let saved = self.core().store.setting("models").ok().flatten();
        if let Some(models) = saved
            .and_then(|json| serde_json::from_str::<Vec<berth_protocol::ModelChoice>>(&json).ok())
        {
            self.emit(UiEvent::Models(models));
        }
    }

    /// A closed workflow frees its slot: `Running -> Ready` (§6.3).
    fn release_slot(&self, workflow_id: &str) {
        let core = self.core();
        if let Ok(wf) = core.store.workflow(workflow_id)
            && let Ok(slot) = core.store.slot(&wf.slot_id)
            && slot.state == berth_core::SlotState::Running
        {
            let _ = core
                .store
                .transition_slot(&slot.id, berth_core::SlotState::Ready, None);
        }
    }
}

fn saved_quota(store: &berth_core::Store) -> Option<berth_core::Quota> {
    let json = store.setting("quota").ok().flatten()?;
    serde_json::from_str(&json).ok()
}
