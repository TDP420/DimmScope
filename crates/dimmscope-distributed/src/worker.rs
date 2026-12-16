//! A single test worker.

use crate::{DistributedError, NodeResult};
use dimmscope_core::{pattern_by_name, run_plan, RunConfig, TestPattern};
use dimmscope_platform::{allocate_memory, AllocOptions};
use serde::{Deserialize, Serialize};
use tracing::info;

/// Everything a worker needs to run (serialisable for future transports).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerConfig {
    /// Worker identifier.
    pub node_id: String,
    /// Bytes to allocate and test.
    pub bytes: usize,
    /// Built-in pattern identifiers (see `dimmscope_core::BUILTIN_PATTERNS`).
    pub patterns: Vec<String>,
    /// Passes over the pattern list.
    pub passes: usize,
    /// Stop at the first error.
    pub stop_on_error: bool,
    /// Non-temporal stores.
    pub cache_bypass: bool,
    /// Seed for the random pattern.
    pub seed: u64,
    /// Lock the worker's buffer in RAM (best effort).
    pub lock: bool,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            node_id: "worker".into(),
            bytes: 16 * 1024 * 1024,
            patterns: vec!["march-c-".into()],
            passes: 1,
            stop_on_error: true,
            cache_bypass: false,
            seed: dimmscope_core::DEFAULT_RANDOM_SEED,
            lock: false,
        }
    }
}

impl WorkerConfig {
    /// Build the pattern objects, failing on unknown identifiers.
    pub fn build_patterns(&self) -> Result<Vec<Box<dyn TestPattern>>, DistributedError> {
        if self.patterns.is_empty() {
            return Err(DistributedError::Config("no patterns given".into()));
        }
        self.patterns
            .iter()
            .map(|p| {
                pattern_by_name(p, self.seed)
                    .ok_or_else(|| DistributedError::Config(format!("unknown pattern '{p}'")))
            })
            .collect()
    }
}

/// Runs a [`WorkerConfig`] on the current thread.
#[derive(Debug, Clone)]
pub struct Worker {
    config: WorkerConfig,
}

impl Worker {
    /// Create a worker.
    pub fn new(config: WorkerConfig) -> Self {
        Self { config }
    }

    /// The worker's configuration.
    pub fn config(&self) -> &WorkerConfig {
        &self.config
    }

    /// Allocate the buffer, run the patterns and return the result.
    pub fn run(&self) -> Result<NodeResult, DistributedError> {
        let c = &self.config;
        let patterns = c.build_patterns()?;
        let mut alloc = allocate_memory(
            c.bytes,
            AllocOptions {
                lock: c.lock,
                hugepages: false,
            },
        )
        .map_err(|e| DistributedError::Worker(format!("{}: {e}", c.node_id)))?;
        info!(worker = %c.node_id, bytes = alloc.size(), "worker started");

        let run = RunConfig {
            stop_on_error: c.stop_on_error,
            threads: 1,
            passes: c.passes.max(1),
            cache_bypass: c.cache_bypass,
            ..RunConfig::default()
        };
        let result = run_plan(alloc.as_u64_slice_mut(), &patterns, &run, None, &mut |_| {
            true
        });
        info!(
            worker = %c.node_id,
            passed = result.overall_passed,
            errors = result.total_errors,
            "worker finished"
        );
        Ok(NodeResult {
            node_id: c.node_id.clone(),
            passed: result.overall_passed,
            errors: result.total_errors,
            bytes_tested: alloc.size(),
            duration_ms: result.total_duration_ms,
            failure: None,
            result: Some(result),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_runs_real_test() {
        let w = Worker::new(WorkerConfig {
            bytes: 1 << 20,
            patterns: vec!["march-c-".into(), "random".into()],
            ..WorkerConfig::default()
        });
        let r = w.run().unwrap();
        assert!(r.passed);
        assert_eq!(r.bytes_tested, 1 << 20);
        assert_eq!(r.result.unwrap().patterns_run, 2);
    }

    #[test]
    fn unknown_pattern_is_rejected() {
        let w = Worker::new(WorkerConfig {
            patterns: vec!["nope".into()],
            ..WorkerConfig::default()
        });
        assert!(matches!(w.run(), Err(DistributedError::Config(_))));
    }
}
