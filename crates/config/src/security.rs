use std::path::{Component, Path, PathBuf};

use crate::model::SecurityConfig;

const PROJECT_PLACEHOLDER: &str = "${project}";

fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

impl SecurityConfig {
    pub fn mode(&self) -> &str {
        self.mode.as_deref().filter(|mode| !mode.is_empty()).unwrap_or("trusted")
    }

    pub fn restricted(&self) -> bool {
        self.mode() == "restricted"
    }

    pub fn check(&self) -> Result<(), String> {
        if !matches!(self.mode(), "trusted" | "restricted") {
            return Err(format!("invalid security mode {:?} (want trusted|restricted)", self.mode()));
        }
        if self.restricted() && self.allowed_commands.is_empty() {
            return Err("security: restricted mode requires at least one allowed_command".into());
        }
        Ok(())
    }

    fn permission(&self, flag: Option<bool>) -> bool {
        !self.restricted() || flag.unwrap_or(true)
    }

    pub fn pid_attach_allowed(&self) -> bool {
        self.permission(self.allow_pid_attach)
    }

    pub fn stdin_allowed(&self) -> bool {
        self.permission(self.allow_stdin)
    }

    pub fn reveal_allowed(&self) -> bool {
        self.permission(self.reveal_secrets)
    }

    pub fn command_allowed(&self, command: &str) -> bool {
        if !self.restricted() {
            return true;
        }
        let base = Path::new(command).file_name().and_then(|name| name.to_str()).unwrap_or(command);
        self.allowed_commands.iter().any(|allowed| allowed == command || allowed == base)
    }

    pub fn workdir_allowed(&self, dir: &Path) -> bool {
        if !self.restricted() {
            return true;
        }
        let dir = clean(dir);
        self.allowed_workdirs.iter().any(|allowed| dir.starts_with(clean(Path::new(allowed))))
    }

    pub fn for_project(&self, project_dir: &Path) -> Self {
        let mut resolved = self.clone();
        resolved.allowed_workdirs = self
            .allowed_workdirs
            .iter()
            .map(|dir| {
                let replaced = dir.replace(PROJECT_PLACEHOLDER, &project_dir.to_string_lossy());
                let path = Path::new(&replaced);
                clean(&if path.is_absolute() { path.to_path_buf() } else { project_dir.join(path) }).to_string_lossy().into_owned()
            })
            .collect();
        resolved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restricted() -> SecurityConfig {
        SecurityConfig {
            mode: Some("restricted".into()),
            allowed_commands: vec!["npm".into(), "/usr/bin/go".into()],
            allowed_workdirs: vec!["${project}/services".into(), "tools".into()],
            allow_stdin: Some(false),
            ..SecurityConfig::default()
        }
    }

    #[test]
    fn trusted_by_default_allows_everything() {
        let open = SecurityConfig::default();
        assert_eq!(open.mode(), "trusted");
        assert!(open.command_allowed("/anything") && open.stdin_allowed() && open.reveal_allowed());
        assert!(open.check().is_ok());
    }

    #[test]
    fn restricted_mode_enforces_allow_lists() {
        let rules = restricted().for_project(Path::new("/repo"));
        assert!(rules.command_allowed("/usr/local/bin/npm"));
        assert!(rules.command_allowed("/usr/bin/go"));
        assert!(!rules.command_allowed("bash"));
        assert!(rules.workdir_allowed(Path::new("/repo/services/api")));
        assert!(rules.workdir_allowed(Path::new("/repo/tools")));
        assert!(!rules.workdir_allowed(Path::new("/repo/services/../secrets")));
        assert!(!rules.workdir_allowed(Path::new("/repo/servicesx")));
        assert!(!rules.stdin_allowed());
        assert!(rules.pid_attach_allowed());
    }

    #[test]
    fn restricted_without_commands_is_invalid() {
        let rules = SecurityConfig { mode: Some("restricted".into()), ..SecurityConfig::default() };
        assert!(rules.check().is_err());
        assert!(SecurityConfig { mode: Some("paranoid".into()), ..SecurityConfig::default() }.check().is_err());
    }
}
