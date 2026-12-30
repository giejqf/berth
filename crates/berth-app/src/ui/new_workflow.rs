//! "New workflow": pick an Origin (thought, GitHub issue or PR, a connector's
//! items), optional instructions for every round, and where it runs: a new slot
//! of some type, or an existing slot reused as it is (§6.3).

use std::ops::Range;
use std::rc::Rc;

use berth_core::FleetRole;
use berth_protocol::{Agent, Origin, OriginKind};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    ListSizingBehavior, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px,
    uniform_list,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::scroll::Scrollbar;

use super::RepoState;
use super::kit::{Btn, Size, TypeExt as _, icon, input_frame, radio, slot_number, spinner};
use super::modal;
use super::nodes::web_link;
use crate::backend::{
    AgentFix, Command, NewWorkflow, OriginChoice, OriginSource, SlotEntry, SlotTrust, SlotTypeInfo,
};
use crate::keymap::{Confirm, OriginTab};
use crate::theme::{MONO, Tokens, ty};

#[derive(Clone, PartialEq, Eq)]
enum Source {
    Thought,
    List(OriginSource),
}

pub struct NewWorkflowForm {
    state: Entity<RepoState>,
    source: Source,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    custom: Entity<TextareaState>,
    search: Entity<InputState>,
    selected: Option<OriginChoice>,
    /// The listed origins the search leaves, as last drawn; only the rows
    /// in view are built (a source can list hundreds).
    shown: Rc<Vec<OriginChoice>>,
    origin_scroll: UniformListScrollHandle,
    slot_type: Option<String>,
    /// `Some` to reuse a slot (`Some(None)`: none picked yet) instead of
    /// creating one.
    reuse: Option<Option<String>>,
    /// The agent picked: Codex, or Claude Code (which the model provider
    /// may make Pi); Settings' default to start with (ADR 0038).
    agent: Agent,
    /// The workflow's slot becomes a stack owner (ADR 0043), or stays one.
    owner: bool,
    /// Sent already: ⌘↩ in a one-line field reaches both its own handler and
    /// the dialog's Confirm (the input passes the key on).
    submitted: bool,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for NewWorkflowForm {}

impl NewWorkflowForm {
    pub fn new(state: Entity<RepoState>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("What should happen?"));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Links, acceptance criteria, things to avoid…")
        });
        let custom = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("e.g. Don't run the test suite; ask before adding dependencies.")
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        for input in [&title, &search] {
            cx.subscribe_in(
                input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.submit(window, cx),
                    InputEvent::Change | InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    _ => {}
                },
            )
            .detach();
        }
        for input in [&body, &custom] {
            cx.subscribe_in(
                input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.submit(window, cx),
                    InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    _ => {}
                },
            )
            .detach();
        }
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let slot_type = {
            let s = state.read(cx);
            s.snapshot
                .default_slot
                .clone()
                .or_else(|| s.snapshot.slot_types.first().map(|t| t.name.clone()))
        };
        Self {
            state,
            source: Source::Thought,
            title,
            body,
            custom,
            search,
            selected: None,
            shown: Rc::default(),
            origin_scroll: UniformListScrollHandle::new(),
            slot_type,
            reuse: None,
            agent: if cx.global::<super::Berth>().codex.default {
                Agent::Codex
            } else {
                Agent::Claude
            },
            owner: false,
            submitted: false,
            focus: cx.focus_handle(),
        }
    }

    /// The slot picked to be reused, as the rail has it.
    fn reused<'a>(&self, cx: &'a App) -> Option<&'a SlotEntry> {
        let id = self.reuse.as_ref()?.as_ref()?;
        self.state.read(cx).slots.iter().find(|e| e.slot.id == *id)
    }

    /// Why the slot can't be a stack owner, if it can't (ADR 0043).
    fn no_owner(&self, cx: &App) -> Option<String> {
        if let Some(owner) = self.reused(cx).and_then(|e| e.fleet.owner.as_ref()) {
            return Some(format!("slot {} manages this slot", owner.number));
        }
        let agent = self.agent(cx);
        (!berth_core::fleet::supports(agent))
            .then(|| format!("Claude Code only for now, not {}", agent.label()))
    }

    /// The part in a fleet the slot gets: `None` leaves a reused slot's as
    /// it is.
    fn role(&self, cx: &App) -> Option<FleetRole> {
        let was = self.reused(cx).is_some_and(|e| e.fleet.role.is_owner());
        let owner = self.owner && self.no_owner(cx).is_none();
        match (owner, was) {
            (true, false) => Some(FleetRole::Owner),
            (false, true) => Some(FleetRole::None),
            _ => None,
        }
    }

    /// Where the workflow's agent would run: the reused slot's placement, or
    /// the picked type's.
    fn placement(&self, cx: &App) -> Option<String> {
        let s = self.state.read(cx);
        match &self.reuse {
            Some(picked) => s
                .slots
                .iter()
                .find(|e| Some(&e.slot.id) == picked.as_ref())
                .map(|e| e.slot.placement.clone()),
            None => s
                .snapshot
                .slot_types
                .iter()
                .find(|t| self.slot_type.as_deref() == Some(t.name.as_str()))
                .map(|t| t.placement.clone()),
        }
    }

    /// The agent runs on this Mac (not inside the slot's environment).
    fn on_host(&self, cx: &App) -> bool {
        self.placement(cx)
            .is_none_or(|p| p != berth_slot::Placement::Inside.as_str())
    }

    /// SSH follows the provider's agent choice. Other inside slots supply
    /// Claude Code. Only local host slots can choose Codex (ADR 0038).
    fn agent(&self, cx: &App) -> Agent {
        if self.on_host(cx) {
            self.agent
        } else {
            cx.global::<super::Berth>()
                .provider
                .provider
                .new_agent(crate::backend::is_ssh(
                    &self.state.read(cx).snapshot.repo.path,
                ))
        }
    }

    /// Local slots need a working runtime and sign-in. SSH Pi only needs
    /// the provider set up on this Mac.
    fn agent_blocked(&self, cx: &App) -> Option<(&'static str, AgentFix)> {
        if !self.on_host(cx) {
            return if self.agent(cx) == Agent::Pi {
                cx.global::<super::Berth>()
                    .provider
                    .provider
                    .not_ready()
                    .map(|why| (why, AgentFix::SetUpProvider))
            } else {
                None
            };
        }
        let codex = &cx.global::<super::Berth>().codex;
        cx.try_global::<super::EnvGlobal>()?
            .0
            .blocked_for(self.agent(cx), codex)
    }

    fn open_sign_in(&mut self, cx: &mut Context<'_, Self>) {
        self.state.read(cx).backend.send(Command::ClaudeSignIn);
    }

    /// Start in an existing slot (`None`: let the user pick one).
    pub fn reuse_slot(&mut self, slot_id: Option<String>, cx: &mut Context<'_, Self>) {
        let slot_id = slot_id.or_else(|| self.first_reusable(cx));
        // A new conversation in a slot starts on the slot's agent (ADR 0039).
        let agent = slot_id.as_ref().and_then(|id| {
            self.state
                .read(cx)
                .slots
                .iter()
                .find(|e| &e.slot.id == id)
                .map(|e| e.facts.agent)
        });
        if let Some(agent) = agent {
            self.agent = if agent == Agent::Codex {
                Agent::Codex
            } else {
                Agent::Claude
            };
        }
        self.reuse = Some(slot_id);
        // It stays a stack owner unless switched off here.
        self.owner = self.reused(cx).is_some_and(|e| e.fleet.role.is_owner());
        cx.notify();
    }

    /// A new slot, on Claude Code, that is a stack owner (ADR 0043).
    pub fn own_fleet(&mut self, cx: &mut Context<'_, Self>) {
        self.agent = Agent::Claude;
        self.owner = true;
        cx.notify();
    }

    /// The selected slot if it can be reused, else the first one that can.
    fn first_reusable(&self, cx: &App) -> Option<String> {
        let s = self.state.read(cx);
        let ok = |e: &crate::backend::SlotEntry| e.slot.reuse(e.workflow.as_ref()).is_ok();
        let order = s.rail_order();
        order
            .iter()
            .find(|e| s.selected_slot.as_deref() == Some(e.slot.id.as_str()) && ok(e))
            .or_else(|| order.iter().find(|e| ok(e)))
            .map(|e| e.slot.id.clone())
    }

    /// The slot to reuse, if one is picked and still can be.
    fn reuse_target(&self, cx: &App) -> Option<String> {
        let id = self.reuse.clone().flatten()?;
        let s = self.state.read(cx);
        s.slots
            .iter()
            .find(|e| e.slot.id == id)
            .filter(|e| e.slot.reuse(e.workflow.as_ref()).is_ok())
            .map(|e| e.slot.id.clone())
    }

    /// Focus the first field of the current tab.
    pub fn focus_title(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.source {
            Source::Thought => self.title.update(cx, |t, cx| t.focus(window, cx)),
            Source::List(_) => self.search.update(cx, |t, cx| t.focus(window, cx)),
        }
    }

    fn sources(&self, cx: &App) -> Vec<(Source, String, &'static str)> {
        let state = self.state.read(cx);
        let mut sources = vec![
            (Source::Thought, "Thought".to_owned(), "lightbulb"),
            (
                Source::List(OriginSource::GhIssues),
                "GitHub issue".to_owned(),
                "issue",
            ),
            (
                Source::List(OriginSource::GhPrs),
                "Pull request".to_owned(),
                "pr",
            ),
        ];
        for c in state.connectors.iter().filter(|c| c.active) {
            let icon = match c.origin_kind.as_deref() {
                Some("linear") => "linear",
                Some("posthog") => "alert",
                // Other kinds start a Thought (`slots.rs`, `list_origins`).
                Some(_) => "lightbulb",
                None => continue,
            };
            sources.push((
                Source::List(OriginSource::Connector(c.name.clone())),
                c.title.clone(),
                icon,
            ));
        }
        sources
    }

    pub fn set_tab(&mut self, n: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some((s, ..)) = self.sources(cx).into_iter().nth(n) {
            self.choose(s, cx);
            self.focus_title(window, cx);
        }
    }

    fn choose(&mut self, source: Source, cx: &mut Context<'_, Self>) {
        if let Source::List(src) = &source {
            self.state.update(cx, |s, cx| s.list_origins(src, cx));
        }
        self.source = source;
        self.selected = None;
        cx.notify();
    }

    fn origin(&self, cx: &App) -> Option<Origin> {
        let custom = self.custom.read(cx).value().trim().to_owned();
        let custom = (!custom.is_empty()).then_some(custom);
        match &self.source {
            Source::Thought => {
                let title = self.title.read(cx).value().trim().to_owned();
                if title.is_empty() {
                    return None;
                }
                Some(Origin {
                    kind: OriginKind::Thought,
                    r#ref: String::new(),
                    title,
                    body: self.body.read(cx).value().trim().to_owned(),
                    custom_prompt: custom,
                    url: None,
                })
            }
            Source::List(_) => self.selected.clone().map(|c| c.into_origin(custom)),
        }
    }

    /// The listed origins in `range`: ref, title (a PostHog error's message
    /// instead of its id), and a link out, 2px apart.
    fn origin_rows(&self, range: Range<usize>, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let t = Tokens::get(cx);
        let last = self.shown.len().saturating_sub(1);
        range
            .filter_map(|i| self.shown.get(i).map(|item| (i, item)))
            .map(|(i, item)| {
                let selected = self
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.r#ref == item.r#ref);
                let choice = item.clone();
                let hover = t.raised;
                let group = SharedString::from(format!("origin-{i}"));
                // PostHog refs are issue ids: show the error's message instead.
                let error = item.kind == OriginKind::Posthog;
                let preview = error
                    .then(|| item.body.lines().next().unwrap_or_default().to_owned())
                    .filter(|p| !p.trim().is_empty());
                let row = div()
                    .id(group.clone())
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .min_h(px(32.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .cursor_pointer()
                    .when(selected, |d| d.border_color(t.accent).bg(t.accent_soft))
                    .when(!selected, |d| {
                        d.border_color(gpui::transparent_black())
                            .hover(move |s| s.bg(hover))
                    })
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        this.selected = Some(choice.clone());
                        if e.click_count() >= 2 {
                            this.submit(window, cx);
                        }
                        cx.notify();
                    }))
                    .when(!error, |d| {
                        d.child(
                            div()
                                .min_w(px(56.))
                                .flex_none()
                                .whitespace_nowrap()
                                .font_family(MONO)
                                .ty(ty::META)
                                .text_color(t.text3)
                                .child(item.r#ref.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap(px(8.))
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(item.title.clone()),
                            )
                            .when_some(preview, |d, p| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .ty(ty::META)
                                        .text_color(t.text3)
                                        .child(p),
                                )
                            }),
                    )
                    .when_some(web_link(item.url.as_deref()), |d, url| {
                        // Shown on hover and on the selected row.
                        d.child(
                            div()
                                .flex_none()
                                .when(!selected, |d| {
                                    d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                                })
                                .child(
                                    Btn::new(SharedString::from(format!("origin-open-{i}")))
                                        .ghost()
                                        .size(Size::S22)
                                        .icon("external-link", 14.)
                                        .tooltip(super::nodes::open_origin_label(item.kind))
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            cx.open_url(&url);
                                        }),
                                ),
                        )
                    });
                div()
                    .when(i < last, |d| d.pb(px(2.)))
                    .child(row)
                    .into_any_element()
            })
            .collect()
    }

    /// The new slot's type, when it is the repository's own and not trusted
    /// as it is (ADR 0028): nothing is created until it is.
    fn untrusted_type(&self, cx: &App) -> Option<SlotTypeInfo> {
        let snap = &self.state.read(cx).snapshot;
        let chosen = self
            .slot_type
            .clone()
            .or_else(|| snap.default_slot.clone())
            .or_else(|| snap.slot_types.first().map(|t| t.name.clone()))?;
        snap.slot_types
            .iter()
            .find(|st| st.name == chosen)
            .filter(|st| !st.trust.runs())
            .cloned()
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(origin) = self.origin(cx) else {
            return;
        };
        let slot_id = self.reuse_target(cx);
        if self.submitted
            || self.reuse.is_some() && slot_id.is_none()
            || slot_id.is_none() && self.untrusted_type(cx).is_some()
            || self.agent_blocked(cx).is_some()
        {
            return;
        }
        self.submitted = true;
        let agent = self.agent(cx);
        let role = self.role(cx);
        let s = self.state.read(cx);
        s.backend.send(Command::NewWorkflow(NewWorkflow {
            repo_id: s.repo_id().to_owned(),
            slot_type: self.slot_type.clone().filter(|_| slot_id.is_none()),
            slot_id,
            // A new slot shows in the window it was made from.
            window_id: Some(s.window_id.clone()),
            origin,
            from_workflow: None,
            agent: Some(agent),
            role,
        }));
        cx.emit(DismissEvent);
    }
}

impl Focusable for NewWorkflowForm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Before a repository's own slot type runs: what it does, and Trust it
/// (ADR 0028).
fn trust_notice(t: &Tokens, st: &SlotTypeInfo, state: &Entity<RepoState>, cx: &App) -> gpui::Div {
    let said = if st.trust == SlotTrust::Changed {
        format!(
            "{} changed since you trusted it. Its script runs on this Mac, with your \
             connector keys, whenever Berth makes, uses or removes one of its slots: \
             look at what changed before trusting it again.",
            title_case(&st.name)
        )
    } else {
        format!(
            "{} is this repository's own slot type. Its script runs on this Mac, with your \
             connector keys, whenever Berth makes, uses or removes one of its slots: use it \
             only if you trust this repository.",
            title_case(&st.name)
        )
    };
    let (dir, name) = (st.dir.clone(), st.name.clone());
    let (state, repo_id) = (state.clone(), state.read(cx).repo_id().to_owned());
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.attention)
        .bg(t.attention_soft)
        .child(div().ty(ty::META).text_color(t.text).child(said))
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(
                    Btn::new("slot-type-reveal")
                        .size(Size::S26)
                        .label("Show in Finder")
                        .on_click(move |_, _, cx| cx.reveal_path(&dir)),
                )
                .child(
                    Btn::new("slot-type-trust")
                        .size(Size::S26)
                        .label("Trust it")
                        .on_click(move |_, _, cx| {
                            state.read(cx).backend.send(Command::TrustSlotType {
                                repo_id: repo_id.clone(),
                                name: name.clone(),
                            });
                        }),
                ),
        )
}

/// What the Agent row says of Codex: its download, or its plan.
fn codex_note(codex: &crate::backend::CodexInfo) -> String {
    use crate::backend::{DownloadStatus, ToolState};
    match &codex.download {
        DownloadStatus::NotInstalled { .. } => {
            "downloads from npm the first time (about 150 MB)".to_owned()
        }
        DownloadStatus::Downloading { percent, .. } => format!("downloading, {percent}%"),
        DownloadStatus::Failed { .. } => "its download failed; it tries again".to_owned(),
        DownloadStatus::Ready { .. } | DownloadStatus::Workspace => match codex.sign_in.state {
            ToolState::Ok => codex
                .account
                .as_ref()
                .and_then(|a| a.plan.clone())
                .map_or_else(|| "signed in".to_owned(), |plan| format!("on {plan}")),
            ToolState::Warn => "signed out".to_owned(),
            ToolState::Checking | ToolState::Missing => String::new(),
        },
    }
}

/// A labelled field: 12px 500 label (with an optional muted note) above it.
fn labelled(t: &Tokens, label: &str, note: Option<&str>, field: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .flex()
                .ty(ty::META)
                .medium()
                .text_color(t.text2)
                .child(label.to_owned())
                .children(note.map(|n| {
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(t.text3)
                        .child(format!(" · {n}"))
                })),
        )
        .child(field)
}

fn title_case(name: &str) -> String {
    match name {
        n if n.len() <= 3 => n.to_uppercase(),
        "docker" => "Container".to_owned(),
        n => {
            let mut c = n.chars();
            c.next().map_or_else(String::new, |f| {
                f.to_uppercase().collect::<String>() + c.as_str()
            })
        }
    }
}

impl Render for NewWorkflowForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = Tokens::get(cx);
        let sources = self.sources(cx);
        let state = self.state.read(cx);
        let gh_ok = state.snapshot.gh.logged_in;
        let focused = |s: &Entity<InputState>| s.read(cx).focus_handle(cx).is_focused(window);
        let focused_area =
            |s: &Entity<TextareaState>| s.read(cx).focus_handle(cx).is_focused(window);

        let mut tabs = div()
            .flex()
            .items_end()
            .gap(px(4.))
            .px(px(20.))
            .pt(px(12.))
            .border_b_1()
            .border_color(t.border);
        for (source, label, ico) in sources.iter().cloned() {
            let active = source == self.source;
            let id = SharedString::from(format!("src-{label}"));
            tabs = tabs.child(
                div()
                    .id(id)
                    .h(px(34.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .border_b_2()
                    .border_color(if active {
                        t.accent
                    } else {
                        gpui::transparent_black()
                    })
                    .text_size(px(13.))
                    .cursor_pointer()
                    .when(active, |d| d.text_color(t.text).semibold())
                    .when(!active, |d| d.text_color(t.text2))
                    .child(icon(ico, 14., if active { t.text } else { t.text2 }))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose(source.clone(), cx);
                        this.focus_title(window, cx);
                    })),
            );
        }
        tabs = tabs.child(
            div()
                .ml_auto()
                .self_center()
                .ty(ty::META)
                .text_color(t.text3)
                .font_family(MONO)
                .child(format!("⌘1–{}", sources.len())),
        );

        let what: gpui::AnyElement = match &self.source {
            Source::Thought => div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(labelled(
                    &t,
                    "What should happen?",
                    None,
                    input_frame(
                        &t,
                        focused(&self.title),
                        false,
                        self.title.read(cx).focus_handle(cx),
                    )
                    .h(px(38.))
                    .px(px(12.))
                    .items_center()
                    .child(super::kit::bare_input(&self.title)),
                ))
                .child(labelled(
                    &t,
                    "Details, context, constraints",
                    Some("optional"),
                    input_frame(
                        &t,
                        focused_area(&self.body),
                        false,
                        self.body.read(cx).focus_handle(cx),
                    )
                    .min_h(px(82.))
                    .px(px(2.))
                    .child(super::kit::textarea_sized(
                        &self.body,
                        gpui_component::Size::Medium,
                    )),
                ))
                .into_any_element(),
            Source::List(src) if !gh_ok && !matches!(src, OriginSource::Connector(_)) => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .ty(ty::META)
                .text_color(t.danger)
                .child(icon("alert-bold", 11., t.danger))
                .child("GitHub CLI isn't signed in. Run gh auth login, then try again.")
                .into_any_element(),
            Source::List(src) => {
                let query = self.search.read(cx).value().to_lowercase();
                let updating =
                    state.origins_loading.contains(src) && state.origins.contains_key(src);
                let list: gpui::AnyElement = match state.origins.get(src) {
                    None => div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .p(px(12.))
                        .ty(ty::META)
                        .text_color(t.text3)
                        .child(spinner("origins-spin", 12, t.accent))
                        .child(format!("Loading {}…", src.label()))
                        .into_any_element(),
                    Some(Err(e)) => div()
                        .p(px(12.))
                        .ty(ty::META)
                        .text_color(t.danger)
                        .child(e.clone())
                        .into_any_element(),
                    Some(Ok(items)) => {
                        let filtered: Vec<OriginChoice> = items
                            .iter()
                            .filter(|i| {
                                // What the row shows: a PostHog row shows the message, not the id.
                                let shown = if i.kind == OriginKind::Posthog {
                                    i.body.lines().next().unwrap_or_default()
                                } else {
                                    &i.r#ref
                                };
                                query.is_empty()
                                    || i.title.to_lowercase().contains(&query)
                                    || shown.to_lowercase().contains(&query)
                            })
                            .cloned()
                            .collect();
                        let n = filtered.len();
                        self.shown = Rc::new(filtered);
                        if n == 0 {
                            div()
                                .p(px(12.))
                                .ty(ty::META)
                                .text_color(t.text3)
                                .child("Nothing here.")
                                .into_any_element()
                        } else {
                            div()
                                .relative()
                                .child(
                                    uniform_list(
                                        "origin-list",
                                        n,
                                        cx.processor(|this, range, _, cx| {
                                            this.origin_rows(range, cx)
                                        }),
                                    )
                                    .track_scroll(&self.origin_scroll)
                                    .with_sizing_behavior(ListSizingBehavior::Infer)
                                    .max_h(px(220.)),
                                )
                                .child(
                                    div().absolute().inset_0().child(
                                        Scrollbar::vertical(&self.origin_scroll)
                                            .id("origin-scrollbar")
                                            .viewport_from_layout(),
                                    ),
                                )
                                .into_any_element()
                        }
                    }
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        input_frame(
                            &t,
                            focused(&self.search),
                            false,
                            self.search.read(cx).focus_handle(cx),
                        )
                        .h(px(34.))
                        .px(px(10.))
                        .gap(px(8.))
                        .items_center()
                        .child(super::kit::bare_input(&self.search))
                        // The last list stays while a newer one loads.
                        .when(updating, |d| {
                            d.child(spinner("origins-updating", 10, t.text3))
                        }),
                    )
                    .child(list)
                    .into_any_element()
            }
        };

        let mut slots = div().grid().grid_cols(3).gap(px(8.));
        let default = state
            .snapshot
            .default_slot
            .clone()
            .or_else(|| state.snapshot.slot_types.first().map(|t| t.name.clone()));
        for st in &state.snapshot.slot_types {
            let active = self.slot_type.as_deref() == Some(st.name.as_str());
            let name = st.name.clone();
            let hover = t.border_strong;
            slots = slots.child(
                div()
                    .id(SharedString::from(format!("slot-type-{}", st.name)))
                    .tooltip({
                        let tip: SharedString = format!(
                            "{} · agent runs {}{}",
                            st.name,
                            if st.placement == "inside" {
                                "inside the slot"
                            } else {
                                "on this Mac"
                            },
                            if st.from_repo {
                                " · defined by this repository"
                            } else {
                                ""
                            }
                        )
                        .into();
                        move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx)
                    })
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .px(px(12.))
                    .py(px(10.))
                    .min_h(px(44.))
                    .rounded(px(6.))
                    .border_1()
                    .cursor_pointer()
                    .when(active, |d| d.border_color(t.accent).bg(t.accent_soft))
                    .when(!active, |d| {
                        d.border_color(t.border)
                            .hover(move |s| s.border_color(hover))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.slot_type = Some(name.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(radio(&t, active, 14.))
                            .child(div().semibold().child(title_case(&st.name)))
                            .map(|d| {
                                let is_default = default.as_deref() == Some(st.name.as_str());
                                let note = match (is_default, st.from_repo) {
                                    (true, true) => "default · this repo",
                                    (true, false) => "default",
                                    (false, true) => "this repo",
                                    (false, false) => return d,
                                };
                                d.child(
                                    div()
                                        .ml_auto()
                                        .text_size(px(11.))
                                        .text_color(t.text3)
                                        .child(note),
                                )
                            }),
                    )
                    .when(!st.description.is_empty(), |d| {
                        d.child(
                            div()
                                .ty(ty::META)
                                .text_color(t.text2)
                                .child(st.description.clone()),
                        )
                    }),
            );
        }
        let no_slot_types = state.snapshot.slot_types.is_empty();
        let untrusted = self.untrusted_type(cx);

        // Reuse: the repo's slots, each kept exactly as it is.
        let reusing = self.reuse.is_some();
        let picked = self.reuse.clone().flatten();
        let mut closes: Option<String> = None;
        let mut reuse_list = div()
            .id("reuse-list")
            .flex()
            .flex_col()
            .gap(px(6.))
            .max_h(px(196.))
            .overflow_y_scroll();
        for entry in state.rail_order() {
            let reuse = entry.slot.reuse(entry.workflow.as_ref());
            let on = picked.as_deref() == Some(entry.slot.id.as_str()) && reuse.is_ok();
            if on && reuse == Ok(true) {
                closes = entry.workflow.as_ref().map(|w| w.origin.title.clone());
            }
            let (title, sub) = super::slot_rail::rail_lines(entry, state);
            let meta = match reuse {
                Err(blocked) => blocked.reason().to_owned(),
                Ok(_) => format!("{} · {} · {sub}", entry.slot.slot_type, entry.slot.branch),
            };
            let id = entry.slot.id.clone();
            let hover = t.border_strong;
            reuse_list = reuse_list.child(
                div()
                    .id(SharedString::from(format!("reuse-{id}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .when(on, |d| d.border_color(t.accent).bg(t.accent_soft))
                    .when(!on, |d| d.border_color(t.border))
                    .map(|d| match reuse {
                        Ok(_) => d
                            .cursor_pointer()
                            .when(!on, |d| d.hover(move |s| s.border_color(hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reuse = Some(Some(id.clone()));
                                this.owner =
                                    this.reused(cx).is_some_and(|e| e.fleet.role.is_owner());
                                cx.notify();
                            })),
                        Err(_) => d.opacity(0.55),
                    })
                    .child(radio(&t, on, 14.))
                    .child(slot_number(&t, entry.slot.number, 22., on))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .semibold()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .ty(ty::META)
                                    .text_color(t.text2)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(meta),
                            ),
                    ),
            );
        }
        let mode_tab = |id: &'static str, label: &'static str, on: bool| {
            let hover = t.text;
            div()
                .id(id)
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .ty(ty::META)
                .cursor_pointer()
                .when(on, |d| d.bg(t.win).text_color(t.text).medium())
                .when(!on, |d| {
                    d.text_color(t.text2).hover(move |s| s.text_color(hover))
                })
                .child(label)
        };
        let has_slots = !state.slots.is_empty();
        // ---- the agent (ADR 0038) ----
        let host = self.on_host(cx);
        let picked = self.agent(cx);
        let berth = cx.global::<super::Berth>();
        let remote = crate::backend::is_ssh(&state.snapshot.repo.path);
        let first = berth.provider.provider.new_agent(host || remote);
        let agent_note = if remote && first == Agent::Pi {
            "on the SSH host, using this Mac’s model provider".to_owned()
        } else if remote {
            "sign in on the host with ~/.berth/bin/claude auth login".to_owned()
        } else if !host {
            "this slot type runs its own agent, Claude Code".to_owned()
        } else if picked == Agent::Codex {
            codex_note(&berth.codex)
        } else if first == Agent::Pi {
            "on the OpenAI-compatible API".to_owned()
        } else {
            "what does the work".to_owned()
        };
        let agent_tab = |id: &'static str, agent: Agent, label: &'static str| {
            let enabled = host || agent != Agent::Codex;
            let tab = mode_tab(id, label, picked == agent && enabled);
            if enabled {
                tab.on_click(cx.listener(move |this, _, _, cx| {
                    this.agent = agent;
                    cx.notify();
                }))
                .into_any_element()
            } else {
                tab.opacity(0.45).cursor_default().into_any_element()
            }
        };
        let agent_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .ty(ty::META)
                    .medium()
                    .text_color(t.text2)
                    .child("Agent"),
            )
            .child(super::kit::shrink(
                div()
                    .ty(ty::META)
                    .text_color(t.text3)
                    .truncate()
                    .child(agent_note),
            ))
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .bg(t.raised)
                    .rounded(px(6.))
                    .child(agent_tab(
                        "agent-claude",
                        if host { Agent::Claude } else { first },
                        first.label(),
                    ))
                    .child(agent_tab("agent-codex", Agent::Codex, "Codex")),
            );
        // ---- its part in a fleet (ADR 0043) ----
        let no_owner = self.no_owner(cx);
        let owner = self.owner && no_owner.is_none();
        let can_own = no_owner.is_none();
        let fleet_row =
            div()
                .id("stack-owner")
                .flex()
                .items_center()
                .gap(px(8.))
                .when(can_own, |d| {
                    d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                        this.owner = !this.owner;
                        cx.notify();
                    }))
                })
                .when(!can_own, |d| d.opacity(0.55))
                .child(super::kit::checkbox(&t, owner, 14.))
                .child(
                    div()
                        .flex_none()
                        .ty(ty::META)
                        .medium()
                        .text_color(t.text2)
                        .child("Stack owner"),
                )
                .child(super::kit::shrink(
                    div().ty(ty::META).text_color(t.text3).truncate().child(
                        no_owner.unwrap_or_else(|| {
                            "starts and manages slots of its own, without asking you".to_owned()
                        }),
                    ),
                ));
        let blocked = self.agent_blocked(cx);
        let ready = self.origin(cx).is_some()
            && blocked.is_none()
            && if reusing {
                self.reuse_target(cx).is_some()
            } else {
                !no_slot_types && untrusted.is_none()
            };
        let this = cx.entity().downgrade();
        let close = this.clone();

        modal::frame(&t, 602.)
            .id("new-workflow")
            .track_focus(&self.focus)
            .key_context("Dialog NewWorkflow")
            .on_action(cx.listener(|this, a: &OriginTab, window, cx| this.set_tab(a.0, window, cx)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.submit(window, cx)))
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.emit(DismissEvent);
                }
            }))
            .child(div().px(px(20.)).pt(px(16.)).child(modal::header(&t, "New workflow", None, move |_, cx| {
                let _ = close.update(cx, |_, cx| cx.emit(DismissEvent));
            })))
            .child(tabs)
            // Scrolls when the window is too short for all of it.
            .child(
                div()
                    .id("new-workflow-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .px(px(20.))
                    .py(px(16.))
                    .child(what)
                    .child(labelled(
                        &t,
                        "Instructions for the agent",
                        Some("optional, applies to every round"),
                        input_frame(&t, focused_area(&self.custom), false, self.custom.read(cx).focus_handle(cx))
                            .min_h(px(62.))
                            .px(px(2.))
                                .child(super::kit::textarea_sized(&self.custom, gpui_component::Size::Medium)),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .pt(px(4.))
                            .child(agent_row)
                            .child(fleet_row),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(div().ty(ty::META).medium().text_color(t.text2).child("Slot"))
                                    .child(div().ty(ty::META).text_color(t.text3).child(if reusing {
                                        "its files stay as they are; the agent starts fresh"
                                    } else {
                                        "where this agent works"
                                    }))
                                    .when(has_slots, |d| {
                                        d.child(
                                            div()
                                                .ml_auto()
                                                .flex()
                                                .gap(px(2.))
                                                .p(px(2.))
                                                .bg(t.raised)
                                                .rounded(px(6.))
                                                .child(mode_tab("slot-new", "New slot", !reusing).on_click(
                                                    cx.listener(|this, _, _, cx| {
                                                        // A new slot's part is a choice of its own.
                                                        if this.reuse.take().is_some() {
                                                            this.owner = false;
                                                        }
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(mode_tab("slot-reuse", "Reuse a slot", reusing).on_click(
                                                    cx.listener(|this, _, _, cx| {
                                                        if this.reuse.is_none() {
                                                            this.reuse_slot(None, cx);
                                                        }
                                                    }),
                                                )),
                                        )
                                    }),
                            )
                            .child(if reusing {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .child(reuse_list)
                                    .when_some(closes, |d, title| {
                                        d.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .ty(ty::META)
                                                .text_color(t.text2)
                                                .child(super::kit::dot(6., t.attention))
                                                .child(format!("Its open workflow, “{title}”, will be closed.")),
                                        )
                                    })
                                    .into_any_element()
                            } else if no_slot_types {
                                div()
                                    .ty(ty::META)
                                    .text_color(t.danger)
                                    .child("No slot types installed. Add one under ~/.config/berth/slots/<type>/.")
                                    .into_any_element()
                            } else {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .child(slots)
                                    .when_some(untrusted, |d, st| {
                                        d.child(trust_notice(&t, &st, &self.state, cx))
                                    })
                                    .into_any_element()
                            }),
                    ),
            )
            .child(
                modal::footer(
                    &t,
                    match blocked {
                        Some((why, _)) => div().text_color(t.attention).child(why),
                        None => div().child(if reusing {
                            "The agent takes the first round in the slot's files as they are."
                        } else {
                            "The agent takes the first round as soon as the slot exists."
                        }),
                    },
                )
                    .when_some(blocked, |d, (_, fix)| {
                        d.child(
                            Btn::new("nw-fix")
                                .size(Size::S32)
                                .label(super::sign_in::fix_label(fix))
                                .on_click(cx.listener(move |this, _, window, cx| match fix {
                                    AgentFix::SignIn => this.open_sign_in(cx),
                                    AgentFix::GetNode => cx.open_url(super::sign_in::NODE_URL),
                                    AgentFix::SetUpProvider => window.dispatch_action(
                                        Box::new(crate::keymap::OpenSettings),
                                        cx,
                                    ),
                                    AgentFix::CodexSignIn => super::sign_in::codex_sign_in(cx),
                                })),
                        )
                    })
                    .child(
                        Btn::new("nw-cancel")
                            .size(Size::S32)
                            .label("Cancel")
                            .hint("esc")
                            .on_click(move |_, _, cx| {
                                let _ = this.update(cx, |_, cx| cx.emit(DismissEvent));
                            }),
                    )
                    .child(
                        Btn::new("create-workflow")
                            .primary()
                            .size(Size::S32)
                            .label("Create workflow")
                            .hint("⌘↩")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
            .into_any_element()
    }
}
