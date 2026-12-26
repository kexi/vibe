//! Shell escaping, dialect formatting, wrappers, and completion scripts for vibe.

pub mod completion;
pub mod shell;

pub use shell::{
    detect_shell, escape_shell_path, format_cd_for, shell_escape, shell_function, EvalDialect,
    ShellName, EVAL_DIALECT_FLAG, NU_CD_SENTINEL,
};
