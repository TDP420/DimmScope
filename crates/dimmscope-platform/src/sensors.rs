//! Hardware temperature sensors, read through `sysinfo`.
//!
//! Coverage depends on the OS: Linux (hwmon) and macOS usually expose CPU and
//! sometimes DIMM temperatures; Windows typically exposes none without
//! administrator rights or vendor drivers.

use serde::{Deserialize, Serialize};

/// One sensor reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorReading {
    /// Sensor label as reported by the OS.
    pub name: String,
    /// Current value.
    pub value: f64,
    /// Unit of measurement.
    pub unit: String,
}

impl SensorReading {
    /// Create a reading.
    pub fn new(name: impl Into<String>, value: f64, unit: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value,
            unit: unit.into(),
        }
    }
}

impl std::fmt::Display for SensorReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {:.1} {}", self.name, self.value, self.unit)
    }
}

/// Read all available temperature sensors. Empty if none are exposed.
pub fn read_sensors() -> Vec<SensorReading> {
    let components = sysinfo::Components::new_with_refreshed_list();
    components
        .iter()
        .map(|c| (c.label().to_string(), c.temperature()))
        .filter(|(_, t)| t.is_finite() && *t > 0.0)
        .map(|(name, t)| SensorReading::new(name, f64::from(t), "°C"))
        .collect()
}

fn find(readings: &[SensorReading], needles: &[&str]) -> Option<f64> {
    readings
        .iter()
        .find(|r| {
            let n = r.name.to_ascii_lowercase();
            needles.iter().any(|k| n.contains(k))
        })
        .map(|r| r.value)
}

/// Best-effort CPU package temperature in °C.
pub fn read_cpu_temperature() -> Option<f64> {
    find(
        &read_sensors(),
        &["package", "tctl", "cpu", "coretemp", "k10temp"],
    )
}

/// Best-effort memory (DIMM) temperature in °C.
pub fn read_memory_temperature() -> Option<f64> {
    find(&read_sensors(), &["dimm", "jc42", "spd5118", "memory"])
}

/// Repeatedly samples temperatures during a run.
///
/// Prefers memory (DIMM) sensors when the OS exposes them, otherwise the
/// hottest sensor overall (normally the CPU, whose memory controller is what
/// overclocking stresses most).
pub struct TemperatureProbe {
    components: sysinfo::Components,
    memory_sensors: bool,
}

const MEMORY_SENSOR_NAMES: [&str; 4] = ["dimm", "jc42", "spd5118", "memory"];

impl TemperatureProbe {
    /// `None` when the OS exposes no temperature sensors.
    pub fn new() -> Option<Self> {
        let components = sysinfo::Components::new_with_refreshed_list();
        let usable: Vec<String> = components
            .iter()
            .filter(|c| c.temperature().is_finite() && c.temperature() > 0.0)
            .map(|c| c.label().to_ascii_lowercase())
            .collect();
        if usable.is_empty() {
            return None;
        }
        let memory_sensors = usable
            .iter()
            .any(|l| MEMORY_SENSOR_NAMES.iter().any(|k| l.contains(k)));
        Some(Self {
            components,
            memory_sensors,
        })
    }

    /// Whether the samples come from memory-module sensors.
    pub fn measures_memory(&self) -> bool {
        self.memory_sensors
    }

    /// Current temperature in °C (see the type docs for which sensor).
    pub fn sample(&mut self) -> Option<f32> {
        self.components.refresh();
        let memory = self.memory_sensors;
        self.components
            .iter()
            .filter(|c| {
                !memory || {
                    let l = c.label().to_ascii_lowercase();
                    MEMORY_SENSOR_NAMES.iter().any(|k| l.contains(k))
                }
            })
            .map(|c| c.temperature())
            .filter(|t| t.is_finite() && *t > 0.0)
            .reduce(f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_reading_serialization() {
        let reading = SensorReading::new("CPU", 45.5, "°C");
        let json = serde_json::to_string(&reading).unwrap();
        assert!(json.contains("\"CPU\""));
        assert_eq!(reading.to_string(), "CPU: 45.5 °C");
    }

    #[test]
    fn find_matches_case_insensitively() {
        let r = vec![SensorReading::new("Package id 0", 50.0, "°C")];
        assert_eq!(find(&r, &["package"]), Some(50.0));
        assert_eq!(find(&r, &["dimm"]), None);
    }

    #[test]
    fn read_sensors_does_not_panic() {
        let _ = read_sensors();
        let _ = read_cpu_temperature();
        let _ = read_memory_temperature();
        if let Some(mut p) = TemperatureProbe::new() {
            let _ = p.sample();
        }
    }
}
