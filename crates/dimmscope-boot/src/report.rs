//! Report files written to the boot drive after a test.
//!
//! The JSON file has the same shape as the desktop tool's report (schema
//! version 2), so `dimmscope report dimmscope\<stamp>.json --format html`
//! renders it on any computer. The text file can be read anywhere.

use crate::cpu::McaError;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;
use dimmscope_core::smbios::{DimmAttribution, SmbiosMemory};
use dimmscope_core::{Analysis, Confidence, Finding, FindingKind, TestRunResult};
use serde_json::json;

/// Schema version the desktop report loader accepts.
const SCHEMA_VERSION: u32 = 2;

/// Machine-check errors seen during the run.
#[derive(Default)]
pub struct McaSummary {
    /// MCA could be read on this CPU.
    pub supported: bool,
    /// Errors logged while the test ran.
    pub new: Vec<McaError>,
    /// Errors already logged when DimmScope started (e.g. from a crash
    /// before a warm reset).
    pub earlier: Vec<McaError>,
}

/// Everything needed to write the report files.
pub struct BootRun<'a> {
    /// RFC 3339 time from the firmware clock.
    pub timestamp: String,
    /// Test mode name.
    pub mode: &'static str,
    /// CPU brand string.
    pub cpu: String,
    /// Firmware vendor and revision.
    pub firmware: String,
    /// Enabled logical processors.
    pub cpus: usize,
    /// Processors that ran patterns.
    pub workers: usize,
    /// SMBIOS memory information.
    pub smbios: &'a SmbiosMemory,
    /// Pattern names in run order.
    pub patterns: Vec<String>,
    /// Passes requested (0 = repeat until stopped).
    pub passes_requested: usize,
    /// Bit-fade idle seconds, if bit fade ran.
    pub bit_fade_secs: Option<u64>,
    /// Notes about the run.
    pub warnings: Vec<String>,
    /// Pattern results.
    pub result: &'a TestRunResult,
    /// Stopped with Esc.
    pub interrupted: bool,
    /// Machine-check information.
    pub mca: &'a McaSummary,
    /// Diagnosis.
    pub analysis: &'a Analysis,
}

/// Describe a machine-check error in one line.
pub fn describe_mca(e: &McaError) -> String {
    let mut s = format!(
        "{} {} error in bank {} (status {:#018x}",
        if e.uncorrected() {
            "uncorrected"
        } else {
            "corrected"
        },
        e.kind(),
        e.bank,
        e.status
    );
    if let Some(a) = e.address {
        let _ = write!(s, ", address {a:#x}");
    }
    s.push(')');
    s
}

/// Total bytes of installed memory according to SMBIOS.
pub fn installed_bytes(smbios: &SmbiosMemory) -> u64 {
    smbios.dimms.iter().map(|d| d.size_bytes).sum()
}

/// Work out which memory module the recorded errors belong to, from the
/// SMBIOS address map. Returns `None` when there are no errors.
pub fn locate_errors(result: &TestRunResult, smbios: &SmbiosMemory) -> Option<Finding> {
    let mut single: BTreeMap<String, usize> = BTreeMap::new();
    let mut interleaved: Vec<String> = Vec::new();
    let (mut n_inter, mut n_unknown) = (0usize, 0usize);
    for (_, e) in result.recorded_errors() {
        match smbios.attribute(e.address as u64 * 8) {
            DimmAttribution::Single(name) => *single.entry(name).or_default() += 1,
            DimmAttribution::Interleaved(names) => {
                n_inter += 1;
                for n in names {
                    if !interleaved.contains(&n) {
                        interleaved.push(n);
                    }
                }
            }
            DimmAttribution::Unknown => n_unknown += 1,
        }
    }
    let total = single.values().sum::<usize>() + n_inter + n_unknown;
    if total == 0 {
        return None;
    }
    let swap = "Confirm by testing that module alone, or by swapping it with another slot: \
                if the errors follow the module, the module is faulty; if they stay with \
                the slot, suspect the slot, the CPU's memory controller or the board."
        .to_string();
    if !single.is_empty() && n_inter == 0 {
        let list: Vec<String> = single.iter().map(|(n, c)| format!("{n} ({c})")).collect();
        let only_one = single.len() == 1;
        return Some(Finding {
            kind: FindingKind::Location,
            confidence: if only_one {
                Confidence::High
            } else {
                Confidence::Medium
            },
            title: if only_one {
                format!("Errors are on {}", list[0])
            } else {
                format!("Errors are on {} modules", single.len())
            },
            detail: format!(
                "The firmware's address map places the failing addresses on: {}.{}",
                list.join(", "),
                if n_unknown > 0 {
                    format!(" {n_unknown} address(es) could not be mapped.")
                } else {
                    String::new()
                }
            ),
            suggestions: alloc::vec![swap],
        });
    }
    if n_inter > 0 {
        return Some(Finding {
            kind: FindingKind::Location,
            confidence: Confidence::Info,
            title: "Failing addresses are interleaved across modules".to_string(),
            detail: format!(
                "Memory is interleaved across {}, so a single address does not identify \
                 one module. The bit and byte-lane statistics can still point at one module \
                 or channel.",
                interleaved.join(", ")
            ),
            suggestions: alloc::vec![
                "Test one module at a time (in the slot the motherboard manual recommends \
                 for a single module) to find the faulty one."
                    .to_string(),
                swap,
            ],
        });
    }
    Some(Finding {
        kind: FindingKind::Location,
        confidence: Confidence::Info,
        title: "Module could not be identified".to_string(),
        detail: "The firmware does not publish a memory address map (SMBIOS type 20), so \
                 failing addresses cannot be tied to a module."
            .to_string(),
        suggestions: alloc::vec!["Test one module at a time to find the faulty one.".to_string()],
    })
}

/// The DIMM label for one physical address, for error lists.
pub fn dimm_label(smbios: &SmbiosMemory, phys: u64) -> String {
    match smbios.attribute(phys) {
        DimmAttribution::Single(n) => n,
        DimmAttribution::Interleaved(v) => format!("one of {}", v.join("/")),
        DimmAttribution::Unknown => "?".to_string(),
    }
}

fn hw_json(run: &BootRun<'_>) -> serde_json::Value {
    let events: Vec<serde_json::Value> = run
        .mca
        .new
        .iter()
        .take(100)
        .map(|e| {
            json!({
                "time": run.timestamp,
                "severity": if e.uncorrected() { "uncorrected" } else { "corrected" },
                "source": format!("MCA bank {}", e.bank),
                "description": describe_mca(e),
                "count": 1,
            })
        })
        .collect();
    let mut note = String::from(
        "Machine-check banks read on the bootstrap processor before and after the test.",
    );
    if !run.mca.earlier.is_empty() {
        let _ = write!(
            note,
            " {} error(s) were already logged before the test started (possibly the cause \
             of a previous crash): {}",
            run.mca.earlier.len(),
            run.mca
                .earlier
                .iter()
                .map(describe_mca)
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    json!({
        "monitored": run.mca.supported,
        "source": "MCA (pre-boot)",
        "note": if run.mca.supported { note } else { "This CPU does not report machine-check support.".to_string() },
        "corrected": run.mca.new.iter().filter(|e| !e.uncorrected()).count(),
        "uncorrected": run.mca.new.iter().filter(|e| e.uncorrected()).count(),
        "events": events,
    })
}

/// The report as JSON, in the desktop tool's schema.
pub fn to_json(run: &BootRun<'_>) -> String {
    let value = json!({
        "schema_version": SCHEMA_VERSION,
        "dimmscope_version": env!("CARGO_PKG_VERSION"),
        "timestamp": run.timestamp,
        "host": {
            "os": format!("UEFI pre-boot ({})", run.firmware),
            "cpu": run.cpu,
            "logical_cpus": run.cpus,
            "physical_cpus": 0,
            "total_memory_bytes": installed_bytes(run.smbios),
            "dimms": run.smbios.dimms,
            "sensors": [],
        },
        "settings": {
            "patterns": run.patterns,
            "threads": run.workers,
            "passes": run.passes_requested.max(1),
            "min_duration_secs": null,
            "stop_on_error": false,
            "cache_bypass": false,
            "seed": crate::RANDOM_SEED,
            "hugepages_requested": false,
            "hugepages_used": false,
            "lock_requested": true,
            "locked": true,
            "pinned": run.workers > 1,
            "bit_fade_secs": run.bit_fade_secs,
        },
        "warnings": run.warnings,
        "result": run.result,
        "interrupted": run.interrupted,
        "hardware_errors": hw_json(run),
        "analysis": run.analysis,
    });
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

fn wrap(out: &mut String, indent: &str, text: &str, width: usize) {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && indent.len() + line.len() + 1 + word.len() > width {
            let _ = writeln!(out, "{indent}{line}");
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        let _ = writeln!(out, "{indent}{line}");
    }
}

/// Write the verdict and findings (also shown on screen).
pub fn diagnosis_text(out: &mut String, a: &Analysis, width: usize) {
    let _ = writeln!(out, "Result: {}", a.verdict);
    wrap(out, "  ", &a.headline, width);
    for f in &a.findings {
        let tag = match f.confidence {
            Confidence::High => "likely",
            Confidence::Medium => "possible",
            Confidence::Info => "note",
        };
        let _ = writeln!(out);
        wrap(out, "  ", &format!("[{tag}] {}", f.title), width);
        wrap(out, "      ", &f.detail, width);
        for s in &f.suggestions {
            wrap(out, "      ", &format!("-> {s}"), width);
        }
    }
}

fn ms_text(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}h{:02}m{:02}s", s / 3600, (s % 3600) / 60, s % 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}.{:01}s", s, (ms % 1000) / 100)
    }
}

/// The report as plain text.
pub fn to_text(run: &BootRun<'_>) -> String {
    let mut o = String::new();
    let r = run.result;
    let _ = writeln!(
        o,
        "DimmScope {} pre-boot memory test report",
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(o, "==========================================");
    let _ = writeln!(o, "Time:      {} (firmware clock)", run.timestamp);
    let _ = writeln!(o, "Mode:      {}", run.mode);
    let _ = writeln!(o, "CPU:       {} ({} logical)", run.cpu, run.cpus);
    let _ = writeln!(o, "Firmware:  {}", run.firmware);
    let _ = writeln!(
        o,
        "Tested:    {} MiB of {} MiB installed, {} processor(s) testing",
        r.memory_size_bytes >> 20,
        installed_bytes(run.smbios) >> 20,
        run.workers
    );
    let _ = writeln!(
        o,
        "Run:       {} pass(es), {} pattern run(s), {}{}",
        r.passes_completed,
        r.patterns_run,
        ms_text(r.total_duration_ms),
        if run.interrupted {
            ", stopped with Esc"
        } else {
            ""
        }
    );
    if let Some(s) = run.bit_fade_secs {
        let _ = writeln!(o, "Bit fade:  {s} s idle per phase");
    }
    let _ = writeln!(o);
    diagnosis_text(&mut o, run.analysis, 78);

    let _ = writeln!(o);
    let _ = writeln!(o, "Memory modules (SMBIOS)");
    let _ = writeln!(o, "-----------------------");
    if run.smbios.dimms.is_empty() {
        let _ = writeln!(o, "  (the firmware did not report any)");
    }
    for d in &run.smbios.dimms {
        let _ = writeln!(o, "  {d}");
        if !d.serial_number.is_empty() {
            let _ = writeln!(o, "      serial {}", d.serial_number);
        }
    }

    let _ = writeln!(o);
    let _ = writeln!(o, "Patterns");
    let _ = writeln!(o, "--------");
    let _ = writeln!(
        o,
        "  {:>4}  {:<28} {:>10} {:>10}",
        "Pass", "Pattern", "Time", "Errors"
    );
    for p in &r.pattern_results {
        let _ = writeln!(
            o,
            "  {:>4}  {:<28} {:>10} {:>10}",
            p.pass + 1,
            p.pattern,
            ms_text(p.duration_ms),
            p.error_count
        );
    }

    if r.total_errors > 0 {
        let _ = writeln!(o);
        let _ = writeln!(
            o,
            "Errors ({} total; first 200 recorded shown, addresses are physical)",
            r.total_errors
        );
        let _ = writeln!(o, "------");
        for (p, e) in r.recorded_errors().take(200) {
            let phys = e.address as u64 * 8;
            let _ = writeln!(
                o,
                "  {:#014x}  exp {:#018x}  got {:#018x}  xor {:#018x}  {}  [{}] {}",
                phys,
                e.expected,
                e.actual,
                e.expected ^ e.actual,
                dimm_label(run.smbios, phys),
                p.pattern,
                e.classification
            );
        }
    }

    let _ = writeln!(o);
    let _ = writeln!(o, "Machine-check errors");
    let _ = writeln!(o, "--------------------");
    if !run.mca.supported {
        let _ = writeln!(o, "  not supported by this CPU");
    } else {
        if run.mca.new.is_empty() {
            let _ = writeln!(o, "  none logged during the test");
        }
        for e in &run.mca.new {
            let _ = writeln!(o, "  during test: {}", describe_mca(e));
        }
        for e in &run.mca.earlier {
            let _ = writeln!(o, "  before test: {}", describe_mca(e));
        }
    }
    for w in &run.warnings {
        let _ = writeln!(o);
        wrap(&mut o, "", &format!("Note: {w}"), 78);
    }
    let _ = writeln!(o);
    let _ = writeln!(
        o,
        "Render this run as HTML on any computer with:\n  dimmscope report <this file's .json> --format html -o report.html"
    );
    o
}
