//! Fuzz DimmScope's own configuration, size, duration and pattern-file parsers.
//!
//! Run with: `cd fuzz && cargo +nightly fuzz run fuzz_config_parser`
//!
//! Any input must produce `Ok` or `Err`, never a panic.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(cfg) = dimmscope_cli::parse_config(text) {
        let _ = cfg.memory_size();
        let _ = cfg.pattern_ids();
        let _ = cfg.custom_pattern_path(std::path::Path::new("."));
    }
    let _ = dimmscope_cli::parse_size(text);
    let _ = dimmscope_cli::parse_duration(text);
    let _ = dimmscope_plugins::parse_pattern_toml(text);
});
