use std::collections::VecDeque;
use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::tag::Tag;
use gpui_component::{ActiveTheme, IconName, Sizable};
use jk_client::Api;
use serde_json::{Value, json};

use super::common::Load;
use crate::store::text;
use crate::widgets::{card, confirm, field, muted};

const SAMPLES: usize = 60;
const METHODS: [&str; 6] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

pub struct DiagnosePanel {
    api: Api,
    id: String,
    data: Load<Value>,
}

impl DiagnosePanel {
    pub fn new(api: Api, id: String) -> Self {
        Self { api, id, data: Load::Loading }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.data = Load::Loading;
        let (api, id) = (self.api.clone(), self.id.clone());
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.ProcessService/Diagnose", json!({"processId": id})).await;
            let _ = this.update(cx, |this, cx| {
                this.data = match result {
                    Ok(value) => Load::Ready(value),
                    Err(err) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

pub fn actor_label(actor: &str) -> &'static str {
    match actor {
        "user" => "You need to act",
        "agent_with_approval" => "Fixable with your approval",
        "agent" => "The agent can fix this",
        _ => "",
    }
}

impl Render for DiagnosePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let d = match &self.data {
            Load::Loading => return div().p_4().child(muted("Diagnosing…", cx)).into_any_element(),
            Load::Failed(err) => return div().p_4().child(muted(err.clone(), cx)).into_any_element(),
            Load::Ready(d) => d.clone(),
        };
        let theme = cx.theme();
        let category = text(&d, "category");
        let failing = d["failing"] == Value::Bool(true);
        if !failing && (category.is_empty() || category == "none") {
            return div()
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().text_color(theme.success).child("Nothing looks wrong with this process."))
                .child(
                    Button::new("diagnose-again")
                        .ghost()
                        .xsmall()
                        .icon(IconName::RefreshCw)
                        .label("Check again")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
                .into_any_element();
        }
        let actor = actor_label(&text(&d, "actor"));
        let issues = d["issues"].as_array().cloned().unwrap_or_default();
        let missing = d["missing_env"].as_array().cloned().unwrap_or_default();
        let tail = strings(&d["tail"]);
        let service = d.get("service").filter(|s| s.is_object()).cloned();
        div()
            .id("diagnose")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Tag::danger().outline().child(category.replace('_', " ")))
                    .children((!actor.is_empty()).then(|| div().text_sm().text_color(theme.warning).child(actor)))
                    .child(div().flex_1())
                    .child(
                        Button::new("diagnose-refresh")
                            .ghost()
                            .xsmall()
                            .icon(IconName::RefreshCw)
                            .label("Check again")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            )
            .child(div().text_base().font_weight(gpui::FontWeight::SEMIBOLD).child(text(&d, "summary")))
            .children((!text(&d, "guidance").is_empty()).then(|| muted(text(&d, "guidance"), cx)))
            .children(issues.iter().map(|issue| {
                let fixes = issue["fixes"].as_array().cloned().unwrap_or_default();
                card(cx)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(text(issue, "summary")))
                    .children(
                        strings(&issue["evidence"])
                            .into_iter()
                            .take(3)
                            .map(|e| div().text_xs().font_family(crate::theme::MONO_FONT).text_color(theme.danger).truncate().child(e)),
                    )
                    .children(strings(&issue["steps"]).into_iter().map(|s| muted(format!("• {s}"), cx)))
                    .children(fixes.iter().map(|f| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().font_family(crate::theme::MONO_FONT).child(text(f, "command")))
                            .child(muted(text(f, "description"), cx))
                            .children((f["needs_approval"] == Value::Bool(true)).then(|| Tag::warning().outline().child("needs approval")))
                    }))
            }))
            .children((!missing.is_empty()).then(|| {
                card(cx)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("Missing environment variables"))
                    .children(missing.iter().map(|m| {
                        let mut detail = Vec::new();
                        for (label, key) in [("hint", "hint"), ("example", "example"), ("add to", "add_to")] {
                            let v = text(m, key);
                            if !v.is_empty() {
                                detail.push(format!("{label}: {v}"));
                            }
                        }
                        field(text(m, "key"), detail.join(" · "), cx)
                    }))
            }))
            .children(service.map(|s| {
                muted(
                    format!(
                        "Needs service {} on {}:{}{}",
                        text(&s, "name"),
                        text(&s, "host"),
                        s["port"].as_u64().unwrap_or(0),
                        if text(&s, "run_hint").is_empty() { String::new() } else { format!(" · {}", text(&s, "run_hint")) }
                    ),
                    cx,
                )
            }))
            .children((!tail.is_empty()).then(|| {
                card(cx)
                    .flex()
                    .flex_col()
                    .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("Last lines"))
                    .children(tail.into_iter().map(|l| div().text_xs().font_family(crate::theme::MONO_FONT).whitespace_nowrap().child(l)))
            }))
            .into_any_element()
    }
}

pub struct ProbePanel {
    api: Api,
    id: String,
    method: usize,
    url: Entity<InputState>,
    body: Entity<InputState>,
    expect: Entity<InputState>,
    result: Option<Load<Value>>,
}

impl ProbePanel {
    pub fn new(api: Api, id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            api,
            id,
            method: 0,
            url: cx.new(|cx| InputState::new(window, cx).placeholder("path like /health, or a full http:// URL")),
            body: cx.new(|cx| InputState::new(window, cx).placeholder("request body (optional)")),
            expect: cx.new(|cx| InputState::new(window, cx).placeholder("expect status")),
            result: None,
        }
    }

    fn send(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let expect = self.expect.read(cx).value().trim().parse::<u64>().unwrap_or(0);
        let body = json!({
            "process_id": self.id, "method": METHODS[self.method], "url": self.url.read(cx).value().trim(),
            "body": self.body.read(cx).value().to_string(), "expect_status": expect, "confirmed": confirmed,
        });
        self.result = Some(Load::Loading);
        let api = self.api.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.call("jackketch.v1.ProcessService/Probe", body).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(value) if value["needsConfirmation"] == Value::Bool(true) => {
                        this.result = None;
                        let panel = cx.entity();
                        confirm(window, cx, "Send this request?", text(&value, "reason"), "Send", false, move |window, cx| {
                            panel.update(cx, |panel, cx| panel.send(true, window, cx));
                        });
                    }
                    Ok(value) => this.result = Some(Load::Ready(value)),
                    Err(err) => this.result = Some(Load::Failed(err.message().into())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_result(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let theme = cx.theme();
        let value = match self.result.as_ref()? {
            Load::Loading => return Some(muted("Sending…", cx).into_any_element()),
            Load::Failed(err) => return Some(div().text_sm().text_color(theme.danger).child(err.clone()).into_any_element()),
            Load::Ready(value) => value,
        };
        let ok = value["ok"] == Value::Bool(true);
        let status = value["status"].as_u64().unwrap_or(0);
        let mut facts = vec![format!("{} ms", value["duration_ms"].as_i64().unwrap_or(0))];
        if !text(value, "credential").is_empty() {
            facts.push(format!("credential {} ({})", text(value, "credential"), text(value, "credential_status")));
        }
        if value["error_logs"].as_u64().unwrap_or(0) > 0 {
            facts.push(format!("{} error line(s) in the logs", value["error_logs"]));
        }
        let logs = value["logs"].as_array().cloned().unwrap_or_default();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(if ok { Tag::success() } else { Tag::danger() }.outline().child(
                            match (status, text(value, "status_text")) {
                                (0, _) => "no response".to_owned(),
                                (_, label) if label.starts_with(&status.to_string()) => label,
                                (_, label) => format!("{status} {label}").trim().to_owned(),
                            },
                        ))
                        .child(muted(facts.join(" · "), cx)),
                )
                .children((!text(value, "error").is_empty()).then(|| div().text_sm().text_color(theme.danger).child(text(value, "error"))))
                .children(strings(&value["failures"]).into_iter().map(|f| div().text_sm().text_color(theme.danger).child(format!("✗ {f}"))))
                .children(
                    (!text(value, "credential_hint").is_empty())
                        .then(|| div().text_sm().text_color(theme.warning).child(text(value, "credential_hint"))),
                )
                .child(
                    card(cx)
                        .font_family(crate::theme::MONO_FONT)
                        .text_xs()
                        .children(text(value, "body").lines().take(40).map(|l| div().whitespace_nowrap().child(l.to_owned()))),
                )
                .children((!logs.is_empty()).then(|| {
                    card(cx)
                        .flex()
                        .flex_col()
                        .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("Logs during the request"))
                        .children(logs.iter().map(|l| {
                            let color = if text(l, "stream") == "stderr" { theme.danger } else { theme.foreground };
                            div()
                                .text_xs()
                                .font_family(crate::theme::MONO_FONT)
                                .whitespace_nowrap()
                                .text_color(color)
                                .child(text(l, "line"))
                        }))
                }))
                .into_any_element(),
        )
    }
}

impl Render for ProbePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let method = METHODS[self.method];
        let result = self.render_result(cx);
        div()
            .id("probe")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(muted(
                "Send a request to this process and see the response with the log lines it produced. Non-GET or remote requests ask first.",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("probe-method")
                            .outline()
                            .small()
                            .w(px(80.))
                            .label(method)
                            .tooltip("Click to change the method")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.method = (this.method + 1) % METHODS.len();
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1().child(Input::new(&self.url)))
                    .child(div().w(px(120.)).child(Input::new(&self.expect)))
                    .child(
                        Button::new("probe-send")
                            .primary()
                            .small()
                            .icon(IconName::Play)
                            .label("Send")
                            .on_click(cx.listener(|this, _, window, cx| this.send(false, window, cx))),
                    ),
            )
            .children((method != "GET" && method != "HEAD").then(|| Input::new(&self.body)))
            .children(result)
    }
}

pub struct ResourcesPanel {
    api: Api,
    id: String,
    latest: Option<Value>,
    cpu: VecDeque<f64>,
    memory: VecDeque<f64>,
    error: Option<SharedString>,
    poll: Option<Task<()>>,
}

impl ResourcesPanel {
    pub fn new(api: Api, id: String) -> Self {
        Self { api, id, latest: None, cpu: VecDeque::new(), memory: VecDeque::new(), error: None, poll: None }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            self.poll = None;
            return;
        }
        if self.poll.is_some() {
            return;
        }
        let (api, id) = (self.api.clone(), self.id.clone());
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let result = api.call("jackketch.v1.ProcessService/GetResourceUsage", json!({"processId": id})).await;
                if this.update(cx, |this, cx| this.push(result, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        }));
    }

    fn push(&mut self, result: Result<Value, jk_client::ApiError>, cx: &mut Context<Self>) {
        match result {
            Ok(value) => {
                self.error = None;
                self.cpu.push_back(value["cpuPercent"].as_f64().unwrap_or(0.));
                self.memory.push_back(value["rssBytes"].as_f64().or_else(|| value["memoryBytes"].as_f64()).unwrap_or(0.));
                while self.cpu.len() > SAMPLES {
                    self.cpu.pop_front();
                    self.memory.pop_front();
                }
                self.latest = Some(value);
            }
            Err(err) => self.error = Some(err.message().into()),
        }
        cx.notify();
    }
}

pub fn bytes(value: f64) -> String {
    match value {
        v if v >= 1_073_741_824. => format!("{:.1} GiB", v / 1_073_741_824.),
        v if v >= 1_048_576. => format!("{:.1} MiB", v / 1_048_576.),
        v if v >= 1024. => format!("{:.0} KiB", v / 1024.),
        v => format!("{v:.0} B"),
    }
}

fn spark(samples: &VecDeque<f64>, color: gpui::Hsla) -> impl IntoElement {
    let peak = samples.iter().copied().fold(0.0_f64, f64::max).max(f64::EPSILON);
    div()
        .flex()
        .items_end()
        .gap_px()
        .h(px(48.))
        .children(samples.iter().map(move |v| div().w(px(5.)).h(px((2. + 46. * (v / peak)) as f32)).rounded(px(1.)).bg(color)))
}

impl Render for ResourcesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let Some(latest) = &self.latest else {
            return div().p_4().child(muted(self.error.clone().unwrap_or_else(|| "Sampling…".into()), cx)).into_any_element();
        };
        let cpu = latest["cpuPercent"].as_f64().unwrap_or(0.);
        let rss = latest["rssBytes"].as_f64().or_else(|| latest["memoryBytes"].as_f64()).unwrap_or(0.);
        let ports = latest["ports"].as_array().map(|p| p.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        div()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        card(cx)
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(muted("CPU", cx))
                            .child(div().text_xl().child(format!("{cpu:.1}%")))
                            .child(spark(&self.cpu, theme.info)),
                    )
                    .child(
                        card(cx)
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(muted("Memory (RSS, with children)", cx))
                            .child(div().text_xl().child(bytes(rss)))
                            .child(spark(&self.memory, theme.success)),
                    ),
            )
            .child(field("Threads", latest["threads"].as_u64().unwrap_or(0).to_string(), cx))
            .child(field("Open files", latest["openFds"].as_u64().unwrap_or(0).to_string(), cx))
            .child(field("Child processes", latest["children"].as_u64().unwrap_or(0).to_string(), cx))
            .child(field("Ports", ports, cx))
            .children(self.error.clone().map(|e| muted(e, cx)))
            .into_any_element()
    }
}
