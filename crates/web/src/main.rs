#![cfg_attr(target_family = "wasm", no_main)]

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    use std::rc::Rc;

    use gpui::App;
    use jk_client::{Api, FetchTransport};

    gpui_platform::web_init();
    let search = web_sys::window().and_then(|w| w.location().search().ok()).unwrap_or_default();
    let param = |key: &str| -> Option<String> {
        search.trim_start_matches('?').split('&').find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            (name == key).then(|| js_sys::decode_uri_component(value).ok().and_then(|v| v.as_string()).unwrap_or_else(|| value.to_owned()))
        })
    };
    let route = param("page")
        .and_then(|p| jk_ui::Route::parse(&p))
        .or_else(|| param("process").map(jk_ui::Route::Process))
        .unwrap_or(jk_ui::Route::Overview);
    let project = param("project");
    let api = Api::new(FetchTransport::from_location());
    let relogin: jk_ui::Relogin = Rc::new(|token: &str| Api::new(FetchTransport::with_token(token)));
    let origin = web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default();
    gpui_platform::single_threaded_web().with_assets(gpui_kit_assets::Assets::new(origin)).run(move |cx: &mut App| {
        if let Err(err) = jk_ui::init(cx) {
            web_sys::console::error_1(&format!("jack-ketch: cannot load bundled fonts: {err:#}").into());
            return;
        }
        jk_ui::open_main_window(api, Some(relogin), route, project, cx);
        cx.activate(true);
    });
}

#[cfg(not(target_family = "wasm"))]
fn main() -> std::process::ExitCode {
    eprintln!("jk-web builds only for wasm32-unknown-unknown: run `trunk serve` in crates/web");
    std::process::ExitCode::FAILURE
}
