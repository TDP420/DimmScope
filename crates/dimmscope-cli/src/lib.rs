//! Library half of the DimmScope CLI: configuration-file, size and duration
//! parsing.
//!
//! Kept separate from `main.rs` so it can be unit-tested and fuzzed
//! (see `fuzz/fuzz_targets/fuzz_config_parser.rs`).

#![warn(missing_docs)]

pub mod config;
pub mod size;

pub use config::{parse_config, FileConfig, PatternEntry};
pub use size::{parse_duration, parse_size, MemorySize};
