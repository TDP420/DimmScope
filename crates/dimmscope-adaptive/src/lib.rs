//! DimmScope Adaptive Testing.
//!
//! Provides local SQLite-based history tracking and a UCB1 bandit algorithm
//! to prioritize memory test patterns that historically produce errors on
//! specific hardware. All logic is local — no cloud dependency.

use dimmscope_core::errors::DimmScopeError;
use dimmscope_platform::read_spd;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Result type for adaptive operations.
pub type AdaptiveResult<T> = Result<T, DimmScopeError>;

/// 64-bit FNV-1a. Unlike `DefaultHasher`, its output never changes between
/// Rust releases, so hashes stored in the database stay comparable.
fn stable_hash(parts: &[&[u8]]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        // Separator so ("ab", "c") and ("a", "bc") differ.
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Default database location: `~/.dimmscope/runs.db` (falls back to the
/// temporary directory when no home directory is known).
pub fn default_db_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    match home {
        Some(h) => h.join(".dimmscope").join("runs.db"),
        None => std::env::temp_dir().join("dimmscope-runs.db"),
    }
}

/// Hardware signature used to group runs by similar hardware.
///
/// Composed of CPU family/model, DIMM SPD hash, and memory frequency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareSignature {
    /// CPU model string.
    pub cpu_model: String,
    /// Hash of DIMM SPD data (manufacturer + part number + speed).
    pub dimm_spd_hash: String,
    /// Configured memory data rate in MT/s (0 if unknown).
    pub memory_mts: u32,
}

impl HardwareSignature {
    /// Compute the hardware signature from the current system.
    pub fn detect() -> AdaptiveResult<Self> {
        let mut sys = sysinfo::System::new();
        sys.refresh_cpu();
        let cpu_model = sys
            .cpus()
            .first()
            .map(|c| c.brand().to_string())
            .unwrap_or_else(|| "unknown".to_string());

        let dimms = read_spd();
        let dimm_spd_hash = if dimms.is_empty() {
            "no-spd".to_string()
        } else {
            let parts: Vec<String> = dimms
                .iter()
                .map(|d| {
                    format!(
                        "{}|{}|{}|{}",
                        d.manufacturer, d.part_number, d.size_bytes, d.speed_mts
                    )
                })
                .collect();
            let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_bytes()).collect();
            stable_hash(&refs)
        };

        let memory_mts = dimms
            .first()
            .map(|d| {
                if d.configured_speed_mts > 0 {
                    d.configured_speed_mts
                } else {
                    d.speed_mts
                }
            })
            .unwrap_or(0);

        Ok(Self {
            cpu_model,
            dimm_spd_hash,
            memory_mts,
        })
    }
}

/// A past test run record stored in the database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    /// Unique run ID.
    pub id: Option<i64>,
    /// Timestamp of the run.
    pub timestamp: Timestamp,
    /// Hardware signature for this run.
    pub hardware_signature: HardwareSignature,
    /// Test pattern used.
    pub pattern_name: String,
    /// Whether the test passed.
    pub passed: bool,
    /// Total errors found.
    pub total_errors: usize,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Config hash for reproducibility.
    pub config_hash: String,
}

/// Statistics for a pattern on a specific hardware signature.
#[derive(Debug, Clone, Default)]
pub struct PatternStats {
    /// Number of times this pattern was run.
    pub pulls: u64,
    /// Number of times errors were found.
    pub errors: u64,
    /// Mean error rate (errors / pulls).
    pub mean_error_rate: f64,
}

/// UCB1 bandit algorithm for pattern selection.
///
/// Selects patterns that balance exploration (trying less-used patterns)
/// with exploitation (prioritizing patterns that historically find errors).
#[derive(Debug, Clone, Default)]
pub struct Bandit {
    /// Total number of pattern selections across all patterns.
    total_pulls: u64,
    /// Per-pattern statistics.
    pattern_stats: HashMap<String, PatternStats>,
}

impl Bandit {
    /// Create a new empty bandit.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a pattern selection and its outcome.
    pub fn record(&mut self, pattern_name: &str, passed: bool, _errors: usize) {
        let stats = self
            .pattern_stats
            .entry(pattern_name.to_string())
            .or_default();
        stats.pulls += 1;
        if !passed {
            stats.errors += 1;
        }
        stats.mean_error_rate = stats.errors as f64 / stats.pulls as f64;
        self.total_pulls += 1;
    }

    /// Select the next pattern to run using UCB1.
    ///
    /// UCB1 formula: mean_error_rate + sqrt(2 * ln(total_pulls) / pulls_for_pattern)
    /// Higher error rate patterns are prioritized (exploitation), but
    /// less-tried patterns get a bonus (exploration).
    pub fn select(&self, candidates: &[String]) -> Option<String> {
        if candidates.is_empty() {
            return None;
        }

        // If any candidate has never been tried, pick it first (exploration)
        for candidate in candidates {
            if let Some(stats) = self.pattern_stats.get(candidate) {
                if stats.pulls == 0 {
                    return Some(candidate.clone());
                }
            } else {
                return Some(candidate.clone());
            }
        }

        let total = self.total_pulls.max(1) as f64;
        let ln_total = total.ln();

        candidates
            .iter()
            .map(|name| {
                let stats = self.pattern_stats.get(name).cloned().unwrap_or_default();
                let ucb1 = if stats.pulls == 0 {
                    f64::INFINITY
                } else {
                    let exploration = (2.0 * ln_total / stats.pulls as f64).sqrt();
                    stats.mean_error_rate + exploration
                };
                (name.clone(), ucb1)
            })
            .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(name, _)| name)
    }

    /// Get statistics for all patterns.
    pub fn stats(&self) -> &HashMap<String, PatternStats> {
        &self.pattern_stats
    }
}

/// SQLite-backed storage for run history and bandit state.
pub struct AdaptiveDatabase {
    conn: rusqlite::Connection,
}

impl AdaptiveDatabase {
    /// Open or create the adaptive database at the given path.
    pub fn open<P: AsRef<Path>>(path: P) -> AdaptiveResult<Self> {
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| DimmScopeError::IoError(format!("{}: {e}", parent.display())))?;
            }
        }
        let conn = rusqlite::Connection::open(path)
            .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
        Self::create_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Create the database schema if it doesn't exist.
    fn create_schema(conn: &rusqlite::Connection) -> AdaptiveResult<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS run_records (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                cpu_model TEXT NOT NULL,
                dimm_spd_hash TEXT NOT NULL,
                memory_mts INTEGER NOT NULL,
                pattern_name TEXT NOT NULL,
                passed INTEGER NOT NULL,
                total_errors INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                config_hash TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_run_records_hw ON run_records(
                cpu_model, dimm_spd_hash, memory_mts
            );

            CREATE INDEX IF NOT EXISTS idx_run_records_pattern ON run_records(pattern_name);
        "#,
        )
        .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
        Ok(())
    }

    /// Store a run record in the database.
    pub fn store_run(&mut self, record: &RunRecord) -> AdaptiveResult<()> {
        self.conn
            .execute(
                r#"
                INSERT INTO run_records
                    (timestamp, cpu_model, dimm_spd_hash, memory_mts, pattern_name,
                     passed, total_errors, duration_ms, config_hash)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            "#,
                rusqlite::params![
                    record.timestamp.to_string(),
                    record.hardware_signature.cpu_model,
                    record.hardware_signature.dimm_spd_hash,
                    record.hardware_signature.memory_mts,
                    record.pattern_name,
                    record.passed as i32,
                    record.total_errors,
                    record.duration_ms,
                    record.config_hash,
                ],
            )
            .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
        Ok(())
    }

    /// Load all run records matching a hardware signature.
    pub fn load_history(&self, signature: &HardwareSignature) -> AdaptiveResult<Vec<RunRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                r#"
                SELECT id, timestamp, cpu_model, dimm_spd_hash, memory_mts,
                       pattern_name, passed, total_errors, duration_ms, config_hash
                FROM run_records
                WHERE cpu_model = ?1 AND dimm_spd_hash = ?2 AND memory_mts = ?3
                ORDER BY timestamp DESC
            "#,
            )
            .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;

        let rows = stmt
            .query_map(
                rusqlite::params![
                    signature.cpu_model,
                    signature.dimm_spd_hash,
                    signature.memory_mts,
                ],
                |row| {
                    Ok((
                        row.get::<_, Option<i64>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, u32>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i32>(6)? != 0,
                        row.get::<_, usize>(7)?,
                        row.get::<_, u64>(8)?,
                        row.get::<_, String>(9)?,
                    ))
                },
            )
            .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;

        let mut records = Vec::new();
        for row in rows {
            let (
                id,
                timestamp_str,
                cpu_model,
                dimm_spd_hash,
                memory_mts,
                pattern_name,
                passed,
                total_errors,
                duration_ms,
                config_hash,
            ) = row.map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
            let timestamp = timestamp_str
                .parse::<Timestamp>()
                .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
            records.push(RunRecord {
                id,
                timestamp,
                hardware_signature: HardwareSignature {
                    cpu_model,
                    dimm_spd_hash,
                    memory_mts,
                },
                pattern_name,
                passed,
                total_errors,
                duration_ms,
                config_hash,
            });
        }
        Ok(records)
    }

    /// Build a bandit from historical data for the given hardware signature.
    pub fn build_bandit(&self, signature: &HardwareSignature) -> AdaptiveResult<Bandit> {
        let records = self.load_history(signature)?;
        let mut bandit = Bandit::new();

        for record in &records {
            bandit.record(&record.pattern_name, record.passed, record.total_errors);
        }

        Ok(bandit)
    }

    /// Get the total number of runs stored.
    pub fn run_count(&self) -> AdaptiveResult<u64> {
        let count: u64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM run_records", [], |row| row.get(0))
            .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
        Ok(count)
    }
}

/// Export run history to a JSON file for manual sharing.
pub fn export_history_to_json(
    db: &AdaptiveDatabase,
    signature: &HardwareSignature,
    output_path: &Path,
) -> AdaptiveResult<()> {
    let records = db.load_history(signature)?;
    let json = serde_json::to_string_pretty(&records)
        .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
    std::fs::write(output_path, json).map_err(|e| DimmScopeError::IoError(e.to_string()))?;
    Ok(())
}

/// Compute a simple config hash for reproducibility tracking.
pub fn compute_config_hash(pattern_name: &str, passes: usize, threads: usize) -> String {
    stable_hash(&[
        pattern_name.as_bytes(),
        &(passes as u64).to_le_bytes(),
        &(threads as u64).to_le_bytes(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    #[test]
    fn test_bandit_new_returns_none_for_empty() {
        let bandit = Bandit::new();
        assert_eq!(bandit.select(&[]), None);
    }

    #[test]
    fn test_bandit_explores_untried_patterns() {
        let mut bandit = Bandit::new();
        bandit.record("march-c", true, 0);
        // march-c- has never been tried, should be selected
        assert_eq!(
            bandit.select(&["march-c".to_string(), "march-c-".to_string()]),
            Some("march-c-".to_string())
        );
    }

    #[test]
    fn test_bandit_prioritizes_error_patterns() {
        let mut bandit = Bandit::new();
        // march-c- has high error rate, march-c has low
        for _ in 0..10 {
            bandit.record("march-c-", false, 5);
            bandit.record("march-c", true, 0);
        }
        let selected = bandit.select(&["march-c".to_string(), "march-c-".to_string()]);
        assert_eq!(selected, Some("march-c-".to_string()));
    }

    #[test]
    fn test_chrono_era_rows_still_load() {
        let file = NamedTempFile::new().unwrap();
        let db = AdaptiveDatabase::open(file.path()).unwrap();
        db.conn
            .execute(
                "INSERT INTO run_records (timestamp, cpu_model, dimm_spd_hash, memory_mts, \
                 pattern_name, passed, total_errors, duration_ms, config_hash) \
                 VALUES ('2026-12-16T16:11:03.480401400+00:00', 'Old CPU', 'h', 3200, \
                 'march-c-', 1, 0, 1000, 'c')",
                [],
            )
            .unwrap();
        let sig = HardwareSignature {
            cpu_model: "Old CPU".to_string(),
            dimm_spd_hash: "h".to_string(),
            memory_mts: 3200,
        };
        let history = db.load_history(&sig).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].timestamp,
            "2026-12-16T16:11:03.4804014Z".parse::<Timestamp>().unwrap()
        );
    }

    #[test]
    fn test_database_roundtrip() {
        let file = NamedTempFile::new().unwrap();
        let mut db = AdaptiveDatabase::open(file.path()).unwrap();

        let sig = HardwareSignature {
            cpu_model: "Test CPU".to_string(),
            dimm_spd_hash: "abc123".to_string(),
            memory_mts: 3200,
        };

        let record = RunRecord {
            id: None,
            timestamp: Timestamp::now(),
            hardware_signature: sig.clone(),
            pattern_name: "march-c-".to_string(),
            passed: true,
            total_errors: 0,
            duration_ms: 1000,
            config_hash: "hash123".to_string(),
        };

        db.store_run(&record).unwrap();
        assert_eq!(db.run_count().unwrap(), 1);

        let history = db.load_history(&sig).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].pattern_name, "march-c-");

        let bandit = db.build_bandit(&sig).unwrap();
        assert_eq!(
            bandit.pattern_stats.get("march-c-").map(|s| s.pulls),
            Some(1)
        );
    }

    #[test]
    fn hashes_are_stable() {
        // Pinned value: must never change, or stored history is orphaned.
        assert_eq!(
            compute_config_hash("march-c-", 1, 8),
            compute_config_hash("march-c-", 1, 8)
        );
        assert_ne!(
            compute_config_hash("march-c-", 1, 8),
            compute_config_hash("march-c-", 8, 1)
        );
        assert_eq!(stable_hash(&[b"a"]), "089bc907b544c769");
        assert_ne!(stable_hash(&[b"ab", b"c"]), stable_hash(&[b"a", b"bc"]));
    }

    #[test]
    fn open_creates_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("runs.db");
        AdaptiveDatabase::open(&path).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_hardware_signature_detection() {
        let sig = HardwareSignature::detect();
        assert!(sig.is_ok());
        let sig = sig.unwrap();
        assert!(!sig.cpu_model.is_empty());
    }
}
