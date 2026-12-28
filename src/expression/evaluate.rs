// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Walks the tree of an expression.

use std::cmp::Ordering;

use serde_json::Value;

use super::{
    ExpressionError, Scope, functions,
    lexer::Operator,
    parser::Expression,
    value::{member, order, truthy},
};

/// A value, and whether it is the result of a filter.
struct Evaluated {
    value: Value,
    filtered: bool,
}

impl From<Value> for Evaluated {
    fn from(value: Value) -> Self {
        Self {
            value,
            filtered: false,
        }
    }
}

impl Scope<'_> {
    pub(super) fn evaluate(&self, expression: &Expression) -> Result<Value, ExpressionError> {
        Ok(self.walk(expression)?.value)
    }

    fn walk(&self, expression: &Expression) -> Result<Evaluated, ExpressionError> {
        Ok(match expression {
            Expression::Literal(value) => value.clone().into(),
            Expression::Context(name) => self
                .contexts
                .iter()
                .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
                .ok_or_else(|| ExpressionError::Context(name.clone()))?
                .clone()
                .into(),
            Expression::Property(of, name) => self.access(of, &Value::String(name.clone()))?,
            Expression::Index(of, index) => {
                let index = self.evaluate(index)?;
                self.access(of, &index)?
            }
            Expression::Filter(of) => {
                let value = match self.walk(of)?.value {
                    Value::Array(array) => array,
                    Value::Object(object) => object.into_iter().map(|(_, value)| value).collect(),
                    _ => Vec::new(),
                };
                Evaluated {
                    value: Value::Array(value),
                    filtered: true,
                }
            }
            Expression::Not(inner) => Value::Bool(!truthy(&self.evaluate(inner)?)).into(),
            Expression::Binary(operator, left, right) => {
                let left = self.evaluate(left)?;
                match operator {
                    // These give one of their operands, not a boolean.
                    Operator::Or if truthy(&left) => left.into(),
                    Operator::And if !truthy(&left) => left.into(),
                    Operator::Or | Operator::And => self.evaluate(right)?.into(),
                    _ => {
                        let order = order(&left, &self.evaluate(right)?);
                        Value::Bool(match operator {
                            Operator::NotEqual => order != Some(Ordering::Equal),
                            Operator::Less => order == Some(Ordering::Less),
                            Operator::LessOrEqual => order.is_some_and(Ordering::is_le),
                            Operator::Greater => order == Some(Ordering::Greater),
                            Operator::GreaterOrEqual => order.is_some_and(Ordering::is_ge),
                            _ => order == Some(Ordering::Equal),
                        })
                        .into()
                    }
                }
            }
            Expression::Call(name, arguments) => {
                let arguments = arguments
                    .iter()
                    .map(|argument| self.evaluate(argument))
                    .collect::<Result<Vec<_>, _>>()?;
                functions::call(self.status, name, &arguments)?.into()
            }
        })
    }

    fn access(&self, of: &Expression, name: &Value) -> Result<Evaluated, ExpressionError> {
        let of = self.walk(of)?;
        Ok(match of.value {
            Value::Array(array) if of.filtered => Evaluated {
                value: Value::Array(
                    array
                        .iter()
                        .filter_map(|element| member(element, name).cloned())
                        .collect(),
                ),
                filtered: true,
            },
            value => member(&value, name).cloned().unwrap_or(Value::Null).into(),
        })
    }
}
