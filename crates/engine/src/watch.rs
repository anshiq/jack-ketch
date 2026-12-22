use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use jk_config::{App, Watch};
use notify::event::{EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::workspace::WorkspaceRuntime;

const MAX_WATCHED_DIRS: usize = 4096;
const MAX_REPORTED: usize = 20;

const IGNORED_DIRS: [&str; 33] = [
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    ".jack-ketch",
    "dist",
    "build",
    "target",
    "out",
    "bin",
    "obj",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    "vendor",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".cache",
    "coverage",
    ".idea",
    ".vscode",
    ".gradle",
    ".parcel-cache",
    ".angular",
    ".expo",
    ".dart_tool",
    "tmp",
];

const IGNORED_FILES: [&str; 18] = [
    "*.log",
    "*.swp",
    "*.swo",
    "*.swx",
    "*~",
    ".#*",
    "#*#",
    "*.tmp",
    "*.temp",
    ".DS_Store",
    "4913",
    "*.pid",
    "*.lock",
    "*.sqlite-journal",
    "*.db-journal",
    "*.db-wal",
    "*.db-shm",
    "*.pyc",
];

pub fn glob_match(pattern: &str, name: &str) -> bool {
    fn class(pattern: &[char], c: char) -> Option<(bool, usize)> {
        let mut index = 1;
        let negate = pattern.get(index).is_some_and(|p| *p == '^' || *p == '!');
        if negate {
            index += 1;
        }
        let mut matched = false;
        let mut first = true;
        while index < pattern.len() && (first || pattern[index] != ']') {
            first = false;
            let low = pattern[index];
            if index + 2 < pattern.len() && pattern[index + 1] == '-' && pattern[index + 2] != ']' {
                if low <= c && c <= pattern[index + 2] {
                    matched = true;
                }
                index += 3;
            } else {
                if low == c {
                    matched = true;
                }
                index += 1;
            }
        }
        (index < pattern.len()).then_some((matched != negate, index + 1))
    }
    fn go(pattern: &[char], name: &[char]) -> bool {
        match pattern.first() {
            None => name.is_empty(),
            Some('*') => (0..=name.len()).take_while(|i| *i == 0 || name[i - 1] != '/').any(|i| go(&pattern[1..], &name[i..])),
            Some('?') => name.first().is_some_and(|c| *c != '/') && go(&pattern[1..], &name[1..]),
            Some('[') => match (name.first(), class(pattern, name.first().copied().unwrap_or('\0'))) {
                (Some(_), Some((true, next))) => go(&pattern[next..], &name[1..]),
                _ => false,
            },
            Some('\\') if pattern.len() > 1 => name.first() == Some(&pattern[1]) && go(&pattern[2..], &name[1..]),
            Some(c) => name.first() == Some(c) && go(&pattern[1..], &name[1..]),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    go(&pattern, &name)
}

fn base_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn watch_key(base: &Path, watch: &Watch) -> String {
    json!({"base": base, "paths": watch.paths, "ignore": watch.ignore, "debounce": watch.debounce().as_millis() as u64}).to_string()
}

struct Rules {
    base: PathBuf,
    ignore: Vec<String>,
    trees: Vec<PathBuf>,
    files: BTreeSet<PathBuf>,
}

impl Rules {
    fn rel(&self, path: &Path) -> String {
        path.strip_prefix(&self.base)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().into_owned())
    }

    fn user_ignored(&self, path: &Path) -> bool {
        let rel = self.rel(path);
        let base = base_name(path);
        self.ignore.iter().any(|glob| {
            let glob = glob.replace('\\', "/");
            let glob = glob.strip_prefix("./").unwrap_or(&glob);
            if !glob.contains('/') {
                return glob_match(glob, &base);
            }
            let glob = glob.strip_prefix("**/").unwrap_or(glob);
            if glob_match(glob, &rel) {
                return true;
            }
            glob.strip_suffix("/**").is_some_and(|dir| rel == dir || rel.starts_with(&format!("{dir}/")))
        })
    }

    fn ignored_dir(&self, path: &Path) -> bool {
        IGNORED_DIRS.contains(&base_name(path).as_str()) || self.user_ignored(path)
    }

    fn under_tree(&self, path: &Path) -> bool {
        self.trees.iter().any(|tree| path.starts_with(tree))
    }

    fn relevant(&self, path: &Path) -> bool {
        if self.files.contains(path) {
            return true;
        }
        if !self.under_tree(path) {
            return false;
        }
        let mut dir = path.parent();
        while let Some(current) = dir.filter(|d| self.under_tree(d)) {
            if IGNORED_DIRS.contains(&base_name(current).as_str()) && !self.trees.iter().any(|t| t == current) {
                return false;
            }
            dir = current.parent();
        }
        let base = base_name(path);
        !IGNORED_FILES.iter().any(|glob| glob_match(glob, &base)) && !self.user_ignored(path)
    }
}

struct Tracker {
    watcher: RecommendedWatcher,
    dirs: BTreeSet<PathBuf>,
}

impl Tracker {
    fn add_dir(&mut self, dir: &Path) {
        if self.dirs.contains(dir) || self.dirs.len() >= MAX_WATCHED_DIRS {
            return;
        }
        if self.watcher.watch(dir, RecursiveMode::NonRecursive).is_ok() {
            self.dirs.insert(dir.to_path_buf());
        }
    }

    fn add_tree(&mut self, root: &Path, rules: &Rules) {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if self.dirs.len() >= MAX_WATCHED_DIRS {
                return;
            }
            if dir != root && rules.ignored_dir(&dir) {
                continue;
            }
            self.add_dir(&dir);
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            let mut children: Vec<PathBuf> =
                entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
            children.sort();
            stack.extend(children.into_iter().rev());
        }
    }
}

struct AppWatcher {
    key: String,
    tracker: Arc<Mutex<Tracker>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
pub struct WatchSet {
    apps: Mutex<HashMap<String, AppWatcher>>,
}

impl WatchSet {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, AppWatcher>> {
        self.apps.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn stop_all(&self) {
        for (_, watcher) in self.lock().drain() {
            watcher.task.abort();
        }
    }

    pub fn watched(&self) -> BTreeMap<String, Vec<String>> {
        self.lock()
            .iter()
            .map(|(name, w)| {
                let tracker = w.tracker.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                (name.clone(), tracker.dirs.iter().map(|d| d.display().to_string()).collect())
            })
            .collect()
    }
}

fn app_base(workspace: &Path, app: &App) -> PathBuf {
    match app.workdir() {
        "" => workspace.to_path_buf(),
        dir if Path::new(dir).is_absolute() => PathBuf::from(dir),
        dir => workspace.join(dir),
    }
}

fn start(workspace: &Arc<WorkspaceRuntime>, name: &str, app: &App, watch: &Watch) -> Result<AppWatcher, String> {
    let base = app_base(workspace.path(), app);
    let (sender, mut receiver) = mpsc::unbounded_channel::<notify::Event>();
    let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        if let Ok(event) = result {
            let _ = sender.send(event);
        }
    })
    .map_err(|err| err.to_string())?;
    let mut rules = Rules { base: base.clone(), ignore: watch.ignore.clone(), trees: Vec::new(), files: BTreeSet::new() };
    let mut tracker = Tracker { watcher, dirs: BTreeSet::new() };
    for rel in &watch.paths {
        let target = base.join(rel);
        match std::fs::metadata(&target) {
            Ok(meta) if meta.is_dir() => rules.trees.push(target),
            Ok(_) => {
                rules.files.insert(target);
            }
            Err(_) => tracing::warn!(app = name, path = %target.display(), "watch path not found"),
        }
    }
    for tree in rules.trees.clone() {
        tracker.add_tree(&tree, &rules);
    }
    for file in rules.files.clone() {
        if let Some(parent) = file.parent() {
            tracker.add_dir(parent);
        }
    }
    if tracker.dirs.is_empty() {
        return Err("no watch path exists".into());
    }
    let tracker = Arc::new(Mutex::new(tracker));
    let shared = Arc::clone(&tracker);
    let owner: Weak<WorkspaceRuntime> = Arc::downgrade(workspace);
    let debounce = watch.debounce();
    let app_name = name.to_owned();
    let task = tokio::spawn(async move {
        let mut pending: BTreeSet<String> = BTreeSet::new();
        let mut deadline: Option<tokio::time::Instant> = None;
        loop {
            let event = match deadline {
                Some(at) => tokio::select! {
                    event = receiver.recv() => event,
                    () = tokio::time::sleep_until(at) => {
                        deadline = None;
                        let changed: Vec<String> = std::mem::take(&mut pending).into_iter().collect();
                        let Some(workspace) = owner.upgrade() else { return };
                        fire(&workspace, &app_name, changed).await;
                        continue;
                    }
                },
                None => receiver.recv().await,
            };
            let Some(event) = event else { return };
            if matches!(event.kind, EventKind::Modify(ModifyKind::Metadata(_)) | EventKind::Access(_)) {
                continue;
            }
            for path in event.paths {
                if matches!(event.kind, EventKind::Create(_)) && path.is_dir() {
                    if rules.under_tree(&path) && !rules.ignored_dir(&path) {
                        shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).add_tree(&path, &rules);
                    }
                    continue;
                }
                if rules.relevant(&path) {
                    pending.insert(rules.rel(&path));
                    deadline = Some(tokio::time::Instant::now() + debounce);
                }
            }
        }
    });
    Ok(AppWatcher { key: watch_key(&base, watch), tracker, task })
}

async fn fire(workspace: &WorkspaceRuntime, app: &str, changed: Vec<String>) {
    let count = changed.len();
    let reported: Vec<String> = changed.into_iter().take(MAX_REPORTED).collect();
    let extra = serde_json::Map::from_iter([("changed".to_owned(), json!(reported)), ("changedCount".to_owned(), json!(count))]);
    let restarted = workspace.restart_app(app, true, "watch", extra).await;
    if restarted > 0 {
        tracing::info!(app, processes = restarted, changed = count, "restarted after file change");
    }
}

pub fn sync(workspace: &Arc<WorkspaceRuntime>) {
    let wanted: BTreeMap<String, (App, Watch)> = workspace
        .resolved()
        .map(|resolved| {
            resolved
                .apps
                .into_iter()
                .filter_map(|(name, app)| app.watch.clone().filter(Watch::is_enabled).map(|watch| (name, (app, watch))))
                .collect()
        })
        .unwrap_or_default();
    let mut apps = workspace.watch.lock();
    apps.retain(|name, watcher| {
        let keep = wanted.get(name).is_some_and(|(app, watch)| watcher.key == watch_key(&app_base(workspace.path(), app), watch));
        if !keep {
            watcher.task.abort();
        }
        keep
    });
    for (name, (app, watch)) in wanted {
        if apps.contains_key(&name) {
            continue;
        }
        match start(workspace, &name, &app, &watch) {
            Ok(watcher) => {
                apps.insert(name, watcher);
            }
            Err(err) => tracing::warn!(app = %name, %err, "file watch disabled"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_follow_go_filepath_match() {
        assert!(glob_match("*.log", "app.log") && !glob_match("*.log", "dir/app.log"));
        assert!(
            glob_match("#*#", "#scratch#") && glob_match("?.txt", "a.txt") && glob_match("[a-c]x", "bx") && !glob_match("[^a-c]x", "bx")
        );
        assert!(glob_match("src/*.ts", "src/a.ts") && !glob_match("src/*.ts", "src/x/a.ts"));
        let rules = Rules {
            base: "/w".into(),
            ignore: vec!["generated/**".into(), "*.snap".into()],
            trees: vec!["/w/src".into()],
            files: BTreeSet::from(["/w/.env".into()]),
        };
        assert!(rules.relevant(Path::new("/w/src/main.rs")));
        assert!(rules.relevant(Path::new("/w/.env")));
        assert!(!rules.relevant(Path::new("/w/src/node_modules/x.js")));
        assert!(!rules.relevant(Path::new("/w/src/app.log")));
        assert!(!rules.relevant(Path::new("/w/src/a.snap")));
        assert!(!rules.relevant(Path::new("/w/other/x.rs")));
        assert!(rules.user_ignored(Path::new("/w/generated/x/y.rs")));
    }
}
