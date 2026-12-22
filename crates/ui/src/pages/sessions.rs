use gpui::{Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div};
use gpui_component::Sizable;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::tag::Tag;
use serde_json::{Value, json};

use super::common::{Load, ago, cell, clock, head_row, header, refresh_button, row, state, table};
use crate::store::{Store, text};

pub struct SessionsPage {
    store: Entity<Store>,
    data: Load<Vec<Value>>,
    scope: Option<String>,
    show_closed: bool,
}

impl SessionsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this: &mut Self, store, cx| {
            if store.read(cx).scope != this.scope {
                this.refresh(cx);
            }
        })
        .detach();
        let mut page = Self { store, data: Load::Loading, scope: None, show_closed: false };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.scope = store.scope.clone();
        let api = store.api.clone();
        let body = json!({"workspaceId": self.scope.clone().unwrap_or_default()});
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.SessionService/ListSessions", body).await;
            let _ = this.update(cx, |this, cx| {
                this.data = match result {
                    Ok(value) => Load::Ready(value["sessions"].as_array().cloned().unwrap_or_default()),
                    Err(err) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

fn closed(session: &Value) -> bool {
    session["closedAt"].as_i64().is_some_and(|c| c > 0)
}

impl Render for SessionsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= gpui::px(1000.);
        let all: &[Value] = match &self.data {
            Load::Ready(list) => list,
            _ => &[],
        };
        let mut sessions: Vec<&Value> = all.iter().filter(|s| self.show_closed || !closed(s)).collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s["lastSeenAt"].as_i64().unwrap_or(0)));
        let open = all.iter().filter(|s| !closed(s)).count();
        let show_project = wide || self.scope.is_none();
        let mut columns = vec![("CLIENT", None), ("LAST SEEN", Some(80.)), ("STATE", Some(70.))];
        if show_project {
            columns.insert(1, ("PROJECT", Some(110.)));
        }
        if wide {
            columns.insert(0, ("KIND", Some(70.)));
            columns.insert(3, ("STARTED", Some(80.)));
        }
        let rows: Vec<_> = sessions
            .iter()
            .map(|s| {
                let client = [text(s, "harness"), text(s, "clientName"), text(s, "harnessVersion")]
                    .into_iter()
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let workspace = text(s, "workspaceId");
                let project = self.store.read(cx).workspace(&workspace).map_or(workspace.clone(), |(p, _)| p.name.clone());
                let state = if closed(s) { Tag::secondary().outline().child("closed") } else { Tag::success().outline().child("open") };
                let started = ago(s["startedAt"].as_i64().unwrap_or(0));
                let mut line = row(cx);
                if wide {
                    line = line.child(cell(Some(70.), text(s, "kind")));
                }
                line = line.child(cell(None, if client.is_empty() { text(s, "id") } else { client }));
                if show_project {
                    line = line.child(cell(Some(110.), project));
                }
                if wide {
                    line = line.child(cell(Some(80.), started));
                }
                line.child(cell(Some(80.), ago(s["lastSeenAt"].as_i64().unwrap_or(0))).id(gpui::SharedString::from(text(s, "id"))).tooltip(
                    {
                        let at = clock(s["lastSeenAt"].as_i64().unwrap_or(0));
                        move |window, cx| gpui_component::tooltip::Tooltip::new(at.clone()).build(window, cx)
                    },
                ))
                .child(div().w(gpui::px(70.)).child(state))
            })
            .collect();
        let toggle = Button::new("sessions-closed").small().label(if self.show_closed { "Hide closed" } else { "Show closed" }).on_click(
            cx.listener(|this, _, _, cx| {
                this.show_closed = !this.show_closed;
                cx.notify();
            }),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Sessions", format!("{open} open"), cx)
                    .child(if self.show_closed { toggle.primary() } else { toggle.ghost() })
                    .child(refresh_button("sessions-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(
                table(cx).id("sessions-table").flex_1().overflow_y_scroll().child(head_row(&columns, cx)).children(rows).children(state(
                    &self.data,
                    sessions.is_empty(),
                    "No agent or UI sessions.",
                    cx,
                )),
            )
    }
}
