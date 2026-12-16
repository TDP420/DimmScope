//! Error types and fault classification for DimmScope.

use alloc::string::String;
use core::fmt;
use serde::{Deserialize, Serialize};

/// Severity levels for test results and errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Severity {
    /// Minor issue, likely not critical.
    #[default]
    Minor,
    /// Moderate issue, may warrant investigation.
    Moderate,
    /// Serious issue, likely indicates a problem.
    Serious,
    /// Critical failure: the memory returned data that was never written.
    Critical,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Severity::Minor => "Minor",
            Severity::Moderate => "Moderate",
            Severity::Serious => "Serious",
            Severity::Critical => "Critical",
        };
        f.write_str(s)
    }
}

/// Broad class of an issue found during testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ErrorClass {
    /// Data read back did not match what was written.
    #[default]
    Corruption,
    /// Timing-related issues (latency, cache coherency).
    Timing,
    /// Addressing / decoder fault (one location maps onto another).
    Hardware,
    /// Configuration or parameter issues.
    Configuration,
    /// Unknown or unclassified.
    Unknown,
}

impl fmt::Display for ErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ErrorClass::Corruption => "Corruption",
            ErrorClass::Timing => "Timing",
            ErrorClass::Hardware => "Hardware",
            ErrorClass::Configuration => "Configuration",
            ErrorClass::Unknown => "Unknown",
        };
        f.write_str(s)
    }
}

/// Classification of a single memory fault at a given word index.
///
/// Classification is a best-effort reading of one observation: a single
/// mismatch cannot always distinguish a permanently stuck bit from a
/// transient flip, so treat it as a hint for diagnosis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FaultClassification {
    /// One or more bits read as 0 where 1 was written (and none flipped the other way).
    StuckAt0,
    /// One or more bits read as 1 where 0 was written (and none flipped the other way).
    StuckAt1,
    /// Coupling fault: the value at this word was disturbed by a write elsewhere.
    CouplingFault {
        /// Word index of the location believed to influence this one.
        partner_address: usize,
    },
    /// Address aliasing: this word holds the value written to another word.
    AddressAliasing {
        /// Word index whose value appeared here.
        aliased_to: usize,
    },
    /// Bits flipped in both directions, or the fault could not be classified.
    #[default]
    Unknown,
}

impl FaultClassification {
    /// Classify a mismatch purely from the expected and observed values.
    pub fn from_values(expected: u64, actual: u64) -> Self {
        let dropped = expected & !actual; // 1 -> 0
        let raised = !expected & actual; // 0 -> 1
        match (dropped != 0, raised != 0) {
            (true, false) => FaultClassification::StuckAt0,
            (false, true) => FaultClassification::StuckAt1,
            _ => FaultClassification::Unknown,
        }
    }

    /// The broad [`ErrorClass`] this fault belongs to.
    pub fn error_class(&self) -> ErrorClass {
        match self {
            FaultClassification::AddressAliasing { .. } => ErrorClass::Hardware,
            _ => ErrorClass::Corruption,
        }
    }
}

impl fmt::Display for FaultClassification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FaultClassification::StuckAt0 => write!(f, "StuckAt0"),
            FaultClassification::StuckAt1 => write!(f, "StuckAt1"),
            FaultClassification::CouplingFault { partner_address } => {
                write!(f, "CouplingFault(partner=0x{partner_address:x})")
            }
            FaultClassification::AddressAliasing { aliased_to } => {
                write!(f, "AddressAliasing(aliased_to=0x{aliased_to:x})")
            }
            FaultClassification::Unknown => write!(f, "Unknown"),
        }
    }
}

/// Error type shared by the DimmScope crates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DimmScopeError {
    /// Memory allocation failed.
    AllocFailed(String),
    /// Memory lock failed.
    LockFailed(String),
    /// Hugepage allocation failed.
    HugepageFailed(String),
    /// SPD (Serial Presence Detect) read failed.
    SpdFailed(String),
    /// Sensor read failed.
    SensorFailed(String),
    /// Test algorithm error.
    AlgorithmError(String),
    /// Configuration error.
    ConfigError(String),
    /// I/O error.
    IoError(String),
}

impl fmt::Display for DimmScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DimmScopeError::AllocFailed(s) => write!(f, "memory allocation failed: {s}"),
            DimmScopeError::LockFailed(s) => write!(f, "memory lock failed: {s}"),
            DimmScopeError::HugepageFailed(s) => write!(f, "hugepage allocation failed: {s}"),
            DimmScopeError::SpdFailed(s) => write!(f, "SPD read failed: {s}"),
            DimmScopeError::SensorFailed(s) => write!(f, "sensor read failed: {s}"),
            DimmScopeError::AlgorithmError(s) => write!(f, "test algorithm error: {s}"),
            DimmScopeError::ConfigError(s) => write!(f, "configuration error: {s}"),
            DimmScopeError::IoError(s) => write!(f, "I/O error: {s}"),
        }
    }
}

impl core::error::Error for DimmScopeError {}

/// Result type for DimmScope operations: `Result<T, DimmScopeError>`.
pub type TestResult<T> = Result<T, DimmScopeError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_from_values() {
        assert_eq!(
            FaultClassification::from_values(0b11, 0b01),
            FaultClassification::StuckAt0
        );
        assert_eq!(
            FaultClassification::from_values(0b00, 0b10),
            FaultClassification::StuckAt1
        );
        assert_eq!(
            FaultClassification::from_values(0b01, 0b10),
            FaultClassification::Unknown
        );
    }
}
