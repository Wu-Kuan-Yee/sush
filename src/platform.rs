//! Small operating-system integration points.
//!
//! Everything that cannot be expressed with the Rust standard library alone
//! lives here: duplicating inherited standard streams for redirections and
//! installing an interactive interrupt handler. The Unix implementation uses
//! only POSIX interfaces, and the Windows implementation uses only Win32
//! interfaces that are present on all supported Windows releases.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};
use crate::io::StdFd;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Return true if an interrupt has been requested since the last check.
pub fn interrupt_requested() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Return true and clear the interrupt flag when an interrupt is pending.
pub fn take_interrupt() -> bool {
    INTERRUPTED.swap(false, Ordering::SeqCst)
}

/// Clear any pending interrupt.
pub fn clear_interrupt() {
    INTERRUPTED.store(false, Ordering::SeqCst);
}

/// Return the platform's path separator as a character.
pub fn path_separator() -> char {
    std::path::MAIN_SEPARATOR
}

/// Return true when file-name globbing should be case-insensitive.
pub fn paths_are_case_insensitive() -> bool {
    cfg!(windows)
}

/// Return true when path components are separated by both `/` and `\`.
pub fn has_windows_paths() -> bool {
    cfg!(windows)
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::ffi::c_int;
    use std::os::unix::io::{FromRawFd, OwnedFd};

    type Handler = usize;

    const SIGINT: c_int = 2;
    const SIGQUIT: c_int = 3;
    const SIG_ERR: Handler = usize::MAX;

    extern "C" {
        fn signal(signum: c_int, handler: Handler) -> Handler;
        fn siginterrupt(signum: c_int, flag: c_int) -> c_int;
        fn dup(oldfd: c_int) -> c_int;
    }

    unsafe extern "C" fn handle_signal(_: c_int) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }

    /// Install handlers for Ctrl-C and Ctrl-\ for an interactive shell.
    ///
    /// Caught signals are reset to their default disposition when a child
    /// process calls `exec`, so child programs still terminate normally.
    pub fn install_interrupt_handler() -> bool {
        unsafe {
            let handler = handle_signal as *const () as Handler;
            let first = signal(SIGINT, handler);
            let second = signal(SIGQUIT, handler);
            if first == SIG_ERR || second == SIG_ERR {
                return false;
            }
            // Let blocking reads return EINTR so the prompt can recover.
            let _ = siginterrupt(SIGINT, 1);
            let _ = siginterrupt(SIGQUIT, 1);
            true
        }
    }

    /// Duplicate one of this process's standard descriptors.
    pub fn duplicate_stdio(fd: StdFd) -> Result<Stdio> {
        let raw = fd.number();
        // SAFETY: `dup` returns a fresh descriptor or -1.
        let duplicated = unsafe { dup(raw) };
        if duplicated < 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        // SAFETY: the descriptor is fresh and owned by this process.
        let owned = unsafe { OwnedFd::from_raw_fd(duplicated) };
        Ok(Stdio::from(owned))
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::ptr;

    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(handle: u32) -> *mut c_void;
        fn DuplicateHandle(
            source_process: *mut c_void,
            source_handle: *mut c_void,
            target_process: *mut c_void,
            target_handle: *mut *mut c_void,
            desired_access: u32,
            inherit_handle: i32,
            options: u32,
        ) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    unsafe extern "system" fn handle_console_event(event: u32) -> i32 {
        if event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT {
            INTERRUPTED.store(true, Ordering::SeqCst);
            1
        } else {
            0
        }
    }

    /// Install a console control handler for Ctrl-C and Ctrl-Break.
    pub fn install_interrupt_handler() -> bool {
        // SAFETY: the callback has the required signature and only touches an
        // atomic flag.
        unsafe { SetConsoleCtrlHandler(Some(handle_console_event), 1) != 0 }
    }

    /// Duplicate one of this process's standard handles.
    pub fn duplicate_stdio(fd: StdFd) -> Result<Stdio> {
        let which = match fd {
            StdFd::Stdin => STD_INPUT_HANDLE,
            StdFd::Stdout => STD_OUTPUT_HANDLE,
            StdFd::Stderr => STD_ERROR_HANDLE,
        };
        // SAFETY: GetStdHandle only inspects the current process table.
        let source = unsafe { GetStdHandle(which) };
        if source.is_null() || source as isize == -1 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        let mut duplicate: *mut c_void = ptr::null_mut();
        // SAFETY: both handles belong to this process; `duplicate` receives a
        // new inheritable handle on success.
        let result = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                source,
                GetCurrentProcess(),
                &mut duplicate,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if result == 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        // SAFETY: DuplicateHandle produced a new owned handle.
        let owned = unsafe { OwnedHandle::from_raw_handle(duplicate) };
        Ok(Stdio::from(owned))
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;

    pub fn install_interrupt_handler() -> bool {
        false
    }

    pub fn duplicate_stdio(_fd: StdFd) -> Result<Stdio> {
        Err(Error::message(
            "duplicating standard descriptors is not supported on this platform",
        ))
    }
}

pub use imp::{duplicate_stdio, install_interrupt_handler};

/// Place a background command in its own process group so that terminal
/// interrupt characters do not reach it.
///
/// This is a no-op on platforms without process groups.
pub fn isolate_background(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        extern "C" {
            fn setpgid(pid: i32, pgid: i32) -> i32;
        }

        // SAFETY: the closure runs in the child between fork and exec and
        // calls only the async-signal-safe `setpgid` function.
        unsafe {
            command.pre_exec(|| {
                let _ = setpgid(0, 0);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
    }
}
