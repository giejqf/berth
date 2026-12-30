//! "Decisions for you" (ADR 0043): what a stack owner raised, one at a
//! time, its suggestion picked. The slot already went on with that; keeping
//! it tells nobody, deciding otherwise tells the slot and the stack owner.

use std::collections::HashSet;

use berth_core::{AskAnswer, fleet::matching_option};
use berth_protocol::{Finding, FindingAction};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};

use super::RepoState;
use super::answer_card::option_row;
use super::fleet::{Ask, Raised, chosen, raised};
use super::kit::{
    Btn, Size, Tone, TypeExt as _, clock, icon, input_frame, key_chip, plural, shrink, slot_number,
    tag,
};
use super::modal::{footer, frame, header};
use super::review_pane::findings::{choice_segments, level_tag};
use super::rich::{self, rich};
use crate::backend::Command;
use crate::keymap::Confirm;
use crate::theme::{MONO, Tokens, ty};

/// What the user is about to do with the raised item shown.
#[derive(Debug, PartialEq)]
enum Verdict {
    Keep,
    Change(AskAnswer),
    /// A finding they decide themselves still needs their words.
    Unsaid,
}

/// The choices on the raised item shown.
enum Draft {
    /// The question's options, and the suggestion where it is none of them.
    Question {
        options: Vec<String>,
        suggested: usize,
        selected: Option<usize>,
    },
    Review {
        choices: Vec<FindingAction>,
        notes: Vec<Entity<InputState>>,
        cursor: usize,
    },
}

pub struct DecisionsDialog {
    state: Entity<RepoState>,
    /// The workflow whose flow holds them.
    workflow_id: String,
    items: Vec<Raised>,
    at: usize,
    /// Decided here: gone from the list before the flow says so.
    sent: HashSet<String>,
    draft: Draft,
    /// The answer in the user's own words, to a question.
    input: Entity<InputState>,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<DismissEvent> for DecisionsDialog {}

impl DecisionsDialog {
    /// On `ask_id`, else on the oldest; `None` when the selected slot's flow
    /// has nothing left to decide.
    pub fn open(
        state: &Entity<RepoState>,
        ask_id: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let view = state.read(cx).selected_view()?;
        let items = raised(&view);
        if items.is_empty() {
            return None;
        }
        let at = items
            .iter()
            .position(|i| ask_id.is_some() && ask(i).map(Ask::id) == ask_id)
            .unwrap_or(0);
        let state = state.clone();
        Some(cx.new(|cx| {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Decide in your own words"));
            cx.subscribe_in(
                &input,
                window,
                |this: &mut Self, input, e: &InputEvent, window, cx| match e {
                    // ⌘↩ comes as the dialog's Confirm.
                    InputEvent::PressEnter {
                        secondary: false, ..
                    } => this.submit(window, cx),
                    // Your own words replace a picked option; without any,
                    // the suggestion stands again.
                    InputEvent::Change => {
                        let empty = input.read(cx).value().trim().is_empty();
                        if let Draft::Question {
                            selected,
                            suggested,
                            ..
                        } = &mut this.draft
                        {
                            *selected = match (empty, *selected) {
                                (false, _) => None,
                                (true, None) => Some(*suggested),
                                (true, s) => s,
                            };
                        }
                        cx.notify();
                    }
                    InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    InputEvent::PressEnter { .. } => {}
                },
            )
            .detach();
            cx.observe_in(&state, window, |this: &mut Self, _, window, cx| {
                this.sync(window, cx);
            })
            .detach();
            let mut this = Self {
                state,
                workflow_id: view.workflow.id.clone(),
                items,
                at,
                sent: HashSet::new(),
                draft: Draft::Review {
                    choices: vec![],
                    notes: vec![],
                    cursor: 0,
                },
                input,
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
            };
            this.load(window, cx);
            this
        }))
    }

    /// Start the shown item from its suggestion.
    fn load(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.scroll.set_offset(gpui::Point::default());
        let Some(ask) = self.items.get(self.at).and_then(ask) else {
            return;
        };
        self.draft = match ask {
            Ask::Question(q) => {
                let (options, suggested) = with_suggestion(&q.options, q.answer.as_deref());
                Draft::Question {
                    options,
                    suggested,
                    selected: Some(suggested),
                }
            }
            Ask::Review(r) => Draft::Review {
                choices: r.findings.iter().map(chosen).collect(),
                notes: r
                    .findings
                    .iter()
                    .map(|f| {
                        let said = f.note.clone().unwrap_or_default();
                        let note = cx.new(|cx| {
                            InputState::new(window, cx)
                                .placeholder("Say what to do instead")
                                .default_value(said)
                        });
                        cx.subscribe_in(
                            &note,
                            window,
                            |this, _, e: &InputEvent, window, cx| match e {
                                // Done writing: back to the findings.
                                InputEvent::PressEnter {
                                    secondary: false, ..
                                } => window.focus(&this.focus, cx),
                                InputEvent::PressEnter { .. } => {}
                                _ => cx.notify(),
                            },
                        )
                        .detach();
                        note
                    })
                    .collect(),
                cursor: 0,
            },
        };
        cx.notify();
    }

    /// The flow changed: more may have been raised, or some decided
    /// elsewhere. What the user is choosing on stays as it is.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(view) = self.state.read(cx).views.get(&self.workflow_id).cloned() else {
            return;
        };
        let items: Vec<Raised> = raised(&view)
            .into_iter()
            .filter(|i| ask(i).is_some_and(|a| !self.sent.contains(a.id())))
            .collect();
        if items == self.items {
            return;
        }
        let shown = self
            .items
            .get(self.at)
            .and_then(ask)
            .map(|a| a.id().to_owned());
        self.items = items;
        self.go_on(shown.as_deref(), window, cx);
    }

    /// Show `shown` where it is now; when it is gone, the one in its place,
    /// or close after the last.
    fn go_on(&mut self, shown: Option<&str>, window: &mut Window, cx: &mut Context<'_, Self>) {
        let place = self
            .items
            .iter()
            .position(|i| shown.is_some() && ask(i).map(Ask::id) == shown);
        if let Some(at) = place {
            self.at = at;
            return cx.notify();
        }
        if self.items.is_empty() {
            return cx.emit(DismissEvent);
        }
        self.at = self.at.min(self.items.len() - 1);
        window.focus(&self.focus, cx);
        self.load(window, cx);
    }

    fn step_item(&mut self, delta: isize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let last = self.items.len().saturating_sub(1);
        let to = self.at.saturating_add_signed(delta).min(last);
        if to != self.at {
            self.at = to;
            window.focus(&self.focus, cx);
            self.load(window, cx);
        }
    }

    /// ↑↓: the option, or the finding.
    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<'_, Self>) {
        match &mut self.draft {
            Draft::Question {
                options, selected, ..
            } => {
                let n = options.len() as isize;
                if n > 0 {
                    let cur = selected.map_or(if delta > 0 { -1 } else { n }, |i| i as isize);
                    let to = (cur + delta).rem_euclid(n) as usize;
                    self.pick(to, window, cx);
                }
            }
            Draft::Review {
                choices, cursor, ..
            } => {
                let last = choices.len().saturating_sub(1);
                *cursor = cursor.saturating_add_signed(delta).min(last);
                self.scroll.scroll_to_item(*cursor);
                cx.notify();
            }
        }
    }

    /// Pick option `i`: the user's own words give way.
    fn pick(&mut self, i: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Draft::Question {
            options, selected, ..
        } = &mut self.draft
            && i < options.len()
        {
            *selected = Some(i);
            self.input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            cx.notify();
        }
    }

    fn choose(
        &mut self,
        ix: usize,
        action: FindingAction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Draft::Review {
            choices,
            notes,
            cursor,
        } = &mut self.draft
            && ix < choices.len()
        {
            choices[ix] = action;
            *cursor = ix;
            if action == FindingAction::Decide {
                notes[ix].update(cx, |n, cx| n.focus(window, cx));
            }
            cx.notify();
        }
    }

    /// 1–9: the option; fix, dismiss or decide on the finding at the cursor.
    fn number(&mut self, n: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        match &self.draft {
            Draft::Question { .. } => self.pick(n, window, cx),
            Draft::Review { cursor, .. } => {
                if let Some(action) = FindingAction::ALL.get(n) {
                    self.choose(*cursor, *action, window, cx);
                }
            }
        }
    }

    /// Tab: write instead of picking.
    fn write(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match &self.draft {
            Draft::Question { .. } => self.input.update(cx, |i, cx| i.focus(window, cx)),
            Draft::Review { cursor, .. } => {
                self.choose(*cursor, FindingAction::Decide, window, cx);
            }
        }
    }

    fn verdict(&self, cx: &App) -> Option<Verdict> {
        let item = self.items.get(self.at)?;
        Some(match (&self.draft, ask(item)?) {
            (
                Draft::Question {
                    options,
                    suggested,
                    selected,
                },
                Ask::Question(_),
            ) => {
                let typed = self.input.read(cx).value().trim().to_owned();
                match selected {
                    _ if !typed.is_empty() => Verdict::Change(AskAnswer::Text(typed)),
                    Some(i) if i != suggested => {
                        Verdict::Change(AskAnswer::Text(options[*i].clone()))
                    }
                    _ => Verdict::Keep,
                }
            }
            (Draft::Review { choices, notes, .. }, Ask::Review(r)) => {
                let said: Vec<String> = notes
                    .iter()
                    .map(|n| n.read(cx).value().trim().to_owned())
                    .collect();
                review_verdict(&r.findings, choices, &said)
            }
            _ => return None,
        })
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let decision = match self.verdict(cx) {
            Some(Verdict::Keep) => None,
            Some(Verdict::Change(a)) => Some(a),
            Some(Verdict::Unsaid) | None => return,
        };
        let item = self.items.remove(self.at);
        let Some(id) = ask(&item).map(|a| a.id().to_owned()) else {
            return;
        };
        self.state.read(cx).backend.send(Command::DecideRaised {
            workflow_id: item.workflow_id.clone(),
            ask_id: id.clone(),
            decision,
        });
        self.sent.insert(id);
        self.go_on(None, window, cx);
    }

    // ---- drawing ----

    /// Which slot asked, and where this one is among the others.
    fn heading(&self, t: &Tokens, item: &Raised, cx: &Context<'_, Self>) -> gpui::Div {
        let number = self
            .state
            .read(cx)
            .repo_slots
            .iter()
            .find(|e| e.slot.id == item.slot_id)
            .map(|e| e.slot.number);
        let n = self.items.len();
        let step =
            |id: &'static str, ico: &'static str, tip: &'static str, delta: isize, on: bool| {
                Btn::new(id)
                    .ghost()
                    .size(Size::S24)
                    .icon(ico, 14.)
                    .tooltip(tip)
                    .disabled(!on)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.step_item(delta, window, cx);
                    }))
            };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .children(number.map(|n| slot_number(t, n, 18., false)))
            .child(
                div()
                    .min_w_0()
                    .medium()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(item.slot_name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .ty(ty::META)
                    .text_color(t.text3)
                    .child(format!("asked {}", clock(item.at))),
            )
            .when(n > 1, |d| {
                d.child(
                    div()
                        .ml_auto()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .ty(ty::META)
                        .text_color(t.text2)
                        .child(step(
                            "decision-prev",
                            "chevron-left",
                            "Previous  ←",
                            -1,
                            self.at > 0,
                        ))
                        .child(format!("{} of {n}", self.at + 1))
                        .child(step(
                            "decision-next",
                            "chevron-right",
                            "Next  →",
                            1,
                            self.at + 1 < n,
                        )),
                )
            })
    }

    fn options(
        &self,
        t: &Tokens,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let Draft::Question {
            options,
            suggested,
            selected,
        } = &self.draft
        else {
            return None;
        };
        let keyboard = self.focus.is_focused(window) && window.last_input_was_keyboard();
        let rows = options.iter().enumerate().map(|(i, option)| {
            let on = *selected == Some(i);
            option_row(
                t,
                format!("decision-option-{i}"),
                option,
                on,
                keyboard,
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .when(i == *suggested, |d| {
                        d.child(tag(t, Tone::Accent, "Suggested"))
                    })
                    .child(key_chip(t, (i + 1).to_string(), on)),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                this.pick(i, window, cx);
                window.focus(&this.focus, cx);
                if e.click_count() >= 2 {
                    this.submit(window, cx);
                }
            }))
        });
        let field = self.input.read(cx).focus_handle(cx);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(rows)
                .child(
                    input_frame(t, field.is_focused(window), false, field)
                        .h(px(34.))
                        .px(px(10.))
                        .items_center()
                        .child(super::kit::bare_input(&self.input).w_full()),
                )
                .into_any_element(),
        )
    }

    /// The findings, each with its choice; the one at the cursor in full.
    fn findings(
        &self,
        t: &Tokens,
        findings: &[Finding],
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let Draft::Review {
            choices,
            notes,
            cursor,
        } = &self.draft
        else {
            return None;
        };
        let last = findings.len().saturating_sub(1);
        let rows: Vec<AnyElement> =
            findings
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let on = i == *cursor;
                    let this = cx.entity().downgrade();
                    let choice = choices.get(i).copied().unwrap_or(f.suggested);
                    let place = f.path.as_ref().map(|p| match f.line {
                        Some(n) => format!("{p}:{n}"),
                        None => p.clone(),
                    });
                    let hover = t.card;
                    div()
                        .id(SharedString::from(format!("decision-finding-{i}")))
                        .flex()
                        .flex_none()
                        .flex_col()
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(8.))
                        .when(i < last, |d| d.border_b_1().border_color(t.border))
                        .when(on, |d| d.bg(t.card))
                        .when(!on, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Draft::Review { cursor, .. } = &mut this.draft
                                && *cursor != i
                            {
                                *cursor = i;
                                window.focus(&this.focus, cx);
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(level_tag(t, f.level))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .medium()
                                        .when(!on, |d| {
                                            d.overflow_hidden().whitespace_nowrap().text_ellipsis()
                                        })
                                        .child(rich::plain(&f.title)),
                                )
                                .child(choice_segments(
                                    t,
                                    &format!("decision-choice-{i}"),
                                    choice,
                                    chosen(f),
                                    "The stack owner suggests",
                                    move |action, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.choose(i, action, window, cx);
                                        });
                                    },
                                )),
                        )
                        .when(on, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .ty(ty::META)
                                    .children(place.map(|p| {
                                        div().font_family(MONO).text_color(t.text3).child(p)
                                    }))
                                    .child(rich(t, &f.detail, t.text2)),
                            )
                        })
                        .when_some(
                            notes.get(i).filter(|_| choice == FindingAction::Decide),
                            |d, note| {
                                let field = note.read(cx).focus_handle(cx);
                                let focused = field.is_focused(window);
                                let empty = note.read(cx).value().trim().is_empty();
                                d.child(
                                    input_frame(t, focused, false, field)
                                        .h(px(30.))
                                        .px(px(8.))
                                        .items_center()
                                        .when(empty && !focused, |d| d.border_color(t.attention))
                                        .child(super::kit::bare_input(note).w_full()),
                                )
                            },
                        )
                        .into_any_element()
                })
                .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .rounded(px(6.))
                .border_1()
                .border_color(t.border)
                .overflow_hidden()
                .children(rows)
                .into_any_element(),
        )
    }
}

fn ask(item: &Raised) -> Option<Ask<'_>> {
    Ask::of(&item.payload)
}

/// A question's options and which of them the stack owner suggested; one of
/// its own words comes first.
fn with_suggestion(options: &[String], answer: Option<&str>) -> (Vec<String>, usize) {
    let answer = answer.unwrap_or_default().trim();
    match matching_option(options, answer) {
        Some(i) => (options.to_vec(), i),
        None => (
            std::iter::once(answer.to_owned())
                .chain(options.iter().cloned())
                .collect(),
            0,
        ),
    }
}

/// The user's choices on a review the stack owner suggested decisions for;
/// `said` are their words, which only Decide takes.
fn review_verdict(findings: &[Finding], choices: &[FindingAction], said: &[String]) -> Verdict {
    let mut same = true;
    let mut out = Vec::with_capacity(findings.len());
    for ((f, &choice), said) in findings.iter().zip(choices).zip(said) {
        let note = (choice == FindingAction::Decide).then(|| said.clone());
        if note.as_deref() == Some("") {
            return Verdict::Unsaid;
        }
        let was = f
            .note
            .as_deref()
            .filter(|_| chosen(f) == FindingAction::Decide);
        same &= choice == chosen(f) && note.as_deref() == was.map(str::trim);
        out.push((choice, note));
    }
    if same {
        Verdict::Keep
    } else {
        Verdict::Change(AskAnswer::Findings(out))
    }
}

impl Focusable for DecisionsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DecisionsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = Tokens::get(cx);
        let this = cx.entity().downgrade();
        let (close, later, ok) = (this.clone(), this.clone(), this);
        let root = frame(&t, 600.)
            .id("decisions-dialog")
            .track_focus(&self.focus)
            .key_context("Dialog")
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.submit(window, cx)))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let key = e.keystroke.key.as_str();
                if key == "escape" {
                    return cx.emit(DismissEvent);
                }
                // In a field these are the field's.
                if !this.focus.is_focused(window) || e.keystroke.modifiers.modified() {
                    return;
                }
                match key {
                    "enter" => this.submit(window, cx),
                    "up" => this.step(-1, window, cx),
                    "down" => this.step(1, window, cx),
                    "left" => this.step_item(-1, window, cx),
                    "right" => this.step_item(1, window, cx),
                    "tab" => this.write(window, cx),
                    _ => {
                        if let Some(n) = key.parse::<usize>().ok().filter(|n| (1..=9).contains(n)) {
                            this.number(n - 1, window, cx);
                        }
                    }
                }
            }))
            .child(div().px(px(20.)).pt(px(16.)).child(header(
                &t,
                "Decisions for you",
                None,
                move |_, cx| {
                    let _ = close.update(cx, |_, cx| cx.emit(DismissEvent));
                },
            )));
        // The last one just went: the dialog is on its way out.
        let Some(item) = self.items.get(self.at).cloned() else {
            return root.into_any_element();
        };
        let (what, why, review) = match ask(&item) {
            Some(Ask::Question(q)) => (
                q.question.clone(),
                q.routed.as_ref().and_then(|r| r.why.clone()),
                None,
            ),
            Some(Ask::Review(r)) => (
                r.summary
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        plural(
                            r.findings.len(),
                            "code review finding",
                            "code review findings",
                        )
                    }),
                r.routed.as_ref().and_then(|r| r.why.clone()),
                Some(r.findings.clone()),
            ),
            None => return root.into_any_element(),
        };
        let choices = match &review {
            Some(findings) => self.findings(&t, findings, window, cx),
            None => self.options(&t, window, cx),
        };
        let verdict = self.verdict(cx);
        let keep = verdict == Some(Verdict::Keep);
        let unsaid = verdict == Some(Verdict::Unsaid);
        root.child(
            div()
                .id("decisions-body")
                .track_scroll(&self.scroll)
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(12.))
                .px(px(20.))
                .pt(px(12.))
                .pb(px(16.))
                .child(self.heading(&t, &item, cx))
                .child(rich(&t, &what, t.text))
                .children(why.filter(|w| !w.trim().is_empty()).map(|why| {
                    div()
                        .flex()
                        .flex_none()
                        .items_start()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(6.))
                        .bg(t.attention_soft)
                        .child(
                            div()
                                .flex_none()
                                .pt(px(2.))
                                .child(icon("layers", 14., t.attention)),
                        )
                        .child(shrink(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .ty(ty::META)
                                        .text_color(t.text2)
                                        .child("Why the stack owner leaves it to you"),
                                )
                                .child(rich(&t, &why, t.text)),
                        ))
                }))
                .children(choices),
        )
        .child(
            footer(
                &t,
                if unsaid {
                    "A finding you decide yourself needs your words."
                } else if keep {
                    "The slot already went on with this."
                } else {
                    "The slot and its stack owner hear your decision, and change what depends on it."
                },
            )
            .child(
                Btn::new("decision-later")
                    .size(Size::S32)
                    .label("Later")
                    .hint("esc")
                    .on_click(move |_, _, cx| {
                        let _ = later.update(cx, |_, cx| cx.emit(DismissEvent));
                    }),
            )
            .child(
                Btn::new("decision-ok")
                    .size(Size::S32)
                    .primary()
                    .label(if keep { "Keep suggestion" } else { "Decide" })
                    .hint("↩")
                    .disabled(unsaid)
                    .on_click(move |_, window, cx| {
                        let _ = ok.update(cx, |this, cx| this.submit(window, cx));
                    }),
            ),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use berth_protocol::FindingLevel;

    use super::*;

    fn finding(choice: FindingAction, note: Option<&str>) -> Finding {
        Finding {
            level: FindingLevel::Mid,
            title: "t".into(),
            detail: "d".into(),
            path: None,
            line: None,
            suggested: FindingAction::Fix,
            choice: Some(choice),
            note: note.map(str::to_owned),
        }
    }

    #[test]
    fn the_suggestion_is_always_a_row() {
        let options = vec!["Postgres — it scales".to_owned(), "SQLite".to_owned()];
        assert_eq!(
            with_suggestion(&options, Some("sqlite")),
            (options.clone(), 1)
        );
        let (rows, at) = with_suggestion(&options, Some("Neither: a flat file"));
        assert_eq!(rows[0], "Neither: a flat file");
        assert_eq!((rows.len(), at), (3, 0));
        assert_eq!(with_suggestion(&[], Some("Yes")), (vec!["Yes".into()], 0));
    }

    #[test]
    fn keeping_a_review_is_choosing_the_same() {
        use FindingAction::{Decide, Dismiss, Fix};
        let findings = [finding(Dismiss, None), finding(Decide, Some("ask first"))];
        let said = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        assert_eq!(
            review_verdict(&findings, &[Dismiss, Decide], &said("", "ask first")),
            Verdict::Keep
        );
        assert_eq!(
            review_verdict(&findings, &[Decide, Decide], &said("", "ask first")),
            Verdict::Unsaid
        );
        // Words left in a field that no longer counts are not sent.
        assert_eq!(
            review_verdict(&findings, &[Fix, Dismiss], &said("later", "ask first")),
            Verdict::Change(AskAnswer::Findings(vec![(Fix, None), (Dismiss, None)]))
        );
    }
}
