use gpui::{App, Hsla, IntoElement, ParentElement, SharedString, Styled, div, px};
use gpui_component::ActiveTheme;
use gpui_component::tag::Tag;
use jk_proto::{Process, ProcessStatus};

pub fn status_tag(process: &Process) -> Tag {
    let label = if process.status == ProcessStatus::Exited {
        process.exit_code.map_or_else(|| "exited".to_owned(), |c| format!("exited {c}"))
    } else {
        process.status.label().to_owned()
    };
    let tag = match process.status {
        ProcessStatus::Running | ProcessStatus::Ready => Tag::success(),
        ProcessStatus::Starting => Tag::info(),
        ProcessStatus::Failed | ProcessStatus::Crashed => Tag::danger(),
        ProcessStatus::Exited if process.exit_code.is_some_and(|c| c != 0) => Tag::danger(),
        ProcessStatus::Exited | ProcessStatus::Stopped => Tag::secondary(),
        ProcessStatus::Unknown => Tag::warning(),
    };
    tag.outline().child(label)
}

pub fn heading(title: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).text_color(cx.theme().foreground).child(title.into())
}

pub fn muted(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

pub fn field(label: impl Into<SharedString>, value: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .gap_3()
        .py_1()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(div().w(px(140.)).flex_shrink_0().text_sm().text_color(cx.theme().muted_foreground).child(label.into()))
        .child(div().text_sm().font_family(crate::theme::MONO_FONT).text_color(cx.theme().foreground).child(value.into()))
}

pub fn card(cx: &App) -> gpui::Div {
    div().p_4().rounded(px(8.)).border_1().border_color(cx.theme().border).bg(cx.theme().secondary)
}

pub fn stat(label: impl Into<SharedString>, value: impl Into<SharedString>, color: Hsla, cx: &App) -> impl IntoElement {
    card(cx)
        .flex_1()
        .min_w(px(140.))
        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(label.into()))
        .child(div().text_2xl().font_weight(gpui::FontWeight::SEMIBOLD).text_color(color).child(value.into()))
}

pub fn short_id(id: &str) -> String {
    id.strip_prefix("proc_").map_or_else(|| id.to_owned(), |rest| rest.chars().take(8).collect())
}

pub fn command_line(process: &Process) -> String {
    std::iter::once(process.command.as_str()).chain(process.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
}

pub fn confirm(
    window: &mut gpui::Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    ok: &'static str,
    danger: bool,
    on_ok: impl Fn(&mut gpui::Window, &mut App) + 'static,
) {
    use gpui_component::WindowExt;
    use gpui_component::button::{Button, ButtonVariants};
    let (title, body) = (title.into(), body.into());
    let on_ok = std::rc::Rc::new(on_ok);
    window.open_dialog(cx, move |dialog, _, cx| {
        let on_ok = on_ok.clone();
        let button = Button::new("confirm-ok").label(ok).on_click(move |_, window, cx| {
            on_ok(window, cx);
            window.close_dialog(cx);
        });
        dialog.title(title.clone()).w(px(480.)).child(muted(body.clone(), cx)).footer(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(Button::new("confirm-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(if danger { button.danger() } else { button.primary() }),
        )
    });
}

pub fn diff_view(diff: &str, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    div().flex().flex_col().font_family(crate::theme::MONO_FONT).text_xs().children(diff.lines().map(|line| {
        let color = match line.chars().next() {
            Some('+') if !line.starts_with("+++") => theme.success,
            Some('-') if !line.starts_with("---") => theme.danger,
            Some('@') => theme.info,
            _ => theme.muted_foreground,
        };
        div().whitespace_nowrap().text_color(color).child(line.to_owned())
    }))
}
