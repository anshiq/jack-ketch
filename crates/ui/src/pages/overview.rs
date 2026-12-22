use gpui::{
    Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
    px,
};
use gpui_component::ActiveTheme;
use jk_proto::ProcessStatus;

use super::{Navigate, Route};
use crate::store::Store;
use crate::widgets::{card, heading, muted, stat, status_tag};

pub struct Overview {
    store: Entity<Store>,
}

impl EventEmitter<Navigate> for Overview {}

impl Overview {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self { store }
    }
}

fn uptime(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

impl Render for Overview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let list = store.scoped();
        let running = list.iter().filter(|p| p.status.is_live()).count();
        let failing: Vec<_> = list
            .iter()
            .filter(|p| p.status.is_failure() || (p.status == ProcessStatus::Exited && p.exit_code.is_some_and(|c| c != 0)))
            .copied()
            .cloned()
            .collect();
        let stopped = list.len() - running - failing.len();
        let theme = cx.theme();
        let (green, red, gray) = (theme.success, theme.danger, theme.muted_foreground);
        let daemon = store.daemon.clone();
        let sessions = store.sessions;
        let scope = store.scope_label();
        let rows = failing.iter().take(8).enumerate().map(|(index, process)| {
            let id = process.id.clone();
            div()
                .id(("failing", index))
                .flex()
                .items_center()
                .gap_3()
                .py_2()
                .px_2()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(cx.theme().secondary_hover))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(Route::Process(id.clone())))))
                .child(status_tag(process))
                .child(div().text_sm().child(process.display_name().to_owned()))
                .child(muted(process.id.clone(), cx))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .child(heading(format!("Overview · {scope}"), cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(stat("Running", running.to_string(), green, cx))
                    .child(stat("Failing", failing.len().to_string(), red, cx))
                    .child(stat("Stopped or exited", stopped.to_string(), gray, cx))
                    .child(stat("Agent sessions", sessions.to_string(), cx.theme().foreground, cx)),
            )
            .child(
                card(cx)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Needs attention"))
                    .when_empty(failing.is_empty(), cx)
                    .children(rows),
            )
            .child(card(cx).flex().flex_col().gap_1().child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Daemon")).children(
                if daemon.version.is_empty() {
                    vec![muted("not reachable yet; start it with `jack-ketch daemon start`", cx).into_any_element()]
                } else {
                    vec![
                        muted(format!("version {} · up {}", daemon.version, uptime(daemon.uptime_seconds)), cx).into_any_element(),
                        muted(format!("socket {}", daemon.socket), cx).into_any_element(),
                        muted(
                            if daemon.tcp.is_empty() { "web listener off".to_owned() } else { format!("web listener {}", daemon.tcp) },
                            cx,
                        )
                        .into_any_element(),
                    ]
                },
            ))
    }
}

trait EmptyNote {
    fn when_empty(self, empty: bool, cx: &gpui::App) -> Self;
}

impl EmptyNote for gpui::Div {
    fn when_empty(self, empty: bool, cx: &gpui::App) -> Self {
        if empty { self.child(muted("Nothing is failing.", cx)) } else { self }
    }
}
