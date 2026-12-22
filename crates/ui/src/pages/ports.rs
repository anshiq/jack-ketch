use gpui::{
    App, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window,
    div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::tag::Tag;
use gpui_component::{IconName, Sizable, WindowExt};
use serde_json::{Value, json};

use super::common::{Load, cell, head_row, header, refresh_button, row, state, table};
use super::{Navigate, Route};
use crate::store::{Store, text};
use crate::widgets::muted;

pub struct PortsPage {
    store: Entity<Store>,
    data: Load<(bool, Vec<Value>)>,
    show_all: bool,
}

impl EventEmitter<Navigate> for PortsPage {}

impl PortsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let mut page = Self { store, data: Load::Loading, show_all: false };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.SystemService/ListPorts", json!({})).await;
            let _ = this.update(cx, |this, cx| {
                this.data = match result {
                    Ok(value) => {
                        Load::Ready((value["supported"].as_bool().unwrap_or(true), value["ports"].as_array().cloned().unwrap_or_default()))
                    }
                    Err(err) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_kill(&self, port: u64, pid: u64, command: String, window: &mut Window, cx: &mut App) {
        let store = self.store.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let store = store.clone();
            let command = command.clone();
            dialog
                .title(format!("Stop the process on port {port}?"))
                .child(muted(format!("This sends SIGTERM to pid {pid} ({command}), which jack-ketch does not manage."), cx))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("kill-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("kill-ok").danger().label("Stop it").on_click(move |_, window, cx| {
                            store.update(cx, |s, cx| {
                                s.act(
                                    "jackketch.v1.SystemService/KillPortHolder",
                                    json!({"port": port, "pid": pid}),
                                    format!("Signalled pid {pid}"),
                                    cx,
                                )
                            });
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

impl Render for PortsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= px(1000.);
        let (supported, all): (bool, &[Value]) = match &self.data {
            Load::Ready((supported, list)) => (*supported, list),
            _ => (true, &[]),
        };
        let ports: Vec<&Value> = all.iter().filter(|p| self.show_all || p["managed"].is_object() || !p["declared"].is_null()).collect();
        let columns: Vec<(&'static str, Option<f32>)> = if wide {
            vec![
                ("PORT", Some(70.)),
                ("ADDRESS", Some(130.)),
                ("PROCESS", None),
                ("PID", Some(70.)),
                ("OWNER", Some(120.)),
                ("", Some(90.)),
            ]
        } else {
            vec![("PORT", Some(64.)), ("PROCESS", None), ("OWNER", Some(100.)), ("", Some(76.))]
        };
        let rows: Vec<_> = ports
            .iter()
            .enumerate()
            .map(|(index, p)| {
                let port = p["port"].as_u64().unwrap_or(0);
                let pid = p["pid"].as_u64().unwrap_or(0);
                let managed = p["managed"].as_object().cloned();
                let command = text(p, "command");
                let owner = match &managed {
                    Some(m) => Tag::success()
                        .outline()
                        .child(m.get("app").and_then(Value::as_str).filter(|a| !a.is_empty()).unwrap_or("managed").to_owned()),
                    None => Tag::secondary().outline().child("other"),
                };
                let action = match managed {
                    Some(m) => {
                        let id = m.get("processId").and_then(Value::as_str).unwrap_or_default().to_owned();
                        Button::new(("port-open", index))
                            .ghost()
                            .xsmall()
                            .label("Open")
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(Route::Process(id.clone())))))
                            .into_any_element()
                    }
                    None if pid > 0 => Button::new(("port-kill", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::CircleX)
                        .label("Stop")
                        .on_click(cx.listener(move |this, _, window, cx| this.confirm_kill(port, pid, command.clone(), window, cx)))
                        .into_any_element(),
                    None => div().into_any_element(),
                };
                if wide {
                    row(cx)
                        .child(cell(Some(70.), port.to_string()))
                        .child(cell(Some(130.), text(p, "address")))
                        .child(cell(None, text(p, "command")))
                        .child(cell(Some(70.), if pid > 0 { pid.to_string() } else { "–".into() }))
                        .child(div().w(px(120.)).flex_shrink_0().child(owner))
                        .child(div().w(px(90.)).flex_shrink_0().child(action))
                } else {
                    row(cx)
                        .child(cell(Some(64.), port.to_string()))
                        .child(cell(None, if pid > 0 { format!("{} · {pid}", text(p, "command")) } else { text(p, "command") }))
                        .child(div().w(px(100.)).flex_shrink_0().child(owner))
                        .child(div().w(px(76.)).flex_shrink_0().child(action))
                }
            })
            .collect();
        let toggle = Button::new("ports-all").small().label(if self.show_all { "Managed only" } else { "All listeners" }).on_click(
            cx.listener(|this, _, _, cx| {
                this.show_all = !this.show_all;
                cx.notify();
            }),
        );
        let note = if supported { format!("{} shown", ports.len()) } else { "port scanning is not supported on this system".into() };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Ports", note, cx)
                    .child(toggle.ghost())
                    .child(refresh_button("ports-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(table(cx).id("ports-table").flex_1().overflow_y_scroll().child(head_row(&columns, cx)).children(rows).children(state(
                &self.data,
                ports.is_empty(),
                "No listening ports from managed processes. Use “All listeners” to see every port.",
                cx,
            )))
    }
}
