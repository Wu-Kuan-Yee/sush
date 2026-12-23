use std::env;
use std::fs;
use std::io::{self, ErrorKind, IsTerminal, Read, Write};
use std::process::ExitCode;

use sush::error::{Control, Error};
use sush::io::ShellIo;
use sush::parser;
use sush::platform;
use sush::shell::{self, Shell};

const USAGE: &str = "\
Sush - a portable shell

Usage:
  sush [options] [script [arguments...]]
  sush -c command [name [arguments...]]

Options:
  -c command        execute command
  -i                force interactive mode
  -s                read commands from standard input
  --norc            do not read the interactive startup file
  -h, --help        show this help
  -V, --version     show version
";

fn main() -> ExitCode {
    let status = run();
    ExitCode::from((status & 0xff) as u8)
}

fn run() -> i32 {
    let arguments: Vec<String> = env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let mut interactive = false;
    let mut stdin_mode = false;
    let mut no_rc = false;
    let mut command: Option<String> = None;
    let mut script: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut arg0: Option<String> = None;
    let mut args_override: Option<Vec<String>> = None;

    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        match argument.as_str() {
            "-c" => {
                let Some(source) = arguments.get(index + 1) else {
                    eprintln!("sush: -c requires a command");
                    return 2;
                };
                let remaining = &arguments[index + 2..];
                if let Some(first) = remaining.first() {
                    arg0 = Some(first.clone());
                    args_override = Some(remaining[1..].to_vec());
                }
                command = Some(source.clone());
                break;
            }
            "-i" => {
                interactive = true;
                index += 1;
            }
            "-s" => {
                stdin_mode = true;
                index += 1;
            }
            "--norc" => {
                no_rc = true;
                index += 1;
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                return 0;
            }
            "-V" | "--version" => {
                println!("sush {}", sush::VERSION);
                return 0;
            }
            "--" => {
                if stdin_mode {
                    positional = arguments[index + 1..].to_vec();
                    break;
                }
                if let Some(path) = arguments.get(index + 1) {
                    script = Some(path.clone());
                    positional = arguments[index + 2..].to_vec();
                }
                break;
            }
            "-" => {
                stdin_mode = true;
                index += 1;
            }
            other if other.starts_with('-') => {
                eprintln!("sush: {other}: unknown option");
                eprintln!("Try `sush --help` for usage.");
                return 2;
            }
            _ => {
                if stdin_mode {
                    positional = arguments[index..].to_vec();
                    break;
                }
                script = Some(argument.clone());
                positional = arguments[index + 1..].to_vec();
                break;
            }
        }
    }

    if interactive && script.is_some() {
        eprintln!("sush: -i cannot be combined with a script");
        return 2;
    }

    if let Some(source) = script {
        arg0 = Some(source.clone());
        args_override = Some(positional.clone());
        let content = match fs::read_to_string(&source) {
            Ok(content) => content,
            Err(error) => {
                eprintln!("sush: {source}: {error}");
                return match error.kind() {
                    io::ErrorKind::NotFound => 127,
                    io::ErrorKind::PermissionDenied => 126,
                    _ => 1,
                };
            }
        };
        let source = strip_bom(&content);
        let script = match parser::parse_complete(source) {
            Ok(script) => script,
            Err(error) => return report_startup_error(&error),
        };
        let io = ShellIo::inherit();
        let mut shell = match Shell::new(false, arg0, args_override) {
            Ok(shell) => shell,
            Err(error) => return report_startup_error(&error),
        };
        return run_noninteractive(&mut shell, &script, &io);
    }

    let stdin_is_terminal = io::stdin().is_terminal();
    let use_interactive = interactive || (command.is_none() && stdin_is_terminal);
    if use_interactive {
        if command.is_some() {
            eprintln!("sush: -i cannot be combined with -c");
            return 2;
        }
        if !positional.is_empty() && args_override.is_none() {
            args_override = Some(positional);
        }
        let io = ShellIo::inherit();
        let mut shell = match Shell::new(true, arg0, args_override) {
            Ok(shell) => shell,
            Err(error) => return report_startup_error(&error),
        };
        return run_interactive(&mut shell, &io, no_rc);
    }

    if let Some(source) = command {
        let io = ShellIo::inherit();
        let script = match parser::parse_complete(&source) {
            Ok(script) => script,
            Err(error) => return report_startup_error(&error),
        };
        let mut shell = match Shell::new(false, arg0, args_override) {
            Ok(shell) => shell,
            Err(error) => return report_startup_error(&error),
        };
        return run_noninteractive(&mut shell, &script, &io);
    }

    let mut source = String::new();
    if let Err(error) = io::stdin().read_to_string(&mut source) {
        eprintln!("sush: {error}");
        return 1;
    }
    if stdin_mode && !positional.is_empty() {
        args_override = Some(positional);
    }
    let source = strip_bom(&source);
    let script = match parser::parse_complete(source) {
        Ok(script) => script,
        Err(error) => return report_startup_error(&error),
    };
    let io = ShellIo::inherit();
    let mut shell = match Shell::new(false, arg0, args_override) {
        Ok(shell) => shell,
        Err(error) => return report_startup_error(&error),
    };
    run_noninteractive(&mut shell, &script, &io)
}

fn strip_bom(source: &str) -> &str {
    source.strip_prefix('\u{feff}').unwrap_or(source)
}

fn report_startup_error(error: &Error) -> i32 {
    eprintln!("sush: {error}");
    error.status()
}

fn run_noninteractive(shell: &mut Shell, script: &sush::ast::Script, io: &ShellIo) -> i32 {
    match shell.run_script(script, io) {
        Ok(status) => status,
        Err(error) => report_execution_error(shell, error),
    }
}

fn report_execution_error(shell: &mut Shell, error: Error) -> i32 {
    match error {
        Error::Control(Control::Exit(code)) => code,
        Error::Control(Control::Return(_)) => {
            eprintln!("sush: return: can only return from a function or sourced script");
            1
        }
        Error::Control(Control::Break(_)) => {
            eprintln!("sush: break: only meaningful in a loop");
            1
        }
        Error::Control(Control::Continue(_)) => {
            eprintln!("sush: continue: only meaningful in a loop");
            1
        }
        Error::Interrupted => {
            shell.last_status = 130;
            130
        }
        other => {
            eprintln!("sush: {other}");
            shell.last_status = other.status();
            other.status()
        }
    }
}

fn run_interactive(shell: &mut Shell, io: &ShellIo, no_rc: bool) -> i32 {
    platform::install_interrupt_handler();
    shell.load_history();
    if !no_rc {
        if let Some(code) = run_startup_file(shell, io) {
            shell.save_history();
            return code;
        }
    }
    let mut input = match io.stdin() {
        Ok(input) => input,
        Err(error) => {
            eprintln!("sush: {error}");
            return 1;
        }
    };
    let exit_code = loop {
        print!("{}", shell::prompt(shell));
        let _ = io::stdout().flush();
        let line = match read_line_from(input.as_mut()) {
            Ok(Some(line)) => line,
            Ok(None) => {
                println!();
                break shell.last_status;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                platform::clear_interrupt();
                println!();
                shell.last_status = 130;
                continue;
            }
            Err(error) => {
                eprintln!("sush: {error}");
                break 1;
            }
        };
        if platform::interrupt_requested() {
            platform::clear_interrupt();
            println!();
            shell.last_status = 130;
            continue;
        }
        let mut source = line;
        let script = loop {
            match parser::parse(&source) {
                Ok(script) => break Some(script),
                Err(Error::Incomplete(_)) => {
                    print!("... ");
                    let _ = io::stdout().flush();
                    match read_line_from(input.as_mut()) {
                        Ok(Some(more)) => {
                            if platform::interrupt_requested() {
                                platform::clear_interrupt();
                                println!();
                                shell.last_status = 130;
                                break None;
                            }
                            source.push('\n');
                            source.push_str(&more);
                        }
                        Ok(None) => {
                            println!();
                            break None;
                        }
                        Err(error) if error.kind() == ErrorKind::Interrupted => {
                            platform::clear_interrupt();
                            println!();
                            shell.last_status = 130;
                            break None;
                        }
                        Err(error) => {
                            eprintln!("sush: {error}");
                            shell.last_status = 1;
                            break None;
                        }
                    }
                }
                Err(error) => {
                    eprintln!("sush: {error}");
                    shell.last_status = error.status();
                    break None;
                }
            }
        };
        let Some(script) = script else {
            continue;
        };
        if !source.trim().is_empty() {
            for line in source.lines() {
                if !line.trim().is_empty() {
                    shell.history.push(line.to_string());
                }
            }
        }
        if script.items.is_empty() {
            continue;
        }
        match shell.run_script(&script, io) {
            Ok(status) => shell.last_status = status,
            Err(Error::Control(Control::Exit(code))) => {
                break code;
            }
            Err(Error::Interrupted) => {
                platform::clear_interrupt();
                println!();
                shell.last_status = 130;
            }
            Err(Error::Control(Control::Return(_))) => {
                eprintln!("sush: return: can only return from a function or sourced script");
                shell.last_status = 1;
            }
            Err(Error::Control(Control::Break(_))) => {
                eprintln!("sush: break: only meaningful in a loop");
                shell.last_status = 1;
            }
            Err(Error::Control(Control::Continue(_))) => {
                eprintln!("sush: continue: only meaningful in a loop");
                shell.last_status = 1;
            }
            Err(error) => {
                eprintln!("sush: {error}");
                shell.last_status = error.status();
            }
        }
    };
    shell.save_history();
    exit_code
}

fn read_line_from(reader: &mut dyn Read) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 1];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                if bytes.is_empty() {
                    return Ok(None);
                }
                break;
            }
            Ok(_) => {
                let byte = buffer[0];
                if byte == b'\n' {
                    break;
                }
                if byte == b'\r' {
                    continue;
                }
                bytes.push(byte);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                if platform::interrupt_requested() {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn run_startup_file(shell: &mut Shell, io: &ShellIo) -> Option<i32> {
    let path = shell::rc_path()?;
    let content = fs::read_to_string(&path).ok()?;
    let content = strip_bom(&content);
    let script = match parser::parse_complete(content) {
        Ok(script) => script,
        Err(error) => {
            eprintln!("sush: {}: {error}", path.display());
            shell.last_status = error.status();
            return None;
        }
    };
    shell.source_depth += 1;
    let result = shell.run_script(&script, io);
    shell.source_depth -= 1;
    match result {
        Ok(_) => None,
        Err(Error::Control(Control::Exit(code))) => Some(code),
        Err(Error::Control(Control::Return(_))) => None,
        Err(Error::Interrupted) => {
            platform::clear_interrupt();
            shell.last_status = 130;
            None
        }
        Err(Error::Control(Control::Break(_))) => {
            eprintln!("sush: break: only meaningful in a loop");
            shell.last_status = 1;
            None
        }
        Err(Error::Control(Control::Continue(_))) => {
            eprintln!("sush: continue: only meaningful in a loop");
            shell.last_status = 1;
            None
        }
        Err(error) => {
            eprintln!("sush: {error}");
            shell.last_status = error.status();
            None
        }
    }
}
