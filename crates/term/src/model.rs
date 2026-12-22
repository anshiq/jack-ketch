use std::num::NonZeroU16;

use crate::keys::InputMode;
use crate::palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

impl Size {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self { rows: rows.max(1), cols: cols.max(1) }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: u32,
    pub bg: Option<u32>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub runs: Vec<Run>,
}

impl Line {
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub size: Size,
    pub lines: Vec<Line>,
    pub cursor: Option<(u16, u16)>,
}

pub struct Terminal {
    parser: vt100::Parser,
}

impl Terminal {
    pub fn new(size: Size, scrollback: usize) -> Self {
        Self { parser: vt100::Parser::new(dimension(size.rows), dimension(size.cols), scrollback) }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    pub fn feed_lines<'a>(&mut self, lines: impl IntoIterator<Item = &'a str>) {
        for line in lines {
            self.parser.process(line.trim_end_matches(['\r', '\n']).as_bytes());
            self.parser.process(b"\r\n");
        }
    }

    pub fn size(&self) -> Size {
        let (rows, cols) = self.parser.screen().size();
        Size { rows: rows.get(), cols: cols.get() }
    }

    pub fn resize(&mut self, size: Size) -> bool {
        let size = Size::new(size.rows, size.cols);
        if size == self.size() {
            return false;
        }
        self.parser.set_size(dimension(size.rows), dimension(size.cols));
        true
    }

    pub fn reset(&mut self) {
        let size = self.size();
        let scrollback = self.parser.screen().scrollback_capacity();
        self.parser = vt100::Parser::new(dimension(size.rows), dimension(size.cols), scrollback);
    }

    pub fn scroll_by(&mut self, lines: isize) {
        let screen = self.parser.screen_mut();
        let target = screen.scrollback().saturating_add_signed(lines);
        screen.set_scrollback(target);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    pub fn scrolled_back(&self) -> bool {
        self.parser.screen().scrollback() > 0
    }

    pub fn input_mode(&self) -> InputMode {
        let screen = self.parser.screen();
        InputMode { app_cursor: screen.application_cursor(), bracketed_paste: screen.bracketed_paste() }
    }

    pub fn contents(&self) -> String {
        self.parser.screen().contents()
    }

    pub fn frame(&self) -> Frame {
        let screen = self.parser.screen();
        let size = self.size();
        let lines = (0..size.rows).map(|row| line(screen, row, size.cols)).collect();
        let cursor = (!screen.hide_cursor() && !self.scrolled_back()).then(|| screen.cursor_position());
        Frame { size, lines, cursor }
    }
}

fn dimension(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).unwrap_or(NonZeroU16::MIN)
}

fn line(screen: &vt100::Screen, row: u16, cols: u16) -> Line {
    let mut runs: Vec<Run> = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else { continue };
        if cell.is_wide_continuation() {
            continue;
        }
        let style = style(cell);
        let text = if cell.has_contents() { cell.contents() } else { " " };
        match runs.last_mut() {
            Some(run) if run.style == style => run.text.push_str(text),
            _ => runs.push(Run { text: text.to_owned(), style }),
        }
    }
    if let Some(last) = runs.last_mut()
        && last.style.bg.is_none()
        && !last.style.underline
    {
        let trimmed = last.text.trim_end_matches(' ').len();
        last.text.truncate(trimmed);
        if last.text.is_empty() {
            runs.pop();
        }
    }
    Line { runs }
}

fn style(cell: &vt100::Cell) -> Style {
    let bold = cell.bold();
    let fg = resolve(cell.fgcolor(), bold);
    let bg = resolve(cell.bgcolor(), false);
    let (fg, bg) = if cell.inverse() {
        (bg.unwrap_or(palette::DEFAULT_BG), Some(fg.unwrap_or(palette::DEFAULT_FG)))
    } else {
        (fg.unwrap_or(palette::DEFAULT_FG), bg)
    };
    Style { fg, bg, bold, dim: cell.dim(), italic: cell.italic(), underline: cell.underline() }
}

fn resolve(color: vt100::Color, brighten: bool) -> Option<u32> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) if brighten && index < 8 => Some(palette::indexed(index + 8)),
        vt100::Color::Idx(index) => Some(palette::indexed(index)),
        vt100::Color::Rgb(red, green, blue) => Some(palette::rgb(red, green, blue)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term() -> Terminal {
        Terminal::new(Size::new(4, 20), 100)
    }

    fn texts(frame: &Frame) -> Vec<String> {
        frame.lines.iter().map(Line::text).collect()
    }

    #[test]
    fn plain_text_lands_on_first_line() {
        let mut t = term();
        t.feed(b"hello");
        let frame = t.frame();
        assert_eq!(texts(&frame), vec!["hello", "", "", ""]);
        assert_eq!(frame.cursor, Some((0, 5)));
    }

    #[test]
    fn colours_split_runs() {
        let mut t = term();
        t.feed(b"ok \x1b[31mfail\x1b[0m done");
        let runs = &t.frame().lines[0].runs;
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1].text, "fail");
        assert_eq!(runs[1].style.fg, palette::indexed(1));
        assert_eq!(runs[2].style.fg, palette::DEFAULT_FG);
    }

    #[test]
    fn bold_brightens_low_colours() {
        let mut t = term();
        t.feed(b"\x1b[1;32mx");
        let style = t.frame().lines[0].runs[0].style;
        assert!(style.bold);
        assert_eq!(style.fg, palette::indexed(10));
    }

    #[test]
    fn truecolor_and_background() {
        let mut t = term();
        t.feed(b"\x1b[38;2;1;2;3;48;5;196mz");
        let style = t.frame().lines[0].runs[0].style;
        assert_eq!(style.fg, 0x010203);
        assert_eq!(style.bg, Some(0xff0000));
    }

    #[test]
    fn inverse_swaps_defaults() {
        let mut t = term();
        t.feed(b"\x1b[7mi");
        let style = t.frame().lines[0].runs[0].style;
        assert_eq!(style.fg, palette::DEFAULT_BG);
        assert_eq!(style.bg, Some(palette::DEFAULT_FG));
    }

    #[test]
    fn cursor_addressing() {
        let mut t = term();
        t.feed(b"\x1b[3;5Hx");
        let frame = t.frame();
        assert_eq!(frame.lines[2].text(), "    x");
        assert_eq!(frame.cursor, Some((2, 5)));
    }

    #[test]
    fn lines_scroll_into_history() {
        let mut t = term();
        t.feed_lines(["a", "b", "c", "d", "e"]);
        assert_eq!(texts(&t.frame()), vec!["c", "d", "e", ""]);
        t.scroll_by(2);
        assert!(t.scrolled_back());
        assert_eq!(t.frame().cursor, None);
        assert_eq!(t.frame().lines[0].text(), "a");
        t.scroll_to_bottom();
        assert!(!t.scrolled_back());
    }

    #[test]
    fn resize_reports_change() {
        let mut t = term();
        assert!(!t.resize(Size::new(4, 20)));
        assert!(t.resize(Size::new(10, 40)));
        assert_eq!(t.size(), Size { rows: 10, cols: 40 });
        assert!(t.resize(Size::new(0, 0)));
        assert_eq!(t.size(), Size { rows: 1, cols: 1 });
    }

    #[test]
    fn modes_follow_escape_sequences() {
        let mut t = term();
        assert_eq!(t.input_mode(), InputMode::default());
        t.feed(b"\x1b[?1h\x1b[?2004h");
        assert_eq!(t.input_mode(), InputMode { app_cursor: true, bracketed_paste: true });
    }

    #[test]
    fn hidden_cursor_is_not_reported() {
        let mut t = term();
        t.feed(b"\x1b[?25l");
        assert_eq!(t.frame().cursor, None);
    }

    #[test]
    fn wide_characters_occupy_one_run_slot() {
        let mut t = term();
        t.feed("日本".as_bytes());
        assert_eq!(t.frame().lines[0].text(), "日本");
        assert_eq!(t.frame().cursor, Some((0, 4)));
    }

    #[test]
    fn reset_clears_screen_but_keeps_size() {
        let mut t = term();
        t.feed(b"junk");
        t.reset();
        assert_eq!(t.contents(), "");
        assert_eq!(t.size(), Size { rows: 4, cols: 20 });
    }
}
