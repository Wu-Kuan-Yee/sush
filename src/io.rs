//! Portable standard-stream handling and redirection planning.
//!
//! A [`ShellIo`] describes where file descriptors 0, 1, and 2 of a command
//! point. File targets are shared handles, so `&>` and `2>&1` produce true
//! shared-offset output on every platform without platform-specific `dup2`
//! calls in the main shell. Subprocesses receive the corresponding standard
//! handles, duplicating inherited descriptors through [`crate::platform`]
//! when a redirection needs it.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::ast::Redirect;
use crate::error::{Error, Result};
use crate::lexer::RedirectOp;
use crate::platform;

/// The three standard file descriptors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdFd {
    /// Standard input (descriptor 0).
    Stdin,
    /// Standard output (descriptor 1).
    Stdout,
    /// Standard error (descriptor 2).
    Stderr,
}

impl StdFd {
    /// Return the operating-system descriptor number.
    pub fn number(self) -> i32 {
        match self {
            Self::Stdin => 0,
            Self::Stdout => 1,
            Self::Stderr => 2,
        }
    }

    /// Convert a descriptor number into a standard descriptor.
    pub fn from_number(fd: u32) -> Option<Self> {
        match fd {
            0 => Some(Self::Stdin),
            1 => Some(Self::Stdout),
            2 => Some(Self::Stderr),
            _ => None,
        }
    }
}

/// Where one standard stream points.
#[derive(Clone, Debug)]
pub enum FdTarget {
    /// Inherit the shell's own stream for the given standard descriptor.
    Inherit(StdFd),
    /// Use an open file. Clones share the file offset.
    File(Arc<File>),
}

/// A complete description of a command's standard streams.
#[derive(Clone, Debug)]
pub struct ShellIo {
    /// Standard input target.
    pub stdin: FdTarget,
    /// Standard output target.
    pub stdout: FdTarget,
    /// Standard error target.
    pub stderr: FdTarget,
}

impl Default for ShellIo {
    fn default() -> Self {
        Self::inherit()
    }
}

impl ShellIo {
    /// Return an I/O set that inherits the current process's streams.
    pub fn inherit() -> Self {
        Self {
            stdin: FdTarget::Inherit(StdFd::Stdin),
            stdout: FdTarget::Inherit(StdFd::Stdout),
            stderr: FdTarget::Inherit(StdFd::Stderr),
        }
    }

    /// Build a reader for standard input.
    pub fn stdin(&self) -> Result<Box<dyn Read>> {
        match &self.stdin {
            FdTarget::File(file) => Ok(Box::new(file.try_clone()?)),
            FdTarget::Inherit(StdFd::Stdin) => {
                #[cfg(any(unix, windows))]
                {
                    Ok(Box::new(InheritedStdin))
                }
                #[cfg(not(any(unix, windows)))]
                {
                    Ok(Box::new(io::stdin()))
                }
            }
            FdTarget::Inherit(_) => Err(Error::message(
                "standard input inherits a descriptor that cannot be read",
            )),
        }
    }

    /// Build a writer for standard output.
    pub fn stdout(&self) -> Result<Box<dyn Write>> {
        match &self.stdout {
            FdTarget::File(file) => Ok(Box::new(file.try_clone()?)),
            FdTarget::Inherit(StdFd::Stdout) => Ok(Box::new(io::stdout())),
            FdTarget::Inherit(StdFd::Stderr) => Ok(Box::new(io::stderr())),
            FdTarget::Inherit(StdFd::Stdin) => Err(Error::message(
                "standard output inherits a descriptor that cannot be written",
            )),
        }
    }

    /// Build a writer for standard error.
    pub fn stderr(&self) -> Result<Box<dyn Write>> {
        match &self.stderr {
            FdTarget::File(file) => Ok(Box::new(file.try_clone()?)),
            FdTarget::Inherit(StdFd::Stderr) => Ok(Box::new(io::stderr())),
            FdTarget::Inherit(StdFd::Stdout) => Ok(Box::new(io::stdout())),
            FdTarget::Inherit(StdFd::Stdin) => Err(Error::message(
                "standard error inherits a descriptor that cannot be written",
            )),
        }
    }

    /// Make the standard streams of `command` match this I/O set.
    pub fn apply_to_command(&self, command: &mut Command) -> Result<()> {
        apply_target(command, StdFd::Stdin, &self.stdin)?;
        apply_target(command, StdFd::Stdout, &self.stdout)?;
        apply_target(command, StdFd::Stderr, &self.stderr)?;
        Ok(())
    }

    /// Apply redirections in source order.
    ///
    /// Targets must already be expanded. Duplicating a descriptor copies the
    /// current target of the source descriptor, matching shell semantics for
    /// left-to-right redirection processing.
    pub fn apply_redirects(&mut self, redirects: &[ResolvedRedirect]) -> Result<()> {
        for redirect in redirects {
            match redirect.kind {
                RedirectOp::Input => {
                    if redirect.fd > 2 {
                        return Err(unsupported_fd(redirect.fd));
                    }
                    let file = open_input(&redirect.target)?;
                    self.set_target(redirect.fd, FdTarget::File(Arc::new(file)))?;
                }
                RedirectOp::Output => {
                    if redirect.fd > 2 {
                        return Err(unsupported_fd(redirect.fd));
                    }
                    let file = open_output(&redirect.target, false)?;
                    self.set_target(redirect.fd, FdTarget::File(Arc::new(file)))?;
                }
                RedirectOp::Append => {
                    if redirect.fd > 2 {
                        return Err(unsupported_fd(redirect.fd));
                    }
                    let file = open_output(&redirect.target, true)?;
                    self.set_target(redirect.fd, FdTarget::File(Arc::new(file)))?;
                }
                RedirectOp::Both => {
                    let file = open_output(&redirect.target, false)?;
                    let file = Arc::new(file);
                    self.set_target(1, FdTarget::File(file.clone()))?;
                    self.set_target(2, FdTarget::File(file))?;
                }
                RedirectOp::BothAppend => {
                    let file = open_output(&redirect.target, true)?;
                    let file = Arc::new(file);
                    self.set_target(1, FdTarget::File(file.clone()))?;
                    self.set_target(2, FdTarget::File(file))?;
                }
                RedirectOp::DupIn | RedirectOp::DupOut => {
                    if redirect.fd > 2 {
                        return Err(unsupported_fd(redirect.fd));
                    }
                    let source = redirect.target.trim();
                    if source == "-" {
                        return Err(Error::message("closing file descriptors is not supported"));
                    }
                    let source_fd: u32 = source.parse().map_err(|_| {
                        Error::message(format!(
                            "redirection target `{}` is not a file descriptor",
                            redirect.target
                        ))
                    })?;
                    let target = self.target(source_fd).ok_or_else(|| {
                        Error::message(format!(
                            "file descriptor {source_fd} is not available for duplication"
                        ))
                    })?;
                    self.set_target(redirect.fd, target)?;
                }
            }
        }
        Ok(())
    }

    fn target(&self, fd: u32) -> Option<FdTarget> {
        match fd {
            0 => Some(self.stdin.clone()),
            1 => Some(self.stdout.clone()),
            2 => Some(self.stderr.clone()),
            _ => None,
        }
    }

    fn set_target(&mut self, fd: u32, target: FdTarget) -> Result<()> {
        match fd {
            0 => self.stdin = target,
            1 => self.stdout = target,
            2 => self.stderr = target,
            other => return Err(unsupported_fd(other)),
        }
        Ok(())
    }
}

#[cfg(any(unix, windows))]
struct InheritedStdin;

#[cfg(any(unix, windows))]
impl Read for InheritedStdin {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        platform::read_stdin(buffer)
    }
}

/// A redirection whose target has been expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRedirect {
    /// Destination descriptor.
    pub fd: u32,
    /// Redirection kind.
    pub kind: RedirectOp,
    /// Expanded file name or descriptor number.
    pub target: String,
}

/// Convert syntactic redirections into their executable form once expansion
/// has produced the target strings.
pub fn resolve_redirects(redirects: &[Redirect], targets: &[String]) -> Vec<ResolvedRedirect> {
    redirects
        .iter()
        .zip(targets.iter())
        .map(|(redirect, target)| ResolvedRedirect {
            fd: redirect.fd,
            kind: redirect.kind,
            target: target.clone(),
        })
        .collect()
}

fn apply_target(command: &mut Command, slot: StdFd, target: &FdTarget) -> Result<()> {
    let stdio = match target {
        FdTarget::Inherit(fd) if *fd == slot => Stdio::inherit(),
        FdTarget::Inherit(fd) => platform::duplicate_stdio(*fd)?,
        FdTarget::File(file) => Stdio::from(file.try_clone()?),
    };
    match slot {
        StdFd::Stdin => command.stdin(stdio),
        StdFd::Stdout => command.stdout(stdio),
        StdFd::Stderr => command.stderr(stdio),
    };
    Ok(())
}

fn open_input(path: &str) -> Result<File> {
    File::open(path)
        .map_err(|error| Error::message(format!("cannot open `{path}` for reading: {error}")))
}

fn open_output(path: &str, append: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    options
        .open(path)
        .map_err(|error| Error::message(format!("cannot open `{path}` for writing: {error}")))
}

fn unsupported_fd(fd: u32) -> Error {
    Error::message(format!("file descriptor {fd} is not supported"))
}
