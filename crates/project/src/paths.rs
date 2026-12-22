use std::path::{Component, Path, PathBuf};

pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

pub fn canonical(path: &Path) -> PathBuf {
    match jk_paths::canonicalize(path) {
        Ok(resolved) => clean(&resolved),
        Err(_) => clean(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())),
    }
}

pub fn within(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok()
}

pub fn relative(root: &Path, path: &Path) -> Option<PathBuf> {
    path.strip_prefix(root).ok().map(Path::to_path_buf)
}

#[cfg(unix)]
pub fn dev_ino(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
pub fn dev_ino(_path: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn within_matches_go_cases() {
        let cases =
            [("/a/b", "/a/b", true), ("/a/b", "/a/b/c", true), ("/a/b", "/a/bc", false), ("/a/b", "/a", false), ("/a/b", "/x", false)];
        for (root, path, expected) in cases {
            assert_eq!(within(Path::new(root), Path::new(path)), expected, "{root} {path}");
        }
    }

    #[test]
    fn clean_is_lexical() {
        assert_eq!(clean(Path::new("/a/./b/../c/")), PathBuf::from("/a/c"));
        assert_eq!(clean(Path::new("/../x")), PathBuf::from("/x"));
        assert_eq!(clean(Path::new("a/../../b")), PathBuf::from("../b"));
        assert_eq!(clean(Path::new("")), PathBuf::from("."));
    }

    #[test]
    fn canonical_resolves_symlinks_and_tolerates_missing_paths() {
        let base = std::env::temp_dir().join(format!("jk-project-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real")).expect("dir");
        let base = std::fs::canonicalize(&base).expect("canonical base");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("real"), base.join("link")).expect("symlink");
            assert_eq!(canonical(&base.join("link")), base.join("real"));
        }
        assert_eq!(canonical(&base.join("missing/../gone")), base.join("gone"));
        std::fs::remove_dir_all(base).expect("cleanup");
    }
}
