//! Aggregated results of a memory test run.

use crate::algorithms::{PatternResult, TestError};
use crate::errors::{ErrorClass, Severity};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use serde::{Deserialize, Serialize};

/// Summary of one execution of one pattern during a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PatternSummary {
    /// Zero-based pass index this execution belongs to.
    pub pass: usize,
    /// Pattern name.
    pub pattern: String,
    /// Whether the pattern found no errors.
    pub passed: bool,
    /// Total number of mismatches found (may exceed `errors.len()`).
    pub error_count: usize,
    /// Wall-clock duration in milliseconds (0 when not measured).
    pub duration_ms: u64,
    /// The first recorded errors (capped, see [`crate::MAX_RECORDED_ERRORS`]).
    pub errors: Vec<TestError>,
    /// When the execution started, in milliseconds since the run started.
    #[serde(default)]
    pub started_ms: u64,
    /// Highest temperature (°C) any sensor reported when the execution
    /// finished, if the host can read sensors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<f32>,
}

/// Overall result of a memory test run (one or more patterns, one or more passes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestRunResult {
    /// Whether every pattern execution passed.
    pub overall_passed: bool,
    /// Number of complete passes over the pattern list.
    pub passes_completed: usize,
    /// Number of pattern executions.
    pub patterns_run: usize,
    /// Number of pattern executions that found errors.
    pub patterns_failed: usize,
    /// Total mismatches found across all executions.
    pub total_errors: usize,
    /// Errors grouped by severity.
    pub errors_by_severity: Vec<SeveritySummary>,
    /// Errors grouped by class.
    pub errors_by_class: Vec<ErrorClassSummary>,
    /// Per-execution summaries, in execution order.
    pub pattern_results: Vec<PatternSummary>,
    /// Time taken for the entire run in milliseconds (0 when not measured).
    pub total_duration_ms: u64,
    /// Memory size tested, in bytes.
    pub memory_size_bytes: usize,
}

impl TestRunResult {
    /// Create an empty result for a buffer of `memory_size_bytes`.
    pub fn new(memory_size_bytes: usize) -> Self {
        Self {
            overall_passed: true,
            passes_completed: 0,
            patterns_run: 0,
            patterns_failed: 0,
            total_errors: 0,
            errors_by_severity: Vec::new(),
            errors_by_class: Vec::new(),
            pattern_results: Vec::new(),
            total_duration_ms: 0,
            memory_size_bytes,
        }
    }

    /// Record one pattern execution.
    pub fn record(&mut self, pass: usize, pattern: &str, result: PatternResult) {
        self.patterns_run += 1;
        self.total_errors += result.error_count;
        if !result.passed {
            self.overall_passed = false;
            self.patterns_failed += 1;
        }
        // Counts per class/severity come from the recorded sample; any
        // unrecorded overflow is attributed to Critical corruption.
        let mut recorded = 0usize;
        for e in &result.errors {
            self.add_severity(e.severity, 1);
            self.add_error_class(e.classification.error_class(), 1);
            recorded += 1;
        }
        let overflow = result.error_count.saturating_sub(recorded);
        if overflow > 0 {
            self.add_severity(Severity::Critical, overflow);
            self.add_error_class(ErrorClass::Corruption, overflow);
        }
        self.pattern_results.push(PatternSummary {
            pass,
            pattern: String::from(pattern),
            passed: result.passed,
            error_count: result.error_count,
            duration_ms: result.duration_ms,
            errors: result.errors,
            started_ms: 0,
            temperature_c: None,
        });
    }

    /// Add `count` errors of the given severity.
    pub fn add_severity(&mut self, severity: Severity, count: usize) {
        match self
            .errors_by_severity
            .iter_mut()
            .find(|s| s.severity == severity)
        {
            Some(existing) => existing.count += count,
            None => self
                .errors_by_severity
                .push(SeveritySummary { severity, count }),
        }
    }

    /// Add `count` errors of the given class.
    pub fn add_error_class(&mut self, error_class: ErrorClass, count: usize) {
        match self
            .errors_by_class
            .iter_mut()
            .find(|s| s.error_class == error_class)
        {
            Some(existing) => existing.count += count,
            None => self
                .errors_by_class
                .push(ErrorClassSummary { error_class, count }),
        }
    }

    /// Set the total duration of the run.
    pub fn set_duration(&mut self, ms: u64) {
        self.total_duration_ms = ms;
    }

    /// Iterate over every recorded error with the pattern that found it.
    pub fn recorded_errors(&self) -> impl Iterator<Item = (&PatternSummary, &TestError)> {
        self.pattern_results
            .iter()
            .flat_map(|p| p.errors.iter().map(move |e| (p, e)))
    }
}

/// Number of errors at one severity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeveritySummary {
    /// The severity level.
    pub severity: Severity,
    /// Number of errors at this severity.
    pub count: usize,
}

impl fmt::Display for SeveritySummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.severity, self.count)
    }
}

/// Number of errors in one class.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorClassSummary {
    /// The error class.
    pub error_class: ErrorClass,
    /// Number of errors in this class.
    pub count: usize,
}

impl fmt::Display for ErrorClassSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.error_class, self.count)
    }
}
