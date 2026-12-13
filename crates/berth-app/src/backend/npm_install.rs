//! Agents downloaded on first use from npm: Pi (ADR 0033) and Codex (ADR
//! 0038). A manifest beside the sidecar (`pi.json`, `codex.json`;
//! `sidecar/build.mjs` writes them from the lockfiles) lists every package the
//! agent installs: where it goes, its tarball, its SHA-512, and the CPU it is
//! built for if only one. The app downloads them a few at a time, checks
//! each, unpacks them parents first into a folder of their own, and moves it
//! into place once every one is in. No install script runs.
//!
//! ```text
//! pi/<version>/                  BERTH_PI_DIR
//!   node_modules/…               as npm would lay them out
//!   .berth-installed             complete: the packages' digest
//! pi-agent/sessions/             Pi's conversations (BERTH_PI_AGENT_DIR)
//! codex/<version>/
//!   node_modules/@openai/codex/vendor/<target>/bin/codex   BERTH_CODEX_PATH
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use futures::StreamExt as _;
use serde::Deserialize;
use sha2::{Digest as _, Sha512};

use super::agent_sdk::{download_checked, npm_client, untar};
use super::types::DownloadStatus;
use super::{Shared, lock};

/// In the install: written last, the packages' digest.
const COMPLETE: &str = ".berth-installed";
/// In an unpacked package: the SHA-512 of the tarball it came from.
const MARKER: &str = ".berth-sha512";
/// Downloads at once.
const PARALLEL: usize = 8;

/// An agent Berth downloads from npm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bundle {
    Pi,
    Codex,
}

impl Bundle {
    /// As the user reads it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Codex => "Codex",
        }
    }

    /// Beside `sidecar.mjs`: what to install.
    fn manifest(self) -> &'static str {
        match self {
            Self::Pi => "pi.json",
            Self::Codex => "codex.json",
        }
    }

    /// In Application Support: where its versions go.
    pub fn folder(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Codex => "codex",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Manifest {
    version: String,
    /// What runs, relative to the install; `{target}` is this Mac's Rust
    /// target (`aarch64-apple-darwin`).
    entry: String,
    packages: Vec<Package>,
}

#[derive(Debug, Clone, Deserialize)]
struct Package {
    /// Where npm puts it: `node_modules/a`, `node_modules/a/node_modules/b`.
    path: String,
    url: String,
    /// Hex.
    sha512: String,
    /// The CPUs it is built for, as Rust names them; empty is any.
    #[serde(default)]
    cpu: Vec<String>,
}

/// An agent as Berth.app installs it.
#[derive(Debug, Clone)]
pub struct NpmInstall {
    bundle: Bundle,
    manifest: Manifest,
    /// `Application Support/Berth/<folder>`.
    root: PathBuf,
}

impl NpmInstall {
    /// From the app's sidecar directory; `None` without a manifest there.
    pub fn read(bundle: Bundle, source: &Path, root: &Path) -> Option<Self> {
        let file = bundle.manifest();
        let text = std::fs::read_to_string(source.join(file)).ok()?;
        match serde_json::from_str(&text) {
            Ok(manifest) => Some(Self {
                bundle,
                manifest,
                root: root.to_owned(),
            }),
            Err(e) => {
                tracing::error!(error = %e, "read {file}");
                None
            }
        }
    }

    pub fn version(&self) -> &str {
        &self.manifest.version
    }

    /// The install, done or not yet (`BERTH_PI_DIR`).
    pub fn dir(&self) -> PathBuf {
        self.root.join(&self.manifest.version)
    }

    /// What runs (`BERTH_CODEX_PATH`).
    pub fn entry(&self) -> PathBuf {
        let target = format!("{}-apple-darwin", std::env::consts::ARCH);
        self.dir()
            .join(self.manifest.entry.replace("{target}", &target))
    }

    /// The packages for this Mac, parents before what they hold.
    fn packages(&self) -> Vec<&Package> {
        let arch = std::env::consts::ARCH;
        let mut packages: Vec<&Package> = self
            .manifest
            .packages
            .iter()
            .filter(|p| p.cpu.is_empty() || p.cpu.iter().any(|c| c == arch))
            .filter(|p| safe(&p.path))
            .collect();
        packages.sort_by(|a, b| {
            (a.path.matches("node_modules").count(), &a.path)
                .cmp(&(b.path.matches("node_modules").count(), &b.path))
        });
        packages
    }

    /// What `.berth-installed` says once all of [`Self::packages`] are in.
    fn digest(&self) -> String {
        let mut hash = Sha512::new();
        for p in self.packages() {
            hash.update(p.path.as_bytes());
            hash.update(b" ");
            hash.update(p.sha512.as_bytes());
            hash.update(b"\n");
        }
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Installed whole, as this Berth was built with.
    pub fn ready(&self) -> bool {
        std::fs::read_to_string(self.dir().join(COMPLETE)).is_ok_and(|d| d == self.digest())
            && self.entry().is_file()
    }
}

/// A lockfile path stays inside the install: `node_modules/…`, no `..`.
fn safe(path: &str) -> bool {
    path.starts_with("node_modules/")
        && Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// How a download is going.
#[derive(Debug, Clone, Default)]
pub enum Progress {
    #[default]
    Idle,
    /// Percent done: of the packages, or of one package's bytes.
    Downloading(u8),
    Failed(String),
}

/// What an agent's installer keeps between calls.
#[derive(Default)]
pub struct Installer {
    /// One install at a time.
    one: tokio::sync::Mutex<()>,
    progress: std::sync::Mutex<Progress>,
}

/// Both agents' installers.
#[derive(Default)]
pub struct Installers {
    pi: Installer,
    codex: Installer,
}

impl Installers {
    fn of(&self, bundle: Bundle) -> &Installer {
        match bundle {
            Bundle::Pi => &self.pi,
            Bundle::Codex => &self.codex,
        }
    }
}

/// `done` of `total`, in percent.
fn percent(done: u64, total: u64) -> u8 {
    (done.min(total) * 100)
        .checked_div(total)
        .map_or(0, |p| u8::try_from(p).unwrap_or(100))
}

impl Shared {
    fn npm_install(&self, bundle: Bundle) -> Option<&NpmInstall> {
        match bundle {
            Bundle::Pi => self.launch.pi.as_ref(),
            Bundle::Codex => self.launch.codex.as_ref(),
        }
    }

    /// The agent is installed; waits for an install already running. Without
    /// a manifest (run from the workspace) the sidecar's own copy is used.
    pub(super) async fn npm_installed(self: &Arc<Self>, bundle: Bundle) -> Result<()> {
        let Some(install) = self.npm_install(bundle).cloned() else {
            return Ok(());
        };
        let installer = self.installers.of(bundle);
        let _one = installer.one.lock().await;
        if install.ready() {
            return Ok(());
        }
        let done = self.install(&install).await;
        *lock(&installer.progress) = match &done {
            Ok(()) => Progress::Idle,
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "install {}", bundle.name());
                Progress::Failed(e.to_string())
            }
        };
        self.emit_download(bundle);
        done.map_err(|e| anyhow!("Couldn't install {}: {e}", bundle.name()))
    }

    /// Install it in the background (Settings just picked it, or the app
    /// started with it picked and not installed).
    pub(super) fn install_soon(self: &Arc<Self>, bundle: Bundle) {
        if self.npm_install(bundle).is_none_or(NpmInstall::ready) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.npm_installed(bundle).await;
        });
    }

    /// Where the agent's download stands.
    pub(super) fn download_status(&self, bundle: Bundle) -> DownloadStatus {
        let Some(install) = self.npm_install(bundle) else {
            return DownloadStatus::Workspace;
        };
        let version = install.version().to_owned();
        if install.ready() {
            return DownloadStatus::Ready { version };
        }
        match &*lock(&self.installers.of(bundle).progress) {
            Progress::Idle => DownloadStatus::NotInstalled { version },
            Progress::Downloading(percent) => DownloadStatus::Downloading {
                version,
                percent: *percent,
            },
            Progress::Failed(error) => DownloadStatus::Failed {
                version,
                error: error.clone(),
            },
        }
    }

    /// Settings and the windows hear how it goes: Pi under Model provider,
    /// Codex with the tools Berth uses.
    fn emit_download(self: &Arc<Self>, bundle: Bundle) {
        match bundle {
            Bundle::Pi => self.emit_provider(),
            Bundle::Codex => self.emit_codex(),
        }
    }

    fn progress(self: &Arc<Self>, bundle: Bundle, percent: u8) {
        *lock(&self.installers.of(bundle).progress) = Progress::Downloading(percent);
        self.emit_download(bundle);
    }

    async fn install(self: &Arc<Self>, install: &NpmInstall) -> Result<()> {
        let bundle = install.bundle;
        let packages = install.packages();
        let total = packages.len();
        if packages.is_empty() {
            bail!("{} lists no packages for this Mac", bundle.manifest());
        }
        let stage = install
            .root
            .join(format!(".{}.download", install.version()));
        let tarballs = stage.join(".tarballs");
        std::fs::create_dir_all(&tarballs)?;
        tracing::info!(
            version = install.version(),
            packages = total,
            "downloading {}",
            bundle.name()
        );

        // What an earlier, interrupted install already unpacked stays.
        let wanted: Vec<(usize, &Package)> = packages
            .iter()
            .enumerate()
            .filter(|(_, p)| !unpacked(&stage.join(&p.path), p))
            .map(|(i, p)| (i, *p))
            .collect();
        let mut done = total - wanted.len();
        self.progress(bundle, percent(done as u64, total as u64));
        let client = npm_client()?;
        // One package (Codex's): its bytes say how far it got.
        let single = total == 1;
        let shown = Arc::new(std::sync::Mutex::new(Instant::now()));
        let jobs: Vec<(PathBuf, Package)> = wanted
            .iter()
            .map(|(i, p)| (tarballs.join(format!("{i}.tgz")), (*p).clone()))
            .collect();
        let mut downloads = futures::stream::iter(jobs.into_iter().map(|(to, p)| {
            let client = client.clone();
            let this = self.clone();
            let shown = shown.clone();
            async move {
                download_checked(&client, &p.url, &p.sha512, &to, |got, size| {
                    if let (true, Some(size)) = (single, size) {
                        let mut at = lock(&shown);
                        if at.elapsed() > Duration::from_millis(300) {
                            *at = Instant::now();
                            this.progress(bundle, percent(got, size));
                        }
                    }
                })
                .await
                .map_err(|e| anyhow!("{}: {e}", p.path))
            }
        }))
        .buffer_unordered(PARALLEL);
        while let Some(result) = downloads.next().await {
            result?;
            done += 1;
            let mut at = lock(&shown);
            if at.elapsed() > Duration::from_millis(300) || done == total {
                *at = Instant::now();
                drop(at);
                self.progress(bundle, percent(done as u64, total as u64));
            }
        }
        drop(downloads);

        // Parents first: a package's own node_modules lands inside it after.
        for (i, p) in &wanted {
            let into = stage.join(&p.path);
            untar(&tarballs.join(format!("{i}.tgz")), &into)
                .await
                .map_err(|e| anyhow!("{}: {e}", p.path))?;
            std::fs::write(into.join(MARKER), &p.sha512)?;
        }
        let _ = std::fs::remove_dir_all(&tarballs);
        std::fs::write(stage.join(COMPLETE), install.digest())?;

        let dir = install.dir();
        let old = install.root.join(format!(".{}.old", install.version()));
        let _ = std::fs::remove_dir_all(&old);
        if dir.exists() {
            std::fs::rename(&dir, &old)?;
        }
        std::fs::rename(&stage, &dir)?;
        // Earlier versions, from an earlier Berth, and what they left.
        for e in std::fs::read_dir(&install.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            if e.file_name() != install.version() {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        tracing::info!(dir = %dir.display(), "installed {}", bundle.name());
        Ok(())
    }
}

/// `into` holds `pkg`, unpacked whole.
fn unpacked(into: &Path, pkg: &Package) -> bool {
    std::fs::read_to_string(into.join(MARKER)).is_ok_and(|s| s == pkg.sha512)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn manifest(dir: &Path) -> NpmInstall {
        std::fs::write(
            dir.join("pi.json"),
            r#"{ "version": "0.73.1",
                 "entry": "node_modules/@mariozechner/pi-coding-agent/dist/index.js",
                 "packages": [
                   { "path": "node_modules/a/node_modules/b", "url": "ub", "sha512": "bb" },
                   { "path": "node_modules/a", "url": "ua", "sha512": "aa" },
                   { "path": "node_modules/clip-arm", "url": "uc", "sha512": "cc", "cpu": ["aarch64"] },
                   { "path": "node_modules/clip-x64", "url": "ux", "sha512": "dd", "cpu": ["x86_64"] },
                   { "path": "../escape", "url": "ue", "sha512": "ee" }
                 ] }"#,
        )
        .expect("write");
        NpmInstall::read(Bundle::Pi, dir, &dir.join("home/pi")).expect("manifest")
    }

    #[test]
    fn this_macs_packages_install_parents_first_and_inside_the_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let install = manifest(dir.path());
        let paths: Vec<&str> = install.packages().iter().map(|p| p.path.as_str()).collect();
        let clip = if std::env::consts::ARCH == "aarch64" {
            "node_modules/clip-arm"
        } else {
            "node_modules/clip-x64"
        };
        assert_eq!(
            paths,
            ["node_modules/a", clip, "node_modules/a/node_modules/b"]
        );
        assert_eq!(install.dir(), dir.path().join("home/pi/0.73.1"));
    }

    #[test]
    fn it_is_ready_only_once_complete_as_built() {
        let dir = tempfile::tempdir().expect("tempdir");
        let install = manifest(dir.path());
        assert!(!install.ready());
        let entry = install
            .dir()
            .join("node_modules/@mariozechner/pi-coding-agent/dist");
        std::fs::create_dir_all(&entry).expect("mkdir");
        std::fs::write(entry.join("index.js"), "").expect("write");
        std::fs::write(install.dir().join(COMPLETE), "stale").expect("write");
        assert!(!install.ready());
        std::fs::write(install.dir().join(COMPLETE), install.digest()).expect("write");
        assert!(install.ready());
    }

    #[test]
    fn codex_runs_this_macs_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("codex.json"),
            r#"{ "version": "0.177.4",
                 "entry": "node_modules/@openai/codex/vendor/{target}/bin/codex",
                 "packages": [
                   { "path": "node_modules/@openai/codex", "url": "ua", "sha512": "aa", "cpu": ["aarch64"] },
                   { "path": "node_modules/@openai/codex", "url": "ux", "sha512": "xx", "cpu": ["x86_64"] }
                 ] }"#,
        )
        .expect("write");
        let install = NpmInstall::read(Bundle::Codex, dir.path(), &dir.path().join("codex"))
            .expect("manifest");
        assert_eq!(install.packages().len(), 1);
        let target = format!("{}-apple-darwin", std::env::consts::ARCH);
        assert_eq!(
            install.entry(),
            dir.path()
                .join("codex/0.177.4/node_modules/@openai/codex/vendor")
                .join(target)
                .join("bin/codex")
        );
        assert!(NpmInstall::read(Bundle::Pi, dir.path(), dir.path()).is_none());
    }

    #[test]
    fn progress_is_a_percentage() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(5, 4), 100);
    }
}
