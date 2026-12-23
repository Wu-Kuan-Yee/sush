//! Sush is a compact, portable command shell.
//!
//! The crate is split into small modules so that syntax, expansion, and
//! execution can be tested independently and reused by the interactive and
//! non-interactive front ends.

pub mod arith;
pub mod ast;
pub mod builtins;
pub mod error;
pub mod executor;
pub mod expand;
pub mod glob;
pub mod io;
pub mod jobs;
pub mod lexer;
pub mod lineedit;
pub mod parser;
pub mod platform;
pub mod shell;

/// The version of this Sush build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
