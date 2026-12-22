use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
};
use gpui_component::ActiveTheme;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::tag::Tag;
use serde_json::{Value, json};

use super::common::{Load, ago, cell, head_row, header, refresh_button, row, state, table};
use crate::store::{Store, text};

pub struct AuditPage {
    store: Entity<Store>,
    data: Load<Vec<Value>>,
    scope: Option<String>,
    filter: Entity<InputState>,
}

impl AuditPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by action, result, harness or arguments"));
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
        let mut page = Self { store, data: Load::Loading, scope: None, filter };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.scope = store.scope.clone();
        let api = store.api.clone();
        let body = json!({"workspaceId": self.scope.clone().unwrap_or_default(), "limit": 500});
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.AuditService/ListAudit", body).await;
            let _ = this.update(cx, |this, cx| {
                this.data = match result {
                    Ok(value) => Load::Ready(value["entries"].as_array().cloned().unwrap_or_default()),
                    Err(err) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for AuditPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= gpui::px(1000.);
        let query = self.filter.read(cx).value().to_lowercase();
        let all: &[Value] = match &self.data {
            Load::Ready(list) => list,
            _ => &[],
        };
        let entries: Vec<&Value> = all
            .iter()
            .filter(|e| {
                query.is_empty()
                    || format!("{} {} {} {}", text(e, "action"), text(e, "result"), text(e, "harness"), text(e, "args"))
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        let columns: Vec<(&'static str, Option<f32>)> = if wide {
            vec![
                ("WHEN", Some(80.)),
                ("ACTION", Some(220.)),
                ("RESULT", Some(110.)),
                ("BY", Some(110.)),
                ("ARGUMENTS", None),
                ("MS", Some(50.)),
            ]
        } else {
            vec![("WHEN", Some(64.)), ("ACTION", None), ("RESULT", Some(96.))]
        };
        let rows: Vec<_> = entries
            .iter()
            .map(|e| {
                let result = text(e, "result");
                let tag = if result == "ok" {
                    Tag::success()
                } else if result.contains("denied") {
                    Tag::warning()
                } else {
                    Tag::danger()
                };
                let by = match text(e, "harness") {
                    h if h.is_empty() => "web".to_owned(),
                    h => h,
                };
                if !wide {
                    return row(cx)
                        .child(cell(Some(64.), ago(e["ts"].as_i64().unwrap_or(0))))
                        .child(cell(None, format!("{} · {by}", text(e, "action"))))
                        .child(div().w(gpui::px(96.)).flex_shrink_0().child(tag.outline().child(result)));
                }
                row(cx)
                    .child(cell(Some(80.), ago(e["ts"].as_i64().unwrap_or(0))))
                    .child(cell(Some(220.), text(e, "action")))
                    .child(div().w(gpui::px(110.)).flex_shrink_0().child(tag.outline().child(result)))
                    .child(cell(Some(110.), by))
                    .child(
                        cell(None, text(e, "args")).font_family(crate::theme::MONO_FONT).text_xs().text_color(cx.theme().muted_foreground),
                    )
                    .child(cell(Some(50.), e["durationMs"].as_i64().unwrap_or(0).to_string()))
            })
            .collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Audit", format!("{} of {} actions", entries.len(), all.len()), cx)
                    .child(refresh_button("audit-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(Input::new(&self.filter).cleanable(true))
            .child(table(cx).id("audit-table").flex_1().overflow_y_scroll().child(head_row(&columns, cx)).children(rows).children(state(
                &self.data,
                entries.is_empty(),
                "No audited actions.",
                cx,
            )))
    }
}
