// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Why an operator refused its arguments.

/// Errors produced during pure expression evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum OpError {
    TypeError {
        op: &'static str,
        expected: &'static str,
        got: &'static str,
    },
    IndexOutOfBounds {
        op: &'static str,
        index: i64,
        len: usize,
    },
    DivisionByZero,
    NonFiniteNumber {
        op: &'static str,
    },
    /// A well-typed argument the operation cannot use (unknown time zone,
    /// unit or pattern; a result out of range).
    Invalid {
        op: &'static str,
        message: String,
    },
    /// The program raised an error itself, with `fail`: the error, in the exact encoding.
    Raised(serde_json::Value),
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TypeError { op, expected, got } => {
                write!(f, "`{op}` expected {expected}, got {got}")
            }
            Self::IndexOutOfBounds { op, index, len } => {
                write!(f, "`{op}` index {index} out of bounds for length {len}")
            }
            Self::DivisionByZero => write!(f, "division by zero"),
            Self::NonFiniteNumber { op } => {
                write!(f, "`{op}` produced a non-finite number")
            }
            Self::Invalid { op, message } => write!(f, "`{op}`: {message}"),
            Self::Raised(error) => write!(f, "the program failed with {error}"),
        }
    }
}

impl std::error::Error for OpError {}
