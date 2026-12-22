use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{ActiveTheme, IconName, Sizable};
use serde_json::json;

use super::process_tabs::{DiagnosePanel, ProbePanel, ResourcesPanel};
use super::processes::actions;
use super::{Navigate, Route};
use crate::log_view::LogView;
use crate::store::{Store, text};
use crate::terminal_pane::TerminalPane;
use crate::widgets::{command_line, field, heading, muted, status_tag};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Logs,
    Info,
    Env,
    Diagnose,
    Probe,
    Resources,
    Terminal,
}

pub struct ProcessPage {
    store: Entity<Store>,
    id: String,
    tab: Tab,
    logs: Entity<LogView>,
    terminal: Entity<TerminalPane>,
    env: Option<Result<Vec<(String, String)>, String>>,
    diagnose: Entity<DiagnosePanel>,
    probe: Option<Entity<ProbePanel>>,
    resources: Entity<ResourcesPanel>,
}

impl EventEmitter<Navigate> for ProcessPage {}

impl ProcessPage {
    pub fn new(store: Entity<Store>, id: String, cx: &mut Context<Self>) -> Self {
        let api = store.read(cx).api.clone();
        let logs = cx.new(|_| LogView::new());
        logs.update(cx, |view, cx| view.follow(api.clone(), id.clone(), cx));
        let diagnose = cx.new(|_| DiagnosePanel::new(api.clone(), id.clone()));
        let resources = cx.new(|_| ResourcesPanel::new(api.clone(), id.clone()));
        let terminal = cx.new(|cx| TerminalPane::new(api, cx));
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self { store, id, tab: Tab::Logs, logs, terminal, env: None, diagnose, probe: None, resources }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn select(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.resources.update(cx, |panel, cx| panel.set_active(tab == Tab::Resources, cx));
        match tab {
            Tab::Diagnose => self.diagnose.update(cx, |panel, cx| panel.refresh(cx)),
            Tab::Probe if self.probe.is_none() => {
                let (api, id) = (self.store.read(cx).api.clone(), self.id.clone());
                self.probe = Some(cx.new(|cx| ProbePanel::new(api, id, window, cx)));
            }
            Tab::Env if self.env.is_none() => self.load_env(cx),
            Tab::Terminal => {
                if self.terminal.read(cx).attached_to() != Some(self.id.as_str()) {
                    let id = self.id.clone();
                    self.terminal.update(cx, |pane, cx| pane.attach(id, cx));
                }
                self.terminal.update(cx, |pane, cx| pane.focus(window, cx));
            }
            _ => {}
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn select_named(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let tab = match name {
            "Info" => Tab::Info,
            "Env" => Tab::Env,
            "Diagnose" => Tab::Diagnose,
            "Probe" => Tab::Probe,
            "Resources" => Tab::Resources,
            "Terminal" => Tab::Terminal,
            _ => Tab::Logs,
        };
        self.select(tab, window, cx);
    }

    fn load_env(&mut self, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let id = self.id.clone();
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.ProcessService/GetEnv", json!({"processId": id})).await;
            let parsed = result.map_err(|err| err.message()).map(|value| {
                let mut pairs: Vec<(String, String)> = match &value["env"] {
                    serde_json::Value::Object(map) => {
                        map.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect()
                    }
                    serde_json::Value::Array(items) => items.iter().map(|item| (text(item, "key"), text(item, "value"))).collect(),
                    _ => Vec::new(),
                };
                pairs.sort();
                pairs
            });
            let _ = this.update(cx, |this, cx| {
                this.env = Some(parsed);
                cx.notify();
            });
        })
        .detach();
    }

    fn tab_button(&self, tab: Tab, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.tab == tab;
        let button = Button::new(label).small().label(label).on_click(cx.listener(move |this, _, window, cx| this.select(tab, window, cx)));
        if selected { button.primary() } else { button.ghost() }
    }
}

impl Render for ProcessPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(process) = self.store.read(cx).processes.get(&self.id).cloned() else {
            return div()
                .p_6()
                .flex()
                .flex_col()
                .gap_3()
                .child(heading("Process not found", cx))
                .child(muted(format!("{} is no longer known to the daemon (removed or expired).", self.id), cx))
                .child(
                    Button::new("back-missing")
                        .label("Back to processes")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Navigate(Route::Processes)))),
                )
                .into_any_element();
        };
        let body = match self.tab {
            Tab::Logs => div().flex_1().min_h_0().child(self.logs.clone()).into_any_element(),
            Tab::Terminal => div().flex_1().min_h_0().child(self.terminal.clone()).into_any_element(),
            Tab::Diagnose => div().flex_1().min_h_0().child(self.diagnose.clone()).into_any_element(),
            Tab::Probe => div().flex_1().min_h_0().children(self.probe.clone()).into_any_element(),
            Tab::Resources => div().flex_1().min_h_0().child(self.resources.clone()).into_any_element(),
            Tab::Info => {
                let workspace = self
                    .store
                    .read(cx)
                    .workspace(&process.workspace_id)
                    .map(|(p, w)| format!("{} ({})", p.name, w.path))
                    .unwrap_or_else(|| process.workspace_id.clone());
                let rows = [
                    ("Process id", process.id.clone()),
                    ("Instance", process.instance_id.clone()),
                    ("Status", process.status.label().to_owned()),
                    ("Health", process.health.clone()),
                    ("App", process.app.clone()),
                    ("Mode", process.mode.clone()),
                    ("Command", command_line(&process)),
                    ("Workdir", process.workdir.clone()),
                    ("Project", workspace),
                    ("Profile", process.profile.clone()),
                    ("PID", if process.pid > 0 { process.pid.to_string() } else { String::new() }),
                    ("Ports", process.ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ")),
                    ("Restarts", process.restarts.to_string()),
                    ("Restart policy", process.restart_policy.clone()),
                    ("Lifetime", process.lifetime.clone()),
                    ("Started", process.started_at.clone()),
                    ("Exited", process.exited_at.clone()),
                    ("Exit code", process.exit_code.map(|c| c.to_string()).unwrap_or_default()),
                    ("Exit signal", process.exit_signal.clone()),
                    ("Log lines", format!("{} stdout, {} stderr", process.stdout_lines, process.stderr_lines)),
                ];
                div()
                    .id("info")
                    .flex_1()
                    .overflow_y_scroll()
                    .children(rows.into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| field(k, v, cx)))
                    .into_any_element()
            }
            Tab::Env => {
                let content = match &self.env {
                    None => muted("Loading…", cx).into_any_element(),
                    Some(Err(err)) => muted(err.clone(), cx).into_any_element(),
                    Some(Ok(pairs)) if pairs.is_empty() => muted("No environment recorded for this process.", cx).into_any_element(),
                    Some(Ok(pairs)) => div().children(pairs.iter().map(|(k, v)| field(k.clone(), v.clone(), cx))).into_any_element(),
                };
                div().id("env").flex_1().overflow_y_scroll().child(content).into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Navigate(Route::Processes)))),
                    )
                    .child(heading(process.display_name().to_owned(), cx))
                    .child(status_tag(&process))
                    .child(div().flex_1())
                    .child(actions(&self.store, &process, "detail-actions")),
            )
            .child(
                div().text_sm().font_family(crate::theme::MONO_FONT).text_color(cx.theme().muted_foreground).child(command_line(&process)),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(self.tab_button(Tab::Logs, "Logs", cx))
                    .child(self.tab_button(Tab::Info, "Info", cx))
                    .child(self.tab_button(Tab::Env, "Env", cx))
                    .child(self.tab_button(Tab::Diagnose, "Diagnose", cx))
                    .child(self.tab_button(Tab::Probe, "Probe", cx))
                    .child(self.tab_button(Tab::Resources, "Resources", cx))
                    .child(self.tab_button(Tab::Terminal, "Terminal", cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .child(body),
            )
            .into_any_element()
    }
}
