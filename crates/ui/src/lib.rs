mod ansi;
mod app;
pub mod fonts;
mod log_view;
mod login;
mod pages;
mod start_dialog;
mod store;
mod terminal_pane;
mod terminal_view;
mod theme;
mod widgets;

#[cfg(test)]
mod tests;

use gpui::{App, AppContext, Bounds, SharedString, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::{Root, Theme, ThemeMode};
use jk_client::Api;

pub use login::Relogin;
pub use pages::Route;
pub use terminal_pane::TerminalPane;

pub fn init(cx: &mut App) -> gpui::Result<()> {
    gpui_component::init(cx);
    cx.bind_keys([
        gpui::KeyBinding::new("ctrl-k", app::OpenPalette, None),
        gpui::KeyBinding::new("cmd-k", app::OpenPalette, None),
        gpui::KeyBinding::new("ctrl-shift-p", app::OpenPalette, None),
        gpui::KeyBinding::new("cmd-shift-p", app::OpenPalette, None),
    ]);
    Theme::change(ThemeMode::Dark, None, cx);
    fonts::load(cx)?;
    Theme::update(cx, |theme| {
        theme.font_family = theme::UI_FONT.into();
        theme.mono_font_family = theme::MONO_FONT.into();
    });
    Ok(())
}

pub fn open_main_window(api: Api, relogin: Option<Relogin>, route: Route, project: Option<String>, cx: &mut App) {
    let options = window_options("jack-ketch", 1280., 800., cx);
    let store = store::Store::new(api, project, cx);
    cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| app::App::new(store, relogin, route, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    })
    .detach_and_log_err(cx);
}

pub fn open_terminal_window(api: Api, process_id: String, cx: &mut App) {
    let options = window_options("jack-ketch terminal", 1000., 640., cx);
    cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            let mut pane = TerminalPane::new(api, cx);
            pane.attach(process_id, cx);
            pane.focus(window, cx);
            pane
        })
    })
    .detach_and_log_err(cx);
}

fn window_options(title: &'static str, width: f32, height: f32, cx: &mut App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(width), px(height)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(SharedString::new_static(title)), ..TitlebarOptions::default() }),
        app_id: Some("jack-ketch".into()),
        ..WindowOptions::default()
    }
}
