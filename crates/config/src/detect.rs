use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::profile::{Registry, has_file, node_run};

const RELEVANT_FILES: [&str; 18] = [
    "package.json",
    "go.mod",
    "manage.py",
    "pyproject.toml",
    "requirements.txt",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "Procfile",
    "Makefile",
    "docker-compose.yml",
    "docker-compose.yaml",
    "mvnw",
    "gradlew",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
    "bun.lock",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DetectedApp {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub workdir: String,
    pub command: Vec<String>,
    pub readiness: Vec<String>,
}

fn readiness(kind: &str) -> Vec<String> {
    Registry::builtin().lookup(kind).map(|profile| profile.readiness()).unwrap_or_default()
}

fn app(name: &str, kind: &str, workdir: &str, command: &[&str]) -> DetectedApp {
    DetectedApp {
        name: name.to_owned(),
        kind: kind.to_owned(),
        workdir: workdir.to_owned(),
        command: command.iter().map(|part| (*part).to_owned()).collect(),
        readiness: readiness(kind),
    }
}

fn child_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs
}

pub fn detect(workdir: &Path) -> Vec<DetectedApp> {
    if !workdir.is_dir() {
        return Vec::new();
    }
    let mut dirs = vec![workdir.to_path_buf()];
    dirs.extend(child_dirs(workdir));
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |mut found: DetectedApp| {
        if found.command.is_empty() || found.name.is_empty() {
            return;
        }
        let base = found.name.clone();
        let mut suffix = 2;
        while seen.contains(&found.name) {
            found.name = format!("{base}-{suffix}");
            suffix += 1;
        }
        seen.insert(found.name.clone());
        out.push(found);
    };
    for dir in dirs {
        let rel = if dir == workdir {
            ".".to_owned()
        } else {
            dir.strip_prefix(workdir).map(|rel| rel.to_string_lossy().into_owned()).unwrap_or_default()
        };
        let name = match dir.file_name().and_then(|name| name.to_str()) {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => "app".to_owned(),
        };
        if let Some(found) = detect_node(&dir, &rel, &name) {
            add(found);
        }
        detect_go(&dir, &rel, &name).into_iter().for_each(&mut add);
        if has_file(&dir, "manage.py") {
            add(app(&name, "django", &rel, &["python", "manage.py", "runserver"]));
        } else if let Some(found) = detect_python(&dir, &rel, &name) {
            add(found);
        }
        if let Some(found) = detect_java(&dir, &rel, &name) {
            add(found);
        }
        detect_procfile(&dir, &rel).into_iter().for_each(&mut add);
        if !["package.json", "go.mod", "manage.py", "pom.xml"].iter().any(|file| has_file(&dir, file))
            && let Some(found) = detect_makefile(&dir, &rel, &name)
        {
            add(found);
        }
        detect_compose(&dir, &rel).into_iter().for_each(&mut add);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn detect_node(dir: &Path, rel: &str, name: &str) -> Option<DetectedApp> {
    let data = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&data).ok()?;
    let scripts = parsed.get("scripts").and_then(serde_json::Value::as_object);
    let script = ["dev", "start", "serve"].into_iter().find(|candidate| scripts.is_some_and(|scripts| scripts.contains_key(*candidate)))?;
    let kind = if data.contains("\"next\"") { "nextjs" } else { "node" };
    let command = node_run(dir, script, false);
    Some(DetectedApp { name: name.to_owned(), kind: kind.to_owned(), workdir: rel.to_owned(), command, readiness: readiness(kind) })
}

fn detect_go(dir: &Path, rel: &str, name: &str) -> Vec<DetectedApp> {
    if !has_file(dir, "go.mod") {
        return Vec::new();
    }
    let commands: Vec<DetectedApp> = child_dirs(&dir.join("cmd"))
        .into_iter()
        .filter(|cmd| cmd.join("main.go").exists())
        .filter_map(|cmd| cmd.file_name().and_then(|name| name.to_str()).map(str::to_owned))
        .map(|binary| app(&binary, "go", rel, &["go", "run", &format!("./cmd/{binary}")]))
        .collect();
    if commands.is_empty() { vec![app(name, "go", rel, &["go", "run", "."])] } else { commands }
}

fn detect_python(dir: &Path, rel: &str, name: &str) -> Option<DetectedApp> {
    if !has_file(dir, "pyproject.toml") && !has_file(dir, "requirements.txt") {
        return None;
    }
    if let Some(entry) = ["app.py", "main.py", "server.py", "wsgi.py"].into_iter().find(|entry| has_file(dir, entry)) {
        return Some(app(name, "python", rel, &["python", entry]));
    }
    let manifests = ["requirements.txt", "pyproject.toml"]
        .iter()
        .filter_map(|file| std::fs::read_to_string(dir.join(file)).ok())
        .collect::<String>()
        .to_lowercase();
    if manifests.contains("uvicorn") || manifests.contains("fastapi") {
        return Some(app(name, "python", rel, &["uvicorn", "main:app", "--reload"]));
    }
    if manifests.contains("flask") {
        return Some(app(name, "python", rel, &["flask", "run"]));
    }
    None
}

fn detect_java(dir: &Path, rel: &str, name: &str) -> Option<DetectedApp> {
    if !["pom.xml", "build.gradle", "build.gradle.kts"].iter().any(|file| has_file(dir, file)) {
        return None;
    }
    let command: &[&str] = if has_file(dir, "mvnw") {
        &["./mvnw", "spring-boot:run"]
    } else if has_file(dir, "gradlew") {
        &["./gradlew", "bootRun"]
    } else if has_file(dir, "pom.xml") {
        &["mvn", "spring-boot:run"]
    } else {
        &["./gradlew", "bootRun"]
    };
    Some(app(name, "spring-boot", rel, command))
}

fn detect_procfile(dir: &Path, rel: &str) -> Vec<DetectedApp> {
    let Ok(text) = std::fs::read_to_string(dir.join("Procfile")) else { return Vec::new() };
    let kind = Registry::builtin().detect(dir).name;
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once(':'))
        .filter_map(|(name, command)| {
            let (name, parts) = (name.trim(), command.split_whitespace().collect::<Vec<_>>());
            (!name.is_empty() && !parts.is_empty()).then(|| app(name, kind, rel, &parts))
        })
        .collect()
}

fn detect_makefile(dir: &Path, rel: &str, name: &str) -> Option<DetectedApp> {
    let text = std::fs::read_to_string(dir.join("Makefile")).or_else(|_| std::fs::read_to_string(dir.join("makefile"))).ok()?;
    let has = |target: &str| text.lines().any(|line| line.starts_with(&format!("{target}:")) || line.starts_with(&format!("{target} ")));
    let target = if has("dev") {
        "dev"
    } else if has("run") {
        "run"
    } else {
        return None;
    };
    Some(app(name, "generic", rel, &["make", target]))
}

fn detect_compose(dir: &Path, rel: &str) -> Vec<DetectedApp> {
    let Some(text) = ["docker-compose.yml", "docker-compose.yaml"].iter().find_map(|file| std::fs::read_to_string(dir.join(file)).ok())
    else {
        return Vec::new();
    };
    compose_services(&text).into_iter().map(|service| app(&service, "generic", rel, &["docker", "compose", "up", &service])).collect()
}

#[derive(serde::Deserialize)]
struct ComposeFile {
    #[serde(default)]
    services: Option<ServiceNames>,
}

#[derive(Default)]
struct ServiceNames(Vec<String>);

impl<'de> serde::Deserialize<'de> for ServiceNames {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;

        impl<'de> serde::de::Visitor<'de> for Keys {
            type Value = ServiceNames;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a mapping of services")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<ServiceNames, A::Error> {
                let mut names = Vec::new();
                while let Some(name) = map.next_key::<String>()? {
                    map.next_value::<serde::de::IgnoredAny>()?;
                    if !name.is_empty() {
                        names.push(name);
                    }
                }
                Ok(ServiceNames(names))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<ServiceNames, E> {
                Ok(ServiceNames::default())
            }
        }

        deserializer.deserialize_any(Keys)
    }
}

fn compose_services(text: &str) -> Vec<String> {
    serde_saphyr::from_str::<ComposeFile>(text).ok().and_then(|file| file.services).map(|names| names.0).unwrap_or_default()
}

pub fn signature(workdir: &Path) -> String {
    if !workdir.is_dir() {
        return String::new();
    }
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut collect = |dir: &Path| {
        let prefix =
            dir.strip_prefix(workdir).ok().filter(|rel| !rel.as_os_str().is_empty()).map(|rel| rel.to_string_lossy().replace('\\', "/"));
        for name in RELEVANT_FILES {
            let Ok(mut data) = std::fs::read(dir.join(name)) else { continue };
            if name == "package.json" {
                data = scripts_only(&data).unwrap_or(data);
            }
            let rel = prefix.as_ref().map_or_else(|| name.to_owned(), |prefix| format!("{prefix}/{name}"));
            entries.push((rel, data));
        }
    };
    collect(workdir);
    for dir in child_dirs(workdir) {
        collect(&dir);
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    if entries.is_empty() {
        hasher.update(b"empty");
    }
    for (rel, data) in &entries {
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        hasher.update(data);
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

fn scripts_only(data: &[u8]) -> Option<Vec<u8>> {
    let raw: std::collections::HashMap<String, Box<serde_json::value::RawValue>> = serde_json::from_slice(data).ok()?;
    Some(raw.get("scripts").map_or_else(|| b"{}".to_vec(), |scripts| scripts.get().as_bytes().to_vec()))
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_services_are_the_keys_of_the_services_mapping() {
        let text = "version: '3'\nservices:\n  db:\n    image: postgres\n  cache:\n    image: redis\n    ports:\n      - \"6379:6379\"\nvolumes:\n  data:\n";
        assert_eq!(compose_services(text), ["db", "cache"]);
        assert!(compose_services("x: 1\n").is_empty());
        assert!(compose_services("not: [valid").is_empty());
    }

    #[test]
    fn scripts_only_keeps_the_raw_bytes() {
        let raw = br#"{"name":"x","scripts": {"dev" : "vite"},"version":"1"}"#;
        assert_eq!(scripts_only(raw), Some(br#"{"dev" : "vite"}"#.to_vec()));
        assert_eq!(scripts_only(br#"{"name":"x"}"#), Some(b"{}".to_vec()));
        assert_eq!(scripts_only(b"not json"), None);
    }

    #[test]
    fn empty_signature_matches_go() {
        assert_eq!(sha256_hex(b"empty"), "2e1cfa82b035c26cbbbdae632cea070514eb8b773f616aaeaf668e2f0be8f10d");
    }
}
