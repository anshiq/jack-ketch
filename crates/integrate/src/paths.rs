use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct PathEnv {
    pub home: PathBuf,
    pub xdg_config: PathBuf,
    pub app_data: PathBuf,
    pub codex_home: PathBuf,
    pub project: String,
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl PathEnv {
    pub fn current(project: &str) -> Self {
        let home = env_path("HOME").or_else(|| env_path("USERPROFILE")).unwrap_or_default();
        let xdg_config = env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let app_data = if cfg!(target_os = "macos") {
            home.join("Library").join("Application Support")
        } else if cfg!(windows) {
            env_path("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"))
        } else {
            xdg_config.clone()
        };
        let codex_home = env_path("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
        Self { home, xdg_config, app_data, codex_home, project: project.to_owned() }
    }

    pub fn expand(&self, template: &str) -> PathBuf {
        if template.is_empty() {
            return PathBuf::new();
        }
        let text = template
            .replace("{home}", &self.home.display().to_string())
            .replace("{xdg_config}", &self.xdg_config.display().to_string())
            .replace("{appdata}", &self.app_data.display().to_string())
            .replace("{codex_home}", &self.codex_home.display().to_string())
            .replace("{project}", &self.project);
        clean(Path::new(&text))
    }
}

pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
