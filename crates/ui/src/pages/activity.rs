use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::tag::Tag;
use gpui_component::{ActiveTheme, Sizable};
use serde_json::{Value, json};

use super::common::{Load, ago, clock, header, refresh_button, state, table};
use super::{Navigate, Route};
use crate::store::{Store, text};
use crate::widgets::{card, muted};

const PAGE: usize = 200;

pub struct ActivityPage {
    store: Entity<Store>,
    events: Load<Vec<Value>>,
    next_before: String,
    has_more: bool,
    rate: Option<Value>,
    scope: Option<String>,
    filter: Entity<InputState>,
}

impl EventEmitter<Navigate> for ActivityPage {}

pub fn event_tag(kind: &str) -> Tag {
    let tag = if kind.contains("crash") || kind.contains("fail") || kind.contains("alert") || kind.contains("error") {
        Tag::danger()
    } else if kind.contains("exit") || kind.contains("stop") || kind.contains("removed") {
        Tag::secondary()
    } else if kind.contains("start") || kind.contains("ready") || kind.contains("restart") {
        Tag::success()
    } else {
        Tag::info()
    };
    tag.outline().child(kind.to_owned())
}

fn summary(payload: &Value) -> String {
    match payload {
        Value::Object(map) if map.is_empty() => String::new(),
        Value::Object(map) => map
            .iter()
            .filter(|(_, v)| !v.is_null() && *v != &Value::String(String::new()))
            .map(|(k, v)| format!("{k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
            .collect::<Vec<_>>()
            .join("  "),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

impl ActivityPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by event type, process or detail"));
        cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&store, |this: &mut Self, store, cx| {
            if store.read(cx).scope != this.scope {
                this.refresh(cx);
            }
        })
        .detach();
        let mut page = Self { store, events: Load::Loading, next_before: String::new(), has_more: false, rate: None, scope: None, filter };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.scope = self.store.read(cx).scope.clone();
        self.load(false, cx);
    }

    fn load(&mut self, more: bool, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let workspace = self.scope.clone().unwrap_or_default();
        let before = if more { self.next_before.clone() } else { String::new() };
        let events_body = json!({"workspaceId": workspace, "limit": PAGE, "order": "desc", "before": before});
        let rate_body = json!({"workspaceId": workspace, "windowMs": 3_600_000, "buckets": 60});
        cx.spawn(async move |this, cx| {
            let events = api.call("jackketch.v1.EventService/ListEvents", events_body).await;
            let rate = if more { None } else { api.call("jackketch.v1.LogService/ErrorRate", rate_body).await.ok() };
            let _ = this.update(cx, |this, cx| {
                match events {
                    Ok(value) => {
                        let list = value["events"].as_array().cloned().unwrap_or_default();
                        this.next_before = text(&value, "nextBefore");
                        this.has_more = value["hasMore"] == Value::Bool(true);
                        this.events = match (more, std::mem::replace(&mut this.events, Load::Loading)) {
                            (true, Load::Ready(mut existing)) => {
                                existing.extend(list);
                                Load::Ready(existing)
                            }
                            _ => Load::Ready(list),
                        };
                    }
                    Err(err) => this.events = Load::Failed(err.message().into()),
                }
                if rate.is_some() {
                    this.rate = rate;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_rate(&self, wide: bool, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let rate = self.rate.as_ref()?;
        let mut series: Vec<&Value> = rate["series"].as_array()?.iter().filter(|s| s["total"].as_u64().unwrap_or(0) > 0).collect();
        if series.is_empty() {
            return Some(card(cx).child(muted("No errors logged by running processes in the last hour.", cx)).into_any_element());
        }
        series.sort_by_key(|s| std::cmp::Reverse(s["total"].as_u64().unwrap_or(0)));
        let danger = cx.theme().danger;
        let lines = series.iter().take(6).enumerate().map(|(index, s)| {
            let counts: Vec<u64> = s["counts"].as_array().map(|c| c.iter().map(|v| v.as_u64().unwrap_or(0)).collect()).unwrap_or_default();
            let peak = counts.iter().copied().max().unwrap_or(1).max(1);
            let name = match text(s, "app") {
                a if a.is_empty() => text(s, "command"),
                a => a,
            };
            let id = text(s, "processId");
            let bars = counts.into_iter().map(move |c| {
                let height = if c == 0 { 1. } else { 4. + 20. * c as f32 / peak as f32 };
                div().w(px(if wide { 4. } else { 2. })).h(px(height)).rounded(px(1.)).bg(if c == 0 { danger.opacity(0.15) } else { danger })
            });
            div()
                .id(("rate", index))
                .flex()
                .items_end()
                .gap_3()
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(Route::Process(id.clone())))))
                .child(div().w(px(if wide { 160. } else { 100. })).flex_shrink_0().text_sm().truncate().child(name))
                .child(div().flex().flex_shrink_0().items_end().gap_px().h(px(24.)).children(bars))
                .child(muted(
                    if wide {
                        format!("{} errors", s["total"].as_u64().unwrap_or(0))
                    } else {
                        s["total"].as_u64().unwrap_or(0).to_string()
                    },
                    cx,
                ))
        });
        Some(
            card(cx)
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Errors in the last hour"))
                .children(lines)
                .into_any_element(),
        )
    }
}

impl Render for ActivityPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= px(1000.);
        let query = self.filter.read(cx).value().to_lowercase();
        let store = self.store.read(cx);
        let all: &[Value] = match &self.events {
            Load::Ready(list) => list,
            _ => &[],
        };
        let rows: Vec<(Value, String, String)> = all
            .iter()
            .filter_map(|e| {
                let id = text(e, "processId");
                let name = store.processes.get(&id).map_or_else(|| id.clone(), |p| p.display_name().to_owned());
                let detail = summary(&e["payload"]);
                let hay = format!("{} {name} {detail}", text(e, "type")).to_lowercase();
                (query.is_empty() || hay.contains(&query)).then(|| (e.clone(), name, detail))
            })
            .collect();
        let shown = rows.len();
        let rendered = rows
            .into_iter()
            .enumerate()
            .map(|(index, (event, name, detail))| {
                let id = text(&event, "processId");
                let ts = event["ts"].as_i64().unwrap_or(0);
                let at = clock(ts);
                div()
                    .id(("event", index))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().secondary_hover))
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(at.clone()).build(window, cx))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if !id.is_empty() {
                            cx.emit(Navigate(Route::Process(id.clone())));
                        }
                    }))
                    .child(div().w(px(if wide { 80. } else { 64. })).flex_shrink_0().child(ago(ts)))
                    .child(div().w(px(if wide { 190. } else { 150. })).flex_shrink_0().child(event_tag(&text(&event, "type"))))
                    .child(div().w(px(if wide { 160. } else { 90. })).flex_shrink_0().truncate().child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(80.))
                            .truncate()
                            .text_xs()
                            .font_family(crate::theme::MONO_FONT)
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    )
            })
            .collect::<Vec<_>>();
        let rate = self.render_rate(wide, cx);
        let more = self.has_more.then(|| {
            div().p_3().flex().justify_center().child(
                Button::new("events-more")
                    .ghost()
                    .small()
                    .label("Load older events")
                    .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
            )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Activity", format!("{shown} events"), cx)
                    .child(refresh_button("activity-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .children(rate)
            .child(Input::new(&self.filter).cleanable(true))
            .child(table(cx).id("events-table").flex_1().overflow_y_scroll().children(rendered).children(more).children(state(
                &self.events,
                shown == 0,
                "No events yet.",
                cx,
            )))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::summary;

    #[test]
    fn payload_summary_skips_empty_values() {
        assert_eq!(summary(&json!({"pid": 12, "reason": "", "signal": null, "code": "x"})), "pid=12  code=x");
        assert_eq!(summary(&json!({})), "");
        assert_eq!(summary(&json!(null)), "");
    }
}
