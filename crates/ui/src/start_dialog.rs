use gpui::{App, AppContext, Entity, IntoElement, ParentElement, SharedString, Styled, Window, div};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::{Sizable, WindowExt};
use serde_json::{Value, json};

use crate::store::{Store, text};
use crate::widgets::muted;

struct Fields {
    app: Entity<InputState>,
    mode: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<InputState>,
    workdir: Entity<InputState>,
}

pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (_, c) => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

pub fn open(store: Entity<Store>, window: &mut Window, cx: &mut App) {
    let Some(workspace_id) = store.read(cx).scope.clone() else {
        window.push_notification(
            gpui_component::notification::Notification::warning("Pick a project in the sidebar first; processes start inside a project."),
            cx,
        );
        return;
    };
    let input =
        |placeholder: &'static str, window: &mut Window, cx: &mut App| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    let fields = std::rc::Rc::new(Fields {
        app: input("app name from the project config", window, cx),
        mode: input("mode (optional)", window, cx),
        command: input("command, e.g. npm", window, cx),
        args: input("arguments, e.g. run dev", window, cx),
        workdir: input("working directory (optional, relative to the project)", window, cx),
    });
    let apps: Entity<Vec<(SharedString, Vec<SharedString>)>> = cx.new(|_| Vec::new());
    let api = store.read(cx).api.clone();
    let filler = apps.clone();
    let scope = workspace_id.clone();
    window
        .spawn(cx, async move |cx| {
            if let Ok(config) = api.call("jackketch.v1.ConfigService/GetConfig", json!({"workspaceId": scope})).await {
                let list: Vec<(SharedString, Vec<SharedString>)> = config["appInfos"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        (
                            text(a, "name").into(),
                            a["modes"].as_array().into_iter().flatten().map(|m| SharedString::from(text(m, "name"))).collect(),
                        )
                    })
                    .collect();
                filler.update(cx, |apps, cx| {
                    *apps = list;
                    cx.notify();
                });
            }
        })
        .detach();
    let start = {
        let store = store.clone();
        let fields = fields.clone();
        let workspace_id = workspace_id.clone();
        move |window: &mut Window, cx: &mut App| -> bool {
            let value = |state: &Entity<InputState>, cx: &App| state.read(cx).value().trim().to_owned();
            let (app, mode, command) = (value(&fields.app, cx), value(&fields.mode, cx), value(&fields.command, cx));
            if app.is_empty() && command.is_empty() {
                window.push_notification(gpui_component::notification::Notification::warning("Give an app name or a command."), cx);
                return false;
            }
            let mut argv: Vec<String> = Vec::new();
            if !command.is_empty() {
                argv.push(command);
                argv.extend(split_args(&value(&fields.args, cx)));
            }
            let body: Value =
                json!({"workspaceId": workspace_id, "app": app, "mode": mode, "command": argv, "workdir": value(&fields.workdir, cx)});
            store.update(cx, |store, cx| store.act("jackketch.v1.ProcessService/Start", body, "Process started", cx));
            true
        }
    };
    let start = std::rc::Rc::new(start);
    window.open_dialog(cx, move |dialog, _, cx| {
        let quick: Vec<gpui::AnyElement> = apps
            .read(cx)
            .iter()
            .enumerate()
            .map(|(index, (name, modes))| {
                let fields = fields.clone();
                let name = name.clone();
                let label = if modes.is_empty() {
                    name.to_string()
                } else {
                    format!("{name} ({})", modes.iter().map(|m| m.as_ref()).collect::<Vec<_>>().join(", "))
                };
                Button::new(("quick-app", index))
                    .outline()
                    .small()
                    .label(label)
                    .on_click(move |_, window, cx| {
                        fields.app.update(cx, |state, cx| state.set_value(name.clone(), window, cx));
                    })
                    .into_any_element()
            })
            .collect();
        let start = start.clone();
        dialog
            .title("Start a process")
            .w(gpui::px(560.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some_apps(quick, cx)
                    .child(Input::new(&fields.app))
                    .child(Input::new(&fields.mode))
                    .child(muted("or run a command", cx))
                    .child(Input::new(&fields.command))
                    .child(Input::new(&fields.args))
                    .child(Input::new(&fields.workdir)),
            )
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("start-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("start-ok").primary().label("Start").on_click(move |_, window, cx| {
                        if start(window, cx) {
                            window.close_dialog(cx);
                        }
                    })),
            )
    });
}

trait QuickApps {
    fn when_some_apps(self, apps: Vec<gpui::AnyElement>, cx: &App) -> Self;
}

impl QuickApps for gpui::Div {
    fn when_some_apps(self, apps: Vec<gpui::AnyElement>, cx: &App) -> Self {
        if apps.is_empty() {
            return self;
        }
        self.child(muted("Configured apps", cx)).child(div().flex().flex_wrap().gap_1().children(apps))
    }
}

#[cfg(test)]
mod tests {
    use super::split_args;

    #[test]
    fn arguments_split_like_a_shell() {
        assert_eq!(split_args("run dev"), ["run", "dev"]);
        assert_eq!(split_args(r#"-c "echo hi; sleep 1" 'a b'"#), ["-c", "echo hi; sleep 1", "a b"]);
        assert_eq!(split_args(r"a\ b  c"), ["a b", "c"]);
        assert_eq!(split_args(r#""""#), [""]);
        assert!(split_args("   ").is_empty());
    }
}
