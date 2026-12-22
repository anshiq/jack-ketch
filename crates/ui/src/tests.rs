use std::cell::RefCell;
use std::rc::Rc;

use bytes::Bytes;
use futures::future::{FutureExt, LocalBoxFuture};
use futures::stream::{self, StreamExt};
use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use jk_client::{Api, ApiError, ByteStream, Transport};
use serde_json::{Value, json};

use crate::app::{App, OpenPalette, palette_items};
use crate::pages::Route;
use crate::store::{Link, Store};

#[derive(Clone, Default)]
struct Fake {
    calls: Rc<RefCell<Vec<String>>>,
}

fn process(id: &str, app: &str, status: &str) -> Value {
    json!({"processId": id, "id": id, "app": app, "command": "sh", "args": ["-c", "sleep 9"], "status": status, "workspaceId": "ws_1", "pid": 7, "ports": [8080]})
}

fn answer(method: &str) -> Value {
    match method {
        "jackketch.v1.ProjectService/ListProjects" => {
            json!({"projects": [{"id": "proj_1", "name": "demo", "workspaces": [{"id": "ws_1", "path": "/tmp/demo"}]}]})
        }
        "jackketch.v1.SystemService/Health" => json!({"version": "test", "uptimeSeconds": 5, "socketPath": "/tmp/s", "tcpAddr": ""}),
        "jackketch.v1.SessionService/ListSessions" => json!({"sessions": []}),
        "jackketch.v1.ProcessService/Diagnose" => {
            json!({"failing": true, "category": "missing_env", "actor": "user", "summary": "STRIPE_KEY is not set", "issues": []})
        }
        _ => json!({}),
    }
}

impl Transport for Fake {
    fn unary(&self, method: &'static str, _body: Vec<u8>) -> LocalBoxFuture<'static, Result<Bytes, ApiError>> {
        self.calls.borrow_mut().push(method.to_owned());
        let body = serde_json::to_vec(&answer(method)).unwrap_or_default();
        async move { Ok(Bytes::from(body)) }.boxed_local()
    }

    fn stream(&self, method: &'static str, _body: Vec<u8>) -> LocalBoxFuture<'static, Result<ByteStream, ApiError>> {
        self.calls.borrow_mut().push(method.to_owned());
        let lines = [
            json!({"kind": "hello", "streamId": "s1", "heartbeatMs": 15000}),
            json!({"sub": "processes", "kind": "snapshot", "snapshot": [process("proc_a", "web", "running"), process("proc_b", "worker", "failed")]}),
        ];
        let frames: Vec<Result<Bytes, ApiError>> = lines.iter().map(|l| Ok(Bytes::from(format!("{l}\n")))).collect();
        let stream: ByteStream = stream::iter(frames).chain(stream::pending()).boxed_local();
        async move { Ok(stream) }.boxed_local()
    }
}

fn setup(cx: &mut TestAppContext) -> (Fake, Entity<Store>, Entity<App>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.bind_keys([gpui::KeyBinding::new("ctrl-k", OpenPalette, None)]);
    });
    let fake = Fake::default();
    let api = Api::new(fake.clone());
    let store = cx.update(|cx| Store::new(api, None, cx));
    let shell = store.clone();
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let app = cx.new(|cx| App::new(shell, None, Route::Overview, window, cx));
        gpui_component::Root::new(app, window, cx)
    });
    cx.run_until_parked();
    let app = root.read_with(cx, |root, _| root.view().clone().downcast::<App>().ok()).expect("app view");
    (fake, store, app, cx)
}

#[gpui::test]
fn snapshot_fills_the_store_and_the_palette(cx: &mut TestAppContext) {
    let (_, store, _, cx) = setup(cx);
    store.read_with(cx, |store, _| {
        assert_eq!(store.link, Link::Online);
        assert_eq!(store.processes.len(), 2);
        assert_eq!(store.projects.len(), 1);
        let items = palette_items(store, "work");
        assert_eq!(items.first().map(|i| i.route.clone()), Some(Route::Process("proc_b".into())));
        assert!(palette_items(store, "sett").iter().any(|i| i.route == Route::Settings));
    });
}

#[gpui::test]
fn palette_opens_with_the_shortcut_and_enter_navigates(cx: &mut TestAppContext) {
    let (_, _, app, cx) = setup(cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    cx.simulate_input("logs");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    app.read_with(cx, |app, _| assert_eq!(app.route(), &Route::Logs));
}

#[gpui::test]
fn opening_a_process_and_its_diagnose_tab_calls_the_daemon(cx: &mut TestAppContext) {
    let (fake, _, app, cx) = setup(cx);
    app.update(cx, |app, cx| app.go(Route::Process("proc_b".into()), cx));
    cx.run_until_parked();
    app.read_with(cx, |app, _| assert_eq!(app.route(), &Route::Process("proc_b".into())));
    app.update_in(cx, |app, window, cx| app.select_detail_tab("Diagnose", window, cx));
    cx.run_until_parked();
    assert!(fake.calls.borrow().iter().any(|m| m == "jackketch.v1.ProcessService/Diagnose"), "{:?}", fake.calls.borrow());
    assert!(fake.calls.borrow().iter().any(|m| m == "jackketch.v1.LogService/TailLogs"), "{:?}", fake.calls.borrow());
}
