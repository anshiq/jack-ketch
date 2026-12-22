use gpui::{
    App, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, Font, FontStyle, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Render, ScrollEvent, SharedString, Styled, StyledText, TextRun,
    UnderlineStyle, Window, canvas, div, font, prelude::FluentBuilder, px, rgb,
};
use jk_term::{Frame, Mods, Run, Size, Terminal, keys};

use crate::theme;

const FONT_SIZE: f32 = 13.;
const LINE_HEIGHT: f32 = 18.;
const SCROLLBACK: usize = 10_000;

pub enum TerminalEvent {
    Input(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq)]
struct Cell {
    width: Pixels,
    height: Pixels,
}

pub struct TerminalView {
    term: Terminal,
    focus: FocusHandle,
    cell: Option<Cell>,
    scroll_remainder: f32,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { term: Terminal::new(Size::new(24, 80), SCROLLBACK), focus: cx.focus_handle(), cell: None, scroll_remainder: 0. }
    }

    pub fn feed_lines<'a>(&mut self, lines: impl IntoIterator<Item = &'a str>, cx: &mut Context<Self>) {
        self.term.feed_lines(lines);
        cx.notify();
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.term.reset();
        cx.notify();
    }

    pub fn size(&self) -> Size {
        self.term.size()
    }

    fn measure(&mut self, window: &mut Window) -> Cell {
        if let Some(cell) = self.cell {
            return cell;
        }
        let text = window.text_system();
        let id = text.resolve_font(&font(theme::MONO_FONT));
        let width = text.advance(id, px(FONT_SIZE), 'm').map(|size| size.width).unwrap_or(px(FONT_SIZE * 0.6));
        let cell = Cell { width, height: px(LINE_HEIGHT) };
        self.cell = Some(cell);
        cell
    }

    fn fit(&mut self, size: Size, cx: &mut Context<Self>) {
        if self.term.resize(size) {
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let mods = Mods { ctrl: keystroke.modifiers.control, alt: keystroke.modifiers.alt, shift: keystroke.modifiers.shift };
        if mods.ctrl && mods.shift && keystroke.key == "v" {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        if mods.ctrl && mods.shift && keystroke.key == "c" {
            cx.write_to_clipboard(ClipboardItem::new_string(self.term.contents()));
            cx.stop_propagation();
            return;
        }
        let Some(bytes) = keys::encode(&keystroke.key, keystroke.key_char.as_deref(), mods, self.term.input_mode()) else { return };
        self.term.scroll_to_bottom();
        cx.emit(TerminalEvent::Input(bytes));
        cx.stop_propagation();
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        self.term.scroll_to_bottom();
        cx.emit(TerminalEvent::Input(keys::paste(&text, self.term.input_mode())));
    }

    fn scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT)).y;
        self.scroll_remainder += f32::from(delta) / LINE_HEIGHT;
        let lines = self.scroll_remainder.trunc();
        if lines != 0. {
            self.scroll_remainder -= lines;
            self.term.scroll_by(lines as isize);
            cx.notify();
        }
    }

    fn focus_on_click(&mut self, _event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cell = self.measure(window);
        let frame = self.term.frame();
        let focused = self.focus.is_focused(window);
        let view = cx.entity().downgrade();
        let probe = canvas(
            move |bounds, _window, cx| {
                let cols = (f32::from(bounds.size.width) / f32::from(cell.width)).floor().max(1.) as u16;
                let rows = (f32::from(bounds.size.height) / f32::from(cell.height)).floor().max(1.) as u16;
                cx.defer(move |cx| {
                    let _ = view.update(cx, |view, cx| view.fit(Size::new(rows, cols), cx));
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        div()
            .id("terminal")
            .track_focus(&self.focus)
            .key_context("Terminal")
            .on_key_down(cx.listener(Self::key_down))
            .on_scroll(cx.listener(Self::scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::focus_on_click))
            .size_full()
            .p_2()
            .bg(rgb(jk_term::palette::DEFAULT_BG))
            .cursor_text()
            .child(
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .font_family(theme::MONO_FONT)
                    .text_size(px(FONT_SIZE))
                    .line_height(cell.height)
                    .child(probe)
                    .children(frame.lines.iter().map(|line| render_line(line.runs.as_slice(), cell)))
                    .when_some(cursor(&frame, cell, focused), |grid, cursor| grid.child(cursor)),
            )
    }
}

fn render_line(runs: &[Run], cell: Cell) -> impl IntoElement + use<> {
    let text: String = runs.iter().map(|run| run.text.as_str()).collect();
    let styled = runs.iter().map(text_run).collect::<Vec<_>>();
    div().h(cell.height).whitespace_nowrap().child(StyledText::new(SharedString::from(text)).with_runs(styled))
}

fn text_run(run: &Run) -> TextRun {
    let style = run.style;
    let mut color: Hsla = rgb(style.fg).into();
    if style.dim {
        color = color.opacity(0.6);
    }
    TextRun {
        len: run.text.len(),
        font: Font {
            weight: if style.bold { FontWeight::BOLD } else { FontWeight::NORMAL },
            style: if style.italic { FontStyle::Italic } else { FontStyle::Normal },
            ..font(theme::MONO_FONT)
        },
        color,
        background_color: style.bg.map(|bg| rgb(bg).into()),
        underline: style.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
        strikethrough: None,
    }
}

fn cursor(frame: &Frame, cell: Cell, focused: bool) -> Option<impl IntoElement + use<>> {
    let (row, col) = frame.cursor?;
    let block =
        div().absolute().left(cell.width * f32::from(col)).top(cell.height * f32::from(row)).w(cell.width).h(cell.height).rounded_sm();
    Some(if focused { block.bg(theme::cursor()) } else { block.border_1().border_color(theme::cursor()) })
}
