use std::collections::HashMap;
use std::ops::Range;

use futures::StreamExt;
use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Render, SharedString, Styled, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder, px, uniform_list,
};
use jk_client::{Api, ApiError};
use jk_proto::{LogLine, LogStream, TailLogsRequest, TailMessage};

use crate::{ansi, theme};

const BACKLOG: u32 = 1_000;
const MAX_ROWS: usize = 20_000;
const TRIM_TO: usize = 15_000;
const CHUNK: usize = 512;
const ROW_HEIGHT: f32 = 20.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Stdout,
    Stderr,
    Marker,
}

struct Row {
    text: SharedString,
    kind: RowKind,
}

enum Feed {
    Idle,
    Connecting,
    Live,
    Ended,
    Failed(SharedString),
}

pub struct LogView {
    rows: Vec<Row>,
    dropped: u64,
    feed: Feed,
    scroll: UniformListScrollHandle,
    tail: Option<Task<()>>,
    labels: HashMap<String, SharedString>,
}

impl LogView {
    pub fn new() -> Self {
        Self { rows: Vec::new(), dropped: 0, feed: Feed::Idle, scroll: UniformListScrollHandle::new(), tail: None, labels: HashMap::new() }
    }

    pub fn follow(&mut self, api: Api, process_id: String, cx: &mut Context<Self>) {
        self.labels.clear();
        self.start(api, TailLogsRequest::one(process_id, BACKLOG), cx);
    }

    pub fn follow_many(&mut self, api: Api, labels: HashMap<String, SharedString>, cx: &mut Context<Self>) {
        let request = TailLogsRequest { process_ids: labels.keys().cloned().collect(), backlog: 200 };
        self.labels = labels;
        if request.process_ids.is_empty() {
            self.rows.clear();
            self.tail = None;
            self.feed = Feed::Idle;
            cx.notify();
            return;
        }
        self.start(api, request, cx);
    }

    fn start(&mut self, api: Api, request: TailLogsRequest, cx: &mut Context<Self>) {
        self.rows.clear();
        self.dropped = 0;
        self.feed = Feed::Connecting;
        self.tail = Some(cx.spawn(async move |this, cx| {
            let stream = match api.tail_logs(&request).await {
                Ok(stream) => stream,
                Err(err) => {
                    let _ = this.update(cx, |this, cx| this.set_feed(Feed::Failed(err.to_string().into()), cx));
                    return;
                }
            };
            if this.update(cx, |this, cx| this.set_feed(Feed::Live, cx)).is_err() {
                return;
            }
            let mut chunks = stream.ready_chunks(CHUNK);
            while let Some(messages) = chunks.next().await {
                if this.update(cx, |this, cx| this.ingest(messages, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if matches!(this.feed, Feed::Live) {
                    this.set_feed(Feed::Ended, cx);
                }
            });
        }));
        cx.notify();
    }

    fn set_feed(&mut self, feed: Feed, cx: &mut Context<Self>) {
        self.feed = feed;
        cx.notify();
    }

    fn ingest(&mut self, messages: Vec<Result<TailMessage, ApiError>>, cx: &mut Context<Self>) {
        let follow = self.scroll.is_scrolled_to_end().unwrap_or(true);
        for message in messages {
            match message {
                Ok(TailMessage::Batch(batch)) => batch.lines.into_iter().for_each(|line| self.push_line(line)),
                Ok(TailMessage::Line(line)) => self.push_line(line),
                Ok(TailMessage::Gap(gap)) => self.dropped += gap.dropped,
                Ok(TailMessage::Instance(_)) => self.push_marker("process restarted"),
                Ok(TailMessage::Heartbeat | TailMessage::Unknown) => {}
                Err(err @ ApiError::Decode { .. }) => self.push_marker(&err.to_string()),
                Err(err) => self.feed = Feed::Failed(err.to_string().into()),
            }
        }
        if self.rows.len() > MAX_ROWS {
            self.rows.drain(..self.rows.len() - TRIM_TO);
        }
        if follow {
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn push_line(&mut self, line: LogLine) {
        let kind = if line.stream == LogStream::Stderr { RowKind::Stderr } else { RowKind::Stdout };
        let text = match self.labels.get(&line.process_id) {
            Some(label) => format!("{label} │ {}", ansi::strip(&line.line)),
            None => ansi::strip(&line.line),
        };
        self.rows.push(Row { text: text.into(), kind });
    }

    fn push_marker(&mut self, text: &str) {
        self.rows.push(Row { text: format!("── {text} ──").into(), kind: RowKind::Marker });
    }

    fn render_row(&self, ix: usize) -> AnyElement {
        let Some(row) = self.rows.get(ix) else { return div().into_any_element() };
        let color = match row.kind {
            RowKind::Stdout => theme::text_primary(),
            RowKind::Stderr => theme::err(),
            RowKind::Marker => theme::text_muted(),
        };
        div()
            .h(px(ROW_HEIGHT))
            .px_4()
            .flex()
            .items_center()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_color(color)
            .child(row.text.clone())
            .into_any_element()
    }

    fn status_line(&self) -> (SharedString, gpui::Rgba) {
        let lines = self.rows.len();
        let suffix = if self.dropped > 0 { format!(" · {} dropped", self.dropped) } else { String::new() };
        match &self.feed {
            Feed::Idle => ("idle".into(), theme::text_muted()),
            Feed::Connecting => ("connecting…".into(), theme::warn()),
            Feed::Live => (format!("live · {lines} lines{suffix}").into(), theme::ok()),
            Feed::Ended => (format!("stream ended · {lines} lines{suffix}").into(), theme::text_muted()),
            Feed::Failed(reason) => (reason.clone(), theme::err()),
        }
    }
}

impl Render for LogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, status_color) = self.status_line();
        let body = if self.rows.is_empty() {
            let message = match self.feed {
                Feed::Idle => "Select a process to follow its output.",
                Feed::Connecting => "Connecting to the log stream…",
                Feed::Live | Feed::Ended => "No output yet.",
                Feed::Failed(_) => "The log stream could not be opened.",
            };
            div().size_full().flex().items_center().justify_center().text_color(theme::text_muted()).child(message).into_any_element()
        } else {
            uniform_list(
                "log-rows",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _window, _cx| range.map(|ix| this.render_row(ix)).collect::<Vec<_>>()),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .py_2()
            .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_base())
            .font_family(theme::MONO_FONT)
            .text_size(px(12.5))
            .child(div().flex_1().min_h(px(0.)).child(body))
            .child(
                div()
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .bg(theme::bg_panel())
                    .font_family(theme::UI_FONT)
                    .text_size(px(11.5))
                    .child(div().size(px(6.)).rounded_full().bg(status_color))
                    .child(div().text_color(theme::text_secondary()).whitespace_nowrap().overflow_hidden().text_ellipsis().child(status))
                    .when(matches!(self.feed, Feed::Live) && !self.rows.is_empty(), |bar| {
                        bar.child(div().ml_auto().text_color(theme::text_muted()).child("scroll up to pause"))
                    }),
            )
    }
}
