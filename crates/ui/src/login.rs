use std::rc::Rc;

use gpui::{AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div, px};
use gpui_component::ActiveTheme;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use jk_client::Api;

use crate::store::Store;
use crate::widgets::{heading, muted};

pub type Relogin = Rc<dyn Fn(&str) -> Api>;

pub struct Login {
    store: Entity<Store>,
    relogin: Relogin,
    token: Entity<InputState>,
    _events: gpui::Subscription,
}

impl Login {
    pub fn new(store: Entity<Store>, relogin: Relogin, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let token = cx.new(|cx| InputState::new(window, cx).placeholder("Paste the token from `jack-ketch web`").masked(true));
        let events = cx.subscribe_in(&token, window, |this, _, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.submit(cx);
            }
        });
        Self { store, relogin, token, _events: events }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let token = self.token.read(cx).value().trim().to_owned();
        if token.is_empty() {
            return;
        }
        let api = (self.relogin)(&token);
        self.store.update(cx, |store, cx| store.reconnect(api, cx));
    }
}

impl Render for Login {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().items_center().justify_center().bg(cx.theme().background).child(
            div()
                .w(px(420.))
                .flex()
                .flex_col()
                .gap_3()
                .child(heading("jack-ketch", cx))
                .child(muted(
                    "This browser has no valid token. Run `jack-ketch web` and open the link it prints, or paste the token here.",
                    cx,
                ))
                .child(Input::new(&self.token))
                .child(Button::new("login").primary().label("Connect").on_click(cx.listener(|this, _, _, cx| this.submit(cx)))),
        )
    }
}
