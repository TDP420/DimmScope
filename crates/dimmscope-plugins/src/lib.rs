//! DimmScope Plugins - extra and user-defined test patterns.
//!
//! A [`Plugin`] wraps any [`TestPattern`] with metadata. The
//! [`PluginRegistry`] holds the built-in extra patterns (see
//! [`plugin::BitRotation`]) and patterns loaded from TOML files:
//!
//! ```toml
//! name = "my-pattern"
//! description = "Alternating stripes"   # optional
//! version = "1.0.0"                     # optional
//! values = ["0xFFFF0000FFFF0000", "0x00FF00FF00FF00FF", 42]
//! ```
//!
//! `values` are written cyclically across the buffer and verified, then the
//! same is done with their bitwise complements. Integers may be TOML integers
//! (non-negative) or strings in decimal, `0x` hex or `0b` binary.

#![warn(missing_docs)]

pub mod plugin;
pub mod registry;

pub use dimmscope_core::TestPattern;
pub use plugin::{load_pattern_file, parse_pattern_toml, BitRotation, Plugin, PluginConfig};
pub use registry::PluginRegistry;
