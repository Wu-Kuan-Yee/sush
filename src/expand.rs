//! Word expansion: quoting, parameters, command substitution, arithmetic,
//! field splitting, pathname expansion, and quote removal.
//!
//! Expansion works on characters while preserving three properties for every
//! character: whether it may act as a field separator, whether it may act as a
//! pathname wildcard, and whether it belongs to a quoted part of the word.
//! This makes `"$var"`, `$var`, `"$@"`, and quoted wildcards behave the way
//! shell users expect.

use std::io::Read;
use std::process::Stdio;

use crate::arith::{self, ArithmeticContext};
use crate::error::{Error, Result};
use crate::glob;
use crate::io::ShellIo;
use crate::parser;
use crate::platform;
use crate::shell::{self, Shell};

/// How a raw word should be expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordMode {
    /// Ordinary command words: expand, split, and glob.
    Normal,
    /// Assignment values: expand without splitting or globbing.
    Assignment,
    /// Redirection targets: expand without splitting or globbing.
    Redirect,
    /// Case and parameter patterns: expand into an encoded pattern.
    Pattern,
}

#[derive(Clone, Copy, Debug)]
struct Atom {
    ch: char,
    /// Character may delimit a field when it came from an unquoted expansion.
    split: bool,
    /// Character may act as a pathname wildcard.
    glob: bool,
}

impl Atom {
    fn quoted(ch: char) -> Self {
        Self {
            ch,
            split: false,
            glob: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Field {
    atoms: Vec<Atom>,
    /// A quoted empty part requires the field to be preserved even when it
    /// contains no characters.
    forced: bool,
}

struct Builder {
    fields: Vec<Field>,
}

impl Builder {
    fn new() -> Self {
        Self {
            fields: vec![Field::default()],
        }
    }

    fn push(&mut self, ch: char, split: bool, glob: bool) {
        self.fields
            .last_mut()
            .expect("builder always has a field")
            .atoms
            .push(Atom { ch, split, glob });
    }

    fn push_quoted(&mut self, ch: char) {
        self.push(ch, false, false);
    }

    fn push_text(&mut self, text: &str, split: bool, glob: bool) {
        for ch in text.chars() {
            self.push(ch, split, glob);
        }
    }

    fn force(&mut self) {
        self.fields
            .last_mut()
            .expect("builder always has a field")
            .forced = true;
    }

    fn total_atoms(&self) -> usize {
        self.fields.iter().map(|field| field.atoms.len()).sum()
    }

    fn append_quoted_at(&mut self, args: &[String]) {
        if args.is_empty() {
            return;
        }
        for (index, arg) in args.iter().enumerate() {
            if index > 0 {
                self.fields.push(Field::default());
            }
            let field = self.fields.last_mut().expect("builder always has a field");
            for ch in arg.chars() {
                field.atoms.push(Atom::quoted(ch));
            }
            field.forced = true;
        }
    }
}

impl Shell {
    /// Expand a raw word according to `mode`.
    pub fn expand_word(&mut self, raw: &str, mode: WordMode, io: &ShellIo) -> Result<Vec<String>> {
        let chars: Vec<char> = raw.chars().collect();
        let fields = self.expand_field_list(&chars, io, true)?;
        match mode {
            WordMode::Normal => self.finish_normal(fields),
            WordMode::Assignment | WordMode::Redirect => Ok(vec![self.join_fields(&fields)]),
            WordMode::Pattern => Ok(vec![self.encode_fields(&fields)]),
        }
    }

    fn expand_field_list(
        &mut self,
        chars: &[char],
        io: &ShellIo,
        tilde: bool,
    ) -> Result<Vec<Field>> {
        let mut builder = Builder::new();
        self.expand_chars(chars, io, &mut builder, tilde)?;
        Ok(builder.fields)
    }

    fn expand_fragment(&mut self, chars: &[char], io: &ShellIo) -> Result<Vec<Field>> {
        self.expand_field_list(chars, io, false)
    }

    fn expand_fragment_string(&mut self, chars: &[char], io: &ShellIo) -> Result<String> {
        let fields = self.expand_fragment(chars, io)?;
        Ok(self.join_fields(&fields))
    }

    fn expand_fragment_pattern(&mut self, chars: &[char], io: &ShellIo) -> Result<String> {
        let fields = self.expand_fragment(chars, io)?;
        Ok(self.encode_fields(&fields))
    }

    fn join_args(&self) -> String {
        let separator = self.ifs().chars().next();
        let mut joined = String::new();
        for (index, arg) in self.args.iter().enumerate() {
            if index > 0 {
                if let Some(ch) = separator {
                    joined.push(ch);
                }
            }
            joined.push_str(arg);
        }
        joined
    }

    fn join_fields(&self, fields: &[Field]) -> String {
        let separator = self.ifs().chars().next();
        let mut joined = String::new();
        for (index, field) in fields.iter().enumerate() {
            if index > 0 {
                if let Some(ch) = separator {
                    joined.push(ch);
                }
            }
            for atom in &field.atoms {
                joined.push(atom.ch);
            }
        }
        joined
    }

    fn encode_fields(&self, fields: &[Field]) -> String {
        let separator = self.ifs().chars().next();
        let mut encoded = String::new();
        for (index, field) in fields.iter().enumerate() {
            if index > 0 {
                if let Some(ch) = separator {
                    glob::push_escaped(&mut encoded, ch);
                }
            }
            encoded.push_str(&encode_atoms(&field.atoms));
        }
        encoded
    }

    fn finish_normal(&self, fields: Vec<Field>) -> Result<Vec<String>> {
        let ifs = self.ifs();
        let case_insensitive = platform::paths_are_case_insensitive();
        let mut words = Vec::new();
        for field in fields {
            for subfield in split_field(field, &ifs) {
                let pattern = encode_atoms(&subfield);
                if glob::has_wildcard(&pattern) {
                    let matches = glob::glob_paths(&pattern, case_insensitive);
                    if !matches.is_empty() {
                        words.extend(matches);
                        continue;
                    }
                }
                let mut literal = String::with_capacity(subfield.len());
                for atom in subfield {
                    literal.push(atom.ch);
                }
                words.push(literal);
            }
        }
        Ok(words)
    }

    fn expand_chars(
        &mut self,
        chars: &[char],
        io: &ShellIo,
        builder: &mut Builder,
        tilde: bool,
    ) -> Result<()> {
        let mut index = 0;
        let mut at_start = true;
        while index < chars.len() {
            let ch = chars[index];
            if at_start && tilde && ch == '~' {
                if let Some((consumed, replacement)) = self.tilde_expansion(chars, index) {
                    builder.push_text(&replacement, false, false);
                    index += consumed;
                    at_start = false;
                    continue;
                }
            }
            at_start = false;
            match ch {
                '\'' => {
                    builder.force();
                    index += 1;
                    while index < chars.len() && chars[index] != '\'' {
                        builder.push_quoted(chars[index]);
                        index += 1;
                    }
                    if index >= chars.len() {
                        return Err(Error::message("unterminated single quote"));
                    }
                    index += 1;
                }
                '"' => {
                    index = self.expand_double(chars, index, io, builder)?;
                }
                '\\' => {
                    index += 1;
                    if index >= chars.len() {
                        return Err(Error::message("trailing backslash in word"));
                    }
                    if chars[index] == '\n' {
                        index += 1;
                    } else if chars[index] == '\r' && chars.get(index + 1) == Some(&'\n') {
                        index += 2;
                    } else {
                        builder.push_quoted(chars[index]);
                        index += 1;
                    }
                }
                '$' => {
                    index = self.expand_dollar(chars, index, io, builder, false)?;
                }
                '`' => {
                    index = self.expand_backtick(chars, index, io, builder, false)?;
                }
                _ => {
                    builder.push(ch, false, true);
                    index += 1;
                }
            }
        }
        Ok(())
    }

    fn tilde_expansion(&self, chars: &[char], index: usize) -> Option<(usize, String)> {
        let next = chars.get(index + 1);
        match next {
            None | Some('/') => self
                .get_var("HOME")
                .map(str::to_owned)
                .or_else(|| shell::home_dir().map(|home| home.to_string_lossy().into_owned()))
                .map(|home| (1, home)),
            Some('+') if matches!(chars.get(index + 2), None | Some('/')) => {
                self.get_var("PWD").map(|value| (2, value.to_string()))
            }
            Some('-') if matches!(chars.get(index + 2), None | Some('/')) => {
                self.get_var("OLDPWD").map(|value| (2, value.to_string()))
            }
            _ => None,
        }
    }

    fn expand_double(
        &mut self,
        chars: &[char],
        start: usize,
        io: &ShellIo,
        builder: &mut Builder,
    ) -> Result<usize> {
        let mut index = start + 1;
        let mut only_at = true;
        let mut saw_at = false;
        let mut produced = false;
        while index < chars.len() {
            match chars[index] {
                '"' => {
                    if !produced && !(only_at && saw_at) {
                        builder.force();
                    }
                    return Ok(index + 1);
                }
                '\\' => {
                    index += 1;
                    if index >= chars.len() {
                        return Err(Error::message("unterminated double quote"));
                    }
                    match chars[index] {
                        '\n' => index += 1,
                        '\r' if chars.get(index + 1) == Some(&'\n') => index += 2,
                        '$' | '`' | '"' | '\\' => {
                            builder.push_quoted(chars[index]);
                            produced = true;
                            only_at = false;
                            index += 1;
                        }
                        other => {
                            builder.push_quoted('\\');
                            builder.push_quoted(other);
                            produced = true;
                            only_at = false;
                            index += 1;
                        }
                    }
                }
                '`' => {
                    let before = builder.total_atoms();
                    let fields_before = builder.fields.len();
                    index = self.expand_backtick(chars, index, io, builder, true)?;
                    if builder.total_atoms() != before || builder.fields.len() != fields_before {
                        produced = true;
                    }
                    only_at = false;
                }
                '$' => {
                    let exact_at = self.at_exact_at(chars, index);
                    if exact_at {
                        saw_at = true;
                    } else {
                        only_at = false;
                    }
                    let before = builder.total_atoms();
                    let fields_before = builder.fields.len();
                    index = self.expand_dollar(chars, index, io, builder, true)?;
                    if builder.total_atoms() != before || builder.fields.len() != fields_before {
                        produced = true;
                    }
                }
                other => {
                    builder.push_quoted(other);
                    produced = true;
                    only_at = false;
                    index += 1;
                }
            }
        }
        Err(Error::message("unterminated double quote"))
    }

    fn at_exact_at(&self, chars: &[char], index: usize) -> bool {
        if chars.get(index) != Some(&'$') {
            return false;
        }
        if chars.get(index + 1) == Some(&'@') {
            return true;
        }
        chars.get(index + 1) == Some(&'{')
            && chars.get(index + 2) == Some(&'@')
            && chars.get(index + 3) == Some(&'}')
    }

    fn expand_dollar(
        &mut self,
        chars: &[char],
        index: usize,
        io: &ShellIo,
        builder: &mut Builder,
        quoted: bool,
    ) -> Result<usize> {
        let next = match chars.get(index + 1) {
            Some(&ch) => ch,
            None => {
                builder.push('$', false, !quoted);
                return Ok(index + 1);
            }
        };
        match next {
            '(' => {
                if chars.get(index + 2) == Some(&'(') {
                    let end = skip_dollar_paren(chars, index)
                        .ok_or_else(|| Error::message("unterminated expansion"))?;
                    if end < index + 5 {
                        return Err(Error::message("arithmetic: invalid expression"));
                    }
                    let content = &chars[index + 3..end - 2];
                    let expanded = self.expand_fragment_string(content, io)?;
                    let value = arith::evaluate(&expanded, self)?;
                    append_value(builder, &value.to_string(), quoted);
                    Ok(end)
                } else {
                    let end = find_command_substitution_end(chars, index)?;
                    let source: String = chars[index + 2..end - 1].iter().collect();
                    let output = self.capture_command_substitution(&source, io)?;
                    append_value(builder, &output, quoted);
                    Ok(end)
                }
            }
            '{' => self.expand_braced(chars, index, io, builder, quoted),
            '\'' if !quoted => {
                let (text, end) = decode_ansi_c(chars, index)?;
                builder.force();
                builder.push_text(&text, false, false);
                Ok(end)
            }
            '@' => {
                if quoted {
                    builder.append_quoted_at(&self.args);
                } else {
                    let joined = self.join_args();
                    builder.push_text(&joined, true, true);
                }
                Ok(index + 2)
            }
            '*' => {
                let joined = self.join_args();
                append_value(builder, &joined, quoted);
                Ok(index + 2)
            }
            '?' => {
                let value = self.last_status.to_string();
                append_value(builder, &value, quoted);
                Ok(index + 2)
            }
            '$' => {
                let value = self.pid.to_string();
                append_value(builder, &value, quoted);
                Ok(index + 2)
            }
            '!' => {
                let value = self
                    .last_background_pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_default();
                append_value(builder, &value, quoted);
                Ok(index + 2)
            }
            '#' => {
                let value = self.args.len().to_string();
                append_value(builder, &value, quoted);
                Ok(index + 2)
            }
            '-' => {
                let value = self.option_flags();
                append_value(builder, &value, quoted);
                Ok(index + 2)
            }
            '0' => {
                let value = self.arg0.clone();
                append_value(builder, &value, quoted);
                Ok(index + 2)
            }
            ch @ '1'..='9' => {
                let position = (ch as u32 - '0' as u32) as usize;
                if let Some(value) = self.args.get(position - 1) {
                    append_value(builder, value, quoted);
                } else if self.options.nounset {
                    return Err(Error::message(format!("{position}: unbound variable")));
                }
                Ok(index + 2)
            }
            ch if ch == '_' || ch.is_ascii_alphabetic() => {
                let mut end = index + 1;
                while end < chars.len() && (chars[end] == '_' || chars[end].is_ascii_alphanumeric())
                {
                    end += 1;
                }
                let name: String = chars[index + 1..end].iter().collect();
                self.expand_named(&name, builder, quoted)?;
                Ok(end)
            }
            _ => {
                builder.push('$', false, !quoted);
                Ok(index + 1)
            }
        }
    }

    fn expand_named(&mut self, name: &str, builder: &mut Builder, quoted: bool) -> Result<()> {
        if let Some(value) = self.get_var(name) {
            append_value(builder, value, quoted);
            Ok(())
        } else if self.options.nounset {
            Err(Error::message(format!("{name}: unbound variable")))
        } else {
            Ok(())
        }
    }

    fn expand_braced(
        &mut self,
        chars: &[char],
        index: usize,
        io: &ShellIo,
        builder: &mut Builder,
        quoted: bool,
    ) -> Result<usize> {
        let end = skip_braced(chars, index)
            .ok_or_else(|| Error::message("unterminated parameter expansion"))?;
        let content = &chars[index + 2..end - 1];
        if content.is_empty() {
            return Err(Error::message(
                "bad substitution: empty parameter expansion",
            ));
        }
        if content[0] == '#' {
            let Some((name, rest)) = parse_param_name(&content[1..]) else {
                return Err(bad_substitution(content));
            };
            if !rest.is_empty() {
                return Err(bad_substitution(content));
            }
            let length = if name == "@" || name == "*" {
                self.args.len()
            } else {
                self.parameter_value(&name)
                    .map(|value| value.chars().count())
                    .unwrap_or(0)
            };
            append_value(builder, &length.to_string(), quoted);
            return Ok(end);
        }
        let Some((name, rest)) = parse_param_name(content) else {
            return Err(bad_substitution(content));
        };
        if rest.is_empty() {
            match name.as_str() {
                "@" => {
                    if quoted {
                        builder.append_quoted_at(&self.args);
                    } else {
                        let joined = self.join_args();
                        builder.push_text(&joined, true, true);
                    }
                }
                "*" => {
                    let joined = self.join_args();
                    append_value(builder, &joined, quoted);
                }
                _ => {
                    if let Some(value) = self.parameter_value(&name) {
                        append_value(builder, &value, quoted);
                    } else if self.options.nounset {
                        return Err(Error::message(format!("{name}: unbound variable")));
                    }
                }
            }
            return Ok(end);
        }
        let mut colon = false;
        let operator: char;
        let mut word_start = 1;
        let mut longest = false;
        match rest[0] {
            ':' => {
                let Some(&second) = rest.get(1) else {
                    return Err(bad_substitution(content));
                };
                if !matches!(second, '-' | '=' | '+' | '?') {
                    return Err(bad_substitution(content));
                }
                colon = true;
                operator = second;
                word_start = 2;
            }
            '-' | '=' | '+' | '?' => {
                operator = rest[0];
            }
            '%' | '#' => {
                operator = rest[0];
                longest = rest.get(1) == Some(&operator);
                if longest {
                    word_start = 2;
                }
            }
            _ => return Err(bad_substitution(content)),
        }
        let word_chars = &rest[word_start..];
        let value = self.parameter_value(&name);
        let is_set = value.is_some();
        let is_null = value.as_deref().map(|text| text.is_empty()).unwrap_or(true);
        let condition = if colon { !is_set || is_null } else { !is_set };
        match operator {
            '-' => {
                if condition {
                    let text = self.expand_fragment_string(word_chars, io)?;
                    append_value(builder, &text, quoted);
                } else if let Some(value) = value {
                    append_value(builder, &value, quoted);
                }
            }
            '=' => {
                if condition {
                    if !parser::is_valid_name(&name) {
                        return Err(Error::message(format!(
                            "{name}: cannot assign to a special parameter"
                        )));
                    }
                    let text = self.expand_fragment_string(word_chars, io)?;
                    self.set_var(&name, text.clone());
                    append_value(builder, &text, quoted);
                } else if let Some(value) = value {
                    append_value(builder, &value, quoted);
                }
            }
            '+' => {
                if !condition {
                    let text = self.expand_fragment_string(word_chars, io)?;
                    append_value(builder, &text, quoted);
                }
            }
            '?' => {
                if condition {
                    let message = self.expand_fragment_string(word_chars, io)?;
                    let detail = if message.is_empty() {
                        if colon {
                            "parameter null or not set"
                        } else {
                            "parameter not set"
                        }
                    } else {
                        message.as_str()
                    };
                    return Err(Error::message(format!("{name}: {detail}")));
                } else if let Some(value) = value {
                    append_value(builder, &value, quoted);
                }
            }
            '%' | '#' => {
                let value = value.unwrap_or_default();
                let pattern = self.expand_fragment_pattern(word_chars, io)?;
                let result = strip_pattern(&value, &pattern, operator == '#', longest);
                append_value(builder, &result, quoted);
            }
            _ => return Err(bad_substitution(content)),
        }
        Ok(end)
    }

    fn parameter_value(&self, name: &str) -> Option<String> {
        match name {
            "@" | "*" => Some(self.join_args()),
            "?" => Some(self.last_status.to_string()),
            "$" => Some(self.pid.to_string()),
            "!" => Some(
                self.last_background_pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_default(),
            ),
            "#" => Some(self.args.len().to_string()),
            "-" => Some(self.option_flags()),
            "0" => Some(self.arg0.clone()),
            _ => {
                if name.chars().all(|ch| ch.is_ascii_digit()) {
                    let position: usize = name.parse().ok()?;
                    if position == 0 {
                        Some(self.arg0.clone())
                    } else {
                        self.args.get(position - 1).cloned()
                    }
                } else {
                    self.get_var(name).map(str::to_owned)
                }
            }
        }
    }

    fn expand_backtick(
        &mut self,
        chars: &[char],
        index: usize,
        io: &ShellIo,
        builder: &mut Builder,
        quoted: bool,
    ) -> Result<usize> {
        let end = skip_backtick(chars, index)
            .ok_or_else(|| Error::message("unterminated backtick substitution"))?;
        let content: String = chars[index + 1..end - 1].iter().collect();
        let source = unescape_backticks(&content);
        let output = self.capture_command_substitution(&source, io)?;
        append_value(builder, &output, quoted);
        Ok(end)
    }

    fn capture_command_substitution(&mut self, source: &str, io: &ShellIo) -> Result<String> {
        let executable = std::env::current_exe()
            .map_err(|error| Error::message(format!("cannot locate shell executable: {error}")))?;
        let mut command = self.child_shell_command(executable, source);
        io.apply_to_command(&mut command)?;
        command.stdout(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| Error::message(format!("cannot start subshell: {error}")))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::message("cannot capture subshell output"))?;
        let mut output = Vec::new();
        stdout.read_to_end(&mut output)?;
        let _ = child.wait();
        let text = String::from_utf8_lossy(&output);
        let mut trimmed = text.as_ref();
        while let Some(rest) = trimmed.strip_suffix('\n') {
            trimmed = rest.strip_suffix('\r').unwrap_or(rest);
        }
        Ok(trimmed.to_string())
    }
}

impl ArithmeticContext for Shell {
    fn get(&mut self, name: &str) -> Option<String> {
        self.get_var(name).map(str::to_owned)
    }

    fn set(&mut self, name: &str, value: i64) -> Result<()> {
        if !parser::is_valid_name(name) {
            return Err(Error::message(format!(
                "arithmetic: cannot assign to `{name}`"
            )));
        }
        self.set_var(name, value.to_string());
        Ok(())
    }
}

fn append_value(builder: &mut Builder, value: &str, quoted: bool) {
    builder.push_text(value, !quoted, !quoted);
}

fn bad_substitution(content: &[char]) -> Error {
    let text: String = content.iter().collect();
    Error::message(format!("bad substitution: ${{{text}}}"))
}

fn parse_param_name(chars: &[char]) -> Option<(String, &[char])> {
    let first = *chars.first()?;
    if first.is_ascii_digit() {
        let mut end = 1;
        while end < chars.len() && chars[end].is_ascii_digit() {
            end += 1;
        }
        return Some((chars[..end].iter().collect(), &chars[end..]));
    }
    if matches!(first, '@' | '*' | '?' | '$' | '!' | '#' | '-') {
        return Some((first.to_string(), &chars[1..]));
    }
    if first == '_' || first.is_ascii_alphabetic() {
        let mut end = 1;
        while end < chars.len() && (chars[end] == '_' || chars[end].is_ascii_alphanumeric()) {
            end += 1;
        }
        return Some((chars[..end].iter().collect(), &chars[end..]));
    }
    None
}

fn encode_atoms(atoms: &[Atom]) -> String {
    let mut encoded = String::new();
    for atom in atoms {
        if atom.glob && atom.ch != '\\' {
            encoded.push(atom.ch);
        } else {
            glob::push_escaped(&mut encoded, atom.ch);
        }
    }
    encoded
}

fn is_ifs_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n')
}

fn split_field(field: Field, ifs: &str) -> Vec<Vec<Atom>> {
    let atoms = field.atoms;
    let mut result: Vec<Vec<Atom>> = Vec::new();
    let mut current: Vec<Atom> = Vec::new();
    let mut index = 0;
    while index < atoms.len() {
        let atom = atoms[index];
        let is_delimiter = atom.split && ifs.contains(atom.ch);
        if !is_delimiter {
            current.push(atom);
            index += 1;
            continue;
        }
        if is_ifs_whitespace(atom.ch) {
            let mut end = index;
            while end < atoms.len()
                && atoms[end].split
                && ifs.contains(atoms[end].ch)
                && is_ifs_whitespace(atoms[end].ch)
            {
                end += 1;
            }
            let followed_by_non_whitespace = end < atoms.len()
                && atoms[end].split
                && ifs.contains(atoms[end].ch)
                && !is_ifs_whitespace(atoms[end].ch);
            if followed_by_non_whitespace {
                if current.is_empty() {
                    result.push(Vec::new());
                } else {
                    result.push(std::mem::take(&mut current));
                }
                index = end + 1;
                while index < atoms.len()
                    && atoms[index].split
                    && ifs.contains(atoms[index].ch)
                    && is_ifs_whitespace(atoms[index].ch)
                {
                    index += 1;
                }
            } else {
                if !current.is_empty() {
                    result.push(std::mem::take(&mut current));
                }
                index = end;
            }
        } else {
            result.push(std::mem::take(&mut current));
            index += 1;
            while index < atoms.len()
                && atoms[index].split
                && ifs.contains(atoms[index].ch)
                && is_ifs_whitespace(atoms[index].ch)
            {
                index += 1;
            }
        }
    }
    if !current.is_empty() {
        result.push(current);
    }
    if result.is_empty() && field.forced {
        result.push(Vec::new());
    }
    result
}

fn strip_pattern(value: &str, pattern: &str, prefix: bool, longest: bool) -> String {
    let boundaries: Vec<usize> = value
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(value.len()))
        .collect();
    let mut best: Option<usize> = None;
    for boundary in boundaries {
        let candidate = if prefix {
            &value[..boundary]
        } else {
            &value[boundary..]
        };
        if glob::wildcard_match(pattern, candidate, false) {
            let replace = match best {
                None => true,
                Some(previous) => {
                    if prefix {
                        if longest {
                            boundary > previous
                        } else {
                            boundary < previous
                        }
                    } else if longest {
                        boundary < previous
                    } else {
                        boundary > previous
                    }
                }
            };
            if replace {
                best = Some(boundary);
            }
        }
    }
    match best {
        None => value.to_string(),
        Some(boundary) if prefix => value[boundary..].to_string(),
        Some(boundary) => value[..boundary].to_string(),
    }
}

fn skip_single_quoted(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    while index < chars.len() {
        if chars[index] == '\'' {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

fn skip_backtick(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '`' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

fn find_command_substitution_end(chars: &[char], dollar: usize) -> Result<usize> {
    let content_start = dollar + 2;
    let mut search = content_start;
    while search < chars.len() {
        let Some(relative) = chars[search..].iter().position(|ch| *ch == ')') else {
            break;
        };
        let candidate = search + relative;
        let fragment: String = chars[content_start..=candidate].iter().collect();
        let closes = match crate::lexer::lex(&fragment) {
            Ok(tokens) => tokens
                .last()
                .map(|token| {
                    token.end == fragment.len()
                        && matches!(
                            token.kind,
                            crate::lexer::TokenKind::Operator(crate::lexer::Operator::RParen)
                        )
                })
                .unwrap_or(false),
            Err(_) => false,
        };
        if closes {
            let content: String = chars[content_start..candidate].iter().collect();
            if crate::parser::parse(&content).is_ok() {
                return Ok(candidate + 1);
            }
        }
        search = candidate + 1;
    }
    Err(Error::message("unterminated command substitution"))
}

fn skip_ansi_c(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 2;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '\'' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

fn skip_double_quoted(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '"' => return Some(index + 1),
            '`' => index = skip_backtick(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'(') => index = skip_dollar_paren(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'{') => index = skip_braced(chars, index)?,
            _ => index += 1,
        }
    }
    None
}

fn comment_starts(chars: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    matches!(
        chars[index - 1],
        ' ' | '\t' | '\n' | '\r' | ';' | '|' | '&' | '(' | ')'
    )
}

fn skip_dollar_paren(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 2;
    let mut depth = 1usize;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '\'' => index = skip_single_quoted(chars, index)?,
            '"' => index = skip_double_quoted(chars, index)?,
            '`' => index = skip_backtick(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'\'') => index = skip_ansi_c(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'{') => index = skip_braced(chars, index)?,
            '#' if comment_starts(chars, index) => {
                while index < chars.len() && chars[index] != '\n' && chars[index] != '\r' {
                    index += 1;
                }
            }
            '(' => {
                depth += 1;
                index += 1;
            }
            ')' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    None
}

fn skip_braced(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 2;
    let mut depth = 1usize;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '\'' => index = skip_single_quoted(chars, index)?,
            '"' => index = skip_double_quoted(chars, index)?,
            '`' => index = skip_backtick(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'\'') => index = skip_ansi_c(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'(') => index = skip_dollar_paren(chars, index)?,
            '$' if chars.get(index + 1) == Some(&'{') => index = skip_braced(chars, index)?,
            '}' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    None
}

fn decode_ansi_c(chars: &[char], start: usize) -> Result<(String, usize)> {
    let mut index = start + 2;
    let mut output = String::new();
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        match ch {
            '\'' => return Ok((output, index)),
            '\\' => {
                if index >= chars.len() {
                    break;
                }
                let escape = chars[index];
                index += 1;
                match escape {
                    'a' => output.push('\u{0007}'),
                    'b' => output.push('\u{0008}'),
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
                    '\n' => {}
                    '\r' if chars.get(index) == Some(&'\n') => index += 1,
                    '0'..='7' => {
                        let mut value = escape.to_digit(8).unwrap_or(0);
                        let mut count = 1;
                        while count < 3 {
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
                    'c' => {
                        if let Some(&control) = chars.get(index) {
                            index += 1;
                            let folded = if control == '?' {
                                0x7f
                            } else {
                                (control as u32) & 0x1f
                            };
                            if let Some(character) = char::from_u32(folded) {
                                output.push(character);
                            }
                        } else {
                            output.push('\\');
                            output.push('c');
                        }
                    }
                    other => {
                        output.push('\\');
                        output.push(other);
                    }
                }
            }
            other => output.push(other),
        }
    }
    Err(Error::message("unterminated $'...' quote"))
}

fn unescape_backticks(content: &str) -> String {
    let chars: Vec<char> = content.chars().collect();
    let mut output = String::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            match chars.get(index + 1) {
                Some(&next @ ('`' | '$' | '\\')) => {
                    output.push(next);
                    index += 2;
                }
                Some('\n') => index += 2,
                Some('\r') if chars.get(index + 2) == Some(&'\n') => index += 3,
                _ => {
                    output.push('\\');
                    index += 1;
                }
            }
        } else {
            output.push(ch);
            index += 1;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "sush-expand-test-{}-{id}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn touch(&self, name: &str) {
            fs::write(self.path.join(name), b"x").unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_shell() -> Shell {
        let mut shell = Shell::new(false, None, None).unwrap();
        shell.unset_var("IFS");
        shell
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn expand(shell: &mut Shell, raw: &str) -> Vec<String> {
        shell
            .expand_word(raw, WordMode::Normal, &ShellIo::inherit())
            .unwrap_or_else(|error| panic!("failed to expand {raw:?}: {error}"))
    }

    fn expand_mode(shell: &mut Shell, raw: &str, mode: WordMode) -> Vec<String> {
        shell
            .expand_word(raw, mode, &ShellIo::inherit())
            .unwrap_or_else(|error| panic!("failed to expand {raw:?}: {error}"))
    }

    #[test]
    fn splits_only_unquoted_expansions() {
        let mut shell = test_shell();
        shell.set_var("x", "a b");
        assert_eq!(expand(&mut shell, "$x"), strings(&["a", "b"]));
        assert_eq!(expand(&mut shell, "\"$x\""), strings(&["a b"]));
        assert_eq!(expand(&mut shell, "'$x'"), strings(&["$x"]));
        assert_eq!(expand(&mut shell, r"\$x"), strings(&["$x"]));
        assert_eq!(expand(&mut shell, "a\"$x\"b"), strings(&["aa bb"]));
        assert_eq!(
            expand(&mut shell, "pre$x-post"),
            strings(&["prea", "b-post"])
        );
    }

    #[test]
    fn preserves_empty_quoted_fields_and_drops_empty_expansions() {
        let mut shell = test_shell();
        shell.set_var("empty", "");
        assert_eq!(expand(&mut shell, "$empty"), strings(&[]));
        assert_eq!(expand(&mut shell, "pre$empty"), strings(&["pre"]));
        assert_eq!(expand(&mut shell, "\"$empty\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "''"), strings(&[""]));
        assert_eq!(expand(&mut shell, "\"\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "$empty\"\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "\"\"$empty"), strings(&[""]));
    }

    #[test]
    fn expands_positional_parameters() {
        let mut shell = test_shell();
        shell.arg0 = "sush".to_string();
        shell.args = strings(&["first", "second"]);
        assert_eq!(expand(&mut shell, "$1"), strings(&["first"]));
        assert_eq!(expand(&mut shell, "${2}"), strings(&["second"]));
        assert_eq!(expand(&mut shell, "$3"), strings(&[]));
        assert_eq!(expand(&mut shell, "$#"), strings(&["2"]));
        assert_eq!(expand(&mut shell, "$0"), strings(&["sush"]));
        assert_eq!(expand(&mut shell, "\"$1\""), strings(&["first"]));
        assert_eq!(expand(&mut shell, "$10"), strings(&["first0"]));
        assert_eq!(expand(&mut shell, "${10}"), strings(&[]));
    }

    #[test]
    fn quoted_at_preserves_each_argument() {
        let mut shell = test_shell();
        shell.args = strings(&["a b", "c"]);
        assert_eq!(expand(&mut shell, "\"$@\""), strings(&["a b", "c"]));
        assert_eq!(expand(&mut shell, "\"${@}\""), strings(&["a b", "c"]));
        assert_eq!(expand(&mut shell, "x\"$@\"y"), strings(&["xa b", "cy"]));
        assert_eq!(expand(&mut shell, "\"$#\""), strings(&["2"]));
        shell.args = strings(&["a", "", "b"]);
        assert_eq!(expand(&mut shell, "\"$@\""), strings(&["a", "", "b"]));
        shell.args.clear();
        assert_eq!(expand(&mut shell, "\"$@\""), strings(&[]));
        assert_eq!(expand(&mut shell, "\"${@}\""), strings(&[]));
        assert_eq!(expand(&mut shell, "\"$*\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "x\"$@\""), strings(&["x"]));
    }

    #[test]
    fn star_joins_with_first_ifs_character() {
        let mut shell = test_shell();
        shell.args = strings(&["a", "b"]);
        assert_eq!(expand(&mut shell, "\"$*\""), strings(&["a b"]));
        shell.set_var("IFS", ":");
        assert_eq!(expand(&mut shell, "\"$*\""), strings(&["a:b"]));
        assert_eq!(expand(&mut shell, "\"$@\""), strings(&["a", "b"]));
    }

    #[test]
    fn supports_custom_ifs_split_rules() {
        let mut shell = test_shell();
        shell.set_var("IFS", ":");
        shell.set_var("x", ":a:");
        assert_eq!(expand(&mut shell, "$x"), strings(&["", "a"]));
        shell.set_var("x", "a::b");
        assert_eq!(expand(&mut shell, "$x"), strings(&["a", "", "b"]));
        shell.set_var("IFS", " :");
        shell.set_var("x", " :a");
        assert_eq!(expand(&mut shell, "$x"), strings(&["", "a"]));
        shell.set_var("x", "a : b");
        assert_eq!(expand(&mut shell, "$x"), strings(&["a", "b"]));
    }

    #[test]
    fn expands_default_assign_alternate_and_error_forms() {
        let mut shell = test_shell();
        assert_eq!(expand(&mut shell, "${x:-fallback}"), strings(&["fallback"]));
        assert_eq!(expand(&mut shell, "${x-fallback}"), strings(&["fallback"]));
        assert_eq!(expand(&mut shell, "${x:+alternate}"), strings(&[]));
        assert_eq!(expand(&mut shell, "\"${x:+alternate}\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "${x:=assigned}"), strings(&["assigned"]));
        assert_eq!(shell.get_var("x"), Some("assigned"));
        assert_eq!(
            expand(&mut shell, "${x:+alternate}"),
            strings(&["alternate"])
        );
        assert_eq!(expand(&mut shell, "${x:-fallback}"), strings(&["assigned"]));
        shell.set_var("x", "");
        assert_eq!(expand(&mut shell, "${x:-fallback}"), strings(&["fallback"]));
        assert_eq!(expand(&mut shell, "${x-fallback}"), strings(&[]));
        assert_eq!(expand(&mut shell, "\"${x-fallback}\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "${x:+alternate}"), strings(&[]));
        shell.unset_var("x");
        let error = shell
            .expand_word(
                "\"${x:?missing value}\"",
                WordMode::Normal,
                &ShellIo::inherit(),
            )
            .unwrap_err();
        assert!(error.to_string().contains("missing value"), "{error}");
    }

    #[test]
    fn expands_length_nested_and_empty_braced_forms() {
        let mut shell = test_shell();
        shell.set_var("x", "héllo");
        shell.set_var("y", "world");
        assert_eq!(expand(&mut shell, "${#x}"), strings(&["5"]));
        assert_eq!(expand(&mut shell, "${x:-${y}}"), strings(&["héllo"]));
        shell.unset_var("x");
        assert_eq!(expand(&mut shell, "${x:-${y}}"), strings(&["world"]));
        assert_eq!(expand(&mut shell, "${#missing}"), strings(&["0"]));
        shell.args = strings(&["a", "b", "c"]);
        assert_eq!(expand(&mut shell, "${#@}"), strings(&["3"]));
        assert_eq!(expand(&mut shell, "${#1}"), strings(&["1"]));
    }

    #[test]
    fn removes_prefixes_and_suffixes() {
        let mut shell = test_shell();
        shell.set_var("p", "/usr/local/bin/sush");
        assert_eq!(expand(&mut shell, "${p##*/}"), strings(&["sush"]));
        assert_eq!(
            expand(&mut shell, "${p#*/}"),
            strings(&["usr/local/bin/sush"])
        );
        assert_eq!(expand(&mut shell, "${p%/*}"), strings(&["/usr/local/bin"]));
        assert_eq!(expand(&mut shell, "\"${p%%/*}\""), strings(&[""]));
    }

    #[test]
    fn nounset_reports_unset_variables() {
        let mut shell = test_shell();
        shell.options.nounset = true;
        assert!(shell
            .expand_word("$missing", WordMode::Normal, &ShellIo::inherit())
            .is_err());
        assert!(shell
            .expand_word("${missing}", WordMode::Normal, &ShellIo::inherit())
            .is_err());
        assert_eq!(expand(&mut shell, "${missing:-ok}"), strings(&["ok"]));
        shell.set_var("present", "");
        assert_eq!(expand(&mut shell, "\"$present\""), strings(&[""]));
        assert_eq!(expand(&mut shell, "$present"), strings(&[]));
    }

    #[test]
    fn expands_arithmetic_expressions() {
        let mut shell = test_shell();
        shell.set_var("n", "4");
        assert_eq!(expand(&mut shell, "$((n + 2))"), strings(&["6"]));
        assert_eq!(expand(&mut shell, "$(( (1 + 2) * 3 ))"), strings(&["9"]));
        assert_eq!(expand(&mut shell, "$(( $n * 2 ))"), strings(&["8"]));
        assert_eq!(expand(&mut shell, "$((n += 3))"), strings(&["7"]));
        assert_eq!(shell.get_var("n"), Some("7"));
        assert!(shell
            .expand_word("$((1 / 0))", WordMode::Normal, &ShellIo::inherit())
            .is_err());
    }

    #[test]
    fn decodes_ansi_c_quotes() {
        let shell = &mut test_shell();
        assert_eq!(expand(shell, r"$'a\nb'"), strings(&["a\nb"]));
        assert_eq!(expand(shell, r"$'\x41\u00e9\t'"), strings(&["Aé\t"]));
        assert_eq!(expand(shell, r"$'\101'"), strings(&["A"]));
        assert_eq!(expand(shell, r"$'\cA'"), strings(&["\u{0001}"]));
        assert_eq!(expand(shell, r"$'\q'"), strings(&["\\q"]));
    }

    #[test]
    fn expands_tildes_from_shell_variables() {
        let mut shell = test_shell();
        shell.set_var("HOME", "/home/tester");
        shell.set_var("PWD", "/work/project");
        shell.set_var("OLDPWD", "/work/previous");
        assert_eq!(expand(&mut shell, "~/bin"), strings(&["/home/tester/bin"]));
        assert_eq!(expand(&mut shell, "~"), strings(&["/home/tester"]));
        assert_eq!(
            expand(&mut shell, "~+/src"),
            strings(&["/work/project/src"])
        );
        assert_eq!(expand(&mut shell, "~-"), strings(&["/work/previous"]));
        assert_eq!(expand(&mut shell, "~someone"), strings(&["~someone"]));
    }

    #[test]
    fn assignment_and_pattern_modes_skip_splitting_and_globbing() {
        let mut shell = test_shell();
        shell.set_var("x", "a b");
        assert_eq!(
            expand_mode(&mut shell, "$x", WordMode::Assignment),
            strings(&["a b"])
        );
        assert_eq!(
            expand_mode(&mut shell, "\"$x\"", WordMode::Redirect),
            strings(&["a b"])
        );
        shell.set_var("x", "*");
        assert_eq!(
            expand_mode(&mut shell, "$x", WordMode::Pattern),
            strings(&["*"])
        );
        assert_eq!(
            expand_mode(&mut shell, "\"$x\"", WordMode::Pattern),
            strings(&["\\*"])
        );
        shell.args = strings(&["a b", "c"]);
        assert_eq!(
            expand_mode(&mut shell, "$@", WordMode::Assignment),
            strings(&["a b c"])
        );
    }

    #[test]
    fn expands_pathnames_and_keeps_literals_when_nothing_matches() {
        let temp = TempDir::new();
        temp.touch("alpha.txt");
        temp.touch("beta.txt");
        temp.touch("gamma.rs");
        temp.touch(".hidden.txt");
        let base = temp.path.to_string_lossy().replace('\\', "/");
        let mut shell = test_shell();

        let pattern = format!("{base}/*.txt");
        let mut expected = vec![
            temp.path.join("alpha.txt").to_string_lossy().into_owned(),
            temp.path.join("beta.txt").to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(expand(&mut shell, &pattern), expected);

        let quoted = format!("\"{pattern}\"");
        assert_eq!(expand(&mut shell, &quoted), strings(&[pattern.as_str()]));

        let missing = format!("{base}/*.none");
        assert_eq!(expand(&mut shell, &missing), strings(&[missing.as_str()]));
    }

    #[test]
    fn leaves_unknown_dollar_sequences_literal() {
        let mut shell = test_shell();
        assert_eq!(expand(&mut shell, "$"), strings(&["$"]));
        assert_eq!(expand(&mut shell, "cost$"), strings(&["cost$"]));
        assert_eq!(expand(&mut shell, "a$.b"), strings(&["a$.b"]));
        assert_eq!(expand(&mut shell, "\"$.\""), strings(&["$."]));
    }
}
