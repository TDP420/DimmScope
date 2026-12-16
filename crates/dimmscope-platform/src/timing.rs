//! Memory timings.
//!
//! Primary/secondary timings live in memory-controller registers that are
//! only reachable with a kernel driver (or from firmware). DimmScope does not
//! ship such a driver, so [`read_timings`] currently returns all fields as
//! `None` on every platform. The type exists so reports have a stable shape.

use serde::{Deserialize, Serialize};

/// Memory timings in clock cycles. `None` means "not available".
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemoryTimings {
    /// CAS latency.
    pub cl: Option<u32>,
    /// RAS to CAS delay.
    pub trcd: Option<u32>,
    /// Row precharge time.
    pub trp: Option<u32>,
    /// Row active time.
    pub tras: Option<u32>,
    /// Refresh cycle time.
    pub trfc: Option<u32>,
    /// Four activate window.
    pub t_faw: Option<u32>,
    /// Refresh interval.
    pub t_refi: Option<u32>,
}

impl MemoryTimings {
    /// Whether any timing is known.
    pub fn is_available(&self) -> bool {
        [
            self.cl,
            self.trcd,
            self.trp,
            self.tras,
            self.trfc,
            self.t_faw,
            self.t_refi,
        ]
        .iter()
        .any(Option::is_some)
    }
}

impl std::fmt::Display for MemoryTimings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.is_available() {
            return write!(f, "  (not readable on this platform)");
        }
        let v = |x: Option<u32>| x.map_or_else(|| "-".to_string(), |n| n.to_string());
        write!(
            f,
            "  CL {}  tRCD {}  tRP {}  tRAS {}  tRFC {}  tFAW {}  tREFI {}",
            v(self.cl),
            v(self.trcd),
            v(self.trp),
            v(self.tras),
            v(self.trfc),
            v(self.t_faw),
            v(self.t_refi)
        )
    }
}

/// Read memory timings. Currently always unavailable (see module docs).
pub fn read_timings() -> MemoryTimings {
    MemoryTimings::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_timings_are_unavailable() {
        let t = read_timings();
        assert!(!t.is_available());
        assert!(t.to_string().contains("not readable"));
    }

    #[test]
    fn display_with_values() {
        let t = MemoryTimings {
            cl: Some(16),
            ..Default::default()
        };
        assert!(t.to_string().contains("CL 16"));
    }
}
