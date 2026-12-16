//! SMBIOS parsing. The parser lives in `dimmscope-core` so the UEFI
//! application can use it too; this module re-exports it.

pub use dimmscope_core::smbios::*;
