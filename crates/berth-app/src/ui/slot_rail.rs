//! Left rail: two lists of the repo's slots, side by side in its header.
//! **Slots**: those on their own, grouped by what they need (Needs you,
//! Working, Ready to review, TODO, Done). **Fleets**: each stack owner with
//! the slots it manages indented under it, which fold away under it. Archived
//! slots are at the foot of either, folded until opened. Then the command palette button, and a 56px
//! collapsed strip of both lists, used when the review pane needs the room.
//! Lines link slots made from one another, or whose agents talked, and a
//! stack owner to its slots (`slot_links`).

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;
use std::time::Instant;

use berth_core::{FleetMember, ManualStatus, SlotState, WorkflowState};
use berth_protocol::OutcomeKind;
use gpui::{
    AnyElement, App, AppContext as _, BoxShadow, Context, Div, Entity, FocusHandle, Focusable,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _,
    Transformation, Window, div, point, prelude::FluentBuilder as _, px, radians,
};
use gpui_base::motion::MotionReveal;
use gpui_component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;

use super::RepoState;
use super::fleet::go_to;
use super::kit::{
    Btn, Size, TypeExt as _, ago, caption, count_badge, dot, dur, icon, now_ms, plural,
    slot_number, spinner,
};
use super::motion;
use super::repo_state::{
    RailGroup, RailTab, decisions, fleet_of, manual_status, needs_user, rail_group, rail_tab,
    replied_to_owner, state_group, status_locked,
};
use super::slot_links::{self, Branch, Tiles};
use super::windows::{DragChip, Dragged, SlotDrag, WindowDrag};
use crate::backend::SlotEntry;
use crate::keymap::{
    ClearStatus, CommandPalette, DestroySlot, FoldFleet, FoldFleets, JoinFleet, LeaveFleet,
    MarkArchived, MarkDone, MarkNeedsYou, MarkReview, MarkTodo, MoveSlotToNewWindow, NewFleet,
    NewWorkflow, NewWorkflowHere, OpenHistory, RailFleets, RailNext, RailOpen, RailPrev, RailSlots,
    RenameSlot, ToggleRail, ToggleStackOwner,
};
use crate::theme::{Tokens, ty};

/// Width of the collapsed strip, as rendered.
pub const STRIP_W: f32 = 57.;
/// How far a stack owner's slots stand in from it, in the Fleets list.
const NEST: f32 = 22.;
/// Between the rail's rows.
const ROW_GAP: f32 = 2.;

pub struct SlotRail {
    state: Entity<RepoState>,
    focus: FocusHandle,
    /// Each slot's group at the last update, and when a slot last moved into
    /// a group that wants the user (its row flashes once).
    groups: HashMap<String, RailGroup>,
    moved: HashMap<String, (RailGroup, Instant)>,
    /// The row under the pointer: its links stand out, as the selected one's.
    hovered: Option<String>,
}

impl SlotRail {
    pub fn new(state: Entity<RepoState>, cx: &mut Context<'_, Self>) -> Self {
        cx.observe(&state, |this, _, cx| {
            this.track(cx);
            cx.notify();
        })
        .detach();
        let mut this = Self {
            state,
            focus: cx.focus_handle(),
            groups: HashMap::new(),
            moved: HashMap::new(),
            hovered: None,
        };
        this.track(cx);
        this
    }

    fn track(&mut self, cx: &App) {
        let s = self.state.read(cx);
        let mut groups = HashMap::new();
        for entry in s.rail_order() {
            let group = rail_group(entry);
            let was = self.groups.get(&entry.slot.id).copied();
            if was.is_some_and(|w| w != group) && group != RailGroup::Working {
                self.moved
                    .insert(entry.slot.id.clone(), (group, Instant::now()));
            }
            groups.insert(entry.slot.id.clone(), group);
        }
        self.moved.retain(|id, (_, at)| {
            groups.contains_key(id) && at.elapsed() < motion::scaled(motion::FLASH)
        });
        // A row that left with its list, or folded away, no longer hears the
        // pointer leave.
        self.hovered = self.hovered.take().filter(|id| {
            s.rail_shown()
                .iter()
                .any(|e| e.slot.id == *id && rail_tab(e) == s.rail_tab)
        });
        self.groups = groups;
    }
}

impl Focusable for SlotRail {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// What a slot is called: the name the user gave it, else [`default_title`].
pub fn slot_title(entry: &SlotEntry) -> String {
    entry
        .slot
        .custom_name
        .clone()
        .unwrap_or_else(|| default_title(entry))
}

/// A slot's title without a custom name: its workflow's, else its own name.
pub fn default_title(entry: &SlotEntry) -> String {
    entry
        .workflow
        .as_ref()
        .map_or_else(|| entry.slot.name.clone(), |w| w.origin.title.clone())
}

/// The rail's two lines for a slot.
pub fn rail_lines(entry: &SlotEntry, state: &RepoState) -> (String, String) {
    let title = slot_title(entry);
    let f = &entry.facts;
    let sub = match (entry.slot.state, entry.workflow.as_ref()) {
        // `slot.sh status` may say what the environment is still doing.
        (SlotState::Creating, _) => match entry.slot.state_detail.as_deref() {
            Some(d) => format!("Creating slot… · {}", d.lines().next().unwrap_or(d)),
            None => "Creating slot…".to_owned(),
        },
        (SlotState::Destroying, _) => "Destroying slot…".to_owned(),
        (SlotState::Failed, _) => format!(
            "Slot failed{}",
            entry
                .slot
                .state_detail
                .as_deref()
                .map(|d| format!(" · {}", d.lines().next().unwrap_or(d)))
                .unwrap_or_default()
        ),
        (_, Some(w))
            if f.held_message.is_some()
                && !matches!(w.state, WorkflowState::Running | WorkflowState::Starting) =>
        {
            let (at, name, slot) = f.held_message.clone().unwrap_or_default();
            // By its number while the slot is there: short, and what the rail shows.
            let from = state
                .repo_slots
                .iter()
                .find(|e| e.slot.id == slot && e.slot.number > 0)
                .map_or(name, |e| format!("slot {}", e.slot.number));
            format!("Message from {from} · {}", ago(at))
        }
        (_, Some(w)) => match w.state {
            // With its stack owner, not with the user (ADR 0043).
            WorkflowState::AwaitingAnswer if f.with_owner => match (f.review, f.question_at) {
                (Some((at, n)), _) => format!(
                    "{} with the owner · {}",
                    plural(n, "finding", "findings"),
                    ago(at)
                ),
                (None, Some(at)) => format!("Asked the owner · {}", ago(at)),
                (None, None) => "Asked the owner".to_owned(),
            },
            WorkflowState::AwaitingAnswer => match (f.review, f.question_at) {
                (Some((at, n)), _) => format!(
                    "Review: {} to decide · {}",
                    plural(n, "finding", "findings"),
                    ago(at)
                ),
                (None, Some(at)) => format!("Asked a question · {}", ago(at)),
                (None, None) => "Asked a question".to_owned(),
            },
            WorkflowState::Running | WorkflowState::Starting => match state.activity.get(&w.id) {
                Some(a) => format!("{} · {}", a.headline(), dur(now_ms() - a.started_at)),
                None => match f.last_round_at {
                    Some(at) => format!("Working · {}", dur(now_ms() - at)),
                    None => "Starting…".to_owned(),
                },
            },
            WorkflowState::Idle | WorkflowState::Closed if decisions(entry) > 0 => {
                plural(decisions(entry), "decision for you", "decisions for you")
            }
            WorkflowState::Idle if entry.fleet.at_work() > 0 => {
                format!(
                    "Waiting on {}",
                    plural(entry.fleet.at_work(), "slot", "slots")
                )
            }
            WorkflowState::Idle => match (f.reply_at, f.summary_at) {
                (Some(at), _) if replied_to_owner(entry) => {
                    format!("Replied to the owner · {}", ago(at))
                }
                (Some(at), _) => format!("Replied · {}", ago(at)),
                (None, Some(at)) => format!(
                    "Section {} ready · {}",
                    w.section_no.saturating_sub(1).max(1),
                    ago(at)
                ),
                (None, None) => "Your turn".to_owned(),
            },
            WorkflowState::Closed => {
                let what = match f.outcome.as_ref().map(|o| (o.kind, o.r#ref.as_str())) {
                    Some((OutcomeKind::Commit, _)) => "Committed".to_owned(),
                    Some((OutcomeKind::Pr, r)) => match r.rsplit('/').next() {
                        Some(n) if n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty() => {
                            format!("PR #{n}")
                        }
                        _ => "PR opened".to_owned(),
                    },
                    Some((OutcomeKind::Branch, _)) => "Branch ready".to_owned(),
                    Some((OutcomeKind::ClaudeArtifact, _)) => "Artifact published".to_owned(),
                    Some((OutcomeKind::None, _)) | None => "Closed".to_owned(),
                };
                if let Some(status) = state.pulls.get(&w.id).and_then(|p| p.headline()) {
                    return (title, format!("{what} · {status}"));
                }
                let n = f.outcome.as_ref().map_or(0, |o| o.follow_ups.len());
                if n > 0 {
                    format!("{what} · {}", plural(n, "follow-up", "follow-ups"))
                } else {
                    format!("{what} · {}", entry.slot.slot_type)
                }
            }
        },
        (_, None) => format!("No workflow · {}", entry.slot.slot_type),
    };
    (title, sub)
}

/// The conversation's status by hand (TODO, Needs you, Ready to review,
/// Done, Archived), the one set checked, and Automatic: what its state says.
/// All of it off while the slot's agent is busy.
pub fn status_menu(menu: PopupMenu, entry: &SlotEntry) -> PopupMenu {
    let locked = status_locked(entry).is_some();
    let manual = manual_status(entry);
    let mut menu = menu;
    for (status, action) in [
        (
            ManualStatus::Todo,
            Box::new(MarkTodo) as Box<dyn gpui::Action>,
        ),
        (ManualStatus::NeedsYou, Box::new(MarkNeedsYou)),
        (ManualStatus::Review, Box::new(MarkReview)),
        (ManualStatus::Done, Box::new(MarkDone)),
        (ManualStatus::Archived, Box::new(MarkArchived)),
    ] {
        menu = menu.menu_with_check_and_disabled(
            status.label(),
            manual == Some(status),
            action,
            locked,
        );
    }
    menu.separator().menu_with_check_and_disabled(
        format!("Automatic · {}", state_group(entry).label()),
        manual.is_none(),
        Box::new(ClearStatus),
        locked,
    )
}

/// The slot's part in a fleet (ADR 0043): becoming a stack owner, joining
/// one's fleet (`owners`, their slot ids and names), or leaving. And folding
/// the fleet in the rail, when it can (`folded`: it is).
fn fleet_menu(
    menu: PopupMenu,
    entry: &SlotEntry,
    owners: &[(String, String)],
    folded: Option<bool>,
) -> PopupMenu {
    let role = &entry.fleet.role;
    let no = (!berth_core::fleet::supports(entry.facts.agent))
        .then(|| berth_core::fleet::unsupported(entry.facts.agent));
    let mut menu = menu.menu_with_check_and_disabled(
        "Stack owner",
        role.is_owner(),
        Box::new(ToggleStackOwner),
        !role.is_owner() && (no.is_some() || role.owner().is_some()),
    );
    if !role.is_owner() {
        for (id, name) in owners {
            let here = role.owner() == Some(id.as_str());
            menu = menu.menu_with_check_and_disabled(
                format!("Managed by {name}"),
                here,
                if here {
                    Box::new(LeaveFleet) as Box<dyn gpui::Action>
                } else {
                    Box::new(JoinFleet(id.clone()))
                },
                no.is_some() && !here,
            );
        }
    }
    if let Some(folded) = folded {
        menu = menu
            .separator()
            .menu(
                if folded {
                    "Expand the fleet"
                } else {
                    "Collapse the fleet"
                },
                Box::new(FoldFleet),
            )
            .menu("Collapse or expand every fleet", Box::new(FoldFleets));
    }
    match no {
        Some(why) => menu.separator().label(why),
        None => menu,
    }
}

/// A stack owner's fold, at the end of its row: a click folds its fleet to
/// the row alone, or opens it (⌥-click: every fleet). Folded, it says how
/// many slots are under it, with a dot when one out of sight waits for the
/// user. The chevron is `turn` radians on its way down.
fn fleet_fold(
    t: &Tokens,
    owner: &SlotEntry,
    slots: usize,
    waiting: usize,
    turn: f32,
    state: &Entity<RepoState>,
) -> impl IntoElement {
    let (id, folded, state) = (owner.slot.id.clone(), owner.folded, state.clone());
    let group = SharedString::from(format!("fleet-fold-{id}"));
    let (text3, text2, hover) = (t.text3, t.text2, t.border);
    let mut tip = if folded {
        format!("Show its {}  Space", plural(slots, "slot", "slots"))
    } else {
        "Collapse the fleet  Space".to_owned()
    };
    if folded && waiting > 0 {
        tip.push_str(&format!(
            "\n{}",
            plural(waiting, "slot needs you", "slots need you")
        ));
    }
    tip.push_str("\n⌥-click for every fleet");
    let tip = SharedString::from(tip);
    div()
        .id(group.clone())
        .group(group.clone())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(px(20.))
        .px(px(4.))
        // Close to the title; the chevron ends where the rows' text does.
        .ml(px(-6.))
        .mr(px(-4.))
        .rounded(px(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        // The row under it is neither selected nor dragged.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |e, _, cx| {
            cx.stop_propagation();
            let id = id.clone();
            state.update(cx, |s, cx| {
                if e.modifiers().alt {
                    s.toggle_fleets(cx);
                } else {
                    s.fold_fleets(vec![id], !folded, cx);
                }
            });
        })
        .when(folded && waiting > 0, |d| d.child(dot(6., t.attention)))
        .when(folded, |d| {
            d.child(
                div()
                    .ty(ty::META)
                    .text_color(text3)
                    .group_hover(group.clone(), move |s| s.text_color(text2))
                    .child(slots.to_string()),
            )
        })
        .child(
            icon("chevron-right", 12., text3)
                .with_transformation(Transformation::rotate(radians(turn)))
                .group_hover(group, move |s| s.text_color(text2)),
        )
}

/// How far a fleet is open: its rows' share of their height (0–1), whether
/// that is on its way, and its chevron's turn.
#[derive(Clone, Copy)]
struct Fold {
    open: f32,
    moving: bool,
    turn: f32,
}

/// The color of a slot's mark (for the chip a dragged slot shows).
fn status_color(t: &Tokens, entry: &SlotEntry) -> Hsla {
    if entry.slot.state == SlotState::Failed {
        return t.danger;
    }
    match rail_group(entry) {
        RailGroup::NeedsYou => t.attention,
        RailGroup::Working | RailGroup::Review => t.accent,
        RailGroup::Todo => t.todo,
        RailGroup::Done => t.done,
        RailGroup::Archived => t.text3,
    }
}

/// A slot's row (or strip dot) drags it out to a window of its own, or into
/// another window of the repo (ADR 0011).
fn slot_drag(entry: &SlotEntry, title: &str, state: &RepoState, t: &Tokens) -> SlotDrag {
    SlotDrag {
        repo_id: state.repo_id().to_owned(),
        slot_id: entry.slot.id.clone(),
        title: title.to_owned(),
        color: status_color(t, entry),
        from: state.window_id.clone(),
    }
}

fn drag_chip(d: &SlotDrag, cx: &mut gpui::App) -> Entity<DragChip> {
    cx.new(|_| DragChip::new(&Dragged::Slot(d.clone())))
}

/// The status mark for a rail group: filled, danger, or, while the slot is
/// busy (its agent working, the slot being created or destroyed), the
/// working spinner: the ring of a waiting dot, turning. `size` is 8 or 10.
fn status_dot(t: &Tokens, entry: &SlotEntry, size: f32) -> AnyElement {
    if entry.slot.state == SlotState::Failed {
        return dot(size, t.danger).into_any_element();
    }
    match rail_group(entry) {
        RailGroup::NeedsYou => dot(size, t.attention).into_any_element(),
        RailGroup::Working => spinner(
            SharedString::from(format!("rail-spin-{}-{size}", entry.slot.id)),
            size as u32,
            t.accent,
        ),
        RailGroup::Review => dot(size, t.accent).into_any_element(),
        RailGroup::Todo => dot(size, t.todo).into_any_element(),
        RailGroup::Done => dot(size, t.done).into_any_element(),
        RailGroup::Archived => dot(size, t.text3).into_any_element(),
    }
}

/// A slot's mark: its number on a tile ([`slot_number`]), its status mark
/// ([`status_dot`], `badge` 8 or 10) at the tile's corner in a ring of the
/// row's ground, `ground` (and `hover`'s while the row `group` is hovered).
/// Where the tile lies goes in `tiles`, for the links drawn to it.
fn slot_mark(
    t: &Tokens,
    entry: &SlotEntry,
    (tile, badge): (f32, f32),
    on: bool,
    ground: Hsla,
    hover: Option<(SharedString, Hsla)>,
    tiles: &Tiles,
) -> Div {
    div()
        .relative()
        .flex_none()
        .child(slot_number(t, entry.slot.number, tile, on))
        .child(slot_links::track(tiles, &entry.slot.id))
        .child(
            div()
                .absolute()
                .right(px(-4.))
                .bottom(px(-4.))
                .p(px(2.))
                .rounded_full()
                .bg(ground)
                .when_some(hover, |d, (group, bg)| {
                    d.group_hover(group, move |s: StyleRefinement| s.bg(bg))
                })
                .child(status_dot(t, entry, badge)),
        )
}

/// The bottom of the rail: the command palette (⌘K).
fn footer(t: &Tokens, collapsed: bool) -> Div {
    let open = |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
        window.dispatch_action(Box::new(CommandPalette), cx);
    };
    let base = div()
        .mt_auto()
        .flex()
        .flex_col()
        .flex_none()
        .border_t_1()
        .border_color(t.border);
    if collapsed {
        return base.w_full().items_center().py(px(8.)).child(
            Btn::new("rail-palette-collapsed")
                .ghost()
                .size(Size::S32)
                .icon("command", 16.)
                .tooltip("Command palette  ⌘K")
                .on_click(open),
        );
    }
    base.mx(px(8.)).px(px(8.)).py(px(8.)).child(
        Btn::new("rail-palette")
            .ghost()
            .size(Size::S28)
            .icon("command", 14.)
            .label("Command palette")
            .hint("⌘K")
            .on_click(open),
    )
}

/// The Archived group's header, at the foot of the rail: its count, and a
/// click (or ⌘K's "Show or hide the archived slots") opens its slots upward
/// above it, or folds them again. Folded at first; it never moves.
fn archived_header(
    t: &Tokens,
    count: usize,
    open: bool,
    state: Entity<RepoState>,
) -> impl IntoElement {
    let (text3, text2) = (t.text3, t.text2);
    div()
        .id("rail-archived")
        .group("rail-archived")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .pt(px(8.))
        .pb(px(8.))
        .cursor_pointer()
        .tooltip(move |w, cx| {
            Tooltip::new(if open {
                "Hide the archived slots"
            } else {
                "Show the archived slots"
            })
            .build(w, cx)
        })
        .on_click(move |_, _, cx| state.update(cx, RepoState::toggle_archived))
        .child(caption("Archived", text3))
        .child(
            div()
                .ty(ty::META)
                .text_color(text3)
                .group_hover("rail-archived", |s| s.text_color(text2))
                .child(count.to_string()),
        )
        .child(
            icon(if open { "chevron-down" } else { "chevron-up" }, 12., text3)
                .group_hover("rail-archived", |s| s.text_color(text2)),
        )
}

/// One of the rail's lists in its header: a click shows it. While the other
/// one shows, a dot says something in this one waits for the user.
fn tab(
    t: &Tokens,
    tab: RailTab,
    state: &RepoState,
    entity: &Entity<RepoState>,
) -> impl IntoElement {
    let on = state.rail_tab == tab;
    let waiting = !on && state.needing_in(tab) > 0;
    let group = SharedString::from(format!("rail-tab-{}", tab.label()));
    let (entity, hover) = (entity.clone(), t.text2);
    div()
        .id(group.clone())
        .group(group.clone())
        .relative()
        .flex_none()
        .px(px(6.))
        .py(px(4.))
        .hover(gpui::Styled::cursor_pointer)
        .on_click(move |_, _, cx| entity.update(cx, |s, cx| s.show_tab(tab, cx)))
        .child(
            caption(tab.label(), if on { t.text } else { t.text3 })
                .when(!on, |d| d.group_hover(group, move |s| s.text_color(hover))),
        )
        .when(waiting, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(3.))
                    .right(px(1.))
                    .child(dot(5., t.attention)),
            )
        })
}

/// What a list says while it has no slots.
fn empty_list(t: &Tokens, tab: RailTab, elsewhere: bool) -> Div {
    let note = |text: &str| {
        div()
            .flex()
            .flex_col()
            .p(px(8.))
            .gap(px(8.))
            .ty(ty::META)
            .text_color(t.text2)
            .child(text.to_owned())
    };
    match tab {
        RailTab::Slots if elsewhere => {
            note("Every slot here is in a fleet. A workflow you start on its own shows here.")
        }
        RailTab::Slots => note("No slots yet. Each workflow you start gets one: an isolated checkout where its agent works.")
            .child(div().text_color(t.text3).child("Slots that need you float to the top of this list.")),
        RailTab::Fleets => note("No fleets yet. A stack owner’s agent splits work into slots of its own and answers what they ask. Only what it can’t decide comes to you.")
            .child(
                div().flex().child(
                    Btn::new("rail-new-fleet")
                        .size(Size::S28)
                        .icon("layers", 14.)
                        .label("New fleet…")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(NewFleet), cx);
                        }),
                ),
            )
            .child(div().text_color(t.text3).child("A slot you have can become one: right-click it, then Fleet.")),
    }
}

/// Leads the slots of a fleet whose stack owner is in another window: a
/// click goes to it there.
fn owner_elsewhere(t: &Tokens, owner: &FleetMember, state: &Entity<RepoState>) -> impl IntoElement {
    let (state, slot, hover) = (state.clone(), owner.slot_id.clone(), t.text2);
    div()
        .id(SharedString::from(format!("rail-owner-{}", owner.slot_id)))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .py(px(4.))
        .ty(ty::META)
        .text_color(t.text3)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .on_click(move |_, _, cx| go_to(&state, &slot, cx))
        .child(icon("layers", 12., t.text3))
        .child(
            div()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(format!("Slot {}, in another window", owner.number)),
        )
}

impl Render for SlotRail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = Tokens::get(cx);
        // A fleet's rows fold and unfold, and its chevron turns.
        let fleets: Vec<(String, bool)> = self
            .state
            .read(cx)
            .slots
            .iter()
            .filter(|e| e.fleet.role.is_owner())
            .map(|e| (e.slot.id.clone(), e.folded))
            .collect();
        let folds: HashMap<String, Fold> = fleets
            .into_iter()
            .map(|(id, folded)| {
                let key = SharedString::from(format!("fleet-{id}"));
                let (open, turn) = if folded { (0., 0.) } else { (1., FRAC_PI_2) };
                let open = motion::value((key.clone(), "open"), open, motion::BASE, window, cx);
                let turn = motion::value((key, "chevron"), turn, motion::FAST, window, cx);
                let fold = Fold {
                    open: open.value,
                    moving: motion::moving(&open),
                    turn: turn.value,
                };
                (id, fold)
            })
            .collect();
        let state = self.state.read(cx);
        let selected = state.selected_slot.clone();
        let focused = self.focus.is_focused(window) && window.last_input_was_keyboard();
        let list_shown = state.rail_tab;
        // Every slot of the list shown, for the groups and their counts; the
        // rows shown (a folded Archived group's left out), for the rows and
        // their links.
        let mut all = state.rail_order();
        all.retain(|e| rail_tab(e) == list_shown);
        let mut order = state.rail_shown();
        order.retain(|e| rail_tab(e) == list_shown);
        let shown: HashSet<&str> = order.iter().map(|e| e.slot.id.as_str()).collect();
        // Archived slots sit apart at the foot of the rail, without links.
        let main: Vec<&SlotEntry> = order
            .iter()
            .copied()
            .filter(|e| !state.put_away(e))
            .collect();
        let archived = all.iter().filter(|e| state.put_away(e)).count();
        let tiles = Tiles::default();
        // The row under the pointer first: lines that don't all fit go to it.
        let focus: Vec<String> = self.hovered.iter().chain(&selected).cloned().collect();
        let links = match list_shown {
            RailTab::Slots => slot_links::links(&main, &focus),
            RailTab::Fleets => Vec::new(),
        };
        // The slots under their stack owner, by its id: in the same section
        // of the rail, and shown.
        let under = |e: &SlotEntry| -> Option<String> {
            let owner = e.fleet.role.owner()?;
            order
                .iter()
                .find(|o| o.slot.id == owner && state.put_away(o) == state.put_away(e))
                .map(|o| o.slot.id.clone())
        };
        let mut branches: Vec<Branch> = Vec::new();
        // How far a fleet's rows, but its stack owner's, are open (0–1).
        let openness = |fleet: &str| -> f32 {
            let mut rows = main
                .iter()
                .filter(|e| e.fleet.role.owner() == Some(fleet))
                .map(|e| e.slot.id.as_str());
            let kept = |id: &str| selected.as_deref() == Some(id);
            match folds.get(fleet) {
                Some(f) if f.moving && !rows.clone().any(kept) => f.open,
                _ if rows.next().is_some() => 1.,
                _ => 0.,
            }
        };
        // The fleets a slot could join (every window's), for its menu.
        let owners: Vec<(String, String)> = state
            .repo_slots
            .iter()
            .filter(|e| e.fleet.role.is_owner())
            .map(|e| {
                let name = format!("slot {} · {}", e.slot.number, slot_title(e));
                (e.slot.id.clone(), name)
            })
            .collect();
        let window_drag = WindowDrag {
            repo_id: state.repo_id().to_owned(),
            from: state.window_id.clone(),
            slots: state.slots.len(),
        };

        let mut list = div()
            .id("slot-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            // The rail's side padding is the list's, so the links in the
            // gutter aren't clipped.
            .px(px(8.))
            .gap(px(ROW_GAP))
            .overflow_y_scrollbar();
        if all.is_empty() {
            list = list.child(empty_list(&t, list_shown, !state.slots.is_empty()));
        }
        // The Archived group's rows, opened upward above its header.
        // As tall as its rows, shrinking (and scrolling) at half the rail.
        // GPUI's own scrolling: the scrollbar wrapper takes no height from
        // its content.
        let mut drawer = div()
            .id("rail-archived-rows")
            .flex()
            .flex_col()
            .min_h_0()
            .gap(px(ROW_GAP))
            .overflow_y_scroll();
        let mut last_group: Option<RailGroup> = None;
        let mut last_fleet: Option<&str> = None;
        for entry in &all {
            let group = rail_group(entry);
            let in_drawer = state.put_away(entry);
            let fleet = fleet_of(entry);
            if fleet.is_some() && last_fleet != fleet && !in_drawer {
                // A fleet stands apart from the one above it, led by its
                // stack owner; two folded to a row each stand close.
                let room = match last_fleet {
                    None => 6.,
                    Some(last) => 4. + 10. * openness(last).max(fleet.map_or(0., openness)),
                };
                list = list.child(div().flex_none().h(px(room)));
                if let Some(owner) = &entry.fleet.owner {
                    list = list.child(owner_elsewhere(&t, owner, &self.state));
                }
                last_fleet = fleet;
            }
            if fleet.is_none() && last_group != Some(group) && !in_drawer {
                let first = last_group.is_none();
                let count = all.iter().filter(|e| rail_group(e) == group).count();
                list = list.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .pt(px(if first { 10. } else { 14. }))
                        .pb(px(4.))
                        .child(caption(
                            group.label(),
                            if group == RailGroup::NeedsYou {
                                t.attention
                            } else {
                                t.text3
                            },
                        ))
                        .when(group == RailGroup::NeedsYou, |d| {
                            d.child(count_badge(&t, count))
                        }),
                );
                last_group = Some(group);
            }
            let id = entry.slot.id.clone();
            let is_selected = selected.as_deref() == Some(id.as_str());
            let owner = under(entry);
            // How far the row is open, while its fleet folds or unfolds.
            let part = owner
                .as_ref()
                .and_then(|o| folds.get(o))
                .filter(|f| f.moving && !is_selected && (!in_drawer || state.show_archived))
                .map(|f| f.open);
            if part.is_none() && !shown.contains(entry.slot.id.as_str()) {
                continue;
            }
            let nested = owner.is_some();
            if let Some(owner) = owner.filter(|_| !in_drawer) {
                branches.push(Branch {
                    owner,
                    slot: id.clone(),
                    shown: part.unwrap_or(1.),
                });
            }
            // A stack owner with slots under it: how many, and how many of
            // those out of sight wait for the user.
            let fold = folds
                .get(&id)
                .filter(|_| !in_drawer || state.show_archived)
                .and_then(|f| {
                    let slots = state.under(&id);
                    let waiting = slots
                        .iter()
                        .filter(|e| needs_user(e) && !shown.contains(e.slot.id.as_str()))
                        .count();
                    (!slots.is_empty()).then_some((slots.len(), waiting, f.turn))
                });
            let (title, sub) = rail_lines(entry, state);
            let done = matches!(group, RailGroup::Done | RailGroup::Archived);
            let weight = match (group, is_selected) {
                (RailGroup::NeedsYou, _) => FontWeight::SEMIBOLD,
                (_, true) => FontWeight::MEDIUM,
                _ => FontWeight::NORMAL,
            };
            let rail_state = self.state.clone();
            let focus = self.focus.clone();
            let hover = t.card;
            // A slot that just moved here flashes its group's color; a new
            // slot rises in.
            let flash = self.moved.get(&id).and_then(|(g, at)| {
                let p = motion::since(*at, motion::FLASH, window, cx)?;
                let color = match g {
                    RailGroup::NeedsYou => t.attention_soft,
                    RailGroup::Review => t.accent_soft,
                    RailGroup::Todo => t.todo_soft,
                    RailGroup::Done => t.done_soft,
                    RailGroup::Working | RailGroup::Archived => return None,
                };
                Some(color.opacity(1. - p * p))
            });
            let arrived = motion::arrival(entry.slot.created_at, motion::BASE, window, cx);
            let drag = slot_drag(entry, &title, state, &t);
            let in_group = group;
            let group = SharedString::from(format!("slot-row-{id}"));
            let linked = slot_links::describe(entry, &state.repo_slots);
            let mark_id = SharedString::from(format!("slot-mark-{id}"));
            let row = div()
                .id(SharedString::from(format!("slot-{id}")))
                .group(group.clone())
                .on_drag(drag, |d, _, _, cx| drag_chip(d, cx))
                .on_hover(cx.listener({
                    let id = id.clone();
                    move |this, on: &bool, _, cx| {
                        if *on {
                            this.hovered = Some(id.clone());
                        } else if this.hovered.as_ref() == Some(&id) {
                            this.hovered = None;
                        }
                        cx.notify();
                    }
                }))
                .relative()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .px(px(8.))
                .when(nested, |d| d.ml(px(NEST)))
                .py(px(6.))
                .rounded(px(6.))
                // The pointer on hover; a drag holds the base cursor across
                // the window, so a slot being dragged shows the arrow.
                .cursor_default()
                .when(is_selected, |d| d.bg(t.raised))
                .hover(move |s| {
                    let s = s.cursor_pointer();
                    if is_selected { s } else { s.bg(hover) }
                })
                .when(is_selected && focused, |d| {
                    d.shadow(vec![BoxShadow {
                        color: t.accent,
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(2.),
                        inset: true,
                    }])
                })
                .on_click({
                    let (id, rail_state) = (id.clone(), rail_state.clone());
                    move |e, window, cx| {
                        window.focus(&focus, cx);
                        let id = id.clone();
                        rail_state.update(cx, |s, cx| s.select_slot(id, cx));
                        if e.click_count() == 2 {
                            window.dispatch_action(Box::new(RenameSlot), cx);
                        }
                    }
                })
                // The context menu acts on the selected slot: select it first.
                .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                    let id = id.clone();
                    rail_state.update(cx, |s, cx| s.select_slot(id, cx));
                })
                .when_some(flash, |d, color| {
                    d.child(div().absolute().inset_0().rounded(px(6.)).bg(color))
                })
                .child(
                    div()
                        .id(mark_id)
                        .flex_none()
                        .child(slot_mark(
                            &t,
                            entry,
                            (24., 8.),
                            is_selected,
                            if is_selected { t.raised } else { t.rail },
                            (!is_selected).then_some((group, hover)),
                            &tiles,
                        ))
                        // What the lines from it mean, in words.
                        .when(!linked.is_empty(), |d| {
                            let tip: SharedString = linked.join("\n").into();
                            d.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .ty(ty::BODY)
                                        .font_weight(weight)
                                        .text_color(if done && !is_selected {
                                            t.text2
                                        } else {
                                            t.text
                                        })
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(title),
                                )
                                // A stack owner (ADR 0043). Folded, its count
                                // says so, and the title has the room.
                                .when(
                                    entry.fleet.role.is_owner()
                                        && !(entry.folded && fold.is_some()),
                                    |d| {
                                        d.child(
                                            div().flex_none().child(icon("layers", 13., t.accent)),
                                        )
                                    },
                                ),
                        )
                        .child(
                            div()
                                .ty(ty::META)
                                .text_color(if done && !is_selected {
                                    t.text3
                                } else {
                                    t.text2
                                })
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(sub),
                        ),
                )
                // Decisions wait while the stack owner goes on working.
                .when(
                    decisions(entry) > 0 && in_group == RailGroup::Working,
                    |d| d.child(count_badge(&t, decisions(entry))),
                )
                .when_some(fold, |d, (slots, waiting, turn)| {
                    d.child(fleet_fold(&t, entry, slots, waiting, turn, &self.state))
                });
            let row = match arrived {
                Some(p) => motion::rise(row, p),
                None => row,
            };
            let for_menu = SlotEntry::clone(entry);
            // The menu acts on the slot, which a right click selects.
            let folded = fleet_of(entry)
                .filter(|o| !state.under(o).is_empty())
                .and_then(|o| state.slots.iter().find(|e| e.slot.id == o))
                .map(|o| o.folded);
            let owners = owners.clone();
            let row = row.context_menu(
                move |menu: PopupMenu, window: &mut Window, cx: &mut Context<'_, PopupMenu>| {
                    let entry = for_menu.clone();
                    let (member, owners) = (entry.clone(), owners.clone());
                    menu.menu("New workflow here…", Box::new(NewWorkflowHere))
                        .menu("Open from history here…", Box::new(OpenHistory))
                        .separator()
                        .submenu("Status", window, cx, move |menu, _, _| {
                            status_menu(menu, &entry)
                        })
                        .submenu("Fleet", window, cx, move |menu, _, _| {
                            fleet_menu(menu, &member, &owners, folded)
                        })
                        .separator()
                        .menu("Move to a new window", Box::new(MoveSlotToNewWindow))
                        .menu("Rename…", Box::new(RenameSlot))
                        .menu("Destroy slot…", Box::new(DestroySlot))
                },
            );
            let row = match part {
                // The gap to the next row closes with it.
                Some(open) => div()
                    .flex_none()
                    .mt(px(-ROW_GAP * (1. - open)))
                    .child(MotionReveal::new(
                        SharedString::from(format!("fold-{}", entry.slot.id)),
                        open,
                        div().opacity(open).child(row).into_any_element(),
                    ))
                    .into_any_element(),
                None => row.into_any_element(),
            };
            if in_drawer {
                drawer = drawer.child(row);
            } else {
                list = list.child(row);
            }
        }
        if !links.is_empty() {
            let ids = main.iter().map(|e| e.slot.id.clone()).collect();
            list = list.child(slot_links::overlay(links, ids, tiles, focus, &t));
        } else if !branches.is_empty() {
            list = list.child(slot_links::tree(branches, tiles, focus, &t));
        }
        // Up to half the rail; its rows scroll beyond that.
        let archived_section = (archived > 0).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .max_h(gpui::relative(0.5))
                .px(px(8.))
                .child(drawer)
                .child(archived_header(
                    &t,
                    archived,
                    state.show_archived,
                    self.state.clone(),
                ))
        });

        div()
            .id("slot-rail")
            .track_focus(&self.focus)
            .key_context("SlotRail")
            .on_action(cx.listener(|this, _: &RailNext, _, cx| {
                this.state.update(cx, |s, cx| s.select_in_rail(1, cx));
            }))
            .on_action(cx.listener(|this, _: &RailPrev, _, cx| {
                this.state.update(cx, |s, cx| s.select_in_rail(-1, cx));
            }))
            .on_action(cx.listener(|this, _: &RailSlots, _, cx| {
                this.state
                    .update(cx, |s, cx| s.show_tab(RailTab::Slots, cx));
            }))
            .on_action(cx.listener(|this, _: &RailFleets, _, cx| {
                this.state
                    .update(cx, |s, cx| s.show_tab(RailTab::Fleets, cx));
            }))
            .on_action(cx.listener(|_, _: &RailOpen, window, cx| {
                window.dispatch_action(Box::new(crate::keymap::FocusComposer), cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.rail)
            .border_r_1()
            .border_color(t.border)
            .pt(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    // The first list's name lines up with the rows' tiles.
                    .pl(px(10.))
                    .pr(px(16.))
                    .pb(px(8.))
                    // The header drags the window's slots onto another window
                    // of the repo, to merge them there.
                    .child(
                        div()
                            .id("rail-header")
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            // An open hand on hover, closed while dragged (a
                            // drag holds the base cursor).
                            .cursor_grabbing()
                            .hover(gpui::Styled::cursor_grab)
                            .on_drag(window_drag, |d, _, _, cx| {
                                cx.new(|_| DragChip::new(&Dragged::Window(d.clone())))
                            })
                            .child(tab(&t, RailTab::Slots, state, &self.state))
                            .child(tab(&t, RailTab::Fleets, state, &self.state))
                            // The room beside them says what dragging does.
                            .child(div().id("rail-header-drag").flex_1().h(px(24.)).tooltip(
                                |w, cx| {
                                    Tooltip::new("Drag onto another window to merge its slots")
                                        .build(w, cx)
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                Btn::new("rail-collapse")
                                    .ghost()
                                    .size(Size::S24)
                                    .icon("panel-left", 16.)
                                    .tooltip("Collapse the rail  ⌘⇧L")
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(ToggleRail), cx);
                                    }),
                            )
                            .child(
                                Btn::new("rail-new")
                                    .ghost()
                                    .size(Size::S24)
                                    .icon("plus", 16.)
                                    .tooltip(match list_shown {
                                        RailTab::Slots => "New workflow  ⌘N",
                                        RailTab::Fleets => "New fleet",
                                    })
                                    .on_click(move |_, window, cx| {
                                        window.dispatch_action(
                                            match list_shown {
                                                RailTab::Slots => Box::new(NewWorkflow) as _,
                                                RailTab::Fleets => Box::new(NewFleet),
                                            },
                                            cx,
                                        );
                                    }),
                            ),
                    ),
            )
            .child(list)
            .children(archived_section)
            .child(footer(&t, false))
    }
}

/// The strip's Archived group, at its foot: the archive glyph and how many,
/// which shows them above it or hides them, as the rail's header does.
fn strip_archived(
    t: &Tokens,
    count: usize,
    open: bool,
    state: Entity<RepoState>,
) -> impl IntoElement {
    let (text3, text2, hover) = (t.text3, t.text2, t.card);
    let tip = SharedString::from(format!(
        "{} · {}",
        plural(count, "archived slot", "archived slots"),
        match (open, count) {
            (true, 1) => "Hide it",
            (true, _) => "Hide them",
            (false, 1) => "Show it",
            (false, _) => "Show them",
        }
    ));
    div()
        .id("strip-archived")
        .group("strip-archived")
        .mb(px(6.))
        .h(px(28.))
        .px(px(6.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .on_click(move |_, _, cx| state.update(cx, RepoState::toggle_archived))
        .child(icon("archive", 14., text3).group_hover("strip-archived", |s| s.text_color(text2)))
        .child(
            div()
                .ty(ty::META)
                .text_color(text3)
                .group_hover("strip-archived", |s| s.text_color(text2))
                .child(count.to_string()),
        )
}

/// In the strip, under what shows of a folded fleet: how many of its slots
/// are out of sight, in the attention color when one waits for the user. A
/// click opens the fleet.
fn strip_folded(
    t: &Tokens,
    owner: &SlotEntry,
    hidden: &[&SlotEntry],
    state: Entity<RepoState>,
) -> impl IntoElement {
    let waiting = hidden.iter().filter(|e| needs_user(e)).count();
    let mut tip = format!(
        "{} of slot {}’s fleet · Show {}",
        plural(hidden.len(), "more slot", "more slots"),
        owner.slot.number,
        if hidden.len() == 1 { "it" } else { "them" },
    );
    if waiting > 0 {
        tip.push_str(&format!(
            "\n{}",
            plural(waiting, "slot needs you", "slots need you")
        ));
    }
    let (tip, id, hover) = (SharedString::from(tip), owner.slot.id.clone(), t.card);
    div()
        .id(SharedString::from(format!("strip-folded-{id}")))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(28.))
        .h(px(18.))
        .rounded(px(4.))
        .ty(ty::META)
        .text_color(if waiting > 0 { t.attention } else { t.text3 })
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .on_click(move |_, _, cx| {
            let ids = vec![id.clone()];
            state.update(cx, |s, cx| s.fold_fleets(ids, false, cx));
        })
        .child(format!("+{}", hidden.len()))
}

/// The 56px strip: each slot's number and state (review pane open on a
/// narrow window). Both of the rail's lists: the slots on their own, then
/// each fleet, a line above it.
pub fn collapsed(state: &Entity<RepoState>, t: &Tokens, cx: &App) -> Div {
    let s = state.read(cx);
    let selected = s.selected_slot.clone();
    let mut col = div()
        .relative()
        .w(px(STRIP_W))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.))
        .pt(px(12.))
        .bg(t.rail)
        .border_r_1()
        .border_color(t.border)
        .child(
            Btn::new("rail-expand")
                .ghost()
                .size(Size::S32)
                .icon("panel-left", 16.)
                .tooltip("Expand the rail  ⌘⇧L")
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleRail), cx)),
        )
        .child(
            div().mb(px(6.)).child(
                Btn::new("rail-new-collapsed")
                    .ghost()
                    .size(Size::S32)
                    .icon("plus", 16.)
                    .tooltip("New workflow  ⌘N")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(NewWorkflow), cx)),
            ),
        );
    let order = s.rail_shown();
    let tiles = Tiles::default();
    // As in the rail: archived slots at the foot, above their count, which
    // opens them upward; the rest joined by their links.
    let main: Vec<&SlotEntry> = order.iter().copied().filter(|e| !s.put_away(e)).collect();
    let archived = s.slots.iter().filter(|e| s.put_away(e)).count();
    let mut foot = div()
        .mt_auto()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.));
    let mut above: Option<&SlotEntry> = None;
    for (n, &entry) in order.iter().enumerate() {
        let in_foot = s.put_away(entry);
        if !in_foot {
            let fleet = fleet_of(entry);
            if fleet.is_some() && above.is_some_and(|e| fleet_of(e) != fleet) {
                col = col.child(
                    div()
                        .flex_none()
                        .w(px(24.))
                        .h(px(1.))
                        .my(px(4.))
                        .bg(t.border_strong),
                );
            }
            above = Some(entry);
        }
        let id = entry.slot.id.clone();
        let is_selected = selected.as_deref() == Some(id.as_str());
        let (title, sub) = rail_lines(entry, s);
        let mut tip = format!("Slot {} · {title} — {sub}", entry.slot.number);
        for line in slot_links::describe(entry, &s.repo_slots) {
            tip.push('\n');
            tip.push_str(&line);
        }
        let tip = SharedString::from(tip);
        let st = state.clone();
        let hover = t.card;
        let drag = slot_drag(entry, &title, s, t);
        let tile = div()
            .id(SharedString::from(format!("slot-dot-{id}")))
            .on_drag(drag, |d, _, _, cx| drag_chip(d, cx))
            .size(px(36.))
            .flex_none()
            .rounded(px(6.))
            .flex()
            .items_center()
            .justify_center()
            // As the rail's rows: the arrow while dragged.
            .cursor_default()
            .when(is_selected, |d| d.bg(t.raised))
            .hover(move |s| {
                let s = s.cursor_pointer();
                if is_selected { s } else { s.bg(hover) }
            })
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .on_click(move |_, _, cx| {
                let id = id.clone();
                st.update(cx, |s, cx| s.select_slot(id, cx));
            })
            .group(SharedString::from(format!("slot-dot-{}", entry.slot.id)))
            .child(slot_mark(
                t,
                entry,
                (26., 10.),
                is_selected,
                if is_selected { t.raised } else { t.rail },
                (!is_selected).then(|| {
                    (
                        SharedString::from(format!("slot-dot-{}", entry.slot.id)),
                        hover,
                    )
                }),
                &tiles,
            ));
        if in_foot {
            foot = foot.child(tile);
            continue;
        }
        col = col.child(tile);
        // After the last of a fleet's tiles: what its fold hides.
        let last = order
            .get(n + 1)
            .is_none_or(|next| fleet_of(next) != fleet_of(entry) || s.put_away(next));
        let owner = fleet_of(entry).and_then(|id| main.iter().find(|e| e.slot.id == id));
        if let Some(owner) = owner.filter(|o| last && o.folded) {
            let hidden: Vec<&SlotEntry> = s
                .under(&owner.slot.id)
                .into_iter()
                .filter(|e| !order.iter().any(|o| o.slot.id == e.slot.id))
                .collect();
            if !hidden.is_empty() {
                col = col.child(strip_folded(t, owner, &hidden, state.clone()));
            }
        }
    }
    if archived > 0 {
        foot = foot.child(strip_archived(t, archived, s.show_archived, state.clone()));
    }
    let focus: Vec<String> = selected.into_iter().collect();
    let links = slot_links::links(&main, &focus);
    if !links.is_empty() {
        let ids = main.iter().map(|e| e.slot.id.clone()).collect();
        col = col.child(slot_links::overlay(links, ids, tiles, focus, t));
    }
    col.child(foot.child(footer(t, true)))
}
