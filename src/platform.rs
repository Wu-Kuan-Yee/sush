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

/// A temporary raw terminal mode used while editing a command line.
///
/// The mode is restored when this value is dropped. Entering the mode is
/// best-effort; callers fall back to ordinary line input when it fails.
pub struct TerminalMode {
    inner: imp::TerminalMode,
}

impl TerminalMode {
    /// Try to switch the controlling terminal into character-at-a-time input,
    /// with echo and signal generation disabled.
    pub fn enter() -> Option<Self> {
        imp::TerminalMode::enter().map(|inner| Self { inner })
    }
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        self.inner.restore();
    }
}

/// Try to enter raw terminal mode. Returns `None` when it is unavailable.
pub fn enter_terminal_mode() -> Option<TerminalMode> {
    TerminalMode::enter()
}

/// Return the terminal width in columns when it can be determined.
pub fn terminal_width() -> Option<usize> {
    imp::terminal_width()
}

/// Read directly from standard input without any userspace read-ahead buffer.
pub fn read_stdin(buffer: &mut [u8]) -> std::io::Result<usize> {
    imp::read_stdin(buffer)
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

    pub struct TerminalMode {
        original: libc::termios,
    }

    impl TerminalMode {
        pub fn enter() -> Option<Self> {
            let mut original: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: `original` is a valid termios structure for this process.
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
                return None;
            }
            let mut raw = original;
            raw.c_iflag &= !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
            raw.c_cflag |= libc::CS8;
            raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            // SAFETY: `raw` is a valid termios structure for the same terminal.
            if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
                return None;
            }
            Some(Self { original })
        }

        pub fn restore(&mut self) {
            // SAFETY: `original` was obtained from this terminal.
            let _ = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original) };
        }
    }

    pub fn read_stdin(buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            // SAFETY: `buffer` is a valid writable slice for its entire length.
            let result =
                unsafe { libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), buffer.len()) };
            if result >= 0 {
                return Ok(result as usize);
            }
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted
                && !INTERRUPTED.load(Ordering::SeqCst)
            {
                continue;
            }
            return Err(error);
        }
    }

    pub fn terminal_width() -> Option<usize> {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `size` is a valid winsize structure.
        if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ, &mut size) } == 0
            && size.ws_col > 0
        {
            Some(usize::from(size.ws_col))
        } else {
            None
        }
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
    const ENABLE_PROCESSED_INPUT: u32 = 0x0000_0001;
    const ENABLE_LINE_INPUT: u32 = 0x0000_0002;
    const ENABLE_ECHO_INPUT: u32 = 0x0000_0004;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0000_0200;
    const ENABLE_PROCESSED_OUTPUT: u32 = 0x0000_0001;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0000_0004;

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
        fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(
            handle: *mut c_void,
            information: *mut ConsoleScreenBufferInfo,
        ) -> i32;
        fn ReadFile(
            handle: *mut c_void,
            buffer: *mut c_void,
            length: u32,
            bytes_read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    #[repr(C)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct SmallRect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }

    #[repr(C)]
    struct ConsoleScreenBufferInfo {
        size: Coord,
        cursor_position: Coord,
        attributes: u16,
        window: SmallRect,
        maximum_window_size: Coord,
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

    pub struct TerminalMode {
        input: *mut c_void,
        input_mode: u32,
        output: *mut c_void,
        output_mode: u32,
    }

    impl TerminalMode {
        pub fn enter() -> Option<Self> {
            // SAFETY: standard handles are process-wide values.
            let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
            if input.is_null() || output.is_null() || input as isize == -1 || output as isize == -1
            {
                return None;
            }
            let mut input_mode = 0;
            let mut output_mode = 0;
            // SAFETY: both pointers refer to live console handles when this
            // succeeds.
            unsafe {
                if GetConsoleMode(input, &mut input_mode) == 0
                    || GetConsoleMode(output, &mut output_mode) == 0
                {
                    return None;
                }
            }
            let raw_input = (input_mode
                & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT;
            // SAFETY: the handles came from GetStdHandle and the modes were
            // read successfully above. If the console does not support VT
            // input, leave the terminal untouched.
            unsafe {
                if SetConsoleMode(input, raw_input) == 0 {
                    return None;
                }
            }
            let raw_output =
                output_mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
            // SAFETY: same as above; restore the input mode if output setup
            // fails.
            unsafe {
                if SetConsoleMode(output, raw_output) == 0 {
                    let _ = SetConsoleMode(input, input_mode);
                    return None;
                }
            }
            Some(Self {
                input,
                input_mode,
                output,
                output_mode,
            })
        }

        pub fn restore(&mut self) {
            // SAFETY: the stored handles and modes came from this console.
            unsafe {
                let _ = SetConsoleMode(self.input, self.input_mode);
                let _ = SetConsoleMode(self.output, self.output_mode);
            }
        }
    }

    pub fn read_stdin(buffer: &mut [u8]) -> std::io::Result<usize> {
        // SAFETY: GetStdHandle only inspects the current process table.
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if handle.is_null() || handle as isize == -1 {
            return Err(std::io::Error::last_os_error());
        }
        let length = buffer.len().min(u32::MAX as usize) as u32;
        let mut bytes_read = 0u32;
        // SAFETY: `buffer` is valid for `length` bytes and `bytes_read` is a
        // valid output pointer.
        let result = unsafe {
            ReadFile(
                handle,
                buffer.as_mut_ptr().cast(),
                length,
                &mut bytes_read,
                ptr::null_mut(),
            )
        };
        if result == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(bytes_read as usize)
    }

    pub fn terminal_width() -> Option<usize> {
        // SAFETY: GetStdHandle only inspects the current process table.
        let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if handle.is_null() || handle as isize == -1 {
            return None;
        }
        let mut information = ConsoleScreenBufferInfo {
            size: Coord { x: 0, y: 0 },
            cursor_position: Coord { x: 0, y: 0 },
            attributes: 0,
            window: SmallRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            maximum_window_size: Coord { x: 0, y: 0 },
        };
        // SAFETY: `information` is a valid output structure.
        if unsafe { GetConsoleScreenBufferInfo(handle, &mut information) } == 0 {
            return None;
        }
        let columns = i32::from(information.window.right) - i32::from(information.window.left) + 1;
        if columns > 0 {
            Some(columns as usize)
        } else {
            None
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;

    pub struct TerminalMode;

    impl TerminalMode {
        pub fn enter() -> Option<Self> {
            None
        }

        pub fn restore(&mut self) {}
    }

    pub fn terminal_width() -> Option<usize> {
        None
    }

    pub fn read_stdin(_buffer: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "raw terminal input is not supported on this platform",
        ))
    }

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
