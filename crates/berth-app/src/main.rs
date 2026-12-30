//! Berth: agentic coding where the human never touches code.

mod assets;
mod backend;
#[cfg(feature = "devtools")]
mod devtools;
mod keymap;
#[cfg(feature = "devtools")]
mod seed;
mod shell_env;
mod theme;
mod ui;

use gpui::{App, Menu, MenuItem};

fn main() {
    // The login shell runs while the font default is set; the environment
    // changes only once both are done, with no other thread left running.
    let login = std::thread::spawn(shell_env::read_login_shell);
    disable_font_smoothing();
    let read = login
        .join()
        .unwrap_or_else(|_| Err("reading the login shell's environment failed".to_owned()));
    let env_notes = shell_env::import_login_shell_env(read);
    let _log_guard = init_logging();
    for note in env_notes {
        tracing::warn!("{note}");
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .thread_name("berth-tokio")
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("berth: failed to start runtime: {e}");
            std::process::exit(1);
        }
    };
    // Devtools: seed the design scenario before the backend opens the store.
    #[cfg(feature = "devtools")]
    let seeded: Option<std::path::PathBuf> =
        std::env::var("BERTH_DEV_SEED").ok().and_then(|scenario| {
            seed::seed(&scenario)
                .map_err(|e| eprintln!("berth: seed failed: {e:#}"))
                .ok()
                .flatten()
        });
    #[cfg(not(feature = "devtools"))]
    let seeded: Option<std::path::PathBuf> = None;
    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded();
    let backend = match backend::start(runtime.handle(), ui_tx) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("berth: {e:#}");
            std::process::exit(1);
        }
    };

    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            if let Err(e) = cx.text_system().add_fonts(assets::fonts()) {
                tracing::error!(error = %e, "could not load the bundled fonts");
            }
            keymap::init(cx);
            register_actions(cx);
            cx.set_menus([
                Menu::new("Berth").items([
                    MenuItem::action("About Berth", keymap::About),
                    MenuItem::separator(),
                    MenuItem::action("Settings…", keymap::OpenSettings),
                    MenuItem::action("Check for Updates…", keymap::CheckForUpdates),
                    MenuItem::separator(),
                    MenuItem::action("Quit Berth", keymap::Quit),
                ]),
                Menu::new("File").items([
                    MenuItem::action("Open Repository…", keymap::OpenRepository),
                    MenuItem::action("Open over SSH…", keymap::OpenSsh),
                    MenuItem::action("New Workflow…", keymap::NewWorkflow),
                    MenuItem::action("New Workflow in This Slot…", keymap::NewWorkflowHere),
                    MenuItem::action("New Fleet…", keymap::NewFleet),
                    MenuItem::action("Open from History…", keymap::OpenHistory),
                    MenuItem::separator(),
                    MenuItem::action("Close Window", keymap::CloseWindow),
                ]),
                Menu::new("Workflow").items([
                    MenuItem::action("Command Palette…", keymap::CommandPalette),
                    MenuItem::separator(),
                    MenuItem::action("Focus Composer", keymap::FocusComposer),
                    MenuItem::action("Attach Files…", keymap::AttachFiles),
                    MenuItem::action("Interrupt Agent", keymap::Interrupt),
                    MenuItem::action("Rewind Conversation…", keymap::RewindConversation),
                    MenuItem::action("Follow Up from Outcome", keymap::FollowUpFromOutcome),
                    MenuItem::separator(),
                    MenuItem::action("Next Slot", keymap::NextSlot),
                    MenuItem::action("Previous Slot", keymap::PrevSlot),
                    MenuItem::action("Slot That Needs You", keymap::JumpToNeeding),
                    MenuItem::action("Fleets or Slots", keymap::ToggleFleets),
                    MenuItem::action("Collapse or Expand Every Fleet", keymap::FoldFleets),
                    MenuItem::action("Collapse Rail", keymap::ToggleRail),
                    MenuItem::separator(),
                    MenuItem::action("Agent, Model and Effort…", keymap::ChooseModel),
                    MenuItem::action("Rename Slot…", keymap::RenameSlot),
                    MenuItem::action("Destroy Slot…", keymap::DestroySlot),
                    MenuItem::separator(),
                    MenuItem::action("Decisions for You…", keymap::ShowDecisions(None)),
                    MenuItem::action("Stack Owner On or Off", keymap::ToggleStackOwner),
                    MenuItem::action("Take Slot out of Its Fleet", keymap::LeaveFleet),
                ]),
                Menu::new("Window").items([
                    MenuItem::action("Move Slot to New Window", keymap::MoveSlotToNewWindow),
                    MenuItem::action("Merge All Windows", keymap::MergeAllWindows),
                ]),
                Menu::new("Terminal").items([
                    MenuItem::action("New Terminal", keymap::NewTerminal),
                    MenuItem::action("Show or Collapse Terminal", keymap::ToggleTerminal),
                    MenuItem::action("Hide Terminal Panel", keymap::HideTerminal),
                    MenuItem::action("Maximize or Restore Terminal", keymap::ToggleTerminalSize),
                    MenuItem::separator(),
                    MenuItem::action("Next Terminal", keymap::NextTerminal),
                    MenuItem::action("Previous Terminal", keymap::PrevTerminal),
                    MenuItem::action("Clear", keymap::TerminalClear),
                    MenuItem::action("Kill Terminal", keymap::KillTerminal),
                ]),
                Menu::new("Review").items([
                    MenuItem::action("Toggle Review Pane", keymap::ToggleReview),
                    MenuItem::action("Section Diff", keymap::ReviewSection),
                    MenuItem::action("Workflow Diff", keymap::ReviewWorkflow),
                    MenuItem::action("Branch Diff", keymap::ReviewBranch),
                    MenuItem::action("Code Review Findings", keymap::ShowFindings),
                    MenuItem::separator(),
                    MenuItem::action("Split / Unified", keymap::ToggleDiffMode),
                    MenuItem::action("Next Change", keymap::NextChange),
                    MenuItem::action("Previous Change", keymap::PrevChange),
                    MenuItem::action("Next Section", keymap::NextSection),
                    MenuItem::action("Previous Section", keymap::PrevSection),
                    MenuItem::action("Post Comments to PR", keymap::PostToPr),
                    MenuItem::action("Refresh", keymap::RefreshReview),
                ]),
            ]);
            ui::init(backend.clone(), ui_rx, cx);
            backend.send(backend::Command::LoadSettings);
            backend.send(backend::Command::CheckEnvironment);
            match seeded
                .clone()
                .or_else(|| std::env::args().nth(1).map(Into::into))
            {
                Some(path) => backend.send(backend::Command::OpenRepo { path }),
                None => backend.send(backend::Command::OpenLastRepo),
            }
            cx.on_window_closed(|cx, _| ui::window_closed(cx)).detach();
            #[cfg(feature = "devtools")]
            devtools::start(cx);
            cx.activate(true);
        });
    drop(runtime);
}

/// The design's type is antialiased without CoreGraphics' stroke dilation
/// (CSS `-webkit-font-smoothing: antialiased`). GPUI reads that from the app's
/// own `AppleFontSmoothing` default, so set it in Berth's domain.
fn disable_font_smoothing() {
    let exe = std::env::current_exe().ok();
    // In a bundle (the release one, or `just dev`'s) the domain is its identifier.
    let bundle_id = exe
        .as_ref()
        .and_then(|e| Some(e.parent()?.parent()?.join("Info")))
        .filter(|info| info.with_extension("plist").exists())
        .and_then(|info| {
            let out = std::process::Command::new("/usr/bin/defaults")
                .arg("read")
                .arg(&info)
                .arg("CFBundleIdentifier")
                .output()
                .ok()?;
            let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            (out.status.success() && !id.is_empty()).then_some(id)
        });
    let domain = match (bundle_id, &exe) {
        (Some(id), _) => id,
        (None, Some(e)) => e
            .file_name()
            .map_or_else(|| "berth".to_owned(), |n| n.to_string_lossy().into_owned()),
        (None, None) => return,
    };
    let current = std::process::Command::new("/usr/bin/defaults")
        .args(["read", &domain, "AppleFontSmoothing"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    if current.as_deref() != Some("0") {
        let _ = std::process::Command::new("/usr/bin/defaults")
            .args(["write", &domain, "AppleFontSmoothing", "-int", "0"])
            .status();
    }
}

fn register_actions(cx: &mut App) {
    cx.on_action(|_: &keymap::Quit, cx| cx.quit());
    cx.on_action(|_: &keymap::OpenSsh, cx| ui::prompt_open_ssh(cx));
    cx.on_action(|_: &keymap::OpenRepository, cx| ui::prompt_open_repository(cx));
    cx.on_action(|_: &keymap::About, cx| ui::show_about(cx));
    cx.on_action(|_: &keymap::CheckForUpdates, cx| {
        ui::Berth::backend(cx).send(backend::Command::CheckForUpdates { asked: true });
    });
}

fn init_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};
    let dir = berth_core::paths::logs_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let appender = tracing_appender::rolling::daily(&dir, "berth.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_env("BERTH_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr =
        std::env::var_os("BERTH_LOG_STDERR").map(|_| fmt::layer().with_writer(std::io::stderr));
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_ansi(false).with_writer(writer))
        .with(stderr)
        .init();
    Some(guard)
}
