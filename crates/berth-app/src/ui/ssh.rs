//! The same connection window handles a new address, reopening a recent
//! workspace and reconnecting on launch.
use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px, size,
};
use gpui_component::{
    Root, TitleBar,
    input::{InputEvent, InputState},
};

use super::{
    Berth,
    kit::{Btn, Size, TypeExt as _, bare_input, input_frame},
};
use crate::{
    backend::Command,
    theme::{SANS, Tokens, ty},
};

pub(super) struct Connection {
    address: Entity<InputState>,
    busy: bool,
    error: Option<String>,
}

impl Connection {
    fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let address = cx.new(|cx| {
            InputState::new(window, cx).placeholder("ssh://user@host:2222/home/user/project")
        });
        cx.subscribe(&address, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.connect(cx);
            }
            cx.notify();
        })
        .detach();
        Self {
            address,
            busy: false,
            error: None,
        }
    }

    fn connect(&mut self, cx: &mut Context<'_, Self>) {
        let value = self.address.read(cx).value();
        let value = value.trim();
        if self.busy || value.is_empty() {
            return;
        }
        let path = if value.starts_with("ssh://") {
            PathBuf::from(value)
        } else {
            PathBuf::from(format!("ssh://{value}"))
        };
        self.busy = true;
        self.error = None;
        Berth::backend(cx).send(Command::OpenRepo { path });
        cx.notify();
    }
}

impl Render for Connection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = Tokens::get(cx);
        let input = self.address.read(cx);
        let focus = input.focus_handle(cx);
        let connect = Btn::new("ssh-connect")
            .primary()
            .size(Size::S36)
            .label("Connect")
            .loading(self.busy)
            .disabled(self.busy || input.value().trim().is_empty())
            .on_click(cx.listener(|this, _, _, cx| this.connect(cx)));
        let body = div()
            .id("ssh-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(22.))
            .gap(px(14.))
            .child(div().semibold().text_size(px(17.)).child("Open a repository over SSH"))
            .child(div().text_color(t.text2).child(
                "Enter an SSH host or config alias and an absolute Git repository path. Verify the host in Terminal first. Berth needs passwordless access.",
            ))
            .child(
                input_frame(&t, focus.is_focused(window), self.error.is_some(), focus)
                    .flex_none()
                    .h(px(38.))
                    .px(px(12.))
                    .items_center()
                    .child(bare_input(&self.address).disabled(self.busy)),
            )
            .child(div().text_color(t.text2).child(
                "Use a trusted Linux host. Berth installs a helper in ~/.berth and runs Claude Code or Pi there with automatic approvals. Choose Pi in Model provider settings.",
            ))
            .when_some(self.error.clone(), |d, message| d.child(div().text_color(t.danger).child(message)))
            .child(
                div().flex().items_center().gap(px(12.))
                    .when(self.busy, |d| d.child(div().ty(ty::META).text_color(t.text2).child("Connecting and checking the remote helper…")))
                    .child(div().ml_auto().child(connect)),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.win)
            .text_color(t.text)
            .font_family(SANS)
            .ty(ty::BODY)
            .key_context("Dialog")
            .on_key_down(|e: &KeyDownEvent, window, _| {
                if e.keystroke.key == "escape" {
                    window.remove_window();
                }
            })
            .child(TitleBar::new().h(px(44.)).bg(t.win).border_color(t.border))
            .child(body)
    }
}

pub(super) fn show(path: Option<PathBuf>, error: Option<String>, cx: &mut App) {
    let open = cx
        .global::<Berth>()
        .ssh
        .as_ref()
        .and_then(|(handle, view)| Some((*handle, view.upgrade()?)));
    let (handle, view) = if let Some(pair) = open {
        pair
    } else {
        let options = super::window_options(size(px(560.), px(400.)), size(px(430.), px(340.)), cx);
        let mut made = None;
        let result = cx.open_window(options, |window, cx| {
            crate::theme::apply(window, cx);
            window.set_window_title("Open over SSH");
            let view = cx.new(|cx| Connection::new(window, cx));
            if path.is_none() {
                view.read(cx)
                    .address
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            made = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        });
        let (Ok(handle), Some(view)) = (result, made) else {
            tracing::error!("could not open SSH window");
            return;
        };
        cx.global_mut::<Berth>().ssh = Some((handle, view.downgrade()));
        (handle, view)
    };
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        if let Some(path) = path {
            view.update(cx, |s, cx| {
                s.busy = error.is_none();
                s.error = error;
                s.address.update(cx, |input, cx| {
                    input.set_value(path.to_string_lossy().into_owned(), window, cx);
                    if !s.busy {
                        input.focus_handle(cx).focus(window, cx);
                    }
                });
                cx.notify();
            });
        }
    });
}

pub(super) fn close(cx: &mut App) {
    if let Some((handle, _)) = cx.global_mut::<Berth>().ssh.take() {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}
