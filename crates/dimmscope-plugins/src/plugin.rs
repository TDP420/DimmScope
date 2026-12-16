//! Plugin type, the built-in Bit Rotation pattern and the TOML loader.

use dimmscope_core::{
    CustomPattern, DimmScopeError, ErrorCollector, Memory, PatternOptions, PatternResult,
    SliceMemory, TestPattern,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Plugin metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginConfig {
    /// Identifier used to select the pattern (e.g. `bit-rotation`).
    pub name: String,
    /// Plugin version.
    pub version: String,
    /// One-line description.
    pub description: String,
}

/// A named test pattern with metadata.
pub struct Plugin {
    config: PluginConfig,
    pattern: Box<dyn TestPattern>,
}

impl Plugin {
    /// Create a plugin.
    pub fn new(config: PluginConfig, pattern: Box<dyn TestPattern>) -> Self {
        Self { config, pattern }
    }

    /// Plugin identifier.
    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// Plugin version.
    pub fn version(&self) -> &str {
        &self.config.version
    }

    /// Plugin description.
    pub fn description(&self) -> &str {
        &self.config.description
    }

    /// The underlying pattern.
    pub fn pattern(&self) -> &dyn TestPattern {
        self.pattern.as_ref()
    }

    /// Consume the plugin and return its pattern.
    pub fn into_pattern(self) -> Box<dyn TestPattern> {
        self.pattern
    }

    /// Run the pattern on a buffer.
    pub fn run(&self, buffer: &mut [u64], opts: &PatternOptions) -> PatternResult {
        self.pattern.run(buffer, opts)
    }
}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin")
            .field("config", &self.config)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Built-in: Bit Rotation
// ---------------------------------------------------------------------------

/// Bit Rotation: writes a 64-bit seed rotated by a per-address amount, then
/// repeats with the rotation shifted, so every bit position sees both values
/// in neighbouring words.
#[derive(Debug, Clone, Copy)]
pub struct BitRotation {
    /// Number of rounds (each shifts the rotation by 8 bits).
    pub rounds: u32,
}

impl Default for BitRotation {
    fn default() -> Self {
        Self { rounds: 8 }
    }
}

const ROTATION_SEED: u64 = 0x0123_4567_89AB_CDEF;

impl BitRotation {
    /// Run on any [`Memory`].
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut errors = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        let base = mem.base();
        for round in 0..self.rounds {
            let value = |i: usize| {
                ROTATION_SEED.rotate_left(((base + i) as u32).wrapping_add(round * 8) % 64)
            };
            for i in 0..n {
                mem.write(i, value(i));
            }
            mem.fence();
            for i in 0..n {
                if errors.check(mem, i, value(i)) {
                    return errors.finish();
                }
            }
        }
        errors.finish()
    }
}

impl TestPattern for BitRotation {
    fn name(&self) -> &str {
        "Bit Rotation"
    }

    fn description(&self) -> &str {
        "Rotated 64-bit seed, shifted 8 bits per round"
    }

    fn run(&self, buffer: &mut [u64], opts: &PatternOptions) -> PatternResult {
        let mut mem = SliceMemory::new(buffer, opts.cache_bypass, opts.base_index);
        self.run_on(&mut mem, opts.stop_on_error)
    }
}

// ---------------------------------------------------------------------------
// TOML pattern files
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternFile {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    version: Option<String>,
    values: Vec<toml::Value>,
}

/// Maximum number of values accepted in a pattern file.
pub const MAX_PATTERN_VALUES: usize = 1 << 16;

fn parse_word(v: &toml::Value) -> Result<u64, String> {
    match v {
        toml::Value::Integer(i) if *i >= 0 => Ok(*i as u64),
        toml::Value::Integer(i) => Err(format!("negative value {i} (use a 0x… string)")),
        toml::Value::String(s) => {
            let t = s.trim().replace('_', "");
            let parsed = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u64::from_str_radix(h, 16)
            } else if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
                u64::from_str_radix(b, 2)
            } else {
                t.parse::<u64>()
            };
            parsed.map_err(|e| format!("invalid value '{s}': {e}"))
        }
        other => Err(format!(
            "unsupported value {other} (expected integer or string)"
        )),
    }
}

/// Parse a pattern definition from TOML text.
pub fn parse_pattern_toml(text: &str) -> Result<Plugin, DimmScopeError> {
    let err = |m: String| DimmScopeError::ConfigError(format!("pattern file: {m}"));
    let file: PatternFile = toml::from_str(text).map_err(|e| err(e.to_string()))?;
    let name = file.name.trim().to_string();
    if name.is_empty() {
        return Err(err("`name` must not be empty".into()));
    }
    if file.values.is_empty() {
        return Err(err("`values` must contain at least one value".into()));
    }
    if file.values.len() > MAX_PATTERN_VALUES {
        return Err(err(format!(
            "`values` has {} entries (maximum {MAX_PATTERN_VALUES})",
            file.values.len()
        )));
    }
    let values = file
        .values
        .iter()
        .map(parse_word)
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    let config = PluginConfig {
        name: name.clone(),
        version: file.version.unwrap_or_else(|| "0.0.0".into()),
        description: file
            .description
            .unwrap_or_else(|| "User-defined data pattern".into()),
    };
    Ok(Plugin::new(
        config,
        Box::new(CustomPattern::new(name, values)),
    ))
}

/// Load a pattern definition from a TOML file.
pub fn load_pattern_file(path: impl AsRef<Path>) -> Result<Plugin, DimmScopeError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path)
        .map_err(|e| DimmScopeError::IoError(format!("{}: {e}", path.display())))?;
    parse_pattern_toml(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_rotation_passes_clean_memory() {
        let mut buf = vec![0u64; 4096];
        let r = BitRotation::default().run(&mut buf, &PatternOptions::default());
        assert!(r.passed);
    }

    #[test]
    fn parses_mixed_value_formats() {
        let p = parse_pattern_toml(
            r#"
            name = "stripes"
            values = ["0xFFFF_0000_FFFF_0000", "0b1010", "12", 7]
            "#,
        )
        .unwrap();
        assert_eq!(p.name(), "stripes");
        let mut buf = vec![0u64; 1024];
        let r = p.run(&mut buf, &PatternOptions::default());
        assert!(r.passed);
        assert_eq!(buf[0], !0xFFFF_0000_FFFF_0000u64); // last round wrote complements
        assert_eq!(buf[1], !0b1010u64);
    }

    #[test]
    fn rejects_invalid_files() {
        for bad in [
            "values = [1]",                          // missing name
            "name = \"x\"\nvalues = []",             // empty
            "name = \"x\"\nvalues = [-1]",           // negative
            "name = \"x\"\nvalues = [\"0xZZ\"]",     // bad hex
            "name = \"x\"\nvalues = [1.5]",          // float
            "name = \"x\"\nvalues = [1]\nextra = 1", // unknown field
            "not toml at all [",
        ] {
            assert!(
                matches!(parse_pattern_toml(bad), Err(DimmScopeError::ConfigError(_))),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn loads_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.toml");
        std::fs::write(&path, "name = \"f\"\nvalues = [1, 2]").unwrap();
        assert_eq!(load_pattern_file(&path).unwrap().name(), "f");
        assert!(matches!(
            load_pattern_file(dir.path().join("missing.toml")),
            Err(DimmScopeError::IoError(_))
        ));
    }
}
