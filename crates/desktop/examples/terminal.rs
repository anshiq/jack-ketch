use std::process::ExitCode;

use gpui::App;
use jk_client::{Api, UnixTransport};
use jk_paths::Paths;

fn main() -> ExitCode {
    let Some(process_id) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run -p jk-desktop --example terminal -- <process_id>");
        return ExitCode::FAILURE;
    };
    let transport = match UnixTransport::new(Paths::user().socket()) {
        Ok(transport) => transport,
        Err(err) => {
            eprintln!("terminal: {err}");
            return ExitCode::FAILURE;
        }
    };
    let api = Api::new(transport);
    gpui_platform::application().run(move |cx: &mut App| {
        if let Err(err) = jk_ui::fonts::load(cx) {
            eprintln!("terminal: cannot load bundled fonts: {err:#}");
            cx.quit();
            return;
        }
        jk_ui::open_terminal_window(api, process_id, cx);
        cx.activate(true);
    });
    ExitCode::SUCCESS
}
