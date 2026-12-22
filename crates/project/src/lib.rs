pub mod git;
mod nesting;
mod paths;
mod resolve;

pub use nesting::{AppRef, AppStatus, NestedApp, Placement, absolute_workdir, classify_apps, find_parent, relative_workdir};
pub use paths::{canonical, clean, dev_ino, relative, within};
pub use resolve::{AppDirs, Located, NoApps, Resolution, ResolveError, Resolver, workspace_root};
