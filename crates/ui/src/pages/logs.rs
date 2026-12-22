use std::collections::HashMap;

use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme, IconName, Sizable};
use serde_json::{Value, json};

use super::common::{Load, header};
use super::{Navigate, Route};
use crate::log_view::LogView;
use crate::store::{Store, text};
use crate::widgets::muted;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Live,
    Search,
}

pub struct LogsPage {
    store: Entity<Store>,
    mode: Mode,
    live: Entity<LogView>,
    following: Vec<String>,
    query: Entity<InputState>,
    regex: bool,
    level: &'static str,
    results: Option<Load<(Vec<Value>, bool)>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Navigate> for LogsPage {}

impl LogsPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search logs of this scope, then press Enter"));
        let subs = vec![
            cx.subscribe(&query, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.search(cx);
                }
            }),
            cx.observe(&store, |this, _, cx| this.sync_live(cx)),
        ];
        let live = cx.new(|_| LogView::new());
        let mut page =
            Self { store, mode: Mode::Live, live, following: Vec::new(), query, regex: false, level: "", results: None, _subs: subs };
        page.sync_live(cx);
        page
    }

    fn sync_live(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let labels: HashMap<String, SharedString> = store
            .scoped()
            .into_iter()
            .filter(|p| p.status.is_live())
            .map(|p| (p.id.clone(), SharedString::from(p.display_name().to_owned())))
            .collect();
        let mut ids: Vec<String> = labels.keys().cloned().collect();
        ids.sort();
        if ids == self.following {
            cx.notify();
            return;
        }
        self.following = ids;
        let api = store.api.clone();
        self.live.update(cx, |view, cx| view.follow_many(api, labels, cx));
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.mode = Mode::Search;
        self.results = Some(Load::Loading);
        let store = self.store.read(cx);
        let api = store.api.clone();
        let body = json!({"workspaceId": store.scope.clone().unwrap_or_default(), "query": query, "regex": self.regex, "minLevel": self.level, "maxRows": 500});
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.LogService/SearchLogs", body).await;
            let _ = this.update(cx, |this, cx| {
                this.results = Some(match result {
                    Ok(value) => {
                        Load::Ready((value["matches"].as_array().cloned().unwrap_or_default(), value["truncatedScan"] == Value::Bool(true)))
                    }
                    Err(err) => Load::Failed(err.message().into()),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn mode_button(&self, mode: Mode, label: &'static str, cx: &mut Context<Self>) -> Button {
        let button = Button::new(label).small().label(label).on_click(cx.listener(move |this, _, _, cx| {
            this.mode = mode;
            cx.notify();
        }));
        if self.mode == mode { button.primary() } else { button.ghost() }
    }

    fn render_results(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(results) = &self.results else {
            return div().p_6().child(muted("Type a word or a regular expression and press Enter. Search covers every process of the selected project, or all of them.", cx)).into_any_element();
        };
        let (matches, truncated) = match results {
            Load::Loading => return div().p_6().child(muted("Searching…", cx)).into_any_element(),
            Load::Failed(err) => return div().p_6().child(muted(err.clone(), cx)).into_any_element(),
            Load::Ready((matches, truncated)) => (matches, *truncated),
        };
        if matches.is_empty() {
            return div().p_6().child(muted("No line matches.", cx)).into_any_element();
        }
        let store = self.store.read(cx);
        let theme = cx.theme();
        let rows = matches.iter().enumerate().map(|(index, m)| {
            let id = text(m, "processId");
            let name = store.processes.get(&id).map_or_else(|| id.clone(), |p| p.display_name().to_owned());
            let color = if text(m, "stream") == "stderr" || text(m, "level") == "error" { theme.danger } else { theme.foreground };
            let ts = m["timestamp"]
                .as_str()
                .map(|t| t.get(11..19).unwrap_or(t).to_owned())
                .unwrap_or_else(|| super::common::clock(m["timestamp"].as_i64().unwrap_or(0)));
            div()
                .id(("match", index))
                .flex()
                .gap_3()
                .px_3()
                .py_1()
                .text_sm()
                .font_family(crate::theme::MONO_FONT)
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary_hover))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(Route::Process(id.clone())))))
                .child(div().w(px(70.)).flex_shrink_0().text_color(theme.muted_foreground).child(ts))
                .child(div().w(px(130.)).flex_shrink_0().truncate().text_color(theme.muted_foreground).child(name))
                .child(div().flex_1().min_w_0().truncate().text_color(color).child(text(m, "line")))
        });
        div()
            .id("matches")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .children(truncated.then(|| div().p_3().child(muted("More lines matched; narrow the search to see them.", cx))))
            .into_any_element()
    }
}

impl Render for LogsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let level_buttons = [("", "any level"), ("warn", "warn+"), ("error", "errors")]
            .into_iter()
            .map(|(level, label)| {
                let button = Button::new(label).xsmall().label(label).on_click(cx.listener(move |this, _, _, cx| {
                    this.level = level;
                    if this.mode == Mode::Search {
                        this.search(cx);
                    }
                    cx.notify();
                }));
                if self.level == level { button.outline() } else { button.ghost() }
            })
            .collect::<Vec<_>>();
        let regex = Button::new("regex").xsmall().label(".*").tooltip("Regular expression").on_click(cx.listener(|this, _, _, cx| {
            this.regex = !this.regex;
            cx.notify();
        }));
        let note = format!("{} live processes followed", self.following.len());
        let live_button = self.mode_button(Mode::Live, "Live", cx);
        let search_button = self.mode_button(Mode::Search, "Search", cx);
        let body = match self.mode {
            Mode::Live if self.following.is_empty() => div().p_6().child(muted("No running process in this scope.", cx)).into_any_element(),
            Mode::Live => self.live.clone().into_any_element(),
            Mode::Search => self.render_results(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(header("Logs", note, cx).child(live_button).child(search_button))
            .child(Input::new(&self.query).cleanable(true))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(if self.regex { regex.primary() } else { regex.ghost() })
                    .children(level_buttons)
                    .child(div().flex_1())
                    .child(
                        Button::new("search-go")
                            .small()
                            .icon(IconName::Search)
                            .label("Search")
                            .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
                    ),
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
    }
}
