//! Hardware error reports logged by the OS while a test runs.
//!
//! Pattern tests only see data that comes back wrong. When memory has ECC,
//! or when the memory controller / fabric retries a transfer, the hardware
//! fixes the error and reports it through the machine-check architecture
//! instead. Those reports mean the configuration is not stable even when
//! every pattern passes.
//!
//! - **Windows**: `Microsoft-Windows-WHEA-Logger` events in the System log.
//! - **Linux**: EDAC corrected/uncorrected counters, per memory controller
//!   and, where the driver knows them, per DIMM.
//! - **macOS**: not available.

use serde::{Deserialize, Serialize};

/// How bad a hardware error was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HwErrorSeverity {
    /// Detected and corrected by the hardware.
    Corrected,
    /// Not correctable (data was lost or the system may have crashed).
    Uncorrected,
}

/// One hardware error report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HwErrorEvent {
    /// When it was logged (UTC, RFC 3339) or empty if unknown.
    pub time: String,
    /// Severity.
    pub severity: HwErrorSeverity,
    /// Where it came from (event ID, memory controller, DIMM label).
    pub source: String,
    /// Human-readable description.
    pub description: String,
    /// Number of errors this entry stands for (EDAC counters can jump by more than one).
    pub count: usize,
}

/// Hardware errors reported since monitoring started.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HwErrorReport {
    /// Whether the error source could be read.
    pub monitored: bool,
    /// Which mechanism was used.
    pub source: String,
    /// Why monitoring is unavailable or limited, if it is.
    pub note: String,
    /// Corrected errors.
    pub corrected: usize,
    /// Uncorrected errors.
    pub uncorrected: usize,
    /// Individual reports (capped at 100).
    pub events: Vec<HwErrorEvent>,
}

/// Events kept in a report (counts include the rest).
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
const MAX_EVENTS: usize = 100;

impl HwErrorReport {
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    fn push(&mut self, e: HwErrorEvent) {
        match e.severity {
            HwErrorSeverity::Corrected => self.corrected += e.count,
            HwErrorSeverity::Uncorrected => self.uncorrected += e.count,
        }
        if self.events.len() < MAX_EVENTS {
            self.events.push(e);
        }
    }
}

/// Watches for hardware errors from the moment it is created.
#[derive(Debug, Clone)]
pub struct HwErrorMonitor {
    #[cfg_attr(not(windows), allow(dead_code))]
    started: jiff::Timestamp,
    #[cfg(target_os = "linux")]
    baseline: Vec<linux::Counter>,
}

impl HwErrorMonitor {
    /// Start monitoring now.
    pub fn start() -> Self {
        Self {
            started: jiff::Timestamp::now(),
            #[cfg(target_os = "linux")]
            baseline: linux::read_counters(),
        }
    }

    /// Start monitoring from an earlier point in time (Windows looks back
    /// in the event log; Linux counters always start now).
    pub fn since(started: jiff::Timestamp) -> Self {
        let mut monitor = Self::start();
        monitor.started = started;
        monitor
    }

    /// Errors reported since monitoring started. Cheap enough to call every
    /// few seconds.
    pub fn poll(&self) -> HwErrorReport {
        #[cfg(windows)]
        {
            windows::poll(self.started)
        }
        #[cfg(target_os = "linux")]
        {
            linux::poll(&self.baseline)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            HwErrorReport {
                monitored: false,
                source: "none".into(),
                note: "This OS does not expose hardware error reports to applications.".into(),
                ..HwErrorReport::default()
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use windows_sys::Win32::System::EventLog::{
        EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryForwardDirection, EvtRender,
        EvtRenderEventXml,
    };

    const ERROR_NO_MORE_ITEMS: u32 = 259;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct Handle(isize);
    impl Drop for Handle {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: the handle came from EvtQuery/EvtNext and is closed once.
                unsafe { EvtClose(self.0) };
            }
        }
    }

    /// UTC time as the event log's `SystemTime` attribute writes it,
    /// e.g. `2026-01-02T03:04:05.123Z`.
    pub(super) fn event_log_time(t: jiff::Timestamp) -> String {
        t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    }

    pub fn poll(started: jiff::Timestamp) -> HwErrorReport {
        let mut report = HwErrorReport {
            monitored: true,
            source: "Windows event log (WHEA-Logger)".into(),
            ..HwErrorReport::default()
        };
        let since = event_log_time(started);
        let query = format!(
            "*[System[Provider[@Name='Microsoft-Windows-WHEA-Logger'] and \
             TimeCreated[@SystemTime>='{since}']]]"
        );
        let channel = wide("System");
        let query = wide(&query);
        // SAFETY: both strings are NUL-terminated UTF-16 and outlive the call.
        let results = Handle(unsafe {
            EvtQuery(
                0,
                channel.as_ptr(),
                query.as_ptr(),
                EvtQueryChannelPath | EvtQueryForwardDirection,
            )
        });
        if results.0 == 0 {
            report.monitored = false;
            report.note = format!(
                "Could not read the System event log (error {}).",
                std::io::Error::last_os_error()
            );
            return report;
        }
        loop {
            let mut events = [0isize; 16];
            let mut returned = 0u32;
            // SAFETY: `events` has room for 16 handles; `returned` is valid.
            let ok = unsafe {
                EvtNext(
                    results.0,
                    events.len() as u32,
                    events.as_mut_ptr(),
                    1000,
                    0,
                    &mut returned,
                )
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_NO_MORE_ITEMS as i32) {
                    report.note = format!("Reading the event log stopped early: {err}");
                }
                break;
            }
            for &h in &events[..returned as usize] {
                let h = Handle(h);
                if let Some(xml) = render(h.0) {
                    if let Some(e) = parse_event(&xml) {
                        report.push(e);
                    }
                }
            }
        }
        report
    }

    fn render(event: isize) -> Option<String> {
        let mut used = 0u32;
        let mut props = 0u32;
        let mut buf: Vec<u16> = vec![0; 4096];
        for _ in 0..2 {
            let bytes = (buf.len() * 2) as u32;
            // SAFETY: `buf` is writable for `bytes` bytes; out-params are valid.
            let ok = unsafe {
                EvtRender(
                    0,
                    event,
                    EvtRenderEventXml,
                    bytes,
                    buf.as_mut_ptr().cast(),
                    &mut used,
                    &mut props,
                )
            };
            if ok != 0 {
                let chars = (used as usize / 2).min(buf.len());
                let s = String::from_utf16_lossy(&buf[..chars]);
                return Some(s.trim_end_matches('\0').to_string());
            }
            if std::io::Error::last_os_error().raw_os_error()
                != Some(ERROR_INSUFFICIENT_BUFFER as i32)
            {
                return None;
            }
            buf = vec![0; used as usize / 2 + 1];
        }
        None
    }

    pub(super) fn parse_event(xml: &str) -> Option<HwErrorEvent> {
        let id: u32 = between(xml, "<EventID", "</EventID>")
            .and_then(|s| s.rsplit('>').next())
            .and_then(|s| s.trim().parse().ok())?;
        let level: u32 = between(xml, "<Level>", "</Level>")
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let severity = match level {
            1 | 2 => HwErrorSeverity::Uncorrected,
            3 => HwErrorSeverity::Corrected,
            // Informational WHEA events (e.g. firmware notices) are not errors.
            _ => return None,
        };
        let time = between(xml, "SystemTime='", "'")
            .or_else(|| between(xml, "SystemTime=\"", "\""))
            .unwrap_or_default()
            .to_string();
        let what = match id {
            1 => "Fatal hardware error",
            17 => "Corrected hardware error (component)",
            18 => "Fatal machine-check error",
            19 => "Corrected machine-check error",
            20 => "Fatal machine-check error",
            46 | 47 => "Corrected memory error",
            _ => {
                if severity == HwErrorSeverity::Corrected {
                    "Corrected hardware error"
                } else {
                    "Uncorrected hardware error"
                }
            }
        };
        let mut detail = Vec::new();
        for name in [
            "ErrorSource",
            "ErrorType",
            "MCABank",
            "ApicId",
            "PhysicalAddress",
        ] {
            if let Some(v) = data_value(xml, name) {
                detail.push(format!("{name} {v}"));
            }
        }
        let description = if detail.is_empty() {
            what.to_string()
        } else {
            format!("{what} ({})", detail.join(", "))
        };
        Some(HwErrorEvent {
            time,
            severity,
            source: format!("WHEA event {id}"),
            description,
            count: 1,
        })
    }

    fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
        let a = s.find(start)? + start.len();
        let b = s[a..].find(end)? + a;
        Some(&s[a..b])
    }

    fn data_value(xml: &str, name: &str) -> Option<String> {
        for quote in ['\'', '"'] {
            let tag = format!("<Data Name={quote}{name}{quote}>");
            if let Some(v) = between(xml, &tag, "</Data>") {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub struct Counter {
        pub label: String,
        pub ce: u64,
        pub ue: u64,
        pub path: std::path::PathBuf,
        pub ce_file: &'static str,
        pub ue_file: &'static str,
    }

    const EDAC: &str = "/sys/devices/system/edac/mc";

    fn read_u64(p: &Path) -> Option<u64> {
        std::fs::read_to_string(p).ok()?.trim().parse().ok()
    }

    /// One counter per DIMM where the driver reports DIMMs, otherwise one
    /// per memory controller.
    pub fn read_counters() -> Vec<Counter> {
        let mut out = Vec::new();
        let Ok(mcs) = std::fs::read_dir(EDAC) else {
            return out;
        };
        let mut mcs: Vec<_> = mcs.flatten().map(|e| e.path()).collect();
        mcs.sort();
        for mc in mcs.into_iter().filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("mc"))
        }) {
            let mut dimms: Vec<_> = std::fs::read_dir(&mc)
                .map(|d| d.flatten().map(|e| e.path()).collect())
                .unwrap_or_default();
            dimms.retain(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("dimm") || n.starts_with("rank"))
                    && p.join("dimm_ce_count").exists()
            });
            dimms.sort();
            let mc_name = mc
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if dimms.is_empty() {
                out.push(Counter {
                    label: mc_name,
                    ce: read_u64(&mc.join("ce_count")).unwrap_or(0),
                    ue: read_u64(&mc.join("ue_count")).unwrap_or(0),
                    path: mc.clone(),
                    ce_file: "ce_count",
                    ue_file: "ue_count",
                });
            } else {
                for d in dimms {
                    let label = std::fs::read_to_string(d.join("dimm_label"))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            format!(
                                "{mc_name}/{}",
                                d.file_name().unwrap_or_default().to_string_lossy()
                            )
                        });
                    out.push(Counter {
                        label,
                        ce: read_u64(&d.join("dimm_ce_count")).unwrap_or(0),
                        ue: read_u64(&d.join("dimm_ue_count")).unwrap_or(0),
                        path: d,
                        ce_file: "dimm_ce_count",
                        ue_file: "dimm_ue_count",
                    });
                }
            }
        }
        out
    }

    pub fn poll(baseline: &[Counter]) -> HwErrorReport {
        let mut report = HwErrorReport {
            monitored: !baseline.is_empty(),
            source: "Linux EDAC".into(),
            ..HwErrorReport::default()
        };
        if baseline.is_empty() {
            report.note = "No EDAC memory controllers: the memory has no ECC or the EDAC \
                           driver is not loaded. Non-ECC memory cannot report corrected errors."
                .into();
            return report;
        }
        let now = jiff::Timestamp::now().to_string();
        for c in baseline {
            let ce = read_u64(&c.path.join(c.ce_file)).unwrap_or(c.ce);
            let ue = read_u64(&c.path.join(c.ue_file)).unwrap_or(c.ue);
            for (delta, severity, what) in [
                (
                    ce.saturating_sub(c.ce),
                    HwErrorSeverity::Corrected,
                    "corrected",
                ),
                (
                    ue.saturating_sub(c.ue),
                    HwErrorSeverity::Uncorrected,
                    "uncorrected",
                ),
            ] {
                if delta > 0 {
                    report.push(HwErrorEvent {
                        time: now.clone(),
                        severity,
                        source: c.label.clone(),
                        description: format!("{delta} {what} ECC error(s) on {}", c.label),
                        count: delta as usize,
                    });
                }
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_does_not_fail() {
        let r = HwErrorMonitor::start().poll();
        assert!(!r.source.is_empty());
        if !r.monitored {
            assert!(!r.note.is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn event_log_time_format() {
        let t: jiff::Timestamp = "2026-01-02T03:04:05.123456789Z".parse().unwrap();
        assert_eq!(windows::event_log_time(t), "2026-01-02T03:04:05.123Z");
        let t: jiff::Timestamp = "2026-01-02T03:04:05Z".parse().unwrap();
        assert_eq!(windows::event_log_time(t), "2026-01-02T03:04:05.000Z");
    }

    #[cfg(windows)]
    #[test]
    fn reads_event_log_history() {
        // Looks back a year: must not error even if there are many events.
        let since = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(365 * 24);
        let r = HwErrorMonitor::since(since).poll();
        assert!(r.monitored, "{}", r.note);
    }

    #[cfg(windows)]
    #[test]
    fn parses_whea_xml() {
        let xml = "<Event><System><Provider Name='Microsoft-Windows-WHEA-Logger'/>\
                   <EventID>19</EventID><Level>3</Level>\
                   <TimeCreated SystemTime='2026-01-02T03:04:05.000Z'/></System>\
                   <EventData><Data Name='ErrorSource'>1</Data><Data Name='MCABank'>5</Data>\
                   </EventData></Event>";
        let e = windows::parse_event(xml).unwrap();
        assert_eq!(e.severity, HwErrorSeverity::Corrected);
        assert_eq!(e.source, "WHEA event 19");
        assert_eq!(e.time, "2026-01-02T03:04:05.000Z");
        assert!(e.description.contains("MCABank 5"));
        let info = xml.replace("<Level>3</Level>", "<Level>4</Level>");
        assert!(windows::parse_event(&info).is_none());
    }
}
