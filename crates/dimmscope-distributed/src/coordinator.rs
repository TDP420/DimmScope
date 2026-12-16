//! Coordinator: starts workers on threads and aggregates their results.

use crate::worker::{Worker, WorkerConfig};
use crate::{DistributedError, DistributedTestResult, NodeResult};
use serde::{Deserialize, Serialize};
use std::time::Instant;
use tracing::{info, warn};

/// Configuration for a multi-worker run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorConfig {
    /// Number of workers.
    pub num_workers: usize,
    /// Template for each worker; `node_id` is replaced with `worker-N` and
    /// the seed is varied per worker.
    pub worker: WorkerConfig,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            num_workers: 4,
            worker: WorkerConfig::default(),
        }
    }
}

/// Runs workers and aggregates their results.
#[derive(Debug, Clone)]
pub struct Coordinator {
    config: CoordinatorConfig,
}

impl Coordinator {
    /// Create a coordinator.
    pub fn new(config: CoordinatorConfig) -> Self {
        Self { config }
    }

    /// The per-worker configurations this coordinator will run.
    pub fn worker_configs(&self) -> Vec<WorkerConfig> {
        (0..self.config.num_workers)
            .map(|i| WorkerConfig {
                node_id: format!("worker-{i}"),
                seed: self.config.worker.seed.wrapping_add(i as u64),
                ..self.config.worker.clone()
            })
            .collect()
    }

    /// Run all workers to completion and aggregate the results.
    ///
    /// Configuration errors are returned before any worker starts. A worker
    /// that fails at runtime (allocation failure, panic) is reported as a
    /// failed node rather than aborting the run.
    pub fn run(&self) -> Result<DistributedTestResult, DistributedError> {
        if self.config.num_workers == 0 {
            return Err(DistributedError::Config(
                "num_workers must be at least 1".into(),
            ));
        }
        // Validate patterns once, up front.
        self.config.worker.build_patterns()?;

        let configs = self.worker_configs();
        info!(workers = configs.len(), "starting multi-worker run");
        let start = Instant::now();

        let node_results: Vec<NodeResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = configs
                .into_iter()
                .map(|cfg| {
                    let id = cfg.node_id.clone();
                    let handle = std::thread::Builder::new()
                        .name(id.clone())
                        .spawn_scoped(scope, move || Worker::new(cfg).run());
                    (id, handle)
                })
                .collect();
            handles
                .into_iter()
                .map(|(id, handle)| {
                    let outcome = match handle {
                        Err(e) => Err(format!("could not start thread: {e}")),
                        Ok(h) => match h.join() {
                            Ok(Ok(r)) => Ok(r),
                            Ok(Err(e)) => Err(e.to_string()),
                            Err(_) => Err("worker panicked".into()),
                        },
                    };
                    outcome.unwrap_or_else(|failure| {
                        warn!(worker = %id, %failure, "worker failed");
                        NodeResult {
                            node_id: id,
                            passed: false,
                            errors: 0,
                            bytes_tested: 0,
                            duration_ms: 0,
                            failure: Some(failure),
                            result: None,
                        }
                    })
                })
                .collect()
        });

        let nodes_passed = node_results.iter().filter(|n| n.passed).count();
        let nodes_failed = node_results.len() - nodes_passed;
        let total_errors = node_results.iter().map(|n| n.errors).sum();
        Ok(DistributedTestResult {
            all_passed: nodes_failed == 0,
            nodes_passed,
            nodes_failed,
            total_errors,
            duration_ms: start.elapsed().as_millis() as u64,
            node_results,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_all_workers() {
        let c = Coordinator::new(CoordinatorConfig {
            num_workers: 3,
            worker: WorkerConfig {
                bytes: 512 * 1024,
                patterns: vec!["march-c-".into(), "random".into()],
                ..WorkerConfig::default()
            },
        });
        let r = c.run().unwrap();
        assert!(r.all_passed);
        assert_eq!(r.nodes_passed, 3);
        assert_eq!(r.node_results.len(), 3);
        let ids: Vec<_> = r.node_results.iter().map(|n| n.node_id.as_str()).collect();
        assert_eq!(ids, ["worker-0", "worker-1", "worker-2"]);
        let json = serde_json::to_string(&r).unwrap();
        let back: DistributedTestResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn rejects_bad_config_before_starting() {
        let c = Coordinator::new(CoordinatorConfig {
            num_workers: 0,
            ..CoordinatorConfig::default()
        });
        assert!(c.run().is_err());
        let c = Coordinator::new(CoordinatorConfig {
            num_workers: 2,
            worker: WorkerConfig {
                patterns: vec!["bogus".into()],
                ..WorkerConfig::default()
            },
        });
        assert!(matches!(c.run(), Err(DistributedError::Config(_))));
    }

    #[test]
    fn allocation_failure_is_reported_per_worker() {
        let c = Coordinator::new(CoordinatorConfig {
            num_workers: 1,
            worker: WorkerConfig {
                bytes: 4, // below the 8-byte minimum
                ..WorkerConfig::default()
            },
        });
        let r = c.run().unwrap();
        assert!(!r.all_passed);
        assert!(r.node_results[0].failure.is_some());
    }
}
