use serde::Serialize;
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, Item, Table};

pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn strip_positions(item: &mut Item) {
    match item {
        Item::Table(table) => {
            table.set_position(None);
            for (_, child) in table.iter_mut() {
                strip_positions(child);
            }
        }
        Item::ArrayOfTables(array) => {
            for table in array.iter_mut() {
                table.set_position(None);
                for (_, child) in table.iter_mut() {
                    strip_positions(child);
                }
            }
        }
        _ => {}
    }
}

pub fn to_item<T: Serialize>(value: &T) -> Result<Item, String> {
    #[derive(Serialize)]
    struct Wrapper<'a, T> {
        v: &'a T,
    }
    let text = toml::to_string(&Wrapper { v: value }).map_err(|err| err.to_string())?;
    let mut doc: DocumentMut = text.parse().map_err(|err: toml_edit::TomlError| err.to_string())?;
    let mut item = doc.remove("v").unwrap_or_else(|| Item::Table(Table::new()));
    if let Item::Value(value) = &item
        && let Some(inline) = value.as_inline_table()
    {
        item = Item::Table(inline.clone().into_table());
    }
    strip_positions(&mut item);
    if let Item::Table(table) = &mut item {
        table.decor_mut().set_prefix("\n");
    }
    Ok(item)
}

pub fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>().map_err(|err| err.to_string())
}

pub fn ensure_table<'a>(parent: &'a mut Table, key: &str) -> &'a mut Table {
    let replace = !parent.get(key).is_some_and(Item::is_table);
    if replace {
        let mut table = Table::new();
        table.set_implicit(true);
        parent.insert(key, Item::Table(table));
    }
    parent.get_mut(key).and_then(Item::as_table_mut).expect("table inserted above")
}

pub fn apps(doc: &mut DocumentMut) -> &mut Table {
    ensure_table(doc.as_table_mut(), "apps")
}

pub fn render(doc: &DocumentMut) -> String {
    let text = doc.to_string();
    let trimmed = text.trim_start_matches('\n');
    if trimmed.ends_with('\n') || trimmed.is_empty() { trimmed.to_owned() } else { format!("{trimmed}\n") }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use jk_config::{App, Mode};

    use super::*;

    #[test]
    fn inserted_apps_render_as_nested_tables() {
        let mut doc =
            parse("# shop config\n[project]\nname = \"shop\"\n\n[apps.api]\ncommand = [\"npm\", \"start\"] # keep\n").expect("parse");
        let app = App {
            command: Some(vec!["vite".into()]),
            workdir: Some("web".into()),
            modes: BTreeMap::from([("prod".into(), Mode { command: Some(vec!["vite".into(), "preview".into()]), ..Mode::default() })]),
            ..App::default()
        };
        apps(&mut doc).insert("web", to_item(&app).expect("item"));
        let text = render(&doc);
        assert_eq!(
            text,
            "# shop config\n[project]\nname = \"shop\"\n\n[apps.api]\ncommand = [\"npm\", \"start\"] # keep\n\n[apps.web]\nworkdir = \"web\"\ncommand = [\"vite\"]\n\n[apps.web.modes.prod]\ncommand = [\"vite\", \"preview\"]\n"
        );
        assert_eq!(jk_config::parse(&text).expect("valid").apps["web"], app);
        let mut empty = parse("").expect("empty");
        apps(&mut empty).insert("x", to_item(&App { command: Some(vec!["a".into()]), ..App::default() }).expect("item"));
        assert_eq!(render(&empty), "[apps.x]\ncommand = [\"a\"]\n");
    }
}
