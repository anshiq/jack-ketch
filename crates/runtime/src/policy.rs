use std::path::{Path, PathBuf};

use jk_config::SecurityConfig;

pub const RULE_COMMANDS: &str = "allowed_commands";
pub const RULE_WORKDIRS: &str = "allowed_workdirs";
pub const RULE_PID_ATTACH: &str = "allow_pid_attach";
pub const RULE_STDIN: &str = "allow_stdin";
pub const RULE_REVEAL: &str = "reveal_secrets";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("policy_denied: {rule}: {detail}")]
pub struct Denial {
    pub rule: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    security: SecurityConfig,
    project_dir: PathBuf,
}

impl Policy {
    pub fn new(security: &SecurityConfig, project_dir: &Path) -> Self {
        Self { security: security.for_project(project_dir), project_dir: project_dir.to_path_buf() }
    }

    pub fn security(&self) -> &SecurityConfig {
        &self.security
    }

    fn deny(rule: &'static str, detail: String) -> Result<(), Denial> {
        tracing::debug!(rule, %detail, "policy denied");
        Err(Denial { rule, detail })
    }

    pub fn command(&self, command: &str) -> Result<(), Denial> {
        if self.security.command_allowed(command) {
            return Ok(());
        }
        Self::deny(RULE_COMMANDS, format!("command {command:?} is not in allowed_commands"))
    }

    pub fn workdir(&self, dir: &Path) -> Result<(), Denial> {
        if self.security.workdir_allowed(dir) {
            return Ok(());
        }
        Self::deny(RULE_WORKDIRS, format!("workdir {:?} is outside allowed_workdirs", dir.display().to_string()))
    }

    pub fn launch(&self, command: &str, dir: &Path) -> Result<(), Denial> {
        self.command(command)?;
        self.workdir(dir)
    }

    pub fn pid_attach(&self) -> Result<(), Denial> {
        if self.security.pid_attach_allowed() {
            return Ok(());
        }
        Self::deny(RULE_PID_ATTACH, "open_shell(pid=) attach is disabled in restricted mode".into())
    }

    pub fn stdin(&self) -> Result<(), Denial> {
        if self.security.stdin_allowed() {
            return Ok(());
        }
        Self::deny(RULE_STDIN, "send_stdin is disabled in restricted mode".into())
    }

    pub fn reveal(&self) -> Result<(), Denial> {
        if self.security.reveal_allowed() {
            return Ok(());
        }
        Self::deny(RULE_REVEAL, "reveal=true is disabled in restricted mode".into())
    }

    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_mode_denies_with_go_messages() {
        let security = SecurityConfig {
            mode: Some("restricted".into()),
            allowed_commands: vec!["npm".into()],
            allowed_workdirs: vec!["${project}".into()],
            allow_stdin: Some(false),
            ..SecurityConfig::default()
        };
        let policy = Policy::new(&security, Path::new("/srv/shop"));
        assert!(policy.command("npm").is_ok());
        assert_eq!(
            policy.command("rm").expect_err("denied").to_string(),
            "policy_denied: allowed_commands: command \"rm\" is not in allowed_commands"
        );
        assert!(policy.workdir(Path::new("/srv/shop/api")).is_ok());
        assert!(policy.workdir(Path::new("/etc")).is_err());
        assert_eq!(policy.stdin().expect_err("denied").rule, RULE_STDIN);
        assert!(policy.reveal().is_ok());
        let trusted = Policy::new(&SecurityConfig::default(), Path::new("/srv/shop"));
        assert!(trusted.launch("anything", Path::new("/")).is_ok() && trusted.stdin().is_ok());
    }
}
