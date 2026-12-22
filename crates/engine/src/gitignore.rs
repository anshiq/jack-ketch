use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jk_proto::engine::{GitignoreStatus, IgnoreEntry};

const HEADER: &str = "# jack-ketch";
const GIT_TIMEOUT: Duration = Duration::from_secs(3);
const EXAMPLE_SUFFIXES: [&str; 5] = [".example", ".sample", ".template", ".dist", ".defaults"];

fn git(dir: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut child =
        Command::new("git").args(args).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = Instant::now() + GIT_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                }
                return Some((status.success(), out.trim().to_owned()));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn git_root(dir: &Path) -> Option<PathBuf> {
    git(dir, &["rev-parse", "--show-toplevel"]).filter(|(ok, out)| *ok && !out.is_empty()).map(|(_, out)| PathBuf::from(out))
}

fn ignored(root: &Path, rel: &str) -> bool {
    git(root, &["check-ignore", "-q", "--no-index", rel]).is_some_and(|(ok, _)| ok)
}

fn tracked(root: &Path, rel: &str) -> bool {
    git(root, &["ls-files", "--", rel]).is_some_and(|(ok, out)| ok && !out.is_empty())
}

fn is_example_env(name: &str) -> bool {
    let lower = Path::new(name).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    EXAMPLE_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix)) || lower.starts_with("example.") || lower.contains(".example.")
}

fn clean_rel(file: &str) -> String {
    let normalized = file.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "env" => 0,
        "state" => 1,
        "skill" => 2,
        _ => 3,
    }
}

pub fn check(workspace: &Path, env_files: &[String], dismissed: &[String]) -> GitignoreStatus {
    let mut status = GitignoreStatus::default();
    let Some(root) = git_root(workspace) else { return status };
    status.repo = true;
    status.repo_root = root.display().to_string();
    status.gitignore = root.join(".gitignore").display().to_string();
    status.dismissed = dismissed.to_vec();
    let skip: HashSet<&str> = dismissed.iter().map(String::as_str).collect();
    let mut candidates = vec![IgnoreEntry {
        path: ".jack-ketch/".into(),
        kind: "state".into(),
        reason: "jack-ketch local state (audit log, log archive)".into(),
        exists: false,
    }];
    for file in env_files {
        let file = clean_rel(file);
        if file == "." || is_example_env(&file) || file.starts_with("../") || Path::new(&file).is_absolute() {
            continue;
        }
        candidates.push(IgnoreEntry {
            path: file,
            kind: "env".into(),
            reason: "env file loaded by a saved app; usually holds secrets".into(),
            exists: false,
        });
    }
    let mut seen = HashSet::new();
    for mut candidate in candidates {
        let absolute = workspace.join(candidate.path.trim_end_matches('/'));
        let Ok(rel) = absolute.strip_prefix(&root) else { continue };
        let mut rel = rel.to_string_lossy().replace('\\', "/");
        if candidate.path.ends_with('/') {
            rel.push('/');
        }
        if skip.contains(rel.as_str()) || !seen.insert(rel.clone()) {
            continue;
        }
        candidate.exists = absolute.exists();
        if candidate.kind != "state" && !candidate.exists {
            continue;
        }
        let bare = rel.trim_end_matches('/');
        if ignored(&root, bare) {
            continue;
        }
        if candidate.exists && tracked(&root, bare) {
            status.tracked.push(rel.clone());
        }
        candidate.path = rel;
        status.missing.push(candidate);
    }
    status.missing.sort_by_key(|entry| kind_rank(&entry.kind));
    if !status.missing.is_empty() {
        let paths: Vec<&str> = status.missing.iter().map(|m| m.path.as_str()).collect();
        status.suggestion = format!(
            "Ask the user whether to add these to .gitignore so git does not track jack-ketch files: {}. On yes call update_gitignore; on no call update_gitignore(action=\"dismiss\") so they are not suggested again.",
            paths.join(", ")
        );
        if !status.tracked.is_empty() {
            status.suggestion.push_str(&format!(
                " Already committed (ignoring alone will not untrack them; the user can run git rm --cached on them): {}.",
                status.tracked.join(", ")
            ));
        }
    }
    status
}

pub fn append(repo_root: &Path, entries: &[String]) -> std::io::Result<Vec<String>> {
    let path = repo_root.join(".gitignore");
    let data = match std::fs::read_to_string(&path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let mut have: HashSet<String> = data.lines().map(|line| line.trim().to_owned()).collect();
    let mut added = Vec::new();
    for entry in entries {
        let entry = entry.trim().replace('\\', "/");
        if entry.is_empty() || entry.starts_with('#') || entry.contains('\n') || entry.starts_with("../") {
            continue;
        }
        let line = if entry.starts_with('/') || entry.starts_with('*') { entry.clone() } else { format!("/{entry}") };
        let bare = entry.trim_end_matches('/');
        if have.contains(&line) || have.contains(&entry) || have.contains(bare) || have.contains(&format!("/{bare}")) {
            continue;
        }
        have.insert(line.clone());
        added.push(line);
    }
    if added.is_empty() {
        return Ok(added);
    }
    let mut out = data.clone();
    if !data.is_empty() && !data.ends_with('\n') {
        out.push('\n');
    }
    if !data.lines().any(|line| line.trim() == HEADER) {
        if !data.is_empty() {
            out.push('\n');
        }
        out.push_str(HEADER);
        out.push('\n');
    }
    for line in &added {
        out.push_str(line);
        out.push('\n');
    }
    std::fs::write(path, out)?;
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_rooted_entries_once() {
        let dir = std::env::temp_dir().join(format!("jk-gitignore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join(".gitignore"), "node_modules").expect("write");
        let added = append(&dir, &[".env".into(), ".jack-ketch/".into(), "node_modules".into(), "../x".into()]).expect("append");
        assert_eq!(added, ["/.env", "/.jack-ketch/"]);
        assert!(append(&dir, &[".env".into()]).expect("again").is_empty());
        assert_eq!(std::fs::read_to_string(dir.join(".gitignore")).expect("read"), "node_modules\n\n# jack-ketch\n/.env\n/.jack-ketch/\n");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(is_example_env("config/.env.example") && is_example_env("example.env") && !is_example_env(".env.local"));
        assert_eq!(clean_rel("./a/../b/.env"), "b/.env");
    }
}
