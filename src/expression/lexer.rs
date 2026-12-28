// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Splits the text of an expression into tokens.

use serde_json::Value;

use super::{
    ExpressionError, syntax,
    value::{number_value, parse_number},
};

/// Bounds the depth of the recursion, so that a workflow cannot overflow the stack.
const MOST_TOKENS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operator {
    Or,
    And,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Token {
    Literal(Value),
    Name(String),
    Operator(Operator),
    Not,
    Open,
    Close,
    OpenIndex,
    CloseIndex,
    Dot,
    Star,
    Comma,
}

/// Splits `input` up to its end or a closing `}}`. Returns what follows the `}}`, if there is one.
pub(super) fn tokenize(input: &str) -> Result<(Vec<Token>, Option<&str>), ExpressionError> {
    let mut tokens = Vec::new();
    let mut rest = input.trim_start();
    while let Some(first) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("}}") {
            return Ok((tokens, Some(after)));
        }
        let pairs = [
            ("||", Token::Operator(Operator::Or)),
            ("&&", Token::Operator(Operator::And)),
            ("==", Token::Operator(Operator::Equal)),
            ("!=", Token::Operator(Operator::NotEqual)),
            ("<=", Token::Operator(Operator::LessOrEqual)),
            (">=", Token::Operator(Operator::GreaterOrEqual)),
            ("<", Token::Operator(Operator::Less)),
            (">", Token::Operator(Operator::Greater)),
            ("!", Token::Not),
            ("(", Token::Open),
            (")", Token::Close),
            ("[", Token::OpenIndex),
            ("]", Token::CloseIndex),
            (".", Token::Dot),
            ("*", Token::Star),
            (",", Token::Comma),
        ];
        let (token, after) = if let Some(quoted) = rest.strip_prefix('\'') {
            string(quoted)?
        } else if let Some((token, after)) = pairs
            .into_iter()
            .find_map(|(text, token)| Some((token, rest.strip_prefix(text)?)))
        {
            (token, after)
        } else if first.is_ascii_digit() || first == '-' {
            let end = rest[1..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-')))
                .map_or(rest.len(), |end| end + 1);
            let number = parse_number(&rest[..end])
                .ok_or_else(|| syntax(format!("{:?} is not a number", &rest[..end])))?;
            (Token::Literal(number_value(number)), &rest[end..])
        } else if first.is_ascii_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
                .unwrap_or(rest.len());
            let token = match &rest[..end] {
                "null" => Token::Literal(Value::Null),
                "true" => Token::Literal(Value::Bool(true)),
                "false" => Token::Literal(Value::Bool(false)),
                name => Token::Name(name.to_owned()),
            };
            (token, &rest[end..])
        } else {
            return Err(syntax(format!("unexpected {first:?}")));
        };
        tokens.push(token);
        if tokens.len() > MOST_TOKENS {
            return Err(syntax("it is too long"));
        }
        rest = after.trim_start();
    }
    Ok((tokens, None))
}

/// Reads a string after its opening quote. Two quotes stand for one.
fn string(mut rest: &str) -> Result<(Token, &str), ExpressionError> {
    let mut text = String::new();
    loop {
        let (before, after) = rest
            .split_once('\'')
            .ok_or_else(|| syntax("a string is not closed"))?;
        text.push_str(before);
        match after.strip_prefix('\'') {
            Some(after) => {
                text.push('\'');
                rest = after;
            }
            None => return Ok((Token::Literal(Value::String(text)), after)),
        }
    }
}
