//! Registry of plugin patterns.

use crate::plugin::{load_pattern_file, BitRotation, Plugin, PluginConfig};
use dimmscope_core::{DimmScopeError, PatternOptions, PatternResult};
use std::path::Path;

/// Holds registered plugins, looked up by name (case-insensitive).
#[derive(Debug, Default)]
pub struct PluginRegistry {
    plugins: Vec<Plugin>,
}

impl PluginRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry pre-populated with the built-in extra patterns.
    pub fn with_builtins() -> Self {
        let mut r = Self::new();
        r.plugins.push(Plugin::new(
            PluginConfig {
                name: "bit-rotation".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                description: "Rotated 64-bit seed, shifted 8 bits per round".into(),
            },
            Box::new(BitRotation::default()),
        ));
        r
    }

    /// Register a plugin. Fails if the name is already taken or clashes with
    /// a built-in core pattern.
    pub fn register(&mut self, plugin: Plugin) -> Result<(), DimmScopeError> {
        if dimmscope_core::canonical_pattern_id(plugin.name()).is_some() {
            return Err(DimmScopeError::ConfigError(format!(
                "plugin name '{}' clashes with a built-in pattern",
                plugin.name()
            )));
        }
        if self.get_by_name(plugin.name()).is_some() {
            return Err(DimmScopeError::ConfigError(format!(
                "a plugin named '{}' is already registered",
                plugin.name()
            )));
        }
        self.plugins.push(plugin);
        Ok(())
    }

    /// Load a TOML pattern file and register it; returns its name.
    pub fn load_file(&mut self, path: impl AsRef<Path>) -> Result<String, DimmScopeError> {
        let plugin = load_pattern_file(path)?;
        let name = plugin.name().to_string();
        self.register(plugin)?;
        Ok(name)
    }

    /// All registered plugins.
    pub fn plugins(&self) -> &[Plugin] {
        &self.plugins
    }

    /// Find a plugin by name (case-insensitive).
    pub fn get_by_name(&self, name: &str) -> Option<&Plugin> {
        self.plugins
            .iter()
            .find(|p| p.name().eq_ignore_ascii_case(name.trim()))
    }

    /// Remove and return a plugin by name.
    pub fn take(&mut self, name: &str) -> Option<Plugin> {
        let idx = self
            .plugins
            .iter()
            .position(|p| p.name().eq_ignore_ascii_case(name.trim()))?;
        Some(self.plugins.remove(idx))
    }

    /// Run every plugin on `buffer` and return the results in order.
    pub fn run_all(&self, buffer: &mut [u64], opts: &PatternOptions) -> Vec<PatternResult> {
        self.plugins.iter().map(|p| p.run(buffer, opts)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::parse_pattern_toml;

    #[test]
    fn builtins_are_registered_and_pass() {
        let r = PluginRegistry::with_builtins();
        assert!(r.get_by_name("Bit-Rotation").is_some());
        let mut buf = vec![0u64; 2048];
        assert!(r
            .run_all(&mut buf, &PatternOptions::default())
            .iter()
            .all(|x| x.passed));
    }

    #[test]
    fn rejects_duplicates_and_core_name_clashes() {
        let mut r = PluginRegistry::with_builtins();
        let dup = parse_pattern_toml("name = \"bit-rotation\"\nvalues = [1]").unwrap();
        assert!(r.register(dup).is_err());
        let clash = parse_pattern_toml("name = \"march-c\"\nvalues = [1]").unwrap();
        assert!(r.register(clash).is_err());
        let ok = parse_pattern_toml("name = \"mine\"\nvalues = [1]").unwrap();
        r.register(ok).unwrap();
        assert_eq!(r.plugins().len(), 2);
        assert!(r.take("MINE").is_some());
        assert!(r.get_by_name("mine").is_none());
    }
}
