use std::path::{Path, PathBuf};

const BIN: &str = if cfg!(windows) { "jack-ketch.exe" } else { "jack-ketch" };

fn is_cli(path: &Path) -> bool {
    path.file_stem().is_some_and(|s| s == "jack-ketch")
}

fn unstable(path: &Path) -> bool {
    let temp = std::env::temp_dir();
    path.starts_with(&temp) || path.components().any(|c| c.as_os_str() == "go-build")
}

fn on_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(BIN)).find(|c| c.is_file())
}

pub fn resolve(portable: bool) -> Result<String, String> {
    if portable {
        return Ok("jack-ketch".into());
    }
    if let Ok(value) = std::env::var("JACK_KETCH_BIN")
        && !value.is_empty()
    {
        return Ok(value);
    }
    let me = std::env::current_exe().ok();
    let me_is_cli = me.as_deref().is_some_and(is_cli);
    if let Some(found) = on_path() {
        let same = me.as_ref().is_some_and(|m| std::fs::canonicalize(m).ok() == std::fs::canonicalize(&found).ok());
        if !me_is_cli || same {
            return Ok(found.display().to_string());
        }
    }
    if let Some(me) = &me {
        if me_is_cli {
            if unstable(me) {
                return Err(format!(
                    "refusing to write the temporary build path {} into agent configs; install jack-ketch first or set JACK_KETCH_BIN",
                    me.display()
                ));
            }
            return Ok(me.display().to_string());
        }
        if let Some(sibling) = me.parent().map(|d| d.join(BIN)).filter(|p| p.is_file()) {
            return Ok(sibling.display().to_string());
        }
    }
    Err("cannot locate the jack-ketch binary; put it on PATH or set JACK_KETCH_BIN".into())
}

pub fn found(command: &str) -> bool {
    if command.is_empty() {
        return false;
    }
    let path = Path::new(command);
    if path.is_absolute() {
        return path.is_file();
    }
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(command).is_file()))
}
