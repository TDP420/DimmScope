//! DimmScope Core - memory test algorithms and fault classification (no I/O).
//!
//! This crate provides the test patterns, fault classification and result
//! types used by every DimmScope front end (CLI, GUI, UEFI boot image).
//!
//! Algorithms operate on the [`Memory`] trait. [`SliceMemory`] adapts a plain
//! `&mut [u64]` buffer and performs every access with volatile (or, in
//! cache-bypass mode, non-temporal) loads and stores so the compiler can never
//! elide a write or answer a read from a register. Tests use the same
//! algorithms against a fault-injecting memory model to prove detection.
//!
//! The crate is `no_std` + `alloc` when the default `std` feature is
//! disabled; that mode is single-threaded and does not measure time.

#![cfg_attr(not(feature = "std"), no_std)]
#![warn(missing_docs)]

extern crate alloc;

pub use alloc::boxed::Box;
pub use alloc::string::String;
pub use alloc::vec::Vec;

pub mod algorithms;
pub mod analysis;
pub mod errors;
pub mod result;
pub mod selftest;
pub mod sim;
pub mod smbios;
pub mod stress;

pub use algorithms::*;
pub use analysis::{
    add_finding, analyze, Analysis, AnalysisContext, Confidence, Finding, FindingKind, Verdict,
};
pub use errors::*;
pub use result::{PatternSummary, TestRunResult};
pub use stress::*;
