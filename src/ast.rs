//! Abstract syntax tree for the Sush command language.

use std::ops::Range;

use crate::lexer::RedirectOp;

/// A word in its raw form, with quotes and escapes still present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    /// Raw source text of the word.
    pub raw: String,
}

impl Word {
    /// Create a word from raw source text.
    pub fn new(raw: impl Into<String>) -> Self {
        Self { raw: raw.into() }
    }

    /// Return the raw text.
    pub fn as_str(&self) -> &str {
        &self.raw
    }
}

/// An assignment such as `NAME=value` preceding a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    /// Variable name.
    pub name: String,
    /// Raw value text.
    pub value: Word,
}

/// A redirection attached to a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirect {
    /// File descriptor affected by the redirection.
    pub fd: u32,
    /// Kind of redirection.
    pub kind: RedirectOp,
    /// Raw target word, or a descriptor number for duplicate operations.
    pub target: Word,
}

/// A simple command: assignments, words, and redirections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimpleCommand {
    /// Variable assignments that precede the command word.
    pub assignments: Vec<Assignment>,
    /// Command name and arguments.
    pub words: Vec<Word>,
    /// Byte range of the command name within the owning command's source.
    pub alias_site: Option<Range<usize>>,
}

/// An `if`/`elif`/`else` construct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfClause {
    /// Condition and body pairs, starting with the `if` branch.
    pub branches: Vec<(Script, Script)>,
    /// Optional final `else` body.
    pub else_branch: Option<Script>,
}

/// A single pattern-and-body arm of a `case` statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseArm {
    /// Patterns matched against the subject, in order.
    pub patterns: Vec<Word>,
    /// Commands executed when a pattern matches.
    pub body: Script,
}

/// A command with its redirections and source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// What kind of command this is.
    pub kind: CommandKind,
    /// Redirections applied to the command as a whole.
    pub redirects: Vec<Redirect>,
    /// Exact source text of the command, including its redirections.
    pub source: String,
}

impl Command {
    /// Return true for commands that group other commands and can serve as a
    /// function body.
    pub fn is_compound(&self) -> bool {
        matches!(
            self.kind,
            CommandKind::Subshell(_)
                | CommandKind::Group(_)
                | CommandKind::If(_)
                | CommandKind::While { .. }
                | CommandKind::For { .. }
                | CommandKind::Case { .. }
        )
    }
}

/// The payload of a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandKind {
    /// A simple command.
    Simple(SimpleCommand),
    /// A parenthesized list executed as a child shell.
    Subshell(Script),
    /// A brace-delimited list executed in the current shell.
    Group(Script),
    /// An `if` statement.
    If(IfClause),
    /// A `while` or `until` loop.
    While {
        /// The test command list.
        condition: Script,
        /// The loop body.
        body: Script,
        /// True for `until`, false for `while`.
        until: bool,
    },
    /// A `for` loop over a word list or the positional parameters.
    For {
        /// Loop variable name.
        name: String,
        /// Explicit words after `in`; `None` means use positional parameters.
        words: Option<Vec<Word>>,
        /// Loop body.
        body: Script,
    },
    /// A `case` statement.
    Case {
        /// Subject word.
        word: Word,
        /// Arms in source order.
        arms: Vec<CaseArm>,
    },
    /// A function definition.
    FunctionDef {
        /// Function name.
        name: String,
        /// Body command.
        body: Box<Command>,
    },
}

/// A pipeline: one or more commands connected by `|`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pipeline {
    /// True when the pipeline is prefixed with `!`.
    pub negated: bool,
    /// Commands from left to right.
    pub stages: Vec<Command>,
}

/// Logical operator joining pipelines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndOrOp {
    /// `&&`
    And,
    /// `||`
    Or,
}

/// A chain of pipelines joined by `&&` or `||`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndOr {
    /// First pipeline.
    pub first: Pipeline,
    /// Following operator and pipeline pairs.
    pub rest: Vec<(AndOrOp, Pipeline)>,
}

/// One line of a command list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    /// The logical command chain.
    pub chain: AndOr,
    /// True when terminated by `&`.
    pub background: bool,
    /// Source text of the chain, used when launching a background shell.
    pub source: String,
}

/// An ordered list of commands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Script {
    /// Items in source order.
    pub items: Vec<ListItem>,
    /// Source text that produced this script.
    pub source: String,
}
