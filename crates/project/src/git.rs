use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jk_store::Fingerprint;

use crate::paths::clean;

const GIT_TIMEOUT: Duration = Duration::from_secs(3);

pub fn toplevel(start: &Path) -> Option<PathBuf> {
    start.ancestors().find(|dir| dir.join(".git").exists()).map(Path::to_path_buf)
}

pub fn find_git_dir(root: &Path) -> Option<PathBuf> {
    root.ancestors().map(|dir| dir.join(".git")).find(|candidate| std::fs::symlink_metadata(candidate).is_ok())
}

pub fn common_dir(git_dir: &Path) -> PathBuf {
    let Ok(meta) = std::fs::metadata(git_dir) else { return git_dir.to_path_buf() };
    if meta.is_dir() {
        return git_dir.to_path_buf();
    }
    let Ok(text) = std::fs::read_to_string(git_dir) else { return git_dir.to_path_buf() };
    let Some(target) = text.lines().find_map(|line| line.strip_prefix("gitdir:")).map(str::trim).filter(|target| !target.is_empty()) else {
        return git_dir.to_path_buf();
    };
    let target = Path::new(target);
    let target = if target.is_absolute() { clean(target) } else { clean(&git_dir.parent().unwrap_or(Path::new("/")).join(target)) };
    match target.parent() {
        Some(worktrees) if worktrees.file_name().is_some_and(|name| name == "worktrees") => {
            worktrees.parent().map_or(target.clone(), Path::to_path_buf)
        }
        _ => target,
    }
}

pub fn is_worktree(git_dir: &Path) -> bool {
    std::fs::metadata(git_dir).is_ok_and(|meta| !meta.is_dir())
}

pub fn probe(dir: &Path) -> Option<(PathBuf, bool)> {
    let git_dir = find_git_dir(dir)?;
    Some((common_dir(&git_dir), is_worktree(&git_dir)))
}

pub fn fingerprints(dir: &Path) -> Vec<Fingerprint> {
    let roots: Vec<String> = git(dir, &["rev-list", "--max-parents=0", "HEAD"])
        .map(|out| out.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default();
    let mut remotes: Vec<String> = Vec::new();
    for remote in git(dir, &["remote", "-v"])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter_map(normalize_remote)
    {
        if !remotes.contains(&remote) {
            remotes.push(remote);
        }
    }
    let weak = roots.is_empty();
    roots
        .into_iter()
        .map(|value| Fingerprint { kind: "root_commit".into(), value, weak })
        .chain(remotes.into_iter().map(|value| Fingerprint { kind: "remote".into(), value, weak }))
        .collect()
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut child =
        Command::new("git").args(args).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(out)
}

pub fn normalize_remote(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    match text.split_once("://") {
        Some((_, rest)) => normalize_url(rest),
        None => normalize_scp(text),
    }
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty() && !segment.contains('@') && !segment.contains([' ', '\t', '\n'])
}

fn normalize_scp(text: &str) -> Option<String> {
    let colon = text.find(':')?;
    if text.find('/').is_some_and(|slash| slash < colon) {
        return None;
    }
    let after_user = text.rfind('@').map_or(text, |at| &text[at + 1..]);
    let slashed = after_user.replacen(':', "/", 1);
    let trimmed = slashed.strip_suffix(".git").unwrap_or(&slashed).trim_matches('/');
    let mut parts = trimmed.split('/');
    let host = parts.next()?.trim().to_lowercase();
    if host.len() < 2 || host.contains('@') || host.contains([' ', '\t', '\n', '/', ':']) {
        return None;
    }
    let rest: Vec<&str> = parts.map(str::trim).collect();
    if rest.is_empty() || !rest.iter().all(|segment| valid_segment(segment)) {
        return None;
    }
    Some(format!("{host}/{}", rest.join("/")))
}

fn normalize_url(rest: &str) -> Option<String> {
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host_port = authority.rfind('@').map_or(authority, |at| &authority[at + 1..]);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split_once(']').map(|(host, _)| host)?
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.to_lowercase();
    let path = path.split(['?', '#']).next().unwrap_or("").trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() || !path.split('/').all(valid_segment) {
        return None;
    }
    Some(format!("{host}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_the_go_test_cases() {
        let cases = [
            ("git@github.com:owner/repo.git", Some("github.com/owner/repo")),
            ("ssh://git@github.com/owner/repo.git", Some("github.com/owner/repo")),
            ("https://user:pass@github.com/o/r.git", Some("github.com/o/r")),
            ("git@gitlab.com:group/sub/repo.git", Some("gitlab.com/group/sub/repo")),
            ("https://GitHub.com:443/Owner/Repo", Some("github.com/Owner/Repo")),
            ("", None),
            ("justahost", None),
            ("https://github.com/", None),
            ("git@host:a b/repo", None),
            ("/srv/git/shop", None),
            ("../shop", None),
            ("./a:b/c", None),
            ("C:/repos/shop", None),
            ("github.com:acme/shop", Some("github.com/acme/shop")),
        ];
        for (raw, expected) in cases {
            assert_eq!(normalize_remote(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn arbitrary_input_never_panics() {
        for raw in ["::::", "@@@", "a://", "://x", "[::1", "https://[::1]:8/x/y.git", "x:@y", "\u{1F600}:a/b"] {
            let _ = normalize_remote(raw);
        }
        assert_eq!(normalize_remote("https://[::1]:8/x/y.git").as_deref(), Some("::1/x/y"));
    }

    #[test]
    fn finds_git_dir_walking_up() {
        let base = std::env::temp_dir().join(format!("jk-git-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("repo/.git")).expect("git dir");
        std::fs::create_dir_all(base.join("repo/a/b")).expect("sub");
        std::fs::create_dir_all(base.join("plain")).expect("plain");
        assert_eq!(find_git_dir(&base.join("repo/a/b")), Some(base.join("repo/.git")));
        assert_eq!(toplevel(&base.join("repo/a/b")), Some(base.join("repo")));
        assert_eq!(common_dir(&base.join("repo/.git")), base.join("repo/.git"));
        assert!(!is_worktree(&base.join("repo/.git")));
        std::fs::remove_dir_all(base).expect("cleanup");
    }

    #[test]
    fn gitdir_files_point_at_the_main_repository() {
        let base = std::env::temp_dir().join(format!("jk-git-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("main/.git/worktrees/feature")).expect("main");
        std::fs::create_dir_all(base.join("feature")).expect("worktree");
        std::fs::write(base.join("feature/.git"), "gitdir: ../main/.git/worktrees/feature\n").expect("gitdir file");
        assert_eq!(common_dir(&base.join("feature/.git")), base.join("main/.git"));
        assert!(is_worktree(&base.join("feature/.git")));
        std::fs::create_dir_all(base.join("sub")).expect("submodule");
        std::fs::write(base.join("sub/.git"), format!("gitdir: {}\n", base.join("main/.git/modules/sub").display())).expect("module file");
        assert_eq!(common_dir(&base.join("sub/.git")), base.join("main/.git/modules/sub"));
        std::fs::remove_dir_all(base).expect("cleanup");
    }
}
