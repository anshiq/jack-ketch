use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Editor, EditorState, InputEvent};
use gpui_component::tag::Tag;
use gpui_component::{ActiveTheme, IconName, Sizable};
use serde_json::{Value, json};

use super::common::{Load, ago, header, refresh_button};
use crate::store::{Store, text};
use crate::widgets::{card, confirm, diff_view, muted};

enum Panel {
    None,
    Validation(Value),
    Plan(Value),
    Revisions(Load<Vec<Value>>),
    Revision(Value),
    Busy(&'static str),
}

pub struct ConfigPage {
    store: Entity<Store>,
    editor: Entity<EditorState>,
    scope: Option<String>,
    project_id: String,
    revision: i64,
    loaded_text: String,
    dirty: bool,
    proposal: Value,
    status: Load<()>,
    panel: Panel,
    _subs: Vec<Subscription>,
}

impl ConfigPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx).language("toml").line_number(true).placeholder("No config yet: write [apps.<name>] tables here.")
        });
        let subs = vec![
            cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.dirty = editor.read(cx).value().as_ref() != this.loaded_text;
                    cx.notify();
                }
            }),
            cx.observe_in(&store, window, |this, store, window, cx| {
                if store.read(cx).scope != this.scope {
                    this.reload(window, cx);
                }
            }),
        ];
        Self {
            store,
            editor,
            scope: None,
            project_id: String::new(),
            revision: 0,
            loaded_text: String::new(),
            dirty: false,
            proposal: Value::Null,
            status: Load::Loading,
            panel: Panel::None,
            _subs: subs,
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.scope = store.scope.clone();
        let Some(workspace) = self.scope.clone() else {
            self.status = Load::Ready(());
            cx.notify();
            return;
        };
        let api = store.api.clone();
        self.status = Load::Loading;
        cx.spawn_in(window, async move |this, cx| {
            let result = api.call("jackketch.v1.ConfigService/GetConfig", json!({"workspaceId": workspace})).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(config) => {
                        this.project_id = text(&config, "projectId");
                        this.revision = config["revision"].as_i64().unwrap_or(0);
                        this.loaded_text = config["raw"]["project"].as_str().unwrap_or_default().to_owned();
                        this.proposal = config["pendingProposal"].clone();
                        let loaded = this.loaded_text.clone();
                        this.editor.update(cx, |editor, cx| editor.set_value(loaded, window, cx));
                        this.dirty = false;
                        this.status = Load::Ready(());
                    }
                    Err(err) => this.status = Load::Failed(err.message().into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn text(&self, cx: &Context<Self>) -> String {
        self.editor.read(cx).value().to_string()
    }

    fn call(
        &mut self,
        label: &'static str,
        method: &'static str,
        body: Value,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, SharedString>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
    ) {
        self.panel = Panel::Busy(label);
        let api = self.store.read(cx).api.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.call(method, body).await.map_err(|err| SharedString::from(err.message()));
            let _ = this.update_in(cx, |this, window, cx| {
                done(this, result, window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn validate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"toml": self.text(cx)});
        self.call(
            "Validating…",
            "jackketch.v1.ConfigService/Validate",
            body,
            cx,
            |this, result, _, _| {
                this.panel = match result {
                    Ok(value) => Panel::Validation(value),
                    Err(err) => {
                        Panel::Validation(json!({"valid": false, "errors": [{"line": 0, "column": 0, "message": err.to_string()}]}))
                    }
                };
            },
            window,
        );
    }

    fn plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"workspaceId": self.scope.clone().unwrap_or_default(), "toml": self.text(cx)});
        self.call(
            "Planning…",
            "jackketch.v1.ConfigService/Plan",
            body,
            cx,
            |this, result, _, _| {
                this.panel = match result {
                    Ok(value) => Panel::Plan(value),
                    Err(err) => {
                        Panel::Validation(json!({"valid": false, "errors": [{"line": 0, "column": 0, "message": err.to_string()}]}))
                    }
                };
            },
            window,
        );
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"projectId": self.project_id, "workspaceId": self.scope.clone().unwrap_or_default(), "layer": "project", "toml": self.text(cx), "baseRevision": self.revision, "message": "edited in the jack-ketch app", "restartAffected": true});
        let store = self.store.clone();
        self.call(
            "Applying…",
            "jackketch.v1.ConfigService/Apply",
            body,
            cx,
            move |this, result, window, cx| match result {
                Ok(value) if value["applied"] == Value::Bool(true) => {
                    let restarted = value["restarted"].as_array().map_or(0, Vec::len);
                    store.update(cx, |_, cx| {
                        cx.emit(crate::store::StoreEvent::Done(
                            format!(
                                "Applied revision {}{}",
                                value["revision"],
                                if restarted > 0 { format!(", restarted {restarted}") } else { String::new() }
                            )
                            .into(),
                        ))
                    });
                    this.panel = Panel::None;
                    this.reload(window, cx);
                }
                Ok(value) => this.panel = Panel::Validation(json!({"valid": false, "errors": value["errors"]})),
                Err(err) => {
                    let message = if err.contains("stale_revision") {
                        "Someone changed the config after you loaded it. Reload, then apply your edit again.".to_owned()
                    } else {
                        err.to_string()
                    };
                    this.panel = Panel::Validation(json!({"valid": false, "errors": [{"line": 0, "column": 0, "message": message}]}));
                }
            },
            window,
        );
    }

    fn revisions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"projectId": self.project_id, "layer": "project", "limit": 50});
        self.call(
            "Loading revisions…",
            "jackketch.v1.ConfigService/ListRevisions",
            body,
            cx,
            |this, result, _, _| {
                this.panel = Panel::Revisions(match result {
                    Ok(value) => Load::Ready(value["revisions"].as_array().cloned().unwrap_or_default()),
                    Err(err) => Load::Failed(err),
                });
            },
            window,
        );
    }

    fn open_revision(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"projectId": self.project_id, "revision": id});
        self.call(
            "Loading revision…",
            "jackketch.v1.ConfigService/GetRevision",
            body,
            cx,
            |this, result, _, _| {
                this.panel = match result {
                    Ok(value) => Panel::Revision(value),
                    Err(err) => Panel::Revisions(Load::Failed(err)),
                };
            },
            window,
        );
    }

    fn rollback(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"projectId": self.project_id, "workspaceId": self.scope.clone().unwrap_or_default(), "revision": id, "baseRevision": self.revision, "message": format!("rolled back to revision {id}")});
        let store = self.store.clone();
        self.call(
            "Rolling back…",
            "jackketch.v1.ConfigService/Rollback",
            body,
            cx,
            move |this, result, window, cx| {
                match result {
                    Ok(value) => store.update(cx, |_, cx| {
                        cx.emit(crate::store::StoreEvent::Done(format!("Rolled back; now revision {}", value["revision"]).into()))
                    }),
                    Err(err) => store.update(cx, |_, cx| cx.emit(crate::store::StoreEvent::Failed(err))),
                }
                this.panel = Panel::None;
                this.reload(window, cx);
            },
            window,
        );
    }

    fn resolve(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let body = json!({"projectId": self.project_id, "proposalId": text(&self.proposal, "id"), "action": action});
        let store = self.store.clone();
        self.call(
            "Resolving proposal…",
            "jackketch.v1.ConfigService/ResolveProposal",
            body,
            cx,
            move |this, result, window, cx| {
                match result {
                    Ok(_) => store.update(cx, |_, cx| {
                        cx.emit(crate::store::StoreEvent::Done(if action == "approve" {
                            "Proposal applied".into()
                        } else {
                            "Proposal dismissed".into()
                        }))
                    }),
                    Err(err) => store.update(cx, |_, cx| cx.emit(crate::store::StoreEvent::Failed(err))),
                }
                this.panel = Panel::None;
                this.reload(window, cx);
            },
            window,
        );
    }

    fn render_panel(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let theme = cx.theme();
        let element = match &self.panel {
            Panel::None => return None,
            Panel::Busy(label) => muted(*label, cx).into_any_element(),
            Panel::Validation(value) => {
                let errors = value["errors"].as_array().cloned().unwrap_or_default();
                let warnings = value["warnings"].as_array().cloned().unwrap_or_default();
                if errors.is_empty() && warnings.is_empty() {
                    div().text_sm().text_color(theme.success).child("Valid: no errors or warnings.").into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(errors.iter().map(|e| {
                            let place = match (e["line"].as_i64().unwrap_or(0), e["column"].as_i64().unwrap_or(0)) {
                                (0, _) => String::new(),
                                (line, column) => format!("line {line}:{column} "),
                            };
                            div().text_sm().text_color(theme.danger).child(format!("{place}{}", text(e, "message")))
                        }))
                        .children(warnings.iter().map(|w| {
                            div().text_sm().text_color(theme.warning).child(w.as_str().map_or_else(|| text(w, "message"), str::to_owned))
                        }))
                        .into_any_element()
                }
            }
            Panel::Plan(value) => {
                let changes = value["changes"].as_array().cloned().unwrap_or_default();
                let stale = value["stale"] == Value::Bool(true);
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(stale.then(|| {
                        div()
                            .text_sm()
                            .text_color(theme.warning)
                            .child("The config changed since you loaded it; applying will be refused until you reload.")
                    }))
                    .children(if changes.is_empty() { Some(muted("No app changes.", cx).into_any_element()) } else { None })
                    .children(changes.iter().map(|c| {
                        let kind = text(c, "kind");
                        let tag = match kind.as_str() {
                            "added" => Tag::success(),
                            "removed" => Tag::danger(),
                            "restart" => Tag::warning(),
                            _ => Tag::info(),
                        };
                        let fields = c["fields"]
                            .as_array()
                            .map(|f| f.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
                            .unwrap_or_default();
                        let affected = c["affected_process_ids"].as_array().map_or(0, Vec::len);
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(tag.outline().child(kind.clone()))
                            .child(div().text_sm().child(text(c, "app")))
                            .child(muted(
                                format!("{fields}{}", if affected > 0 { format!(" · {affected} running") } else { String::new() }),
                                cx,
                            ))
                            .into_any_element()
                    }))
                    .child(diff_view(&text(value, "diff"), cx))
                    .into_any_element()
            }
            Panel::Revisions(load) => match load {
                Load::Loading => muted("Loading…", cx).into_any_element(),
                Load::Failed(err) => muted(err.clone(), cx).into_any_element(),
                Load::Ready(list) => div()
                    .flex()
                    .flex_col()
                    .children(list.iter().enumerate().map(|(index, rev)| {
                        let id = rev["id"].as_i64().unwrap_or(0);
                        let current = id == self.revision;
                        div()
                            .id(("revision", index))
                            .flex()
                            .items_center()
                            .gap_3()
                            .py_1()
                            .px_2()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.secondary_hover))
                            .on_click(cx.listener(move |this, _, window, cx| this.open_revision(id, window, cx)))
                            .child(div().w(px(50.)).text_sm().child(format!("#{id}")))
                            .child(div().w(px(80.)).child(muted(ago(rev["createdAt"].as_i64().unwrap_or(0)), cx)))
                            .child(div().w(px(80.)).child(muted(text(rev, "source"), cx)))
                            .child(div().flex_1().truncate().text_sm().child(text(rev, "message")))
                            .children(current.then(|| Tag::success().outline().child("active")))
                    }))
                    .into_any_element(),
            },
            Panel::Revision(value) => {
                let id = value["revision"]["id"].as_i64().unwrap_or(0);
                let content = text(value, "content");
                let previous = text(value, "previousContent");
                let diff = line_diff(&previous, &content);
                let load = content.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(format!("Revision #{id}")))
                            .child(muted(text(&value["revision"], "message"), cx))
                            .child(div().flex_1())
                            .child(
                                Button::new("rev-back")
                                    .ghost()
                                    .xsmall()
                                    .label("All revisions")
                                    .on_click(cx.listener(|this, _, window, cx| this.revisions(window, cx))),
                            )
                            .child(Button::new("rev-load").outline().xsmall().label("Load into editor").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    let text = load.clone();
                                    this.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                                    this.dirty = true;
                                    cx.notify();
                                },
                            )))
                            .children((id != self.revision).then(|| {
                                Button::new("rev-rollback").danger().xsmall().label("Roll back to this").on_click(cx.listener(
                                    move |_, _, window, cx| {
                                        let page = cx.entity();
                                        confirm(
                                            window,
                                            cx,
                                            format!("Roll back to revision #{id}?"),
                                            "This writes a new revision with that content and hot-reloads the project's apps.",
                                            "Roll back",
                                            true,
                                            move |window, cx| {
                                                page.update(cx, |page, cx| page.rollback(id, window, cx));
                                            },
                                        );
                                    },
                                ))
                            })),
                    )
                    .child(muted("Changes against the revision before it:", cx))
                    .child(diff_view(&diff, cx))
                    .into_any_element()
            }
        };
        Some(card(cx).id("config-panel").max_h(px(320.)).overflow_y_scroll().child(element).into_any_element())
    }
}

pub fn line_diff(before: &str, after: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let mut out = String::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                out.push_str(&format!("  {x}\n"));
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) => {
                if b[j..].contains(x) {
                    out.push_str(&format!("+ {y}\n"));
                    j += 1;
                } else if a[i..].contains(y) {
                    out.push_str(&format!("- {x}\n"));
                    i += 1;
                } else {
                    out.push_str(&format!("- {x}\n+ {y}\n"));
                    i += 1;
                    j += 1;
                }
            }
            (Some(x), None) => {
                out.push_str(&format!("- {x}\n"));
                i += 1;
            }
            (None, Some(y)) => {
                out.push_str(&format!("+ {y}\n"));
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

impl Render for ConfigPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.scope.is_none() {
            return div()
                .p_6()
                .flex()
                .flex_col()
                .gap_3()
                .child(header("Config", "", cx))
                .child(muted("Config belongs to a project: pick one in the sidebar.", cx))
                .into_any_element();
        }
        let note = match &self.status {
            Load::Loading => "loading…".to_owned(),
            Load::Failed(err) => err.to_string(),
            Load::Ready(()) => format!("revision {}{}", self.revision, if self.dirty { " · unsaved changes" } else { "" }),
        };
        let proposal = (!self.proposal.is_null()).then(|| {
            let items = self.proposal["summary"].as_array().cloned().unwrap_or_default();
            card(cx)
                .flex()
                .flex_col()
                .gap_2()
                .border_color(cx.theme().info)
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Detected changes are waiting for your approval"))
                .children(
                    items.iter().map(|item| muted(format!("{} {}: {}", text(item, "action"), text(item, "app"), text(item, "reason")), cx)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            Button::new("proposal-approve")
                                .primary()
                                .small()
                                .label("Approve")
                                .on_click(cx.listener(|this, _, window, cx| this.resolve("approve", window, cx))),
                        )
                        .child(
                            Button::new("proposal-dismiss")
                                .ghost()
                                .small()
                                .label("Dismiss")
                                .on_click(cx.listener(|this, _, window, cx| this.resolve("dismiss", window, cx))),
                        ),
                )
        });
        let panel = self.render_panel(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Config", note, cx)
                    .child(
                        Button::new("cfg-revisions")
                            .ghost()
                            .small()
                            .label("Revisions")
                            .on_click(cx.listener(|this, _, window, cx| this.revisions(window, cx))),
                    )
                    .child(
                        Button::new("cfg-validate")
                            .ghost()
                            .small()
                            .label("Validate")
                            .on_click(cx.listener(|this, _, window, cx| this.validate(window, cx))),
                    )
                    .child(
                        Button::new("cfg-plan")
                            .outline()
                            .small()
                            .label("Plan")
                            .on_click(cx.listener(|this, _, window, cx| this.plan(window, cx))),
                    )
                    .child(
                        Button::new("cfg-apply")
                            .primary()
                            .small()
                            .icon(IconName::Check)
                            .label("Apply")
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                    .child(
                        refresh_button("cfg-reload")
                            .tooltip("Reload from the daemon (drops unsaved edits)")
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    ),
            )
            .children(proposal)
            .children(panel)
            .child(div().flex_1().min_h(px(200.)).child(Editor::new(&self.editor).h_full()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::line_diff;

    #[test]
    fn line_diff_marks_added_removed_and_kept_lines() {
        assert_eq!(line_diff("a\nb\nc\n", "a\nc\nd\n"), "  a\n- b\n  c\n+ d\n");
        assert_eq!(line_diff("", "x\n"), "+ x\n");
        assert_eq!(line_diff("x\n", "y\n"), "- x\n+ y\n");
    }
}
