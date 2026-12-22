mod analyze;
mod errors;
mod fixes;
mod tests;
mod text;

pub use analyze::{
    ACTOR_AGENT, ACTOR_AGENT_APPROVAL, ACTOR_USER, CAT_CODE_ERROR, CAT_INVALID_CREDS, CAT_MIGRATION, CAT_MISSING_DEP, CAT_MISSING_ENV,
    CAT_MISSING_FILE, CAT_MISSING_TOOL, CAT_NONE, CAT_OUT_OF_MEMORY, CAT_PERMISSION, CAT_PORT_IN_USE, CAT_SERVICE_DOWN, CAT_START_FAILED,
    CAT_TOOLCHAIN, CAT_UNKNOWN, Input, Line, PortOwner, analyze,
};
pub use errors::{
    ErrLine, ErrorScan, KIND_BROWSER, KIND_COMPILE, KIND_EXCEPTION, KIND_LINT, KIND_LOG, KIND_PANIC, KIND_TEST, extract_errors,
    fingerprints,
};
pub use tests::summarize_tests;
pub use text::strip_ansi;
