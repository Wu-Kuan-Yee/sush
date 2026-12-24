//! Interactive line editing, history navigation, and completion.
//!
//! The editor is intentionally small and has no dependencies beyond a terminal
//! mode primitive and Unicode display widths. It uses the same redraw and key
//! decoding path on Unix terminals and on Windows consoles that support
//! virtual-terminal input.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{self, ErrorKind, IsTerminal, Read, Write};
use std::path::PathBuf;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::builtins;
use crate::lexer::{Operator, TokenKind};
use crate::platform;
use crate::shell::{self, Shell};

/// Result of reading one interactive line.
#[derive(Debug, PartialEq, Eq)]
pub enum LineOutcome {
    /// A completed command line, without its line ending.
    Line(String),
    /// The user cancelled the line (Ctrl-C) or an interrupt arrived.
    Interrupted,
    /// Input ended (Ctrl-D on an empty line or end of input).
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuoteState {
    None,
    Single,
    Double,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompletionKind {
    Command,
    File,
}

#[derive(Clone, Debug)]
struct Candidate {
    raw: String,
    is_dir: bool,
}

/// A decoded key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Char(char),
    Enter,
    Eof,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Tab,
    CtrlC,
    CtrlD,
    CtrlK,
    CtrlL,
    CtrlU,
    CtrlY,
    WordLeft,
    WordRight,
    WordBackspace,
    WordDelete,
    Ignore,
}

/// Read one line for an interactive shell.
///
/// When standard input and output are terminals, the full editor is used.
/// Piped input, redirected output, and platforms without a supported terminal
/// mode fall back to ordinary line reads.
pub fn read_line(prompt: &str, shell: &Shell, history_enabled: bool) -> io::Result<LineOutcome> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        if let Some(mode) = platform::enter_terminal_mode() {
            let width = terminal_width();
            let mut editor = Editor::new(shell, history_enabled);
            let mut reader = TerminalReader;
            let result = {
                let stdout = io::stdout();
                let mut output = stdout.lock();
                editor.run(prompt, &mut reader, &mut output, width)
            };
            drop(mode);
            return result;
        }
    }
    fallback_read_line(prompt)
}

struct TerminalReader;

impl Read for TerminalReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        platform::read_stdin(buffer)
    }
}

fn terminal_width() -> usize {
    if let Some(width) = platform::terminal_width() {
        if width >= 8 {
            return width;
        }
    }
    if let Ok(value) = env::var("COLUMNS") {
        if let Ok(width) = value.parse::<usize>() {
            if width >= 8 {
                return width;
            }
        }
    }
    80
}

fn fallback_read_line(prompt: &str) -> io::Result<LineOutcome> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    output.write_all(prompt.as_bytes())?;
    output.flush()?;
    #[cfg(any(unix, windows))]
    let mut reader: Box<dyn Read> = Box::new(TerminalReader);
    #[cfg(not(any(unix, windows)))]
    let mut reader: Box<dyn Read> = Box::new(io::stdin());
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 1];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                if bytes.is_empty() {
                    output.write_all(b"\n")?;
                    output.flush()?;
                    return Ok(LineOutcome::Eof);
                }
                return Ok(LineOutcome::Line(
                    String::from_utf8_lossy(&bytes).into_owned(),
                ));
            }
            Ok(_) => {
                let byte = buffer[0];
                if byte == b'\n' {
                    return Ok(LineOutcome::Line(
                        String::from_utf8_lossy(&bytes).into_owned(),
                    ));
                }
                if byte == b'\r' {
                    continue;
                }
                bytes.push(byte);
                if platform::interrupt_requested() {
                    output.write_all(b"\n")?;
                    output.flush()?;
                    return Ok(LineOutcome::Interrupted);
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                if platform::interrupt_requested() {
                    output.write_all(b"\n")?;
                    output.flush()?;
                    return Ok(LineOutcome::Interrupted);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

struct Editor<'a> {
    shell: &'a Shell,
    history_enabled: bool,
    buffer: Vec<char>,
    cursor: usize,
    history_index: Option<usize>,
    draft: Vec<char>,
    kill_buffer: String,
    path_commands: Option<BTreeSet<String>>,
}

impl<'a> Editor<'a> {
    fn new(shell: &'a Shell, history_enabled: bool) -> Self {
        Self {
            shell,
            history_enabled,
            buffer: Vec::new(),
            cursor: 0,
            history_index: None,
            draft: Vec::new(),
            kill_buffer: String::new(),
            path_commands: None,
        }
    }

    fn run(
        &mut self,
        prompt: &str,
        reader: &mut dyn Read,
        output: &mut dyn Write,
        width: usize,
    ) -> io::Result<LineOutcome> {
        self.buffer.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft.clear();
        self.kill_buffer.clear();
        self.redraw(prompt, output, width)?;
        loop {
            let key = match read_key(reader) {
                Ok(key) => key,
                Err(error) if error.kind() == ErrorKind::Interrupted => {
                    self.finish_line(prompt, output, width)?;
                    return Ok(LineOutcome::Interrupted);
                }
                Err(error) => return Err(error),
            };
            if platform::interrupt_requested() {
                self.finish_line(prompt, output, width)?;
                return Ok(LineOutcome::Interrupted);
            }
            match key {
                Key::Enter => {
                    self.finish_line(prompt, output, width)?;
                    return Ok(LineOutcome::Line(self.buffer.iter().collect()));
                }
                Key::Eof => {
                    self.finish_line(prompt, output, width)?;
                    return Ok(LineOutcome::Eof);
                }
                Key::CtrlC => {
                    self.finish_line(prompt, output, width)?;
                    return Ok(LineOutcome::Interrupted);
                }
                Key::CtrlD => {
                    if self.buffer.is_empty() {
                        self.finish_line(prompt, output, width)?;
                        return Ok(LineOutcome::Eof);
                    }
                    if self.cursor < self.buffer.len() {
                        self.delete();
                    } else {
                        self.bell(output)?;
                    }
                }
                Key::Char(ch) => self.insert(ch),
                Key::Backspace => self.backspace(),
                Key::Delete => self.delete(),
                Key::Left => {
                    if self.cursor > 0 {
                        self.cursor -= 1;
                    }
                }
                Key::Right => {
                    if self.cursor < self.buffer.len() {
                        self.cursor += 1;
                    }
                }
                Key::Home => self.cursor = 0,
                Key::End => self.cursor = self.buffer.len(),
                Key::Up => self.history_previous(1),
                Key::Down => self.history_next(1),
                Key::PageUp => self.history_previous(5),
                Key::PageDown => self.history_next(5),
                Key::Tab => self.complete(output)?,
                Key::CtrlK => self.kill_to_end(),
                Key::CtrlL => {
                    output.write_all(b"\x1b[2J\x1b[H")?;
                    output.flush()?;
                }
                Key::CtrlU => self.kill_to_start(),
                Key::CtrlY => self.yank(),
                Key::WordLeft => self.move_word_left(),
                Key::WordRight => self.move_word_right(),
                Key::WordBackspace => self.kill_word_backward(),
                Key::WordDelete => self.delete_word_forward(),
                Key::Ignore => {}
            }
            self.redraw(prompt, output, width)?;
        }
    }
}

impl<'a> Editor<'a> {
    fn word_start_and_quote(&self) -> (usize, QuoteState) {
        let mut start = 0;
        let mut quote = QuoteState::None;
        let mut escaped = false;
        for (index, &ch) in self.buffer[..self.cursor].iter().enumerate() {
            if quote != QuoteState::None {
                if escaped {
                    escaped = false;
                    continue;
                }
                if quote == QuoteState::Double && ch == '\\' {
                    escaped = true;
                    continue;
                }
                if (quote == QuoteState::Single && ch == '\'')
                    || (quote == QuoteState::Double && ch == '"')
                {
                    quote = QuoteState::None;
                }
                continue;
            }
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '\'' => quote = QuoteState::Single,
                '"' => quote = QuoteState::Double,
                ch if ch.is_whitespace() => start = index + 1,
                '|' | '&' | ';' | '(' | ')' | '<' | '>' => start = index + 1,
                _ => {}
            }
        }
        (start, quote)
    }

    fn completion_kind(&self, word_start: usize) -> CompletionKind {
        let before: String = self.buffer[..word_start].iter().collect();
        let Ok(tokens) = crate::lexer::lex(&before) else {
            return CompletionKind::File;
        };
        let Some(last) = tokens.last() else {
            return CompletionKind::Command;
        };
        match &last.kind {
            TokenKind::Newline => return CompletionKind::Command,
            TokenKind::Operator(operator) => {
                return match operator {
                    Operator::Redirect { .. } | Operator::DoubleSemi | Operator::RParen => {
                        CompletionKind::File
                    }
                    _ => CompletionKind::Command,
                };
            }
            TokenKind::Word(word) => {
                if is_command_introducer(word) {
                    return CompletionKind::Command;
                }
            }
        }

        // If everything before this word is an assignment or a redirection,
        // the current word is the command name.
        let mut index = 0;
        while index < tokens.len() {
            match &tokens[index].kind {
                TokenKind::Newline => index += 1,
                TokenKind::Operator(Operator::Redirect { .. }) => {
                    index += 1;
                    if matches!(
                        tokens.get(index).map(|token| &token.kind),
                        Some(TokenKind::Word(_))
                    ) {
                        index += 1;
                    }
                }
                TokenKind::Word(word) if is_assignment_word(word) => index += 1,
                _ => return CompletionKind::File,
            }
        }
        CompletionKind::Command
    }

    fn command_candidates(&mut self, base: &str) -> Vec<Candidate> {
        if self.path_commands.is_none() {
            self.path_commands = Some(self.shell.path_commands());
        }
        let mut names = BTreeSet::new();
        for name in builtins::builtin_names() {
            names.insert(name.to_string());
        }
        names.extend(self.shell.aliases.keys().cloned());
        names.extend(self.shell.functions.keys().cloned());
        if let Some(commands) = &self.path_commands {
            names.extend(commands.iter().cloned());
        }
        let ignore_case = self.shell.options.completion_ignore_case;
        names
            .into_iter()
            .filter(|name| prefix_matches(name, base, ignore_case))
            .map(|raw| Candidate { raw, is_dir: false })
            .collect()
    }

    fn replace_from(&mut self, start: usize, replacement: &str) {
        let characters: Vec<char> = replacement.chars().collect();
        let count = characters.len();
        self.buffer.splice(start..self.cursor, characters);
        self.cursor = start + count;
    }

    fn complete(&mut self, output: &mut dyn Write) -> io::Result<()> {
        let (word_start, quote) = self.word_start_and_quote();
        let token: String = self.buffer[word_start..self.cursor].iter().collect();
        let (replace_start, base) = match quote {
            QuoteState::None => match decode_unquoted(&token) {
                Some(base) => (word_start, base),
                None => {
                    self.bell(output)?;
                    return Ok(());
                }
            },
            QuoteState::Single => {
                let Some(rest) = token.strip_prefix('\'') else {
                    self.bell(output)?;
                    return Ok(());
                };
                (word_start + 1, rest.to_string())
            }
            QuoteState::Double => {
                let Some(rest) = token.strip_prefix('"') else {
                    self.bell(output)?;
                    return Ok(());
                };
                match decode_double(rest) {
                    Some(base) => (word_start + 1, base),
                    None => {
                        self.bell(output)?;
                        return Ok(());
                    }
                }
            }
        };

        let path_like = base.contains('/')
            || (cfg!(windows) && quote != QuoteState::None && base.contains('\\'))
            || (quote == QuoteState::None && base.starts_with('~'));
        let kind = if path_like {
            CompletionKind::File
        } else {
            self.completion_kind(word_start)
        };
        let mut candidates = match kind {
            CompletionKind::Command => self.command_candidates(&base),
            CompletionKind::File => {
                path_candidates(&base, quote, self.shell.options.completion_ignore_case)
            }
        };
        candidates.sort_by(|left, right| left.raw.cmp(&right.raw));
        candidates.dedup_by(|left, right| left.raw == right.raw);
        if candidates.is_empty() {
            self.bell(output)?;
            return Ok(());
        }

        let at_token_end =
            self.cursor == self.buffer.len() || self.buffer[self.cursor].is_whitespace();
        let base_characters = base.chars().count();
        if candidates.len() == 1 {
            let candidate = &candidates[0];
            let mut rendered = render_candidate(&candidate.raw, quote);
            if candidate.is_dir {
                // Leave directories open so another Tab can continue into
                // them; quoted directories remain inside their opening quote.
            } else if at_token_end {
                match quote {
                    QuoteState::Single => rendered.push('\''),
                    QuoteState::Double => rendered.push('"'),
                    QuoteState::None => {}
                }
                rendered.push(' ');
            }
            self.replace_from(replace_start, &rendered);
            return Ok(());
        }

        let common = common_prefix(&candidates);
        if common.chars().count() > base_characters {
            let rendered = render_candidate(&common, quote);
            self.replace_from(replace_start, &rendered);
            return Ok(());
        }
        self.display_candidates(&candidates, output)
    }

    fn display_candidates(
        &self,
        candidates: &[Candidate],
        output: &mut dyn Write,
    ) -> io::Result<()> {
        output.write_all(b"\r\n")?;
        for (index, candidate) in candidates.iter().enumerate() {
            if index > 0 {
                output.write_all(b"  ")?;
            }
            output.write_all(candidate.raw.as_bytes())?;
        }
        output.write_all(b"\r\n")?;
        output.flush()
    }
}

fn is_command_introducer(word: &str) -> bool {
    matches!(
        word,
        "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "!" | "{" | "time"
    )
}

fn is_assignment_word(word: &str) -> bool {
    let Some(index) = word.find('=') else {
        return false;
    };
    let name = &word[..index];
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && characters.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn decode_unquoted(token: &str) -> Option<String> {
    let mut characters = token.chars();
    let mut decoded = String::new();
    while let Some(ch) = characters.next() {
        match ch {
            '\\' => decoded.push(characters.next()?),
            '\'' | '"' | '`' => return None,
            _ => decoded.push(ch),
        }
    }
    Some(decoded)
}

fn decode_double(token: &str) -> Option<String> {
    let mut characters = token.chars();
    let mut decoded = String::new();
    while let Some(ch) = characters.next() {
        if ch == '\\' {
            decoded.push(characters.next()?);
        } else {
            decoded.push(ch);
        }
    }
    Some(decoded)
}

fn prefix_matches(name: &str, base: &str, ignore_case: bool) -> bool {
    if ignore_case {
        name.to_lowercase().starts_with(&base.to_lowercase())
    } else {
        name.starts_with(base)
    }
}

fn common_prefix(candidates: &[Candidate]) -> String {
    let mut prefix: Vec<char> = candidates[0].raw.chars().collect();
    for candidate in &candidates[1..] {
        let other: Vec<char> = candidate.raw.chars().collect();
        let mut length = 0;
        while length < prefix.len() && length < other.len() && prefix[length] == other[length] {
            length += 1;
        }
        prefix.truncate(length);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

fn render_candidate(text: &str, quote: QuoteState) -> String {
    match quote {
        QuoteState::None => escape_unquoted(text),
        QuoteState::Single => text.replace('\'', "'\\''"),
        QuoteState::Double => escape_double(text),
    }
}

fn escape_unquoted(text: &str) -> String {
    let mut rendered = String::new();
    for ch in text.chars() {
        if ch.is_whitespace()
            || matches!(
                ch,
                '\\' | '\''
                    | '"'
                    | '$'
                    | '`'
                    | '&'
                    | '|'
                    | ';'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '*'
                    | '?'
                    | '#'
                    | '!'
                    | '='
            )
        {
            rendered.push('\\');
        }
        rendered.push(ch);
    }
    rendered
}

fn escape_double(text: &str) -> String {
    let mut rendered = String::new();
    for ch in text.chars() {
        if matches!(ch, '\\' | '"' | '$' | '`') {
            rendered.push('\\');
        }
        rendered.push(ch);
    }
    rendered
}

struct PathSpec {
    scan_dir: PathBuf,
    display_prefix: String,
    base_name: String,
}

fn path_candidates(base: &str, quote: QuoteState, ignore_case: bool) -> Vec<Candidate> {
    let Some(spec) = path_spec(base, quote) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&spec.scan_dir) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && !spec.base_name.starts_with('.') {
            continue;
        }
        if !prefix_matches(&name, &spec.base_name, ignore_case) {
            continue;
        }
        let is_dir = entry.path().is_dir();
        let mut raw = String::new();
        raw.push_str(&spec.display_prefix);
        raw.push_str(&name);
        if is_dir {
            raw.push('/');
        }
        candidates.push(Candidate { raw, is_dir });
    }
    candidates
}

fn path_spec(base: &str, quote: QuoteState) -> Option<PathSpec> {
    if quote == QuoteState::None && (base == "~" || base.starts_with("~/")) {
        let home = shell::home_dir()?;
        let rest = base.strip_prefix("~/").unwrap_or("");
        let (directory_prefix, base_name) = match rest.rfind('/') {
            Some(index) => (&rest[..=index], &rest[index + 1..]),
            None => ("", rest),
        };
        return Some(PathSpec {
            scan_dir: home.join(directory_prefix),
            display_prefix: format!("~/{directory_prefix}"),
            base_name: base_name.to_string(),
        });
    }
    if quote == QuoteState::None && base.starts_with('~') {
        return None;
    }
    let allow_backslash = cfg!(windows) && quote != QuoteState::None;
    let separator = base
        .char_indices()
        .rev()
        .find(|(_, ch)| *ch == '/' || (allow_backslash && *ch == '\\'))
        .map(|(index, _)| index);
    match separator {
        Some(index) => {
            let (directory, name) = base.split_at(index + 1);
            Some(PathSpec {
                scan_dir: PathBuf::from(directory),
                display_prefix: directory.to_string(),
                base_name: name.to_string(),
            })
        }
        None => Some(PathSpec {
            scan_dir: PathBuf::from("."),
            display_prefix: String::new(),
            base_name: base.to_string(),
        }),
    }
}

impl<'a> Editor<'a> {
    fn redraw(&self, prompt: &str, output: &mut dyn Write, width: usize) -> io::Result<()> {
        let width = width.max(8);
        let line: String = self.buffer.iter().collect();
        let prompt_width = visible_width(prompt);
        let line_width = line.width();
        if prompt_width + line_width < width {
            let cursor_column = prompt_width + text_width(&self.buffer[..self.cursor]);
            output.write_all(b"\r\x1b[2K")?;
            output.write_all(prompt.as_bytes())?;
            output.write_all(line.as_bytes())?;
            output.write_all(b"\r")?;
            if cursor_column > 0 {
                write!(output, "\x1b[{cursor_column}C")?;
            }
        } else {
            let marker = "> ";
            let available = width.saturating_sub(marker.len() + 1);
            let mut start = self.cursor;
            let mut used = 0;
            while start > 0 {
                let character_width = char_width(self.buffer[start - 1]);
                if used + character_width > available {
                    break;
                }
                used += character_width;
                start -= 1;
            }
            let mut end = start;
            let mut shown = 0;
            while end < self.buffer.len() {
                let character_width = char_width(self.buffer[end]);
                if shown + character_width > available {
                    break;
                }
                shown += character_width;
                end += 1;
            }
            let cursor_column = marker.len() + text_width(&self.buffer[start..self.cursor]);
            output.write_all(b"\r\x1b[2K")?;
            output.write_all(marker.as_bytes())?;
            let window: String = self.buffer[start..end].iter().collect();
            output.write_all(window.as_bytes())?;
            output.write_all(b"\r")?;
            if cursor_column > 0 {
                write!(output, "\x1b[{cursor_column}C")?;
            }
        }
        output.flush()
    }
}

fn char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

fn text_width(text: &[char]) -> usize {
    text.iter().map(|ch| char_width(*ch)).sum()
}

fn visible_width(text: &str) -> usize {
    let mut width = 0;
    let mut characters = text.chars().peekable();
    while let Some(ch) = characters.next() {
        if ch == '\x1b' {
            match characters.next() {
                Some('[') => {
                    while let Some(next) = characters.next() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(next) = characters.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' {
                            if characters.peek() == Some(&'\\') {
                                characters.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if ch == '\n' || ch == '\r' {
            continue;
        }
        width += char_width(ch);
    }
    width
}

fn read_byte(reader: &mut dyn Read) -> io::Result<Option<u8>> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(error) if error.kind() == ErrorKind::Interrupted => {
                if platform::interrupt_requested() {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_key(reader: &mut dyn Read) -> io::Result<Key> {
    let Some(byte) = read_byte(reader)? else {
        return Ok(Key::Eof);
    };
    Ok(match byte {
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        b'\t' => Key::Tab,
        0x01 => Key::Home,
        0x02 => Key::Left,
        0x03 => Key::CtrlC,
        0x04 => Key::CtrlD,
        0x05 => Key::End,
        0x06 => Key::Right,
        0x07 => Key::Ignore,
        0x0b => Key::CtrlK,
        0x0c => Key::CtrlL,
        0x0e => Key::Down,
        0x10 => Key::Up,
        0x15 => Key::CtrlU,
        0x17 => Key::WordBackspace,
        0x19 => Key::CtrlY,
        0x1a => Key::Ignore,
        0x1b => read_escape(reader)?,
        byte if byte < 0x20 => Key::Ignore,
        byte if byte < 0x80 => Key::Char(byte as char),
        byte => read_utf8(reader, byte)?,
    })
}

fn read_escape(reader: &mut dyn Read) -> io::Result<Key> {
    let Some(next) = read_byte(reader)? else {
        return Ok(Key::Eof);
    };
    match next {
        b'[' => read_csi(reader),
        b'O' => {
            let Some(final_byte) = read_byte(reader)? else {
                return Ok(Key::Eof);
            };
            Ok(match final_byte {
                b'A' => Key::Up,
                b'B' => Key::Down,
                b'C' => Key::Right,
                b'D' => Key::Left,
                b'H' => Key::Home,
                b'F' => Key::End,
                _ => Key::Ignore,
            })
        }
        b'b' | b'B' => Ok(Key::WordLeft),
        b'f' | b'F' => Ok(Key::WordRight),
        b'd' | b'D' => Ok(Key::WordDelete),
        0x7f | 0x08 => Ok(Key::WordBackspace),
        _ => Ok(Key::Ignore),
    }
}

fn read_csi(reader: &mut dyn Read) -> io::Result<Key> {
    let mut parameters = String::new();
    loop {
        let Some(byte) = read_byte(reader)? else {
            return Ok(Key::Eof);
        };
        if byte == 0x1b {
            return Ok(Key::Ignore);
        }
        if byte.is_ascii_digit() || matches!(byte, b';' | b':' | b'?' | b'<' | b'=' | b'>') {
            if parameters.len() < 32 {
                parameters.push(byte as char);
            }
            continue;
        }
        if (0x20..=0x2f).contains(&byte) {
            continue;
        }
        if (0x40..=0x7e).contains(&byte) {
            return Ok(interpret_csi(&parameters, byte));
        }
        return Ok(Key::Ignore);
    }
}

fn interpret_csi(parameters: &str, final_byte: u8) -> Key {
    let parts: Vec<&str> = parameters.split(';').collect();
    let parameter = |index: usize| -> Option<u32> {
        parts.get(index).and_then(|part| part.parse::<u32>().ok())
    };
    match final_byte {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => {
            let modifier = parameter(1).unwrap_or(1);
            if (3..=8).contains(&modifier) {
                Key::WordRight
            } else {
                Key::Right
            }
        }
        b'D' => {
            let modifier = parameter(1).unwrap_or(1);
            if (3..=8).contains(&modifier) {
                Key::WordLeft
            } else {
                Key::Left
            }
        }
        b'H' => Key::Home,
        b'F' => Key::End,
        b'~' => match parameter(0).unwrap_or(0) {
            1 | 7 => Key::Home,
            4 | 8 => Key::End,
            3 => Key::Delete,
            5 => Key::PageUp,
            6 => Key::PageDown,
            _ => Key::Ignore,
        },
        _ => Key::Ignore,
    }
}

fn read_utf8(reader: &mut dyn Read, first: u8) -> io::Result<Key> {
    let length = match first {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Ok(Key::Ignore),
    };
    let mut bytes = vec![first];
    while bytes.len() < length {
        match read_byte(reader)? {
            Some(byte) => bytes.push(byte),
            None => return Ok(Key::Eof),
        }
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok(text.chars().next().map(Key::Char).unwrap_or(Key::Ignore)),
        Err(_) => Ok(Key::Ignore),
    }
}

impl<'a> Editor<'a> {
    fn insert(&mut self, ch: char) {
        self.buffer.insert(self.cursor, ch);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.buffer.remove(self.cursor);
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.buffer.len() {
            self.buffer.remove(self.cursor);
        }
    }

    fn kill_to_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let removed: String = self.buffer.drain(..self.cursor).collect();
        self.cursor = 0;
        if !removed.is_empty() {
            self.kill_buffer = removed;
        }
    }

    fn kill_to_end(&mut self) {
        if self.cursor >= self.buffer.len() {
            return;
        }
        let removed: String = self.buffer.drain(self.cursor..).collect();
        if !removed.is_empty() {
            self.kill_buffer = removed;
        }
    }

    fn yank(&mut self) {
        if self.kill_buffer.is_empty() {
            return;
        }
        let text: Vec<char> = self.kill_buffer.chars().collect();
        let count = text.len();
        self.buffer.splice(self.cursor..self.cursor, text);
        self.cursor += count;
    }

    fn previous_word_start(&self) -> usize {
        let mut position = self.cursor;
        while position > 0 && self.buffer[position - 1].is_whitespace() {
            position -= 1;
        }
        while position > 0 && !self.buffer[position - 1].is_whitespace() {
            position -= 1;
        }
        position
    }

    fn next_word_end(&self) -> usize {
        let mut position = self.cursor;
        while position < self.buffer.len() && self.buffer[position].is_whitespace() {
            position += 1;
        }
        while position < self.buffer.len() && !self.buffer[position].is_whitespace() {
            position += 1;
        }
        position
    }

    fn move_word_left(&mut self) {
        self.cursor = self.previous_word_start();
    }

    fn move_word_right(&mut self) {
        self.cursor = self.next_word_end();
    }

    fn kill_word_backward(&mut self) {
        let start = self.previous_word_start();
        if start == self.cursor {
            return;
        }
        let removed: String = self.buffer.drain(start..self.cursor).collect();
        self.cursor = start;
        if !removed.is_empty() {
            self.kill_buffer = removed;
        }
    }

    fn delete_word_forward(&mut self) {
        let end = self.next_word_end();
        if end == self.cursor {
            return;
        }
        let removed: String = self.buffer.drain(self.cursor..end).collect();
        if !removed.is_empty() {
            self.kill_buffer = removed;
        }
    }

    fn history_previous(&mut self, steps: usize) {
        if !self.history_enabled || self.shell.history.is_empty() {
            return;
        }
        match self.history_index {
            None => {
                self.draft = self.buffer.clone();
                let last = self.shell.history.len().saturating_sub(steps);
                self.history_index = Some(last);
            }
            Some(index) => {
                self.history_index = Some(index.saturating_sub(steps));
            }
        }
        if let Some(index) = self.history_index {
            self.buffer = self.shell.history[index].chars().collect();
            self.cursor = self.buffer.len();
        }
    }

    fn history_next(&mut self, steps: usize) {
        if !self.history_enabled {
            return;
        }
        let Some(index) = self.history_index else {
            return;
        };
        let next = index.saturating_add(steps);
        if next >= self.shell.history.len() {
            self.history_index = None;
            self.buffer = std::mem::take(&mut self.draft);
        } else {
            self.history_index = Some(next);
            self.buffer = self.shell.history[next].chars().collect();
        }
        self.cursor = self.buffer.len();
    }

    fn bell(&self, output: &mut dyn Write) -> io::Result<()> {
        output.write_all(b"\x07")?;
        output.flush()
    }

    fn finish_line(
        &mut self,
        prompt: &str,
        output: &mut dyn Write,
        width: usize,
    ) -> io::Result<()> {
        self.cursor = self.buffer.len();
        self.redraw(prompt, output, width)?;
        output.write_all(b"\r\n")?;
        output.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn key(bytes: &[u8]) -> Key {
        let mut reader = Cursor::new(bytes.to_vec());
        read_key(&mut reader).unwrap()
    }

    fn new_shell() -> Shell {
        Shell::new(false, None, None).unwrap()
    }

    #[test]
    fn decodes_common_editing_and_navigation_keys() {
        assert_eq!(key(b"\x1b[A"), Key::Up);
        assert_eq!(key(b"\x1b[B"), Key::Down);
        assert_eq!(key(b"\x1b[C"), Key::Right);
        assert_eq!(key(b"\x1b[D"), Key::Left);
        assert_eq!(key(b"\x1bOA"), Key::Up);
        assert_eq!(key(b"\x1bOD"), Key::Left);
        assert_eq!(key(b"\x1b[H"), Key::Home);
        assert_eq!(key(b"\x1b[F"), Key::End);
        assert_eq!(key(b"\x1b[1~"), Key::Home);
        assert_eq!(key(b"\x1b[4~"), Key::End);
        assert_eq!(key(b"\x1b[7~"), Key::Home);
        assert_eq!(key(b"\x1b[8~"), Key::End);
        assert_eq!(key(b"\x1b[5~"), Key::PageUp);
        assert_eq!(key(b"\x1b[6~"), Key::PageDown);
        assert_eq!(key(b"\x1b[3~"), Key::Delete);
        assert_eq!(key(b"\x01"), Key::Home);
        assert_eq!(key(b"\x05"), Key::End);
        assert_eq!(key(b"\x02"), Key::Left);
        assert_eq!(key(b"\x06"), Key::Right);
        assert_eq!(key(b"\x7f"), Key::Backspace);
        assert_eq!(key(b"\x08"), Key::Backspace);
        assert_eq!(key(b"\t"), Key::Tab);
        assert_eq!(key(b"\x04"), Key::CtrlD);
        assert_eq!(key(b"\x03"), Key::CtrlC);
        assert_eq!(key(b"\x0b"), Key::CtrlK);
        assert_eq!(key(b"\x0c"), Key::CtrlL);
        assert_eq!(key(b"\x15"), Key::CtrlU);
        assert_eq!(key(b"\x17"), Key::WordBackspace);
        assert_eq!(key(b"\x19"), Key::CtrlY);
        assert_eq!(key(b"\x1b[1;5D"), Key::WordLeft);
        assert_eq!(key(b"\x1b[1;5C"), Key::WordRight);
        assert_eq!(key(b"\x1b[1;3D"), Key::WordLeft);
        assert_eq!(key(b"\x1b[1;3C"), Key::WordRight);
        assert_eq!(key(b"\x1bb"), Key::WordLeft);
        assert_eq!(key(b"\x1bf"), Key::WordRight);
        assert_eq!(key(b"\x1b\x7f"), Key::WordBackspace);
    }

    #[test]
    fn edits_the_buffer_with_cursor_and_word_keys() {
        let shell = new_shell();
        let mut editor = Editor::new(&shell, false);
        let mut input = Cursor::new(b"echo hi\x1b[D\x1b[Dxy\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("echo xyhi".to_string()));

        let mut input = Cursor::new(b"echo abc\x1b[1;3Dd\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("echo dabc".to_string()));

        let mut input = Cursor::new(b"bc\x01a\x05d\x7f\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("abc".to_string()));
    }

    #[test]
    fn navigates_history_and_restores_the_draft() {
        let mut shell = new_shell();
        shell.history = vec!["first".to_string(), "second".to_string()];
        let mut editor = Editor::new(&shell, true);
        let mut input = Cursor::new(b"typed\x1b[A\x1b[B\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("typed".to_string()));

        let mut input = Cursor::new(b"\x1b[A\x1b[A\x1b[B\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("second".to_string()));

        shell.history = (0..10).map(|index| format!("h{index}")).collect();
        let mut editor = Editor::new(&shell, true);
        let mut input = Cursor::new(b"\x1b[5~\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("h5".to_string()));

        let mut editor = Editor::new(&shell, true);
        let mut input = Cursor::new(b"\x1b[5~\x1b[5~\x1b[6~\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(outcome, LineOutcome::Line("h5".to_string()));
    }

    #[test]
    fn reports_interrupt_and_end_of_input() {
        let shell = new_shell();
        let mut editor = Editor::new(&shell, false);
        let mut output = Vec::new();
        let outcome = editor
            .run("$ ", &mut Cursor::new(b"abc\x03".to_vec()), &mut output, 80)
            .unwrap();
        assert_eq!(outcome, LineOutcome::Interrupted);
        let outcome = editor
            .run("$ ", &mut Cursor::new(vec![0x04]), &mut output, 80)
            .unwrap();
        assert_eq!(outcome, LineOutcome::Eof);
        let outcome = editor
            .run("$ ", &mut Cursor::new(Vec::new()), &mut output, 80)
            .unwrap();
        assert_eq!(outcome, LineOutcome::Eof);
    }

    #[test]
    fn completes_shell_names() {
        let mut shell = new_shell();
        shell
            .aliases
            .insert("sushcompletiontest".to_string(), "echo".to_string());
        let mut editor = Editor::new(&shell, false);
        let mut input = Cursor::new(b"sushcompletiontes\t\r".to_vec());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(
            outcome,
            LineOutcome::Line("sushcompletiontest ".to_string())
        );
    }

    #[test]
    fn honors_completion_ignore_case() {
        let mut shell = new_shell();
        shell
            .aliases
            .insert("SushCaseModeZZ".to_string(), "echo".to_string());
        shell.options.completion_ignore_case = false;
        let mut editor = Editor::new(&shell, false);
        let mut output = Vec::new();
        let outcome = editor
            .run(
                "$ ",
                &mut Cursor::new(b"sushcasemodezz\t\r".to_vec()),
                &mut output,
                80,
            )
            .unwrap();
        assert_eq!(outcome, LineOutcome::Line("sushcasemodezz".to_string()));

        shell.options.completion_ignore_case = true;
        let mut editor = Editor::new(&shell, false);
        let mut output = Vec::new();
        let outcome = editor
            .run(
                "$ ",
                &mut Cursor::new(b"sushcasemodezz\t\r".to_vec()),
                &mut output,
                80,
            )
            .unwrap();
        assert_eq!(outcome, LineOutcome::Line("SushCaseModeZZ ".to_string()));
    }

    #[test]
    fn completes_paths_and_escapes_spaces() {
        let unique = format!(
            "sush-lineedit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let directory = std::env::temp_dir().join(unique);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("alpha file.txt"), b"").unwrap();
        let display = directory.to_string_lossy().replace('\\', "/");
        let escaped = escape_unquoted(&display);
        let shell = new_shell();
        let mut editor = Editor::new(&shell, false);
        let mut input = Cursor::new(format!("cat {escaped}/alpha\t\r").into_bytes());
        let mut output = Vec::new();
        let outcome = editor.run("$ ", &mut input, &mut output, 80).unwrap();
        assert_eq!(
            outcome,
            LineOutcome::Line(format!("cat {escaped}/alpha\\ file.txt "))
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn measures_visible_width_of_wide_and_styled_text() {
        assert_eq!(visible_width("\x1b[31m中\x1b[0m"), 2);
        assert_eq!(visible_width("abc"), 3);
        assert_eq!(text_width(&['é', '中']), 3);
    }
}
