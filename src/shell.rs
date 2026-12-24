//! Shell state: variables, functions, aliases, options, and process plumbing.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use crate::ast::Command;
use crate::error::Result;
use crate::jobs::Job;
use crate::parser;

const STATE_ARG0: &str = "SUSH_ARG0";
const STATE_ARGS: &str = "SUSH_ARGS";
const STATE_FUNCTIONS: &str = "SUSH_FUNCTIONS";
const STATE_ALIASES: &str = "SUSH_ALIASES";
const STATE_PRIVATE_VARS: &str = "SUSH_PRIVATE_VARS";
const STATE_OPTIONS: &str = "SUSH_OPTIONS";
const STATE_STATUS: &str = "SUSH_STATUS";

const INTERNAL_STATE_VARS: [&str; 7] = [
    STATE_ARG0,
    STATE_ARGS,
    STATE_FUNCTIONS,
    STATE_ALIASES,
    STATE_PRIVATE_VARS,
    STATE_OPTIONS,
    STATE_STATUS,
];

/// A shell variable and its export state.
#[derive(Clone, Debug)]
pub struct Variable {
    /// Name as the user wrote it.
    pub name: String,
    /// String value.
    pub value: String,
    /// Whether the variable is exported to child processes.
    pub exported: bool,
}

/// A shell function.
#[derive(Clone, Debug)]
pub struct Function {
    /// Parsed body command. Its source text is used when exporting state to an
    /// internal child shell.
    pub body: Command,
}

/// Optional shell behavior flags controlled by `set`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// Exit after a failing command.
    pub errexit: bool,
    /// Treat expansion of an unset variable as an error.
    pub nounset: bool,
    /// Print commands before executing them.
    pub xtrace: bool,
    /// Use the rightmost non-zero pipeline status.
    pub pipefail: bool,
    /// Match completion candidates without regard to case.
    pub completion_ignore_case: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            errexit: false,
            nounset: false,
            xtrace: false,
            pipefail: false,
            completion_ignore_case: cfg!(windows),
        }
    }
}

impl Options {
    fn encode(self) -> String {
        let mut encoded = String::new();
        if self.errexit {
            encoded.push('e');
        }
        if self.nounset {
            encoded.push('u');
        }
        if self.xtrace {
            encoded.push('x');
        }
        if self.pipefail {
            encoded.push('p');
        }
        encoded.push(if self.completion_ignore_case {
            'i'
        } else {
            'I'
        });
        encoded
    }

    fn decode(encoded: &str) -> Self {
        let mut options = Self::default();
        for ch in encoded.chars() {
            match ch {
                'e' => options.errexit = true,
                'u' => options.nounset = true,
                'x' => options.xtrace = true,
                'p' => options.pipefail = true,
                'i' => options.completion_ignore_case = true,
                'I' => options.completion_ignore_case = false,
                _ => {}
            }
        }
        options
    }
}

/// Complete state of a running Sush instance.
pub struct Shell {
    /// Variables keyed by normalized name. Keys are ASCII-uppercased on
    /// Windows so that common spellings such as `Path` and `PATH` refer to the
    /// same variable.
    pub vars: BTreeMap<String, Variable>,
    /// Defined functions keyed by name.
    pub functions: BTreeMap<String, Function>,
    /// Defined aliases keyed by name.
    pub aliases: BTreeMap<String, String>,
    /// Positional parameters (`$1`, `$2`, ...).
    pub args: Vec<String>,
    /// Name used for `$0`.
    pub arg0: String,
    /// Status of the most recently executed command.
    pub last_status: i32,
    /// PID of the most recently started background job.
    pub last_background_pid: Option<u32>,
    /// Background jobs.
    pub jobs: Vec<Job>,
    /// Next job number.
    pub next_job_id: u32,
    /// Behavior flags.
    pub options: Options,
    /// Whether this shell is interactive.
    pub interactive: bool,
    /// In-memory command history (interactive mode).
    pub history: Vec<String>,
    /// File used to persist history, when enabled.
    pub history_file: Option<PathBuf>,
    /// Whether history should be read and written.
    pub history_enabled: bool,
    /// Aliases currently being expanded, to break recursive definitions.
    pub alias_stack: Vec<String>,
    /// Nesting level of function calls.
    pub function_depth: usize,
    /// Nesting level of sourced files.
    pub source_depth: usize,
    /// Process identifier of this shell.
    pub pid: u32,
}

impl Shell {
    /// Create a shell from the process environment.
    ///
    /// `arg0` and `args` override the positional state imported from an
    /// internal child environment only when they are `Some`. This lets a
    /// command-line invocation set `$0` and positional parameters while a
    /// pipeline stage child keeps the state passed by its parent.
    pub fn new(interactive: bool, arg0: Option<String>, args: Option<Vec<String>>) -> Result<Self> {
        let mut shell = Self {
            vars: BTreeMap::new(),
            functions: BTreeMap::new(),
            aliases: BTreeMap::new(),
            args: Vec::new(),
            arg0: "sush".to_string(),
            last_status: 0,
            last_background_pid: None,
            jobs: Vec::new(),
            next_job_id: 1,
            options: Options::default(),
            interactive,
            history: Vec::new(),
            history_file: if interactive { history_path() } else { None },
            history_enabled: false,
            alias_stack: Vec::new(),
            function_depth: 0,
            source_depth: 0,
            pid: std::process::id(),
        };
        shell.import_environment();
        shell.import_internal_state();
        if let Some(arg0) = arg0 {
            shell.arg0 = arg0;
        }
        if let Some(args) = args {
            shell.args = args;
        }
        let current_dir = env::current_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        shell.define_var("PWD", current_dir, true);
        let level = shell
            .get_var("SHLVL")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .unwrap_or(0);
        shell.define_var("SHLVL", level.saturating_add(1).to_string(), true);
        shell.history_enabled = interactive && shell.history_file.is_some();
        Ok(shell)
    }

    fn import_environment(&mut self) {
        for (raw_name, raw_value) in env::vars_os() {
            let name = raw_name.to_string_lossy().into_owned();
            if is_internal_state_name(&name) {
                continue;
            }
            let value = raw_value.to_string_lossy().into_owned();
            let key = normalize_name(&name);
            self.vars.insert(
                key,
                Variable {
                    name,
                    value,
                    exported: true,
                },
            );
        }
    }

    fn import_internal_state(&mut self) {
        if let Some(value) = state_var(STATE_ARG0).and_then(|text| hex_decode(&text)) {
            self.arg0 = value;
        }
        if let Some(encoded) = state_var(STATE_ARGS) {
            let mut args = Vec::new();
            if !encoded.is_empty() {
                for item in encoded.split(';') {
                    if let Some(value) = hex_decode(item) {
                        args.push(value);
                    }
                }
            }
            self.args = args;
        }
        if let Some(encoded) = state_var(STATE_FUNCTIONS) {
            for entry in encoded.split(';').filter(|entry| !entry.is_empty()) {
                if let Some((name_hex, body_hex)) = entry.split_once(':') {
                    let (Some(name), Some(body)) = (hex_decode(name_hex), hex_decode(body_hex))
                    else {
                        continue;
                    };
                    if !parser::is_valid_name(&name) {
                        continue;
                    }
                    if let Ok(command) = parser::parse_single_command(&body) {
                        self.functions.insert(name, Function { body: command });
                    }
                }
            }
        }
        if let Some(encoded) = state_var(STATE_ALIASES) {
            for entry in encoded.split(';').filter(|entry| !entry.is_empty()) {
                if let Some((name_hex, value_hex)) = entry.split_once(':') {
                    let (Some(name), Some(value)) = (hex_decode(name_hex), hex_decode(value_hex))
                    else {
                        continue;
                    };
                    if is_valid_alias_name(&name) {
                        self.aliases.insert(name, value);
                    }
                }
            }
        }
        if let Some(encoded) = state_var(STATE_PRIVATE_VARS) {
            for entry in encoded.split(';').filter(|entry| !entry.is_empty()) {
                if let Some((name_hex, value_hex)) = entry.split_once(':') {
                    let (Some(name), Some(value)) = (hex_decode(name_hex), hex_decode(value_hex))
                    else {
                        continue;
                    };
                    if parser::is_valid_name(&name) {
                        self.vars.insert(
                            normalize_name(&name),
                            Variable {
                                name,
                                value,
                                exported: false,
                            },
                        );
                    }
                }
            }
        }
        if let Some(encoded) = state_var(STATE_OPTIONS) {
            self.options = Options::decode(&encoded);
        }
        if let Some(status) = state_var(STATE_STATUS) {
            if let Ok(status) = status.trim().parse::<i32>() {
                self.last_status = status;
            }
        }
    }

    /// Build a command for an external program with the shell's exported
    /// environment and no internal state variables.
    pub fn base_command(&self, program: impl AsRef<OsStr>) -> ProcessCommand {
        let mut command = ProcessCommand::new(program);
        command.env_clear();
        for variable in self.vars.values().filter(|variable| variable.exported) {
            command.env(&variable.name, &variable.value);
        }
        command
    }

    /// Build a command that runs another Sush process over `source`.
    pub fn child_shell_command(&self, program: impl AsRef<OsStr>, source: &str) -> ProcessCommand {
        let mut command = self.base_command(program);
        command.arg("-c").arg(source);
        self.add_internal_state(&mut command);
        command
    }

    /// Add the internal state variables to an internal child shell command.
    pub fn add_internal_state(&self, command: &mut ProcessCommand) {
        command.env(STATE_ARG0, hex_encode(&self.arg0));
        let args = self
            .args
            .iter()
            .map(|arg| hex_encode(arg))
            .collect::<Vec<_>>()
            .join(";");
        command.env(STATE_ARGS, args);
        let functions = self
            .functions
            .iter()
            .map(|(name, function)| {
                format!("{}:{}", hex_encode(name), hex_encode(&function.body.source))
            })
            .collect::<Vec<_>>()
            .join(";");
        command.env(STATE_FUNCTIONS, functions);
        let aliases = self
            .aliases
            .iter()
            .map(|(name, value)| format!("{}:{}", hex_encode(name), hex_encode(value)))
            .collect::<Vec<_>>()
            .join(";");
        command.env(STATE_ALIASES, aliases);
        let private_vars = self
            .vars
            .values()
            .filter(|variable| !variable.exported)
            .map(|variable| {
                format!(
                    "{}:{}",
                    hex_encode(&variable.name),
                    hex_encode(&variable.value)
                )
            })
            .collect::<Vec<_>>()
            .join(";");
        command.env(STATE_PRIVATE_VARS, private_vars);
        command.env(STATE_OPTIONS, self.options.encode());
        command.env(STATE_STATUS, self.last_status.to_string());
    }

    /// Return the value of a variable.
    pub fn get_var(&self, name: &str) -> Option<&str> {
        self.vars
            .get(&normalize_name(name))
            .map(|variable| variable.value.as_str())
    }

    /// Return true when a variable exists.
    pub fn is_var_set(&self, name: &str) -> bool {
        self.vars.contains_key(&normalize_name(name))
    }

    /// Assign a value while preserving the existing export state. New
    /// variables are not exported.
    pub fn set_var(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        let key = normalize_name(name);
        if let Some(variable) = self.vars.get_mut(&key) {
            variable.value = value;
        } else {
            self.vars.insert(
                key,
                Variable {
                    name: name.to_string(),
                    value,
                    exported: false,
                },
            );
        }
    }

    /// Create or replace a variable with an explicit export state.
    pub fn define_var(&mut self, name: &str, value: impl Into<String>, exported: bool) {
        self.vars.insert(
            normalize_name(name),
            Variable {
                name: name.to_string(),
                value: value.into(),
                exported,
            },
        );
    }

    /// Mark a variable as exported, optionally changing its value first.
    pub fn export_var(&mut self, name: &str, value: Option<&str>) {
        let key = normalize_name(name);
        if let Some(variable) = self.vars.get_mut(&key) {
            if let Some(value) = value {
                variable.value = value.to_string();
            }
            variable.exported = true;
        } else {
            self.vars.insert(
                key,
                Variable {
                    name: name.to_string(),
                    value: value.unwrap_or_default().to_string(),
                    exported: true,
                },
            );
        }
    }

    /// Remove a variable.
    pub fn unset_var(&mut self, name: &str) {
        self.vars.remove(&normalize_name(name));
    }

    /// Remove a variable from the exported environment while keeping its
    /// value available to the shell.
    pub fn unexport_var(&mut self, name: &str) {
        if let Some(variable) = self.vars.get_mut(&normalize_name(name)) {
            variable.exported = false;
        }
    }

    /// Set a temporary variable for the duration of a command.
    ///
    /// Temporary assignments are exported so that external commands and
    /// functions called by the command observe them. The returned value is
    /// the previous variable definition, if any, for [`restore_var`].
    ///
    /// [`restore_var`]: Shell::restore_var
    pub fn save_and_set_temp_var(&mut self, name: &str, value: String) -> Option<Variable> {
        let key = normalize_name(name);
        let previous = self.vars.get(&key).cloned();
        self.vars.insert(
            key,
            Variable {
                name: name.to_string(),
                value,
                exported: true,
            },
        );
        previous
    }

    /// Restore a variable saved by [`Shell::save_and_set_temp_var`].
    pub fn restore_var(&mut self, name: &str, previous: Option<Variable>) {
        let key = normalize_name(name);
        match previous {
            Some(variable) => {
                self.vars.insert(key, variable);
            }
            None => {
                self.vars.remove(&key);
            }
        }
    }

    /// Iterate over exported variables in stable order.
    pub fn exported_vars(&self) -> impl Iterator<Item = (&str, &str)> {
        self.vars
            .values()
            .filter(|variable| variable.exported)
            .map(|variable| (variable.name.as_str(), variable.value.as_str()))
    }

    /// Return the current value of `IFS`, or the default field separators.
    pub fn ifs(&self) -> String {
        self.get_var("IFS")
            .map(str::to_owned)
            .unwrap_or_else(|| " \t\n".to_string())
    }

    /// Return the short option letters for `$-`.
    pub fn option_flags(&self) -> String {
        let mut flags = String::new();
        if self.options.errexit {
            flags.push('e');
        }
        if self.options.nounset {
            flags.push('u');
        }
        if self.options.xtrace {
            flags.push('x');
        }
        if self.options.pipefail {
            flags.push('p');
        }
        flags
    }

    /// Load the interactive history file, if configured.
    pub fn load_history(&mut self) {
        if !self.history_enabled {
            return;
        }
        if let Some(path) = &self.history_file {
            if let Ok(contents) = fs::read_to_string(path) {
                self.history = contents.lines().map(str::to_owned).collect();
            }
        }
    }

    /// Persist interactive history when configured.
    pub fn save_history(&self) {
        if !self.history_enabled {
            return;
        }
        let Some(path) = &self.history_file else {
            return;
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let contents = self.history.join("\n");
        let contents = if contents.is_empty() {
            contents
        } else {
            format!("{contents}\n")
        };
        let _ = fs::write(path, contents);
    }

    /// Find an executable for a command name.
    ///
    /// Names containing a path separator are used directly. Other names are
    /// searched in `PATH`; Windows additionally applies `PATHEXT`.
    pub fn find_program(&self, name: &str) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }
        #[cfg(windows)]
        {
            self.find_program_windows(name)
        }
        #[cfg(not(windows))]
        {
            self.find_program_unix(name)
        }
    }

    /// List command names found in `PATH` for interactive completion.
    pub fn path_commands(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let Some(path) = self.get_var("PATH") else {
            return names;
        };
        #[cfg(windows)]
        {
            let extensions = self.pathext();
            for directory in path.split(';') {
                let base = if directory.is_empty() {
                    Path::new(".")
                } else {
                    Path::new(directory)
                };
                let Ok(entries) = fs::read_dir(base) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    let lower = file_name.to_ascii_lowercase();
                    let matches_extension = extensions
                        .iter()
                        .any(|extension| lower.ends_with(&extension.to_ascii_lowercase()));
                    if matches_extension && is_file(&entry.path()) {
                        names.insert(file_name);
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            for directory in path.split(':') {
                let base = if directory.is_empty() {
                    Path::new(".")
                } else {
                    Path::new(directory)
                };
                let Ok(entries) = fs::read_dir(base) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if !is_executable(&entry.path()) {
                        continue;
                    }
                    let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    names.insert(file_name);
                }
            }
        }
        names
    }

    #[cfg(not(windows))]
    fn find_program_unix(&self, name: &str) -> Option<PathBuf> {
        if name.contains('/') {
            let path = PathBuf::from(name);
            return is_file(&path).then_some(path);
        }
        let path = self.get_var("PATH")?;
        for directory in path.split(':') {
            let base = if directory.is_empty() {
                Path::new(".")
            } else {
                Path::new(directory)
            };
            let candidate = base.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    #[cfg(windows)]
    fn find_program_windows(&self, name: &str) -> Option<PathBuf> {
        let extensions = self.pathext();
        if name.contains('/') || name.contains('\\') || has_drive_prefix(name) {
            return windows_candidate(Path::new(""), name, &extensions);
        }
        let path = self.get_var("PATH")?;
        for directory in path.split(';') {
            let base = if directory.is_empty() {
                Path::new(".")
            } else {
                Path::new(directory)
            };
            if let Some(candidate) = windows_candidate(base, name, &extensions) {
                return Some(candidate);
            }
        }
        None
    }

    #[cfg(windows)]
    fn pathext(&self) -> Vec<String> {
        self.get_var("PATHEXT")
            .map(str::to_owned)
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

fn state_var(name: &str) -> Option<String> {
    env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

fn is_internal_state_name(name: &str) -> bool {
    INTERNAL_STATE_VARS.contains(&name)
}

fn normalize_name(name: &str) -> String {
    if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.to_string()
    }
}

/// Encode arbitrary Unicode text as lowercase hexadecimal.
pub fn hex_encode(input: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(input.len() * 2);
    for &byte in input.as_bytes() {
        encoded.push(DIGITS[(byte >> 4) as usize] as char);
        encoded.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    encoded
}

/// Decode lowercase or uppercase hexadecimal text back into a string.
pub fn hex_decode(input: &str) -> Option<String> {
    if input.len() % 2 != 0 {
        return None;
    }
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = hex_value(pair[0])?;
        let low = hex_value(pair[1])?;
        decoded.push((high << 4) | low);
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Return true when `name` is acceptable as an alias name.
pub fn is_valid_alias_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '=' | '|' | '&' | ';' | '<' | '>' | '(' | ')' | '$' | '\'' | '"' | '`' | '\\'
                )
        })
}

fn is_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn is_executable(path: &Path) -> bool {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(windows)]
fn has_drive_prefix(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(windows)]
fn windows_candidate(base: &Path, name: &str, extensions: &[String]) -> Option<PathBuf> {
    let direct = base.join(name);
    if is_file(&direct) {
        return Some(direct);
    }
    if Path::new(name).extension().is_none() {
        for extension in extensions {
            let candidate = if base.as_os_str().is_empty() {
                PathBuf::from(format!("{name}{extension}"))
            } else {
                base.join(format!("{name}{extension}"))
            };
            if is_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Return the user's home directory using platform-appropriate variables.
pub fn home_dir() -> Option<PathBuf> {
    if let Some(home) = env::var_os("HOME") {
        if !home.is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    if let Some(profile) = env::var_os("USERPROFILE") {
        if !profile.is_empty() {
            return Some(PathBuf::from(profile));
        }
    }
    let drive = env::var_os("HOMEDRIVE")?;
    let path = env::var_os("HOMEPATH")?;
    if drive.is_empty() || path.is_empty() {
        return None;
    }
    let mut combined = PathBuf::from(drive);
    combined.push(path);
    Some(combined)
}

/// Return the per-user configuration root.
pub fn config_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA") {
            if !appdata.is_empty() {
                return Some(PathBuf::from(appdata));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        return home_dir().map(|home| home.join("Library").join("Application Support"));
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg));
            }
        }
        home_dir().map(|home| home.join(".config"))
    }
}

/// Return the path of the interactive startup file, if configured.
pub fn rc_path() -> Option<PathBuf> {
    if let Some(value) = env::var_os("SUSH_RC") {
        if value.is_empty() {
            return None;
        }
        return Some(PathBuf::from(value));
    }
    config_root().map(|root| root.join("sush").join("sushrc"))
}

/// Return the path of the interactive history file, if configured.
pub fn history_path() -> Option<PathBuf> {
    if let Some(value) = env::var_os("SUSH_HISTORY") {
        if value.is_empty() {
            return None;
        }
        return Some(PathBuf::from(value));
    }
    config_root().map(|root| root.join("sush").join("history"))
}

/// Render a directory for the prompt, abbreviating the home directory.
pub fn display_path(path: &Path) -> String {
    if let Some(home) = home_dir() {
        if let Ok(relative) = path.strip_prefix(&home) {
            if relative.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!(
                "~{}{}",
                std::path::MAIN_SEPARATOR,
                relative.to_string_lossy()
            );
        }
    }
    let rendered = path.to_string_lossy().into_owned();
    if rendered.is_empty() {
        ".".to_string()
    } else {
        rendered
    }
}

/// Build the default interactive prompt.
pub fn prompt(shell: &Shell) -> String {
    let directory = env::current_dir()
        .map(|path| display_path(&path))
        .unwrap_or_else(|_| "?".to_string());
    if shell.last_status == 0 {
        format!("sush {directory} $ ")
    } else {
        format!("sush {directory} [{}] $ ", shell.last_status)
    }
}
