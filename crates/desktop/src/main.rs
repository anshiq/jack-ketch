use std::process::ExitCode;

use gpui::App;
use jk_client::{Api, UnixTransport};
use jk_paths::Paths;

fn route() -> Result<(jk_ui::Route, Option<String>), String> {
    let mut args = std::env::args().skip(1);
    let mut route = jk_ui::Route::Overview;
    let mut project = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--process" => route = jk_ui::Route::Process(args.next().ok_or("--process needs a process id")?),
            "--page" => {
                let name = args.next().unwrap_or_default();
                route = jk_ui::Route::parse(&name).ok_or_else(|| format!("unknown page {name:?} (overview, processes, logs, apps, activity, sessions, ports, audit, config, credentials, projects, integrations or settings)"))?;
            }
            "--project" => {
                let path = args.next().ok_or("--project needs a path")?;
                project = Some(std::path::absolute(&path).map_err(|err| err.to_string())?.display().to_string());
            }
            "-h" | "--help" => return Err("usage: jack-ketch-desktop [--page <name>] [--process <id>] [--project <path>]".into()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok((route, project))
}

fn main() -> ExitCode {
    let (route, project) = match route() {
        Ok(route) => route,
        Err(err) => {
            eprintln!("jack-ketch-desktop: {err}");
            return ExitCode::from(2);
        }
    };
    let socket = Paths::user().socket();
    let transport = match UnixTransport::new(&socket) {
        Ok(transport) => transport,
        Err(err) => {
            eprintln!("jack-ketch-desktop: {err}");
            return ExitCode::FAILURE;
        }
    };
    let api = Api::new(transport);
    gpui_platform::application().with_assets(gpui_kit_assets::Assets).run(move |cx: &mut App| {
        if let Err(err) = jk_ui::init(cx) {
            eprintln!("jack-ketch-desktop: cannot load bundled fonts: {err:#}");
            cx.quit();
            return;
        }
        jk_ui::open_main_window(api, None, route, project, cx);
        cx.activate(true);
    });
    ExitCode::SUCCESS
}
