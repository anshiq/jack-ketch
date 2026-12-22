use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AppContext, ClickEvent, Context, Entity, EventEmitter, Focusable, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use jk_client::{Api, ApiError};
use jk_proto::{AttachMessage, AttachRequest, OpenShellRequest, SendStdinRequest};

use crate::terminal_view::{TerminalEvent, TerminalView};
use crate::theme;

const BACKLOG: u32 = 500;

pub enum PaneEvent {
    ShellOpened(String),
}

enum Link {
    Detached,
    Attaching,
    Attached,
    Closed,
    Failed(SharedString),
}

pub struct TerminalPane {
    api: Api,
    view: Entity<TerminalView>,
    process_id: Option<String>,
    link: Link,
    stdin: Option<mpsc::UnboundedSender<Vec<u8>>>,
    opening_shell: bool,
    _attach: Option<Task<()>>,
    _writer: Option<Task<()>>,
    _shell: Option<Task<()>>,
    _input: Subscription,
}

impl EventEmitter<PaneEvent> for TerminalPane {}

impl TerminalPane {
    pub fn new(api: Api, cx: &mut Context<Self>) -> Self {
        let view = cx.new(TerminalView::new);
        let input = cx.subscribe(&view, |this, _, event, cx| match event {
            TerminalEvent::Input(bytes) => this.send(bytes.clone(), cx),
        });
        Self {
            api,
            view,
            process_id: None,
            link: Link::Detached,
            stdin: None,
            opening_shell: false,
            _attach: None,
            _writer: None,
            _shell: None,
            _input: input,
        }
    }

    pub fn attached_to(&self) -> Option<&str> {
        self.process_id.as_deref()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.view.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub fn attach(&mut self, process_id: String, cx: &mut Context<Self>) {
        if self.process_id.as_deref() == Some(process_id.as_str()) {
            return;
        }
        self.view.update(cx, |view, cx| view.reset(cx));
        self.process_id = Some(process_id.clone());
        self.link = Link::Attaching;
        self.stdin = Some(self.spawn_writer(process_id.clone(), cx));
        let api = self.api.clone();
        let request = AttachRequest { process_id, backlog: BACKLOG };
        self._attach = Some(cx.spawn(async move |this, cx| {
            let stream = match api.attach(&request).await {
                Ok(stream) => stream,
                Err(err) => {
                    let _ = this.update(cx, |this, cx| this.fail(err, cx));
                    return;
                }
            };
            if this.update(cx, |this, cx| this.set_link(Link::Attached, cx)).is_err() {
                return;
            }
            let mut chunks = stream.ready_chunks(256);
            while let Some(messages) = chunks.next().await {
                if this.update(cx, |this, cx| this.ingest(messages, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.set_link(Link::Closed, cx));
        }));
        cx.notify();
    }

    fn spawn_writer(&mut self, process_id: String, cx: &mut Context<Self>) -> mpsc::UnboundedSender<Vec<u8>> {
        let (tx, mut rx) = mpsc::unbounded::<Vec<u8>>();
        let api = self.api.clone();
        self._writer = Some(cx.spawn(async move |this, cx| {
            while let Some(mut bytes) = rx.next().await {
                while let Ok(more) = rx.try_recv() {
                    bytes.extend(more);
                }
                let request = SendStdinRequest { process_id: process_id.clone(), data: String::from_utf8_lossy(&bytes).into_owned() };
                if let Err(err) = api.send_stdin(&request).await
                    && this.update(cx, |this, cx| this.notice(&format!("stdin rejected: {err}"), cx)).is_err()
                {
                    return;
                }
            }
        }));
        tx
    }

    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        match &self.stdin {
            Some(stdin) if matches!(self.link, Link::Attached) => {
                let _ = stdin.unbounded_send(pipe_line_endings(bytes));
            }
            _ => self.notice("not attached to a running process", cx),
        }
    }

    fn ingest(&mut self, messages: Vec<Result<AttachMessage, ApiError>>, cx: &mut Context<Self>) {
        let mut lines: Vec<String> = Vec::new();
        for message in messages {
            match message {
                Ok(AttachMessage::Batch(batch)) => lines.extend(batch.lines.iter().map(|chunk| chunk.text().to_owned())),
                Ok(AttachMessage::Output(chunk) | AttachMessage::Line(chunk)) => lines.push(chunk.text().to_owned()),
                Ok(AttachMessage::Heartbeat | AttachMessage::Unknown) => {}
                Err(err) => lines.push(format!("\x1b[31m{err}\x1b[0m")),
            }
        }
        if !lines.is_empty() {
            self.view.update(cx, |view, cx| view.feed_lines(lines.iter().map(String::as_str), cx));
        }
    }

    fn notice(&mut self, text: &str, cx: &mut Context<Self>) {
        let line = format!("\x1b[2m── {text} ──\x1b[0m");
        self.view.update(cx, |view, cx| view.feed_lines([line.as_str()], cx));
    }

    fn fail(&mut self, err: ApiError, cx: &mut Context<Self>) {
        self.set_link(Link::Failed(err.to_string().into()), cx);
    }

    fn set_link(&mut self, link: Link, cx: &mut Context<Self>) {
        self.link = link;
        cx.notify();
    }

    fn open_shell(&mut self, _: &ClickEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.opening_shell {
            return;
        }
        let Some(process_id) = self.process_id.clone() else { return };
        self.opening_shell = true;
        let api = self.api.clone();
        self._shell = Some(cx.spawn(async move |this, cx| {
            let result = api.open_shell(&OpenShellRequest { process_id }).await;
            let _ = this.update(cx, |this, cx| {
                this.opening_shell = false;
                match result {
                    Ok(shell) if !shell.process_id.is_empty() => cx.emit(PaneEvent::ShellOpened(shell.process_id)),
                    Ok(_) => this.notice("the daemon did not return a shell process", cx),
                    Err(err) => this.notice(&format!("could not open a shell: {err}"), cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn clear(&mut self, _: &ClickEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.view.update(cx, |view, cx| view.reset(cx));
    }
}

impl Render for TerminalPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = self.view.read(cx).size();
        let (status, color): (SharedString, _) = match &self.link {
            Link::Detached => ("select a process".into(), theme::text_muted()),
            Link::Attaching => ("attaching…".into(), theme::warn()),
            Link::Attached => (format!("attached · {}×{} · keystrokes go to stdin", size.cols, size.rows).into(), theme::ok()),
            Link::Closed => ("stream closed".into(), theme::text_muted()),
            Link::Failed(reason) => (reason.clone(), theme::err()),
        };
        let has_process = self.process_id.is_some();
        div().size_full().flex().flex_col().font_family(theme::UI_FONT).child(div().flex_1().min_h(px(0.)).child(self.view.clone())).child(
            div()
                .h(px(30.))
                .flex_shrink_0()
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .border_t_1()
                .border_color(theme::border())
                .bg(theme::bg_panel())
                .text_size(px(11.5))
                .child(div().size(px(6.)).rounded_full().flex_shrink_0().bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(theme::text_secondary())
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(status),
                )
                .child(button("terminal-clear", "Clear").on_click(cx.listener(Self::clear)))
                .when(has_process, |bar| {
                    let label = if self.opening_shell { "Opening…" } else { "Shell here" };
                    bar.child(button("terminal-shell", label).on_click(cx.listener(Self::open_shell)))
                }),
        )
    }
}

fn button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .rounded_md()
        .cursor_pointer()
        .text_color(theme::text_secondary())
        .hover(|style| style.bg(theme::bg_hover()).text_color(theme::text_primary()))
        .child(label)
}

fn pipe_line_endings(mut bytes: Vec<u8>) -> Vec<u8> {
    for byte in &mut bytes {
        if *byte == b'\r' {
            *byte = b'\n';
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::pipe_line_endings;

    #[test]
    fn carriage_returns_become_newlines_for_pipe_stdin() {
        assert_eq!(pipe_line_endings(b"ls\r".to_vec()), b"ls\n");
        assert_eq!(pipe_line_endings(b"a\r\x1b[A".to_vec()), b"a\n\x1b[A");
    }
}
