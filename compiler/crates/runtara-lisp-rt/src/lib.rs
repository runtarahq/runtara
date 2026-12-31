// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Runtara Lisp runtime: the language's values and the functions on them.
//!
//! One implementation, built two ways: into a wasm runtime module, which compiled programs
//! call, and as a library, which validation calls to fold a constant.
//!
//! Nothing here reads a clock, a random source or the environment. Time and
//! randomness reach a program only as effects.

/// Assert that two values print the same. Values have no `==`: equality in the language is
/// [`value::equiv`], under which `1` and `1.0` differ from how they print.
#[cfg(test)]
macro_rules! assert_val {
    ($left:expr, $right:expr $(,)?) => {
        assert_eq!(
            $crate::value::pr_str(&$left),
            $crate::value::pr_str(&$right)
        )
    };
}

pub mod abi;
pub mod error;
pub mod handles;
pub mod hook;
pub mod ops;
pub mod plug;
pub mod required;
pub mod snapshot;
pub mod tables;
pub mod text;
#[cfg(feature = "time")]
pub mod time;
pub mod value;

pub use error::OpError;
pub use handles::{Handle, Handles};
pub use hook::Hook;
pub use ops::{Op, OpFn};
pub use value::RValue;
