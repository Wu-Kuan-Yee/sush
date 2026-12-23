//! Sush is a compact, portable command shell.
//!
//! The crate is split into small modules so that syntax, expansion, and
//! execution can be tested independently and reused by the interactive and
//! non-interactive front ends.

pub mod arith;
pub mod ast;
pub mod error;
pub mod glob;
pub mod io;
pub mod lexer;
pub mod parser;
pub mod platform;

/// The version of this Sush build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
