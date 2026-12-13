//! Codex, the third agent (ADR 0038), as the app keeps it: its download,
//! whether it is signed in, the models, plan limits and account its sessions
//! report (apart from Claude Code's), and the agent New workflow starts on.
//!
//! Codex signs itself in, as Claude Code does (ADR 0030): Berth opens `codex
//! login` in Terminal and never handles a credential. Codex keeps its sign-in
//! in the user's own `~/.codex`, so a Codex the user installed and Berth's
//! share it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use berth_protocol::Agent;

use super::npm_install::Bundle;
use super::types::{AgentFix, CodexInfo, DownloadStatus, ToolState, ToolStatus, UiEvent};
use super::{Shared, lock};

/// The setting naming the agent New workflow starts on.
const DEFAULT_AGENT: &str = "default_agent";
const MODELS: &str = "codex_models";
const QUOTA: &str = "codex_quota";
const ACCOUNT: &str = "codex_account";
/// How long `codex login status` may take.
const STATUS_TIMEOUT: Duration = Duration::from_secs(8);
/// Why a Codex conversation can't start.
pub const SIGNED_OUT: &str = "Codex isn't signed in.";

impl Shared {
    /// Codex's binary: Berth's download once it is in; run from the
    /// workspace, the sidecar's own (its npm wrapper). `None` before the
    /// download.
    pub(super) fn codex_binary(&self) -> Option<PathBuf> {
        match &self.launch.codex {
            Some(install) => install.ready().then(|| install.entry()),
            None => {
                let wrapper = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../sidecar/node_modules/.bin/codex");
                wrapper.exists().then_some(wrapper)
            }
        }
    }

    /// Whether Codex is signed in: Berth's copy says, else a Codex the user
    /// installed (same `~/.codex`). Before either exists it can't tell, and
    /// blocks nothing: the first conversation downloads Codex and asks again.
    pub(super) async fn check_codex(self: &Arc<Self>) -> ToolStatus {
        let bin = self
            .codex_binary()
            .or_else(|| super::launch::which("codex"));
        let status = match bin {
            None => ToolStatus::new(
                ToolState::Missing,
                "not downloaded",
                "Downloads from npm the first time a Codex conversation starts, or when you sign in.",
            ),
            Some(bin) => {
                let status = login_status(bin).await;
                match configured_provider() {
                    // Signed out, but its config runs it on another model
                    // provider, which may need no sign-in (a local server, a
                    // gateway): the provider's errors will say if it does.
                    Some(provider) if status.state == ToolState::Warn => ToolStatus::new(
                        ToolState::Ok,
                        "configured",
                        &format!("Runs on {provider}, the model provider in Codex's config."),
                    ),
                    _ => status,
                }
            }
        };
        *lock(&self.codex_status) = status.clone();
        self.emit_codex();
        status
    }

    /// Why a Codex conversation can't start, checking again (the user may
    /// have signed in since).
    pub(super) async fn codex_unavailable(self: &Arc<Self>) -> Option<(&'static str, AgentFix)> {
        if let Some((why, AgentFix::GetNode)) = self.agents_unavailable().await {
            return Some((why, AgentFix::GetNode));
        }
        self.check_codex()
            .await
            .blocks_agents
            .map(|why| (why, AgentFix::CodexSignIn))
    }

    /// Codex's own login in Terminal (`codex login`), downloading Codex first:
    /// the user signs in with ChatGPT or an API key there. Berth sees the
    /// result when one of its windows comes back to the front.
    pub(super) async fn codex_sign_in(self: &Arc<Self>) -> Result<()> {
        self.npm_installed(Bundle::Codex).await?;
        let bin = self
            .codex_binary()
            .map_or_else(|| "codex".to_owned(), |p| super::env::shell_quote(&p));
        super::env::open_in_terminal(&format!("cd \"$HOME\" && {bin} login"))?;
        self.check_codex().await;
        Ok(())
    }

    /// The agent New workflow starts on: Codex, or else Claude Code (which
    /// Settings › Model provider may make Pi).
    pub(super) fn default_agent(&self) -> Agent {
        let set = self.core().store.setting(DEFAULT_AGENT).ok().flatten();
        if set.as_deref() == Some(Agent::Codex.as_str()) {
            Agent::Codex
        } else {
            Agent::Claude
        }
    }

    pub(super) fn set_default_agent(self: &Arc<Self>, agent: Agent) -> Result<()> {
        {
            let core = self.core();
            if agent == Agent::Codex {
                core.store
                    .set_setting(DEFAULT_AGENT, Agent::Codex.as_str())?;
            } else {
                core.store.delete_setting(DEFAULT_AGENT)?;
            }
        }
        if agent == Agent::Codex {
            self.install_soon(Bundle::Codex);
        }
        self.emit_codex();
        Ok(())
    }

    /// Codex as the windows show it.
    pub(super) fn emit_codex(&self) {
        let (models, quota, account) = {
            let core = self.core();
            let read = |key: &str| core.store.setting(key).ok().flatten();
            (
                read(MODELS).and_then(|j| serde_json::from_str(&j).ok()),
                read(QUOTA).and_then(|j| serde_json::from_str(&j).ok()),
                read(ACCOUNT).and_then(|j| serde_json::from_str(&j).ok()),
            )
        };
        let info = CodexInfo {
            download: self.download_status(Bundle::Codex),
            sign_in: lock(&self.codex_status).clone(),
            models: models.unwrap_or_default(),
            quota,
            account,
            default: self.default_agent() == Agent::Codex,
        };
        self.emit(UiEvent::Codex(Box::new(info)));
    }

    /// What a Codex session reported of its models, kept apart from Claude
    /// Code's.
    pub(super) fn remember_codex_models(&self, models: &[berth_protocol::ModelChoice]) {
        self.keep(MODELS, &models);
        self.emit_codex();
    }

    pub(super) fn remember_codex_quota(&self, report: &berth_protocol::SessionQuota) {
        let known = {
            let core = self.core();
            core.store
                .setting(QUOTA)
                .ok()
                .flatten()
                .and_then(|j| serde_json::from_str::<berth_core::Quota>(&j).ok())
        };
        let quota = berth_core::Quota::apply(known.as_ref(), report, berth_core::ids::now_ms());
        self.keep(QUOTA, &quota);
        self.emit_codex();
    }

    pub(super) fn remember_codex_account(&self, account: &berth_protocol::Account) {
        self.keep(ACCOUNT, account);
        self.emit_codex();
    }

    fn keep(&self, key: &str, value: &impl serde::Serialize) {
        if let Ok(json) = serde_json::to_string(value) {
            let _ = self.core().store.set_setting(key, &json);
        }
    }

    /// Codex downloads when it becomes the default (and at launch, if it is).
    pub(super) fn codex_wanted(&self) -> bool {
        self.default_agent() == Agent::Codex
            && !matches!(
                self.download_status(Bundle::Codex),
                DownloadStatus::Ready { .. } | DownloadStatus::Workspace
            )
    }
}

/// The model provider Codex's config names, when it isn't OpenAI's
/// (`model_provider` at the top of `$CODEX_HOME/config.toml`). Read for that
/// key alone; Codex keeps credentials elsewhere.
fn configured_provider() -> Option<String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))?;
    let config = std::fs::read_to_string(home.join("config.toml")).ok()?;
    model_provider(&config)
}

/// `model_provider = "…"` before the first table, unless it is OpenAI's.
fn model_provider(config: &str) -> Option<String> {
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            return None;
        }
        let Some(value) = line
            .strip_prefix("model_provider")
            .and_then(|rest| rest.trim_start().strip_prefix('='))
        else {
            continue;
        };
        let value = value.split('#').next().unwrap_or_default().trim();
        let name = value.trim_matches(|c| c == '"' || c == '\'');
        return (!name.is_empty() && name != "openai").then(|| name.to_owned());
    }
    None
}

/// `codex login status`: "Logged in using ChatGPT", "Logged in using an API
/// key - sk-…", "Not logged in" (exit code 1).
async fn login_status(bin: PathBuf) -> ToolStatus {
    let out = tokio::time::timeout(
        STATUS_TIMEOUT,
        tokio::process::Command::new(&bin)
            .args(["login", "status"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let out = match out {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, bin = %bin.display(), "codex login status");
            return ToolStatus::new(ToolState::Warn, "unknown", "Codex didn't run.");
        }
        Err(_) => {
            return ToolStatus::new(ToolState::Warn, "unknown", "Codex didn't answer in time.");
        }
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    signed_in(out.status.success(), &text)
}

/// What `codex login status` said, as a status.
fn signed_in(ok: bool, text: &str) -> ToolStatus {
    if ok && text.contains("Logged in") {
        let detail = if text.contains("ChatGPT") {
            "Signed in with ChatGPT."
        } else if text.contains("API key") {
            "Signed in with an API key."
        } else {
            "Signed in."
        };
        return ToolStatus {
            switchable: true,
            ..ToolStatus::new(ToolState::Ok, "signed in", detail)
        };
    }
    ToolStatus {
        blocks_agents: Some(SIGNED_OUT),
        switchable: true,
        ..ToolStatus::new(
            ToolState::Warn,
            "signed out",
            "Sign in to start Codex conversations: with ChatGPT, or an API key.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_codex_says_of_its_sign_in() {
        let chatgpt = signed_in(true, "Logged in using ChatGPT\n");
        assert_eq!(chatgpt.state, ToolState::Ok);
        assert_eq!(chatgpt.detail, "Signed in with ChatGPT.");
        assert_eq!(chatgpt.blocks_agents, None);
        let key = signed_in(true, "Logged in using an API key - sk-proj-***xyz\n");
        assert_eq!(key.detail, "Signed in with an API key.");
        let out = signed_in(false, "Not logged in\n");
        assert_eq!(out.state, ToolState::Warn);
        assert_eq!(out.blocks_agents, Some(SIGNED_OUT));
    }

    #[test]
    fn finds_a_model_provider_of_codexs_config() {
        assert_eq!(
            model_provider(
                "model = \"m\"\nmodel_provider = \"ollama\" # local\n[model_providers.ollama]\n"
            ),
            Some("ollama".to_owned())
        );
        assert_eq!(model_provider("model_provider = \"openai\"\n"), None);
        assert_eq!(
            model_provider("[profiles.x]\nmodel_provider = \"azure\"\n"),
            None
        );
        assert_eq!(model_provider("model = \"gpt\"\n"), None);
    }
}
