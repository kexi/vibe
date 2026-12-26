//! Lifecycle hook execution and untrusted stdin JSON parsing for vibe.

pub mod hooks;
pub mod stdin;

#[cfg(any(test, feature = "test-util"))]
pub use hooks::FakeHookRunner;
pub use hooks::{
    run_hooks, warn_on_hook_failure, HookEnv, HookOutput, HookRunner, HookTrackerInfo,
    RealHookRunner,
};
#[cfg(any(test, feature = "test-util"))]
pub use stdin::FakeStdin;
pub use stdin::{
    read_stdin_json, read_worktree_hook_name, read_worktree_hook_path, validate_path,
    RealStdinReader, StdinReader, MAX_STDIN_SIZE,
};
