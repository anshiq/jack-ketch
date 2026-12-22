use gpui::{
    Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
    px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::tag::Tag;
use gpui_component::{ActiveTheme, IconName, Sizable};
use serde_json::{Value, json};

use super::common::{Load, header, refresh_button, state};
use super::{Navigate, Route};
use crate::store::{Store, text};
use crate::widgets::{card, muted, status_tag};

pub struct AppsPage {
    store: Entity<Store>,
    data: Load<Vec<Value>>,
    scope: Option<String>,
}

impl EventEmitter<Navigate> for AppsPage {}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

impl AppsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this: &mut Self, store, cx| {
            if store.read(cx).scope != this.scope {
                this.refresh(cx);
            } else {
                cx.notify();
            }
        })
        .detach();
        let mut page = Self { store, data: Load::Loading, scope: None };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.scope = store.scope.clone();
        let Some(workspace) = self.scope.clone() else {
            self.data = Load::Ready(Vec::new());
            cx.notify();
            return;
        };
        let api = store.api.clone();
        self.data = Load::Loading;
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.ConfigService/GetConfig", json!({"workspaceId": workspace})).await;
            let _ = this.update(cx, |this, cx| {
                this.data = match result {
                    Ok(value) => {
                        let mut apps = value["appInfos"].as_array().cloned().unwrap_or_default();
                        apps.sort_by_key(|a| text(a, "name"));
                        Load::Ready(apps)
                    }
                    Err(err) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&self, app: String, mode: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.scope.clone() else { return };
        let label = if mode.is_empty() { app.clone() } else { format!("{app} ({mode})") };
        self.store.update(cx, |s, cx| {
            s.act(
                "jackketch.v1.ProcessService/Start",
                json!({"workspaceId": workspace, "app": app, "mode": mode}),
                format!("Started {label}"),
                cx,
            )
        });
    }

    fn render_app(&self, index: usize, app: &Value, cx: &mut Context<Self>) -> impl IntoElement {
        let name = text(app, "name");
        let command =
            std::iter::once(text(app, "command")).chain(strings(&app["args"])).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        let store = self.store.read(cx);
        let running: Vec<_> = store
            .processes
            .values()
            .filter(|p| p.app == name && Some(&p.workspace_id) == self.scope.as_ref() && p.status.is_live())
            .cloned()
            .collect();
        let modes: Vec<Value> = app["modes"].as_array().cloned().unwrap_or_default();
        let default_mode = text(app, "default_mode");
        let mut facts: Vec<String> = Vec::new();
        for (key, label) in [("type", "type"), ("lifetime", "lifetime"), ("workdir", "workdir")] {
            let value = text(app, key);
            if !value.is_empty() {
                facts.push(format!("{label} {value}"));
            }
        }
        if app["autostart"] == Value::Bool(true) {
            facts.push("autostart".into());
        }
        let depends = strings(&app["depends_on"]);
        if !depends.is_empty() {
            facts.push(format!("needs {}", depends.join(", ")));
        }
        let env = strings(&app["env_sources"]);
        if !env.is_empty() {
            facts.push(format!("env {}", env.join(" → ")));
        }
        let checks = strings(&app["checks"]);
        if !checks.is_empty() {
            facts.push(format!("checks {}", checks.join(", ")));
        }
        let mut buttons: Vec<gpui::AnyElement> = Vec::new();
        let start_name = name.clone();
        let default_label = if default_mode.is_empty() { "Start".to_owned() } else { format!("Start {default_mode}") };
        buttons.push(
            Button::new(("app-start", index))
                .primary()
                .small()
                .icon(IconName::Play)
                .label(default_label)
                .on_click(cx.listener(move |this, _, _, cx| this.start(start_name.clone(), String::new(), cx)))
                .into_any_element(),
        );
        for (mode_index, mode) in modes.iter().enumerate() {
            let mode_name = text(mode, "name");
            if mode_name.is_empty() || mode_name == default_mode {
                continue;
            }
            let app_name = name.clone();
            let chosen = mode_name.clone();
            let mut button = Button::new(("app-mode", index * 100 + mode_index)).outline().small().label(mode_name.clone());
            let description = text(mode, "description");
            if !description.is_empty() {
                button = button.tooltip(description);
            }
            buttons.push(
                button.on_click(cx.listener(move |this, _, _, cx| this.start(app_name.clone(), chosen.clone(), cx))).into_any_element(),
            );
        }
        let instances = running.iter().enumerate().map(|(i, process)| {
            let id = process.id.clone();
            div()
                .id(("app-instance", index * 100 + i))
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(Route::Process(id.clone())))))
                .child(status_tag(process))
                .child(muted(
                    format!("{} {}", process.id, if process.mode.is_empty() { String::new() } else { format!("· {}", process.mode) }),
                    cx,
                ))
        });
        card(cx)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_base().font_weight(gpui::FontWeight::SEMIBOLD).child(name.clone()))
                    .when_auto(app["auto"] == Value::Bool(true))
                    .child(div().flex_1())
                    .children(buttons),
            )
            .child(
                div()
                    .id(("app-command", index))
                    .text_sm()
                    .truncate()
                    .font_family(crate::theme::MONO_FONT)
                    .text_color(cx.theme().muted_foreground)
                    .tooltip({
                        let full = command.clone();
                        move |window, cx| gpui_component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                    })
                    .child(command),
            )
            .child(muted(text(app, "description"), cx))
            .child(div().flex().flex_wrap().gap_1().children(facts.into_iter().map(|f| Tag::secondary().outline().child(f))))
            .children(instances)
    }
}

trait AutoTag {
    fn when_auto(self, auto: bool) -> Self;
}

impl AutoTag for gpui::Div {
    fn when_auto(self, auto: bool) -> Self {
        if auto { self.child(Tag::info().outline().child("detected")) } else { self }
    }
}

impl Render for AppsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let apps: Vec<Value> = match &self.data {
            Load::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let note = if self.scope.is_none() { "pick a project in the sidebar".to_owned() } else { format!("{} configured", apps.len()) };
        let cards: Vec<_> = apps.iter().enumerate().map(|(index, app)| self.render_app(index, app, cx).into_any_element()).collect();
        let empty_text = if self.scope.is_none() {
            "Apps belong to a project: pick one in the sidebar."
        } else {
            "No apps configured or detected for this project."
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(header("Apps", note, cx).child(refresh_button("apps-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))))
            .child(
                div()
                    .id("apps-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .w_full()
                    .max_w(px(1100.))
                    .children(cards)
                    .children(state(&self.data, apps.is_empty(), empty_text, cx)),
            )
    }
}
