use gpui::{AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div, px};
use gpui_component::Sizable;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::switch::Switch;
use serde_json::{Value, json};

use super::common::{Load, header, refresh_button};
use crate::store::{Store, StoreEvent, text};
use crate::widgets::{card, muted};

pub struct SettingsPage {
    store: Entity<Store>,
    data: Load<Value>,
    level: String,
    suggest: bool,
    idle: Entity<InputState>,
    retention: Entity<InputState>,
}

impl SettingsPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let idle = cx.new(|cx| InputState::new(window, cx).placeholder("never, 30m, 2h, 1d"));
        let retention = cx.new(|cx| InputState::new(window, cx).placeholder("7d, 30d, 90d"));
        let mut page = Self { store, data: Load::Loading, level: String::new(), suggest: true, idle, retention };
        page.refresh(window, cx);
        page
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.call("jackketch.v1.SystemService/GetSettings", json!({})).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(value) => {
                        let settings = &value["settings"];
                        this.level = text(settings, "log_level");
                        this.suggest = settings["suggest_saving_runs"] != Value::Bool(false);
                        let (idle, retention) = (text(settings, "idle_exit"), text(settings, "retention"));
                        this.idle.update(cx, |input, cx| input.set_value(idle, window, cx));
                        this.retention.update(cx, |input, cx| input.set_value(retention, window, cx));
                        this.data = Load::Ready(value);
                    }
                    Err(err) => this.data = Load::Failed(err.message().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({
            "log_level": self.level, "suggest_saving_runs": self.suggest,
            "idle_exit": self.idle.read(cx).value().trim(), "retention": self.retention.read(cx).value().trim(),
        });
        let api = self.store.read(cx).api.clone();
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.call("jackketch.v1.SystemService/UpdateSettings", body).await;
            store.update(cx, |_, cx| match &result {
                Ok(_) => cx.emit(StoreEvent::Done("Settings saved".into())),
                Err(err) => cx.emit(StoreEvent::Failed(err.message().into())),
            });
            let _ = this.update_in(cx, |this, window, cx| this.refresh(window, cx));
        })
        .detach();
    }

    fn describe(&self, key: &str) -> String {
        match &self.data {
            Load::Ready(value) => text(&value["schema"][key], "description"),
            _ => String::new(),
        }
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let levels = ["debug", "info", "warn", "error"].into_iter().map(|level| {
            let button = Button::new(level).xsmall().label(level).on_click(cx.listener(move |this, _, _, cx| {
                this.level = level.to_owned();
                cx.notify();
            }));
            if self.level == level { button.primary() } else { button.ghost() }
        });
        let row = |title: &'static str, description: String, control: gpui::AnyElement, cx: &Context<Self>| {
            card(cx)
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                        .child(muted(description, cx)),
                )
                .child(control)
        };
        let failure = match &self.data {
            Load::Failed(err) => Some(muted(err.clone(), cx)),
            _ => None,
        };
        let suggest = self.suggest;
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .max_w(px(900.))
            .child(
                header("Settings", "daemon-wide", cx)
                    .child(
                        Button::new("settings-save")
                            .primary()
                            .small()
                            .label("Save")
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
                    .child(refresh_button("settings-refresh").on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx)))),
            )
            .children(failure)
            .child(row("Log level", self.describe("log_level"), div().flex().gap_1().children(levels).into_any_element(), cx))
            .child(row("Idle exit", self.describe("idle_exit"), div().w(px(160.)).child(Input::new(&self.idle)).into_any_element(), cx))
            .child(row(
                "Event retention",
                self.describe("retention"),
                div().w(px(160.)).child(Input::new(&self.retention)).into_any_element(),
                cx,
            ))
            .child(row(
                "Suggest saving runs",
                self.describe("suggest_saving_runs"),
                Switch::new("suggest")
                    .checked(suggest)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.suggest = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                cx,
            ))
    }
}
