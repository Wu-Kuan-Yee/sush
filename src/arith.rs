//! Integer arithmetic for `$((...))` expansion.
//!
//! The evaluator works on signed 64-bit integers and reports overflow and
//! division by zero as errors. Variable values are themselves evaluated as
//! arithmetic expressions, with a recursion limit to stop self-referential
//! definitions.

use crate::error::{Error, Result};

/// Variable access used by the arithmetic evaluator.
pub trait ArithmeticContext {
    /// Return the current string value of a variable, or `None` when unset.
    fn get(&mut self, name: &str) -> Option<String>;

    /// Store a new value for a variable.
    fn set(&mut self, name: &str, value: i64) -> Result<()>;
}

/// Evaluate an arithmetic expression.
pub fn evaluate(expression: &str, context: &mut dyn ArithmeticContext) -> Result<i64> {
    let tokens = tokenize(expression)?;
    let mut parser = Parser { tokens, pos: 0 };
    let expression = parser.parse()?;
    evaluate_expr(&expression, context, 0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Number(i64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Pow,
    Slash,
    Percent,
    LParen,
    RParen,
    Question,
    Colon,
    Comma,
    AssignOp(AssignOp),
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    AndAnd,
    OrOr,
    Not,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    BitAnd,
    BitXor,
    BitOr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    Shl,
    Shr,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    BitAnd,
    BitXor,
    BitOr,
    AndAnd,
    OrOr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryOp {
    Plus,
    Minus,
    Not,
    BitNot,
}

#[derive(Clone, Debug)]
enum Expr {
    Number(i64),
    Variable(String),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Assign(String, AssignOp, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Comma(Box<Expr>, Box<Expr>),
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn parse(&mut self) -> Result<Expr> {
        let expression = self.parse_comma()?;
        if self.pos != self.tokens.len() {
            return Err(arithmetic_error("unexpected trailing input"));
        }
        Ok(expression)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn bump(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned()?;
        self.pos += 1;
        Some(token)
    }

    fn parse_comma(&mut self) -> Result<Expr> {
        let mut expression = self.parse_assignment()?;
        while matches!(self.peek(), Some(Token::Comma)) {
            self.bump();
            let right = self.parse_assignment()?;
            expression = Expr::Comma(Box::new(expression), Box::new(right));
        }
        Ok(expression)
    }

    fn parse_assignment(&mut self) -> Result<Expr> {
        if let (Some(Token::Ident(name)), Some(Token::AssignOp(op))) =
            (self.peek_at(0), self.peek_at(1))
        {
            let name = name.clone();
            let op = *op;
            self.pos += 2;
            let value = self.parse_assignment()?;
            return Ok(Expr::Assign(name, op, Box::new(value)));
        }
        self.parse_conditional()
    }

    fn parse_conditional(&mut self) -> Result<Expr> {
        let condition = self.parse_binary(1)?;
        if !matches!(self.peek(), Some(Token::Question)) {
            return Ok(condition);
        }
        self.bump();
        let then_expression = self.parse_comma()?;
        if !matches!(self.bump(), Some(Token::Colon)) {
            return Err(arithmetic_error("expected `:` in conditional expression"));
        }
        let else_expression = self.parse_assignment()?;
        Ok(Expr::Ternary(
            Box::new(condition),
            Box::new(then_expression),
            Box::new(else_expression),
        ))
    }

    fn parse_binary(&mut self, minimum: u8) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let (op, precedence, right_associative) = match self.peek() {
                Some(Token::OrOr) => (BinaryOp::OrOr, 1, false),
                Some(Token::AndAnd) => (BinaryOp::AndAnd, 2, false),
                Some(Token::BitOr) => (BinaryOp::BitOr, 3, false),
                Some(Token::BitXor) => (BinaryOp::BitXor, 4, false),
                Some(Token::BitAnd) => (BinaryOp::BitAnd, 5, false),
                Some(Token::Eq) => (BinaryOp::Eq, 6, false),
                Some(Token::Ne) => (BinaryOp::Ne, 6, false),
                Some(Token::Lt) => (BinaryOp::Lt, 7, false),
                Some(Token::Le) => (BinaryOp::Le, 7, false),
                Some(Token::Gt) => (BinaryOp::Gt, 7, false),
                Some(Token::Ge) => (BinaryOp::Ge, 7, false),
                Some(Token::Shl) => (BinaryOp::Shl, 8, false),
                Some(Token::Shr) => (BinaryOp::Shr, 8, false),
                Some(Token::Plus) => (BinaryOp::Add, 9, false),
                Some(Token::Minus) => (BinaryOp::Sub, 9, false),
                Some(Token::Star) => (BinaryOp::Mul, 10, false),
                Some(Token::Slash) => (BinaryOp::Div, 10, false),
                Some(Token::Percent) => (BinaryOp::Rem, 10, false),
                Some(Token::Pow) => (BinaryOp::Pow, 11, true),
                _ => break,
            };
            if precedence < minimum {
                break;
            }
            self.bump();
            let next_minimum = if right_associative {
                precedence
            } else {
                precedence + 1
            };
            let right = self.parse_binary(next_minimum)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        let operator = match self.peek() {
            Some(Token::Plus) => Some(UnaryOp::Plus),
            Some(Token::Minus) => Some(UnaryOp::Minus),
            Some(Token::Not) => Some(UnaryOp::Not),
            Some(Token::BitNot) => Some(UnaryOp::BitNot),
            _ => None,
        };
        if let Some(operator) = operator {
            self.bump();
            let operand = self.parse_unary()?;
            return Ok(Expr::Unary(operator, Box::new(operand)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        match self.bump() {
            Some(Token::Number(value)) => Ok(Expr::Number(value)),
            Some(Token::Ident(name)) => Ok(Expr::Variable(name)),
            Some(Token::LParen) => {
                let expression = self.parse_comma()?;
                if !matches!(self.bump(), Some(Token::RParen)) {
                    return Err(arithmetic_error("expected `)`"));
                }
                Ok(expression)
            }
            Some(Token::RParen) => Err(arithmetic_error("unexpected `)`")),
            Some(_) => Err(arithmetic_error("expected a value")),
            None => Err(arithmetic_error("unexpected end of expression")),
        }
    }
}

fn evaluate_expr(
    expression: &Expr,
    context: &mut dyn ArithmeticContext,
    depth: usize,
) -> Result<i64> {
    match expression {
        Expr::Number(value) => Ok(*value),
        Expr::Variable(name) => resolve_variable(name, context, depth),
        Expr::Unary(operator, operand) => {
            let value = evaluate_expr(operand, context, depth)?;
            match operator {
                UnaryOp::Plus => Ok(value),
                UnaryOp::Minus => value
                    .checked_neg()
                    .ok_or_else(|| arithmetic_error("integer overflow")),
                UnaryOp::Not => Ok(i64::from(value == 0)),
                UnaryOp::BitNot => Ok(!value),
            }
        }
        Expr::Binary(operator, left, right) => {
            if matches!(operator, BinaryOp::AndAnd) {
                let left_value = evaluate_expr(left, context, depth)?;
                if left_value == 0 {
                    return Ok(0);
                }
                let right_value = evaluate_expr(right, context, depth)?;
                return Ok(i64::from(right_value != 0));
            }
            if matches!(operator, BinaryOp::OrOr) {
                let left_value = evaluate_expr(left, context, depth)?;
                if left_value != 0 {
                    return Ok(1);
                }
                let right_value = evaluate_expr(right, context, depth)?;
                return Ok(i64::from(right_value != 0));
            }
            let left_value = evaluate_expr(left, context, depth)?;
            let right_value = evaluate_expr(right, context, depth)?;
            apply_binary(*operator, left_value, right_value)
        }
        Expr::Assign(name, operator, value) => {
            let right = evaluate_expr(value, context, depth)?;
            let new_value = match operator {
                AssignOp::Set => right,
                AssignOp::Add => add(current_value(name, context, depth)?, right)?,
                AssignOp::Sub => subtract(current_value(name, context, depth)?, right)?,
                AssignOp::Mul => multiply(current_value(name, context, depth)?, right)?,
                AssignOp::Div => divide(current_value(name, context, depth)?, right)?,
                AssignOp::Rem => remainder(current_value(name, context, depth)?, right)?,
                AssignOp::Shl => shift_left(current_value(name, context, depth)?, right)?,
                AssignOp::Shr => shift_right(current_value(name, context, depth)?, right)?,
                AssignOp::BitAnd => current_value(name, context, depth)? & right,
                AssignOp::BitXor => current_value(name, context, depth)? ^ right,
                AssignOp::BitOr => current_value(name, context, depth)? | right,
            };
            context.set(name, new_value)?;
            Ok(new_value)
        }
        Expr::Ternary(condition, then_expression, else_expression) => {
            if evaluate_expr(condition, context, depth)? != 0 {
                evaluate_expr(then_expression, context, depth)
            } else {
                evaluate_expr(else_expression, context, depth)
            }
        }
        Expr::Comma(left, right) => {
            evaluate_expr(left, context, depth)?;
            evaluate_expr(right, context, depth)
        }
    }
}

fn current_value(name: &str, context: &mut dyn ArithmeticContext, depth: usize) -> Result<i64> {
    resolve_variable(name, context, depth)
}

fn resolve_variable(name: &str, context: &mut dyn ArithmeticContext, depth: usize) -> Result<i64> {
    if depth > 32 {
        return Err(arithmetic_error("variable expansion is too deeply nested"));
    }
    let value = match context.get(name) {
        Some(value) => value,
        None => return Ok(0),
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    let tokens = tokenize(trimmed)?;
    let mut parser = Parser { tokens, pos: 0 };
    let expression = parser.parse()?;
    evaluate_expr(&expression, context, depth + 1)
}

fn apply_binary(operator: BinaryOp, left: i64, right: i64) -> Result<i64> {
    match operator {
        BinaryOp::Add => add(left, right),
        BinaryOp::Sub => subtract(left, right),
        BinaryOp::Mul => multiply(left, right),
        BinaryOp::Div => divide(left, right),
        BinaryOp::Rem => remainder(left, right),
        BinaryOp::Pow => power(left, right),
        BinaryOp::Shl => shift_left(left, right),
        BinaryOp::Shr => shift_right(left, right),
        BinaryOp::Lt => Ok(i64::from(left < right)),
        BinaryOp::Le => Ok(i64::from(left <= right)),
        BinaryOp::Gt => Ok(i64::from(left > right)),
        BinaryOp::Ge => Ok(i64::from(left >= right)),
        BinaryOp::Eq => Ok(i64::from(left == right)),
        BinaryOp::Ne => Ok(i64::from(left != right)),
        BinaryOp::BitAnd => Ok(left & right),
        BinaryOp::BitXor => Ok(left ^ right),
        BinaryOp::BitOr => Ok(left | right),
        BinaryOp::AndAnd | BinaryOp::OrOr => unreachable!("short-circuit handled by caller"),
    }
}

fn add(left: i64, right: i64) -> Result<i64> {
    left.checked_add(right)
        .ok_or_else(|| arithmetic_error("integer overflow"))
}

fn subtract(left: i64, right: i64) -> Result<i64> {
    left.checked_sub(right)
        .ok_or_else(|| arithmetic_error("integer overflow"))
}

fn multiply(left: i64, right: i64) -> Result<i64> {
    left.checked_mul(right)
        .ok_or_else(|| arithmetic_error("integer overflow"))
}

fn divide(left: i64, right: i64) -> Result<i64> {
    if right == 0 {
        return Err(arithmetic_error("division by zero"));
    }
    left.checked_div(right)
        .ok_or_else(|| arithmetic_error("integer overflow"))
}

fn remainder(left: i64, right: i64) -> Result<i64> {
    if right == 0 {
        return Err(arithmetic_error("division by zero"));
    }
    left.checked_rem(right)
        .ok_or_else(|| arithmetic_error("integer overflow"))
}

fn power(base: i64, exponent: i64) -> Result<i64> {
    if exponent < 0 {
        return Err(arithmetic_error("negative exponent"));
    }
    let exponent =
        u32::try_from(exponent).map_err(|_| arithmetic_error("exponent is too large"))?;
    base.checked_pow(exponent)
        .ok_or_else(|| arithmetic_error("integer overflow"))
}

fn shift_left(left: i64, right: i64) -> Result<i64> {
    if !(0..64).contains(&right) {
        return Err(arithmetic_error("shift count is out of range"));
    }
    Ok(left.wrapping_shl(right as u32))
}

fn shift_right(left: i64, right: i64) -> Result<i64> {
    if !(0..64).contains(&right) {
        return Err(arithmetic_error("shift count is out of range"));
    }
    Ok(left.wrapping_shr(right as u32))
}

fn arithmetic_error(message: &str) -> Error {
    Error::message(format!("arithmetic: {message}"))
}

fn tokenize(input: &str) -> Result<Vec<Token>> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() || byte == b'$' {
            index += 1;
            continue;
        }
        if byte.is_ascii_digit() {
            let (value, next) = number(input, index)?;
            tokens.push(Token::Number(value));
            index = next;
            continue;
        }
        if byte == b'_' || byte.is_ascii_alphabetic() {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            tokens.push(Token::Ident(input[start..index].to_string()));
            continue;
        }
        let remaining = &input[index..];
        let (token, length) = if remaining.starts_with("<<=") {
            (Token::AssignOp(AssignOp::Shl), 3)
        } else if remaining.starts_with(">>=") {
            (Token::AssignOp(AssignOp::Shr), 3)
        } else if remaining.starts_with("**") {
            (Token::Pow, 2)
        } else if remaining.starts_with("==") {
            (Token::Eq, 2)
        } else if remaining.starts_with("!=") {
            (Token::Ne, 2)
        } else if remaining.starts_with("<=") {
            (Token::Le, 2)
        } else if remaining.starts_with(">=") {
            (Token::Ge, 2)
        } else if remaining.starts_with("&&") {
            (Token::AndAnd, 2)
        } else if remaining.starts_with("||") {
            (Token::OrOr, 2)
        } else if remaining.starts_with("<<") {
            (Token::Shl, 2)
        } else if remaining.starts_with(">>") {
            (Token::Shr, 2)
        } else if remaining.starts_with("+=") {
            (Token::AssignOp(AssignOp::Add), 2)
        } else if remaining.starts_with("-=") {
            (Token::AssignOp(AssignOp::Sub), 2)
        } else if remaining.starts_with("*=") {
            (Token::AssignOp(AssignOp::Mul), 2)
        } else if remaining.starts_with("/=") {
            (Token::AssignOp(AssignOp::Div), 2)
        } else if remaining.starts_with("%=") {
            (Token::AssignOp(AssignOp::Rem), 2)
        } else if remaining.starts_with("&=") {
            (Token::AssignOp(AssignOp::BitAnd), 2)
        } else if remaining.starts_with("^=") {
            (Token::AssignOp(AssignOp::BitXor), 2)
        } else if remaining.starts_with("|=") {
            (Token::AssignOp(AssignOp::BitOr), 2)
        } else {
            let token = match byte {
                b'+' => Token::Plus,
                b'-' => Token::Minus,
                b'*' => Token::Star,
                b'/' => Token::Slash,
                b'%' => Token::Percent,
                b'(' => Token::LParen,
                b')' => Token::RParen,
                b'?' => Token::Question,
                b':' => Token::Colon,
                b',' => Token::Comma,
                b'=' => Token::AssignOp(AssignOp::Set),
                b'&' => Token::BitAnd,
                b'|' => Token::BitOr,
                b'^' => Token::BitXor,
                b'~' => Token::BitNot,
                b'!' => Token::Not,
                b'<' => Token::Lt,
                b'>' => Token::Gt,
                _ => {
                    return Err(arithmetic_error(&format!(
                        "unexpected character `{}`",
                        input[index..].chars().next().unwrap_or('?')
                    )))
                }
            };
            (token, 1)
        };
        tokens.push(token);
        index += length;
    }
    Ok(tokens)
}

fn number(input: &str, start: usize) -> Result<(i64, usize)> {
    let bytes = input.as_bytes();
    let mut index = start;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index < bytes.len() && bytes[index] == b'#' {
        let base: u32 = input[start..index]
            .parse()
            .map_err(|_| arithmetic_error("invalid numeric base"))?;
        if !(2..=36).contains(&base) {
            return Err(arithmetic_error("numeric base must be between 2 and 36"));
        }
        index += 1;
        let digit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphanumeric() {
            index += 1;
        }
        if digit_start == index {
            return Err(arithmetic_error("missing digits after numeric base"));
        }
        let value = i64::from_str_radix(&input[digit_start..index], base)
            .map_err(|_| arithmetic_error("invalid digit for numeric base"))?;
        return Ok((value, index));
    }
    if index < bytes.len() && (bytes[index] == b'x' || bytes[index] == b'X') {
        index += 1;
        let digit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_hexdigit() {
            index += 1;
        }
        if digit_start == index {
            return Err(arithmetic_error("missing digits after `0x`"));
        }
        let value = i64::from_str_radix(&input[digit_start..index], 16)
            .map_err(|_| arithmetic_error("hexadecimal value is out of range"))?;
        return Ok((value, index));
    }
    let text = &input[start..index];
    let value = if text.len() > 1 && text.starts_with('0') {
        i64::from_str_radix(text, 8).map_err(|_| arithmetic_error("invalid octal value"))?
    } else {
        text.parse::<i64>()
            .map_err(|_| arithmetic_error("decimal value is out of range"))?
    };
    Ok((value, index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Vars(BTreeMap<String, String>);

    impl ArithmeticContext for Vars {
        fn get(&mut self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }

        fn set(&mut self, name: &str, value: i64) -> Result<()> {
            self.0.insert(name.to_string(), value.to_string());
            Ok(())
        }
    }

    fn eval(expression: &str) -> i64 {
        let mut vars = Vars::default();
        evaluate(expression, &mut vars)
            .unwrap_or_else(|error| panic!("failed to evaluate {expression:?}: {error}"))
    }

    #[test]
    fn evaluates_precedence_and_parentheses() {
        assert_eq!(eval("1 + 2 * 3"), 7);
        assert_eq!(eval("(1 + 2) * 3"), 9);
        assert_eq!(eval("2 ** 10"), 1024);
        assert_eq!(eval("7 / 3"), 2);
        assert_eq!(eval("7 % 3"), 1);
        assert_eq!(eval("1 << 4"), 16);
        assert_eq!(eval("16 >> 2"), 4);
        assert_eq!(eval("1 | 2 | 4"), 7);
        assert_eq!(eval("7 & 3"), 3);
        assert_eq!(eval("5 ^ 3"), 6);
        assert_eq!(eval("!0"), 1);
        assert_eq!(eval("~0"), -1);
    }

    #[test]
    fn evaluates_comparisons_and_logic() {
        assert_eq!(eval("2 < 3"), 1);
        assert_eq!(eval("2 >= 3"), 0);
        assert_eq!(eval("2 == 2 && 3 != 4"), 1);
        assert_eq!(eval("0 || 5"), 1);
        assert_eq!(eval("1 ? 10 : 20"), 10);
        assert_eq!(eval("0 ? 10 : 20"), 20);
    }

    #[test]
    fn evaluates_numeric_bases() {
        assert_eq!(eval("0x10"), 16);
        assert_eq!(eval("0Xff"), 255);
        assert_eq!(eval("010"), 8);
        assert_eq!(eval("2#1010"), 10);
        assert_eq!(eval("16#ff"), 255);
        assert_eq!(eval("36#z"), 35);
    }

    #[test]
    fn reads_and_writes_variables() {
        let mut vars = Vars::default();
        vars.0.insert("a".into(), "5".into());
        vars.0.insert("b".into(), "3".into());
        assert_eq!(evaluate("a*b+1", &mut vars).unwrap(), 16);
        assert_eq!(evaluate("$a + $b", &mut vars).unwrap(), 8);
        assert_eq!(evaluate("a += 2", &mut vars).unwrap(), 7);
        assert_eq!(vars.0.get("a").unwrap(), "7");
        assert_eq!(evaluate("a = b = 4", &mut vars).unwrap(), 4);
        assert_eq!(vars.0.get("a").unwrap(), "4");
        assert_eq!(evaluate("c", &mut vars).unwrap(), 0);
    }

    #[test]
    fn evaluates_variable_values_recursively() {
        let mut vars = Vars::default();
        vars.0.insert("expr".into(), "1+2".into());
        vars.0.insert("result".into(), "expr*3".into());
        assert_eq!(evaluate("result", &mut vars).unwrap(), 9);
        vars.0.insert("empty".into(), String::new());
        assert_eq!(evaluate("empty + 1", &mut vars).unwrap(), 1);
    }

    #[test]
    fn short_circuits_logical_and_conditional_operators() {
        let mut vars = Vars::default();
        assert_eq!(evaluate("0 && 1/0", &mut vars).unwrap(), 0);
        assert_eq!(evaluate("1 || 1/0", &mut vars).unwrap(), 1);
        assert_eq!(evaluate("1 ? 2 : 1/0", &mut vars).unwrap(), 2);
        assert_eq!(evaluate("0 ? 1/0 : 3", &mut vars).unwrap(), 3);
    }

    #[test]
    fn evaluates_comma_expressions_left_to_right() {
        let mut vars = Vars::default();
        assert_eq!(evaluate("a=1, b=a+2, a*b", &mut vars).unwrap(), 3);
        assert_eq!(vars.0.get("a").unwrap(), "1");
        assert_eq!(vars.0.get("b").unwrap(), "3");
    }

    #[test]
    fn reports_errors() {
        let mut vars = Vars::default();
        for expression in ["1/0", "1%0", "1 +", "(1", "08", "0x", "2#", "37#1", "a[-1]"] {
            assert!(
                evaluate(expression, &mut vars).is_err(),
                "expected error for {expression:?}"
            );
        }
        vars.0.insert("loop".into(), "loop".into());
        assert!(evaluate("loop", &mut vars).is_err());
    }
}
