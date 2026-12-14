//! Open a remote Git root. Its canonical SSH address is also its persistent
//! repo identity. Never resolve it against the Mac's filesystem or discover
//! slot scripts in the remote repository.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Result, bail, ensure};
use berth_gh::Gh;
use berth_slot::{SlotEnv, SlotScript, SlotType, SlotTypeSource};

use super::{Shared, slots::bundled_examples_dir};

pub(crate) fn is_ssh(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().starts_with(b"ssh://")
}

pub(super) fn slot_type() -> Result<SlotType> {
    Ok(SlotType::load(
        &bundled_examples_dir().join("ssh"),
        SlotTypeSource::Global,
    )?)
}

/// Catch a missing remote sign-in before the user's first turn. The SDK
/// otherwise reports it only in the raw transcript of a failed round.
pub(super) async fn check_auth(script: &SlotScript) -> Result<()> {
    let args = ["auth".to_owned(), "status".to_owned(), "--json".to_owned()];
    let auth = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        script.exec(None, "claude", &args, None),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Checking Claude Code on the SSH host timed out."))??;
    let status = serde_json::from_slice::<serde_json::Value>(&auth.stdout).ok();
    if status.as_ref().and_then(|s| s["loggedIn"].as_bool()) == Some(false) {
        bail!(
            "Sign in on the SSH host with ~/.berth/bin/claude auth login in the slot terminal, then send your request again."
        );
    }
    ensure!(
        auth.success(),
        "Could not check Claude Code on the SSH host. {}",
        String::from_utf8_lossy(&auth.stderr).trim()
    );
    Ok(())
}

impl Shared {
    // Use the release resources directly, even on a Mac without a local
    // Claude installation. The remote installer downloads its own runtime.
    pub(super) fn ssh_bundle(&self) -> &Path {
        self.launch
            .install
            .as_ref()
            .map_or(&self.launch.bundle_dir, |i| &i.source)
    }

    pub(super) async fn open_ssh(&self, path: &Path) -> Result<PathBuf> {
        let ty = slot_type()?;
        let mut cmd = tokio::process::Command::new(ty.script());
        cmd.arg("open")
            .env("BERTH_REPO", path)
            .env("BERTH_SIDECAR_BUNDLE", self.ssh_bundle())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let result = tokio::time::timeout(berth_slot::DEFAULT_SCRIPT_TIMEOUT, cmd.output())
            .await
            .map_err(|_| {
                anyhow::anyhow!("SSH setup timed out. Check the host's network access.")
            })??;
        if !result.status.success() {
            bail!("{}", String::from_utf8_lossy(&result.stderr).trim());
        }
        let root = String::from_utf8(result.stdout)?;
        let root = PathBuf::from(root.trim_end_matches('\n'));
        ensure!(is_ssh(&root), "Invalid remote Git root");
        Ok(root)
    }

    /// Without a slot id the helper runs queries in the original checkout.
    pub(super) async fn base_ref(&self, repo: &Path, ty: SlotType) -> Result<String> {
        if !is_ssh(repo) {
            return Ok(berth_git::default_base_ref(&berth_git::LocalGit::new(repo)).await?);
        }
        let script = SlotScript::new(
            ty,
            SlotEnv {
                repo: repo.to_owned(),
                slot_id: String::new(),
                state_dir: PathBuf::new(),
                base_ref: String::new(),
                branch: String::new(),
                sidecar_bundle: self.ssh_bundle().to_owned(),
                extra: Vec::new(),
            },
        );
        Ok(berth_git::default_base_ref(&script).await?)
    }

    pub(super) fn gh(&self, repo: &Path) -> Gh {
        if !is_ssh(repo) {
            return Gh::new(repo);
        }
        let dir = bundled_examples_dir().join("ssh");
        Gh::new(&dir)
            .with_bin(dir.join("gh.sh"))
            .with_env("BERTH_REPO", repo)
            .with_env("BERTH_SLOT_ID", "")
            .with_env("BERTH_SIDECAR_BUNDLE", self.ssh_bundle())
    }
}
