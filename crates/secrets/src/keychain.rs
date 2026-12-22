use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{Key, SecretError};

const SERVICE: &str = "jack-ketch";
const ACCOUNT: &str = "credentials-key";
const PROBE_ACCOUNT: &str = "availability-probe";
const MACOS_NOT_FOUND: i32 = 44;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

pub trait CommandRunner: Send + Sync {
    fn available(&self, program: &str) -> bool;

    fn run(&self, stdin: Option<&[u8]>, program: &str, args: &[&str], timeout: Duration) -> Result<CommandOutput, SecretError>;
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn available(&self, program: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
    }

    fn run(&self, stdin: Option<&[u8]>, program: &str, args: &[&str], timeout: Duration) -> Result<CommandOutput, SecretError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| SecretError::Io(format!("{program}: {err}")))?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input).map_err(|err| SecretError::Io(format!("{program} stdin: {err}")))?;
        }
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|err| SecretError::Io(err.to_string()))? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SecretError::Io(format!("{program} timed out after {timeout:?}")));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut output = CommandOutput { code: status.code().unwrap_or(-1), ..CommandOutput::default() };
        if let Some(mut out) = child.stdout.take() {
            let _ = out.read_to_end(&mut output.stdout);
        }
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_end(&mut output.stderr);
        }
        Ok(output)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeychainOs {
    Linux,
    MacOs,
    Disabled,
    Unsupported,
}

impl KeychainOs {
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Unsupported
        }
    }
}

#[derive(Clone)]
pub struct Keychain {
    runner: Arc<dyn CommandRunner>,
    os: KeychainOs,
}

fn trimmed(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

impl Keychain {
    pub fn new(runner: Arc<dyn CommandRunner>, os: KeychainOs) -> Self {
        Self { runner, os }
    }

    pub fn system() -> Self {
        Self::new(Arc::new(SystemRunner), KeychainOs::current())
    }

    pub fn disabled() -> Self {
        Self::new(Arc::new(SystemRunner), KeychainOs::Disabled)
    }

    pub fn tool(&self) -> Option<&'static str> {
        match self.os {
            KeychainOs::Linux => Some("secret-tool"),
            KeychainOs::MacOs => Some("security"),
            KeychainOs::Disabled | KeychainOs::Unsupported => None,
        }
    }

    pub fn availability(&self) -> (bool, Option<&'static str>, Option<String>) {
        let tool = self.tool();
        let Some(program) = tool else {
            let reason =
                if self.os == KeychainOs::Disabled { "the OS keychain is disabled" } else { "no OS keychain integration for this OS" };
            return (false, None, Some(reason.into()));
        };
        if !self.runner.available(program) {
            return (false, tool, Some(format!("{program} is not installed")));
        }
        let probe = match self.os {
            KeychainOs::Linux => {
                self.runner.run(None, program, &["lookup", "service", SERVICE, "account", PROBE_ACCOUNT], Duration::from_secs(4))
            }
            _ => self.runner.run(None, program, &["find-generic-password", "-s", SERVICE, "-a", PROBE_ACCOUNT], Duration::from_secs(4)),
        };
        match probe {
            Err(err) => (false, tool, Some(err.to_string())),
            Ok(output) if self.os == KeychainOs::Linux && (output.code > 1 || !trimmed(&output.stderr).is_empty()) => {
                let message = trimmed(&output.stderr);
                (false, tool, Some(if message.is_empty() { format!("secret-tool exited with {}", output.code) } else { message }))
            }
            Ok(output) if self.os == KeychainOs::MacOs && output.code != 0 && output.code != MACOS_NOT_FOUND => {
                (false, tool, Some(format!("security: {}", trimmed(&output.stderr))))
            }
            Ok(_) => (true, tool, None),
        }
    }

    pub fn load(&self) -> Result<Key, SecretError> {
        let (available, _, reason) = self.availability();
        if !available {
            return Err(SecretError::KeyUnavailable(reason.unwrap_or_default()));
        }
        let output = match self.os {
            KeychainOs::Linux => {
                let output =
                    self.runner.run(None, "secret-tool", &["lookup", "service", SERVICE, "account", ACCOUNT], Duration::from_secs(10))?;
                if output.code == 1 && trimmed(&output.stdout).is_empty() {
                    return Err(SecretError::KeyNotFound);
                }
                output
            }
            KeychainOs::MacOs => {
                let output = self.runner.run(
                    None,
                    "security",
                    &["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"],
                    Duration::from_secs(10),
                )?;
                if output.code == MACOS_NOT_FOUND {
                    return Err(SecretError::KeyNotFound);
                }
                output
            }
            KeychainOs::Disabled | KeychainOs::Unsupported => return Err(SecretError::KeyUnavailable("no keychain".into())),
        };
        if output.code != 0 {
            return Err(SecretError::KeyUnavailable(trimmed(&output.stderr)));
        }
        Key::from_hex(&trimmed(&output.stdout))
    }

    pub fn store(&self, key: &Key) -> Result<(), SecretError> {
        let encoded = key.to_hex();
        let output = match self.os {
            KeychainOs::Linux => self.runner.run(
                Some(encoded.as_bytes()),
                "secret-tool",
                &["store", "--label=jack-ketch credentials key", "service", SERVICE, "account", ACCOUNT],
                Duration::from_secs(20),
            )?,
            KeychainOs::MacOs => self.runner.run(
                None,
                "security",
                &["add-generic-password", "-U", "-s", SERVICE, "-a", ACCOUNT, "-w", &encoded],
                Duration::from_secs(20),
            )?,
            KeychainOs::Disabled | KeychainOs::Unsupported => return Err(SecretError::KeyUnavailable("no keychain".into())),
        };
        if output.code != 0 {
            return Err(SecretError::Io(format!("keychain store failed: {}", trimmed(&output.stderr))));
        }
        Ok(())
    }

    pub fn remove(&self) -> Result<(), SecretError> {
        match self.os {
            KeychainOs::Linux => {
                self.runner.run(None, "secret-tool", &["clear", "service", SERVICE, "account", ACCOUNT], Duration::from_secs(10)).map(drop)
            }
            KeychainOs::MacOs => self
                .runner
                .run(None, "security", &["delete-generic-password", "-s", SERVICE, "-a", ACCOUNT], Duration::from_secs(10))
                .map(drop),
            KeychainOs::Disabled | KeychainOs::Unsupported => Ok(()),
        }
    }
}
