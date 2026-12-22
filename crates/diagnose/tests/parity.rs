use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jk_diagnose::*;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("jk-diagnose-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("mkdir");
        Self(path)
    }

    fn touch(&self, files: &[&str]) {
        for file in files {
            self.write(file, "x");
        }
    }

    fn write(&self, file: &str, contents: &str) {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    fn path(&self) -> String {
        self.0.display().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn err_lines(text: &str) -> Vec<ErrLine> {
    text.strip_prefix('\n')
        .unwrap_or(text)
        .split('\n')
        .enumerate()
        .map(|(i, line)| ErrLine { id: i as u64, stream: "stderr".into(), text: line.into(), ..ErrLine::default() })
        .collect()
}

fn scan(root: &Path, text: &str) -> Vec<jk_proto::api::ErrorGroup> {
    extract_errors(&ErrorScan { lines: err_lines(text), root: root.into(), workdir: root.into(), ..ErrorScan::default() })
}

#[test]
fn test_summaries_match_go() {
    let cases = [
        ("\n  ● math › adds\nTests:       1 failed, 4 passed, 5 total\n", "jest", 4, 1, 5, "math › adds"),
        ("\n Test Files  1 failed | 2 passed (3)\n      Tests  2 failed | 10 passed (12)\n", "vitest", 10, 2, 12, ""),
        (
            "\nFAILED tests/test_a.py::test_x - assert 1 == 2\n======== 1 failed, 7 passed, 2 skipped in 0.41s ========\n",
            "pytest",
            7,
            1,
            10,
            "tests/test_a.py::test_x",
        ),
        (
            "\n=== RUN   TestA\n--- PASS: TestA (0.00s)\n=== RUN   TestB\n--- FAIL: TestB (0.00s)\nFAIL\nFAIL\texample.com/pkg\t0.01s\n",
            "go",
            1,
            1,
            2,
            "TestB",
        ),
        ("\ntest result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n", "cargo", 3, 1, 4, ""),
        ("\nFailed!  - Failed:     1, Passed:     9, Skipped:     0, Total:    10, Duration: 1 s\n", "dotnet", 9, 1, 10, ""),
        ("\n12 examples, 2 failures, 1 pending\n", "rspec", 9, 2, 12, ""),
        ("\n  8 passing (20ms)\n  1 pending\n  2 failing\n", "mocha", 8, 2, 11, ""),
    ];
    for (text, framework, passed, failed, total, failure) in cases {
        let summary = summarize_tests(&err_lines(text)).unwrap_or_else(|| panic!("{framework}: no summary"));
        assert_eq!(
            (summary.framework.as_str(), summary.passed, summary.failed, summary.total),
            (framework, passed, failed, total),
            "{framework}"
        );
        if !failure.is_empty() {
            assert_eq!(summary.failures.first().map(String::as_str), Some(failure), "{framework}");
        }
    }
    assert!(summarize_tests(&err_lines("server listening on :8080\nGET / 200")).is_none());
}

#[test]
fn typescript_compile_errors_group() {
    let dir = Dir::new("tsc");
    dir.touch(&["src/app.ts"]);
    let groups = scan(
        &dir.0,
        "\nsrc/app.ts(12,5): error TS2322: Type 'string' is not assignable to type 'number'.\nsrc/app.ts(12,5): error TS2322: Type 'string' is not assignable to type 'number'.\nsrc/app.ts(30,1): error TS2304: Cannot find name 'foo'.\nFound 3 errors.",
    );
    assert_eq!(groups.len(), 2, "{groups:#?}");
    let loc = &groups[0].locations[0];
    assert_eq!(
        (groups[0].kind.as_str(), groups[0].count, loc.file.as_str(), loc.line, loc.column, loc.in_project),
        (KIND_COMPILE, 2, "src/app.ts", 12, 5, true)
    );
    assert!(groups[0].message.starts_with("TS2322:"));
}

#[test]
fn go_build_and_panic() {
    let dir = Dir::new("go");
    dir.touch(&["internal/api/handler.go", "main.go"]);
    let root = dir.path();
    let text = format!(
        "\n# example.com/app/internal/api\ninternal/api/handler.go:41:9: undefined: userStore\npanic: runtime error: invalid memory address or nil pointer dereference\n[signal SIGSEGV: segmentation violation code=0x1 addr=0x0 pc=0x4a2b1c]\ngoroutine 1 [running]:\nmain.run(0x0)\n\t{root}/main.go:22 +0x1c\nmain.main()\n\t{root}/main.go:10 +0x25\nexit status 2"
    );
    let groups = scan(&dir.0, &text);
    assert_eq!(groups.len(), 2, "{groups:#?}");
    assert_eq!(
        (groups[0].kind.as_str(), groups[0].message.as_str(), groups[0].locations[0].file.as_str()),
        (KIND_COMPILE, "undefined: userStore", "internal/api/handler.go")
    );
    assert_eq!((groups[1].kind.as_str(), groups[1].locations[0].file.as_str(), groups[1].locations[0].line), (KIND_PANIC, "main.go", 22));
}

#[test]
fn python_traceback() {
    let dir = Dir::new("py");
    dir.touch(&["app/views.py"]);
    let root = dir.path();
    let text = format!(
        "\nTraceback (most recent call last):\n  File \"/usr/lib/python3.12/site-packages/flask/app.py\", line 880, in full_dispatch_request\n    rv = self.dispatch_request()\n  File \"{root}/app/views.py\", line 14, in index\n    return items[3]\nIndexError: list index out of range"
    );
    let groups = scan(&dir.0, &text);
    assert_eq!(groups.len(), 1, "{groups:#?}");
    assert_eq!((groups[0].kind.as_str(), groups[0].message.as_str()), (KIND_EXCEPTION, "IndexError: list index out of range"));
    let loc = &groups[0].locations[0];
    assert_eq!((loc.file.as_str(), loc.line, loc.in_project), ("app/views.py", 14, true));
}

#[test]
fn node_exceptions_group_repeats() {
    let dir = Dir::new("node");
    dir.touch(&["src/routes/users.js"]);
    let root = dir.path();
    let trace = format!(
        "TypeError: Cannot read properties of undefined (reading 'id')\n    at getUser ({root}/src/routes/users.js:18:24)\n    at Layer.handle [as handle_request] ({root}/node_modules/express/lib/router/layer.js:95:5)\n    at next ({root}/node_modules/express/lib/router/route.js:149:13)"
    );
    let groups = scan(&dir.0, &format!("{trace}\nGET /users/1 500 3ms\n{trace}"));
    assert_eq!(groups.len(), 1, "{groups:#?}");
    assert_eq!(groups[0].count, 2);
    let first = &groups[0].locations[0];
    assert_eq!((first.file.as_str(), first.line, first.in_project), ("src/routes/users.js", 18, true));
    assert!(!groups[0].locations.last().expect("locations").in_project);
}

#[test]
fn test_failures_are_located() {
    let dir = Dir::new("tests");
    dir.touch(&["tests/test_math.py", "pkg/calc_test.go"]);
    let groups = scan(
        &dir.0,
        "\nFAILED tests/test_math.py::test_add - assert 3 == 4\n--- FAIL: TestDivide (0.00s)\n    calc_test.go:17: got 2, want 3",
    );
    assert_eq!(groups.iter().filter(|g| g.kind == KIND_TEST).count(), 2, "{groups:#?}");
    assert_eq!((groups[0].locations[0].file.as_str(), groups[0].locations[0].in_project), ("tests/test_math.py", true));
}

#[test]
fn eslint_and_log_errors() {
    let dir = Dir::new("eslint");
    dir.touch(&["src/a.ts"]);
    let root = dir.path();
    let text = format!(
        "\n{root}/src/a.ts\n  3:7  error  'x' is assigned a value but never used  @typescript-eslint/no-unused-vars\n  9:1  error  Unexpected console statement            no-console\nINFO server listening on :8080\nlevel=error msg=\"db connect failed\" err=\"dial tcp 127.0.0.1:5432: connect: connection refused\"\ncompiled successfully with 0 errors"
    );
    let groups = scan(&dir.0, &text);
    let lint: Vec<_> = groups.iter().filter(|g| g.kind == KIND_LINT).collect();
    assert_eq!(lint.len(), 2, "{groups:#?}");
    assert!(lint.iter().all(|g| g.locations[0].file == "src/a.ts"));
    assert_eq!(groups.iter().filter(|g| g.kind == KIND_LOG).count(), 1, "{groups:#?}");
}

#[test]
fn baseline_marks_new_groups() {
    let dir = Dir::new("baseline");
    let old = vec![ErrLine { id: 1, text: "ERROR: cache miss storm".into(), ..ErrLine::default() }];
    let base = fingerprints(&ErrorScan { lines: old, root: dir.0.clone(), ..ErrorScan::default() });
    let current = vec![
        ErrLine { id: 5, text: "ERROR: cache miss storm".into(), ..ErrLine::default() },
        ErrLine { id: 6, text: "ERROR: payment declined".into(), ..ErrLine::default() },
    ];
    let groups = extract_errors(&ErrorScan { lines: current, root: dir.0.clone(), baseline: Some(base), ..ErrorScan::default() });
    assert_eq!(groups.len(), 2);
    assert!(!groups[0].new && groups[1].new);
}

#[test]
fn clean_output_has_no_errors() {
    let dir = Dir::new("clean");
    let groups = scan(
        &dir.0,
        "\n  VITE v5.4.0  ready in 312 ms\n  ➜  Local:   http://localhost:5173/\ninfo: 0 errors, 0 warnings\nGET /health 200 1ms",
    );
    assert!(groups.is_empty(), "{groups:#?}");
}

#[test]
fn browser_errors() {
    let dir = Dir::new("browser");
    dir.touch(&["src/components/List.tsx"]);
    let groups = scan(
        &dir.0,
        "\n[browser] error: TypeError: Cannot read properties of undefined (reading 'map') (at src/components/List.tsx:14:22) page=/items\n    at List (src/components/List.tsx:14:22)\n    at renderWithHooks (node_modules/.vite/deps/react-dom.js:11548:26)\n[browser] error: GET /api/items -> 500 Internal Server Error page=/items",
    );
    assert_eq!(groups.len(), 2, "{groups:#?}");
    assert!(groups.iter().all(|g| g.kind == KIND_BROWSER));
    let loc = &groups[0].locations[0];
    assert_eq!((loc.file.as_str(), loc.line, loc.in_project), ("src/components/List.tsx", 14, true));
    assert!(groups[0].message.starts_with("TypeError: Cannot read"));
}

fn failing_input<'a>(dir: &Dir, env: &[&str], lines: &[&str]) -> Input<'a> {
    Input {
        process_id: "p1".into(),
        status: "exited".into(),
        exit_code: Some(1),
        workdir: dir.path(),
        project_dir: dir.path(),
        env: env.iter().map(|e| (*e).to_owned()).collect(),
        lines: lines.iter().map(|text| Line { stream: "stderr".into(), text: (*text).to_owned() }).collect(),
        ..Input::default()
    }
}

#[test]
fn categories_match_go() {
    let cases: [(&str, &[&str], &str, &str); 16] = [
        ("port", &["Error: listen EADDRINUSE: address already in use :::3000"], CAT_PORT_IN_USE, ACTOR_AGENT),
        ("postgres", &["Error: connect ECONNREFUSED 127.0.0.1:5432"], CAT_SERVICE_DOWN, ACTOR_AGENT_APPROVAL),
        ("remote", &["dial tcp 10.0.4.7:6379: connect: connection refused"], CAT_SERVICE_DOWN, ACTOR_USER),
        (
            "pymodule",
            &[
                "Traceback (most recent call last):",
                "  File \"app.py\", line 1, in <module>",
                "ModuleNotFoundError: No module named 'yaml'",
            ],
            CAT_MISSING_DEP,
            ACTOR_AGENT_APPROVAL,
        ),
        (
            "gosum",
            &["main.go:4:2: missing go.sum entry for module providing package github.com/x/y (imported by app)"],
            CAT_MISSING_DEP,
            ACTOR_AGENT_APPROVAL,
        ),
        ("creds", &["error: password authentication failed for user \"app\""], CAT_INVALID_CREDS, ACTOR_USER),
        ("migration", &["error: relation \"users\" does not exist"], CAT_MIGRATION, ACTOR_AGENT_APPROVAL),
        ("tool", &["sh: 1: vite: not found"], CAT_MISSING_DEP, ACTOR_AGENT_APPROVAL),
        ("unknowntool", &["exec: \"protoc\": executable file not found in $PATH"], CAT_MISSING_TOOL, ACTOR_AGENT_APPROVAL),
        (
            "engine",
            &["error app@1.0.0: The engine \"node\" is incompatible with this module. Expected version \">=20\". Got \"18.19.0\""],
            CAT_TOOLCHAIN,
            ACTOR_AGENT_APPROVAL,
        ),
        ("privileged", &["Error: listen EACCES: permission denied 0.0.0.0:80"], CAT_PERMISSION, ACTOR_AGENT),
        ("code", &["src/index.ts(12,5): error TS2304: Cannot find name 'foo'."], CAT_CODE_ERROR, ACTOR_AGENT),
        ("gocompile", &["./main.go:10:2: undefined: handler"], CAT_CODE_ERROR, ACTOR_AGENT),
        ("oom", &["FATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory"], CAT_OUT_OF_MEMORY, ACTOR_AGENT),
        (
            "pydantic",
            &[
                "pydantic_core._pydantic_core.ValidationError: 1 validation error for Settings",
                "database_url",
                "  Field required [type=missing, input_value={}, input_type=dict]",
            ],
            CAT_MISSING_ENV,
            ACTOR_USER,
        ),
        ("localimport", &["Error: Cannot find module './routes/users'"], CAT_CODE_ERROR, ACTOR_AGENT),
    ];
    for (name, lines, category, actor) in cases {
        let dir = Dir::new(name);
        if name == "tool" {
            dir.write("package.json", r#"{"devDependencies":{"vite":"^5"}}"#);
        }
        let diagnosis = analyze(&failing_input(&dir, &[], lines));
        assert_eq!((diagnosis.category.as_str(), diagnosis.actor.as_str()), (category, actor), "{name}: {:#?}", diagnosis.issues);
        assert!(!diagnosis.guidance.is_empty() && !diagnosis.summary.is_empty(), "{name}");
    }
}

#[test]
fn container_hint_uses_env_credentials() {
    let dir = Dir::new("container");
    let diagnosis = analyze(&failing_input(
        &dir,
        &["DATABASE_URL=postgres://shop:s3cret@localhost:5432/shopdb"],
        &["Error: connect ECONNREFUSED 127.0.0.1:5432"],
    ));
    let service = diagnosis.service.as_ref().expect("service");
    assert_eq!((service.name.as_str(), service.port), ("postgres", 5432));
    for want in ["POSTGRES_USER=shop", "POSTGRES_PASSWORD=s3cret", "POSTGRES_DB=shopdb", "-p 5432:5432", "postgres:16"] {
        assert!(service.run_hint.contains(want), "{} missing {want}", service.run_hint);
    }
    assert!(diagnosis.issues[0].fixes.iter().any(|f| f.kind == "container" && f.needs_approval));
}

#[test]
fn project_app_preferred_over_container() {
    let dir = Dir::new("projectapp");
    let mut input = failing_input(&dir, &[], &["Error: Redis connection to localhost:6379 failed - connect ECONNREFUSED 127.0.0.1:6379"]);
    input.service_apps = BTreeMap::from([("redis".to_owned(), "cache".to_owned())]);
    let diagnosis = analyze(&input);
    assert_eq!(diagnosis.actor, ACTOR_AGENT);
    assert_eq!(diagnosis.service.expect("service").project_app, "cache");
}

#[test]
fn port_owner_is_named() {
    let dir = Dir::new("owner");
    let owner = |port: u16| if port == 8080 { "process proc_1 (app api)".to_owned() } else { String::new() };
    let mut input = failing_input(&dir, &[], &["Error: listen EADDRINUSE: address already in use 127.0.0.1:8080"]);
    input.port_owner = Some(&owner);
    assert!(analyze(&input).summary.contains("proc_1"));
}

#[test]
fn example_gaps_when_unknown() {
    let dir = Dir::new("example");
    dir.write(".env.example", "STRIPE_KEY=sk_test_x # from the Stripe dashboard\nPORT=3000\n");
    let diagnosis = analyze(&failing_input(&dir, &["PORT=3000"], &["something odd happened"]));
    assert_eq!(diagnosis.category, CAT_MISSING_ENV);
    assert_eq!(diagnosis.missing_env.len(), 1);
    assert_eq!(
        (diagnosis.missing_env[0].key.as_str(), diagnosis.missing_env[0].hint.as_str()),
        ("STRIPE_KEY", "from the Stripe dashboard")
    );
}

#[test]
fn healthy_process_has_no_issue() {
    let input = Input {
        process_id: "p".into(),
        status: "running".into(),
        lines: vec![Line { stream: "stdout".into(), text: "listening on :3000".into() }],
        ..Input::default()
    };
    let diagnosis = analyze(&input);
    assert!(!diagnosis.failing);
    assert_eq!(diagnosis.category, CAT_NONE);
}

#[test]
fn ansi_is_stripped_before_matching() {
    let dir = Dir::new("ansi");
    let diagnosis = analyze(&failing_input(&dir, &[], &["\x1b[31mError: listen EADDRINUSE: address already in use :::4000\x1b[0m"]));
    assert_eq!(diagnosis.category, CAT_PORT_IN_USE);
    assert!(diagnosis.summary.contains("4000"));
}
