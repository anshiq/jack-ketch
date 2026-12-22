use gpui::StatefulInteractiveElement;
use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Editor, EditorState, Input, InputState};
use gpui_component::switch::Switch;
use gpui_component::tag::Tag;
use gpui_component::{ActiveTheme, IconName, Sizable, WindowExt};
use serde_json::{Value, json};

use super::common::{Load, ago, header, refresh_button};
use crate::store::{Store, StoreEvent, text};
use crate::widgets::{card, confirm, muted};

const KINDS: [&str; 6] = ["bearer", "header", "cookie", "query", "basic", "variable"];

pub struct CredentialsPage {
    store: Entity<Store>,
    scope: Option<String>,
    profiles: Load<Vec<Value>>,
    hint: String,
    keystore: Value,
    proxies: Vec<Value>,
}

struct FieldRow {
    name: Entity<InputState>,
    target: Entity<InputState>,
    value: Entity<InputState>,
    kind: &'static str,
    secret: bool,
    had_value: bool,
}

pub struct ProfileForm {
    id: String,
    name: Entity<InputState>,
    description: Entity<InputState>,
    environment: Entity<InputState>,
    recipe: Entity<EditorState>,
    default: bool,
    fields: Vec<FieldRow>,
}

impl ProfileForm {
    fn new(profile: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &str, value: String, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let get = |key: &str| profile.map(|p| text(p, key)).unwrap_or_default();
        let recipe_text = profile
            .and_then(|p| p.get("recipe"))
            .filter(|r| !r.is_null())
            .map(|r| serde_json::to_string_pretty(r).unwrap_or_default())
            .unwrap_or_default();
        let mut form = Self {
            id: get("id"),
            name: input("profile name, e.g. admin", get("name"), window, cx),
            description: input("description (optional)", get("description"), window, cx),
            environment: input("environment (local, staging, prod…)", get("environment"), window, cx),
            recipe: cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("json")
                    .line_number(true)
                    .placeholder("optional login recipe as JSON")
                    .default_value(recipe_text)
            }),
            default: profile.is_some_and(|p| p["default"] == Value::Bool(true)),
            fields: Vec::new(),
        };
        for field in profile.and_then(|p| p["fields"].as_array()).into_iter().flatten() {
            form.push_field(Some(field), window, cx);
        }
        if form.fields.is_empty() {
            form.push_field(None, window, cx);
        }
        form
    }

    fn push_field(&mut self, field: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) {
        let get = |key: &str| field.map(|f| text(f, key)).unwrap_or_default();
        let secret = field.is_none_or(|f| f["secret"] == Value::Bool(true));
        let had_value = field.is_some_and(|f| f["has_value"] == Value::Bool(true));
        let kind = KINDS.into_iter().find(|k| *k == get("kind")).unwrap_or("bearer");
        let value_placeholder = if had_value { "stored; leave empty to keep" } else { "value" };
        let value = get("value");
        self.fields.push(FieldRow {
            name: cx.new(|cx| InputState::new(window, cx).placeholder("field name, e.g. token").default_value(get("name"))),
            target: cx.new(|cx| InputState::new(window, cx).placeholder("header / cookie / query name").default_value(get("target"))),
            value: cx.new(|cx| InputState::new(window, cx).placeholder(value_placeholder).masked(secret).default_value(value)),
            kind,
            secret,
            had_value,
        });
        cx.notify();
    }

    fn body(&self, workspace: &str, cx: &App) -> Result<Value, String> {
        let value = |state: &Entity<InputState>| state.read(cx).value().trim().to_owned();
        let name = value(&self.name);
        if name.is_empty() {
            return Err("give the profile a name".into());
        }
        let fields: Vec<Value> = self
            .fields
            .iter()
            .filter(|f| !value(&f.name).is_empty())
            .map(|f| {
                let secret_value = value(&f.value);
                json!({"name": value(&f.name), "kind": f.kind, "target": value(&f.target), "secret": f.secret, "value": secret_value, "keep": f.had_value && secret_value.is_empty()})
            })
            .collect();
        let recipe_text = self.recipe.read(cx).value().trim().to_owned();
        let recipe: Value = if recipe_text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&recipe_text).map_err(|err| format!("recipe is not valid JSON: {err}"))?
        };
        Ok(json!({
            "workspaceId": workspace,
            "profile": {"id": self.id, "name": name, "description": value(&self.description), "environment": value(&self.environment), "default": self.default, "fields": fields, "recipe": recipe},
        }))
    }
}

impl Render for ProfileForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = self
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let kind = field.kind;
                let next = KINDS[(KINDS.iter().position(|k| *k == kind).unwrap_or(0) + 1) % KINDS.len()];
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(120.)).child(Input::new(&field.name)))
                    .child(
                        Button::new(("kind", index))
                            .outline()
                            .xsmall()
                            .w(px(76.))
                            .label(kind)
                            .tooltip("Click to change how the value is sent")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(row) = this.fields.get_mut(index) {
                                    row.kind = next;
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(120.)).child(Input::new(&field.target)))
                    .child(div().flex_1().child(Input::new(&field.value)))
                    .child(Button::new(("secret", index)).ghost().xsmall().label(if field.secret { "secret" } else { "plain" }).on_click(
                        cx.listener(move |this, _, window, cx| {
                            if let Some(row) = this.fields.get_mut(index) {
                                row.secret = !row.secret;
                                let secret = row.secret;
                                row.value.update(cx, |input, cx| input.set_masked(secret, window, cx));
                            }
                            cx.notify();
                        }),
                    ))
                    .child(Button::new(("drop", index)).ghost().xsmall().icon(IconName::Close).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if index < this.fields.len() {
                                this.fields.remove(index);
                            }
                            cx.notify();
                        },
                    )))
            })
            .collect();
        let default = self.default;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Input::new(&self.name))
            .child(div().flex().gap_2().child(div().flex_1().child(Input::new(&self.environment))).child(div().flex().items_center().gap_2().child(muted("default", cx)).child(Switch::new("profile-default").checked(default).on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.default = *checked;
                cx.notify();
            })))))
            .child(Input::new(&self.description))
            .child(muted("Fields: how each value is attached to requests (bearer token, header, cookie, query parameter, basic auth, or a ${cred:name} variable).", cx))
            .children(rows)
            .child(div().child(Button::new("add-field").ghost().xsmall().icon(IconName::Plus).label("Add field").on_click(cx.listener(|this, _, window, cx| this.push_field(None, window, cx)))))
            .child(muted("Login recipe (optional JSON, refreshes the values by calling a login endpoint)", cx))
            .child(div().h(px(140.)).child(Editor::new(&self.recipe).h(px(140.))))
    }
}

impl CredentialsPage {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this: &mut Self, store, cx| {
            if store.read(cx).scope != this.scope {
                this.refresh(cx);
            }
        })
        .detach();
        let mut page =
            Self { store, scope: None, profiles: Load::Loading, hint: String::new(), keystore: Value::Null, proxies: Vec::new() };
        page.refresh(cx);
        page
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.scope = store.scope.clone();
        let api = store.api.clone();
        let workspace = self.scope.clone();
        cx.spawn(async move |this, cx| {
            let keystore = api.call("jackketch.v1.CredentialService/GetKeystore", json!({})).await.unwrap_or(Value::Null);
            let (profiles, proxies) = match &workspace {
                Some(ws) => (
                    Some(api.call("jackketch.v1.CredentialService/List", json!({"workspaceId": ws})).await),
                    api.call("jackketch.v1.CredentialService/ListProxies", json!({"workspaceId": ws}))
                        .await
                        .ok()
                        .and_then(|v| v["proxies"].as_array().cloned())
                        .unwrap_or_default(),
                ),
                None => (None, Vec::new()),
            };
            let _ = this.update(cx, |this, cx| {
                this.keystore = keystore;
                this.proxies = proxies;
                this.profiles = match profiles {
                    None => Load::Ready(Vec::new()),
                    Some(Ok(value)) => {
                        this.hint = text(&value, "hint");
                        Load::Ready(value["profiles"].as_array().cloned().unwrap_or_default())
                    }
                    Some(Err(err)) => Load::Failed(err.message().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn call(&self, method: &'static str, body: Value, done: impl Into<SharedString>, cx: &mut Context<Self>) {
        let api = self.store.read(cx).api.clone();
        let store = self.store.clone();
        let done = done.into();
        cx.spawn(async move |this, cx| {
            let result = api.call(method, body).await;
            store.update(cx, |_, cx| match &result {
                Ok(_) => cx.emit(StoreEvent::Done(done)),
                Err(err) => cx.emit(StoreEvent::Failed(err.message().into())),
            });
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        })
        .detach();
    }

    fn edit(&self, profile: Option<Value>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.scope.clone() else { return };
        let form = cx.new(|cx| ProfileForm::new(profile.as_ref(), window, cx));
        let page = cx.entity();
        let title = if profile.is_some() { "Edit credential profile" } else { "New credential profile" };
        window.open_dialog(cx, move |dialog, _, _| {
            let (form, page, workspace) = (form.clone(), page.clone(), workspace.clone());
            let save_form = form.clone();
            dialog.title(title).w(px(760.)).child(form).footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("profile-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("profile-save").primary().label("Save").on_click(move |_, window, cx| {
                        match save_form.read(cx).body(&workspace, cx) {
                            Err(err) => window.push_notification(gpui_component::notification::Notification::warning(err), cx),
                            Ok(body) => {
                                page.update(cx, |page, cx| {
                                    page.call("jackketch.v1.CredentialService/Upsert", body, "Credential profile saved", cx)
                                });
                                window.close_dialog(cx);
                            }
                        }
                    })),
            )
        });
    }

    fn reveal(&self, id: String, field: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.scope.clone() else { return };
        let api = self.store.read(cx).api.clone();
        window
            .spawn(cx, async move |cx| {
                let result =
                    api.call("jackketch.v1.CredentialService/Reveal", json!({"workspaceId": workspace, "id": id, "field": field})).await;
                let _ =
                    cx.update(|window, cx| match result {
                        Err(err) => window.push_notification(gpui_component::notification::Notification::error(err.message()), cx),
                        Ok(value) => {
                            let secret = text(&value, "value");
                            window.open_dialog(cx, move |dialog, _, _| {
                                let copy = secret.clone();
                                dialog
                                    .title(format!("Value of {field}"))
                                    .w(px(560.))
                                    .child(div().p_2().rounded(px(6.)).font_family(crate::theme::MONO_FONT).text_sm().child(secret.clone()))
                                    .footer(
                                        div()
                                            .flex()
                                            .justify_end()
                                            .gap_2()
                                            .child(Button::new("reveal-copy").label("Copy").on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                                            }))
                                            .child(
                                                Button::new("reveal-close")
                                                    .primary()
                                                    .label("Close")
                                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                                            ),
                                    )
                            });
                        }
                    });
            })
            .detach();
    }

    fn render_profile(&self, index: usize, profile: &Value, cx: &mut Context<Self>) -> impl IntoElement {
        let id = text(profile, "id");
        let name = text(profile, "name");
        let status = text(profile, "status");
        let status_tag = match status.as_str() {
            "ok" | "valid" | "active" => Tag::success(),
            "expired" | "error" | "unreadable" => Tag::danger(),
            "expiring" => Tag::warning(),
            _ => Tag::secondary(),
        };
        let fields: Vec<_> = profile["fields"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(field_index, field)| {
                let field_name = text(&field, "name");
                let secret = field["secret"] == Value::Bool(true);
                let shown = if secret {
                    if field["has_value"] == Value::Bool(true) { "••••••".to_owned() } else { "(empty)".to_owned() }
                } else {
                    text(&field, "value")
                };
                let target = text(&field, "target");
                let (rid, rfield) = (id.clone(), field_name.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(div().w(px(100.)).flex_shrink_0().truncate().child(field_name))
                    .child(div().flex_shrink_0().child(Tag::secondary().outline().child(text(&field, "kind"))))
                    .child(div().w(px(90.)).flex_shrink_0().truncate().text_color(cx.theme().muted_foreground).child(target))
                    .child(div().flex_1().min_w(px(60.)).truncate().font_family(crate::theme::MONO_FONT).child(shown))
                    .children((secret && field["has_value"] == Value::Bool(true)).then(|| {
                        Button::new(("reveal", index * 100 + field_index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Eye)
                            .tooltip("Reveal (audited)")
                            .on_click(cx.listener(move |this, _, window, cx| this.reveal(rid.clone(), rfield.clone(), window, cx)))
                    }))
            })
            .collect();
        let edit_profile = profile.clone();
        let (delete_id, delete_name, jar_id) = (id.clone(), name.clone(), id.clone());
        let workspace = self.scope.clone().unwrap_or_default();
        let jar_workspace = workspace.clone();
        let cookies = profile["cookies"].as_array().map_or(0, Vec::len);
        let expires = profile["expires_at"].as_i64().unwrap_or(0);
        let mut facts = Vec::new();
        if expires > 0 {
            facts.push(format!("expires {}", super::common::clock(expires)));
        }
        if cookies > 0 {
            facts.push(format!("{cookies} captured cookie(s)"));
        }
        if !profile["recipe"].is_null() {
            facts.push("login recipe".into());
        }
        let last_used = profile["last_used_at"].as_i64().unwrap_or(0);
        if last_used > 0 {
            facts.push(format!("used {}", ago(last_used)));
        }
        card(cx)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(name.clone()))
                    .children((profile["default"] == Value::Bool(true)).then(|| Tag::info().outline().child("default")))
                    .children(
                        (!text(profile, "environment").is_empty()).then(|| Tag::secondary().outline().child(text(profile, "environment"))),
                    )
                    .child(status_tag.outline().child(if status.is_empty() { "unknown".to_owned() } else { status }))
                    .child(div().flex_1())
                    .children((cookies > 0).then(|| {
                        Button::new(("jar", index)).ghost().xsmall().label("Clear cookies").on_click(cx.listener(move |this, _, _, cx| {
                            this.call(
                                "jackketch.v1.CredentialService/ClearJar",
                                json!({"workspaceId": jar_workspace, "id": jar_id}),
                                "Cookies cleared",
                                cx,
                            );
                        }))
                    }))
                    .child(
                        Button::new(("edit", index))
                            .ghost()
                            .xsmall()
                            .label("Edit")
                            .on_click(cx.listener(move |this, _, window, cx| this.edit(Some(edit_profile.clone()), window, cx))),
                    )
                    .child(Button::new(("delete", index)).ghost().xsmall().icon(IconName::Delete).on_click(cx.listener(
                        move |_, _, window, cx| {
                            let page = cx.entity();
                            let (id, workspace) = (delete_id.clone(), workspace.clone());
                            confirm(
                                window,
                                cx,
                                format!("Delete {delete_name}?"),
                                "The stored values are erased; agents can no longer use this profile.",
                                "Delete",
                                true,
                                move |_, cx| {
                                    let body = json!({"workspaceId": workspace, "id": id});
                                    page.update(cx, |page, cx| {
                                        page.call("jackketch.v1.CredentialService/Delete", body, "Credential profile deleted", cx)
                                    });
                                },
                            );
                        },
                    ))),
            )
            .children((!text(profile, "description").is_empty()).then(|| muted(text(profile, "description"), cx)))
            .children(fields)
            .children((!facts.is_empty()).then(|| muted(facts.join(" · "), cx)))
            .children(
                (!text(profile, "last_error").is_empty())
                    .then(|| div().text_sm().text_color(cx.theme().danger).child(text(profile, "last_error"))),
            )
    }

    fn render_keystore(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ks = &self.keystore;
        let backend = text(ks, "backend");
        let buttons = ["auto", "keychain", "file"].into_iter().map(|choice| {
            let button = Button::new(choice).xsmall().label(choice).on_click(cx.listener(move |this, _, _, cx| {
                this.call(
                    "jackketch.v1.CredentialService/SetKeystore",
                    json!({"backend": choice}),
                    format!("Key storage set to {choice}"),
                    cx,
                );
            }));
            if backend == choice { button.primary() } else { button.ghost() }
        });
        let detail = if ks.is_null() {
            "key storage status unavailable".to_owned()
        } else {
            let keychain = if ks["keychainAvailable"] == Value::Bool(true) {
                format!("keychain available ({})", text(ks, "keychainTool"))
            } else {
                format!(
                    "no keychain{}",
                    if text(ks, "keychainError").is_empty() { String::new() } else { format!(": {}", text(ks, "keychainError")) }
                )
            };
            format!("active: {} · {keychain} · key file {}", text(ks, "active"), text(ks, "keyPath"))
        };
        card(cx)
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().items_center().gap_2().child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Encryption key")).child(div().flex_1()).children(buttons).child(
                Button::new("reset-key").ghost().xsmall().label("Reset key…").on_click(cx.listener(|_, _, window, cx| {
                    let page = cx.entity();
                    confirm(window, cx, "Reset the credentials key?", "A new key is created and every stored secret in every project becomes unreadable; you will have to enter the values again.", "Reset", true, move |_, cx| {
                        page.update(cx, |page, cx| page.call("jackketch.v1.CredentialService/ResetKey", json!({"confirm": "reset"}), "Key reset; re-enter the secrets", cx));
                    });
                })),
            ))
            .child(muted(detail, cx))
    }
}

impl Render for CredentialsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles: Vec<Value> = match &self.profiles {
            Load::Ready(list) => list.clone(),
            _ => Vec::new(),
        };
        let note = match (&self.scope, &self.profiles) {
            (None, _) => "pick a project in the sidebar".to_owned(),
            (_, Load::Loading) => "loading…".to_owned(),
            (_, Load::Failed(err)) => err.to_string(),
            (_, Load::Ready(list)) => format!("{} profile(s); values are never shown to agents", list.len()),
        };
        let cards: Vec<_> = profiles.iter().enumerate().map(|(index, p)| self.render_profile(index, p, cx).into_any_element()).collect();
        let workspace = self.scope.clone().unwrap_or_default();
        let proxies: Vec<_> = self
            .proxies
            .iter()
            .enumerate()
            .map(|(index, proxy)| {
                let (id, ws) = (text(proxy, "id"), workspace.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().truncate().child(format!(
                        "{} → {} ({})",
                        text(proxy, "url"),
                        text(proxy, "upstream"),
                        text(proxy, "profile")
                    )))
                    .child(muted(format!("{} requests", proxy["requests"].as_u64().unwrap_or(0)), cx))
                    .child(Button::new(("proxy-stop", index)).ghost().xsmall().label("Stop").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.call(
                                "jackketch.v1.CredentialService/StopProxy",
                                json!({"workspaceId": ws, "id": id}),
                                "Proxy stopped",
                                cx,
                            );
                        },
                    )))
            })
            .collect();
        let empty = self.scope.is_some() && matches!(self.profiles, Load::Ready(_)) && profiles.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                header("Credentials", note, cx)
                    .children(self.scope.is_some().then(|| {
                        Button::new("profile-new")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .label("New profile")
                            .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx)))
                    }))
                    .child(refresh_button("credentials-refresh").on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))),
            )
            .child(
                div()
                    .id("credentials-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.render_keystore(cx))
                    .children((!proxies.is_empty()).then(|| {
                        card(cx)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Running credential proxies"))
                            .children(proxies)
                    }))
                    .children(cards)
                    .children(empty.then(|| {
                        muted(if self.hint.is_empty() { "No credential profiles yet.".to_owned() } else { self.hint.clone() }, cx)
                    })),
            )
    }
}
