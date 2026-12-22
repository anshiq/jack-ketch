use std::path::{Path, PathBuf};

use crate::spec::ResourceLimits;

pub(crate) const ALWAYS: bool = false;

const ROOT: &str = "/sys/fs/cgroup";
const SCOPE: &str = "jack-ketch.scope";
const CGROUP2_MAGIC: u64 = 0x6367_7270;
const WRAPPER: &str = "echo $$ > \"$0\" 2>/dev/null; exec \"$@\"";

#[derive(Debug)]
pub(crate) struct Cgroup {
    path: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub memory_bytes: u64,
    pub cpu_nanos: u64,
}

impl Cgroup {
    pub fn create(process_id: &str, limits: &ResourceLimits) -> Result<Self, String> {
        Self::create_under(Path::new(ROOT), process_id, limits)
    }

    fn create_under(root: &Path, process_id: &str, limits: &ResourceLimits) -> Result<Self, String> {
        if !is_cgroup2(root) {
            return Err(format!("cgroup v2 not available at {}", root.display()));
        }
        let path = root.join(SCOPE).join(sanitize(process_id));
        std::fs::create_dir_all(&path).map_err(|err| format!("create cgroup {}: {err}", path.display()))?;
        let cgroup = Self { path };
        if let Err(err) = cgroup.apply(limits) {
            cgroup.remove();
            return Err(err);
        }
        Ok(cgroup)
    }

    fn apply(&self, limits: &ResourceLimits) -> Result<(), String> {
        if let Some(bytes) = limits.memory_bytes.filter(|bytes| *bytes > 0) {
            self.write("memory.max", &bytes.to_string())?;
            let _ = self.write("memory.high", &(bytes * 9 / 10).max(1).to_string());
        }
        if let Some(quota) = limits.cpu_quota.filter(|quota| *quota > 0.0) {
            let period: u64 = 100_000;
            let micros = ((quota * period as f64) as u64).max(1_000);
            self.write("cpu.max", &format!("{micros} {period}"))?;
        }
        Ok(())
    }

    fn write(&self, file: &str, value: &str) -> Result<(), String> {
        std::fs::write(self.path.join(file), value).map_err(|err| format!("set {file}: {err}"))
    }

    pub fn wrap(&self, command: &str, args: &[String]) -> (String, Vec<String>) {
        let mut wrapped =
            vec!["-c".to_owned(), WRAPPER.to_owned(), self.path.join("cgroup.procs").display().to_string(), command.to_owned()];
        wrapped.extend(args.iter().cloned());
        ("/bin/sh".to_owned(), wrapped)
    }

    pub fn attach(&self, _pid: u32, _handle: Option<isize>) {}

    pub fn usage(&self) -> Usage {
        let memory_bytes = std::fs::read_to_string(self.path.join("memory.current")).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        let cpu_nanos = stat_value(&self.path.join("cpu.stat"), "usage_usec").map(|usec| usec * 1_000).unwrap_or(0);
        Usage { memory_bytes, cpu_nanos }
    }

    pub fn oom_kills(&self) -> u64 {
        stat_value(&self.path.join("memory.events"), "oom_kill").unwrap_or(0)
    }

    pub fn remove(&self) {
        let _ = std::fs::remove_dir(&self.path);
    }
}

fn stat_value(file: &Path, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(' ')?.trim().parse().ok())
}

#[cfg(target_os = "linux")]
fn is_cgroup2(path: &Path) -> bool {
    rustix::fs::statfs(path).is_ok_and(|stat| stat.f_type as u64 == CGROUP2_MAGIC)
}

#[cfg(not(target_os = "linux"))]
fn is_cgroup2(_path: &Path) -> bool {
    let _ = CGROUP2_MAGIC;
    false
}

fn sanitize(id: &str) -> String {
    let clean: String =
        id.chars().map(|ch| if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-' { ch } else { '_' }).collect();
    if clean.is_empty() { "proc".to_owned() } else { clean }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_ids() {
        assert_eq!(sanitize("proc_AB/../x"), "proc_______x");
        assert_eq!(sanitize(""), "proc");
    }

    #[test]
    fn wrapper_moves_shell_then_execs_command() {
        let cgroup = Cgroup { path: PathBuf::from("/cg/p") };
        let (program, args) = cgroup.wrap("node", &["server.js".into()]);
        assert_eq!(program, "/bin/sh");
        assert_eq!(args, ["-c", WRAPPER, "/cg/p/cgroup.procs", "node", "server.js"]);
    }

    #[test]
    fn non_cgroup_root_is_rejected() {
        let err = Cgroup::create_under(Path::new("/tmp"), "p", &ResourceLimits { memory_bytes: Some(1 << 20), cpu_quota: None });
        assert!(err.is_err_and(|e| e.contains("cgroup v2 not available")));
    }

    #[test]
    fn reads_stat_values() {
        let dir = std::env::temp_dir().join(format!("jk-cgroup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("cpu.stat"), "usage_usec 1500\nuser_usec 1000\n").expect("cpu.stat");
        std::fs::write(dir.join("memory.current"), "4096\n").expect("memory.current");
        std::fs::write(dir.join("memory.events"), "low 0\noom 1\noom_kill 2\n").expect("memory.events");
        let cgroup = Cgroup { path: dir.clone() };
        assert_eq!(cgroup.usage(), Usage { memory_bytes: 4096, cpu_nanos: 1_500_000 });
        assert_eq!(cgroup.oom_kills(), 2);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
