use jk_integrate::{
    INSTRUCTIONS, JsoncDoc, Node, ServerSpec, codex_block, instruction_block, standardize, toml_remove, toml_upsert, unified_diff,
};
use serde_json::{Value, json};

fn node() -> Node {
    Node::object(vec![("command", Node::text("jk")), ("args", Node::strings(&["serve".into()]))])
}

fn keys(path: &[&str]) -> Vec<String> {
    path.iter().map(|k| (*k).to_owned()).collect()
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(&standardize(text)).expect("valid after standardize")
}

#[test]
fn jsonc_upsert_creates_missing_parents_and_keeps_comments() {
    let mut doc = JsoncDoc::parse("{\n  // keep\n  \"a\": 1\n}\n").expect("parse");
    assert!(doc.upsert(&keys(&["projects", "/p", "mcpServers"]), "jack-ketch", &node()).expect("upsert"));
    let text = doc.text().to_owned();
    assert!(text.contains("// keep"));
    assert_eq!(parsed(&text)["projects"]["/p"]["mcpServers"]["jack-ketch"]["args"], json!(["serve"]));
    let mut again = JsoncDoc::parse(&text).expect("parse");
    assert!(!again.upsert(&keys(&["projects", "/p", "mcpServers"]), "jack-ketch", &node()).expect("noop"));
}

#[test]
fn jsonc_upsert_into_empty_and_tab_indented_objects() {
    let mut doc = JsoncDoc::parse("").expect("parse");
    doc.upsert(&keys(&["servers"]), "jack-ketch", &node()).expect("upsert");
    assert_eq!(parsed(doc.text())["servers"]["jack-ketch"]["command"], "jk");
    let mut tabs = JsoncDoc::parse("{\n\t\"servers\": {\n\t\t\"x\": {}\n\t}\n}").expect("parse");
    tabs.upsert(&keys(&["servers"]), "jack-ketch", &node()).expect("upsert");
    assert!(tabs.text().contains("\n\t\t\"jack-ketch\": {\n\t\t\t\"command\""), "{}", tabs.text());
}

#[test]
fn jsonc_remove_cleans_commas_and_empty_parents() {
    let mut doc =
        JsoncDoc::parse("{\n  \"keep\": true,\n  \"mcpServers\": {\n    \"jack-ketch\": {\"command\": \"x\"}\n  }\n}\n").expect("parse");
    assert!(doc.remove(&keys(&["mcpServers"]), "jack-ketch").expect("remove"));
    assert_eq!(serde_json::from_str::<Value>(doc.text()).expect("strict json"), json!({"keep": true}));
    let mut middle = JsoncDoc::parse("{\"s\": {\"a\": 1, \"jack-ketch\": 2, \"b\": 3}}").expect("parse");
    middle.remove(&keys(&["s"]), "jack-ketch").expect("remove");
    assert_eq!(serde_json::from_str::<Value>(middle.text()).expect("strict json"), json!({"s": {"a": 1, "b": 3}}));
    let mut last = JsoncDoc::parse("{\"s\": {\"a\": 1, \"jack-ketch\": 2}}").expect("parse");
    last.remove(&keys(&["s"]), "jack-ketch").expect("remove");
    assert_eq!(serde_json::from_str::<Value>(last.text()).expect("strict json"), json!({"s": {"a": 1}}));
    assert!(!last.remove(&keys(&["s"]), "missing").expect("noop"));
}

#[test]
fn jsonc_rejects_non_objects_and_reports_bad_paths() {
    assert!(JsoncDoc::parse("[1, 2]").is_err());
    let mut doc = JsoncDoc::parse("{\"mcpServers\": 3}").expect("parse");
    assert!(doc.upsert(&keys(&["mcpServers"]), "jack-ketch", &node()).is_err());
}

#[test]
fn codex_toml_replaces_our_table_and_refuses_inline_forms() {
    let spec = ServerSpec { command: "/bin/jk".into(), args: vec!["serve".into()], env: [("A B".to_owned(), "1".to_owned())].into() };
    let block = codex_block(&spec);
    assert!(block.contains("[mcp_servers.jack-ketch.env]\n\"A B\" = \"1\""));
    let src = "x = 1\n\n[mcp_servers.jack-ketch]\ncommand = \"old\"\n\n[other]\ny = 2\n";
    let out = toml_upsert(src, &block).expect("upsert");
    assert!(!out.contains("old") && out.contains("[other]") && out.ends_with(&block));
    assert_eq!(toml_remove(&out).expect("remove"), "x = 1\n\n[other]\ny = 2\n");
    assert!(toml_upsert("[mcp_servers]\njack-ketch = { command = \"x\" }\n", &block).is_err());
}

#[test]
fn instruction_block_and_diff() {
    assert!(!INSTRUCTIONS.contains("start_stack") && !INSTRUCTIONS.contains("browser_console"));
    assert!(instruction_block().starts_with("<!-- JACK-KETCH_START -->"));
    let diff = unified_diff("f", "a\nb\nc\n", "a\nB\nc\n");
    assert_eq!(diff, "--- f\n+++ f\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n");
    assert_eq!(unified_diff("f", "same\n", "same\n"), "");
}
