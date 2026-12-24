//! Shell builtins.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{ErrorKind, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{Control, Error, Result};
use crate::io::ShellIo;
use crate::parser;
use crate::platform;
use crate::shell::{self, Shell};

/// Execute a builtin. Returns `None` when `name` is not a builtin.
pub fn dispatch(
    shell: &mut Shell,
    name: &str,
    args: &[String],
    io: &ShellIo,
) -> Option<Result<i32>> {
    let result = match name {
        ":" | "true" => Ok(0),
        "false" => Ok(1),
        "alias" => builtin_alias(shell, args, io),
        "break" => builtin_break_continue(shell, "break", args),
        "cd" => builtin_cd(shell, args, io),
        "command" => builtin_command(shell, args, io),
        "continue" => builtin_break_continue(shell, "continue", args),
        "echo" => builtin_echo(args, io),
        "env" => builtin_env(shell, args, io),
        "eval" => builtin_eval(shell, args, io),
        "exit" => builtin_exit(shell, args, io),
        "export" => builtin_export(shell, args, io),
        "history" => builtin_history(shell, args, io),
        "help" => builtin_help(args, io),
        "jobs" => builtin_jobs(shell, args, io),
        "printf" => builtin_printf(args, io),
        "pwd" => builtin_pwd(io),
        "read" => builtin_read(shell, args, io),
        "return" => builtin_return(shell, args),
        "set" => builtin_set(shell, args, io),
        "shift" => builtin_shift(shell, args),
        "source" | "." => builtin_source(shell, name, args, io),
        "test" => builtin_test("test", args),
        "type" => builtin_type(shell, args, io),
        "unalias" => builtin_unalias(shell, args, io),
        "unset" => builtin_unset(shell, args, io),
        "wait" => builtin_wait(shell, args, io),
        "[" => builtin_test("[", args),
        _ => return None,
    };
    Some(result)
}

/// Return true when `name` names a builtin.
pub fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        ":" | "true"
            | "false"
            | "["
            | "alias"
            | "break"
            | "cd"
            | "command"
            | "continue"
            | "echo"
            | "env"
            | "eval"
            | "exit"
            | "export"
            | "history"
            | "help"
            | "jobs"
            | "printf"
            | "pwd"
            | "read"
            | "return"
            | "set"
            | "shift"
            | "source"
            | "."
            | "test"
            | "type"
            | "unalias"
            | "unset"
            | "wait"
    )
}

/// Return every builtin name known to the shell.
pub fn builtin_names() -> impl Iterator<Item = &'static str> {
    BUILTIN_HELP.iter().map(|(name, _)| *name)
}

/// Quote a string for display in a form that can be pasted back into Sush.
pub fn quote_shell_word(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let safe = value.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '_' | '-' | '.' | '/' | ':' | '+' | ',' | '@' | '%' | '='
            )
    });
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn write_stdout(io: &ShellIo, text: &str) -> Result<()> {
    let mut output = io.stdout()?;
    output.write_all(text.as_bytes())?;
    output.flush()?;
    Ok(())
}

fn builtin_echo(args: &[String], io: &ShellIo) -> Result<i32> {
    let mut newline = true;
    let mut escapes = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg.len() > 1
            && arg.starts_with('-')
            && arg[1..].chars().all(|ch| matches!(ch, 'n' | 'e' | 'E'))
        {
            for ch in arg[1..].chars() {
                match ch {
                    'n' => newline = false,
                    'e' => escapes = true,
                    'E' => escapes = false,
                    _ => {}
                }
            }
            index += 1;
        } else {
            break;
        }
    }
    let mut output = String::new();
    for (position, arg) in args[index..].iter().enumerate() {
        if position > 0 {
            output.push(' ');
        }
        if escapes {
            let (decoded, stop) = decode_escapes(arg, true);
            output.push_str(&decoded);
            if stop {
                newline = false;
                break;
            }
        } else {
            output.push_str(arg);
        }
    }
    if newline {
        output.push('\n');
    }
    write_stdout(io, &output)?;
    Ok(0)
}

fn builtin_pwd(io: &ShellIo) -> Result<i32> {
    match env::current_dir() {
        Ok(path) => {
            write_stdout(io, &format!("{}\n", path.to_string_lossy()))?;
            Ok(0)
        }
        Err(error) => Err(Error::message(format!("pwd: {error}"))),
    }
}

fn builtin_cd(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-L" | "-P" => index += 1,
            "--" => {
                index += 1;
                break;
            }
            _ => break,
        }
    }
    let operands = &args[index..];
    let (target, print_directory) = match operands.len() {
        0 => {
            let home = shell
                .get_var("HOME")
                .map(str::to_owned)
                .or_else(|| shell::home_dir().map(|path| path.to_string_lossy().into_owned()))
                .ok_or_else(|| Error::message("cd: HOME is not set"))?;
            (home, false)
        }
        1 if operands[0] == "-" => {
            let old = shell
                .get_var("OLDPWD")
                .map(str::to_owned)
                .ok_or_else(|| Error::message("cd: OLDPWD is not set"))?;
            (old, true)
        }
        1 => (operands[0].clone(), false),
        _ => return Err(Error::message("cd: too many arguments")),
    };
    if target.is_empty() {
        return Ok(0);
    }
    let previous = env::current_dir().ok();
    env::set_current_dir(&target)
        .map_err(|error| Error::message(format!("cd: {target}: {error}")))?;
    let current = env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| target.clone());
    if let Some(previous) = previous {
        shell.define_var("OLDPWD", previous.to_string_lossy().into_owned(), true);
    }
    shell.define_var("PWD", current.clone(), true);
    if print_directory {
        write_stdout(io, &format!("{current}\n"))?;
    }
    Ok(0)
}

fn builtin_export(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut index = 0;
    let mut unexport = false;
    let mut print = args.is_empty();
    while index < args.len() {
        match args[index].as_str() {
            "-p" => {
                print = true;
                index += 1;
            }
            "-n" => {
                unexport = true;
                index += 1;
            }
            "--" => {
                index += 1;
                break;
            }
            _ => break,
        }
    }
    if print && index >= args.len() {
        let mut output = String::new();
        for variable in shell.vars.values().filter(|variable| variable.exported) {
            output.push_str("export ");
            output.push_str(&variable.name);
            output.push('=');
            output.push_str(&quote_shell_word(&variable.value));
            output.push('\n');
        }
        write_stdout(io, &output)?;
        return Ok(0);
    }
    if args.is_empty() {
        return Ok(0);
    }
    let mut status = 0;
    for argument in &args[index..] {
        if let Some((name, value)) = argument.split_once('=') {
            if !parser::is_valid_name(name) {
                write_stderr(
                    io,
                    &format!("sush: export: `{name}`: not a valid identifier\n"),
                )?;
                status = 1;
                continue;
            }
            if unexport {
                shell.set_var(name, value);
                shell.unexport_var(name);
            } else {
                shell.export_var(name, Some(value));
            }
        } else {
            let name = argument.as_str();
            if !parser::is_valid_name(name) {
                write_stderr(
                    io,
                    &format!("sush: export: `{name}`: not a valid identifier\n"),
                )?;
                status = 1;
                continue;
            }
            if unexport {
                shell.unexport_var(name);
            } else {
                shell.export_var(name, None);
            }
        }
    }
    Ok(status)
}

fn builtin_unset(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut index = 0;
    let mut functions = false;
    while index < args.len() {
        match args[index].as_str() {
            "-f" => {
                functions = true;
                index += 1;
            }
            "-v" => {
                functions = false;
                index += 1;
            }
            "--" => {
                index += 1;
                break;
            }
            _ => break,
        }
    }
    let mut status = 0;
    for name in &args[index..] {
        if functions {
            shell.functions.remove(name);
        } else {
            if !parser::is_valid_name(name) {
                write_stderr(
                    io,
                    &format!("sush: unset: `{name}`: not a valid identifier\n"),
                )?;
                status = 1;
                continue;
            }
            shell.unset_var(name);
        }
    }
    Ok(status)
}

fn builtin_set(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    if args.is_empty() {
        let mut output = String::new();
        for variable in shell.vars.values() {
            output.push_str(&variable.name);
            output.push('=');
            output.push_str(&quote_shell_word(&variable.value));
            output.push('\n');
        }
        write_stdout(io, &output)?;
        return Ok(0);
    }
    let mut index = 0;
    let mut positional: Option<Vec<String>> = None;
    while index < args.len() {
        let argument = &args[index];
        if argument == "--" {
            positional = Some(args[index + 1..].to_vec());
            break;
        }
        if argument == "completion-ignore-case" {
            let Some(value) = args.get(index + 1) else {
                return Err(Error::message(
                    "set: `completion-ignore-case` requires `on` or `off`",
                ));
            };
            let enable = match value.as_str() {
                "on" => true,
                "off" => false,
                _ => {
                    return Err(Error::message(
                        "set: `completion-ignore-case` requires `on` or `off`",
                    ))
                }
            };
            shell.options.completion_ignore_case = enable;
            index += 2;
            continue;
        }
        if argument.len() > 1 && (argument.starts_with('-') || argument.starts_with('+')) {
            let enable = argument.starts_with('-');
            let mut offset = 1;
            let characters: Vec<char> = argument.chars().collect();
            while offset < characters.len() {
                match characters[offset] {
                    'e' => shell.options.errexit = enable,
                    'u' => shell.options.nounset = enable,
                    'x' => shell.options.xtrace = enable,
                    'o' => {
                        let Some(option_name) = args.get(index + 1) else {
                            return Err(Error::message("set: -o requires an option name"));
                        };
                        set_named_option(shell, option_name, enable)?;
                        index += 1;
                    }
                    other => {
                        return Err(Error::message(format!(
                            "set: `{other}` is not a supported option"
                        )))
                    }
                }
                offset += 1;
            }
            index += 1;
        } else {
            positional = Some(args[index..].to_vec());
            break;
        }
    }
    if let Some(values) = positional {
        shell.args = values;
    }
    Ok(0)
}

fn set_named_option(shell: &mut Shell, name: &str, enable: bool) -> Result<()> {
    match name {
        "errexit" => shell.options.errexit = enable,
        "nounset" => shell.options.nounset = enable,
        "xtrace" => shell.options.xtrace = enable,
        "pipefail" => shell.options.pipefail = enable,
        "completion-ignore-case" => shell.options.completion_ignore_case = enable,
        other => {
            return Err(Error::message(format!(
                "set: `{other}` is not a supported option"
            )))
        }
    }
    Ok(())
}

fn builtin_shift(shell: &mut Shell, args: &[String]) -> Result<i32> {
    if args.len() > 1 {
        return Err(Error::message("shift: too many arguments"));
    }
    let count = if let Some(argument) = args.first() {
        argument
            .parse::<usize>()
            .map_err(|_| Error::message(format!("shift: `{argument}` is not a number")))?
    } else {
        1
    };
    if count > shell.args.len() {
        return Err(Error::message("shift: shift count out of range"));
    }
    shell.args.drain(..count);
    Ok(0)
}

fn builtin_env(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut index = 0;
    let mut clear = false;
    if args.get(index).map(String::as_str) == Some("-i") {
        clear = true;
        index += 1;
    }
    let mut assignments = Vec::new();
    while index < args.len() {
        let argument = &args[index];
        if let Some((name, value)) = argument.split_once('=') {
            if !parser::is_valid_name(name) {
                break;
            }
            assignments.push((name.to_string(), value.to_string()));
            index += 1;
        } else {
            break;
        }
    }
    if index >= args.len() {
        let mut environment: BTreeMap<String, String> = BTreeMap::new();
        if !clear {
            for (name, value) in shell.exported_vars() {
                environment.insert(name.to_string(), value.to_string());
            }
        }
        for (name, value) in &assignments {
            environment.insert(name.clone(), value.clone());
        }
        let mut output = String::new();
        for (name, value) in environment {
            output.push_str(&name);
            output.push('=');
            output.push_str(&value);
            output.push('\n');
        }
        write_stdout(io, &output)?;
        return Ok(0);
    }
    let command = args[index..].to_vec();
    let saved_vars = shell.vars.clone();
    if clear {
        for variable in shell.vars.values_mut() {
            variable.exported = false;
        }
    }
    let mut saved_assignments = Vec::new();
    for (name, value) in assignments {
        saved_assignments.push((name.clone(), shell.save_and_set_temp_var(&name, value)));
    }
    let result = shell.execute_external(&command, io);
    for (name, previous) in saved_assignments.into_iter().rev() {
        shell.restore_var(&name, previous);
    }
    if clear {
        shell.vars = saved_vars;
    }
    result
}

fn builtin_exit(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let code = if let Some(argument) = args.first() {
        match argument.parse::<i32>() {
            Ok(code) => code,
            Err(_) => {
                write_stderr(
                    io,
                    &format!("sush: exit: {argument}: numeric argument required\n"),
                )?;
                return Err(Error::Control(Control::Exit(2)));
            }
        }
    } else {
        shell.last_status
    };
    Err(Error::Control(Control::Exit(code)))
}

fn builtin_return(shell: &mut Shell, args: &[String]) -> Result<i32> {
    if shell.function_depth == 0 && shell.source_depth == 0 {
        return Err(Error::message(
            "return: can only return from a function or sourced script",
        ));
    }
    let code = if let Some(argument) = args.first() {
        argument
            .parse::<i32>()
            .map_err(|_| Error::message(format!("return: `{argument}` is not a number")))?
    } else {
        shell.last_status
    };
    Err(Error::Control(Control::Return(code)))
}

fn builtin_break_continue(shell: &mut Shell, name: &str, args: &[String]) -> Result<i32> {
    let count = if let Some(argument) = args.first() {
        argument
            .parse::<u32>()
            .map_err(|_| Error::message(format!("{name}: `{argument}` is not a number")))?
    } else {
        1
    };
    if count == 0 {
        return Err(Error::message(format!(
            "{name}: loop count must be at least 1"
        )));
    }
    let _ = shell;
    if name == "break" {
        Err(Error::Control(Control::Break(count)))
    } else {
        Err(Error::Control(Control::Continue(count)))
    }
}

fn builtin_alias(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    if args.is_empty() || args == ["-p"] {
        let mut output = String::new();
        for (name, value) in &shell.aliases {
            output.push_str("alias ");
            output.push_str(name);
            output.push('=');
            output.push_str(&quote_shell_word(value));
            output.push('\n');
        }
        write_stdout(io, &output)?;
        return Ok(0);
    }
    let mut status = 0;
    for argument in args {
        if let Some((name, value)) = argument.split_once('=') {
            if !shell::is_valid_alias_name(name) {
                write_stderr(io, &format!("sush: alias: `{name}`: invalid alias name\n"))?;
                status = 1;
                continue;
            }
            shell.aliases.insert(name.to_string(), value.to_string());
        } else if let Some(value) = shell.aliases.get(argument) {
            write_stdout(
                io,
                &format!("alias {argument}={}\n", quote_shell_word(value)),
            )?;
        } else {
            write_stderr(io, &format!("sush: alias: {argument}: not found\n"))?;
            status = 1;
        }
    }
    Ok(status)
}

fn builtin_unalias(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    if args.is_empty() {
        return Err(Error::message("unalias: usage: unalias [-a] name ..."));
    }
    if args.iter().any(|argument| argument == "-a") {
        shell.aliases.clear();
        return Ok(0);
    }
    let mut status = 0;
    for name in args {
        if shell.aliases.remove(name).is_none() {
            write_stderr(io, &format!("sush: unalias: {name}: not found\n"))?;
            status = 1;
        }
    }
    Ok(status)
}

fn builtin_type(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut output = String::new();
    let mut status = 0;
    for name in args {
        if let Some(value) = shell.aliases.get(name) {
            output.push_str(&format!(
                "{name} is aliased to {}\n",
                quote_shell_word(value)
            ));
        } else if shell.functions.contains_key(name) {
            output.push_str(&format!("{name} is a shell function\n"));
        } else if is_builtin(name) {
            output.push_str(&format!("{name} is a shell builtin\n"));
        } else if let Some(path) = shell.find_program(name) {
            output.push_str(&format!("{name} is {}\n", path.to_string_lossy()));
        } else {
            write_stderr(io, &format!("sush: type: {name}: not found\n"))?;
            status = 1;
        }
    }
    write_stdout(io, &output)?;
    Ok(status)
}

fn builtin_eval(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    if args.is_empty() {
        return Ok(0);
    }
    let source = args.join(" ");
    let script = parser::parse_complete(&source)?;
    shell.run_script_inner(&script, io, true)
}

fn builtin_source(shell: &mut Shell, name: &str, args: &[String], io: &ShellIo) -> Result<i32> {
    let Some(file) = args.first() else {
        return Err(Error::message(format!(
            "{name}: filename argument required"
        )));
    };
    let Some(path) = find_source_file(shell, file) else {
        return Err(Error::message(format!(
            "{name}: {file}: No such file or directory"
        )));
    };
    let content = fs::read_to_string(&path)
        .map_err(|error| Error::message(format!("{name}: {}: {error}", path.display())))?;
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let script = parser::parse_complete(content)?;
    let saved_args = if args.len() > 1 {
        Some(std::mem::replace(&mut shell.args, args[1..].to_vec()))
    } else {
        None
    };
    shell.source_depth += 1;
    let result = shell.run_script_inner(&script, io, true);
    shell.source_depth -= 1;
    if let Some(saved) = saved_args {
        shell.args = saved;
    }
    match result {
        Err(Error::Control(Control::Return(status))) => Ok(status),
        other => other,
    }
}

fn find_source_file(shell: &Shell, name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    let direct =
        name.contains('/') || (cfg!(windows) && name.contains('\\')) || candidate.is_absolute();
    if direct || candidate.is_file() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let path = shell.get_var("PATH")?;
    #[cfg(windows)]
    let directories = path.split(';');
    #[cfg(not(windows))]
    let directories = path.split(':');
    for directory in directories {
        let base = if directory.is_empty() {
            Path::new(".")
        } else {
            Path::new(directory)
        };
        let candidate = base.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn builtin_command(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut index = 0;
    let mut print_name = false;
    let mut describe = false;
    while index < args.len() {
        match args[index].as_str() {
            "-p" => index += 1,
            "-v" => {
                print_name = true;
                index += 1;
            }
            "-V" => {
                describe = true;
                index += 1;
            }
            "--" => {
                index += 1;
                break;
            }
            _ => break,
        }
    }
    if index >= args.len() {
        return Ok(0);
    }
    if print_name || describe {
        let mut output = String::new();
        let mut status = 0;
        for name in &args[index..] {
            if let Some(value) = shell.aliases.get(name) {
                if describe {
                    output.push_str(&format!(
                        "{name} is aliased to {}\n",
                        quote_shell_word(value)
                    ));
                } else {
                    output.push_str(&format!("alias {name}={}\n", quote_shell_word(value)));
                }
            } else if shell.functions.contains_key(name) {
                if describe {
                    output.push_str(&format!("{name} is a shell function\n"));
                } else {
                    output.push_str(&format!("{name}\n"));
                }
            } else if is_builtin(name) {
                if describe {
                    output.push_str(&format!("{name} is a shell builtin\n"));
                } else {
                    output.push_str(&format!("{name}\n"));
                }
            } else if let Some(path) = shell.find_program(name) {
                if describe {
                    output.push_str(&format!("{name} is {}\n", path.to_string_lossy()));
                } else {
                    output.push_str(&format!("{}\n", path.to_string_lossy()));
                }
            } else {
                if describe {
                    write_stderr(io, &format!("sush: command: {name}: not found\n"))?;
                }
                status = 1;
            }
        }
        write_stdout(io, &output)?;
        return Ok(status);
    }
    let name = &args[index];
    if is_builtin(name) {
        if let Some(result) = dispatch(shell, name, &args[index + 1..], io) {
            return result;
        }
    }
    shell.execute_external(&args[index..], io)
}

fn builtin_read(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut raw_mode = false;
    let mut prompt: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-r" => {
                raw_mode = true;
                index += 1;
            }
            "-p" => {
                let Some(text) = args.get(index + 1) else {
                    return Err(Error::message("read: -p requires an argument"));
                };
                prompt = Some(text.clone());
                index += 2;
            }
            "--" => {
                index += 1;
                break;
            }
            _ => break,
        }
    }
    let names: Vec<String> = if index >= args.len() {
        vec!["REPLY".to_string()]
    } else {
        args[index..].to_vec()
    };
    for name in &names {
        if !parser::is_valid_name(name) {
            return Err(Error::message(format!(
                "read: `{name}`: not a valid identifier"
            )));
        }
    }
    if let Some(prompt) = &prompt {
        write_stderr(io, prompt)?;
    }
    let mut reader = io.stdin()?;
    let (mut bytes, newline) = read_logical_line(reader.as_mut(), raw_mode)?;
    if newline && bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let ifs = shell.ifs();
    if names.len() == 1 {
        let atoms = read_atoms(&text, raw_mode);
        let mut value = String::new();
        for (ch, _) in atoms {
            value.push(ch);
        }
        let value = value
            .trim_matches(|ch: char| ifs.contains(ch) && is_ifs_whitespace(ch))
            .to_string();
        shell.set_var(&names[0], value);
    } else {
        let fields = read_fields(&text, &ifs, raw_mode);
        let count = names.len();
        for (position, name) in names.iter().enumerate() {
            if position + 1 == count {
                let value = if fields.len() > position {
                    match ifs.chars().next() {
                        Some(separator) => fields[position..].join(&separator.to_string()),
                        None => fields[position..].join(""),
                    }
                } else {
                    String::new()
                };
                shell.set_var(name, value);
            } else {
                shell.set_var(name, fields.get(position).cloned().unwrap_or_default());
            }
        }
    }
    Ok(if newline { 0 } else { 1 })
}

fn read_byte(reader: &mut dyn Read) -> Result<Option<u8>> {
    let mut buffer = [0u8; 1];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(buffer[0])),
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                if platform::interrupt_requested() {
                    return Err(Error::Interrupted);
                }
            }
            Err(error) => return Err(Error::Io(error)),
        }
    }
}

fn read_logical_line(reader: &mut dyn Read, raw_mode: bool) -> Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    loop {
        let Some(byte) = read_byte(reader)? else {
            return Ok((bytes, false));
        };
        if !raw_mode && byte == b'\\' {
            let Some(next) = read_byte(reader)? else {
                return Ok((bytes, false));
            };
            if next == b'\n' {
                continue;
            }
            if next == b'\r' {
                if let Some(after) = read_byte(reader)? {
                    if after == b'\n' {
                        continue;
                    }
                    bytes.push(b'\\');
                    bytes.push(b'\r');
                    bytes.push(after);
                    continue;
                }
                bytes.push(b'\\');
                bytes.push(b'\r');
                return Ok((bytes, false));
            }
            bytes.push(b'\\');
            bytes.push(next);
            continue;
        }
        if byte == b'\n' {
            return Ok((bytes, true));
        }
        bytes.push(byte);
    }
}

fn is_ifs_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n')
}

fn read_atoms(text: &str, raw_mode: bool) -> Vec<(char, bool)> {
    let chars: Vec<char> = text.chars().collect();
    let mut atoms = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if !raw_mode && chars[index] == '\\' {
            if let Some(&next) = chars.get(index + 1) {
                atoms.push((next, true));
                index += 2;
            } else {
                index += 1;
            }
        } else {
            atoms.push((chars[index], false));
            index += 1;
        }
    }
    atoms
}

fn read_fields(text: &str, ifs: &str, raw_mode: bool) -> Vec<String> {
    let atoms = read_atoms(text, raw_mode);
    let mut fields: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut index = 0;
    while index < atoms.len() {
        let (ch, escaped) = atoms[index];
        if !escaped && ifs.contains(ch) {
            if is_ifs_whitespace(ch) {
                let mut end = index;
                while end < atoms.len()
                    && !atoms[end].1
                    && ifs.contains(atoms[end].0)
                    && is_ifs_whitespace(atoms[end].0)
                {
                    end += 1;
                }
                let followed_by_non_whitespace = end < atoms.len()
                    && !atoms[end].1
                    && ifs.contains(atoms[end].0)
                    && !is_ifs_whitespace(atoms[end].0);
                if followed_by_non_whitespace {
                    if !current.is_empty() {
                        fields.push(std::mem::take(&mut current));
                    } else {
                        fields.push(String::new());
                    }
                    index = end + 1;
                } else {
                    if !current.is_empty() {
                        fields.push(std::mem::take(&mut current));
                    }
                    index = end;
                }
            } else {
                fields.push(std::mem::take(&mut current));
                index += 1;
            }
            while index < atoms.len()
                && !atoms[index].1
                && ifs.contains(atoms[index].0)
                && is_ifs_whitespace(atoms[index].0)
            {
                index += 1;
            }
        } else {
            current.push(ch);
            index += 1;
        }
    }
    if !current.is_empty() {
        fields.push(current);
    }
    fields
}

#[derive(Default)]
struct PrintfSpec {
    left: bool,
    zero: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    width: usize,
    precision: Option<usize>,
}

fn builtin_printf(args: &[String], io: &ShellIo) -> Result<i32> {
    let Some(format_argument) = args.first() else {
        return Err(Error::message("printf: usage: printf format [arguments]"));
    };
    let (format, mut stop) = decode_escapes(format_argument, true);
    let format_chars: Vec<char> = format.chars().collect();
    let values = &args[1..];
    let mut used = 0usize;
    let mut output = String::new();
    loop {
        let mut consumed_argument = false;
        let mut index = 0usize;
        while index < format_chars.len() {
            if format_chars[index] != '%' {
                output.push(format_chars[index]);
                index += 1;
                continue;
            }
            index += 1;
            if index >= format_chars.len() {
                output.push('%');
                break;
            }
            if format_chars[index] == '%' {
                output.push('%');
                index += 1;
                continue;
            }
            let spec = parse_printf_spec(&format_chars, &mut index)?;
            let Some(&conversion) = format_chars.get(index) else {
                return Err(Error::message("printf: missing format character"));
            };
            index += 1;
            if !matches!(
                conversion,
                's' | 'b'
                    | 'q'
                    | 'c'
                    | 'd'
                    | 'i'
                    | 'u'
                    | 'o'
                    | 'x'
                    | 'X'
                    | 'f'
                    | 'F'
                    | 'e'
                    | 'E'
                    | 'g'
                    | 'G'
            ) {
                return Err(Error::message(format!(
                    "printf: `%{conversion}`: invalid format character"
                )));
            }
            let argument = if used < values.len() {
                consumed_argument = true;
                let argument = values[used].as_str();
                used += 1;
                Some(argument)
            } else {
                None
            };
            let (text, argument_stop) = format_printf_conversion(conversion, argument, &spec)?;
            output.push_str(&text);
            if argument_stop {
                stop = true;
                break;
            }
        }
        if stop || !consumed_argument || used >= values.len() {
            break;
        }
    }
    write_stdout(io, &output)?;
    Ok(0)
}

fn parse_printf_spec(chars: &[char], index: &mut usize) -> Result<PrintfSpec> {
    let mut spec = PrintfSpec::default();
    while let Some(&ch) = chars.get(*index) {
        match ch {
            '-' => spec.left = true,
            '0' => spec.zero = true,
            '+' => spec.plus = true,
            ' ' => spec.space = true,
            '#' => spec.alternate = true,
            _ => break,
        }
        *index += 1;
    }
    let mut width = 0usize;
    while let Some(ch) = chars.get(*index).and_then(|ch| ch.to_digit(10)) {
        width = width.saturating_mul(10).saturating_add(ch as usize);
        if width > 1_000_000 {
            return Err(Error::message("printf: field width is too large"));
        }
        *index += 1;
    }
    spec.width = width;
    if chars.get(*index) == Some(&'.') {
        *index += 1;
        let mut precision = 0usize;
        while let Some(ch) = chars.get(*index).and_then(|ch| ch.to_digit(10)) {
            precision = precision
                .saturating_mul(10)
                .saturating_add(ch as usize)
                .min(1_000_000);
            *index += 1;
        }
        spec.precision = Some(precision);
    }
    if chars.get(*index) == Some(&'*') {
        return Err(Error::message(
            "printf: dynamic field widths are not supported",
        ));
    }
    Ok(spec)
}

fn format_printf_conversion(
    conversion: char,
    argument: Option<&str>,
    spec: &PrintfSpec,
) -> Result<(String, bool)> {
    match conversion {
        's' => {
            let mut value = argument.unwrap_or_default().to_string();
            if let Some(precision) = spec.precision {
                value = value.chars().take(precision).collect();
            }
            Ok((pad_text(&value, spec), false))
        }
        'b' => {
            let (value, stop) = decode_escapes(argument.unwrap_or_default(), true);
            Ok((pad_text(&value, spec), stop))
        }
        'q' => Ok((
            pad_text(&quote_shell_word(argument.unwrap_or_default()), spec),
            false,
        )),
        'c' => {
            let value = argument
                .and_then(|argument| argument.chars().next())
                .map(String::from)
                .unwrap_or_default();
            Ok((pad_text(&value, spec), false))
        }
        'd' | 'i' => {
            let value = parse_printf_integer(argument)?;
            Ok((format_signed(value, spec), false))
        }
        'u' | 'o' | 'x' | 'X' => {
            let value = parse_printf_integer(argument)? as u64;
            Ok((format_unsigned(value, conversion, spec), false))
        }
        'f' | 'F' | 'e' | 'E' | 'g' | 'G' => {
            let value = parse_printf_float(argument)?;
            Ok((format_float(value, conversion, spec), false))
        }
        _ => Err(Error::message(format!(
            "printf: `%{conversion}`: invalid format character"
        ))),
    }
}

fn parse_printf_integer(argument: Option<&str>) -> Result<i64> {
    let Some(argument) = argument else {
        return Ok(0);
    };
    let trimmed = argument.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    let (negative, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let (radix, digits) =
        if let Some(rest) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16, rest)
        } else if rest.len() > 1 && rest.starts_with('0') {
            (8, &rest[1..])
        } else {
            (10, rest)
        };
    let value = u64::from_str_radix(digits, radix)
        .map_err(|_| Error::message(format!("printf: `{argument}`: invalid number")))?;
    let signed = value as i64;
    Ok(if negative {
        signed.wrapping_neg()
    } else {
        signed
    })
}

fn parse_printf_float(argument: Option<&str>) -> Result<f64> {
    let Some(argument) = argument else {
        return Ok(0.0);
    };
    let trimmed = argument.trim();
    if trimmed.is_empty() {
        return Ok(0.0);
    }
    trimmed
        .parse::<f64>()
        .map_err(|_| Error::message(format!("printf: `{argument}`: invalid number")))
}

fn pad_text(value: &str, spec: &PrintfSpec) -> String {
    let length = value.chars().count();
    if length >= spec.width {
        return value.to_string();
    }
    let padding = " ".repeat(spec.width - length);
    if spec.left {
        format!("{value}{padding}")
    } else {
        format!("{padding}{value}")
    }
}

fn pad_numeric(prefix: &str, body: &str, spec: &PrintfSpec, allow_zero: bool) -> String {
    let length = prefix.chars().count() + body.chars().count();
    if length >= spec.width {
        return format!("{prefix}{body}");
    }
    let padding = spec.width - length;
    if spec.left {
        format!("{prefix}{body}{}", " ".repeat(padding))
    } else if spec.zero && allow_zero {
        format!("{prefix}{}{body}", "0".repeat(padding))
    } else {
        format!("{}{prefix}{body}", " ".repeat(padding))
    }
}

fn format_signed(value: i64, spec: &PrintfSpec) -> String {
    let negative = value < 0;
    let magnitude = value.unsigned_abs();
    let mut digits = magnitude.to_string();
    if let Some(precision) = spec.precision {
        if precision == 0 && magnitude == 0 {
            digits.clear();
        }
        while digits.len() < precision {
            digits.insert(0, '0');
        }
    }
    let prefix = if negative {
        "-"
    } else if spec.plus {
        "+"
    } else if spec.space {
        " "
    } else {
        ""
    };
    pad_numeric(prefix, &digits, spec, spec.precision.is_none())
}

fn format_unsigned(value: u64, conversion: char, spec: &PrintfSpec) -> String {
    let mut digits = match conversion {
        'u' => format!("{value}"),
        'o' => format!("{value:o}"),
        'x' => format!("{value:x}"),
        'X' => format!("{value:X}"),
        _ => format!("{value}"),
    };
    if let Some(precision) = spec.precision {
        if precision == 0 && value == 0 {
            digits.clear();
        }
        while digits.len() < precision {
            digits.insert(0, '0');
        }
    }
    let mut prefix = String::new();
    if spec.alternate {
        match conversion {
            'o' => {
                if !digits.starts_with('0') {
                    prefix.push('0');
                }
            }
            'x' => prefix.push_str("0x"),
            'X' => prefix.push_str("0X"),
            _ => {}
        }
    }
    if prefix == "0" && digits.is_empty() {
        digits.push('0');
        prefix.clear();
    }
    pad_numeric(&prefix, &digits, spec, spec.precision.is_none())
}

fn format_float(value: f64, conversion: char, spec: &PrintfSpec) -> String {
    let precision = spec.precision.unwrap_or(6);
    let precision = precision.min(350);
    let negative = value.is_sign_negative();
    let magnitude = value.abs();
    let upper = matches!(conversion, 'E' | 'G');
    let body = match conversion {
        'f' | 'F' => format!("{magnitude:.precision$}"),
        'e' | 'E' => format_exponential(magnitude, precision, upper, spec.alternate),
        'g' | 'G' => format_general(magnitude, precision, upper, spec.alternate),
        _ => format!("{magnitude}"),
    };
    let prefix = if negative {
        "-"
    } else if spec.plus {
        "+"
    } else if spec.space {
        " "
    } else {
        ""
    };
    pad_numeric(prefix, &body, spec, true)
}

fn format_exponential(value: f64, precision: usize, upper: bool, alternate: bool) -> String {
    let raw = format!("{value:.precision$e}");
    let (mantissa, exponent) = raw.split_once('e').unwrap_or((raw.as_str(), "0"));
    let exponent = exponent.parse::<i32>().unwrap_or(0);
    let mut mantissa = mantissa.to_string();
    if alternate && precision == 0 && !mantissa.contains('.') {
        mantissa.push('.');
    }
    format!("{mantissa}{}{exponent:+03}", if upper { 'E' } else { 'e' })
}

fn format_general(value: f64, precision: usize, upper: bool, alternate: bool) -> String {
    let precision = precision.max(1);
    let exponent = if value == 0.0 {
        0
    } else {
        value.log10().floor() as i32
    };
    let mut text = if exponent < -4 || exponent >= precision as i32 {
        format_exponential(value, precision.saturating_sub(1), upper, alternate)
    } else {
        let fractional = (precision as i32 - 1 - exponent).max(0) as usize;
        format!("{value:.fractional$}")
    };
    if !alternate {
        text = trim_general_zeros(&text);
    }
    if upper {
        text = text.to_ascii_uppercase();
    }
    text
}

fn trim_general_zeros(text: &str) -> String {
    if let Some(index) = text.find(|ch| ch == 'e' || ch == 'E') {
        let (mantissa, exponent) = text.split_at(index);
        return format!("{}{}", trim_fraction_zeros(mantissa), exponent);
    }
    trim_fraction_zeros(text)
}

fn trim_fraction_zeros(mantissa: &str) -> String {
    if !mantissa.contains('.') {
        return mantissa.to_string();
    }
    let trimmed = mantissa.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn builtin_test(name: &str, args: &[String]) -> Result<i32> {
    let operands = if name == "[" {
        match args.last().map(String::as_str) {
            Some("]") => &args[..args.len() - 1],
            _ => return Err(Error::message("[: missing `]`")),
        }
    } else {
        args
    };
    Ok(if test_expression(operands)? { 0 } else { 1 })
}

fn test_expression(args: &[String]) -> Result<bool> {
    match args.len() {
        0 => Ok(false),
        1 => Ok(!args[0].is_empty()),
        2 => {
            if args[0] == "!" {
                Ok(args[1].is_empty())
            } else if let Some(value) = test_unary(&args[0], &args[1]) {
                Ok(value)
            } else {
                Err(Error::message(format!(
                    "test: {}: unary operator expected",
                    args[0]
                )))
            }
        }
        _ => {
            let mut parser = TestParser { args, pos: 0 };
            let value = parser.parse_or()?;
            if parser.pos != args.len() {
                return Err(Error::message("test: too many arguments"));
            }
            Ok(value)
        }
    }
}

struct TestParser<'a> {
    args: &'a [String],
    pos: usize,
}

impl TestParser<'_> {
    fn peek(&self) -> Option<&str> {
        self.args.get(self.pos).map(String::as_str)
    }

    fn parse_or(&mut self) -> Result<bool> {
        let mut value = self.parse_and()?;
        while self.peek() == Some("-o") {
            self.pos += 1;
            let right = self.parse_and()?;
            value = value || right;
        }
        Ok(value)
    }

    fn parse_and(&mut self) -> Result<bool> {
        let mut value = self.parse_not()?;
        while self.peek() == Some("-a") {
            self.pos += 1;
            let right = self.parse_not()?;
            value = value && right;
        }
        Ok(value)
    }

    fn parse_not(&mut self) -> Result<bool> {
        if self.peek() == Some("!") {
            self.pos += 1;
            Ok(!self.parse_not()?)
        } else {
            self.parse_primary()
        }
    }

    fn parse_primary(&mut self) -> Result<bool> {
        let Some(current) = self.peek() else {
            return Err(Error::message("test: argument expected"));
        };
        if current == "(" {
            self.pos += 1;
            let value = self.parse_or()?;
            if self.peek() != Some(")") {
                return Err(Error::message("test: `)` expected"));
            }
            self.pos += 1;
            return Ok(value);
        }
        if let Some(operator) = self.args.get(self.pos + 1).map(String::as_str) {
            if is_binary_operator(operator) {
                let Some(right) = self.args.get(self.pos + 2) else {
                    return Err(Error::message("test: argument expected"));
                };
                let value = test_binary(current, operator, right)?;
                self.pos += 3;
                return Ok(value);
            }
        }
        if is_unary_operator(current) {
            if let Some(operand) = self.args.get(self.pos + 1) {
                if operand != ")"
                    && operand != "-a"
                    && operand != "-o"
                    && !is_binary_operator(operand)
                {
                    let value = test_unary(current, operand).unwrap_or(false);
                    self.pos += 2;
                    return Ok(value);
                }
            }
        }
        let value = !current.is_empty();
        self.pos += 1;
        Ok(value)
    }
}

fn is_unary_operator(operator: &str) -> bool {
    matches!(
        operator,
        "-n" | "-z"
            | "-e"
            | "-a"
            | "-f"
            | "-d"
            | "-r"
            | "-w"
            | "-x"
            | "-s"
            | "-L"
            | "-h"
            | "-b"
            | "-c"
            | "-p"
            | "-S"
            | "-u"
            | "-g"
            | "-t"
    )
}

fn is_binary_operator(operator: &str) -> bool {
    matches!(
        operator,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "-nt"
            | "-ot"
            | "-ef"
    )
}

fn test_unary(operator: &str, operand: &str) -> Option<bool> {
    let metadata = fs::metadata(operand).ok();
    match operator {
        "-n" => Some(!operand.is_empty()),
        "-z" => Some(operand.is_empty()),
        "-e" | "-a" => Some(metadata.is_some()),
        "-f" => Some(metadata.map(|meta| meta.is_file()).unwrap_or(false)),
        "-d" => Some(metadata.map(|meta| meta.is_dir()).unwrap_or(false)),
        "-s" => Some(metadata.map(|meta| meta.len() > 0).unwrap_or(false)),
        "-L" | "-h" => Some(
            fs::symlink_metadata(operand)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false),
        ),
        "-r" | "-w" | "-x" => {
            let Some(metadata) = metadata else {
                return Some(false);
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = metadata.permissions().mode();
                let mask = match operator {
                    "-r" => 0o444,
                    "-w" => 0o222,
                    _ => 0o111,
                };
                Some(mode & mask != 0)
            }
            #[cfg(not(unix))]
            {
                Some(match operator {
                    "-w" => !metadata.permissions().readonly(),
                    _ => true,
                })
            }
        }
        "-b" | "-c" | "-p" | "-S" => {
            let Some(metadata) = metadata else {
                return Some(false);
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt;
                let file_type = metadata.file_type();
                Some(match operator {
                    "-b" => file_type.is_block_device(),
                    "-c" => file_type.is_char_device(),
                    "-p" => file_type.is_fifo(),
                    _ => file_type.is_socket(),
                })
            }
            #[cfg(not(unix))]
            {
                let _ = metadata;
                Some(false)
            }
        }
        "-u" | "-g" => {
            let Some(metadata) = metadata else {
                return Some(false);
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = metadata.permissions().mode();
                Some(if operator == "-u" {
                    mode & 0o4000 != 0
                } else {
                    mode & 0o2000 != 0
                })
            }
            #[cfg(not(unix))]
            {
                let _ = metadata;
                Some(false)
            }
        }
        "-t" => {
            let Ok(fd) = operand.parse::<i32>() else {
                return Some(false);
            };
            Some(match fd {
                0 => std::io::stdin().is_terminal(),
                1 => std::io::stdout().is_terminal(),
                2 => std::io::stderr().is_terminal(),
                _ => false,
            })
        }
        _ => None,
    }
}

fn test_binary(left: &str, operator: &str, right: &str) -> Result<bool> {
    match operator {
        "=" | "==" => Ok(left == right),
        "!=" => Ok(left != right),
        "<" => Ok(left < right),
        ">" => Ok(left > right),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let left = parse_test_integer(left)?;
            let right = parse_test_integer(right)?;
            Ok(match operator {
                "-eq" => left == right,
                "-ne" => left != right,
                "-lt" => left < right,
                "-le" => left <= right,
                "-gt" => left > right,
                _ => left >= right,
            })
        }
        "-nt" | "-ot" => {
            let left_time = fs::metadata(left).and_then(|meta| meta.modified()).ok();
            let right_time = fs::metadata(right).and_then(|meta| meta.modified()).ok();
            match (left_time, right_time) {
                (Some(left_time), Some(right_time)) => Ok(if operator == "-nt" {
                    left_time > right_time
                } else {
                    left_time < right_time
                }),
                (Some(_), None) => Ok(operator == "-nt"),
                _ => Ok(false),
            }
        }
        "-ef" => Ok(same_file(left, right)),
        _ => Err(Error::message(format!(
            "test: {operator}: binary operator expected"
        ))),
    }
}

fn parse_test_integer(text: &str) -> Result<i64> {
    text.trim()
        .parse::<i64>()
        .map_err(|_| Error::message(format!("test: {text}: integer expression expected")))
}

fn same_file(left: &str, right: &str) -> bool {
    let (Ok(left_meta), Ok(right_meta)) = (fs::metadata(left), fs::metadata(right)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        left_meta.dev() == right_meta.dev() && left_meta.ino() == right_meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (left_meta, right_meta);
        match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }
}

fn builtin_jobs(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    let mut long = false;
    let mut pids_only = false;
    for argument in args {
        match argument.as_str() {
            "-l" => long = true,
            "-p" => pids_only = true,
            other => return Err(Error::message(format!("jobs: `{other}`: invalid option"))),
        }
    }
    let mut output = String::new();
    for job in shell.jobs.iter_mut() {
        job.poll();
        if pids_only {
            output.push_str(&format!("{}\n", job.pid));
            continue;
        }
        let state = match job.status {
            Some(code) => format!("Done({code})"),
            None => "Running".to_string(),
        };
        if long {
            output.push_str(&format!(
                "[{}] {} {} {}\n",
                job.id, job.pid, state, job.command
            ));
        } else {
            output.push_str(&format!("[{}] {} {}\n", job.id, state, job.command));
        }
    }
    write_stdout(io, &output)?;
    Ok(0)
}

fn builtin_wait(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    if args.is_empty() {
        let jobs = std::mem::take(&mut shell.jobs);
        for mut job in jobs {
            if let Some(mut child) = job.child.take() {
                let _ = child.wait();
            }
        }
        return Ok(0);
    }
    let mut last_status = 0;
    for spec in args {
        let index = if let Some(rest) = spec.strip_prefix('%') {
            let Ok(id) = rest.parse::<u32>() else {
                write_stderr(io, &format!("sush: wait: {spec}: invalid job id\n"))?;
                last_status = 1;
                continue;
            };
            shell.jobs.iter().position(|job| job.id == id)
        } else {
            let Ok(pid) = spec.parse::<u32>() else {
                write_stderr(io, &format!("sush: wait: {spec}: invalid pid\n"))?;
                last_status = 1;
                continue;
            };
            shell.jobs.iter().position(|job| job.pid == pid)
        };
        let Some(index) = index else {
            write_stderr(
                io,
                &format!("sush: wait: {spec}: not a child of this shell\n"),
            )?;
            last_status = 127;
            continue;
        };
        if let Some(mut child) = shell.jobs[index].child.take() {
            let status = child.wait()?;
            shell.jobs[index].status = Some(status.code().unwrap_or(1));
        }
        last_status = shell.jobs[index].status.unwrap_or(1);
        shell.jobs.remove(index);
    }
    Ok(last_status)
}

fn builtin_history(shell: &mut Shell, args: &[String], io: &ShellIo) -> Result<i32> {
    if args.is_empty() {
        return write_history(shell, shell.history.len(), io);
    }
    match args[0].as_str() {
        "-c" => {
            shell.history.clear();
            Ok(0)
        }
        "-w" => {
            shell.save_history();
            Ok(0)
        }
        "-r" => {
            shell.history.clear();
            shell.load_history();
            Ok(0)
        }
        other => {
            let count = other
                .parse::<usize>()
                .map_err(|_| Error::message(format!("history: `{other}`: invalid option")))?;
            write_history(shell, count, io)
        }
    }
}

fn write_history(shell: &Shell, count: usize, io: &ShellIo) -> Result<i32> {
    let start = shell.history.len().saturating_sub(count);
    let mut output = String::new();
    for (offset, entry) in shell.history[start..].iter().enumerate() {
        output.push_str(&format!("{:5}  {}\n", start + offset + 1, entry));
    }
    write_stdout(io, &output)?;
    Ok(0)
}

const BUILTIN_HELP: &[(&str, &str)] = &[
    (":", "do nothing and return success"),
    (".", "execute commands from a file in the current shell"),
    ("[", "evaluate a conditional expression (same as test)"),
    ("alias", "define or display aliases"),
    ("break", "leave enclosing loops"),
    ("cd", "change the working directory"),
    (
        "command",
        "run a command without function lookup, or inspect it",
    ),
    ("continue", "start the next iteration of enclosing loops"),
    ("echo", "write arguments and a newline to standard output"),
    ("env", "display or modify the environment and run a utility"),
    ("eval", "parse and execute text in the current shell"),
    ("exit", "leave the shell with a status"),
    ("export", "mark variables for export to child processes"),
    ("false", "return failure"),
    ("help", "show builtin summaries"),
    ("history", "display, clear, load, or save command history"),
    ("jobs", "list background jobs"),
    ("printf", "format and print arguments"),
    ("pwd", "print the working directory"),
    ("read", "read a line and split it into variables"),
    ("return", "return from a function or sourced file"),
    ("set", "change shell options or positional parameters"),
    ("shift", "remove leading positional parameters"),
    (
        "source",
        "execute commands from a file in the current shell",
    ),
    ("test", "evaluate a conditional expression"),
    ("true", "return success"),
    ("type", "describe how a name would be resolved"),
    ("unalias", "remove aliases"),
    ("unset", "remove variables or functions"),
    ("wait", "wait for background jobs"),
];

fn builtin_help(args: &[String], io: &ShellIo) -> Result<i32> {
    let mut output = String::new();
    let mut status = 0;
    if args.is_empty() {
        output.push_str("Sush builtins (use `help NAME` for a summary):\n");
        for (name, summary) in BUILTIN_HELP {
            output.push_str(&format!("  {name:<10} {summary}\n"));
        }
    } else {
        for name in args {
            match BUILTIN_HELP.iter().find(|(builtin, _)| builtin == name) {
                Some((_, summary)) => output.push_str(&format!("{name}: {summary}\n")),
                None => {
                    write_stderr(io, &format!("sush: help: {name}: no such builtin\n"))?;
                    status = 1;
                }
            }
        }
    }
    write_stdout(io, &output)?;
    Ok(status)
}

fn write_stderr(io: &ShellIo, text: &str) -> Result<()> {
    let mut stderr = io.stderr()?;
    stderr.write_all(text.as_bytes())?;
    stderr.flush()?;
    Ok(())
}

/// Decode the backslash escapes used by `echo -e` and `printf`.
pub fn decode_escapes(input: &str, allow_stop: bool) -> (String, bool) {
    let chars: Vec<char> = input.chars().collect();
    let mut output = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '\\' {
            output.push(chars[index]);
            index += 1;
            continue;
        }
        index += 1;
        if index >= chars.len() {
            output.push('\\');
            break;
        }
        let escape = chars[index];
        index += 1;
        match escape {
            'a' => output.push('\u{0007}'),
            'b' => output.push('\u{0008}'),
            'c' if allow_stop => return (output, true),
            'e' | 'E' => output.push('\u{001b}'),
            'f' => output.push('\u{000c}'),
            'n' => output.push('\n'),
            'r' => output.push('\r'),
            't' => output.push('\t'),
            'v' => output.push('\u{000b}'),
            '\\' => output.push('\\'),
            '\'' => output.push('\''),
            '"' => output.push('"'),
            '?' => output.push('?'),
            '0'..='7' => {
                let mut value = escape.to_digit(8).unwrap_or(0);
                let mut count = 1;
                let limit = if escape == '0' { 4 } else { 3 };
                while count < limit {
                    match chars.get(index).and_then(|ch| ch.to_digit(8)) {
                        Some(digit) => {
                            value = value * 8 + digit;
                            index += 1;
                            count += 1;
                        }
                        None => break,
                    }
                }
                if let Some(character) = char::from_u32(value) {
                    output.push(character);
                }
            }
            'x' => {
                let mut value = 0u32;
                let mut count = 0;
                while count < 2 {
                    match chars.get(index).and_then(|ch| ch.to_digit(16)) {
                        Some(digit) => {
                            value = value * 16 + digit;
                            index += 1;
                            count += 1;
                        }
                        None => break,
                    }
                }
                if count == 0 {
                    output.push('\\');
                    output.push('x');
                } else if let Some(character) = char::from_u32(value) {
                    output.push(character);
                }
            }
            'u' | 'U' => {
                let limit = if escape == 'u' { 4 } else { 8 };
                let mut value = 0u32;
                let mut count = 0;
                while count < limit {
                    match chars.get(index).and_then(|ch| ch.to_digit(16)) {
                        Some(digit) => {
                            value = value.saturating_mul(16).saturating_add(digit);
                            index += 1;
                            count += 1;
                        }
                        None => break,
                    }
                }
                if count == 0 {
                    output.push('\\');
                    output.push(escape);
                } else {
                    output.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                }
            }
            other => {
                output.push('\\');
                output.push(other);
            }
        }
    }
    (output, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn quotes_words_for_display() {
        assert_eq!(quote_shell_word("plain"), "plain");
        assert_eq!(quote_shell_word(""), "''");
        assert_eq!(quote_shell_word("a b"), "'a b'");
        assert_eq!(quote_shell_word("it's"), "'it'\\''s'");
    }

    #[test]
    fn decodes_escape_sequences() {
        assert_eq!(decode_escapes(r"a\nb", true).0, "a\nb");
        assert_eq!(decode_escapes(r"\101\x42\u00e9", true).0, "ABé");
        assert_eq!(decode_escapes(r"\c ignored", true), ("".to_string(), true));
        assert_eq!(decode_escapes(r"\c ignored", false).0, r"\c ignored");
        assert_eq!(decode_escapes(r"\q", true).0, r"\q");
    }

    #[test]
    fn parses_printf_integers() {
        assert_eq!(parse_printf_integer(Some("42")).unwrap(), 42);
        assert_eq!(parse_printf_integer(Some("-7")).unwrap(), -7);
        assert_eq!(parse_printf_integer(Some("0x10")).unwrap(), 16);
        assert_eq!(parse_printf_integer(Some("010")).unwrap(), 8);
        assert_eq!(parse_printf_integer(None).unwrap(), 0);
        assert_eq!(parse_printf_integer(Some("")).unwrap(), 0);
        assert!(parse_printf_integer(Some("08")).is_err());
        assert!(parse_printf_integer(Some("xyz")).is_err());
    }

    #[test]
    fn splits_fields_for_read() {
        assert_eq!(
            read_fields("  a\tb  c  ", " \t\n", true),
            values(&["a", "b", "c"])
        );
        assert_eq!(
            read_fields(r"a\ b c", " \t\n", false),
            values(&["a b", "c"])
        );
        assert_eq!(read_fields("a:b:c", ":", true), values(&["a", "b", "c"]));
    }

    #[test]
    fn evaluates_test_expressions() {
        assert!(!test_expression(&[]).unwrap());
        assert!(test_expression(&values(&["x"])).unwrap());
        assert!(!test_expression(&values(&[""])).unwrap());
        assert!(test_expression(&values(&["-n", "x"])).unwrap());
        assert!(test_expression(&values(&["-z", ""])).unwrap());
        assert!(test_expression(&values(&["a", "=", "a"])).unwrap());
        assert!(!test_expression(&values(&["a", "!=", "a"])).unwrap());
        assert!(test_expression(&values(&["3", "-gt", "2"])).unwrap());
        assert!(test_expression(&values(&["!", "-n", ""])).unwrap());
        assert!(test_expression(&values(&["-n", "x", "-a", "-n", "y"])).unwrap());
        assert!(!test_expression(&values(&["-n", "x", "-a", "-z", "y"])).unwrap());
        assert!(test_expression(&values(&["-z", "x", "-o", "-n", "y"])).unwrap());
        assert!(test_expression(&values(&["(", "a", "=", "a", ")"])).unwrap());
        assert!(test_expression(&values(&["3", "-gt", "2"])).unwrap());
        assert!(test_expression(&values(&["3", "-eq", "x"])).is_err());
    }

    #[test]
    fn parses_completion_ignore_case_option() {
        let mut shell = Shell::new(false, None, None).unwrap();
        let io = ShellIo::inherit();
        builtin_set(&mut shell, &values(&["completion-ignore-case", "on"]), &io).unwrap();
        assert!(shell.options.completion_ignore_case);
        builtin_set(&mut shell, &values(&["completion-ignore-case", "off"]), &io).unwrap();
        assert!(!shell.options.completion_ignore_case);
        builtin_set(&mut shell, &values(&["-o", "completion-ignore-case"]), &io).unwrap();
        assert!(shell.options.completion_ignore_case);
        builtin_set(&mut shell, &values(&["+o", "completion-ignore-case"]), &io).unwrap();
        assert!(!shell.options.completion_ignore_case);
        assert!(builtin_set(
            &mut shell,
            &values(&["completion-ignore-case", "maybe"]),
            &io,
        )
        .is_err());
    }
}
