use gpui::{App, IntoElement, ParentElement, SharedString, Styled, div, px};
use gpui_component::ActiveTheme;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{IconName, Sizable};

use crate::widgets::{heading, muted};

pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(SharedString),
}

pub fn now_seconds() -> i64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

pub fn seconds(ts: i64) -> i64 {
    match ts {
        t if t > 100_000_000_000_000 => t / 1_000_000_000,
        t if t > 100_000_000_000 => t / 1000,
        t => t,
    }
}

pub fn ago(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let delta = now_seconds() - seconds(ts);
    match delta {
        d if d < 5 => "just now".into(),
        d if d < 60 => format!("{d}s ago"),
        d if d < 3600 => format!("{}m ago", d / 60),
        d if d < 86_400 => format!("{}h ago", d / 3600),
        d => format!("{}d ago", d / 86_400),
    }
}

pub fn clock(ts: i64) -> String {
    jiff::Timestamp::from_second(seconds(ts)).map(|t| t.strftime("%Y-%m-%d %H:%M:%S UTC").to_string()).unwrap_or_default()
}

pub fn header(title: impl Into<SharedString>, note: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().flex_shrink_0().child(heading(title, cx)))
        .child(div().flex_1().min_w_0().truncate().child(muted(note, cx)))
}

pub fn refresh_button(id: &'static str) -> Button {
    Button::new(id).ghost().small().icon(IconName::RefreshCw).tooltip("Refresh")
}

pub fn table(cx: &App) -> gpui::Div {
    div().flex().flex_col().rounded(px(8.)).border_1().border_color(cx.theme().border)
}

pub fn head_row(columns: &[(&'static str, Option<f32>)], cx: &App) -> impl IntoElement {
    div()
        .flex()
        .px_3()
        .py_2()
        .gap_3()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .border_b_1()
        .border_color(cx.theme().border)
        .children(columns.iter().map(|(label, width)| match width {
            Some(width) => div().w(px(*width)).flex_shrink_0().child(*label),
            None => div().flex_1().min_w(px(80.)).child(*label),
        }))
}

pub fn row(cx: &App) -> gpui::Div {
    div().flex().items_center().px_3().py_2().gap_3().text_sm().border_b_1().border_color(cx.theme().border)
}

pub fn cell(width: Option<f32>, text: impl Into<SharedString>) -> gpui::Div {
    let base = match width {
        Some(width) => div().w(px(width)).flex_shrink_0(),
        None => div().flex_1().min_w(px(80.)),
    };
    base.truncate().child(text.into())
}

pub fn state<T>(load: &Load<T>, empty: bool, empty_text: &'static str, cx: &App) -> Option<gpui::AnyElement> {
    let text: SharedString = match load {
        Load::Loading => "Loading…".into(),
        Load::Failed(err) => err.clone(),
        Load::Ready(_) if empty => empty_text.into(),
        Load::Ready(_) => return None,
    };
    Some(div().p_6().child(muted(text, cx)).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::{ago, clock, now_seconds, seconds};

    #[test]
    fn timestamps_in_any_unit_become_seconds() {
        assert_eq!(seconds(1_766_000_000), 1_766_000_000);
        assert_eq!(seconds(1_766_000_000_123), 1_766_000_000);
        assert_eq!(seconds(1_766_000_000_123_456_789), 1_766_000_000);
        assert_eq!(clock(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(ago(0), "");
        assert_eq!(ago(now_seconds() - 120), "2m ago");
        assert_eq!(ago((now_seconds() - 7200) * 1_000_000_000), "2h ago");
    }
}
