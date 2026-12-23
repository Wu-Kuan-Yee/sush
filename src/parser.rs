//! Recursive-descent parser for the Sush command language.

use crate::ast::{
    AndOr, AndOrOp, Assignment, CaseArm, Command, CommandKind, IfClause, ListItem, Pipeline,
    Redirect, Script, SimpleCommand, Word,
};
use crate::error::{Error, Result};
use crate::lexer::{lex, Operator, RedirectOp, Token, TokenKind};

/// Parse a complete source string into a script.
pub fn parse(input: &str) -> Result<Script> {
    let tokens = lex(input)?;
    let mut parser = Parser::new(input, tokens);
    parser.parse_program()
}

/// Parse a complete source string, reporting unterminated constructs as
/// syntax errors instead of requests for continuation input.
pub fn parse_complete(input: &str) -> Result<Script> {
    parse(input).map_err(|error| match error {
        Error::Incomplete(message) => Error::syntax(format!("unexpected end of input: {message}")),
        other => other,
    })
}

/// Parse source that must contain exactly one plain command.
///
/// This is used when restoring function bodies from the state passed to an
/// internal child shell.
pub fn parse_single_command(input: &str) -> Result<Command> {
    let script = parse(input)?;
    if script.items.len() != 1 {
        return Err(Error::syntax("expected exactly one command"));
    }
    let item = &script.items[0];
    if item.background
        || !item.chain.rest.is_empty()
        || item.chain.first.negated
        || item.chain.first.stages.len() != 1
    {
        return Err(Error::syntax("expected exactly one plain command"));
    }
    Ok(item.chain.first.stages[0].clone())
}

struct Parser<'a> {
    input: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    last_end: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str, tokens: Vec<Token>) -> Self {
        Self {
            input,
            tokens,
            pos: 0,
            last_end: 0,
        }
    }

    fn parse_program(&mut self) -> Result<Script> {
        let mut script = self.parse_list(&[], false, false)?;
        self.skip_newlines();
        if !self.at_end() {
            return Err(self.unexpected("end of input"));
        }
        script.source = self.input.to_string();
        Ok(script)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn bump(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned()?;
        self.pos += 1;
        self.last_end = token.end;
        Some(token)
    }

    fn skip_newlines(&mut self) {
        while self.peek(0).map(Token::is_newline).unwrap_or(false) {
            self.bump();
        }
    }

    fn at_literal(&self, word: &str) -> bool {
        self.peek(0).and_then(Token::word) == Some(word)
    }

    fn at_operator(&self, wanted: &Operator) -> bool {
        self.peek(0).and_then(Token::operator) == Some(wanted)
    }

    fn at_redirect(&self) -> bool {
        matches!(
            self.peek(0).and_then(Token::operator),
            Some(Operator::Redirect { .. })
        )
    }

    fn line_at(&self, offset: usize) -> usize {
        self.input[..offset.min(self.input.len())]
            .bytes()
            .filter(|&byte| byte == b'\n')
            .count()
            + 1
    }

    fn current_line(&self) -> usize {
        let offset = self
            .peek(0)
            .map(|token| token.start)
            .unwrap_or(self.input.len());
        self.line_at(offset)
    }

    fn syntax(&self, message: impl Into<String>) -> Error {
        Error::syntax(format!("line {}: {}", self.current_line(), message.into()))
    }

    fn unexpected(&self, expected: &str) -> Error {
        match self.peek(0) {
            Some(token) => self.syntax(format!(
                "unexpected {}; expected {expected}",
                describe_token(token)
            )),
            None => Error::Incomplete(format!("expected {expected}")),
        }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        if start <= end && end <= self.input.len() {
            self.input[start..end].to_string()
        } else {
            String::new()
        }
    }

    fn expect_literal(&mut self, word: &str) -> Result<()> {
        self.skip_newlines();
        if self.at_end() {
            return Err(Error::Incomplete(format!("expected `{word}`")));
        }
        if self.at_literal(word) {
            self.bump();
            Ok(())
        } else {
            Err(self.unexpected(&format!("`{word}`")))
        }
    }

    fn expect_operator(&mut self, operator: &Operator) -> Result<()> {
        if self.at_end() {
            return Err(Error::Incomplete(format!(
                "expected {}",
                describe_operator(operator)
            )));
        }
        if self.at_operator(operator) {
            self.bump();
            Ok(())
        } else {
            Err(self.unexpected(describe_operator(operator)))
        }
    }

    fn at_list_end(&self, stop_words: &[&str], stop_rparen: bool, stop_dsemi: bool) -> bool {
        if self.at_end() {
            return true;
        }
        if let Some(word) = self.peek(0).and_then(Token::word) {
            if stop_words.contains(&word) {
                return true;
            }
        }
        if stop_rparen && self.at_operator(&Operator::RParen) {
            return true;
        }
        if stop_dsemi && self.at_operator(&Operator::DoubleSemi) {
            return true;
        }
        false
    }

    fn parse_list(
        &mut self,
        stop_words: &[&str],
        stop_rparen: bool,
        stop_dsemi: bool,
    ) -> Result<Script> {
        let inner_start = self
            .peek(0)
            .map(|token| token.start)
            .unwrap_or(self.input.len());
        let mut items = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_list_end(stop_words, stop_rparen, stop_dsemi) {
                break;
            }
            let start = self
                .peek(0)
                .map(|token| token.start)
                .unwrap_or(self.input.len());
            let chain = self.parse_and_or()?;
            let end = self.last_end;
            let mut background = false;
            let mut separated = false;
            if self.at_operator(&Operator::Semi) {
                self.bump();
                separated = true;
            } else if self.at_operator(&Operator::Amp) {
                self.bump();
                background = true;
                separated = true;
            } else if self.peek(0).map(Token::is_newline).unwrap_or(false) {
                self.skip_newlines();
                separated = true;
            } else if self.at_end() || self.at_list_end(stop_words, stop_rparen, stop_dsemi) {
                // A separator is optional immediately before a terminator.
            } else {
                return Err(self.unexpected("a command separator"));
            }
            let source = self.slice(start, end);
            items.push(ListItem {
                chain,
                background,
                source,
            });
            if !separated
                && !background
                && (self.at_end() || self.at_list_end(stop_words, stop_rparen, stop_dsemi))
            {
                break;
            }
        }
        let inner_end = if items.is_empty() {
            inner_start
        } else {
            self.last_end
        };
        let source = self.slice(inner_start, inner_end.max(inner_start));
        Ok(Script { items, source })
    }

    fn parse_and_or(&mut self) -> Result<AndOr> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();
        loop {
            let op = match self.peek(0).and_then(Token::operator) {
                Some(Operator::AndIf) => AndOrOp::And,
                Some(Operator::OrIf) => AndOrOp::Or,
                _ => break,
            };
            self.bump();
            self.skip_newlines();
            let pipeline = self.parse_pipeline()?;
            rest.push((op, pipeline));
        }
        Ok(AndOr { first, rest })
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline> {
        let mut negated = false;
        while self.at_literal("!") {
            self.bump();
            self.skip_newlines();
            negated = !negated;
        }
        let first = self.parse_command()?;
        let mut stages = vec![first];
        while self.at_operator(&Operator::Pipe) {
            self.bump();
            self.skip_newlines();
            stages.push(self.parse_command()?);
        }
        Ok(Pipeline { negated, stages })
    }
}

impl<'a> Parser<'a> {
    fn parse_command(&mut self) -> Result<Command> {
        let start = match self.peek(0) {
            Some(token) => token.start,
            None => return Err(Error::Incomplete("expected a command".into())),
        };
        if self.is_function_definition() {
            return self.parse_function_definition(start);
        }
        if self.at_operator(&Operator::LParen) {
            return self.parse_subshell(start);
        }
        let keyword = self.peek(0).and_then(Token::word).map(str::to_owned);
        match keyword.as_deref() {
            Some("if") => self.parse_if(start),
            Some("while") => self.parse_while(start, false),
            Some("until") => self.parse_while(start, true),
            Some("for") => self.parse_for(start),
            Some("case") => self.parse_case(start),
            Some("{") => self.parse_group(start),
            Some("function") => self.parse_function_keyword(start),
            _ => self.parse_simple_command(start),
        }
    }

    fn is_function_definition(&self) -> bool {
        let name = match self.peek(0).and_then(Token::word) {
            Some(name) => name,
            None => return false,
        };
        if !is_valid_name(name) || is_reserved_word(name) {
            return false;
        }
        matches!(
            self.peek(1).and_then(Token::operator),
            Some(Operator::LParen)
        ) && matches!(
            self.peek(2).and_then(Token::operator),
            Some(Operator::RParen)
        )
    }

    fn parse_function_definition(&mut self, start: usize) -> Result<Command> {
        let name = match self.bump() {
            Some(token) => token.word().unwrap_or_default().to_string(),
            None => return Err(Error::Incomplete("expected a function name".into())),
        };
        self.expect_operator(&Operator::LParen)?;
        self.expect_operator(&Operator::RParen)?;
        self.skip_newlines();
        if self.at_end() {
            return Err(Error::Incomplete("expected a function body".into()));
        }
        let body = self.parse_command()?;
        if !body.is_compound() {
            return Err(self.syntax("a function body must be a compound command"));
        }
        let source = self.slice(start, self.last_end);
        Ok(Command {
            kind: CommandKind::FunctionDef {
                name,
                body: Box::new(body),
            },
            redirects: Vec::new(),
            source,
        })
    }

    fn parse_function_keyword(&mut self, start: usize) -> Result<Command> {
        self.bump();
        self.skip_newlines();
        let name = match self.peek(0).cloned() {
            None => return Err(Error::Incomplete("expected a function name".into())),
            Some(token) => match token.kind {
                TokenKind::Word(word) if is_valid_name(&word) && !is_reserved_word(&word) => {
                    self.bump();
                    word
                }
                _ => return Err(self.syntax("expected a valid function name")),
            },
        };
        if self.at_operator(&Operator::LParen) {
            self.expect_operator(&Operator::LParen)?;
            self.expect_operator(&Operator::RParen)?;
        }
        self.skip_newlines();
        if self.at_end() {
            return Err(Error::Incomplete("expected a function body".into()));
        }
        let body = self.parse_command()?;
        if !body.is_compound() {
            return Err(self.syntax("a function body must be a compound command"));
        }
        let source = self.slice(start, self.last_end);
        Ok(Command {
            kind: CommandKind::FunctionDef {
                name,
                body: Box::new(body),
            },
            redirects: Vec::new(),
            source,
        })
    }

    fn parse_simple_command(&mut self, start: usize) -> Result<Command> {
        let mut simple = SimpleCommand::default();
        let mut redirects = Vec::new();
        let mut seen_word = false;
        loop {
            let token = match self.peek(0).cloned() {
                Some(token) => token,
                None => break,
            };
            match token.kind {
                TokenKind::Word(raw) => {
                    if !seen_word {
                        if let Some((name, value)) = split_assignment(&raw) {
                            self.bump();
                            simple.assignments.push(Assignment {
                                name: name.to_string(),
                                value: Word::new(value),
                            });
                            continue;
                        }
                        if is_terminator_word(&raw) {
                            return Err(self.syntax(format!("unexpected reserved word `{raw}`")));
                        }
                    }
                    self.bump();
                    if !seen_word {
                        seen_word = true;
                        simple.alias_site = Some((token.start - start)..(token.end - start));
                    }
                    simple.words.push(Word::new(raw));
                }
                TokenKind::Operator(Operator::Redirect { .. }) => {
                    self.parse_redirect(&mut redirects)?;
                }
                _ => break,
            }
        }
        if simple.words.is_empty() && simple.assignments.is_empty() && redirects.is_empty() {
            return Err(self.unexpected("a command"));
        }
        let source = self.slice(start, self.last_end);
        Ok(Command {
            kind: CommandKind::Simple(simple),
            redirects,
            source,
        })
    }

    fn parse_redirect(&mut self, redirects: &mut Vec<Redirect>) -> Result<()> {
        let token = match self.bump() {
            Some(token) => token,
            None => return Err(Error::Incomplete("expected a redirection".into())),
        };
        let (given_fd, kind) = match token.kind {
            TokenKind::Operator(Operator::Redirect { fd, op }) => (fd, op),
            _ => return Err(self.syntax("expected a redirection operator")),
        };
        let target = match self.peek(0).cloned() {
            None => {
                return Err(Error::Incomplete(format!(
                    "line {}: expected a redirection target",
                    self.line_at(token.start)
                )))
            }
            Some(target) => match target.kind {
                TokenKind::Word(raw) => {
                    self.bump();
                    raw
                }
                _ => return Err(self.syntax("expected a redirection target")),
            },
        };
        let default_fd = match kind {
            RedirectOp::Input | RedirectOp::DupIn => 0,
            RedirectOp::Output
            | RedirectOp::Append
            | RedirectOp::Both
            | RedirectOp::BothAppend
            | RedirectOp::DupOut => 1,
        };
        redirects.push(Redirect {
            fd: given_fd.unwrap_or(default_fd),
            kind,
            target: Word::new(target),
        });
        Ok(())
    }

    fn parse_trailing_redirects(&mut self) -> Result<Vec<Redirect>> {
        let mut redirects = Vec::new();
        while self.at_redirect() {
            self.parse_redirect(&mut redirects)?;
        }
        Ok(redirects)
    }

    fn finish(&self, start: usize, kind: CommandKind, redirects: Vec<Redirect>) -> Command {
        Command {
            kind,
            redirects,
            source: self.slice(start, self.last_end),
        }
    }

    fn parse_if(&mut self, start: usize) -> Result<Command> {
        self.bump();
        let mut branches = Vec::new();
        loop {
            let condition = self.parse_list(&["then"], false, false)?;
            if condition.items.is_empty() {
                if self.at_end() {
                    return Err(Error::Incomplete("expected a condition after `if`".into()));
                }
                return Err(self.syntax("empty condition in `if`"));
            }
            self.expect_literal("then")?;
            let body = self.parse_list(&["elif", "else", "fi"], false, false)?;
            branches.push((condition, body));
            if self.at_literal("elif") {
                self.bump();
                continue;
            }
            break;
        }
        let else_branch = if self.at_literal("else") {
            self.bump();
            Some(self.parse_list(&["fi"], false, false)?)
        } else {
            None
        };
        self.expect_literal("fi")?;
        let redirects = self.parse_trailing_redirects()?;
        Ok(self.finish(
            start,
            CommandKind::If(IfClause {
                branches,
                else_branch,
            }),
            redirects,
        ))
    }

    fn parse_while(&mut self, start: usize, until: bool) -> Result<Command> {
        self.bump();
        let condition = self.parse_list(&["do"], false, false)?;
        if condition.items.is_empty() {
            if self.at_end() {
                return Err(Error::Incomplete(
                    "expected a condition after `while` or `until`".into(),
                ));
            }
            return Err(self.syntax("empty condition in `while` or `until`"));
        }
        self.expect_literal("do")?;
        let body = self.parse_list(&["done"], false, false)?;
        self.expect_literal("done")?;
        let redirects = self.parse_trailing_redirects()?;
        Ok(self.finish(
            start,
            CommandKind::While {
                condition,
                body,
                until,
            },
            redirects,
        ))
    }

    fn parse_for(&mut self, start: usize) -> Result<Command> {
        self.bump();
        self.skip_newlines();
        let name = match self.peek(0).cloned() {
            None => {
                return Err(Error::Incomplete(
                    "expected a variable name after `for`".into(),
                ))
            }
            Some(token) => match token.kind {
                TokenKind::Word(word) if is_valid_name(&word) => {
                    self.bump();
                    word
                }
                _ => return Err(self.syntax("expected a valid variable name after `for`")),
            },
        };
        self.skip_newlines();
        let mut words = None;
        if self.at_literal("in") {
            self.bump();
            let mut list = Vec::new();
            loop {
                match self.peek(0).cloned() {
                    None => {
                        return Err(Error::Incomplete(
                            "expected `do` after the `for` word list".into(),
                        ))
                    }
                    Some(token) => match token.kind {
                        TokenKind::Word(word) => {
                            self.bump();
                            list.push(Word::new(word));
                        }
                        TokenKind::Operator(Operator::Semi) => {
                            self.bump();
                            break;
                        }
                        TokenKind::Newline => {
                            self.bump();
                            break;
                        }
                        _ => return Err(self.syntax("unexpected token in `for` word list")),
                    },
                }
            }
            self.skip_newlines();
            words = Some(list);
        } else if self.at_operator(&Operator::Semi) {
            self.bump();
            self.skip_newlines();
        } else if !self.at_literal("do") {
            return Err(self.unexpected("`in`, `;`, or `do`"));
        }
        self.expect_literal("do")?;
        let body = self.parse_list(&["done"], false, false)?;
        self.expect_literal("done")?;
        let redirects = self.parse_trailing_redirects()?;
        Ok(self.finish(start, CommandKind::For { name, words, body }, redirects))
    }

    fn parse_case(&mut self, start: usize) -> Result<Command> {
        self.bump();
        self.skip_newlines();
        let word = match self.peek(0).cloned() {
            None => return Err(Error::Incomplete("expected a word after `case`".into())),
            Some(token) => match token.kind {
                TokenKind::Word(word) => {
                    self.bump();
                    Word::new(word)
                }
                _ => return Err(self.syntax("expected a word after `case`")),
            },
        };
        self.skip_newlines();
        self.expect_literal("in")?;
        let mut arms = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_end() {
                return Err(Error::Incomplete("expected `esac`".into()));
            }
            if self.at_literal("esac") {
                break;
            }
            if self.at_operator(&Operator::LParen) {
                self.bump();
            }
            let mut patterns = Vec::new();
            loop {
                match self.peek(0).cloned() {
                    None => {
                        return Err(Error::Incomplete("expected a pattern in `case` arm".into()))
                    }
                    Some(token) => match token.kind {
                        TokenKind::Word(pattern) => {
                            self.bump();
                            patterns.push(Word::new(pattern));
                        }
                        _ => return Err(self.syntax("expected a pattern in `case` arm")),
                    },
                }
                if self.at_operator(&Operator::Pipe) {
                    self.bump();
                    self.skip_newlines();
                } else {
                    break;
                }
            }
            self.skip_newlines();
            self.expect_operator(&Operator::RParen)?;
            let body = self.parse_list(&["esac"], false, true)?;
            arms.push(CaseArm { patterns, body });
            if self.at_operator(&Operator::DoubleSemi) {
                self.bump();
                continue;
            }
            if self.at_end() {
                return Err(Error::Incomplete("expected `esac`".into()));
            }
            if self.at_literal("esac") {
                break;
            }
            return Err(self.unexpected("`;;` or `esac`"));
        }
        self.bump();
        let redirects = self.parse_trailing_redirects()?;
        Ok(self.finish(start, CommandKind::Case { word, arms }, redirects))
    }

    fn parse_group(&mut self, start: usize) -> Result<Command> {
        self.bump();
        let inner_start = self
            .peek(0)
            .map(|token| token.start)
            .unwrap_or(self.input.len());
        let mut script = self.parse_list(&["}"], false, false)?;
        if script.items.is_empty() {
            if self.at_end() {
                return Err(Error::Incomplete("expected a command group".into()));
            }
            return Err(self.syntax("empty command group"));
        }
        let inner_end = self.last_end;
        self.expect_literal("}")?;
        script.source = self.slice(inner_start, inner_end.max(inner_start));
        let redirects = self.parse_trailing_redirects()?;
        Ok(self.finish(start, CommandKind::Group(script), redirects))
    }

    fn parse_subshell(&mut self, start: usize) -> Result<Command> {
        self.expect_operator(&Operator::LParen)?;
        let inner_start = self
            .peek(0)
            .map(|token| token.start)
            .unwrap_or(self.input.len());
        let mut script = self.parse_list(&[], true, false)?;
        if script.items.is_empty() {
            if self.at_end() {
                return Err(Error::Incomplete("expected a subshell command".into()));
            }
            return Err(self.syntax("empty subshell"));
        }
        let inner_end = self.last_end;
        self.expect_operator(&Operator::RParen)?;
        script.source = self.slice(inner_start, inner_end.max(inner_start));
        let redirects = self.parse_trailing_redirects()?;
        Ok(self.finish(start, CommandKind::Subshell(script), redirects))
    }
}

fn split_assignment(raw: &str) -> Option<(&str, &str)> {
    let equals = raw.find('=')?;
    let name = &raw[..equals];
    if is_valid_name(name) {
        Some((name, &raw[equals + 1..]))
    } else {
        None
    }
}

pub(crate) fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn is_reserved_word(word: &str) -> bool {
    matches!(
        word,
        "!" | "{"
            | "}"
            | "if"
            | "then"
            | "elif"
            | "else"
            | "fi"
            | "for"
            | "in"
            | "do"
            | "done"
            | "case"
            | "esac"
            | "while"
            | "until"
            | "function"
    )
}

fn is_terminator_word(word: &str) -> bool {
    matches!(
        word,
        "then" | "elif" | "else" | "fi" | "do" | "done" | "esac" | "}"
    )
}

fn describe_token(token: &Token) -> String {
    match &token.kind {
        TokenKind::Word(word) => format!("`{word}`"),
        TokenKind::Operator(operator) => describe_operator(operator).to_string(),
        TokenKind::Newline => "newline".to_string(),
    }
}

fn describe_operator(operator: &Operator) -> &'static str {
    match operator {
        Operator::Pipe => "`|`",
        Operator::AndIf => "`&&`",
        Operator::OrIf => "`||`",
        Operator::Semi => "`;`",
        Operator::DoubleSemi => "`;;`",
        Operator::Amp => "`&`",
        Operator::LParen => "`(`",
        Operator::RParen => "`)`",
        Operator::Redirect { op, .. } => match op {
            RedirectOp::Input => "`<`",
            RedirectOp::Output => "`>`",
            RedirectOp::Append => "`>>`",
            RedirectOp::Both => "`&>`",
            RedirectOp::BothAppend => "`&>>`",
            RedirectOp::DupIn => "`<&`",
            RedirectOp::DupOut => "`>&`",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(input: &str) -> Script {
        parse(input).unwrap_or_else(|error| panic!("failed to parse {input:?}: {error}"))
    }

    fn first_command(input: &str) -> Command {
        parse_ok(input).items[0].chain.first.stages[0].clone()
    }

    fn simple(input: &str) -> SimpleCommand {
        match first_command(input).kind {
            CommandKind::Simple(simple) => simple,
            other => panic!("expected a simple command, got {other:?}"),
        }
    }

    #[test]
    fn parses_simple_command_with_assignments_and_redirects() {
        let command = first_command("FOO=bar cmd \"a b\" >out 2>>err");
        assert_eq!(command.source, "FOO=bar cmd \"a b\" >out 2>>err");
        assert_eq!(command.redirects.len(), 2);
        assert_eq!(command.redirects[0].fd, 1);
        assert_eq!(command.redirects[0].kind, RedirectOp::Output);
        assert_eq!(command.redirects[0].target.as_str(), "out");
        assert_eq!(command.redirects[1].fd, 2);
        assert_eq!(command.redirects[1].kind, RedirectOp::Append);
        assert_eq!(command.redirects[1].target.as_str(), "err");
        match command.kind {
            CommandKind::Simple(simple) => {
                assert_eq!(simple.assignments.len(), 1);
                assert_eq!(simple.assignments[0].name, "FOO");
                assert_eq!(simple.assignments[0].value.as_str(), "bar");
                assert_eq!(simple.words.len(), 2);
                assert_eq!(simple.words[0].as_str(), "cmd");
                assert_eq!(simple.words[1].as_str(), "\"a b\"");
                let site = simple.alias_site.unwrap();
                assert_eq!(&command.source[site], "cmd");
            }
            other => panic!("expected a simple command, got {other:?}"),
        }
    }

    #[test]
    fn parses_descriptor_redirections_and_duplication() {
        let command = first_command("cmd &>log 2>&1 <in");
        assert_eq!(command.redirects.len(), 3);
        assert_eq!(command.redirects[0].kind, RedirectOp::Both);
        assert_eq!(command.redirects[0].fd, 1);
        assert_eq!(command.redirects[1].kind, RedirectOp::DupOut);
        assert_eq!(command.redirects[1].fd, 2);
        assert_eq!(command.redirects[1].target.as_str(), "1");
        assert_eq!(command.redirects[2].kind, RedirectOp::Input);
        assert_eq!(command.redirects[2].fd, 0);
    }

    #[test]
    fn parses_pipelines_lists_and_background_items() {
        let script = parse_ok("! a | b && c || d; e &");
        assert_eq!(script.items.len(), 2);
        let first = &script.items[0];
        assert!(!first.background);
        assert_eq!(first.chain.first.stages.len(), 2);
        assert!(first.chain.first.negated);
        assert_eq!(first.chain.rest.len(), 2);
        assert_eq!(first.chain.rest[0].0, AndOrOp::And);
        assert_eq!(first.chain.rest[0].1.stages[0].source, "c");
        assert_eq!(first.chain.rest[1].0, AndOrOp::Or);
        assert_eq!(first.chain.rest[1].1.stages[0].source, "d");
        let second = &script.items[1];
        assert!(second.background);
        assert_eq!(second.source, "e");
        assert_eq!(second.chain.first.stages[0].source, "e");
    }

    #[test]
    fn keeps_pipeline_stage_sources_separate() {
        let script = parse_ok("echo a  |  wc -c");
        let pipeline = &script.items[0].chain.first;
        assert_eq!(pipeline.stages.len(), 2);
        assert_eq!(pipeline.stages[0].source, "echo a");
        assert_eq!(pipeline.stages[1].source, "wc -c");
    }

    #[test]
    fn parses_if_elif_else_and_redirects() {
        let command = first_command("if a; then b; elif c; then d; else e; fi >out");
        assert_eq!(command.redirects.len(), 1);
        assert_eq!(command.redirects[0].target.as_str(), "out");
        match command.kind {
            CommandKind::If(clause) => {
                assert_eq!(clause.branches.len(), 2);
                assert_eq!(
                    clause.branches[0].0.items[0].chain.first.stages[0].source,
                    "a"
                );
                assert_eq!(
                    clause.branches[0].1.items[0].chain.first.stages[0].source,
                    "b"
                );
                assert_eq!(
                    clause.branches[1].0.items[0].chain.first.stages[0].source,
                    "c"
                );
                assert_eq!(
                    clause.branches[1].1.items[0].chain.first.stages[0].source,
                    "d"
                );
                let otherwise = clause.else_branch.unwrap();
                assert_eq!(otherwise.items[0].chain.first.stages[0].source, "e");
            }
            other => panic!("expected an if clause, got {other:?}"),
        }
    }

    #[test]
    fn parses_while_until_loops() {
        let command = first_command("while test -f x; do cat x; done");
        match command.kind {
            CommandKind::While {
                condition,
                body,
                until,
            } => {
                assert!(!until);
                assert_eq!(condition.items.len(), 1);
                assert_eq!(body.items.len(), 1);
            }
            other => panic!("expected a while loop, got {other:?}"),
        }
        let command = first_command("until false; do echo x; done");
        assert!(matches!(
            command.kind,
            CommandKind::While { until: true, .. }
        ));
    }

    #[test]
    fn parses_for_with_and_without_word_lists() {
        let command = first_command("for x in a \"b c\"; do echo $x; done");
        match command.kind {
            CommandKind::For { name, words, body } => {
                assert_eq!(name, "x");
                let words = words.unwrap();
                assert_eq!(words.len(), 2);
                assert_eq!(words[0].as_str(), "a");
                assert_eq!(words[1].as_str(), "\"b c\"");
                assert_eq!(body.items.len(), 1);
            }
            other => panic!("expected a for loop, got {other:?}"),
        }
        let command = first_command("for x do echo $x; done");
        assert!(matches!(command.kind, CommandKind::For { words: None, .. }));
        let command = first_command("for x\ndo echo $x; done");
        assert!(matches!(command.kind, CommandKind::For { words: None, .. }));
    }

    #[test]
    fn parses_case_arms() {
        let command = first_command("case $x in a|b) echo one;; (*.rs) echo rust;; esac");
        match command.kind {
            CommandKind::Case { word, arms } => {
                assert_eq!(word.as_str(), "$x");
                assert_eq!(arms.len(), 2);
                assert_eq!(arms[0].patterns[0].as_str(), "a");
                assert_eq!(arms[0].patterns[1].as_str(), "b");
                assert_eq!(arms[0].body.items.len(), 1);
                assert_eq!(arms[1].patterns[0].as_str(), "*.rs");
                assert_eq!(arms[1].body.items.len(), 1);
            }
            other => panic!("expected a case statement, got {other:?}"),
        }
    }

    #[test]
    fn parses_function_definitions_in_both_styles() {
        let command = first_command("greet() { echo hi; }");
        match command.kind {
            CommandKind::FunctionDef { name, body } => {
                assert_eq!(name, "greet");
                assert!(matches!(body.kind, CommandKind::Group(_)));
            }
            other => panic!("expected a function definition, got {other:?}"),
        }
        let command = first_command("function bye { echo bye; }");
        assert!(matches!(
            command.kind,
            CommandKind::FunctionDef { ref name, .. } if name == "bye"
        ));
        let command = first_command("f() if true; then echo x; fi");
        assert!(matches!(
            command.kind,
            CommandKind::FunctionDef { ref body, .. } if matches!(body.kind, CommandKind::If(_))
        ));
    }

    #[test]
    fn parses_groups_and_subshells_with_redirects() {
        let command = first_command("{ echo a; echo b; } >out");
        assert_eq!(command.redirects[0].target.as_str(), "out");
        match command.kind {
            CommandKind::Group(script) => assert_eq!(script.items.len(), 2),
            other => panic!("expected a group, got {other:?}"),
        }
        let command = first_command("(cd /tmp; pwd) 2>err");
        assert_eq!(command.redirects[0].fd, 2);
        match command.kind {
            CommandKind::Subshell(script) => assert_eq!(script.items.len(), 2),
            other => panic!("expected a subshell, got {other:?}"),
        }
    }

    #[test]
    fn keeps_operators_inside_quotes_as_words() {
        let simple = simple("echo 'a | b' \"c ; d\"");
        assert_eq!(simple.words.len(), 3);
        assert_eq!(simple.words[1].as_str(), "'a | b'");
        assert_eq!(simple.words[2].as_str(), "\"c ; d\"");
    }

    #[test]
    fn supports_newlines_after_operators() {
        let script = parse_ok("echo a &&\n echo b |\n cat");
        assert_eq!(script.items.len(), 1);
        let chain = &script.items[0].chain;
        assert_eq!(chain.rest.len(), 1);
        assert_eq!(chain.rest[0].1.stages.len(), 2);
    }

    #[test]
    fn handles_empty_lines_and_trailing_newlines() {
        let script = parse_ok("\n\n  echo hi\n\n");
        assert_eq!(script.items.len(), 1);
        assert_eq!(script.source, "\n\n  echo hi\n\n");
    }

    #[test]
    fn tracks_alias_site_after_assignments_and_redirects() {
        let command = first_command("X=1 >out cmd arg");
        match command.kind {
            CommandKind::Simple(simple) => {
                let site = simple.alias_site.unwrap();
                assert_eq!(&command.source[site], "cmd");
            }
            other => panic!("expected a simple command, got {other:?}"),
        }
    }

    #[test]
    fn reports_incomplete_constructs() {
        for input in [
            "if",
            "if true; then",
            "if true; then echo hi; else",
            "while",
            "while true; do echo hi",
            "for x in a b",
            "for x;",
            "case x in a) echo hi",
            "case x in a",
            "echo hi |",
            "echo hi &&",
            "echo hi >",
            "f()",
            "f() { echo hi",
            "(echo hi",
            "echo 'unterminated",
        ] {
            assert!(
                matches!(parse(input), Err(Error::Incomplete(_))),
                "expected incomplete input for {input:?}"
            );
        }
    }

    #[test]
    fn reports_syntax_errors() {
        for input in [
            "then",
            "fi",
            "if then; fi",
            "while; do echo hi; done",
            "for x in a b; done",
            "echo hi ;;",
            "{ }",
            "( )",
            "f() echo hi",
            "echo hi )",
            "echo hi | ;",
        ] {
            assert!(
                matches!(parse(input), Err(Error::Syntax(_))),
                "expected syntax error for {input:?}"
            );
        }
    }

    #[test]
    fn parses_empty_program() {
        assert!(parse_ok("").items.is_empty());
        assert!(parse_ok("  \n\t\n").items.is_empty());
        assert!(parse_ok("# comment only\n").items.is_empty());
    }
}
