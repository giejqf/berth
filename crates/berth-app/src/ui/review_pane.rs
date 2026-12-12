//! Review pane (AGENTS.md §7): read-only diff between two tree snapshots,
//! with presets, a file list, line comments, and "ask agent about this hunk";
//! the workflow's files (`files`); and the agent's code review findings
//! (`findings`). No editing.

mod files;
pub mod findings;

use std::sync::Arc;

use berth_git::FileStatus;
use berth_protocol::DiffPreset;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyContext, ListSizingBehavior, ParentElement as _,
    Render, ScrollHandle, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, relative,
    uniform_list,
};
use gpui_component::input::{InputEvent, InputState};

use self::findings::FindingsView;
use super::RepoState;
use super::diff_view::{CurrentFile, DiffView};
use super::kit::{Btn, Size, TypeExt as _, caption, dot, icon, input_frame, spinner};
use super::nodes::diff_stats;
use crate::backend::{Command, DiffResult};
use crate::keymap::{
    AskAboutHunk, CopyShownFile, FilterFiles, NextChange, NextFile, NextSection, OpenShownFile,
    PostToPr, PrevChange, PrevFile, PrevSection, ToggleFileList, ToggleReview, ToggleReviewSize,
    ToggleZoom,
};
use crate::theme::{MONO, Tokens, ty};

pub struct ReviewPane {
    state: Entity<RepoState>,
    diff: Entity<DiffView>,
    shown: Option<Arc<DiffResult>>,
    filter: Entity<InputState>,
    custom_from: Entity<InputState>,
    custom_to: Entity<InputState>,
    custom_open: bool,
    files_open: bool,
    visible: bool,
    focus: FocusHandle,
    tab: Tab,
    /// The file the Files tab shows (`FileRef.id`); `None` follows the newest.
    file: Option<String>,
    /// Files: the image at its actual size (scrolling) instead of fitted.
    actual_size: bool,
    /// Files: the image shown at full size, the only one kept decoded at it.
    full_image: Option<std::path::PathBuf>,
    strip: ScrollHandle,
    /// The diff's file list, and the file it last scrolled into view.
    file_rows: UniformListScrollHandle,
    file_row_shown: Option<usize>,
    findings: Entity<FindingsView>,
    /// The pane's width as the window lays it out, and whether it is
    /// expanded over the flow.
    width: f32,
    max: bool,
}

/// Split was asked for in a pane too narrow for it: the window widens it.
pub struct Widen;

impl EventEmitter<Widen> for ReviewPane {}

/// What the pane shows: the diff, the workflow's files, or a code review.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Changes,
    Files,
    Findings,
}

/// About how wide text runs in the pane: its width less its 16px sides.
fn text_width(cx: &gpui::App) -> f32 {
    cx.try_global::<super::Berth>()
        .and_then(|b| b.review_width)
        .unwrap_or(super::repo_window::REVIEW_W)
        - 32.
}

impl ReviewPane {
    pub fn new(state: Entity<RepoState>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let diff = cx.new(|cx| DiffView::new(state.clone(), window, cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter…"));
        cx.subscribe_in(&filter, window, |this, input, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                let q = input.read(cx).value().to_string();
                this.diff.update(cx, |d, cx| d.set_filter(&q, cx));
            }
        })
        .detach();
        let custom_from =
            cx.new(|cx| InputState::new(window, cx).placeholder("from: tree SHA or ref"));
        let custom_to = cx.new(|cx| InputState::new(window, cx).placeholder("to: tree SHA or ref"));
        cx.observe(&state, |this, _, cx| this.sync(cx)).detach();
        // The file list follows the file at the top of the diff.
        cx.subscribe(&diff, |_, _, _: &CurrentFile, cx| cx.notify())
            .detach();
        let findings = cx.new(|cx| FindingsView::new(state.clone(), cx));
        let mut this = Self {
            state,
            diff,
            shown: None,
            filter,
            custom_from,
            custom_to,
            custom_open: false,
            files_open: true,
            visible: false,
            focus: cx.focus_handle(),
            tab: Tab::Changes,
            file: None,
            actual_size: false,
            full_image: None,
            strip: ScrollHandle::new(),
            file_rows: UniformListScrollHandle::new(),
            file_row_shown: None,
            findings,
            width: 0.,
            max: false,
        };
        this.sync(cx);
        this
    }

    fn workflow_id(&self, cx: &Context<'_, Self>) -> Option<String> {
        self.state.read(cx).selected_workflow_id()
    }

    /// The window shows or hides the pane; a shown pane keeps its diff loaded.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<'_, Self>) {
        self.visible = visible;
        if visible {
            self.sync(cx);
        }
    }

    /// Request the default diff the first time a workflow is shown.
    pub fn ensure_loaded(&mut self, cx: &mut Context<'_, Self>) {
        let Some(wf) = self.workflow_id(cx) else {
            return;
        };
        let needs = {
            let s = self.state.read(cx);
            !s.diffs.contains_key(&wf)
                && !s.diff_loading.contains_key(&wf)
                && !s.diff_errors.contains_key(&wf)
        };
        if needs {
            self.state
                .update(cx, |s, cx| s.load_diff(&wf, DiffPreset::Section, None, cx));
        }
    }

    /// Show the Files tab, on `file` (a `FileRef.id`) if given.
    pub fn show_file(&mut self, file: Option<String>, cx: &mut Context<'_, Self>) {
        self.tab = Tab::Files;
        if file.is_some() {
            self.file = file;
            self.actual_size = false;
        }
        cx.notify();
    }

    /// Show the Findings tab, on `review` (a `review_id`) if given, else the newest.
    pub fn show_findings(&mut self, review: Option<String>, cx: &mut Context<'_, Self>) {
        self.tab = Tab::Findings;
        self.findings.update(cx, |f, cx| f.show(review, cx));
        cx.notify();
    }

    /// Review decisions that did not go out: the Findings tab unlocks.
    pub fn unsend(&mut self, review_id: &str, cx: &mut Context<'_, Self>) {
        self.findings.update(cx, |f, cx| f.unsend(review_id, cx));
    }

    /// Take the keys, unless something in the pane has them: the diff on
    /// Changes, the pane itself on Files, the findings on Findings.
    pub fn take_focus(&self, window: &mut Window, cx: &mut gpui::App) {
        if self.focus.contains_focused(window, cx) {
            return;
        }
        let f = match self.tab {
            Tab::Changes => self.diff.read(cx).focus_handle(cx),
            Tab::Files => self.focus.clone(),
            Tab::Findings => self.findings_focus(cx),
        };
        window.focus(&f, cx);
    }

    /// What takes the keys on the Findings tab.
    pub fn findings_focus(&self, cx: &gpui::App) -> FocusHandle {
        self.findings.read(cx).focus_handle(cx)
    }

    pub fn load(&mut self, preset: DiffPreset, section: Option<u32>, cx: &mut Context<'_, Self>) {
        self.tab = Tab::Changes;
        self.custom_open = false;
        if let Some(wf) = self.workflow_id(cx) {
            self.state
                .update(cx, |s, cx| s.load_diff(&wf, preset, section, cx));
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let Some(wf) = self.workflow_id(cx) else {
            return;
        };
        let (preset, section) = self
            .state
            .read(cx)
            .review_preset
            .get(&wf)
            .copied()
            .unwrap_or((DiffPreset::Section, None));
        self.load(preset, section, cx);
    }

    /// The window's layout: the pane's width, and whether it is expanded.
    pub fn set_layout(&mut self, width: f32, max: bool, cx: &mut Context<'_, Self>) {
        if (width - self.width).abs() < 0.5 && max == self.max {
            return;
        }
        self.width = width;
        self.max = max;
        self.diff.update(cx, |d, cx| d.set_width(width, cx));
        cx.notify();
    }

    /// ⌘⇧U: unified or split, as shown.
    pub fn toggle_mode(&mut self, cx: &mut Context<'_, Self>) {
        let split = !self.diff.read(cx).splits();
        self.set_mode(split, cx);
    }

    /// Split widens a pane too narrow for it.
    fn set_mode(&mut self, split: bool, cx: &mut Context<'_, Self>) {
        self.diff.update(cx, |d, cx| d.set_split(split, cx));
        if split && !self.diff.read(cx).has_room() {
            cx.emit(Widen);
        }
        cx.notify();
    }

    pub fn next_change(&mut self, cx: &mut Context<'_, Self>) {
        self.diff.update(cx, |d, cx| d.jump_change(true, cx));
    }

    pub fn prev_change(&mut self, cx: &mut Context<'_, Self>) {
        self.diff.update(cx, |d, cx| d.jump_change(false, cx));
    }

    fn step_section(&mut self, delta: i64, cx: &mut Context<'_, Self>) {
        let Some(d) = self.shown.clone() else {
            return;
        };
        let max = d.sections.iter().copied().max().unwrap_or(1);
        let cur = i64::from(d.section.unwrap_or(max));
        let next = (cur + delta).clamp(1, i64::from(max));
        if next != cur {
            self.load(DiffPreset::Section, u32::try_from(next).ok(), cx);
        }
    }

    /// Follow the repo state (any change to it). Only a shown pane takes a
    /// new diff, and lays out again only for what changed.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        if !self.visible {
            return;
        }
        self.ensure_loaded(cx);
        let current = self
            .workflow_id(cx)
            .and_then(|wf| self.state.read(cx).diffs.get(&wf).cloned());
        let same = match (&self.shown, &current) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.shown = current.clone();
            self.diff.update(cx, |d, cx| d.show(current, cx));
        } else {
            // Comments, viewed files or files' text may have changed.
            self.diff.update(cx, DiffView::refresh);
        }
        cx.notify();
    }

    /// The file list's rows in `range`: what happened to the file, its name
    /// and folder, the comments not sent yet, +/−, and whether it was viewed.
    fn file_rows(
        &self,
        range: std::ops::Range<usize>,
        cx: &mut Context<'_, Self>,
    ) -> Vec<AnyElement> {
        let t = Tokens::get(cx);
        let diff = self.diff.read(cx);
        let (files, current_file) = (diff.shared_diff(), diff.current_file());
        let viewed: Vec<bool> = range.clone().map(|i| diff.file_viewed(i, cx)).collect();
        let state = self.state.read(cx);
        let comments = state
            .selected_workflow_id()
            .and_then(|w| state.comments.get(&w).cloned())
            .unwrap_or_default();
        let last = files.files.len().saturating_sub(1);
        let first = range.start;
        range
            .filter_map(|i| files.files.get(i).map(|f| (i, f)))
            .map(|(i, f)| {
                let path = f.display_path().to_owned();
                let unsent = comments
                    .iter()
                    .filter(|c| c.path == path && c.sent_in_node.is_none())
                    .count();
                let active = current_file == Some(i);
                let seen = viewed.get(i - first).copied().unwrap_or(false);
                let (dir, name) = match path.rsplit_once('/') {
                    Some((d, n)) => (Some(d.to_owned()), n.to_owned()),
                    None => (None, path.clone()),
                };
                let (letter, color, what) = match f.status {
                    FileStatus::Added => ("A", t.done, "Added"),
                    FileStatus::Deleted => ("D", t.danger, "Deleted"),
                    FileStatus::Renamed { .. } => ("R", t.accent, "Renamed"),
                    FileStatus::Copied { .. } => ("C", t.accent, "Copied"),
                    FileStatus::Modified | FileStatus::ModeChanged => ("M", t.attention, "Changed"),
                };
                let hover = t.raised;
                let row = div()
                    .id(SharedString::from(format!("file-row-{i}")))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .font_family(MONO)
                    .text_size(px(12.))
                    .when(active, |d| d.bg(t.raised))
                    .when(!active, |d| d.hover(move |s| s.bg(hover)))
                    .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(what).build(w, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.diff.update(cx, |d, cx| d.reveal_file(i, cx));
                    }))
                    .child(
                        div()
                            .w(px(10.))
                            .flex_none()
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(letter),
                    )
                    // The name first; its folder after it, losing its start.
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(8.))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_color(if seen {
                                        t.text3
                                    } else if active {
                                        t.text
                                    } else {
                                        t.text2
                                    })
                                    .child(name),
                            )
                            .children(dir.map(|d| {
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis_start()
                                    .whitespace_nowrap()
                                    .font_family(crate::theme::SANS)
                                    .text_size(px(11.))
                                    .text_color(t.text3)
                                    .child(d)
                            })),
                    )
                    .when(unsent > 0, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(4.))
                                .font_family(crate::theme::SANS)
                                .text_color(t.text2)
                                .child(dot(6., t.attention))
                                .child(unsent.to_string()),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_color(if seen { t.text3 } else { t.done })
                            .child(format!("+{}", f.additions())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(if f.deletions() == 0 || seen {
                                t.text3
                            } else {
                                t.danger
                            })
                            .child(format!("−{}", f.deletions())),
                    )
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .flex()
                            .justify_center()
                            .when(seen, |d| d.child(icon("check-bold", 12., t.done))),
                    );
                // Rows 1px apart (a uniform list has no gap of its own).
                div()
                    .when(i < last, |d| d.pb(px(1.)))
                    .child(row)
                    .into_any_element()
            })
            .collect()
    }

    fn post(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(wf) = self.workflow_id(cx) {
            self.state
                .read(cx)
                .backend
                .send(Command::PostCommentsToPr { workflow_id: wf });
        }
    }
}

impl Focusable for ReviewPane {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ReviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = Tokens::get(cx);
        let on_files = self.tab == Tab::Files;
        let on_findings = self.tab == Tab::Findings;
        // Neither shows the diff's controls.
        let off_diff = on_files || on_findings;
        let files_body = on_files.then(|| self.files_body(&t, window, cx));
        let state = self.state.read(cx);
        let file_count = state
            .selected_view()
            .map_or(0, |v| files::workflow_files(&v).len());
        // The Findings tab shows once the agent presented a review: the newest
        // one's count, with the attention dot while it waits on you.
        let (finding_count, findings_waiting) = state.selected_view().map_or((None, false), |v| {
            let count = findings::reviews(&v).last().map(|(_, r)| r.findings.len());
            (count, v.pending_review().is_some())
        });
        let wf = state.selected_workflow_id();
        let loading = wf
            .as_ref()
            .is_some_and(|w| state.diff_loading.contains_key(w));
        let error = wf.as_ref().and_then(|w| state.diff_errors.get(w).cloned());
        let (preset, _) = wf
            .as_ref()
            .and_then(|w| state.review_preset.get(w).copied())
            .unwrap_or((DiffPreset::Section, None));
        let all_comments = wf
            .as_ref()
            .and_then(|w| state.comments.get(w).cloned())
            .unwrap_or_default();
        let pending = all_comments
            .iter()
            .filter(|c| c.sent_in_node.is_none())
            .count();
        let sent = all_comments
            .iter()
            .filter(|c| c.sent_in_node.is_some() && !c.posted_to_pr)
            .count();
        let posted = all_comments.iter().filter(|c| c.posted_to_pr).count();
        // "Post N to PR" posts every comment not on the PR yet (sent ones too).
        let unposted = all_comments.iter().filter(|c| !c.posted_to_pr).count();
        let shown = self.shown.clone();
        let (split, room) = (self.diff.read(cx).splits(), self.diff.read(cx).has_room());
        let current_file = self.diff.read(cx).current_file();
        let (viewed, _) = self.diff.read(cx).viewed_count(cx);
        let diff = self.diff.read(cx).shared_diff();
        let files = &diff.files;

        // ---- header ----
        let seg = |id: &'static str,
                   ico: &'static str,
                   active: bool,
                   tip: &'static str,
                   left_border: bool| {
            let hover = t.raised;
            div()
                .id(id)
                .w(px(28.))
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(left_border, |d| {
                    d.border_l_1().border_color(t.border_strong)
                })
                .when(active, |d| d.bg(t.raised))
                .when(!active, |d| d.hover(move |s| s.bg(hover)))
                .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
                .child(icon(ico, 14., if active { t.text } else { t.text2 }))
        };
        // Changes | Files, as the pane's title.
        let title_tab = |id: &'static str, label: &'static str, count: Option<usize>, on: bool| {
            let hover = t.text2;
            div()
                .id(id)
                .flex()
                .flex_none()
                .whitespace_nowrap()
                .items_baseline()
                .gap(px(6.))
                .ty(ty::TITLE)
                .semibold()
                .cursor_pointer()
                .when(on, |d| d.text_color(t.text))
                .when(!on, |d| {
                    d.text_color(t.text3).hover(move |s| s.text_color(hover))
                })
                .child(label)
                .when_some(count, |d, n| {
                    d.child(
                        div()
                            .ty(ty::META)
                            .font_weight(gpui::FontWeight::NORMAL)
                            .text_color(t.text3)
                            .child(n.to_string()),
                    )
                })
        };
        let mut row1 = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(
                title_tab("tab-changes", "Changes", None, !off_diff).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.tab = Tab::Changes;
                        cx.notify();
                    },
                )),
            )
            .child(
                title_tab(
                    "tab-files",
                    "Files",
                    (file_count > 0).then_some(file_count),
                    on_files,
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_file(None, cx))),
            )
            .when_some(finding_count, |d, n| {
                d.child(
                    title_tab("tab-findings", "Findings", Some(n), on_findings)
                        .when(findings_waiting, |d| d.child(dot(6., t.attention)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_findings(None, cx);
                            let f = this.findings_focus(cx);
                            window.focus(&f, cx);
                        })),
                )
            });
        if let Some(d) = shown.as_ref().filter(|_| !off_diff) {
            // The first thing to go when the pane is narrow.
            row1 = row1.child(div().min_w_0().overflow_hidden().whitespace_nowrap().child(
                diff_stats(&t, d.stats.files, d.stats.additions, d.stats.deletions),
            ));
        }
        row1 = row1
            .child(div().flex_1())
            .when(!off_diff, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .border_1()
                        .border_color(t.border_strong)
                        .rounded(px(6.))
                        .overflow_hidden()
                        .child(
                            seg("mode-unified", "unified", !split, "Unified  ⌘⇧U", false).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if split {
                                        this.set_mode(false, cx);
                                    }
                                }),
                            ),
                        )
                        .child(
                            seg(
                                "mode-split",
                                "split",
                                split,
                                if room {
                                    "Split  ⌘⇧U"
                                } else {
                                    "Split: widens the pane  ⌘⇧U"
                                },
                                true,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if !split {
                                        this.set_mode(true, cx);
                                    }
                                },
                            )),
                        ),
                )
            })
            .child(
                Btn::new("expand-review")
                    .ghost()
                    .icon(if self.max { "minimize" } else { "maximize" }, 15.)
                    .tooltip(if self.max {
                        "Back beside the flow  ⌘⇧E"
                    } else {
                        "Expand over the flow  ⌘⇧E"
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleReviewSize), cx);
                    }),
            )
            .child(
                Btn::new("close-review")
                    .ghost()
                    .icon("x", 16.)
                    .tooltip("Close review pane  ⌘\\")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleReview), cx)),
            );

        let tab =
            |id: &'static str, label: &'static str, p: DiffPreset, cx: &mut Context<'_, Self>| {
                let active = preset == p;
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
                    .when(active, |d| d.bg(t.win).text_color(t.text).medium())
                    .when(!active, |d| {
                        d.text_color(t.text2).hover(move |s| s.text_color(hover))
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if p == DiffPreset::Custom {
                            this.custom_open = !this.custom_open;
                            cx.notify();
                        } else {
                            this.load(p, None, cx);
                        }
                    }))
            };
        // The section stepper goes under the presets when they don't fit.
        let mut row2 = div().flex().flex_wrap().items_center().gap(px(8.)).child(
            div()
                .flex()
                .gap(px(2.))
                .p(px(2.))
                .bg(t.raised)
                .rounded(px(6.))
                .child(tab("preset-section", "Section", DiffPreset::Section, cx))
                .child(tab("preset-workflow", "Workflow", DiffPreset::Workflow, cx))
                .child(tab("preset-branch", "Branch", DiffPreset::Branch, cx))
                .child(tab("preset-custom", "Custom…", DiffPreset::Custom, cx)),
        );
        if let Some(d) = shown
            .as_ref()
            .filter(|d| d.request.preset == DiffPreset::Section)
        {
            let max = d.sections.iter().copied().max().unwrap_or(1);
            let n = d.section.unwrap_or(max);
            row2 = row2.child(
                div()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .ty(ty::META)
                    .text_color(t.text2)
                    .child(
                        Btn::new("section-prev")
                            .ghost()
                            .size(Size::S24)
                            .icon("chevron-left", 14.)
                            .tooltip("Previous section  ⌘[")
                            .disabled(n <= 1)
                            .on_click(cx.listener(|this, _, _, cx| this.step_section(-1, cx))),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .child(format!("Section {n} of {max}")),
                    )
                    .child(
                        Btn::new("section-next")
                            .ghost()
                            .size(Size::S24)
                            .icon("chevron-right", 14.)
                            .tooltip("Next section  ⌘]")
                            .disabled(n >= max)
                            .on_click(cx.listener(|this, _, _, cx| this.step_section(1, cx))),
                    ),
            );
        }
        let custom = self.custom_open.then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    input_frame(&t, false, false, self.custom_from.read(cx).focus_handle(cx))
                        .h(px(28.))
                        .px(px(8.))
                        .flex_1()
                        .items_center()
                        .child(super::kit::bare_input(&self.custom_from)),
                )
                .child(
                    input_frame(&t, false, false, self.custom_to.read(cx).focus_handle(cx))
                        .h(px(28.))
                        .px(px(8.))
                        .flex_1()
                        .items_center()
                        .child(super::kit::bare_input(&self.custom_to)),
                )
                .child(
                    Btn::new("custom-go")
                        .primary()
                        .label("Show")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let (a, b) = (
                                this.custom_from.read(cx).value().trim().to_owned(),
                                this.custom_to.read(cx).value().trim().to_owned(),
                            );
                            if let (false, false, Some(wf)) =
                                (a.is_empty(), b.is_empty(), this.workflow_id(cx))
                            {
                                this.custom_open = false;
                                this.state
                                    .update(cx, |s, cx| s.load_custom_diff(&wf, a, b, cx));
                            }
                        })),
                )
        });
        let header = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(16.))
            .pt(px(12.))
            .pb(px(10.))
            .border_b_1()
            .border_color(t.border)
            .child(row1)
            .when(!off_diff, |d| d.child(row2).children(custom));

        // ---- files ----
        // A long list keeps to a third of the pane and scrolls, so the diff
        // stays in view; its header folds it away (⌘⇧F) and back.
        let filter_focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let open = self.files_open;
        if current_file != self.file_row_shown {
            self.file_row_shown = current_file;
            if let Some(i) = current_file {
                self.file_rows.scroll_to_item(i, ScrollStrategy::Nearest);
            }
        }
        // Only the rows in view are built: a large change has many files.
        let file_rows = uniform_list(
            "file-rows",
            files.len(),
            cx.processor(|this, range, _, cx| this.file_rows(range, cx)),
        )
        .track_scroll(&self.file_rows)
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .flex_1()
        .min_h_0();
        let file_list = div()
            .flex()
            .flex_col()
            .flex_none()
            .max_h(relative(0.35))
            .px(px(8.))
            .pt(px(8.))
            .pb(px(if open { 6. } else { 2. }))
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(30.))
                    .pl(px(4.))
                    .pr(px(8.))
                    .pb(px(if open { 4. } else { 0. }))
                    .child(
                        div()
                            .id("file-list-toggle")
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h_full()
                            .px(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|s| s.bg(t.raised))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files_open = !this.files_open;
                                cx.notify();
                            }))
                            .child(icon(
                                if open {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                },
                                12.,
                                t.text3,
                            ))
                            .child(caption("Files", t.text3))
                            .child(
                                div()
                                    .ty(ty::META)
                                    .text_color(t.text3)
                                    .whitespace_nowrap()
                                    .child(if viewed > 0 {
                                        format!("{} · {viewed} viewed", files.len())
                                    } else {
                                        files.len().to_string()
                                    }),
                            ),
                    )
                    .when(open, |d| {
                        d.child(
                            div().ml_auto().w(px(158.)).child(
                                input_frame(
                                    &t,
                                    filter_focused,
                                    false,
                                    self.filter.read(cx).focus_handle(cx),
                                )
                                .border_color(if filter_focused { t.accent } else { t.border })
                                .rounded(px(4.))
                                .h(px(24.))
                                .px(px(8.))
                                .items_center()
                                .text_size(px(12.))
                                .child(super::kit::bare_input(&self.filter).text_size(px(12.))),
                            ),
                        )
                    }),
            );
        // Settled on nothing to act on (nothing to review yet, or no changes),
        // without comments: the footer's keys and Post have nothing to do.
        let quiet = files.is_empty() && all_comments.is_empty() && (error.is_some() || !loading);
        // ---- body ----
        let body = if let Some(files) = files_body {
            files
        } else if on_findings {
            div()
                .flex_1()
                .min_h_0()
                .child(self.findings.clone())
                .into_any_element()
        } else if let Some(e) = error {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .ty(ty::META)
                .text_color(if e.pending { t.text3 } else { t.danger })
                .child(super::kit::shrink(e.message).text_center())
                .into_any_element()
        } else if shown.is_none() || (loading && files.is_empty()) {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .ty(ty::META)
                .text_color(t.text3)
                .child(spinner("diff-spin", 12, t.accent))
                .child("Computing diff…")
                .into_any_element()
        } else if files.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .ty(ty::META)
                .text_color(t.text3)
                .child("No changes in this range.")
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(self.diff.clone())
                .into_any_element()
        };

        // ---- footer ----
        let left = if on_files {
            files::hints(&t, self.shown_opener(cx))
        } else if all_comments.is_empty() {
            div().child(super::kit::keyed(
                &[
                    "",
                    "C",
                    " comments on a line · ",
                    "J K",
                    " changes · ",
                    "N P",
                    " files · ",
                    "V",
                    " viewed",
                ],
                t.text3,
            ))
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(pending > 0, |d| d.child(dot(8., t.attention)))
                .child(super::kit::shrink(format!(
                    "{pending} pending · {sent} sent · {posted} posted"
                )))
        };
        // The buttons go under the hint when the pane is too narrow for both.
        let footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .pl(px(16.))
            .pr(px(12.))
            .py(px(8.))
            .border_t_1()
            .border_color(t.border)
            .ty(ty::META)
            .text_color(t.text3)
            .child(left.flex_1().min_w(px(160.)))
            .when(!on_files, |d| {
                d.child(div().flex().gap(px(10.)).ml_auto().child({
                    let b = Btn::new("post-pr")
                        .size(Size::S26)
                        .label(if unposted > 0 {
                            format!("Post {unposted} to PR")
                        } else {
                            "Post to PR".to_owned()
                        })
                        .disabled(unposted == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.post(cx)));
                    if unposted > 0 {
                        b.icon("pr-medium", 12.)
                    } else {
                        b
                    }
                }))
            });

        let mut context = KeyContext::new_with_defaults();
        context.add("ReviewPane");
        if on_files {
            context.add("ReviewFiles");
        }
        div()
            .id("review-pane")
            .track_focus(&self.focus)
            .key_context(context)
            .on_action(cx.listener(|this, _: &NextFile, _, cx| this.step_file(1, cx)))
            .on_action(cx.listener(|this, _: &PrevFile, _, cx| this.step_file(-1, cx)))
            .on_action(cx.listener(|this, _: &ToggleZoom, _, cx| this.toggle_zoom(cx)))
            .on_action(cx.listener(|this, _: &OpenShownFile, _, cx| this.open_file(cx)))
            .on_action(cx.listener(|this, _: &CopyShownFile, window, cx| {
                this.copy_shown(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| this.next_change(cx)))
            .on_action(cx.listener(|this, _: &PrevChange, _, cx| this.prev_change(cx)))
            .on_action(cx.listener(|this, _: &NextSection, _, cx| this.step_section(1, cx)))
            .on_action(cx.listener(|this, _: &PrevSection, _, cx| this.step_section(-1, cx)))
            .on_action(cx.listener(|this, _: &FilterFiles, window, cx| {
                this.files_open = true;
                this.filter.update(cx, |i, cx| i.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleFileList, _, cx| {
                this.files_open = !this.files_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &AskAboutHunk, _, cx| {
                this.diff.update(cx, DiffView::ask_about_hunk);
            }))
            .on_action(cx.listener(|this, _: &PostToPr, _, cx| this.post(cx)))
            .on_click(cx.listener(|this, _, window, cx| this.take_focus(window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.rail)
            .border_l_1()
            .border_color(t.border)
            .child(header)
            .when(!off_diff && !files.is_empty(), |d| {
                d.child(file_list.when(open, |d| d.child(file_rows)))
            })
            .child(body)
            // The Findings tab has its own footer (Send).
            .when(!on_findings && (on_files || !quiet), |d| d.child(footer))
    }
}
