//! TOML configuration files.
//!
//! ```toml
//! [run]
//! duration = 300       # minimum seconds, or "30m" / "8h" (0 = no minimum)
//! passes = 2           # minimum passes over the pattern list
//! threads = 0          # 0 = every logical CPU
//! pin_threads = true   # pin workers to CPUs, rotating every pass
//! bit_fade_secs = 60   # idle time per bit-fade phase
//! stop_on_error = true
//! cache_bypass = false # optional
//! seed = 12345         # optional, for the random pattern
//!
//! [memory]
//! size = "1G"          # bytes with K/M/G/T suffix, "75%", or "0" (= 90% of available)
//! hugepages = true
//! lock = true
//!
//! [patterns]           # pattern = weight; higher runs earlier, 0 disables
//! march-c- = 5
//! checkerboard = 2
//!
//! [patterns.custom]    # optional user pattern file (see dimmscope-plugins)
//! enabled = false
//! path = "my-pattern.toml"   # relative to this config file
//! ```

use crate::size::{parse_duration, parse_size, MemorySize, MAX_DURATION_SECS};
use dimmscope_core::{canonical_pattern_id, DimmScopeError, BUILTIN_PATTERNS};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Names of extra patterns provided by `dimmscope-plugins` built-ins.
pub const PLUGIN_BUILTIN_PATTERNS: &[&str] = &["bit-rotation"];

/// `[run]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RunSection {
    /// Minimum duration (0 = none): seconds, or a string such as `"8h"`.
    pub duration: DurationValue,
    /// Minimum passes.
    pub passes: Option<usize>,
    /// Threads (0 = every logical CPU).
    pub threads: usize,
    /// Stop on first error.
    pub stop_on_error: Option<bool>,
    /// Non-temporal stores.
    pub cache_bypass: Option<bool>,
    /// Random seed.
    pub seed: Option<u64>,
    /// Pin worker threads to CPUs.
    pub pin_threads: Option<bool>,
    /// Idle time per bit-fade phase in seconds.
    pub bit_fade_secs: Option<u64>,
}

/// A duration given as integer seconds or as a string like `"1h30m"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum DurationValue {
    /// No duration given.
    #[default]
    #[serde(skip)]
    None,
    /// Seconds.
    Seconds(u64),
    /// Text with units.
    Text(String),
}

impl DurationValue {
    /// The duration in seconds (0 = none).
    pub fn seconds(&self) -> Result<u64, DimmScopeError> {
        match self {
            DurationValue::None => Ok(0),
            DurationValue::Seconds(s) => Ok(*s),
            DurationValue::Text(t) => parse_duration(t),
        }
    }
}

/// `[memory]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MemorySection {
    /// Size string (see [`parse_size`]).
    pub size: Option<String>,
    /// Use hugepages.
    pub hugepages: Option<bool>,
    /// Lock memory.
    pub lock: Option<bool>,
}

/// `[patterns.custom]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CustomSection {
    /// Whether to run the custom pattern.
    pub enabled: bool,
    /// Path to a pattern TOML file, relative to the config file.
    pub path: String,
}

/// A weighted pattern from the `[patterns]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternEntry {
    /// Canonical pattern id.
    pub id: String,
    /// Weight (> 0).
    pub weight: u32,
}

/// A parsed configuration file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileConfig {
    /// `[run]`.
    pub run: RunSection,
    /// `[memory]`.
    pub memory: MemorySection,
    /// Enabled patterns, highest weight first.
    pub patterns: Vec<PatternEntry>,
    /// `[patterns.custom]`.
    pub custom: CustomSection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    run: RunSection,
    #[serde(default)]
    memory: MemorySection,
    #[serde(default)]
    patterns: toml::Table,
}

fn known_id(key: &str) -> Option<String> {
    if let Some(id) = canonical_pattern_id(key) {
        return Some(id.to_string());
    }
    let lower = key.trim().to_ascii_lowercase();
    PLUGIN_BUILTIN_PATTERNS
        .iter()
        .find(|p| **p == lower)
        .map(|p| p.to_string())
}

fn order_of(id: &str) -> usize {
    BUILTIN_PATTERNS
        .iter()
        .chain(PLUGIN_BUILTIN_PATTERNS)
        .position(|p| *p == id)
        .unwrap_or(usize::MAX)
}

/// Parse and validate configuration text. Never panics on any input.
pub fn parse_config(text: &str) -> Result<FileConfig, DimmScopeError> {
    let err = |m: String| DimmScopeError::ConfigError(m);
    let raw: RawConfig = toml::from_str(text).map_err(|e| err(format!("invalid config: {e}")))?;

    let mut patterns = Vec::new();
    let mut custom = CustomSection::default();
    for (key, value) in &raw.patterns {
        if key == "custom" {
            custom = value
                .clone()
                .try_into()
                .map_err(|e| err(format!("[patterns.custom]: {e}")))?;
            continue;
        }
        let id = known_id(key).ok_or_else(|| {
            err(format!(
                "[patterns]: unknown pattern '{key}' (known: {}, {})",
                BUILTIN_PATTERNS.join(", "),
                PLUGIN_BUILTIN_PATTERNS.join(", ")
            ))
        })?;
        let weight = match value {
            toml::Value::Integer(w) if (0..=u32::MAX as i64).contains(w) => *w as u32,
            other => {
                return Err(err(format!(
                    "[patterns]: weight for '{key}' must be a non-negative integer, got {other}"
                )))
            }
        };
        if patterns.iter().any(|p: &PatternEntry| p.id == id) {
            return Err(err(format!("[patterns]: '{key}' is listed twice")));
        }
        if weight > 0 {
            patterns.push(PatternEntry { id, weight });
        }
    }
    patterns.sort_by(|a, b| {
        b.weight
            .cmp(&a.weight)
            .then(order_of(&a.id).cmp(&order_of(&b.id)))
    });

    let cfg = FileConfig {
        run: raw.run,
        memory: raw.memory,
        patterns,
        custom,
    };
    cfg.validate()?;
    Ok(cfg)
}

impl FileConfig {
    /// Read and parse a configuration file.
    pub fn load(path: &Path) -> Result<Self, DimmScopeError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| DimmScopeError::IoError(format!("{}: {e}", path.display())))?;
        parse_config(&text).map_err(|e| match e {
            DimmScopeError::ConfigError(m) => {
                DimmScopeError::ConfigError(format!("{}: {m}", path.display()))
            }
            other => other,
        })
    }

    /// Check value ranges and cross-field rules.
    pub fn validate(&self) -> Result<(), DimmScopeError> {
        let err = |m: &str| Err(DimmScopeError::ConfigError(m.to_string()));
        if self.run.passes == Some(0) {
            return err("[run] passes must be at least 1");
        }
        if self.run.threads > 4096 {
            return err("[run] threads must be at most 4096");
        }
        let duration = self
            .run
            .duration
            .seconds()
            .map_err(|e| DimmScopeError::ConfigError(format!("[run] {e}")))?;
        if duration > MAX_DURATION_SECS {
            return err("[run] duration must be at most 30 days");
        }
        if self.run.bit_fade_secs.is_some_and(|b| b > 3600) {
            return err("[run] bit_fade_secs must be at most 3600");
        }
        if let Some(s) = &self.memory.size {
            parse_size(s)?;
        }
        if self.custom.enabled && self.custom.path.trim().is_empty() {
            return err("[patterns.custom] path must be set when enabled = true");
        }
        Ok(())
    }

    /// Requested memory size, if configured.
    pub fn memory_size(&self) -> Result<Option<MemorySize>, DimmScopeError> {
        self.memory.size.as_deref().map(parse_size).transpose()
    }

    /// Enabled pattern ids, highest weight first.
    pub fn pattern_ids(&self) -> Vec<String> {
        self.patterns.iter().map(|p| p.id.clone()).collect()
    }

    /// The custom pattern file, resolved relative to `config_dir`.
    pub fn custom_pattern_path(&self, config_dir: &Path) -> Option<PathBuf> {
        if !self.custom.enabled {
            return None;
        }
        let p = Path::new(self.custom.path.trim());
        Some(if p.is_absolute() {
            p.to_path_buf()
        } else {
            config_dir.join(p)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: &[(&str, &str)] = &[
        ("default", include_str!("../../../configs/default.toml")),
        ("quick", include_str!("../../../configs/quick.toml")),
        ("karhu", include_str!("../../../configs/karhu.toml")),
        ("overclock", include_str!("../../../configs/overclock.toml")),
        (
            "anta777-extreme",
            include_str!("../../../configs/anta777-extreme.toml"),
        ),
    ];

    #[test]
    fn shipped_configs_are_valid() {
        for (name, text) in SHIPPED {
            let c = parse_config(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!c.patterns.is_empty(), "{name}");
            assert!(c.memory_size().unwrap().is_some(), "{name}");
        }
    }

    #[test]
    fn patterns_sorted_by_weight_then_registry_order() {
        let c = parse_config(
            "[patterns]\ncheckerboard = 2\nmarch-c = 5\naoa = 2\nrandom = 0\nbit-rotation = 9",
        )
        .unwrap();
        assert_eq!(
            c.pattern_ids(),
            ["bit-rotation", "march-c", "checkerboard", "aoa"]
        );
    }

    #[test]
    fn durations_accept_numbers_and_units() {
        let c = parse_config("[run]\nduration = \"1h30m\"\npin_threads = false").unwrap();
        assert_eq!(c.run.duration.seconds().unwrap(), 5400);
        assert_eq!(c.run.pin_threads, Some(false));
        let c = parse_config("[run]\nduration = 120").unwrap();
        assert_eq!(c.run.duration.seconds().unwrap(), 120);
        assert_eq!(parse_config("").unwrap().run.duration.seconds().unwrap(), 0);
    }

    #[test]
    fn empty_config_is_valid() {
        let c = parse_config("").unwrap();
        assert!(c.patterns.is_empty());
        assert_eq!(c.memory_size().unwrap(), None);
    }

    #[test]
    fn rejects_invalid_configs() {
        for bad in [
            "[run]\npasses = 0",
            "[run]\nbogus = 1",
            "[run]\nthreads = -1",
            "[run]\nduration = \"forever\"",
            "[run]\nduration = -5",
            "[run]\nbit_fade_secs = 99999",
            "[memory]\nsize = \"lots\"",
            "[patterns]\nnope = 1",
            "[patterns]\nmarch-c = -1",
            "[patterns]\nmarch-c = \"high\"",
            "[patterns]\nmarch-c = 1\nmarchc = 2",
            "[patterns.custom]\nenabled = true",
            "[patterns.custom]\nenabled = true\npath = \"x\"\nwhat = 1",
            "[extra]\na = 1",
            "this is = not = toml",
        ] {
            assert!(
                matches!(parse_config(bad), Err(DimmScopeError::ConfigError(_))),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn custom_path_is_relative_to_config() {
        let c = parse_config("[patterns.custom]\nenabled = true\npath = \"p.toml\"").unwrap();
        assert_eq!(
            c.custom_pattern_path(Path::new("cfgdir")),
            Some(Path::new("cfgdir").join("p.toml"))
        );
    }
}
