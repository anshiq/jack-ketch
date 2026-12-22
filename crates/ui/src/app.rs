use gpui::{
    AnyView, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::notification::Notification;
use gpui_component::{ActiveTheme, IconName, WindowExt};

use crate::login::{Login, Relogin};
use crate::pages::activity::ActivityPage;
use crate::pages::apps::AppsPage;
use crate::pages::audit::AuditPage;
use crate::pages::config::ConfigPage;
use crate::pages::credentials::CredentialsPage;
use crate::pages::integrations::IntegrationsPage;
use crate::pages::logs::LogsPage;
use crate::pages::overview::Overview;
use crate::pages::ports::PortsPage;
use crate::pages::process::ProcessPage;
use crate::pages::processes::ProcessesPage;
use crate::pages::projects::ProjectsPage;
use crate::pages::sessions::SessionsPage;
use crate::pages::settings::SettingsPage;
use crate::pages::{Navigate, Route};
use crate::store::{Link, Store, StoreEvent};

gpui::actions!(jack_ketch, [OpenPalette]);

pub struct PaletteItem {
    pub label: SharedString,
    pub detail: SharedString,
    pub route: Route,
}

pub const PAGES: [(&str, Route); 13] = [
    ("Overview", Route::Overview),
    ("Processes", Route::Processes),
    ("Logs", Route::Logs),
    ("Apps", Route::Apps),
    ("Activity", Route::Activity),
    ("Sessions", Route::Sessions),
    ("Ports", Route::Ports),
    ("Audit", Route::Audit),
    ("Config", Route::Config),
    ("Credentials", Route::Credentials),
    ("Projects", Route::Projects),
    ("Integrations", Route::Integrations),
    ("Settings", Route::Settings),
];

pub fn palette_items(store: &Store, query: &str) -> Vec<PaletteItem> {
    let query = query.trim().to_lowercase();
    let mut items: Vec<PaletteItem> =
        PAGES.iter().map(|(name, route)| PaletteItem { label: (*name).into(), detail: "page".into(), route: route.clone() }).collect();
    for process in store.scoped() {
        items.push(PaletteItem {
            label: process.display_name().to_owned().into(),
            detail: format!("{} · {}", process.status.label(), process.id).into(),
            route: Route::Process(process.id.clone()),
        });
    }
    items.retain(|item| query.split_whitespace().all(|word| format!("{} {}", item.label, item.detail).to_lowercase().contains(word)));
    items.truncate(12);
    items
}

pub struct App {
    store: Entity<Store>,
    route: Route,
    overview: Entity<Overview>,
    processes: Entity<ProcessesPage>,
    logs: Entity<LogsPage>,
    apps: Entity<AppsPage>,
    activity: Entity<ActivityPage>,
    sessions: Entity<SessionsPage>,
    audit: Entity<AuditPage>,
    ports: Entity<PortsPage>,
    config: Entity<ConfigPage>,
    projects: Entity<ProjectsPage>,
    settings: Entity<SettingsPage>,
    credentials: Entity<CredentialsPage>,
    integrations: Entity<IntegrationsPage>,
    detail: Option<Entity<ProcessPage>>,
    login: Option<Entity<Login>>,
    palette: Entity<gpui_component::input::InputState>,
    focus: gpui::FocusHandle,
    _subs: Vec<Subscription>,
}

impl App {
    pub fn new(store: Entity<Store>, relogin: Option<Relogin>, route: Route, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let overview = cx.new(|cx| Overview::new(store.clone(), cx));
        let processes = cx.new(|cx| ProcessesPage::new(store.clone(), window, cx));
        let logs = cx.new(|cx| LogsPage::new(store.clone(), window, cx));
        let apps = cx.new(|cx| AppsPage::new(store.clone(), cx));
        let activity = cx.new(|cx| ActivityPage::new(store.clone(), window, cx));
        let sessions = cx.new(|cx| SessionsPage::new(store.clone(), cx));
        let audit = cx.new(|cx| AuditPage::new(store.clone(), window, cx));
        let ports = cx.new(|cx| PortsPage::new(store.clone(), cx));
        let config = cx.new(|cx| ConfigPage::new(store.clone(), window, cx));
        let projects = cx.new(|cx| ProjectsPage::new(store.clone(), cx));
        let settings = cx.new(|cx| SettingsPage::new(store.clone(), window, cx));
        let credentials = cx.new(|cx| CredentialsPage::new(store.clone(), cx));
        let integrations = cx.new(|cx| IntegrationsPage::new(store.clone(), cx));
        let login = relogin.map(|relogin| cx.new(|cx| Login::new(store.clone(), relogin, window, cx)));
        let palette = cx.new(|cx| gpui_component::input::InputState::new(window, cx).placeholder("Go to a page or a process…"));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let subs = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&overview, |this, _, Navigate(route), cx| this.go(route.clone(), cx)),
            cx.subscribe(&processes, |this, _, Navigate(route), cx| this.go(route.clone(), cx)),
            cx.subscribe(&logs, |this, _, Navigate(route), cx| this.go(route.clone(), cx)),
            cx.subscribe(&apps, |this, _, Navigate(route), cx| this.go(route.clone(), cx)),
            cx.subscribe(&activity, |this, _, Navigate(route), cx| this.go(route.clone(), cx)),
            cx.subscribe(&ports, |this, _, Navigate(route), cx| this.go(route.clone(), cx)),
            cx.subscribe_in(&palette, window, |this, input, event: &gpui_component::input::InputEvent, window, cx| {
                if let gpui_component::input::InputEvent::Change = event {
                    window.refresh();
                }
                if let gpui_component::input::InputEvent::PressEnter { .. } = event {
                    let query = input.read(cx).value().to_string();
                    if let Some(item) = palette_items(this.store.read(cx), &query).into_iter().next() {
                        window.close_dialog(cx);
                        this.go(item.route, cx);
                    }
                }
            }),
            cx.subscribe_in(&store, window, |_, _, event, window, cx| match event {
                StoreEvent::Failed(message) => window.push_notification(Notification::error(message.clone()), cx),
                StoreEvent::Done(message) => window.push_notification(Notification::success(message.clone()), cx),
            }),
        ];
        let mut app = Self {
            store,
            route: Route::Overview,
            overview,
            processes,
            logs,
            apps,
            activity,
            sessions,
            audit,
            ports,
            config,
            projects,
            settings,
            credentials,
            integrations,
            detail: None,
            login,
            palette,
            focus,
            _subs: subs,
        };
        app.go(route, cx);
        app.settle_assets(30, cx);
        app
    }

    #[cfg(test)]
    pub fn route(&self) -> &Route {
        &self.route
    }

    #[cfg(test)]
    pub(crate) fn select_detail_tab(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(detail) = &self.detail {
            detail.update(cx, |page, cx| page.select_named(name, window, cx));
        }
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.update(cx, |input, cx| input.set_value("", window, cx));
        let input = self.palette.clone();
        gpui::Focusable::focus_handle(input.read(cx), cx).focus(window, cx);
        let app = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let query = input.read(cx).value().to_string();
            let items = palette_items(app.read(cx).store.read(cx), &query);
            let theme = cx.theme();
            let rows: Vec<_> = items
                .into_iter()
                .enumerate()
                .map(|(index, item)| {
                    let app = app.clone();
                    let route = item.route.clone();
                    div()
                        .id(("palette", index))
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(index == 0, |row| row.bg(theme.secondary))
                        .hover(|s| s.bg(theme.secondary_hover))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let route = route.clone();
                            app.update(cx, |app, cx| app.go(route, cx));
                        })
                        .child(div().text_sm().child(item.label))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(item.detail))
                })
                .collect();
            dialog.w(px(560.)).child(div().flex().flex_col().gap_2().child(gpui_component::input::Input::new(&input)).children(rows))
        });
    }

    fn settle_assets(&self, ticks: usize, cx: &mut Context<Self>) {
        if !cfg!(target_family = "wasm") {
            return;
        }
        cx.spawn(async move |_, cx| {
            for _ in 0..ticks {
                cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }

    pub(crate) fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        if route != self.route
            && let Some(window) = cx.windows().first().copied()
        {
            let page = route.clone();
            let config = self.config.clone();
            let settings = self.settings.clone();
            let _ = window.update(cx, move |_, window, cx| match page {
                Route::Config => config.update(cx, |page, cx| page.reload(window, cx)),
                Route::Settings => settings.update(cx, |page, cx| page.refresh(window, cx)),
                _ => {}
            });
        }
        if let Route::Process(id) = &route
            && self.detail.as_ref().is_none_or(|d| d.read(cx).id() != id)
        {
            let page = cx.new(|cx| ProcessPage::new(self.store.clone(), id.clone(), cx));
            self._subs.push(cx.subscribe(&page, |this, _, Navigate(route), cx| this.go(route.clone(), cx)));
            self.detail = Some(page);
        }
        if route != self.route {
            match &route {
                Route::Apps => self.apps.update(cx, |page, cx| page.refresh(cx)),
                Route::Activity => self.activity.update(cx, |page, cx| page.refresh(cx)),
                Route::Sessions => self.sessions.update(cx, |page, cx| page.refresh(cx)),
                Route::Audit => self.audit.update(cx, |page, cx| page.refresh(cx)),
                Route::Ports => self.ports.update(cx, |page, cx| page.refresh(cx)),
                Route::Projects => self.projects.update(cx, |page, cx| page.refresh(cx)),
                Route::Credentials => self.credentials.update(cx, |page, cx| page.refresh(cx)),
                Route::Integrations => self.integrations.update(cx, |page, cx| page.refresh(cx)),
                _ => {}
            }
        }
        self.route = route;
        self.settle_assets(8, cx);
        cx.notify();
    }

    fn nav(&self, id: &'static str, label: &'static str, icon: IconName, target: Route, cx: &mut Context<Self>) -> impl IntoElement {
        let active = match (&self.route, &target) {
            (Route::Process(_), Route::Processes) => true,
            (current, target) => current == target,
        };
        let theme = cx.theme();
        let (bg, fg) =
            if active { (theme.secondary_active, theme.foreground) } else { (gpui::transparent_black(), theme.muted_foreground) };
        let hover = theme.secondary_hover;
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(px(6.))
            .text_sm()
            .bg(bg)
            .text_color(fg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(gpui_component::Icon::new(icon).size_4())
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.go(target.clone(), cx)))
    }

    fn scope_row(
        &self,
        index: usize,
        label: SharedString,
        path: SharedString,
        active: bool,
        target: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg) =
            if active { (theme.secondary_active, theme.foreground) } else { (gpui::transparent_black(), theme.muted_foreground) };
        let hover = theme.secondary_hover;
        let store = self.store.clone();
        div()
            .id(("scope", index))
            .px_2()
            .py_1()
            .rounded(px(6.))
            .text_sm()
            .truncate()
            .bg(bg)
            .text_color(fg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .when(!path.is_empty(), |row| {
                row.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(path.clone()).build(window, cx))
            })
            .child(label)
            .on_click(move |_, _, cx| store.update(cx, |store, cx| store.set_scope(target.clone(), cx)))
    }

    fn scopes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let current = store.scope.clone();
        let mut items: Vec<(Option<String>, SharedString, SharedString)> = vec![(None, "All projects".into(), SharedString::default())];
        for project in &store.projects {
            for workspace in &project.workspaces {
                let label = if project.workspaces.len() > 1 {
                    format!("{} · {}", project.name, workspace.path.rsplit('/').next().unwrap_or_default())
                } else {
                    project.name.clone()
                };
                items.push((Some(workspace.id.clone()), label.into(), workspace.path.clone().into()));
            }
        }
        let rows: Vec<gpui::AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(index, (id, label, path))| {
                let active = id == current;
                self.scope_row(index, label, path, active, id, cx).into_any_element()
            })
            .collect();
        div().id("scopes").flex().flex_col().gap_px().overflow_y_scroll().flex_1().children(rows)
    }

    fn link_line(&self, cx: &Context<Self>) -> impl IntoElement {
        let (text, color) = match &self.store.read(cx).link {
            Link::Online => ("connected".into(), cx.theme().success),
            Link::Connecting => ("connecting…".into(), cx.theme().warning),
            Link::Offline(reason) => (format!("offline: {reason}"), cx.theme().danger),
            Link::Unauthorized => ("token rejected".into(), cx.theme().danger),
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(color))
            .child(div().truncate().child(text))
    }
}

impl Render for App {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.store.read(cx).link == Link::Unauthorized
            && let Some(login) = &self.login
        {
            return div().size_full().child(login.clone()).into_any_element();
        }
        let page: AnyView = match &self.route {
            Route::Overview => self.overview.clone().into(),
            Route::Processes => self.processes.clone().into(),
            Route::Process(_) => match &self.detail {
                Some(detail) => detail.clone().into(),
                None => self.processes.clone().into(),
            },
            Route::Logs => self.logs.clone().into(),
            Route::Apps => self.apps.clone().into(),
            Route::Activity => self.activity.clone().into(),
            Route::Sessions => self.sessions.clone().into(),
            Route::Audit => self.audit.clone().into(),
            Route::Ports => self.ports.clone().into(),
            Route::Config => self.config.clone().into(),
            Route::Projects => self.projects.clone().into(),
            Route::Settings => self.settings.clone().into(),
            Route::Credentials => self.credentials.clone().into(),
            Route::Integrations => self.integrations.clone().into(),
        };
        let sidebar = div()
            .w(px(232.))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .child(div().px_2().pb_2().text_lg().font_weight(gpui::FontWeight::BOLD).child("jack-ketch"))
            .child(
                div()
                    .id("palette-hint")
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx)))
                    .child("Search  ⌃K or ⌃⇧P"),
            )
            .child(self.nav("nav-overview", "Overview", IconName::LayoutDashboard, Route::Overview, cx))
            .child(self.nav("nav-processes", "Processes", IconName::SquareTerminal, Route::Processes, cx))
            .child(self.nav("nav-logs", "Logs", IconName::FileText, Route::Logs, cx))
            .child(self.nav("nav-apps", "Apps", IconName::Frame, Route::Apps, cx))
            .child(self.nav("nav-activity", "Activity", IconName::Bell, Route::Activity, cx))
            .child(self.nav("nav-sessions", "Sessions", IconName::Bot, Route::Sessions, cx))
            .child(self.nav("nav-ports", "Ports", IconName::Network, Route::Ports, cx))
            .child(self.nav("nav-audit", "Audit", IconName::BookOpen, Route::Audit, cx))
            .child(self.nav("nav-config", "Config", IconName::FileText, Route::Config, cx))
            .child(self.nav("nav-credentials", "Credentials", IconName::CircleUser, Route::Credentials, cx))
            .child(self.nav("nav-projects", "Projects", IconName::Folder, Route::Projects, cx))
            .child(self.nav("nav-integrations", "Integrations", IconName::Bot, Route::Integrations, cx))
            .child(self.nav("nav-settings", "Settings", IconName::Settings, Route::Settings, cx))
            .child(div().pt_3().px_2().text_xs().text_color(cx.theme().muted_foreground).child("PROJECTS"))
            .child(self.scopes(cx))
            .child(self.link_line(cx));
        div()
            .size_full()
            .flex()
            .key_context("JackKetch")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &OpenPalette, window, cx| this.open_palette(window, cx)))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .font_family(crate::theme::UI_FONT)
            .child(sidebar)
            .child(div().flex_1().min_w_0().h_full().child(page))
            .into_any_element()
    }
}
