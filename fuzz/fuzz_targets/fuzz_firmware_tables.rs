//! Fuzz the parsers that read data DimmScope does not control: SMBIOS
//! tables and entry points from the firmware (also parsed by the pre-boot
//! app, where a panic would hang the machine) and saved report files.
//!
//! Run with: `cd fuzz && cargo +nightly fuzz run fuzz_firmware_tables`

#![no_main]

use libfuzzer_sys::fuzz_target;
use dimmscope_core::smbios;

fuzz_target!(|data: &[u8]| {
    let _ = smbios::table_location(data);
    let mem = smbios::parse_memory(data);
    for d in &mem.dimms {
        let _ = d.to_string();
    }
    for r in &mem.ranges {
        let _ = mem.attribute(r.start);
        let _ = mem.attribute(r.end);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = dimmscope_report::Report::from_json(text);
    }
});
