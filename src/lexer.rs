//! Tokenizer for the Sush command language.
//!
//! Words are kept in their raw form, including quotes and backslash escapes,
//! so that later stages can distinguish quoted from unquoted text. The lexer
//! only removes backslash-newline line continuations; all other interpretation
//! happens during expansion.

use crate::error::{Error, Result};

/// The kind of a redirection operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectOp {
    /// `< file`
    Input,
    /// `> file`
    Output,
    /// `>> file`
    Append,
    /// `&> file`
    Both,
    /// `&>> file`
    BothAppend,
    /// `<& fd`
    DupIn,
    /// `>& fd`
    DupOut,
}

/// A shell operator or redirection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operator {
    /// `|`
    Pipe,
    /// `&&`
    AndIf,
    /// `||`
    OrIf,
    /// `;`
    Semi,
    /// `;;`
    DoubleSemi,
    /// `&`
    Amp,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// A redirection, optionally preceded by a file-descriptor number.
    Redirect {
        /// The explicit descriptor number from syntax such as `2>`.
        fd: Option<u32>,
        /// The kind of redirection.
        op: RedirectOp,
    },
}

/// A token kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// A raw word (quotes and escapes are still present).
    Word(String),
    /// A control or redirection operator.
    Operator(Operator),
    /// A line ending; CRLF, LF, and bare CR are all accepted.
    Newline,
}

/// A token together with its byte range in the source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// What the token represents.
    pub kind: TokenKind,
    /// Byte offset of the first byte in the source.
    pub start: usize,
    /// Byte offset just past the last byte in the source.
    pub end: usize,
}

impl Token {
    /// Return the raw word, if this is a word token.
    pub fn word(&self) -> Option<&str> {
        match &self.kind {
            TokenKind::Word(word) => Some(word),
            _ => None,
        }
    }

    /// Return the operator, if this is an operator token.
    pub fn operator(&self) -> Option<&Operator> {
        match &self.kind {
            TokenKind::Operator(op) => Some(op),
            _ => None,
        }
    }

    /// Return true when this token is the newline token.
    pub fn is_newline(&self) -> bool {
        matches!(self.kind, TokenKind::Newline)
    }
}

/// Tokenize a complete source string.
pub fn lex(input: &str) -> Result<Vec<Token>> {
    Lexer::new(input).run()
}

struct Lexer<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    tokens: Vec<Token>,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            tokens: Vec::new(),
        }
    }

    fn run(mut self) -> Result<Vec<Token>> {
        while self.pos < self.bytes.len() {
            self.skip_inline_space();
            if self.pos >= self.bytes.len() {
                break;
            }
            let start = self.pos;
            match self.bytes[self.pos] {
                b'\n' => {
                    self.pos += 1;
                    self.push(TokenKind::Newline, start);
                }
                b'\r' => {
                    self.pos += 1;
                    if self.peek(0) == Some(b'\n') {
                        self.pos += 1;
                    }
                    self.push(TokenKind::Newline, start);
                }
                b'#' => {
                    while self.pos < self.bytes.len()
                        && self.bytes[self.pos] != b'\n'
                        && self.bytes[self.pos] != b'\r'
                    {
                        self.pos += 1;
                    }
                }
                b'0'..=b'9' => {
                    let mut end = self.pos;
                    while end < self.bytes.len() && self.bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                    if matches!(self.bytes.get(end), Some(b'<') | Some(b'>')) {
                        let digits = &self.input[self.pos..end];
                        let fd = digits.parse::<u32>().map_err(|_| {
                            Error::syntax(format!(
                                "line {}: file descriptor number is too large",
                                self.line_at(self.pos)
                            ))
                        })?;
                        self.pos = end;
                        let op = self.redirect(Some(fd))?;
                        self.push(TokenKind::Operator(op), start);
                    } else {
                        let word = self.word()?;
                        self.push(TokenKind::Word(word), start);
                    }
                }
                b'|' | b'&' | b';' | b'(' | b')' | b'<' | b'>' => {
                    let op = self.operator()?;
                    self.push(TokenKind::Operator(op), start);
                }
                _ => {
                    let word = self.word()?;
                    self.push(TokenKind::Word(word), start);
                }
            }
        }
        Ok(self.tokens)
    }

    fn skip_inline_space(&mut self) {
        while let Some(byte) = self.bytes.get(self.pos) {
            if matches!(byte, b' ' | b'\t' | 0x0b | 0x0c) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn line_at(&self, offset: usize) -> usize {
        self.bytes[..offset.min(self.bytes.len())]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count()
            + 1
    }

    fn push(&mut self, kind: TokenKind, start: usize) {
        self.tokens.push(Token {
            kind,
            start,
            end: self.pos,
        });
    }

    fn operator(&mut self) -> Result<Operator> {
        let byte = self.bytes[self.pos];
        let op = match byte {
            b'&' => {
                if self.peek(1) == Some(b'&') {
                    self.pos += 2;
                    Operator::AndIf
                } else if self.peek(1) == Some(b'>') {
                    if self.peek(2) == Some(b'>') {
                        self.pos += 3;
                        Operator::Redirect {
                            fd: None,
                            op: RedirectOp::BothAppend,
                        }
                    } else {
                        self.pos += 2;
                        Operator::Redirect {
                            fd: None,
                            op: RedirectOp::Both,
                        }
                    }
                } else {
                    self.pos += 1;
                    Operator::Amp
                }
            }
            b'|' => {
                if self.peek(1) == Some(b'|') {
                    self.pos += 2;
                    Operator::OrIf
                } else if self.peek(1) == Some(b'&') {
                    return Err(Error::syntax(format!(
                        "line {}: the |& operator is not supported; use `2>&1 |` instead",
                        self.line_at(self.pos)
                    )));
                } else {
                    self.pos += 1;
                    Operator::Pipe
                }
            }
            b';' => {
                if self.peek(1) == Some(b';') {
                    self.pos += 2;
                    Operator::DoubleSemi
                } else {
                    self.pos += 1;
                    Operator::Semi
                }
            }
            b'(' => {
                self.pos += 1;
                Operator::LParen
            }
            b')' => {
                self.pos += 1;
                Operator::RParen
            }
            b'<' | b'>' => self.redirect(None)?,
            other => {
                return Err(Error::syntax(format!(
                    "line {}: unexpected character `{}`",
                    self.line_at(self.pos),
                    other as char
                )));
            }
        };
        Ok(op)
    }

    fn redirect(&mut self, fd: Option<u32>) -> Result<Operator> {
        let byte = self.bytes[self.pos];
        let op = match byte {
            b'<' => {
                if self.peek(1) == Some(b'<') {
                    return Err(Error::syntax(format!(
                        "line {}: here-documents are not supported",
                        self.line_at(self.pos)
                    )));
                }
                if self.peek(1) == Some(b'>') {
                    return Err(Error::syntax(format!(
                        "line {}: read-write redirections are not supported",
                        self.line_at(self.pos)
                    )));
                }
                if self.peek(1) == Some(b'&') {
                    self.pos += 2;
                    RedirectOp::DupIn
                } else {
                    self.pos += 1;
                    RedirectOp::Input
                }
            }
            b'>' => {
                if self.peek(1) == Some(b'>') {
                    self.pos += 2;
                    RedirectOp::Append
                } else if self.peek(1) == Some(b'&') {
                    self.pos += 2;
                    RedirectOp::DupOut
                } else if self.peek(1) == Some(b'|') {
                    return Err(Error::syntax(format!(
                        "line {}: redirection to a pipe is not supported",
                        self.line_at(self.pos)
                    )));
                } else {
                    self.pos += 1;
                    RedirectOp::Output
                }
            }
            _ => unreachable!("redirect() called at a non-redirection byte"),
        };
        Ok(Operator::Redirect { fd, op })
    }

    fn word(&mut self) -> Result<String> {
        let mut raw = Vec::new();
        while let Some(&byte) = self.bytes.get(self.pos) {
            if is_inline_space(byte) || byte == b'\n' || byte == b'\r' || is_operator_start(byte) {
                break;
            }
            match byte {
                b'\'' => self.single_quoted(&mut raw)?,
                b'"' => self.double_quoted(&mut raw)?,
                b'\\' => self.backslash(&mut raw)?,
                b'$' if self.peek(1) == Some(b'\'') => self.ansi_c_quoted(&mut raw)?,
                b'$' if self.peek(1) == Some(b'(') => self.dollar_paren(&mut raw)?,
                b'$' if self.peek(1) == Some(b'{') => self.dollar_brace(&mut raw)?,
                b'`' => self.backtick(&mut raw)?,
                _ => {
                    raw.push(byte);
                    self.pos += 1;
                }
            }
        }
        String::from_utf8(raw).map_err(|_| Error::syntax("input is not valid UTF-8"))
    }

    fn single_quoted(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        raw.push(b'\'');
        self.pos += 1;
        while let Some(&byte) = self.bytes.get(self.pos) {
            raw.push(byte);
            self.pos += 1;
            if byte == b'\'' {
                return Ok(());
            }
        }
        Err(Error::Incomplete(format!(
            "unterminated single quote starting on line {}",
            self.line_at(start)
        )))
    }

    fn double_quoted(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        raw.push(b'"');
        self.pos += 1;
        while let Some(&byte) = self.bytes.get(self.pos) {
            match byte {
                b'"' => {
                    raw.push(b'"');
                    self.pos += 1;
                    return Ok(());
                }
                b'\\' => {
                    raw.push(b'\\');
                    self.pos += 1;
                    if let Some(&next) = self.bytes.get(self.pos) {
                        raw.push(next);
                        self.pos += 1;
                    } else {
                        return Err(Error::Incomplete(format!(
                            "unterminated double quote starting on line {}",
                            self.line_at(start)
                        )));
                    }
                }
                b'`' => self.backtick(raw)?,
                b'$' if self.peek(1) == Some(b'(') => self.dollar_paren(raw)?,
                b'$' if self.peek(1) == Some(b'{') => self.dollar_brace(raw)?,
                _ => {
                    raw.push(byte);
                    self.pos += 1;
                }
            }
        }
        Err(Error::Incomplete(format!(
            "unterminated double quote starting on line {}",
            self.line_at(start)
        )))
    }

    fn ansi_c_quoted(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        raw.extend_from_slice(b"$'");
        self.pos += 2;
        while let Some(&byte) = self.bytes.get(self.pos) {
            raw.push(byte);
            self.pos += 1;
            if byte == b'\\' {
                if let Some(&next) = self.bytes.get(self.pos) {
                    raw.push(next);
                    self.pos += 1;
                } else {
                    return Err(Error::Incomplete(format!(
                        "unterminated $'...' quote starting on line {}",
                        self.line_at(start)
                    )));
                }
            } else if byte == b'\'' {
                return Ok(());
            }
        }
        Err(Error::Incomplete(format!(
            "unterminated $'...' quote starting on line {}",
            self.line_at(start)
        )))
    }

    fn dollar_paren(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        if self.bytes.get(start + 2) == Some(&b'(') {
            // `$((...))` is arithmetic expansion. Parentheses are balanced
            // with the regular scanner because the contents are not shell
            // commands.
            let mut scratch = Vec::new();
            self.scan_balanced_dollar_paren(&mut scratch)?;
            let end = self.pos;
            raw.extend_from_slice(&self.bytes[start..end]);
            return Ok(());
        }

        // For command substitution, try each unquoted `)` candidate and keep
        // the first one whose preceding text is a complete command list.
        // This lets constructs such as `case` patterns, where `)` is part of
        // the syntax, appear inside `$(...)` without confusing the scanner.
        let content_start = start + 2;
        let input = self.input;
        if content_start > input.len() {
            return Err(Error::Incomplete(format!(
                "unterminated command substitution starting on line {}",
                self.line_at(start)
            )));
        }
        let mut search = content_start;
        while let Some(relative) = input[search..].find(')') {
            let candidate = search + relative;
            let fragment = &input[content_start..=candidate];
            let closes = match lex(fragment) {
                Ok(tokens) => tokens
                    .last()
                    .map(|token| {
                        token.end == fragment.len()
                            && matches!(token.kind, TokenKind::Operator(Operator::RParen))
                    })
                    .unwrap_or(false),
                Err(_) => false,
            };
            if closes {
                let content = &input[content_start..candidate];
                if crate::parser::parse(content).is_ok() {
                    let end = candidate + 1;
                    raw.extend_from_slice(&self.bytes[start..end]);
                    self.pos = end;
                    return Ok(());
                }
            }
            search = candidate + 1;
        }
        Err(Error::Incomplete(format!(
            "unterminated command substitution starting on line {}",
            self.line_at(start)
        )))
    }

    fn scan_balanced_dollar_paren(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        raw.extend_from_slice(b"$(");
        self.pos += 2;
        let mut depth = 1usize;
        while let Some(&byte) = self.bytes.get(self.pos) {
            match byte {
                b'\'' => self.single_quoted(raw)?,
                b'"' => self.double_quoted(raw)?,
                b'\\' => {
                    raw.push(byte);
                    self.pos += 1;
                    if let Some(&next) = self.bytes.get(self.pos) {
                        raw.push(next);
                        self.pos += 1;
                    } else {
                        return Err(Error::Incomplete(format!(
                            "unterminated command substitution starting on line {}",
                            self.line_at(start)
                        )));
                    }
                }
                b'`' => self.backtick(raw)?,
                b'$' if self.peek(1) == Some(b'\'') => self.ansi_c_quoted(raw)?,
                b'$' if self.peek(1) == Some(b'(') => self.dollar_paren(raw)?,
                b'$' if self.peek(1) == Some(b'{') => self.dollar_brace(raw)?,
                b'#' if self.at_comment_start() => {
                    while let Some(&comment_byte) = self.bytes.get(self.pos) {
                        if comment_byte == b'\n' || comment_byte == b'\r' {
                            break;
                        }
                        raw.push(comment_byte);
                        self.pos += 1;
                    }
                }
                b'(' => {
                    depth += 1;
                    raw.push(byte);
                    self.pos += 1;
                }
                b')' => {
                    depth -= 1;
                    raw.push(byte);
                    self.pos += 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {
                    raw.push(byte);
                    self.pos += 1;
                }
            }
        }
        Err(Error::Incomplete(format!(
            "unterminated command substitution starting on line {}",
            self.line_at(start)
        )))
    }

    fn dollar_brace(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        raw.extend_from_slice(b"${");
        self.pos += 2;
        let mut depth = 1usize;
        while let Some(&byte) = self.bytes.get(self.pos) {
            match byte {
                b'\'' => self.single_quoted(raw)?,
                b'"' => self.double_quoted(raw)?,
                b'\\' => {
                    raw.push(byte);
                    self.pos += 1;
                    if let Some(&next) = self.bytes.get(self.pos) {
                        raw.push(next);
                        self.pos += 1;
                    } else {
                        return Err(Error::Incomplete(format!(
                            "unterminated parameter expansion starting on line {}",
                            self.line_at(start)
                        )));
                    }
                }
                b'`' => self.backtick(raw)?,
                b'$' if self.peek(1) == Some(b'\'') => self.ansi_c_quoted(raw)?,
                b'$' if self.peek(1) == Some(b'(') => self.dollar_paren(raw)?,
                b'$' if self.peek(1) == Some(b'{') => self.dollar_brace(raw)?,
                b'}' => {
                    depth -= 1;
                    raw.push(byte);
                    self.pos += 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {
                    raw.push(byte);
                    self.pos += 1;
                }
            }
        }
        Err(Error::Incomplete(format!(
            "unterminated parameter expansion starting on line {}",
            self.line_at(start)
        )))
    }

    fn backtick(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        raw.push(b'`');
        self.pos += 1;
        while let Some(&byte) = self.bytes.get(self.pos) {
            raw.push(byte);
            self.pos += 1;
            if byte == b'\\' {
                if let Some(&next) = self.bytes.get(self.pos) {
                    raw.push(next);
                    self.pos += 1;
                } else {
                    return Err(Error::Incomplete(format!(
                        "unterminated backtick substitution starting on line {}",
                        self.line_at(start)
                    )));
                }
            } else if byte == b'`' {
                return Ok(());
            }
        }
        Err(Error::Incomplete(format!(
            "unterminated backtick substitution starting on line {}",
            self.line_at(start)
        )))
    }

    fn at_comment_start(&self) -> bool {
        if self.pos == 0 {
            return true;
        }
        matches!(
            self.bytes[self.pos - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b';' | b'|' | b'&' | b'(' | b')'
        )
    }

    fn backslash(&mut self, raw: &mut Vec<u8>) -> Result<()> {
        let start = self.pos;
        self.pos += 1;
        match self.bytes.get(self.pos) {
            None => Err(Error::Incomplete(format!(
                "line continuation at end of line {}",
                self.line_at(start)
            ))),
            Some(b'\n') => {
                self.pos += 1;
                Ok(())
            }
            Some(b'\r') => {
                self.pos += 1;
                if self.bytes.get(self.pos) == Some(&b'\n') {
                    self.pos += 1;
                }
                Ok(())
            }
            Some(&next) => {
                raw.push(b'\\');
                raw.push(next);
                self.pos += 1;
                Ok(())
            }
        }
    }
}

fn is_inline_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | 0x0b | 0x0c)
}

fn is_operator_start(byte: u8) -> bool {
    matches!(byte, b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &str) -> Vec<TokenKind> {
        lex(input)
            .unwrap()
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    fn words(input: &str) -> Vec<String> {
        lex(input)
            .unwrap()
            .into_iter()
            .filter_map(|token| token.word().map(str::to_owned))
            .collect()
    }

    #[test]
    fn lexes_words_and_spaces() {
        assert_eq!(
            kinds("echo   hello"),
            vec![
                TokenKind::Word("echo".into()),
                TokenKind::Word("hello".into())
            ]
        );
    }

    #[test]
    fn lexes_operator_sequences() {
        let tokens = kinds("a && b || c; d | e &");
        assert_eq!(
            tokens,
            vec![
                TokenKind::Word("a".into()),
                TokenKind::Operator(Operator::AndIf),
                TokenKind::Word("b".into()),
                TokenKind::Operator(Operator::OrIf),
                TokenKind::Word("c".into()),
                TokenKind::Operator(Operator::Semi),
                TokenKind::Word("d".into()),
                TokenKind::Operator(Operator::Pipe),
                TokenKind::Word("e".into()),
                TokenKind::Operator(Operator::Amp),
            ]
        );
    }

    #[test]
    fn keeps_quotes_and_escapes_in_raw_words() {
        assert_eq!(
            words("echo \"a b\" 'c d' e\\ f"),
            vec!["echo", "\"a b\"", "'c d'", "e\\ f"]
        );
    }

    #[test]
    fn treats_hash_as_comment_only_at_token_start() {
        assert_eq!(words("echo a#b # trailing"), vec!["echo", "a#b"]);
        assert_eq!(words("# only a comment\nls"), vec!["ls"]);
    }

    #[test]
    fn normalizes_line_continuations() {
        assert_eq!(words("ec\\\nho hi"), vec!["echo", "hi"]);
        assert_eq!(words("echo \"a\\\nb\""), vec!["echo", "\"a\\\nb\""]);
    }

    #[test]
    fn handles_crlf_and_bare_cr_newlines() {
        let tokens = kinds("a\r\nb\rc");
        assert_eq!(
            tokens,
            vec![
                TokenKind::Word("a".into()),
                TokenKind::Newline,
                TokenKind::Word("b".into()),
                TokenKind::Newline,
                TokenKind::Word("c".into()),
            ]
        );
        let tokens = lex("a\r\nb").unwrap();
        assert_eq!(tokens[1].start, 1);
        assert_eq!(tokens[1].end, 3);
    }

    #[test]
    fn recognizes_file_descriptor_redirections() {
        assert_eq!(
            kinds("cmd 2>err 1>>out <in >&2 2>&1"),
            vec![
                TokenKind::Word("cmd".into()),
                TokenKind::Operator(Operator::Redirect {
                    fd: Some(2),
                    op: RedirectOp::Output
                }),
                TokenKind::Word("err".into()),
                TokenKind::Operator(Operator::Redirect {
                    fd: Some(1),
                    op: RedirectOp::Append
                }),
                TokenKind::Word("out".into()),
                TokenKind::Operator(Operator::Redirect {
                    fd: None,
                    op: RedirectOp::Input
                }),
                TokenKind::Word("in".into()),
                TokenKind::Operator(Operator::Redirect {
                    fd: None,
                    op: RedirectOp::DupOut
                }),
                TokenKind::Word("2".into()),
                TokenKind::Operator(Operator::Redirect {
                    fd: Some(2),
                    op: RedirectOp::DupOut
                }),
                TokenKind::Word("1".into()),
            ]
        );
    }

    #[test]
    fn requires_adjacent_descriptor_digits() {
        assert_eq!(
            kinds("echo 2 > out"),
            vec![
                TokenKind::Word("echo".into()),
                TokenKind::Word("2".into()),
                TokenKind::Operator(Operator::Redirect {
                    fd: None,
                    op: RedirectOp::Output
                }),
                TokenKind::Word("out".into()),
            ]
        );
    }

    #[test]
    fn recognizes_both_streams_redirection() {
        let tokens = kinds("cmd &>log &>>tail");
        assert_eq!(
            tokens[1],
            TokenKind::Operator(Operator::Redirect {
                fd: None,
                op: RedirectOp::Both
            })
        );
        assert_eq!(
            tokens[3],
            TokenKind::Operator(Operator::Redirect {
                fd: None,
                op: RedirectOp::BothAppend
            })
        );
    }

    #[test]
    fn supports_ansi_c_quotes_lexically() {
        assert_eq!(words("echo $'a b\\nc'"), vec!["echo", "$'a b\\nc'"]);
    }

    #[test]
    fn keeps_command_substitution_inside_one_word() {
        assert_eq!(
            words("echo $(printf '%s\\n' \"a b\") done"),
            vec!["echo", "$(printf '%s\\n' \"a b\")", "done"]
        );
        assert_eq!(
            words("echo \"$(echo \"hi\")\""),
            vec!["echo", "\"$(echo \"hi\")\""]
        );
        assert_eq!(
            words("echo $(echo $(date))"),
            vec!["echo", "$(echo $(date))"]
        );
    }

    #[test]
    fn keeps_case_patterns_inside_command_substitution() {
        assert_eq!(
            words("echo $(case x in a) echo yes;; esac) done"),
            vec!["echo", "$(case x in a) echo yes;; esac)", "done"]
        );
        assert_eq!(
            words("echo \"$(case x in a) echo yes;; esac)\""),
            vec!["echo", "\"$(case x in a) echo yes;; esac)\""]
        );
    }

    #[test]
    fn keeps_parameter_expansion_inside_one_word() {
        assert_eq!(
            words("echo ${name:-a b} ${other:-${nested}}"),
            vec!["echo", "${name:-a b}", "${other:-${nested}}"]
        );
        assert_eq!(
            words("echo \"${name:-a b}\""),
            vec!["echo", "\"${name:-a b}\""]
        );
    }

    #[test]
    fn handles_arithmetic_and_backtick_words() {
        assert_eq!(
            words("echo $((1 + (2 * 3)))"),
            vec!["echo", "$((1 + (2 * 3)))"]
        );
        assert_eq!(
            words("echo `printf '%s' \"a b\"` done"),
            vec!["echo", "`printf '%s' \"a b\"`", "done"]
        );
        assert_eq!(words("echo \"`date`\""), vec!["echo", "\"`date`\""]);
    }

    #[test]
    fn ignores_parentheses_in_substitution_comments() {
        assert_eq!(
            words("echo $(echo hi # )\n)"),
            vec!["echo", "$(echo hi # )\n)"]
        );
    }

    #[test]
    fn reports_incomplete_quotes() {
        assert!(matches!(lex("echo 'abc"), Err(Error::Incomplete(_))));
        assert!(matches!(lex("echo \"abc"), Err(Error::Incomplete(_))));
        assert!(matches!(lex("echo \\"), Err(Error::Incomplete(_))));
        assert!(matches!(lex("echo $'abc"), Err(Error::Incomplete(_))));
        assert!(matches!(lex("echo $(echo hi"), Err(Error::Incomplete(_))));
        assert!(matches!(lex("echo ${name"), Err(Error::Incomplete(_))));
        assert!(matches!(lex("echo `date"), Err(Error::Incomplete(_))));
    }

    #[test]
    fn rejects_unsupported_here_documents() {
        assert!(matches!(lex("cat <<EOF"), Err(Error::Syntax(_))));
    }

    #[test]
    fn spans_cover_the_source() {
        let tokens = lex("echo  hi").unwrap();
        assert_eq!((tokens[0].start, tokens[0].end), (0, 4));
        assert_eq!((tokens[1].start, tokens[1].end), (6, 8));
    }
}
