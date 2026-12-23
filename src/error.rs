//! Error and control-flow types shared by the shell.

use std::fmt;
use std::io;

/// Non-local control flow produced by shell builtins.
///
/// These values are ordinary `Error` variants internally so that `exit`,
/// `return`, `break`, and `continue` can unwind through nested command
/// execution without platform-specific `longjmp` tricks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Terminate the current shell process with the given status.
    Exit(i32),
    /// Return from the current function or sourced file.
    Return(i32),
    /// Break out of `n` enclosing loops.
    Break(u32),
    /// Continue with the next iteration of the `n`-th enclosing loop.
    Continue(u32),
}

/// Errors that can occur while parsing or executing shell input.
#[derive(Debug)]
pub enum Error {
    /// A syntax error in complete input.
    Syntax(String),
    /// Input ended before a construct was complete. Interactive front ends
    /// use this to request a continuation line.
    Incomplete(String),
    /// An operating-system I/O error.
    Io(io::Error),
    /// A runtime or expansion error that does not abort the shell.
    Message(String),
    /// The current command was interrupted (for example by Ctrl-C).
    Interrupted,
    /// A builtin requested a non-local transfer of control.
    Control(Control),
}

impl Error {
    /// Create a syntax error with a message.
    pub fn syntax(message: impl Into<String>) -> Self {
        Self::Syntax(message.into())
    }

    /// Create a runtime message.
    pub fn message(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }

    /// The status this error should produce when it reaches a command
    /// boundary. Message errors use the conventional shell status `1`.
    pub fn status(&self) -> i32 {
        match self {
            Self::Syntax(_) | Self::Incomplete(_) => 2,
            Self::Io(_) | Self::Message(_) => 1,
            Self::Interrupted => 130,
            Self::Control(Control::Exit(code)) | Self::Control(Control::Return(code)) => *code,
            Self::Control(Control::Break(_)) | Self::Control(Control::Continue(_)) => 0,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => write!(f, "syntax error: {message}"),
            Self::Incomplete(message) => write!(f, "unexpected end of input: {message}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Message(message) => write!(f, "{message}"),
            Self::Interrupted => write!(f, "interrupted"),
            Self::Control(Control::Exit(code)) => write!(f, "exit with status {code}"),
            Self::Control(Control::Return(code)) => write!(f, "return with status {code}"),
            Self::Control(Control::Break(count)) => write!(f, "break {count}"),
            Self::Control(Control::Continue(count)) => write!(f, "continue {count}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;
