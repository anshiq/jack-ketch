use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme, IconName, Sizable};
use jk_proto::Process;
use serde_json::json;

use super::{Navigate, Route};
use crate::store::Store;
use crate::widgets::{command_line, heading, muted, short_id, status_tag};

pub struct ProcessesPage {
    store: Entity<Store>,
    filter: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Navigate> for ProcessesPage {}

impl ProcessesPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name, command, id, port or status"));
        let subs = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        Self { store, filter, _subs: subs }
    }
}

pub fn matches(process: &Process, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    let haystack = format!(
        "{} {} {} {} {}",
        process.display_name(),
        command_line(process),
        process.id,
        process.status.label(),
        process.ports.iter().map(u16::to_string).collect::<Vec<_>>().join(" ")
    );
    query.split_whitespace().all(|word| haystack.to_lowercase().contains(word))
}

pub fn actions(store: &Entity<Store>, process: &Process, prefix: &'static str) -> gpui::Div {
    let id = process.id.clone();
    let name = process.display_name().to_owned();
    let mut row = div().flex().gap_1();
    let (restart, stop, remove) = (store.clone(), store.clone(), store.clone());
    let (rid, sid, xid) = (id.clone(), id.clone(), id.clone());
    let (rname, sname, xname) = (name.clone(), name.clone(), name);
    row =
        row.child(Button::new((prefix, 0usize)).ghost().xsmall().icon(IconName::RotateCw).tooltip("Restart").on_click(move |_, _, cx| {
            cx.stop_propagation();
            restart.update(cx, |s, cx| {
                s.act("jackketch.v1.ProcessService/Restart", json!({"processId": rid}), format!("Restarted {rname}"), cx)
            });
        }));
    if process.status.is_live() {
        row = row.child(Button::new((prefix, 1usize)).ghost().xsmall().icon(IconName::Square).tooltip("Stop").on_click(move |_, _, cx| {
            cx.stop_propagation();
            stop.update(cx, |s, cx| s.act("jackketch.v1.ProcessService/Stop", json!({"processId": sid}), format!("Stopped {sname}"), cx));
        }));
    } else {
        row =
            row.child(Button::new((prefix, 2usize)).ghost().xsmall().icon(IconName::Delete).tooltip("Remove").on_click(move |_, _, cx| {
                cx.stop_propagation();
                remove.update(cx, |s, cx| {
                    s.act("jackketch.v1.ProcessService/Remove", json!({"processId": xid}), format!("Removed {xname}"), cx)
                });
            }));
    }
    row
}

impl Render for ProcessesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().width < px(1000.);
        let query = self.filter.read(cx).value().to_string();
        let store = self.store.read(cx);
        let processes: Vec<Process> = store.scoped().into_iter().filter(|p| matches(p, &query)).cloned().collect();
        let total = store.scoped().len();
        let theme = cx.theme();
        let header = div()
            .flex()
            .px_3()
            .py_2()
            .gap_3()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .child(div().w(px(96.)).flex_shrink_0().child("STATUS"))
            .child(div().flex_1().min_w(px(120.)).child("NAME"))
            .when(!compact, |row| {
                row.child(div().w(px(80.)).child("ID"))
                    .child(div().w(px(70.)).child("PID"))
                    .child(div().w(px(110.)).child("PORTS"))
                    .child(div().w(px(70.)).child("RESTARTS"))
            })
            .child(div().w(px(64.)).flex_shrink_0());
        let rows = processes.iter().enumerate().map(|(index, process)| {
            let id = process.id.clone();
            let ports = process.ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
            div()
                .id(("process-row", index))
                .flex()
                .items_center()
                .px_3()
                .py_2()
                .gap_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .cursor_pointer()
                .hover(|s| s.bg(cx.theme().secondary_hover))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(Route::Process(id.clone())))))
                .child(div().w(px(96.)).flex_shrink_0().child(status_tag(process)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().truncate().child(process.display_name().to_owned()))
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).truncate().child(if compact && !ports.is_empty() {
                            format!("{} · :{ports}", command_line(process))
                        } else {
                            command_line(process)
                        })),
                )
                .when(!compact, |row| {
                    row.child(div().w(px(80.)).text_xs().font_family(crate::theme::MONO_FONT).child(short_id(&process.id)))
                        .child(div().w(px(70.)).text_sm().child(if process.pid > 0 && process.status.is_live() {
                            process.pid.to_string()
                        } else {
                            "–".into()
                        }))
                        .child(div().w(px(110.)).text_sm().truncate().child(ports.clone()))
                        .child(div().w(px(70.)).text_sm().child(process.restarts.to_string()))
                })
                .child(div().w(px(64.)).flex_shrink_0().child(actions(&self.store, process, "row-actions")))
        });
        let store_for_start = self.store.clone();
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
                    .child(heading("Processes", cx))
                    .child(muted(format!("{} of {total}", processes.len()), cx))
                    .child(div().flex_1())
                    .child(Button::new("start-process").primary().small().icon(IconName::Play).label("Start process").on_click(
                        move |_, window, cx| {
                            crate::start_dialog::open(store_for_start.clone(), window, cx);
                        },
                    )),
            )
            .child(Input::new(&self.filter).cleanable(true))
            .child(
                div()
                    .id("process-table")
                    .flex_1()
                    .overflow_y_scroll()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(header)
                    .children(rows)
                    .empty_note(processes.is_empty(), total, cx),
            )
    }
}

trait NoRows {
    fn empty_note(self, empty: bool, total: usize, cx: &gpui::App) -> Self;
}

impl NoRows for gpui::Stateful<gpui::Div> {
    fn empty_note(self, empty: bool, total: usize, cx: &gpui::App) -> Self {
        if !empty {
            return self;
        }
        let text = if total == 0 {
            "No processes yet. Start one, or let an agent start one through MCP."
        } else {
            "No process matches the filter."
        };
        self.child(div().p_6().child(muted(text, cx)))
    }
}

#[cfg(test)]
mod tests {
    use jk_proto::{Process, ProcessStatus};

    use super::matches;
    use crate::widgets::short_id;

    #[test]
    fn filter_matches_every_word_across_fields() {
        let process = Process {
            id: "proc_abc".into(),
            app: "web".into(),
            command: "npm".into(),
            args: vec!["run".into(), "dev".into()],
            status: ProcessStatus::Running,
            ports: vec![5173],
            ..Process::default()
        };
        assert!(matches(&process, ""));
        assert!(matches(&process, "web 5173"));
        assert!(matches(&process, "RUN dev running"));
        assert!(!matches(&process, "web failed"));
        assert_eq!(short_id("proc_1234567890"), "12345678");
        assert_eq!(short_id("other"), "other");
    }
}
