//! DimmScope Platform - OS abstraction layer.
//!
//! - [`alloc`]: page-aligned test buffers with optional locking and hugepages
//!   (Linux, macOS, other Unix, Windows).
//! - [`affinity`]: logical CPU count and thread pinning (Windows incl.
//!   processor groups, Linux).
//! - [`hwerrors`]: hardware error reports during a run (Windows WHEA,
//!   Linux EDAC).
//! - [`spd`]: installed DIMM information from SMBIOS (Windows, Linux).
//! - [`sensors`]: temperature sensors via `sysinfo`.
//! - [`timing`]: memory timings (not readable without a kernel driver yet).
//!
//! Everything degrades gracefully: missing hardware information is reported
//! as empty rather than as an error.

#![warn(missing_docs)]

pub mod affinity;
pub mod alloc;
pub mod hwerrors;
pub mod sensors;
pub mod smbios;
pub mod spd;
pub mod timing;

pub use affinity::*;
pub use alloc::*;
pub use hwerrors::*;
pub use sensors::*;
pub use spd::*;
pub use timing::*;
