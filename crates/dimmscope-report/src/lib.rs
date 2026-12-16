//! DimmScope Report - JSON, text and HTML reports.
//!
//! A [`Report`] bundles a [`TestRunResult`] with host information, the
//! settings used, hardware errors the OS logged during the run, and the
//! diagnosis from [`dimmscope_core::analyze`]. Render it with [`render`] in
//! any [`ReportFormat`]. HTML reports are self-contained (inline CSS, no
//! external requests) and all interpolated text is escaped.
//!
//! Reports written by the UEFI application use the same JSON layout, so
//! `dimmscope report <file.json>` can render them on any computer.

#![warn(missing_docs)]

use dimmscope_core::{analyze, Analysis, AnalysisContext, TestRunResult};
use dimmscope_platform::{DimmInfo, HwErrorReport, SensorReading};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

mod html_report;
mod text_report;

pub use html_report::generate_html_report;
pub use text_report::{generate_text_report, write_diagnosis};

/// Version of the JSON report layout. Bump on breaking changes.
pub const REPORT_SCHEMA_VERSION: u32 = 2;

/// Description of the machine a run happened on.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HostInfo {
    /// Operating system name and version.
    pub os: String,
    /// CPU brand string.
    pub cpu: String,
    /// Logical CPU count.
    pub logical_cpus: usize,
    /// Physical core count.
    pub physical_cpus: usize,
    /// Installed memory in bytes.
    pub total_memory_bytes: u64,
    /// Installed modules, if the firmware reports them.
    pub dimms: Vec<DimmInfo>,
    /// Sensor snapshot taken when the report was created.
    pub sensors: Vec<SensorReading>,
}

impl HostInfo {
    /// Collect host information from the running system.
    pub fn detect() -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_cpu();
        sys.refresh_memory();
        let os = format!(
            "{} {}",
            sysinfo::System::name().unwrap_or_else(|| std::env::consts::OS.to_string()),
            sysinfo::System::os_version().unwrap_or_default()
        )
        .trim()
        .to_string();
        Self {
            os,
            cpu: sys
                .cpus()
                .first()
                .map(|c| c.brand().trim().to_string())
                .unwrap_or_default(),
            logical_cpus: num_cpus::get(),
            physical_cpus: num_cpus::get_physical(),
            total_memory_bytes: sys.total_memory(),
            dimms: dimmscope_platform::read_spd(),
            sensors: dimmscope_platform::read_sensors(),
        }
    }
}

/// Settings a run was started with, and what the OS actually granted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunSettings {
    /// Pattern names in execution order.
    pub patterns: Vec<String>,
    /// Worker threads.
    pub threads: usize,
    /// Minimum number of passes.
    pub passes: usize,
    /// Minimum duration in seconds, if any.
    pub min_duration_secs: Option<u64>,
    /// Stop at the first error.
    pub stop_on_error: bool,
    /// Non-temporal stores.
    pub cache_bypass: bool,
    /// Seed used by the random pattern.
    pub seed: u64,
    /// Hugepages requested.
    pub hugepages_requested: bool,
    /// Hugepages actually used.
    pub hugepages_used: bool,
    /// Memory locking requested.
    pub lock_requested: bool,
    /// Memory actually locked.
    pub locked: bool,
    /// Worker threads were pinned to CPUs (rotating every pass).
    pub pinned: bool,
    /// Idle time per bit-fade phase, in seconds, when bit fade ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_fade_secs: Option<u64>,
}

/// A complete, serialisable test report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// [`REPORT_SCHEMA_VERSION`] at creation time.
    pub schema_version: u32,
    /// DimmScope version that produced the report.
    pub dimmscope_version: String,
    /// When the report was created.
    pub timestamp: Timestamp,
    /// Host information.
    pub host: HostInfo,
    /// Run settings.
    pub settings: RunSettings,
    /// Non-fatal notes (e.g. "memory not locked").
    pub warnings: Vec<String>,
    /// Test results.
    pub result: TestRunResult,
    /// The run was stopped by the user before it completed.
    #[serde(default)]
    pub interrupted: bool,
    /// Hardware errors (WHEA / EDAC / MCA) logged while the run was going.
    #[serde(default)]
    pub hardware_errors: HwErrorReport,
    /// Diagnosis. Recomputed by [`Report::reanalyze`]; reports from older
    /// versions get one when loaded with [`Report::from_json`].
    #[serde(default)]
    pub analysis: Option<Analysis>,
}

impl Report {
    /// Create a report stamped with the current time and this crate's
    /// version, and analyse the result.
    pub fn new(
        host: HostInfo,
        settings: RunSettings,
        warnings: Vec<String>,
        result: TestRunResult,
    ) -> Self {
        let mut report = Self {
            schema_version: REPORT_SCHEMA_VERSION,
            dimmscope_version: env!("CARGO_PKG_VERSION").to_string(),
            timestamp: Timestamp::now(),
            host,
            settings,
            warnings,
            result,
            interrupted: false,
            hardware_errors: HwErrorReport::default(),
            analysis: None,
        };
        report.reanalyze();
        report
    }

    /// Attach hardware errors and the interrupted flag, then re-analyse.
    pub fn with_run_context(mut self, hardware_errors: HwErrorReport, interrupted: bool) -> Self {
        self.hardware_errors = hardware_errors;
        self.interrupted = interrupted;
        self.reanalyze();
        self
    }

    /// Recompute [`Report::analysis`] from the result and context.
    pub fn reanalyze(&mut self) {
        let ctx = AnalysisContext {
            hardware_corrected: self.hardware_errors.corrected,
            hardware_uncorrected: self.hardware_errors.uncorrected,
            hardware_monitored: self.hardware_errors.monitored,
            requested_passes: self.settings.passes.max(1),
            interrupted: self.interrupted,
            memory_locked: if self.settings.lock_requested {
                Some(self.settings.locked)
            } else {
                None
            },
        };
        self.analysis = Some(analyze(&self.result, &ctx));
    }

    /// The diagnosis (computed on demand if missing).
    pub fn analysis(&self) -> Analysis {
        match &self.analysis {
            Some(a) => a.clone(),
            None => {
                let mut copy = self.clone();
                copy.reanalyze();
                copy.analysis.expect("reanalyze sets it")
            }
        }
    }

    /// Parse a JSON report (any schema version so far) and make sure it
    /// carries a diagnosis.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let mut r: Report = serde_json::from_str(json).map_err(|e| e.to_string())?;
        if r.schema_version > REPORT_SCHEMA_VERSION {
            return Err(format!(
                "report schema {} is newer than this DimmScope understands ({REPORT_SCHEMA_VERSION})",
                r.schema_version
            ));
        }
        if r.analysis.is_none() {
            r.reanalyze();
        }
        Ok(r)
    }
}

/// Output format for [`render`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    /// Pretty-printed JSON.
    Json,
    /// Plain text.
    Text,
    /// Self-contained HTML.
    Html,
}

impl FromStr for ReportFormat {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "text" | "txt" => Ok(Self::Text),
            "html" | "htm" => Ok(Self::Html),
            other => Err(format!(
                "unknown report format '{other}' (expected json, text or html)"
            )),
        }
    }
}

/// Render a report as JSON.
pub fn generate_json_report(report: &Report) -> String {
    // Serialising plain data structures cannot fail.
    serde_json::to_string_pretty(report).expect("report is always serialisable")
}

/// Render a report in the given format.
pub fn render(report: &Report, format: ReportFormat) -> String {
    match format {
        ReportFormat::Json => generate_json_report(report),
        ReportFormat::Text => generate_text_report(report),
        ReportFormat::Html => generate_html_report(report),
    }
}

/// Format a byte count with binary units.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.2} {}", UNITS[u])
    }
}

/// Format milliseconds as `1h 02m 03.456s` style text.
pub fn format_duration_ms(ms: u64) -> String {
    let h = ms / 3_600_000;
    let m = (ms / 60_000) % 60;
    let s = (ms % 60_000) as f64 / 1000.0;
    if h > 0 {
        format!("{h}h {m:02}m {s:06.3}s")
    } else if m > 0 {
        format!("{m}m {s:06.3}s")
    } else {
        format!("{s:.3}s")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dimmscope_core::{FaultClassification, PatternResult, Severity, TestError};

    pub fn sample(failed: bool) -> Report {
        let mut result = TestRunResult::new(1 << 20);
        let errors = if failed {
            vec![TestError {
                address: 0x40,
                expected: 0,
                actual: 1,
                severity: Severity::Critical,
                classification: FaultClassification::StuckAt1,
            }]
        } else {
            vec![]
        };
        result.record(
            0,
            "March <C>&\"",
            PatternResult {
                passed: !failed,
                error_count: errors.len(),
                errors,
                duration_ms: 12,
            },
        );
        result.passes_completed = 1;
        Report::new(
            HostInfo {
                os: "TestOS".into(),
                cpu: "<script>alert(1)</script>".into(),
                ..HostInfo::default()
            },
            RunSettings {
                patterns: vec!["March <C>&\"".into()],
                threads: 2,
                passes: 1,
                ..RunSettings::default()
            },
            vec!["memory not locked".into()],
            result,
        )
    }

    #[test]
    fn json_round_trips() {
        let r = sample(true);
        let json = generate_json_report(&r);
        let back: Report = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
        assert!(json.contains("\"schema_version\": 2"));
        assert!(json.contains("\"verdict\": \"fail\""));
    }

    #[test]
    fn timestamps_from_all_writers_load() {
        // UEFI app (whole seconds), chrono-era desktop reports (nanoseconds,
        // `Z`), and an explicit `+00:00` offset.
        for ts in [
            "2026-12-15T10:20:30Z",
            "2026-12-16T16:11:03.480401400Z",
            "2026-12-16T16:11:03.480401400+00:00",
        ] {
            let mut v: serde_json::Value =
                serde_json::from_str(&generate_json_report(&sample(true))).unwrap();
            v["timestamp"] = ts.into();
            let r = Report::from_json(&v.to_string()).unwrap();
            let shown = r.timestamp.strftime("%Y-%m-%d %H:%M:%S").to_string();
            assert_eq!(shown, ts[..19].replace('T', " "), "{ts}");
        }
    }

    #[test]
    fn version_1_reports_still_load() {
        let mut v: serde_json::Value =
            serde_json::from_str(&generate_json_report(&sample(true))).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("analysis");
        obj.remove("hardware_errors");
        obj.remove("interrupted");
        obj.insert("schema_version".into(), 1.into());
        obj["settings"].as_object_mut().unwrap().remove("pinned");
        let r = Report::from_json(&v.to_string()).unwrap();
        assert_eq!(r.analysis().verdict, dimmscope_core::Verdict::Fail);
        let mut newer = v.clone();
        newer["schema_version"] = 99.into();
        assert!(Report::from_json(&newer.to_string()).is_err());
    }

    #[test]
    fn format_parsing() {
        assert_eq!("HTML".parse::<ReportFormat>(), Ok(ReportFormat::Html));
        assert!("pdf".parse::<ReportFormat>().is_err());
    }

    #[test]
    fn byte_and_duration_formatting() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1 << 30), "1.00 GiB");
        assert_eq!(format_duration_ms(1500), "1.500s");
        assert_eq!(format_duration_ms(61_000), "1m 01.000s");
        assert_eq!(format_duration_ms(3_723_000), "1h 02m 03.000s");
    }

    #[test]
    fn host_detect_does_not_panic() {
        let h = HostInfo::detect();
        assert!(h.logical_cpus >= 1);
    }
}
