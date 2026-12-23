//! Shell builtins.

use std::collections::BTreeMap;
use std::env;
use std::io::Write;

use crate::error::{Control, Error, Result};
use crate::io::ShellIo;
use crate::parser;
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
        "continue" => builtin_break_continue(shell, "continue", args),
        "echo" => builtin_echo(args, io),
        "env" => builtin_env(shell, args, io),
        "exit" => builtin_exit(shell, args, io),
        "export" => builtin_export(shell, args, io),
        "pwd" => builtin_pwd(io),
        "return" => builtin_return(shell, args),
        "set" => builtin_set(shell, args, io),
        "shift" => builtin_shift(shell, args),
        "type" => builtin_type(shell, args, io),
        "unalias" => builtin_unalias(shell, args, io),
        "unset" => builtin_unset(shell, args, io),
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
            | "alias"
            | "break"
            | "cd"
            | "continue"
            | "echo"
            | "env"
            | "exit"
            | "export"
            | "pwd"
            | "return"
            | "set"
            | "shift"
            | "type"
            | "unalias"
            | "unset"
    )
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
