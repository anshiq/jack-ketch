use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const APP: &str = "jack-ketch";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub runtime: PathBuf,
    pub data: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    MacOs,
    Windows,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Debug)]
pub struct Env {
    vars: BTreeMap<String, String>,
    home: PathBuf,
    temp: PathBuf,
    uid: u32,
}

impl Env {
    pub fn system() -> Self {
        let vars = ["XDG_RUNTIME_DIR", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
            .collect();
        Self { vars, home: std::env::home_dir().unwrap_or_else(std::env::temp_dir), temp: std::env::temp_dir(), uid: current_uid() }
    }

    pub fn new(home: impl Into<PathBuf>, temp: impl Into<PathBuf>, uid: u32) -> Self {
        Self { vars: BTreeMap::new(), home: home.into(), temp: temp.into(), uid }
    }

    pub fn with_var(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(key.to_owned(), value.to_owned());
        self
    }

    fn var(&self, key: &str) -> Option<&Path> {
        self.vars.get(key).filter(|value| !value.is_empty()).map(Path::new)
    }

    fn xdg_or(&self, key: &str, fallback: impl FnOnce() -> PathBuf) -> PathBuf {
        self.var(key).map(Path::to_path_buf).unwrap_or_else(fallback).join(APP)
    }
}

#[cfg(unix)]
fn current_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

pub fn simplify(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') && rest.as_bytes()[0].is_ascii_alphabetic() => PathBuf::from(rest),
        _ => path,
    }
}

pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(simplify)
}

pub fn socket_in(runtime: &Path) -> PathBuf {
    if cfg!(windows) {
        let hash = runtime
            .to_string_lossy()
            .to_lowercase()
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
        PathBuf::from(format!(r"\\.\pipe\jack-ketch-{hash:016x}"))
    } else {
        runtime.join("jackketchd.sock")
    }
}

impl Paths {
    pub fn user() -> Self {
        Self::resolve(Os::current(), &Env::system())
    }

    pub fn resolve(os: Os, env: &Env) -> Self {
        match os {
            Os::Linux => linux(env),
            Os::MacOs => macos(env),
            Os::Windows => windows(env),
        }
    }

    pub fn socket(&self) -> PathBuf {
        socket_in(&self.runtime)
    }

    pub fn pid_file(&self) -> PathBuf {
        self.runtime.join("jackketchd.pid")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.runtime.join("jackketchd.lock")
    }

    pub fn tcp_addr_file(&self) -> PathBuf {
        self.runtime.join("tcp.addr")
    }

    pub fn daemon_log(&self) -> PathBuf {
        self.state.join("jackketchd.log")
    }

    pub fn state_db(&self) -> PathBuf {
        self.data.join("state.db")
    }

    pub fn token_file(&self) -> PathBuf {
        self.config.join("token")
    }

    pub fn workspace_logs(&self, workspace_id: &str) -> PathBuf {
        self.data.join("logs").join(workspace_id)
    }

    pub fn trash(&self) -> PathBuf {
        self.data.join("trash")
    }

    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }
}

fn linux(env: &Env) -> Paths {
    Paths {
        runtime: env.xdg_or("XDG_RUNTIME_DIR", || PathBuf::from("/tmp").join(format!("{APP}-{}", env.uid))),
        data: env.xdg_or("XDG_DATA_HOME", || env.home.join(".local/share")),
        config: env.xdg_or("XDG_CONFIG_HOME", || env.home.join(".config")),
        state: env.xdg_or("XDG_STATE_HOME", || env.home.join(".local/state")),
        cache: env.xdg_or("XDG_CACHE_HOME", || env.home.join(".cache")),
    }
}

fn macos(env: &Env) -> Paths {
    let library = env.home.join("Library");
    Paths {
        runtime: env.xdg_or("XDG_RUNTIME_DIR", || env.temp.clone()),
        data: env.xdg_or("XDG_DATA_HOME", || library.join("Application Support")),
        config: env.xdg_or("XDG_CONFIG_HOME", || library.join("Preferences")),
        state: env.xdg_or("XDG_STATE_HOME", || library.join("Logs")),
        cache: env.xdg_or("XDG_CACHE_HOME", || library.join("Caches")),
    }
}

fn windows(env: &Env) -> Paths {
    let base = env.var("LOCALAPPDATA").map(Path::to_path_buf).unwrap_or_else(|| env.home.join("AppData").join("Local")).join(APP);
    let pick = |key: Option<&str>, sub: &str| match key.and_then(|key| env.var(key)) {
        Some(dir) => dir.join(APP),
        None => base.join(sub),
    };
    Paths {
        runtime: pick(None, "run"),
        data: pick(Some("XDG_DATA_HOME"), "data"),
        config: pick(Some("XDG_CONFIG_HOME"), "config"),
        state: pick(Some("XDG_STATE_HOME"), "state"),
        cache: pick(Some("XDG_CACHE_HOME"), "cache"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_dropped_from_drive_and_unc_paths() {
        assert_eq!(simplify(PathBuf::from(r"\\?\C:\src\app")), PathBuf::from(r"C:\src\app"));
        assert_eq!(simplify(PathBuf::from(r"\\?\UNC\host\share\app")), PathBuf::from(r"\\host\share\app"));
        assert_eq!(simplify(PathBuf::from(r"\\?\Volume{x}\app")), PathBuf::from(r"\\?\Volume{x}\app"));
        assert_eq!(simplify(PathBuf::from("/home/u/app")), PathBuf::from("/home/u/app"));
    }

    #[test]
    fn socket_lives_in_the_runtime_dir_or_is_a_per_runtime_pipe() {
        let a = socket_in(Path::new("/run/a"));
        let b = socket_in(Path::new("/run/b"));
        assert_ne!(a, b);
        if cfg!(windows) {
            assert!(a.to_string_lossy().starts_with(r"\\.\pipe\jack-ketch-"));
            assert_eq!(socket_in(Path::new("/RUN/A")), a);
        } else {
            assert_eq!(a, PathBuf::from("/run/a/jackketchd.sock"));
        }
    }

    fn env() -> Env {
        Env::new("/home/u", "/var/tmp", 1000)
    }

    #[test]
    fn linux_defaults() {
        let paths = Paths::resolve(Os::Linux, &env());
        assert_eq!(paths.runtime, PathBuf::from("/tmp/jack-ketch-1000/jack-ketch"));
        assert_eq!(paths.state_db(), PathBuf::from("/home/u/.local/share/jack-ketch/state.db"));
        assert_eq!(paths.token_file(), PathBuf::from("/home/u/.config/jack-ketch/token"));
        assert_eq!(paths.daemon_log(), PathBuf::from("/home/u/.local/state/jack-ketch/jackketchd.log"));
    }

    #[test]
    fn linux_honours_xdg() {
        let env = env().with_var("XDG_RUNTIME_DIR", "/run/user/1000").with_var("XDG_DATA_HOME", "/data");
        let paths = Paths::resolve(Os::Linux, &env);
        assert_eq!(paths.runtime, PathBuf::from("/run/user/1000/jack-ketch"));
        assert_eq!(paths.state_db(), PathBuf::from("/data/jack-ketch/state.db"));
    }

    #[test]
    fn empty_xdg_is_ignored() {
        let paths = Paths::resolve(Os::Linux, &env().with_var("XDG_CONFIG_HOME", ""));
        assert_eq!(paths.config, PathBuf::from("/home/u/.config/jack-ketch"));
    }

    #[test]
    fn macos_defaults() {
        let paths = Paths::resolve(Os::MacOs, &env());
        assert_eq!(paths.runtime, PathBuf::from("/var/tmp/jack-ketch"));
        assert_eq!(paths.data, PathBuf::from("/home/u/Library/Application Support/jack-ketch"));
        assert_eq!(paths.cache, PathBuf::from("/home/u/Library/Caches/jack-ketch"));
    }

    #[test]
    fn windows_defaults() {
        let paths = Paths::resolve(Os::Windows, &env().with_var("LOCALAPPDATA", "/lad"));
        assert_eq!(paths.runtime, PathBuf::from("/lad/jack-ketch/run"));
        assert_eq!(paths.data, PathBuf::from("/lad/jack-ketch/data"));
    }

    #[test]
    fn windows_runtime_ignores_xdg() {
        let paths = Paths::resolve(Os::Windows, &env().with_var("XDG_RUNTIME_DIR", "/x").with_var("XDG_DATA_HOME", "/d"));
        assert_eq!(paths.runtime, PathBuf::from("/home/u/AppData/Local/jack-ketch/run"));
        assert_eq!(paths.data, PathBuf::from("/d/jack-ketch"));
    }
}
