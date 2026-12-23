//! Background job bookkeeping.
//!
//! Job control is intentionally lightweight: a background command runs in an
//! internal child shell, and the parent keeps its process handle for `jobs` and
//! `wait`. Process groups and terminal ownership are not changed, which keeps
//! the implementation portable to every supported system.

use std::process::Child;

/// A background command tracked by the shell.
#[derive(Debug)]
pub struct Job {
    /// Job number shown by `jobs` and accepted as `%n`.
    pub id: u32,
    /// Process identifier of the child shell.
    pub pid: u32,
    /// Source text of the command.
    pub command: String,
    /// Child process handle. It is taken when the job is waited for.
    pub child: Option<Child>,
    /// Exit status once the child has finished.
    pub status: Option<i32>,
}

impl Job {
    /// Poll the child and record its status if it has finished.
    pub fn poll(&mut self) {
        if self.status.is_some() {
            return;
        }
        let finished = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => Some(status.code().unwrap_or(1)),
                Ok(None) => None,
                Err(_) => Some(1),
            },
            None => None,
        };
        if let Some(status) = finished {
            self.status = Some(status);
            self.child = None;
        }
    }

    /// Return true if the job has not finished yet.
    pub fn is_running(&mut self) -> bool {
        self.poll();
        self.status.is_none()
    }

    /// Return true for a completed job.
    pub fn is_done(&self) -> bool {
        self.status.is_some()
    }
}
