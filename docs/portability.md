# Portability

Sush is designed so that its command language and behavior do not depend on the
host architecture or on a particular Unix vendor. The implementation uses the
Rust standard library for files, processes, pipes, environment variables, and
Unicode. It uses two small crates: `unicode-width` for terminal cell widths and
`libc` for Unix terminal control. Only a small operating-system boundary needs
direct FFI.

## No architecture-specific code

No inline assembly, pointer-width assumptions, or target-specific instruction
sequences are used. Sush stores shell integers as `i64` and uses
architecture-independent Rust code for parsing, expansion, globbing, and
execution. Architectures are supported as long as Rust provides a standard
library for the target and the operating system provides the small process
interface described below.

Checked target triples include 32-bit x86, x86-64, Armv7, AArch64, LoongArch64,
RISC-V 64, PowerPC64 (both endiannesses), S390x, and SPARC64.

## Operating-system boundary

The platform-dependent code is concentrated in `src/platform.rs` and the
platform branches of the line editor:

| Area | Unix (`cfg(unix)`) | Windows (`cfg(windows)`) |
| --- | --- | --- |
| Duplicate a standard descriptor for a redirection | `dup` | `GetStdHandle` + `DuplicateHandle` |
| Interrupt handling | `signal`, `siginterrupt` for `SIGINT` and `SIGQUIT` | `SetConsoleCtrlHandler` |
| Background job isolation | `setpgid` before `exec` | `CREATE_NEW_PROCESS_GROUP` |
| Program lookup | `PATH` search and executable permission bits | `PATH` + `PATHEXT` search |
| Raw terminal mode for line editing | `libc` `tcgetattr`/`tcsetattr` with termios flags | `GetConsoleMode` + `SetConsoleMode`, adding virtual-terminal input |
| Terminal width | `libc` `ioctl(TIOCGWINSZ)` | `GetConsoleScreenBufferInfo` |
| Direct input while editing | `libc` `read` on standard input | `ReadFile` on the console input handle |
| Process creation, pipes, standard handles | Rust standard library | Rust standard library |
| Terminal detection | Rust standard library | Rust standard library |
| Filesystem, Unicode, environment | Rust standard library | Rust standard library |

All other modules are target-independent. Pathname expansion uses `std::path`
so native separators are produced in results. Globbing is case-insensitive on
Windows and case-sensitive elsewhere. Windows supports both `/` and `\` in
resolved paths, and standard library process launching handles executable and
batch/cmd resolution.

The interactive line editor requires a terminal that delivers ANSI/VT key
sequences and accepts ANSI cursor movement. On Windows this means enabling
`ENABLE_VIRTUAL_TERMINAL_INPUT` and `ENABLE_VIRTUAL_TERMINAL_PROCESSING`; if
the console rejects either mode, Sush falls back to plain line input. On Unix
the editor uses the terminal's termios interface, with no assumption about the
architecture-specific layout of `struct termios` because `libc` provides the
per-target definition.

On Windows, native paths containing backslashes must be quoted or written with
forward slashes, because unquoted backslashes follow the same escaping rules as
on Unix shells. For example:

```text
cd 'C:\Users\name\project'
cd C:/Users/name/project
```

## Paths, line endings, and text

- Source input is UTF-8. A leading UTF-8 byte-order mark is accepted for script
  files, standard-input scripts, and the interactive startup file.
- The lexer accepts LF, CRLF, and bare CR line endings. Scripts and command
  substitutions work with files saved on any supported system.
- Command substitution removes trailing line endings from captured output,
  including the CR of a CRLF pair, so native Windows command output behaves
  predictably in assignments.
- The repository uses LF for text files and CRLF only for Windows-native script
  formats where applicable; see `.gitattributes` and `.editorconfig`.
- Non-UTF-8 process arguments, environment variables, and file names are
  converted lossily at the shell boundary. The shell language itself is Unicode
  based.

## CI target matrix

The workflow in `.github/workflows/ci.yml` runs the test suite on Linux, macOS,
and Windows hosts and runs `cargo check` for the following Rust targets:

| Family | Targets |
| --- | --- |
| Windows | `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `x86_64-pc-windows-gnu` |
| macOS | `x86_64-apple-darwin`, `aarch64-apple-darwin` |
| Linux | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `i686-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `armv7-unknown-linux-gnueabihf`, `loongarch64-unknown-linux-gnu`, `loongarch64-unknown-linux-musl`, `riscv64gc-unknown-linux-gnu`, `riscv64gc-unknown-linux-musl`, `powerpc64le-unknown-linux-gnu`, `powerpc64-unknown-linux-gnu`, `s390x-unknown-linux-gnu` |
| FreeBSD | `x86_64-unknown-freebsd`, `aarch64-unknown-freebsd` |
| NetBSD | `x86_64-unknown-netbsd` |
| illumos | `x86_64-unknown-illumos` |
| Solaris | `x86_64-pc-solaris`, `sparcv9-sun-solaris` |
| HarmonyOS NEXT | `aarch64-unknown-linux-ohos`, `x86_64-unknown-linux-ohos` |
| Redox | `x86_64-unknown-redox` |

These checks verify compilation of the library and binary for each target. The
macOS, Linux, and Windows jobs additionally build and run the full test suite on
their native host.

Other Unix-like systems with a Rust standard library are expected to work
through the same `cfg(unix)` path. This includes OpenBSD, DragonFly BSD, Haiku,
AIX, and similar systems. They are Tier 3 upstream and do not have prebuilt
standard libraries distributed by rustup, so they are not in the target matrix.
They can be built with a nightly toolchain and a locally built standard library,
for example:

```sh
rustup toolchain install nightly --component rust-src
cargo +nightly build --release -Z build-std=std,panic_abort \
  --target x86_64-unknown-openbsd
```

The actual command needs a working cross linker and system libraries for the
chosen target. Sush itself does not require anything beyond the Unix process
and descriptor interfaces listed above.

## Adding platform support

- Prefer standard-library APIs. If an operating system needs a special case,
  isolate it in `src/platform.rs`.
- Keep architecture-independent logic in the parser, expansion, and executor.
- Add `cargo check` coverage for a target triple where possible. Cross checking
  needs only the target standard library, not a linker.
- Run `cargo fmt --all --check` and `cargo test --locked --all-targets` before
  committing.
