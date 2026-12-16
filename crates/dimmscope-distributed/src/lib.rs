//! DimmScope Distributed - multi-worker test runs.
//!
//! A [`Coordinator`] starts `num_workers` [`Worker`]s on separate OS threads.
//! Each worker allocates **its own** buffer through the platform allocator
//! (so workers land on different physical pages), runs the configured
//! patterns single-threaded, and reports a [`NodeResult`]. The coordinator
//! aggregates them into a [`DistributedTestResult`].
//!
//! This is the in-process building block for multi-node testing: a worker's
//! inputs ([`WorkerConfig`]) and outputs ([`NodeResult`]) are serialisable so
//! a network transport can be layered on top later. No network code ships
//! today.

#![warn(missing_docs)]

pub mod coordinator;
pub mod worker;

pub use coordinator::{Coordinator, CoordinatorConfig};
pub use worker::{Worker, WorkerConfig};

use serde::{Deserialize, Serialize};

/// Aggregated result of a multi-worker run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistributedTestResult {
    /// Whether every worker passed.
    pub all_passed: bool,
    /// Workers that passed.
    pub nodes_passed: usize,
    /// Workers that failed (errors found or worker error).
    pub nodes_failed: usize,
    /// Total mismatches across all workers.
    pub total_errors: usize,
    /// Wall-clock duration of the whole run in milliseconds.
    pub duration_ms: u64,
    /// Per-worker results.
    pub node_results: Vec<NodeResult>,
}

/// Result of one worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeResult {
    /// Worker identifier.
    pub node_id: String,
    /// Whether the worker completed and found no errors.
    pub passed: bool,
    /// Mismatches found by this worker.
    pub errors: usize,
    /// Bytes tested by this worker.
    pub bytes_tested: usize,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Worker-level failure (allocation failure, panic), if any.
    pub failure: Option<String>,
    /// Full test result, when the worker ran.
    pub result: Option<dimmscope_core::TestRunResult>,
}

/// Errors from multi-worker runs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DistributedError {
    /// Invalid configuration.
    #[error("invalid configuration: {0}")]
    Config(String),
    /// A worker failed before producing a result.
    #[error("worker error: {0}")]
    Worker(String),
}
