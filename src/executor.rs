//! Command execution, control flow, pipelines, and process creation.

use std::io::Write;
use std::process::{Child, ChildStdout, ExitStatus, Stdio};

use crate::ast::{AndOr, AndOrOp, CaseArm, Command, CommandKind, IfClause, Script, SimpleCommand};
use crate::builtins;
use crate::error::{Control, Error, Result};
use crate::expand::WordMode;
use crate::glob;
use crate::io::{self, FdTarget, ResolvedRedirect, ShellIo, StdFd};
use crate::platform;
use crate::shell::{Function, Shell};

impl Shell {
    /// Execute a parsed script in this shell and return its final status.
    pub fn run_script(&mut self, script: &Script, io: &ShellIo) -> Result<i32> {
        self.run_script_inner(script, io, true)
    }

    pub(crate) fn run_script_inner(
        &mut self,
        script: &Script,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let mut status = 0;
        for item in &script.items {
            if item.background {
                match self.start_background(&item.source, io) {
                    Ok(()) => {
                        status = 0;
                        self.last_status = 0;
                    }
                    Err(error @ (Error::Control(_) | Error::Interrupted)) => return Err(error),
                    Err(error) => {
                        self.report_error(io, &error);
                        status = error.status();
                        self.last_status = status;
                    }
                }
            } else {
                status = self.run_and_or(&item.chain, io, errexit_allowed)?;
            }
            if platform::take_interrupt() {
                return Err(Error::Interrupted);
            }
        }
        Ok(status)
    }

    fn run_and_or(&mut self, chain: &AndOr, io: &ShellIo, errexit_allowed: bool) -> Result<i32> {
        let total = chain.rest.len() + 1;
        let mut status = self.run_pipeline(&chain.first, io, errexit_allowed && total == 1)?;
        for (index, (operator, pipeline)) in chain.rest.iter().enumerate() {
            let should_run = match operator {
                AndOrOp::And => status == 0,
                AndOrOp::Or => status != 0,
            };
            if !should_run {
                continue;
            }
            let is_last = index + 1 == chain.rest.len();
            status = self.run_pipeline(pipeline, io, errexit_allowed && is_last)?;
        }
        Ok(status)
    }

    fn run_pipeline(
        &mut self,
        pipeline: &crate::ast::Pipeline,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let mut status = if pipeline.stages.len() == 1 {
            self.execute_command(
                &pipeline.stages[0],
                io,
                errexit_allowed && !pipeline.negated,
            )?
        } else {
            self.run_pipeline_children(pipeline, io)?
        };
        if pipeline.negated {
            status = if status == 0 { 1 } else { 0 };
        }
        self.last_status = status;
        if errexit_allowed && !pipeline.negated && self.options.errexit && status != 0 {
            return Err(Error::Control(Control::Exit(status)));
        }
        Ok(status)
    }

    fn run_pipeline_children(
        &mut self,
        pipeline: &crate::ast::Pipeline,
        io: &ShellIo,
    ) -> Result<i32> {
        let executable = std::env::current_exe()
            .map_err(|error| Error::message(format!("cannot locate shell executable: {error}")))?;
        let total = pipeline.stages.len();
        let mut children: Vec<Child> = Vec::new();
        let mut previous_stdout: Option<ChildStdout> = None;
        for (index, stage) in pipeline.stages.iter().enumerate() {
            let mut command = self.child_shell_command(&executable, &stage.source);
            if let Err(error) = io.apply_to_command(&mut command) {
                kill_children(&mut children);
                return Err(error);
            }
            if let Some(previous) = previous_stdout.take() {
                command.stdin(Stdio::from(previous));
            }
            if index + 1 < total {
                command.stdout(Stdio::piped());
            }
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    kill_children(&mut children);
                    return Err(Error::message(format!(
                        "cannot start pipeline stage: {error}"
                    )));
                }
            };
            if index + 1 < total {
                previous_stdout = child.stdout.take();
                if previous_stdout.is_none() {
                    kill_children(&mut children);
                    return Err(Error::message("cannot capture pipeline stage output"));
                }
            }
            children.push(child);
        }
        let mut statuses = Vec::with_capacity(children.len());
        for mut child in children {
            let status = child.wait()?;
            statuses.push(exit_status_code(status));
        }
        if platform::take_interrupt() {
            return Err(Error::Interrupted);
        }
        Ok(combine_pipeline_statuses(&statuses, self.options.pipefail))
    }

    fn execute_command(
        &mut self,
        command: &Command,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let result = self.execute_command_inner(command, io, errexit_allowed);
        match result {
            Err(error @ (Error::Control(_) | Error::Interrupted)) => Err(error),
            Err(error) => {
                self.report_error(io, &error);
                Ok(error.status())
            }
            Ok(status) => Ok(status),
        }
    }

    fn execute_command_inner(
        &mut self,
        command: &Command,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        match &command.kind {
            CommandKind::Simple(simple) => {
                self.execute_simple_command(command, simple, io, errexit_allowed)
            }
            CommandKind::FunctionDef { name, body } => {
                self.functions.insert(
                    name.clone(),
                    Function {
                        body: (**body).clone(),
                    },
                );
                Ok(0)
            }
            _ => {
                let resolved = self.resolve_redirections(&command.redirects, io)?;
                let mut command_io = io.clone();
                command_io.apply_redirects(&resolved)?;
                self.execute_compound(command, &command_io, errexit_allowed)
            }
        }
    }

    fn execute_simple_command(
        &mut self,
        command: &Command,
        simple: &SimpleCommand,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        if let Some(name) = simple.words.first().map(|word| word.raw.as_str()) {
            if let Some(alias_site) = &simple.alias_site {
                if let Some(alias_value) = self.aliases.get(name).cloned() {
                    if !self.alias_stack.iter().any(|active| active == name) {
                        if let Some(source) = replace_source(command, alias_site, &alias_value) {
                            let script = crate::parser::parse(&source)?;
                            self.alias_stack.push(name.to_string());
                            let result = self.run_script_inner(&script, io, errexit_allowed);
                            self.alias_stack.pop();
                            return result;
                        }
                    }
                }
            }
        }

        let mut assignment_values = Vec::with_capacity(simple.assignments.len());
        for assignment in &simple.assignments {
            let value = self.expand_word(assignment.value.as_str(), WordMode::Assignment, io)?;
            assignment_values.push((
                assignment.name.clone(),
                value.into_iter().next().unwrap_or_default(),
            ));
        }

        let mut args = Vec::new();
        for word in &simple.words {
            args.extend(self.expand_word(word.as_str(), WordMode::Normal, io)?);
        }

        if self.options.xtrace && !args.is_empty() {
            if let Ok(mut stderr) = io.stderr() {
                let rendered = args
                    .iter()
                    .map(|argument| builtins::quote_shell_word(argument))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = writeln!(stderr, "+ {rendered}");
                let _ = stderr.flush();
            }
        }

        let resolved = self.resolve_redirections(&command.redirects, io)?;
        if args.is_empty() {
            for (name, value) in assignment_values {
                self.set_var(&name, value);
            }
            let mut command_io = io.clone();
            command_io.apply_redirects(&resolved)?;
            return Ok(0);
        }

        let mut command_io = io.clone();
        command_io.apply_redirects(&resolved)?;

        let mut saved = Vec::with_capacity(assignment_values.len());
        for (name, value) in assignment_values {
            let previous = self.save_and_set_temp_var(&name, value);
            saved.push((name, previous));
        }
        let result = self.execute_expanded_command(&args, &command_io, errexit_allowed);
        for (name, previous) in saved.into_iter().rev() {
            self.restore_var(&name, previous);
        }
        result
    }

    fn execute_expanded_command(
        &mut self,
        args: &[String],
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let name = &args[0];
        if let Some(function) = self.functions.get(name).cloned() {
            let saved_args = std::mem::replace(&mut self.args, args[1..].to_vec());
            self.function_depth += 1;
            let result = self.execute_command(&function.body, io, errexit_allowed);
            self.function_depth -= 1;
            self.args = saved_args;
            return match result {
                Err(Error::Control(Control::Return(status))) => Ok(status),
                other => other,
            };
        }
        if let Some(result) = builtins::dispatch(self, name, &args[1..], io) {
            return result;
        }
        self.execute_external(args, io)
    }

    pub(crate) fn execute_external(&mut self, args: &[String], io: &ShellIo) -> Result<i32> {
        let name = &args[0];
        let program = match self.find_program(name) {
            Some(program) => program,
            None => {
                let mut stderr = io.stderr()?;
                let _ = writeln!(stderr, "sush: {name}: command not found");
                return Ok(127);
            }
        };
        let mut command = self.base_command(&program);
        command.args(&args[1..]);
        io.apply_to_command(&mut command)?;
        match command.spawn() {
            Ok(mut child) => {
                let status = child.wait()?;
                if platform::take_interrupt() {
                    return Err(Error::Interrupted);
                }
                Ok(exit_status_code(status))
            }
            Err(error) => {
                let code = match error.kind() {
                    std::io::ErrorKind::NotFound => 127,
                    std::io::ErrorKind::PermissionDenied => 126,
                    _ => 1,
                };
                let mut stderr = io.stderr()?;
                let _ = writeln!(stderr, "sush: {name}: {error}");
                Ok(code)
            }
        }
    }

    fn execute_compound(
        &mut self,
        command: &Command,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        match &command.kind {
            CommandKind::Subshell(script) => self.run_subshell(&script.source, io),
            CommandKind::Group(script) => self.run_script_inner(script, io, errexit_allowed),
            CommandKind::If(clause) => self.run_if(clause, io, errexit_allowed),
            CommandKind::While {
                condition,
                body,
                until,
            } => self.run_while(condition, body, *until, io, errexit_allowed),
            CommandKind::For { name, words, body } => {
                self.run_for(name, words.as_deref(), body, io, errexit_allowed)
            }
            CommandKind::Case { word, arms } => {
                self.run_case(word.as_str(), arms, io, errexit_allowed)
            }
            CommandKind::Simple(_) | CommandKind::FunctionDef { .. } => {
                unreachable!("simple commands are handled before compound dispatch")
            }
        }
    }

    fn run_subshell(&mut self, source: &str, io: &ShellIo) -> Result<i32> {
        let executable = std::env::current_exe()
            .map_err(|error| Error::message(format!("cannot locate shell executable: {error}")))?;
        let mut command = self.child_shell_command(executable, source);
        io.apply_to_command(&mut command)?;
        let mut child = command
            .spawn()
            .map_err(|error| Error::message(format!("cannot start subshell: {error}")))?;
        let status = child.wait()?;
        if platform::take_interrupt() {
            return Err(Error::Interrupted);
        }
        Ok(exit_status_code(status))
    }

    fn start_background(&mut self, source: &str, io: &ShellIo) -> Result<()> {
        let executable = std::env::current_exe()
            .map_err(|error| Error::message(format!("cannot locate shell executable: {error}")))?;
        let mut command = self.child_shell_command(executable, source);
        io.apply_to_command(&mut command)?;
        if matches!(io.stdin, FdTarget::Inherit(StdFd::Stdin)) {
            command.stdin(Stdio::null());
        }
        platform::isolate_background(&mut command);
        let child = command
            .spawn()
            .map_err(|error| Error::message(format!("cannot start background job: {error}")))?;
        let pid = child.id();
        let id = self.next_job_id;
        self.next_job_id += 1;
        self.jobs.push(crate::jobs::Job {
            id,
            pid,
            command: source.to_string(),
            child: Some(child),
            status: None,
        });
        self.last_background_pid = Some(pid);
        Ok(())
    }

    fn run_if(&mut self, clause: &IfClause, io: &ShellIo, errexit_allowed: bool) -> Result<i32> {
        for (condition, body) in &clause.branches {
            let status = self.run_script_inner(condition, io, false)?;
            if status == 0 {
                return self.run_script_inner(body, io, errexit_allowed);
            }
        }
        if let Some(else_branch) = &clause.else_branch {
            self.run_script_inner(else_branch, io, errexit_allowed)
        } else {
            Ok(0)
        }
    }

    fn run_while(
        &mut self,
        condition: &Script,
        body: &Script,
        until: bool,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let mut last_status = 0;
        loop {
            if platform::take_interrupt() {
                return Err(Error::Interrupted);
            }
            let condition_status = self.run_script_inner(condition, io, false)?;
            let should_run = if until {
                condition_status != 0
            } else {
                condition_status == 0
            };
            if !should_run {
                break;
            }
            match self.run_script_inner(body, io, errexit_allowed) {
                Ok(status) => last_status = status,
                Err(Error::Control(Control::Break(count))) => {
                    if count > 1 {
                        return Err(Error::Control(Control::Break(count - 1)));
                    }
                    return Ok(0);
                }
                Err(Error::Control(Control::Continue(count))) => {
                    if count > 1 {
                        return Err(Error::Control(Control::Continue(count - 1)));
                    }
                    last_status = 0;
                }
                Err(other) => return Err(other),
            }
        }
        Ok(last_status)
    }

    fn run_for(
        &mut self,
        name: &str,
        words: Option<&[crate::ast::Word]>,
        body: &Script,
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let items = match words {
            Some(words) => {
                let mut expanded = Vec::new();
                for word in words {
                    expanded.extend(self.expand_word(word.as_str(), WordMode::Normal, io)?);
                }
                expanded
            }
            None => self.args.clone(),
        };
        let mut status = 0;
        for item in items {
            if platform::take_interrupt() {
                return Err(Error::Interrupted);
            }
            self.set_var(name, item);
            match self.run_script_inner(body, io, errexit_allowed) {
                Ok(body_status) => status = body_status,
                Err(Error::Control(Control::Break(count))) => {
                    if count > 1 {
                        return Err(Error::Control(Control::Break(count - 1)));
                    }
                    return Ok(0);
                }
                Err(Error::Control(Control::Continue(count))) => {
                    if count > 1 {
                        return Err(Error::Control(Control::Continue(count - 1)));
                    }
                    status = 0;
                }
                Err(other) => return Err(other),
            }
        }
        Ok(status)
    }

    fn run_case(
        &mut self,
        word: &str,
        arms: &[CaseArm],
        io: &ShellIo,
        errexit_allowed: bool,
    ) -> Result<i32> {
        let subject = self
            .expand_word(word, WordMode::Assignment, io)?
            .into_iter()
            .next()
            .unwrap_or_default();
        for arm in arms {
            for pattern in &arm.patterns {
                let pattern = self
                    .expand_word(pattern.as_str(), WordMode::Pattern, io)?
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                if glob::wildcard_match(&pattern, &subject, false) {
                    return self.run_script_inner(&arm.body, io, errexit_allowed);
                }
            }
        }
        Ok(0)
    }

    fn resolve_redirections(
        &mut self,
        redirects: &[crate::ast::Redirect],
        io: &ShellIo,
    ) -> Result<Vec<ResolvedRedirect>> {
        let mut targets = Vec::with_capacity(redirects.len());
        for redirect in redirects {
            let value = self.expand_word(redirect.target.as_str(), WordMode::Redirect, io)?;
            targets.push(value.into_iter().next().unwrap_or_default());
        }
        Ok(io::resolve_redirects(redirects, &targets))
    }

    fn report_error(&self, io: &ShellIo, error: &Error) {
        match io.stderr() {
            Ok(mut stderr) => {
                let _ = writeln!(stderr, "sush: {error}");
            }
            Err(_) => {
                eprintln!("sush: {error}");
            }
        }
    }
}

fn replace_source(
    command: &Command,
    alias_site: &std::ops::Range<usize>,
    replacement: &str,
) -> Option<String> {
    let start = alias_site.start;
    let end = alias_site.end;
    if start > end || end > command.source.len() {
        return None;
    }
    let mut source =
        String::with_capacity(command.source.len() - (end - start) + replacement.len());
    source.push_str(&command.source[..start]);
    source.push_str(replacement);
    source.push_str(&command.source[end..]);
    Some(source)
}

fn exit_status_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

fn combine_pipeline_statuses(statuses: &[i32], pipefail: bool) -> i32 {
    if pipefail {
        for status in statuses.iter().rev() {
            if *status != 0 {
                return *status;
            }
        }
        0
    } else {
        statuses.last().copied().unwrap_or(0)
    }
}

fn kill_children(children: &mut [Child]) {
    for child in children {
        let _ = child.kill();
        let _ = child.wait();
    }
}
