# Sush

Sush is a compact, cross-platform shell written in Rust. It uses only the Rust
standard library and a small operating-system boundary, so the same command
language runs on Windows, macOS, Linux, the BSDs, Solaris-family systems,
HarmonyOS NEXT, and other Rust-supported Unix-like systems.

```sh
cargo build --release
./target/release/sush
```

## Highlights

- No third-party crates: the implementation depends only on `std` plus small
  `cfg(unix)` and `cfg(windows)` shims.
- POSIX-style command language: quoting, parameters, command substitution,
  arithmetic, field splitting, pathname expansion, pipelines, redirections,
  functions, aliases, and structured control flow.
- Real process pipelines with stdout connected between stages and stderr under
  shell redirection control.
- Portable interactive mode with a startup file, persistent history, interrupt
  handling, and background jobs.
- No architecture-specific code. The target matrix covers x86, x86-64, Armv7,
  AArch64, LoongArch64, RISC-V 64, PowerPC64, S390x, and SPARC64.

## Supported systems and architectures

The CI workflow builds and tests Sush natively on Linux, macOS, and Windows and
runs `cargo check` for a much wider target matrix:

| System family | Architectures covered |
| --- | --- |
| Windows | x86-64, AArch64 (MSVC); x86-64 (GNU) |
| macOS | x86-64, AArch64 |
| Linux | x86, x86-64, Armv7, AArch64, LoongArch64, RISC-V 64, PowerPC64 and PowerPC64LE, S390x; glibc and musl variants |
| FreeBSD | x86-64, AArch64 |
| NetBSD | x86-64 |
| illumos | x86-64 |
| Solaris | x86-64, SPARC64 |
| HarmonyOS NEXT | AArch64, x86-64 |
| Redox | x86-64 |

Other Unix-like systems with a usable Rust standard library are expected to work
through the same Unix code path. OpenBSD, DragonFly BSD, Haiku, AIX, and similar
systems are Tier 3 upstream and do not ship a prebuilt standard library through
rustup, so they are not part of the checked matrix. They can be built with a
nightly toolchain and `-Z build-std`; see [docs/portability.md](docs/portability.md).

## Building and testing

The minimum supported Rust version is 1.74. The project has no third-party
dependencies, so a normal Rust toolchain with its system linker is sufficient.

```sh
cargo build --release
cargo test --locked --all-targets
cargo fmt --all --check
```

On Windows the binary is `target\release\sush.exe`. `cargo install --path .`
installs Sush into Cargo's binary directory.

To compile for another target without linking:

```sh
rustup target add aarch64-unknown-linux-gnu
cargo check --locked --target aarch64-unknown-linux-gnu
```

Cross-compiling a runnable binary additionally needs the appropriate linker and
system libraries for that target.

## Usage

```text
sush [options] [script [arguments...]]
sush -c command [name [arguments...]]
```

| Option | Meaning |
| --- | --- |
| `-c command` | Execute `command`. The next argument, if present, becomes `$0`; remaining arguments become `$1`, `$2`, ... |
| `-i` | Force interactive mode. It cannot be combined with `-c` or a script file. |
| `-s` | Read commands from standard input. Remaining non-option arguments become positional parameters. |
| `--norc` | Do not read the interactive startup file. |
| `--` | End option processing. With `-s`, remaining arguments are positional parameters; otherwise the next argument is a script. |
| `-h`, `--help` | Show usage. |
| `-V`, `--version` | Show the version. |

Examples:

```sh
sush
sush -c 'echo "hello from $0" sush'
sush -c 'for name in "$@"; do echo "hi $name"; done' sush Ada Grace
sush script.sush one two
sush -s one two < script.sush
```

A script file may start with a shebang line and may include a UTF-8 byte-order
mark. Line endings may be LF, CRLF, or bare CR. With no script and no `-c`, Sush
reads commands from standard input; when standard input is a terminal it starts
an interactive session.

### Exit status

- The status of the last command in a script or interactive command is the
  shell's status.
- `exit n` terminates with status `n`. `return n` returns from a function or a
  sourced file. `break` and `continue` operate on enclosing loops.
- A command that cannot be found gives `127`; a command that exists but cannot be
  executed gives `126`; a command killed by a signal gives `128 + signal` on
  Unix. Syntax errors give `2`.
- An interactive shell recovers from a command failure and continues with the
  next prompt. Interrupts from Ctrl-C/Ctrl-Break give status `130`.

## Shell language

### Words, quoting, and expansion

- Single quotes protect everything until the next single quote. Double quotes
  allow parameter, command, arithmetic, and backtick substitution while
  protecting whitespace and wildcard characters. Backslash escapes the following
  character. `$'...'` supports ANSI-C escapes such as `\n`, `\t`, `\x41`, and
  `\u00e9`.
- Comments start with `#` at the beginning of a word and continue to the end of
  the line. A `#` inside a word is literal.
- Assignments may precede a command (`VAR=value command`) and are exported to
  that command only. An assignment without a command persists in the current
  shell. `export` marks variables for child processes; `unset` removes them.
- Parameter forms include `$name`, `${name}`, `${name:-word}`, `${name-word}`,
  `${name:=word}`, `${name=word}`, `${name:+word}`, `${name+word}`, `${name:?word}`,
  `${name?word}`, `${#name}`, `${name#pattern}`, `${name##pattern}`,
  `${name%pattern}`, and `${name%%pattern}`. Positional and special parameters
  include `$0`-`$9`, `${10}`, `$#`, `$@`, `$*`, `$?`, `$$`, `$!`, `$-`, and the
  positional forms with braces.
- Quoted `"$@"` preserves one argument per positional parameter, including empty
  arguments. `"$*"` joins parameters with the first character of `IFS`.
- Tilde expansion handles `~`, `~+`, and `~-` at the start of a word. `~user` is
  left literal.
- Command substitution supports `$(...)` and backticks. `$(...)` is scanned with
  shell syntax awareness, so `case` patterns containing `)` work inside it.
- Arithmetic expansion `$((...))` evaluates signed 64-bit integer expressions
  with the usual precedence, parentheses, comparisons, logical and bitwise
  operators, shifts, exponentiation, assignment operators, the comma operator,
  and the ternary operator. Hexadecimal (`0x`), octal, and `base#digits` literals
  are accepted, and variable values are evaluated recursively.
- Results of unquoted parameter, command, and arithmetic expansion are split on
  `IFS` (default space, tab, newline) and then expanded as pathname patterns.
  Quoted expansions do not split or glob. `set -f` is not implemented.
- Pathname expansion supports `*`, `?`, and bracket expressions such as
  `[a-z]` and `[!0-9]`. A wildcard does not match a leading dot unless the
  pattern starts with a dot. If nothing matches, the pattern remains literal.
- Alias values are reparsed when the alias is used, so aliases may contain
  pipelines, redirections, or control operators. Directly recursive aliases are
  suppressed.

### Commands and control flow

- Command separators: newline, `;`, `&`, `&&`, and `||`. `!` negates a pipeline.
- Pipelines connect standard output of one stage to standard input of the next.
  `set -o pipefail` makes the rightmost failing stage determine the pipeline
  status; otherwise the last stage does.
- Redirections: `<`, `>`, `>>`, `n>`, `n>>`, `&>`, `&>>`, `n>&m`, and `n<&m` for
  descriptors 0, 1, and 2. Redirections are applied left to right.
- Subshells `(list)` and command substitutions execute in an internal child
  shell. Pipeline stages and background commands do as well. Functions, aliases,
  private variables, positional parameters, `$0`, and shell options are carried
  into those children, while changes to state inside them do not leak back.
- Brace groups `{ list; }` run in the current shell.
- Functions use either `name() compound-command` or `function name
  compound-command`. Their positional parameters are the call arguments, `$0` is
  unchanged, and `return [n]` returns from the function.
- Control flow: `if`/`elif`/`else`/`fi`, `while`/`until`/`do`/`done`,
  `for name [in words]`, and `case` with `|` alternatives and `;;` arms.
- `break [n]` and `continue [n]` unwind from enclosing loops; a count greater
  than one applies to outer loops.

Example:

```sh
greet() {
    for who in "$@"; do
        echo "hello, $who"
    done
}

if [ -n "$USER" ]; then
    greet "$USER" "Sush"
fi

for file in *.txt; do
    [ -e "$file" ] || continue
    printf '%s\n' "$file"
done
```

### Shell options

`set` supports `-e`/`+e`, `-u`/`+u`, `-x`/`+x`, and `-o name`/`+o name` for:

| Option | Name | Effect |
| --- | --- | --- |
| `-e` | `errexit` | Exit after a failing command, apart from conditions and non-final members of `&&`/`||` lists. |
| `-u` | `nounset` | Treat expansion of an unset parameter as an error. `${name:-word}` and other defaulting forms remain usable. |
| `-x` | `xtrace` | Write expansions to standard error before execution, prefixed with `+ `. |
| `-o pipefail` | `pipefail` | Use the rightmost non-zero pipeline stage status. |

`set` with no operands prints shell variables. `set -- value...` replaces the
positional parameters. `shift [n]` removes leading positional parameters.

### Builtins

| Builtins | Purpose |
| --- | --- |
| `:`, `true`, `false` | Return success or failure. |
| `echo`, `printf` | Produce formatted output. `echo` supports `-n`, `-e`, and `-E`; `printf` supports `%s`, `%b`, `%q`, `%c`, integer conversions, common floating-point conversions, flags, width, and precision. |
| `cd`, `pwd` | Change or print the working directory. `cd -` returns to `OLDPWD`. |
| `read` | Read a line from standard input, with `-r`, `-p prompt`, field splitting by `IFS`, and backslash handling. |
| `test`, `[` | Evaluate string, integer, file, and boolean expressions, including `!`, `-a`, `-o`, and parentheses. |
| `export`, `unset`, `env`, `set`, `shift` | Manage variables, environment, options, and positional parameters. |
| `eval`, `source`, `.` | Parse and execute text or a file in the current shell. `source` accepts optional positional arguments. |
| `alias`, `unalias`, `type`, `command` | Manage aliases, describe names, and run a command without function lookup (`command` supports `-v` and `-V`). |
| `exit`, `return`, `break`, `continue` | Control shell and loop flow. |
| `history`, `jobs`, `wait` | Inspect or clear history; list and wait for background jobs. |
| `help` | Show builtin summaries (`help`, `help NAME`). |

Run `help` inside Sush for a one-line summary of each builtin.

## Startup files and history

In interactive mode, Sush optionally reads an rc file and loads history.

- `SUSH_RC` overrides the startup file path. An empty value disables the file.
  `--norc` disables it for one session.
- Default rc path:
  - Windows: `%APPDATA%\sush\sushrc`
  - macOS: `~/Library/Application Support/sush/sushrc`
  - Other Unix-like systems: `$XDG_CONFIG_HOME/sush/sushrc` or
    `~/.config/sush/sushrc`
- `SUSH_HISTORY` overrides the history file path. An empty value disables
  persistence. The default is `history` in the same per-user directory as the
  rc file.
- History is written line by line when an interactive session ends. The
  `history` builtin displays entries; `history -c` clears, `history -w` writes,
  and `history -r` reloads.
- Line editing is provided by the terminal's canonical mode. Sush does not
  implement readline-style cursor movement, in-line editing bindings, or history
  expansion (`!!`); the `history` builtin and persisted file are the supported
  history interface.
- Non-interactive shells, scripts, pipeline stages, and command substitutions do
  not read the rc file.

Sush uses `SUSH_ARG0`, `SUSH_ARGS`, `SUSH_FUNCTIONS`, `SUSH_ALIASES`,
`SUSH_PRIVATE_VARS`, `SUSH_OPTIONS`, and `SUSH_STATUS` internally when launching
its own child shells. These names are reserved for that mechanism.

## Portability notes

- The implementation is standard-library-only apart from `src/platform.rs`,
  which contains the descriptor-duplication and interrupt-handling shims for
  Unix and Windows. See [docs/portability.md](docs/portability.md) for the full
  boundary description and build recipes for Tier 3 Unix targets.
- Unix targets use `dup`, `signal`/`siginterrupt`, and `setpgid`; Windows uses
  `DuplicateHandle`, `SetConsoleCtrlHandler`, and process-group creation flags.
  No architecture-specific code is present.
- Inline comments, shebang lines, UTF-8 BOMs, CRLF/LF/CR input, and native path
  separators are handled where appropriate.
- On Windows, native backslash paths should be quoted or written with forward
  slashes because unquoted backslashes retain their shell escape meaning.
- Globbing is case-insensitive on Windows and case-sensitive on Unix-like
  systems. `case` pattern matching is case-sensitive everywhere.

## Limitations

Sush implements a POSIX-like language, but it is not a POSIX-certified shell and
does not implement every feature of Bash, ksh, or zsh. Notable gaps:

- Here-documents (`<<`), here-strings (`<<<`), process substitution (`<(...)`),
  and the `|&` pipeline operator are not supported. Use `2>&1 |` for the latter.
- Only descriptors 0, 1, and 2 are tracked. Descriptor closing (`n>&-`),
  arbitrary descriptors, and `<>` read-write redirections are not supported.
- No arrays, `[[ ... ]]`, `select`, `local`, `readonly`, `trap`, `umask`,
  `getopts`, or `exec`.
- No interactive job control: background jobs, `jobs`, and `wait` exist, but
  `fg`, `bg`, and job suspension/resumption do not.
- `printf` does not support dynamic `*` width/precision or time conversions.
- `test` covers common operators but not every historical extension.
- OpenBSD, DragonFly BSD, Haiku, AIX, and other Tier 3 systems require a locally
  built Rust standard library and are not part of the checked CI target matrix.
- Input text is Unicode; invalid UTF-8 in arguments, environment variables, and
  file names is replaced lossily.

## Development

The crate is organized into small modules:

| Module | Responsibility |
| --- | --- |
| `lexer`, `ast`, `parser` | Tokenization, syntax tree, and recursive-descent grammar. |
| `expand`, `glob`, `arith` | Quoting and word expansion, pathname patterns, and integer arithmetic. |
| `io`, `platform` | Portable standard streams, redirections, and the small OS boundary. |
| `shell`, `executor` | State, variables, functions, aliases, command execution, pipelines, and jobs. |
| `builtins` | Shell builtins. |
| `main` | Command-line parsing, script/STDIN drivers, and the interactive loop. |

Before committing, run:

```sh
cargo fmt --all --check
cargo test --locked --all-targets
```

The CI workflow runs those checks on Linux, macOS, and Windows, verifies the
1.74 minimum supported Rust version, and cross-checks the target list above. The
unit tests cover lexing, parsing, expansion, arithmetic, globbing, and builtin
helpers; end-to-end tests in `tests/cli.rs` drive the compiled shell through
scripts, pipelines, redirections, interactive mode, jobs, and error paths.

## License

Sush is distributed under the MIT License. See [LICENSE](LICENSE).
