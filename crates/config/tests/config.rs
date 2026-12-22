use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jk_config::{ChangeKind, Format, Layer, detect, detect_format, normalize, parse, plan, resolve, signature, to_toml, validate};

struct Tree(PathBuf);

impl Tree {
    fn go_reference(name: &str) -> Self {
        let parent = std::env::temp_dir().join(format!("jk-config-tree-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&parent);
        let root = parent.join("sigtree");
        let write = |rel: &str, contents: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, contents).expect("write");
        };
        write(
            "web/package.json",
            "{\n  \"name\": \"web\",\n  \"scripts\": { \"dev\": \"next dev\",  \"build\": \"next build\" },\n  \"dependencies\": {\"next\": \"15\"}\n}\n",
        );
        write("web/pnpm-lock.yaml", "");
        write("api/go.mod", "module x\n");
        write("api/cmd/server/main.go", "");
        write("api/cmd/worker/main.go", "");
        write("py/requirements.txt", "fastapi\nuvicorn\n");
        write("Procfile", "web: npm start\n# c\nworker: node w.js\n");
        write("docker-compose.yml", "services:\n  db:\n    image: x\n");
        write("Makefile", "dev:\n\techo\n");
        write(".hidden/package.json", "{\"scripts\":{\"dev\":\"x\"}}");
        Self(root)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn signature_is_byte_identical_to_go() {
    let tree = Tree::go_reference("signature");
    assert_eq!(signature(&tree.0), "03e111b9592b2fee37092fc3bee4defef84f188590b8b9d4495a7226d7b01576");
    assert_eq!(signature(Path::new("/definitely/missing")), "");
}

#[test]
fn detection_matches_go() {
    let tree = Tree::go_reference("detect");
    let summary: Vec<(String, String, String, String)> =
        detect(&tree.0).into_iter().map(|app| (app.name, app.kind, app.workdir, app.command.join(" "))).collect();
    let expected = [
        ("db", "generic", ".", "docker compose up db"),
        ("py", "python", "py", "uvicorn main:app --reload"),
        ("server", "go", "api", "go run ./cmd/server"),
        ("sigtree", "generic", ".", "make dev"),
        ("web", "generic", ".", "npm start"),
        ("web-2", "nextjs", "web", "pnpm run dev"),
        ("worker", "generic", ".", "node w.js"),
        ("worker-2", "go", "api", "go run ./cmd/worker"),
    ];
    let expected: Vec<(String, String, String, String)> =
        expected.iter().map(|(a, b, c, d)| ((*a).into(), (*b).into(), (*c).into(), (*d).into())).collect();
    assert_eq!(summary, expected);
}

const TOML_CONFIG: &str = r#"version = 3

[project]
name = "shop"

[logging]
redact = ["sk_live_[A-Za-z0-9]+"]

[apps.api]
command = ["npm", "run", "dev"]
workdir = "services/api"
env = { PORT = "4000", DEBUG = true }
readiness = ["listening on"]
depends_on = ["db"]

[apps.api.restart]
policy = "on-failure"
backoff = ["1s", "500ms"]

[apps.api.ports.http]
default = 4000

[apps.api.modes.prod]
command = ["npm", "start"]
env = ["NODE_ENV=production"]

[apps.db]
command = ["docker", "compose", "up", "db"]
watch = "migrations"
"#;

#[test]
fn toml_configs_parse_with_typed_fields() {
    let config = parse(TOML_CONFIG).expect("valid");
    let api = &config.apps["api"];
    assert_eq!(api.command(), ["npm", "run", "dev"]);
    assert_eq!(api.env.as_ref().expect("env").0, ["PORT=4000", "DEBUG=true"]);
    assert_eq!(api.restart().policy(), "on-failure");
    assert_eq!(api.restart().backoff(), [Duration::from_secs(1), Duration::from_millis(500)]);
    assert_eq!(api.restart().max_restarts(), 10);
    assert_eq!(api.lifetime(), "persistent");
    assert_eq!(config.apps["db"].watch.as_ref().expect("watch").paths, ["migrations"]);
    assert_eq!(config.logging.redact.len(), 1);
}

#[test]
fn mode_resolution_layers_mode_over_app() {
    let config = parse(TOML_CONFIG).expect("valid");
    let resolved = config.apps["api"].resolve_mode(Some("prod")).expect("prod");
    assert_eq!(resolved.mode.as_deref(), Some("prod"));
    assert_eq!(resolved.app.command(), ["npm", "start"]);
    assert_eq!(resolved.env_chain.iter().map(|link| link.label.as_str()).collect::<Vec<_>>(), ["app.env", "mode:prod/env"]);
    assert_eq!(config.apps["api"].resolve_mode(None).expect("base").mode, None);
    let err = config.apps["api"].resolve_mode(Some("staging")).expect_err("unknown mode");
    assert_eq!(err, "has no mode \"staging\" (modes: prod)");
}

#[test]
fn go_era_yaml_converts_to_equivalent_toml() {
    let yaml = "version: 3\napps:\n  api:\n    command: [npm, run, dev]\n    env:\n      - PORT=4000\n    health_check:\n      http: http://localhost:4000/health\n      interval: 5\n    restart:\n      policy: always\n      backoff: [1s, 2s]\n    env_sources:\n      - file: .env\n        optional: true\n      - vars:\n          API_TOKEN: abc\n    watch:\n      paths: src\n      debounce: 200ms\n    modes:\n      prod:\n        command: [npm, start]\n";
    assert_eq!(detect_format(yaml), Format::Yaml);
    let normalized = normalize(yaml).expect("converts");
    assert_eq!(normalized.converted_from, Some(Format::Yaml));
    assert_eq!(detect_format(&normalized.toml), Format::Toml);
    let reparsed = parse(&normalized.toml).expect("converted TOML is valid");
    assert_eq!(reparsed, normalized.config);
    let api = &reparsed.apps["api"];
    assert_eq!(api.health_check().interval(), Duration::from_secs(5));
    assert_eq!(api.watch.as_ref().expect("watch").debounce(), Duration::from_millis(200));
    assert_eq!(api.env_sources()[1].vars.as_ref().expect("vars").0, ["API_TOKEN=abc"]);
    assert!(normalized.toml.contains("[apps.api.modes.prod]"), "{}", normalized.toml);
}

#[test]
fn rendering_omits_defaults() {
    let config = parse("[apps.web]\ncommand = [\"vite\"]\n").expect("valid");
    assert_eq!(to_toml(&config).trim(), "[apps.web]\ncommand = [\"vite\"]");
    assert_eq!(normalize("").expect("empty").config.apps.len(), 0);
}

fn messages(text: &str) -> Vec<String> {
    validate(text).into_iter().map(|err| err.to_string()).collect()
}

#[test]
fn unknown_fields_report_their_location() {
    let errors = validate("[apps.api]\ncommand = [\"x\"]\ncomand = [\"y\"]\n");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].line, 3);
    assert!(errors[0].message.contains("comand"), "{}", errors[0].message);
}

#[test]
fn semantic_rules_match_go_messages() {
    let text = r#"
[apps.api]
command = ["x"]
lifetime = "forever"
reload = "hot"
readiness = ["("]
depends_on = ["ghost", "web"]

[apps.api.ports.http]
default = 3000

[apps.web]
command = ["y"]
depends_on = ["api"]
watch = { paths = ["/abs"], debounce = "10ms" }

[apps.web.ports.http]
default = 3000

[apps."bad name"]
command = ["z"]
"#;
    let found = messages(text);
    let expect = [
        "apps.api.lifetime (line 2 col 7: lifetime must be persistent|session, got \"forever\")",
        "apps.api.reload (line 2 col 7: reload must be manual|restart, got \"hot\")",
        "apps.api.depends_on (line 2 col 7: depends on unknown app \"ghost\")",
        "apps.bad name (line 20 col 7: app names use letters, digits, '.', '_' or '-' and start with a letter or digit)",
        "apps.web.watch (line 12 col 7: watch path \"/abs\" must be relative to the app workdir)",
        "apps.web.watch (line 12 col 7: watch debounce must be between 50ms and 1m, got 10ms)",
        "apps.web.ports.http (line 17 col 11: duplicate port 3000 also used by \"api.http\")",
        "apps.api.depends_on (line 2 col 7: depends_on cycle: api -> web -> api)",
    ];
    for message in expect {
        assert!(found.iter().any(|line| line == message), "missing {message}\nfound: {found:#?}");
    }
    assert!(found.iter().any(|line| line.starts_with("apps.api.readiness") && line.contains("readiness pattern \"(\"")));
}

#[test]
fn extension_rules() {
    let found = messages(
        r#"
[apps.api]
command = ["x"]
default_mode = "missing"
env_sources = [{ file = ".env", vars = { A = "1" } }, { vars = ["1BAD=x"] }, { optional = true, vars = {} }]
checks = [{ name = "h", url = "health" }, { name = "h", tcp = "localhost:1", method = "GET" }]

[apps.api.modes.dev]
restart = { policy = "sometimes" }
health_check = { http = "http://x", tcp = "x:1" }
"#,
    );
    let wanted = [
        "env_sources[0]: set either file or vars, not both",
        "env_sources[1]: invalid env var name \"1BAD\"",
        "env_sources[2]: optional only applies to file sources",
        "checks: check \"h\": url must be a path (/health) or an absolute http(s) URL",
        "checks: check \"h\": tcp checks only take tcp and timeout",
        "checks: duplicate check name \"h\"",
        "default_mode \"missing\" is not one of the modes (dev)",
        "modes.dev.restart: invalid policy \"sometimes\" (want never|on-failure|always)",
        "modes.dev.health_check: set only one of http or tcp",
    ];
    for message in wanted {
        assert!(found.iter().any(|line| line.contains(message)), "missing {message}\nfound: {found:#?}");
    }
}

#[test]
fn workspace_overlay_wins_without_resetting_unrelated_fields() {
    let project = "[apps.api]\ncommand = [\"npm\", \"run\", \"dev\"]\nrestart = { policy = \"always\" }\n[apps.api.modes.prod]\ncommand = [\"npm\", \"start\"]\n";
    let overlay = "[apps.api]\nenv = { PORT = \"5000\" }\n[apps.api.modes.debug]\ncommand = [\"node\", \"--inspect\", \"x\"]\n[apps.worker]\ncommand = [\"node\", \"w.js\"]\n[runtime]\nstop_grace = \"9s\"\n";
    let resolved = resolve(Some(project), Some(overlay)).expect("resolves");
    let api = &resolved.apps["api"];
    assert_eq!(api.command(), ["npm", "run", "dev"]);
    assert_eq!(api.restart().policy(), "always");
    assert_eq!(api.env.as_ref().expect("env").0, ["PORT=5000"]);
    assert_eq!(api.mode_names(), ["debug", "prod"]);
    assert_eq!(resolved.provenance["apps.api"], Layer::Workspace);
    assert_eq!(resolved.provenance["apps.worker"], Layer::Workspace);
    assert_eq!(resolved.runtime.stop_grace(), Duration::from_secs(9));
    assert!(resolve(Some("[apps.x]\nbogus = 1\n"), None).is_err());
}

#[test]
fn plan_classifies_changes() {
    let old = parse("[apps.a]\ncommand = [\"x\"]\n[apps.b]\ncommand = [\"y\"]\n[apps.c]\ncommand = [\"z\"]\n").expect("old").apps;
    let new = parse("[apps.a]\ncommand = [\"x2\"]\n[apps.b]\ncommand = [\"y\"]\ndescription = \"doc\"\n[apps.d]\ncommand = [\"w\"]\n")
        .expect("new")
        .apps;
    let running = BTreeMap::from([("a".to_owned(), vec!["proc_1".to_owned()]), ("c".to_owned(), vec!["proc_2".to_owned()])]);
    let changes = plan(&old, &new, &running);
    let summary: Vec<_> =
        changes.iter().map(|change| (change.app.as_str(), change.kind, change.fields.clone(), change.affected.clone())).collect();
    assert_eq!(
        summary,
        [
            ("a", ChangeKind::RestartRequired, vec!["command"], vec!["proc_1".to_owned()]),
            ("b", ChangeKind::AppliedLive, vec!["description"], vec![]),
            ("c", ChangeKind::Removed, vec![], vec!["proc_2".to_owned()]),
            ("d", ChangeKind::Added, vec![], vec![]),
        ]
    );
    assert_eq!(serde_json::to_value(&changes[0]).expect("json")["kind"], "restart-required");
}

#[test]
fn port_templates_expand_in_env() {
    let expanded = jk_config::expand_port_templates(&["URL=http://localhost:${port:api}/x".into(), "PLAIN=1".into()], |name| {
        assert_eq!(name, "api");
        Ok(4100)
    })
    .expect("expands");
    assert_eq!(expanded, ["URL=http://localhost:4100/x", "PLAIN=1"]);
    assert!(jk_config::expand_port_templates(&["X=${port:a}".into()], |_| Err("exhausted".into())).is_err());
}

#[test]
fn json_schema_is_embedded() {
    let schema: serde_json::Value = serde_json::from_str(jk_config::JSON_SCHEMA).expect("schema is JSON");
    assert!(schema.get("properties").is_some());
}
