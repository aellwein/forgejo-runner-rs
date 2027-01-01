// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads the tokens of an expression into a tree.

use std::{iter::Peekable, vec::IntoIter};

use serde_json::Value;

use super::{
    ExpressionError,
    lexer::{Operator, Token},
    syntax,
};

#[derive(Debug)]
pub(super) enum Expression {
    Literal(Value),
    Context(String),
    Property(Box<Self>, String),
    Index(Box<Self>, Box<Self>),
    /// `.*`: every element, to which what follows applies one by one.
    Filter(Box<Self>),
    Not(Box<Self>),
    Binary(Operator, Box<Self>, Box<Self>),
    Call(String, Vec<Self>),
}

pub(super) struct Parser {
    tokens: Peekable<IntoIter<Token>>,
}

impl Parser {
    pub(super) fn parse(tokens: Vec<Token>) -> Result<Expression, ExpressionError> {
        let mut parser = Self {
            tokens: tokens.into_iter().peekable(),
        };
        let expression = parser.binary(0)?;
        match parser.tokens.next() {
            None => Ok(expression),
            Some(_) => Err(syntax("something follows its end")),
        }
    }

    /// Binary operators that bind at least as strongly as `level`.
    fn binary(&mut self, level: u8) -> Result<Expression, ExpressionError> {
        let mut left = self.unary()?;
        while let Some(&Token::Operator(operator)) = self.tokens.peek() {
            let binds = match operator {
                Operator::Or => 1,
                Operator::And => 2,
                Operator::Equal | Operator::NotEqual => 3,
                _ => 4,
            };
            if binds <= level {
                break;
            }
            self.tokens.next();
            let right = self.binary(binds)?;
            left = Expression::Binary(operator, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expression, ExpressionError> {
        if self.tokens.next_if_eq(&Token::Not).is_some() {
            return Ok(Expression::Not(Box::new(self.unary()?)));
        }
        let mut expression = match self.tokens.next() {
            Some(Token::Literal(value)) => Expression::Literal(value),
            Some(Token::Name(name)) if self.tokens.next_if_eq(&Token::Open).is_some() => {
                let mut arguments = Vec::new();
                while self.tokens.next_if_eq(&Token::Close).is_none() {
                    if !arguments.is_empty() {
                        self.expect(&Token::Comma)?;
                    }
                    arguments.push(self.binary(0)?);
                }
                Expression::Call(name, arguments)
            }
            Some(Token::Name(name)) => Expression::Context(name),
            Some(Token::Open) => {
                let inner = self.binary(0)?;
                self.expect(&Token::Close)?;
                inner
            }
            _ => return Err(syntax("a value is missing")),
        };
        loop {
            if self.tokens.next_if_eq(&Token::Dot).is_some() {
                expression = match self.tokens.next() {
                    Some(Token::Name(name)) => Expression::Property(Box::new(expression), name),
                    Some(Token::Star) => Expression::Filter(Box::new(expression)),
                    _ => return Err(syntax("a name is missing after `.`")),
                };
            } else if self.tokens.next_if_eq(&Token::OpenIndex).is_some() {
                expression = if self.tokens.next_if_eq(&Token::Star).is_some() {
                    Expression::Filter(Box::new(expression))
                } else {
                    Expression::Index(Box::new(expression), Box::new(self.binary(0)?))
                };
                self.expect(&Token::CloseIndex)?;
            } else {
                return Ok(expression);
            }
        }
    }

    fn expect(&mut self, token: &Token) -> Result<(), ExpressionError> {
        match self.tokens.next_if_eq(token) {
            Some(_) => Ok(()),
            None => Err(syntax("a bracket or comma is missing")),
        }
    }
}
