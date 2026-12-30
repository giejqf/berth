//! "Model and effort": the agent settings of one slot. They apply to every
//! workflow in the slot, and a live session switches from the agent's next
//! request on, mid-round included (ADR 0007). `None` is the default: the
//! app's model setting, the model's own effort.

use berth_protocol::{Agent, Effort, ModelChoice};
use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use super::Berth;
use super::kit::{Btn, Size, TypeExt as _, caption, radio};
use super::modal::{footer, frame, header};
use super::slot_rail::slot_title;
use crate::backend::{BackendHandle, Command, SlotEntry};
use crate::keymap::Confirm;
use crate::theme::{Tokens, ty};

/// The current models, offered until a session reports the real list (with
/// descriptions, older versions, and the efforts each model takes). Exact
/// ids, never aliases: "opus" moves to a new model with each release.
fn fallback_models() -> Vec<ModelChoice> {
    [
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ]
    .into_iter()
    .map(|id| ModelChoice {
        value: id.to_owned(),
        display_name: model_label(id).unwrap_or_else(|| id.to_owned()),
        description: String::new(),
        efforts: Effort::ALL.to_vec(),
    })
    .collect()
}

/// A model id as people say it, version included: `claude-opus-5-5` is
/// "Opus 5.5", `claude-opus-4-8-20260101` "Opus 4.8", `claude-sonnet-5[1m]`
/// "Sonnet 5 (1M context)". `None` for anything that isn't a Claude model id.
pub fn model_label(id: &str) -> Option<String> {
    let (base, long) = match id.strip_suffix("[1m]") {
        Some(base) => (base, true),
        None => (id, false),
    };
    let rest = base.strip_prefix("claude-")?;
    let mut family = None;
    let mut version = Vec::new();
    for part in rest.split('-') {
        match part {
            "fable" | "opus" | "sonnet" | "haiku" => family = Some(part),
            // A date (`20260101`) or a tag (`latest`, `fast`) ends the version.
            v if v.len() <= 2 && v.chars().all(|c| c.is_ascii_digit()) => version.push(v),
            _ => {}
        }
    }
    let family = family?;
    let mut label = format!("{}{}", family[..1].to_uppercase(), &family[1..]);
    if !version.is_empty() {
        label = format!("{label} {}", version.join("."));
    }
    if long {
        label.push_str(" (1M context)");
    }
    Some(label)
}

/// The models agents on this Mac run on: the OpenAI-compatible API's on
/// offer under it (ADR 0023), else Claude's.
pub fn models(cx: &App) -> Vec<ModelChoice> {
    let provider = &cx.global::<Berth>().provider.provider;
    if provider.is_openai() {
        provider_models(provider)
    } else {
        claude_models(cx)
    }
}

/// Claude's models: the SDK's last report, else the current ones.
fn claude_models(cx: &App) -> Vec<ModelChoice> {
    let known = &cx.global::<Berth>().models;
    if known.is_empty() {
        fallback_models()
    } else {
        known.clone()
    }
}

/// The efforts a provider's model is offered: its reasoning effort, Low to
/// Extra high (ADR 0037). Max would be Extra high again.
const PROVIDER_EFFORTS: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh];

/// The models offered from the OpenAI-compatible API, as the provider names
/// them, with their context windows where it says. Each takes a reasoning
/// effort; one that doesn't reason ignores it (the proxy learns so).
fn provider_models(p: &berth_core::Provider) -> Vec<ModelChoice> {
    p.models
        .iter()
        .map(|id| ModelChoice {
            value: id.clone(),
            display_name: p.name_of(id),
            description: p.context_of(id).map(context_note).unwrap_or_default(),
            efforts: PROVIDER_EFFORTS.to_vec(),
        })
        .collect()
}

/// "128K context", "1M context": thousands, or binary ones for a window in
/// steps of 32K (65536 is "64K", as people say it).
pub fn context_note(tokens: u64) -> String {
    let k = if tokens.is_multiple_of(32_768) {
        tokens / 1024
    } else {
        tokens.div_ceil(1000)
    };
    if k >= 1000 && k % 1000 < 50 {
        format!("{}M context", k / 1000)
    } else {
        format!("{k}K context")
    }
}

/// The slot's conversation runs on Codex, whose models and efforts are its
/// own and kept apart (ADR 0038).
fn on_codex(entry: &SlotEntry) -> bool {
    entry.facts.agent == berth_protocol::Agent::Codex
}

/// Host agents and remote Pi use the configured model list. Codex and
/// Claude Code inside a slot use their own sign-in.
fn through_proxy(entry: &SlotEntry, codex: bool, cx: &App) -> bool {
    cx.global::<Berth>().provider.provider.is_openai()
        && (entry.facts.agent == Agent::Pi
            || entry.slot.placement != berth_slot::Placement::Inside.as_str())
        && !codex
}

/// The models the slot's agent can run on: Codex's (`codex`), or Claude
/// Code's (the provider's through the proxy).
fn slot_models(entry: &SlotEntry, codex: bool, cx: &App) -> Vec<ModelChoice> {
    if codex {
        // As a Codex session last listed them; before one did, its default.
        cx.global::<Berth>().codex.models.clone()
    } else if through_proxy(entry, codex, cx) {
        provider_models(&cx.global::<Berth>().provider.provider)
    } else {
        claude_models(cx)
    }
}

/// The slot's own model as it applies now: one chosen under the other
/// provider waits for it, and the slot runs on the default meanwhile.
/// Codex's is its own (ADR 0038).
fn slot_model(entry: &SlotEntry, codex: bool, cx: &App) -> Option<String> {
    if codex {
        return entry.slot.codex_model.clone();
    }
    cx.global::<Berth>()
        .provider
        .provider
        .slot_model_on(entry.slot.model.as_deref(), through_proxy(entry, codex, cx))
        .map(str::to_owned)
}

/// The app's default as it applies to the slot: the setting is the
/// provider's under it, which an `inside` slot doesn't run on.
fn slot_default(
    entry: &SlotEntry,
    codex: bool,
    default_model: Option<&str>,
    cx: &App,
) -> Option<String> {
    // Codex's default is its own (its config's), which Berth doesn't name.
    if codex {
        return None;
    }
    let provider_on = cx.global::<Berth>().provider.provider.is_openai();
    default_model
        .filter(|_| !provider_on || through_proxy(entry, codex, cx))
        .map(str::to_owned)
}

/// The slot's effort for an agent.
fn slot_effort(entry: &SlotEntry, codex: bool) -> Option<Effort> {
    if codex {
        entry.slot.codex_effort
    } else {
        entry.slot.effort
    }
}

/// A model's name as people read it: from its id when that's a Claude model
/// id (so two versions never share a name), else what the SDK calls it.
pub fn model_name(value: &str, models: &[ModelChoice]) -> String {
    model_label(value).unwrap_or_else(|| {
        models
            .iter()
            .find(|m| m.value == value)
            .map_or_else(|| value.to_owned(), |m| m.display_name.clone())
    })
}

/// What the composer's chip says for a slot: "Opus · High", "Default model";
/// a conversation on Pi or Codex says so first, "Pi · gpt-5", "Codex ·
/// GPT-6.2-Sol · High" (ADR 0033, ADR 0038).
pub fn agent_label(entry: &SlotEntry, default_model: Option<&str>, cx: &App) -> String {
    let label = model_label_of(entry, default_model, cx);
    match entry.facts.agent {
        berth_protocol::Agent::Claude => label,
        agent => format!("{} · {label}", agent.label()),
    }
}

fn model_label_of(entry: &SlotEntry, default_model: Option<&str>, cx: &App) -> String {
    let codex = on_codex(entry);
    let models = slot_models(entry, codex, cx);
    let model = match (
        slot_model(entry, codex, cx),
        slot_default(entry, codex, default_model, cx),
    ) {
        (Some(m), _) | (None, Some(m)) => model_name(&m, &models),
        (None, None) => "Default model".to_owned(),
    };
    match slot_effort(entry, codex) {
        Some(e) => format!("{model} · {}", e.label()),
        None => model,
    }
}

/// What the dialog offers for one agent: its models, and the slot's choice.
struct Choice {
    /// The app's model setting, which `None` stands for.
    default_model: Option<String>,
    models: Vec<ModelChoice>,
    model: Option<String>,
    effort: Option<Effort>,
    /// The models are the OpenAI-compatible API's, or Codex's: effort is
    /// how hard they reason.
    reasoning: bool,
}

impl Choice {
    fn new(entry: &SlotEntry, codex: bool, default_model: Option<&str>, cx: &App) -> Self {
        let mut models = slot_models(entry, codex, cx);
        let model = slot_model(entry, codex, cx);
        // A model set some other way (an id) still shows, so it can be kept.
        if let Some(m) = &model
            && !models.iter().any(|c| &c.value == m)
        {
            models.push(ModelChoice {
                value: m.clone(),
                display_name: m.clone(),
                description: String::new(),
                efforts: Effort::ALL.to_vec(),
            });
        }
        Self {
            default_model: slot_default(entry, codex, default_model, cx),
            models,
            model,
            effort: slot_effort(entry, codex),
            reasoning: through_proxy(entry, codex, cx) || codex,
        }
    }

    /// The effort levels the chosen model takes: all of them for the
    /// default (Claude Code lowers one a model lacks), none for a model
    /// without effort.
    fn efforts(&self) -> Vec<Effort> {
        let chosen = self.model.as_ref().or(self.default_model.as_ref());
        match chosen.and_then(|m| self.models.iter().find(|c| &c.value == m)) {
            Some(c) => c.efforts.clone(),
            None => Effort::ALL.to_vec(),
        }
    }
}

pub struct AgentDialog {
    slot_id: String,
    slot_title: String,
    /// The agent picked: Codex, or Claude Code (Pi, as the model provider
    /// has it); the slot's conversation's to start with (ADR 0039).
    codex: bool,
    /// What the slot's conversation runs on now.
    was: Agent,
    /// Claude Code, or Pi under the OpenAI-compatible API: what "Claude
    /// Code" runs as here.
    first: Agent,
    /// Why the agent can't change now, if it can't.
    locked: Option<&'static str>,
    claude: Choice,
    codex_choice: Choice,
    backend: BackendHandle,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for AgentDialog {}

impl AgentDialog {
    pub fn new(
        entry: &SlotEntry,
        default_model: Option<&str>,
        backend: BackendHandle,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let was = entry.facts.agent;
        let inside = entry.slot.placement == berth_slot::Placement::Inside.as_str();
        let state = entry.workflow.as_ref().map(|w| w.state);
        let locked = if inside && was == Agent::Pi {
            Some("Pi runs on the SSH host using the model provider on this Mac.")
        } else if inside {
            Some("This slot runs its own agent, Claude Code, inside its environment.")
        } else if state.is_some_and(berth_core::WorkflowState::is_busy) {
            Some("The agent is working: switch once the round ends, or interrupt it.")
        } else if entry.fleet.role != berth_core::FleetRole::None {
            Some("Fleets run on Claude Code for now: end or leave the fleet to switch.")
        } else if state == Some(berth_core::WorkflowState::AwaitingAnswer) {
            Some("The agent waits on your answer: switch once you've answered.")
        } else {
            None
        };
        Self {
            slot_id: entry.slot.id.clone(),
            slot_title: slot_title(entry),
            codex: was == Agent::Codex,
            was,
            first: if inside {
                was
            } else {
                cx.global::<Berth>().provider.provider.new_agent(true)
            },
            locked,
            claude: Choice::new(entry, false, default_model, cx),
            codex_choice: Choice::new(entry, true, default_model, cx),
            backend,
            focus: cx.focus_handle(),
        }
    }

    fn choice(&self) -> &Choice {
        if self.codex {
            &self.codex_choice
        } else {
            &self.claude
        }
    }

    fn choice_mut(&mut self) -> &mut Choice {
        if self.codex {
            &mut self.codex_choice
        } else {
            &mut self.claude
        }
    }

    /// Switch the agent shown (ADR 0039); it applies with the rest.
    fn pick_agent(&mut self, codex: bool, cx: &mut Context<'_, Self>) {
        if self.locked.is_none() {
            self.codex = codex;
            cx.notify();
        }
    }

    fn pick_model(&mut self, model: Option<String>, cx: &mut Context<'_, Self>) {
        let choice = self.choice_mut();
        choice.model = model;
        if let Some(e) = choice.effort
            && !choice.efforts().contains(&e)
        {
            choice.effort = None;
        }
        cx.notify();
    }

    /// ↑ ↓ through Default and the models.
    fn step_model(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let choice = self.choice();
        let mut options: Vec<Option<String>> = vec![None];
        options.extend(choice.models.iter().map(|m| Some(m.value.clone())));
        let at = options.iter().position(|o| *o == choice.model).unwrap_or(0);
        let next = at
            .saturating_add_signed(delta)
            .min(options.len().saturating_sub(1));
        self.pick_model(options[next].clone(), cx);
    }

    /// ← → through Default and the model's effort levels.
    fn step_effort(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let choice = self.choice_mut();
        let mut options: Vec<Option<Effort>> = vec![None];
        options.extend(choice.efforts().into_iter().map(Some));
        let at = options
            .iter()
            .position(|o| *o == choice.effort)
            .unwrap_or(0);
        let next = at
            .saturating_add_signed(delta)
            .min(options.len().saturating_sub(1));
        choice.effort = options[next];
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<'_, Self>) {
        let choice = self.choice();
        self.backend.send(Command::SetSlotAgent {
            slot_id: self.slot_id.clone(),
            agent: if self.codex {
                Agent::Codex
            } else {
                Agent::Claude
            },
            model: choice.model.clone(),
            effort: choice.effort,
        });
        cx.emit(DismissEvent);
    }

    /// The Agent row's note: what applying does, or why it can't change.
    fn agent_note(&self) -> String {
        if let Some(why) = self.locked {
            return why.to_owned();
        }
        let to = if self.codex { Agent::Codex } else { self.first };
        if (self.was == Agent::Codex) == self.codex {
            return format!(
                "{} works in this slot; a new conversation here starts on it too.",
                to.label()
            );
        }
        format!(
            "The conversation goes on with {}: it gets the flow so far, not {}'s transcript.",
            to.label(),
            self.was.label()
        )
    }
}

impl Focusable for AgentDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AgentDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = Tokens::get(cx);
        let row = |id: SharedString,
                   on: bool,
                   title: String,
                   note: String,
                   cx: &mut Context<'_, Self>,
                   pick: Option<String>| {
            let hover = t.border_strong;
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(12.))
                .py(px(7.))
                .rounded(px(6.))
                .border_1()
                .cursor_pointer()
                .when(on, |d| d.border_color(t.accent).bg(t.accent_soft))
                .when(!on, |d| {
                    d.border_color(t.border)
                        .hover(move |s| s.border_color(hover))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.pick_model(pick.clone(), cx)))
                .child(radio(&t, on, 14.))
                .child(div().semibold().child(title))
                .when(!note.is_empty(), |d| {
                    d.child(
                        div()
                            .min_w_0()
                            .ty(ty::META)
                            .text_color(t.text2)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(note),
                    )
                })
        };

        let choice = self.choice();
        let default_note = match &choice.default_model {
            Some(m) => format!("the app's setting, {}", model_name(m, &choice.models)),
            None if self.codex => "Codex's default".to_owned(),
            None => "Claude Code's default".to_owned(),
        };
        let mut list = div().flex().flex_col().gap(px(6.)).child(row(
            "model-default".into(),
            choice.model.is_none(),
            "Default".to_owned(),
            default_note,
            cx,
            None,
        ));
        let (models, current) = (choice.models.clone(), choice.model.clone());
        for m in models.clone() {
            list = list.child(row(
                SharedString::from(format!("model-{}", m.value)),
                current.as_deref() == Some(m.value.as_str()),
                model_name(&m.value, &models),
                m.description.clone(),
                cx,
                Some(m.value.clone()),
            ));
        }

        let choice = self.choice();
        let (efforts, effort, reasoning) = (choice.efforts(), choice.effort, choice.reasoning);
        let seg = |id: SharedString, label: &'static str, on: bool| {
            let hover = t.text;
            div()
                .id(id)
                .h(px(24.))
                .px(px(10.))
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
        let effort_row = if efforts.is_empty() {
            div()
                .ty(ty::META)
                .text_color(t.text3)
                .child("This model has no effort setting.")
        } else {
            let mut segs = div()
                .flex()
                .flex_wrap()
                .gap(px(2.))
                .p(px(2.))
                .bg(t.raised)
                .rounded(px(6.))
                .child(
                    seg("effort-default".into(), "Default", effort.is_none()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.choice_mut().effort = None;
                            cx.notify();
                        }),
                    ),
                );
            for e in efforts {
                segs = segs.child(
                    seg(
                        SharedString::from(format!("effort-{}", e.as_str())),
                        e.label(),
                        effort == Some(e),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choice_mut().effort = Some(e);
                        cx.notify();
                    })),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().flex().child(segs))
                .when(reasoning, |d| {
                    d.child(
                        div()
                            .ty(ty::META)
                            .text_color(t.text3)
                            .child(if self.codex {
                                "How hard the model reasons. Default is Codex's own for the model."
                            } else {
                                "How hard the model reasons. Default leaves it to the provider; a model that doesn't reason ignores it."
                            }),
                    )
                })
        };

        // The agent (ADR 0039): Claude Code (Pi, as the provider has it) or
        // Codex; changing it hands the conversation over.
        let locked = self.locked.is_some();
        let agent_seg = |id: &'static str, label: &'static str, on: bool| {
            let tab = seg(id.into(), label, on);
            if locked {
                tab.opacity(if on { 1. } else { 0.45 }).cursor_default()
            } else {
                tab
            }
        };
        let agent_row = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div().flex().child(
                    div()
                        .flex()
                        .gap(px(2.))
                        .p(px(2.))
                        .bg(t.raised)
                        .rounded(px(6.))
                        .child(
                            agent_seg("agent-claude", self.first.label(), !self.codex)
                                .on_click(cx.listener(|this, _, _, cx| this.pick_agent(false, cx))),
                        )
                        .child(
                            agent_seg("agent-codex", "Codex", self.codex)
                                .on_click(cx.listener(|this, _, _, cx| this.pick_agent(true, cx))),
                        ),
                ),
            )
            .child(
                div()
                    .ty(ty::META)
                    .text_color(
                        if self.locked.is_none() && (self.was == Agent::Codex) != self.codex {
                            t.attention
                        } else {
                            t.text3
                        },
                    )
                    .child(self.agent_note()),
            );

        let this = cx.entity().downgrade();
        let (close, cancel, ok) = (this.clone(), this.clone(), this);
        frame(&t, 480.)
            .id("agent-dialog")
            .track_focus(&self.focus)
            .key_context("Dialog")
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.apply(cx)))
            .on_key_down(cx.listener(
                |this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                    "escape" => cx.emit(DismissEvent),
                    "enter" => this.apply(cx),
                    "up" => this.step_model(-1, cx),
                    "down" => this.step_model(1, cx),
                    "left" => this.step_effort(-1, cx),
                    "right" => this.step_effort(1, cx),
                    _ => {}
                },
            ))
            .child(div().px(px(20.)).pt(px(16.)).child(header(
                &t,
                "Agent, model and effort",
                Some(&self.slot_title),
                move |_, cx| {
                    let _ = close.update(cx, |_, cx| cx.emit(DismissEvent));
                },
            )))
            // Scrolls when the window is too short for all of it (a long
            // list of models), between the header and the footer.
            .child(
                div()
                    .id("agent-dialog-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .px(px(20.))
                    .pt(px(12.))
                    .pb(px(20.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(caption("Agent", t.text3))
                            .child(agent_row),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(caption("Model", t.text3))
                            .child(list),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(caption("Effort", t.text3))
                            .child(effort_row),
                    ),
            )
            .child(
                footer(
                    &t,
                    if self.codex {
                        "For this slot's Codex conversations. A running one switches from its next turn."
                    } else {
                        "For every workflow in this slot. A running agent switches from its next request."
                    },
                )
                .child(
                    Btn::new("agent-cancel")
                        .size(Size::S32)
                        .label("Cancel")
                        .hint("esc")
                        .on_click(move |_, _, cx| {
                            let _ = cancel.update(cx, |_, cx| cx.emit(DismissEvent));
                        }),
                )
                .child(
                    Btn::new("agent-apply")
                        .size(Size::S32)
                        .primary()
                        .label("Apply")
                        .hint("↩")
                        .on_click(move |_, _, cx| {
                            let _ = ok.update(cx, AgentDialog::apply);
                        }),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_windows_read_as_people_say_them() {
        assert_eq!(context_note(65_536), "64K context");
        assert_eq!(context_note(128_000), "128K context");
        assert_eq!(context_note(262_144), "256K context");
        assert_eq!(context_note(1_048_576), "1M context");
        assert_eq!(context_note(1_000_000), "1M context");
        assert_eq!(context_note(200_000), "200K context");
        assert_eq!(context_note(131_072), "128K context");
    }

    #[test]
    fn models_are_named_by_their_version() {
        let cases = [
            ("claude-opus-5-5", Some("Opus 5.5")),
            ("claude-opus-4-8", Some("Opus 4.8")),
            ("claude-fable-5-1", Some("Fable 5.1")),
            ("claude-sonnet-5", Some("Sonnet 5")),
            ("claude-haiku-4-5-20251001", Some("Haiku 4.5")),
            ("claude-sonnet-5[1m]", Some("Sonnet 5 (1M context)")),
            ("claude-3-5-sonnet-20241022", Some("Sonnet 3.5")),
            ("opus", None),
            ("my-proxy-model", None),
        ];
        for (id, want) in cases {
            assert_eq!(model_label(id).as_deref(), want, "{id}");
        }
    }

    #[test]
    fn the_fallback_offers_exact_models() {
        let names: Vec<String> = fallback_models()
            .iter()
            .map(|m| model_name(&m.value, &[]))
            .collect();
        assert_eq!(names, ["Fable 5.2", "Opus 5.5", "Sonnet 5.5", "Haiku 5.5"]);
        assert!(
            fallback_models()
                .iter()
                .all(|m| m.value.starts_with("claude-"))
        );
    }
}
