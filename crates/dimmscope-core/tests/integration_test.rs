//! Integration tests for dimmscope-core's public API.

use dimmscope_core::{
    pattern_by_name, run_passes, MarchCMinus, RunConfig, TestConfig, BUILTIN_PATTERNS,
};

#[test]
fn short_integration_test_passes() {
    let size_bytes = 16 * 1024 * 1024;
    let mut buf: Vec<u64> = vec![0; size_bytes / 8];

    let config = TestConfig {
        pattern: Box::new(MarchCMinus),
        run: RunConfig {
            stop_on_error: true,
            threads: 1,
            passes: 1,
            cache_bypass: false,
            ..RunConfig::default()
        },
    };

    let result = run_passes(&mut buf, &config);
    assert!(result.overall_passed);
    assert_eq!(result.total_errors, 0);
    assert_eq!(result.pattern_results[0].pattern, "March C-");
    assert_eq!(result.memory_size_bytes, size_bytes);
}

#[test]
fn every_builtin_pattern_multi_threaded() {
    let mut buf: Vec<u64> = vec![0; 1024 * 1024];
    for id in BUILTIN_PATTERNS {
        let config = TestConfig {
            pattern: pattern_by_name(id, 99).unwrap(),
            run: RunConfig {
                stop_on_error: true,
                threads: 4,
                passes: 1,
                cache_bypass: true,
                // Keep the bit-fade test fast.
                sleep: Some(|_| {}),
                ..RunConfig::default()
            },
        };
        let result = run_passes(&mut buf, &config);
        assert!(result.overall_passed, "{id}");
    }
}
