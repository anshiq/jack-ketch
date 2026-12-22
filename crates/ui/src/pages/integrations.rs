use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::tag::Tag;
use gpui_component::{ActiveTheme, Sizable, WindowExt};
use serde_json::{Value, json};

use super::common::{Load, header, refresh_button, state};
use crate::store::{Store, StoreEvent, text};
use crate::widgets::{card, diff_view, muted};

pub struct IntegrationsPage {
    store: Entity<Store>,
    scope: Option<String>,
    harnesses: Load<Vec<Value>>,
}

impl IntegrationsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this: &mut Self, store, cx| {
            if store.read(cx).scope != this.scope {
                this.refresh(cx);
            }
        })
        .detach();
        let mut page = Self { store, scope: None, harnesses: Load::Loading };
        page.refresh(cx);
        page
    }

    fn project_path(&self, cx: &App) -> String {
        let store = self.store.read(cx);
        store.scope.as_deref().and_then(|id| store.workspace(id)).map(|(_, w)| w.path.clone()).unwrap_or_default()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.scope = self.store.read(cx).scope.clone();
        let api = self.store.read(cx).api.clone();
        let body = json!({"projectPath": self.project_path(cx)});
        cx.spawn(async move |this, cx| {
            let result = api.call("jackketch.v1.IntegrationService/ListHarnesses", body).await;
            let _ = this.update(cx, |this, cx| {
                this.harnesses = match result {
                    Ok(value) => Load::Ready(value["harnesses"].as_array().cloned().unwrap_or_default()),
                    Err(err) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn change(&self, harness: String, scope: String, remove: bool, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let project = self.project_path(cx);
        let page = cx.entity();
        let body = json!({"harness": harness, "scope": scope, "projectPath": project, "action": if remove { "remove" } else { "install" }});
        window
            .spawn(cx, async move |cx| {
                let preview = api.call("jackketch.v1.IntegrationService/PreviewInstall", body.clone()).await;
                let _ = cx.update(|window, cx| match preview {
                    Err(err) => window.push_notification(gpui_component::notification::Notification::error(err.message()), cx),
                    Ok(value) => confirm_change(page, body, remove, text(&value, "diff"), window, cx),
                });
            })
            .detach();
    }

    fn run(&self, method: &'static str, body: Value, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let result = api.call(method, body).await;
            store.update(cx, |_, cx| match &result {
                Ok(value) => {
                    let message = if value["changed"] == Value::Bool(false) {
                        "Nothing to change".to_owned()
                    } else {
                        format!("Updated {}. {}", text(value, "path"), text(value, "restartHint"))
                    };
                    cx.emit(StoreEvent::Done(message.into()));
                }
                Err(err) => cx.emit(StoreEvent::Failed(err.message().into())),
            });
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        })
        .detach();
    }

    fn show(&self, harness: String, method: &'static str, scope: String, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let body = json!({"harness": harness, "scope": scope, "projectPath": self.project_path(cx)});
        window
            .spawn(cx, async move |cx| {
                let result = api.call(method, body).await;
                let _ = cx.update(|window, cx| match result {
                    Err(err) => window.push_notification(gpui_component::notification::Notification::error(err.message()), cx),
                    Ok(value) if method.ends_with("Verify") => show_checks(value, window, cx),
                    Ok(value) => show_snippet(value, window, cx),
                });
            })
            .detach();
    }
}

fn confirm_change(page: Entity<IntegrationsPage>, body: Value, remove: bool, diff: String, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let (page, body) = (page.clone(), body.clone());
        let method = if remove { "jackketch.v1.IntegrationService/RemoveMCP" } else { "jackketch.v1.IntegrationService/InstallMCP" };
        let content = if diff.trim().is_empty() {
            muted("Already up to date: nothing changes.", cx).into_any_element()
        } else {
            div().id("integration-diff").max_h(px(360.)).overflow_y_scroll().child(diff_view(&diff, cx)).into_any_element()
        };
        dialog
            .title(if remove { "Remove the jack-ketch entry" } else { "Install the jack-ketch entry" })
            .w(px(720.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(muted("These files change; each one is backed up next to itself as .jack-ketch.bak.", cx))
                    .child(content),
            )
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("change-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("change-ok").primary().label(if remove { "Remove" } else { "Apply" }).on_click(
                        move |_, window, cx| {
                            let body = body.clone();
                            page.update(cx, |page, cx| page.run(method, body, cx));
                            window.close_dialog(cx);
                        },
                    )),
            )
    });
}

fn show_checks(value: Value, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let checks = value["checks"].as_array().cloned().unwrap_or_default();
        let theme = cx.theme();
        dialog
            .title(if value["ok"] == Value::Bool(true) {
                "Verified: the agent can start jack-ketch"
            } else {
                "Verification found problems"
            })
            .w(px(640.))
            .child(div().flex().flex_col().gap_1().children(checks.iter().map(|c| {
                let ok = c["ok"] == Value::Bool(true);
                div().text_sm().text_color(if ok { theme.success } else { theme.danger }).child(format!(
                    "{} {}: {}",
                    if ok { "✓" } else { "✗" },
                    text(c, "name"),
                    text(c, "detail")
                ))
            })))
    });
}

fn show_snippet(value: Value, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let snippet = text(&value, "text");
        let copy = snippet.clone();
        let mut lines: Vec<String> = Vec::new();
        for (label, key) in [("File", "path"), ("CLI", "cli"), ("Deeplink", "deeplink"), ("Steps", "steps")] {
            let v = text(&value, key);
            if !v.is_empty() {
                lines.push(format!("{label}: {v}"));
            }
        }
        dialog
            .title("Config snippet")
            .w(px(720.))
            .child(
                div().flex().flex_col().gap_2().children(lines.into_iter().map(|l| muted(l, cx))).child(
                    div()
                        .id("snippet")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(px(6.))
                        .bg(cx.theme().secondary)
                        .font_family(crate::theme::MONO_FONT)
                        .text_xs()
                        .whitespace_nowrap()
                        .children(snippet.lines().map(|l| div().child(l.to_owned())))
                        .into_any_element(),
                ),
            )
            .footer(
                div().flex().justify_end().child(
                    Button::new("snippet-copy")
                        .primary()
                        .label("Copy snippet")
                        .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))),
                ),
            )
    });
}

fn status_tag(status: &str) -> Tag {
    let (tag, label) = match status {
        "installed" => (Tag::success(), "connected"),
        "outdated" => (Tag::warning(), "update available"),
        "broken" => (Tag::danger(), "broken"),
        "absent" => (Tag::secondary(), "not installed"),
        _ => (Tag::secondary(), "unavailable"),
    };
    tag.outline().child(label)
}

impl Render for IntegrationsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list: Vec<Value> = match &self.harnesses {
            Load::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let cards: Vec<_> = list
            .iter()
            .enumerate()
            .map(|(index, h)| {
                let id = text(h, "id");
                let detected = h["detected"] == Value::Bool(true);
                let connected = h["connected"].as_u64().unwrap_or(0);
                let scopes: Vec<_> = h["scopes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .enumerate()
                    .map(|(scope_index, s)| {
                        let scope = text(&s, "scope");
                        let status = text(&s, "status");
                        let key = index * 10 + scope_index;
                        let (install_id, install_scope, remove_id, remove_scope) = (id.clone(), scope.clone(), id.clone(), scope.clone());
                        let installable = matches!(status.as_str(), "absent" | "outdated" | "broken");
                        let removable = matches!(status.as_str(), "installed" | "outdated" | "broken");
                        let problems: Vec<String> = s["entries"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .flat_map(|e| e["problems"].as_array().cloned().unwrap_or_default())
                            .filter_map(|p| p.as_str().map(str::to_owned))
                            .collect();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(70.)).text_sm().child(scope.clone()))
                            .child(status_tag(&status))
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .child(muted(if problems.is_empty() { text(&s, "error") } else { problems.join("; ") }, cx)),
                            )
                            .children(installable.then(|| {
                                Button::new(("install", key))
                                    .outline()
                                    .xsmall()
                                    .label(if status == "absent" { "Install" } else { "Update" })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.change(install_id.clone(), install_scope.clone(), false, window, cx)
                                    }))
                            }))
                            .children(removable.then(|| {
                                Button::new(("remove", key)).ghost().xsmall().label("Remove").on_click(cx.listener(
                                    move |this, _, window, cx| this.change(remove_id.clone(), remove_scope.clone(), true, window, cx),
                                ))
                            }))
                    })
                    .collect();
                let instructions = &h["instructions"];
                let instructions_note = if instructions.is_null() {
                    String::new()
                } else if instructions["installed"] != Value::Bool(true) {
                    format!("agent instructions not in {}", text(instructions, "path"))
                } else if instructions["upToDate"] != Value::Bool(true) {
                    format!("agent instructions outdated in {}", text(instructions, "path"))
                } else {
                    format!("agent instructions in {}", text(instructions, "path"))
                };
                let (verify_id, snippet_id) = (id.clone(), id.clone());
                card(cx)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(text(h, "displayName")))
                            .child(if detected {
                                Tag::info().outline().child(format!("detected {}", text(h, "version")).trim().to_owned())
                            } else {
                                Tag::secondary().outline().child("not detected")
                            })
                            .children((connected > 0).then(|| Tag::success().outline().child(format!("{connected} session(s) now"))))
                            .child(div().flex_1())
                            .child(Button::new(("snippet", index)).ghost().xsmall().label("Snippet").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.show(snippet_id.clone(), "jackketch.v1.IntegrationService/GetSnippet", "user".into(), window, cx)
                                },
                            )))
                            .child(Button::new(("verify", index)).ghost().xsmall().label("Verify").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.show(verify_id.clone(), "jackketch.v1.IntegrationService/Verify", "user".into(), window, cx)
                                },
                            ))),
                    )
                    .children(scopes)
                    .children((!instructions_note.is_empty()).then(|| muted(instructions_note, cx)))
                    .children((!text(h, "manualSteps").is_empty()).then(|| muted(text(h, "manualSteps"), cx)))
                    .into_any_element()
            })
            .collect();
        let note: SharedString =
            if self.scope.is_none() { "user scope; pick a project for project scopes".into() } else { "user and project scopes".into() };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Integrations", note, cx)
                    .child(refresh_button("integrations-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(div().id("integrations-list").flex_1().overflow_y_scroll().flex().flex_col().gap_3().children(cards).children(state(
                &self.harnesses,
                list.is_empty(),
                "No harnesses known.",
                cx,
            )))
    }
}
