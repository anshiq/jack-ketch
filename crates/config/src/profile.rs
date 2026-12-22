use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub file: &'static str,
    pub contains: Option<&'static str>,
    pub weight: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launcher {
    NodeDev,
    SpringBoot,
    Fixed(&'static [&'static str]),
    None,
}

#[derive(Debug)]
pub struct Profile {
    pub name: &'static str,
    pub rules: &'static [Rule],
    pub readiness: &'static [&'static str],
    pub stop_grace: Option<Duration>,
    launcher: Launcher,
    compiled: Vec<Regex>,
}

impl Profile {
    fn new(name: &'static str, rules: &'static [Rule], readiness: &'static [&'static str], launcher: Launcher) -> Self {
        let compiled = readiness.iter().filter_map(|pattern| Regex::new(pattern).ok()).collect();
        Self { name, rules, readiness, stop_grace: None, launcher, compiled }
    }

    pub fn is_ready_line(&self, line: &str) -> bool {
        self.compiled.iter().any(|pattern| pattern.is_match(line))
    }

    pub fn grace(&self) -> Duration {
        self.stop_grace.unwrap_or(Duration::from_secs(5))
    }

    pub fn readiness(&self) -> Vec<String> {
        self.readiness.iter().map(|pattern| (*pattern).to_owned()).collect()
    }

    pub fn command(&self, workdir: &Path) -> Option<Vec<String>> {
        match self.launcher {
            Launcher::NodeDev => Some(node_run(workdir, "dev", true)),
            Launcher::SpringBoot => Some(spring_boot(workdir)),
            Launcher::Fixed(parts) => Some(parts.iter().map(|part| (*part).to_owned()).collect()),
            Launcher::None => None,
        }
    }

    fn score(&self, workdir: &Path) -> u32 {
        self.rules
            .iter()
            .filter(|rule| match std::fs::read(workdir.join(rule.file)) {
                Ok(data) => rule.contains.is_none_or(|needle| String::from_utf8_lossy(&data).contains(needle)),
                Err(_) => false,
            })
            .map(|rule| rule.weight)
            .sum()
    }
}

pub(crate) fn has_file(dir: &Path, name: &str) -> bool {
    std::fs::metadata(dir.join(name)).is_ok_and(|meta| !meta.is_dir())
}

pub(crate) fn node_run(dir: &Path, script: &str, workspace_files: bool) -> Vec<String> {
    let has = |names: &[&str]| names.iter().any(|name| has_file(dir, name));
    let pnpm: &[&str] = if workspace_files { &["pnpm-lock.yaml", "pnpm-workspace.yaml"] } else { &["pnpm-lock.yaml"] };
    let parts: Vec<&str> = if has(pnpm) {
        vec!["pnpm", "run", script]
    } else if has(&["yarn.lock"]) {
        vec!["yarn", script]
    } else if has(&["bun.lockb", "bun.lock"]) {
        vec!["bun", "run", script]
    } else {
        vec!["npm", "run", script]
    };
    parts.into_iter().map(str::to_owned).collect()
}

fn spring_boot(dir: &Path) -> Vec<String> {
    let parts: &[&str] = if has_file(dir, "mvnw") || has_file(dir, "mvnw.cmd") {
        &["./mvnw", "spring-boot:run"]
    } else if has_file(dir, "gradlew") || has_file(dir, "gradlew.bat") {
        &["./gradlew", "bootRun"]
    } else {
        &["mvn", "spring-boot:run"]
    };
    parts.iter().map(|part| (*part).to_owned()).collect()
}

pub struct Registry {
    profiles: Vec<Profile>,
    generic: Profile,
}

static DEFAULT: LazyLock<Registry> = LazyLock::new(|| {
    let mut profiles = vec![
        Profile::new(
            "nextjs",
            &[Rule { file: "package.json", contains: Some("\"next\""), weight: 4 }],
            &["(?i)ready in", "(?i)started server", r"(?i)local:\s*https?://", "(?i)compiled successfully", "(?i)ready"],
            Launcher::NodeDev,
        ),
        Profile::new(
            "spring-boot",
            &[
                Rule { file: "pom.xml", contains: None, weight: 2 },
                Rule { file: "build.gradle", contains: None, weight: 2 },
                Rule { file: "build.gradle.kts", contains: None, weight: 2 },
            ],
            &[
                r"Started \S+ in \d+(\.\d+)?s?",
                "Tomcat started on port",
                "Netty started on port",
                "Jetty started on port",
                "(UnderTow|Undertow) started on port",
            ],
            Launcher::SpringBoot,
        ),
        Profile::new(
            "django",
            &[Rule { file: "manage.py", contains: None, weight: 3 }],
            &["Starting development server at", "Quit the server with", "Uvicorn running on http"],
            Launcher::Fixed(&["python", "manage.py", "runserver"]),
        ),
        Profile::new(
            "node",
            &[Rule { file: "package.json", contains: None, weight: 1 }],
            &["(?i)listening on", "(?i)server started", "(?i)started server", "(?i)ready"],
            Launcher::NodeDev,
        ),
        Profile::new(
            "python",
            &[Rule { file: "requirements.txt", contains: None, weight: 1 }, Rule { file: "pyproject.toml", contains: None, weight: 1 }],
            &["(?i)running on http", "(?i)listening on", "(?i)server started"],
            Launcher::None,
        ),
        Profile::new(
            "go",
            &[Rule { file: "go.mod", contains: None, weight: 1 }],
            &["(?i)listening on", "(?i)server started"],
            Launcher::Fixed(&["go", "run", "."]),
        ),
    ];
    profiles.sort_by_key(|profile| profile.name);
    Registry { profiles, generic: Profile::new("generic", &[], &[], Launcher::None) }
});

impl Registry {
    pub fn builtin() -> &'static Self {
        &DEFAULT
    }

    pub fn lookup(&self, name: &str) -> Option<&Profile> {
        if name == "generic" {
            return Some(&self.generic);
        }
        self.profiles.iter().find(|profile| profile.name == name)
    }

    pub fn list(&self) -> &[Profile] {
        &self.profiles
    }

    pub fn generic(&self) -> &Profile {
        &self.generic
    }

    pub fn detect(&self, workdir: &Path) -> &Profile {
        let mut best = &self.generic;
        let mut best_score = 0;
        for profile in &self.profiles {
            let score = profile.score(workdir);
            if score > best_score {
                best = profile;
                best_score = score;
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn with(name: &str, files: &[(&str, &str)]) -> Self {
            let path = std::env::temp_dir().join(format!("jk-profile-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("dir");
            for (file, contents) in files {
                std::fs::write(path.join(file), contents).expect("file");
            }
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn detection_prefers_the_highest_score() {
        let registry = Registry::builtin();
        let next = Dir::with("next", &[("package.json", r#"{"dependencies":{"next":"15"}}"#), ("pnpm-lock.yaml", "")]);
        let profile = registry.detect(&next.0);
        assert_eq!(profile.name, "nextjs");
        assert_eq!(profile.command(&next.0), Some(vec!["pnpm".into(), "run".into(), "dev".into()]));
        assert!(profile.is_ready_line("  ▲ Ready in 1.2s"));
        let plain = Dir::with("plain", &[("notes.txt", "")]);
        assert_eq!(registry.detect(&plain.0).name, "generic");
    }

    #[test]
    fn spring_boot_wrapper_selection() {
        let gradle = Dir::with("gradle", &[("build.gradle", ""), ("gradlew", "")]);
        assert_eq!(Registry::builtin().detect(&gradle.0).command(&gradle.0), Some(vec!["./gradlew".into(), "bootRun".into()]));
    }

    #[test]
    fn profiles_are_listed_by_name_and_generic_is_lookup_only() {
        let names: Vec<_> = Registry::builtin().list().iter().map(|profile| profile.name).collect();
        assert_eq!(names, ["django", "go", "nextjs", "node", "python", "spring-boot"]);
        assert!(Registry::builtin().lookup("generic").is_some());
        assert!(Registry::builtin().lookup("rails").is_none());
    }
}
