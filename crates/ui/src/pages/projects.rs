use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window,
    div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::tag::Tag;
use gpui_component::{IconName, Sizable, WindowExt};
use serde_json::{Value, json};

use super::common::{Load, ago, header, refresh_button, state};
use crate::store::{Store, StoreEvent, text};
use crate::widgets::{card, confirm, muted};

pub struct ProjectsPage {
    store: Entity<Store>,
    projects: Load<Vec<Value>>,
    nested: Vec<Value>,
}

impl ProjectsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let mut page = Self { store, projects: Load::Loading, nested: Vec::new() };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        cx.spawn(async move |this, cx| {
            let projects = api.call("jackketch.v1.ProjectService/ListProjects", json!({"includeWorkspaces": true})).await;
            let nested = api.call("jackketch.v1.ProjectService/ListNestedProjects", json!({})).await;
            let _ = this.update(cx, |this, cx| {
                this.projects = match projects {
                    Ok(value) => {
                        let mut list = value["projects"].as_array().cloned().unwrap_or_default();
                        list.sort_by_key(|p| std::cmp::Reverse(p["lastUsedAt"].as_i64().unwrap_or(0)));
                        Load::Ready(list)
                    }
                    Err(err) => Load::Failed(err.message().into()),
                };
                this.nested = nested.ok().and_then(|v| v["nested"].as_array().cloned()).unwrap_or_default();
                cx.notify();
            });
        })
        .detach();
    }

    fn run(&self, method: &'static str, body: Value, done: impl Into<gpui::SharedString>, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let store = self.store.clone();
        let done = done.into();
        cx.spawn(async move |this, cx| {
            let result = api.call(method, body).await;
            store.update(cx, |store, cx| {
                match &result {
                    Ok(_) => cx.emit(StoreEvent::Done(done)),
                    Err(err) => cx.emit(StoreEvent::Failed(err.message().into())),
                }
                store.refresh(cx);
            });
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        })
        .detach();
    }

    fn rename(&self, id: String, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let page = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let (input, page, id) = (input.clone(), page.clone(), id.clone());
            let save_input = input.clone();
            dialog.title("Rename project").w(px(420.)).child(Input::new(&input)).footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("rename-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("rename-ok").primary().label("Save").on_click(move |_, window, cx| {
                        let name = save_input.read(cx).value().trim().to_owned();
                        if !name.is_empty() {
                            let id = id.clone();
                            page.update(cx, |page, cx| {
                                page.run("jackketch.v1.ProjectService/UpdateProject", json!({"projectId": id, "name": name}), "Renamed", cx)
                            });
                        }
                        window.close_dialog(cx);
                    })),
            )
        });
    }

    fn merge(&self, child: String, parent: String, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let page = cx.entity();
        window
            .spawn(cx, async move |cx| {
                let preview = api
                    .call(
                        "jackketch.v1.ProjectService/MergeNestedProject",
                        json!({"childProjectId": child, "parentProjectId": parent, "dryRun": true}),
                    )
                    .await;
                let _ = cx.update(|window, cx| match preview {
                    Err(err) => window.push_notification(gpui_component::notification::Notification::error(err.message()), cx),
                    Ok(report) => show_merge(page, child, parent, report, window, cx),
                });
            })
            .detach();
    }
}

fn show_merge(page: Entity<ProjectsPage>, child: String, parent: String, report: Value, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let apps = report["apps"].as_array().cloned().unwrap_or_default();
        let (page, child, parent) = (page.clone(), child.clone(), parent.clone());
        let toml = text(&report, "toml");
        dialog
            .title(format!("Merge {} into {}", text(&report["child"], "projectName"), text(&report["parent"], "projectName")))
            .w(px(640.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(muted("The child project's apps move into the parent's config; the child project is forgotten. Running processes keep running.", cx))
                    .children(apps.iter().map(|a| muted(format!("{} → {}{}", text(a, "name"), text(a, "status"), if text(a, "detail").is_empty() { String::new() } else { format!(" ({})", text(a, "detail")) }), cx)))
                    .child(muted(format!("{} credential profile(s) move, {} running process(es)", report["credentials"].as_u64().unwrap_or(0), report["running"].as_u64().unwrap_or(0)), cx))
                    .child(div().id("merge-toml").max_h(px(220.)).overflow_y_scroll().font_family(crate::theme::MONO_FONT).text_xs().child(toml)),
            )
            .footer(
                div().flex().justify_end().gap_2().child(Button::new("merge-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx))).child(
                    Button::new("merge-ok").primary().label("Merge").on_click(move |_, window, cx| {
                        let body = json!({"childProjectId": child, "parentProjectId": parent, "dryRun": false});
                        page.update(cx, |page, cx| page.run("jackketch.v1.ProjectService/MergeNestedProject", body, "Projects merged", cx));
                        window.close_dialog(cx);
                    }),
                ),
            )
    });
}

impl Render for ProjectsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list: Vec<Value> = match &self.projects {
            Load::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let nested_cards: Vec<_> = self
            .nested
            .iter()
            .enumerate()
            .map(|(index, n)| {
                let (child, parent) = (text(&n["child"], "projectId"), text(&n["parent"], "projectId"));
                card(cx)
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_color(gpui_component::ActiveTheme::theme(&**cx).warning)
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().text_sm().child(format!(
                                "{} is inside {}",
                                text(&n["child"], "projectName"),
                                text(&n["parent"], "projectName")
                            )))
                            .child(muted(text(&n["child"], "path"), cx)),
                    )
                    .child(
                        Button::new(("merge", index))
                            .outline()
                            .small()
                            .label("Review merge")
                            .on_click(cx.listener(move |this, _, window, cx| this.merge(child.clone(), parent.clone(), window, cx))),
                    )
            })
            .collect();
        let cards: Vec<_> = list
            .iter()
            .enumerate()
            .map(|(index, p)| {
                let id = text(p, "id");
                let name = text(p, "name");
                let workspaces = p["workspaces"].as_array().cloned().unwrap_or_default();
                let (rename_id, rename_name, forget_id, forget_name) = (id.clone(), name.clone(), id.clone(), name.clone());
                card(cx)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(name.clone()))
                            .child(muted(format!("used {}", ago(p["lastUsedAt"].as_i64().unwrap_or(0))), cx))
                            .child(div().flex_1())
                            .child(Button::new(("rename", index)).ghost().xsmall().label("Rename").on_click(cx.listener(move |this, _, window, cx| this.rename(rename_id.clone(), rename_name.clone(), window, cx))))
                            .child(Button::new(("forget", index)).ghost().xsmall().icon(IconName::Delete).label("Forget").on_click(cx.listener(move |_, _, window, cx| {
                                let page = cx.entity();
                                let (id, name) = (forget_id.clone(), forget_name.clone());
                                confirm(window, cx, format!("Forget {name}?"), "jack-ketch drops the project's config, history and credentials. Files on disk are not touched; opening the folder again creates a new project.", "Forget", true, move |_, cx| {
                                    let id = id.clone();
                                    page.update(cx, |page, cx| page.run("jackketch.v1.ProjectService/ForgetProject", json!({"projectId": id}), "Project forgotten", cx));
                                });
                            }))),
                    )
                    .children(workspaces.iter().map(|w| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().font_family(crate::theme::MONO_FONT).truncate().child(text(w, "path")))
                            .children((!text(w, "gitCommonDir").is_empty()).then(|| Tag::secondary().outline().child("git worktree")))
                    }))
            })
            .collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Projects", format!("{} known", list.len()), cx)
                    .child(Button::new("projects-gc").ghost().small().label("Clean up missing paths").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.run("jackketch.v1.ProjectService/GC", json!({}), "Removed workspaces whose folders are gone", cx);
                        },
                    )))
                    .child(refresh_button("projects-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(
                div()
                    .id("projects-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(nested_cards)
                    .children(cards)
                    .children(state(
                        &self.projects,
                        list.is_empty(),
                        "No projects yet: they appear when an agent or the CLI opens a folder.",
                        cx,
                    )),
            )
    }
}
