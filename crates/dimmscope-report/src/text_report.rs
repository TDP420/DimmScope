//! Plain-text report rendering.

use crate::{format_bytes, format_duration_ms, Report};
use dimmscope_core::Confidence;
use std::fmt::Write;

/// Word-wrap `text` at `width` columns with `indent` before every line.
fn wrap(out: &mut String, text: &str, indent: &str, width: usize) -> std::fmt::Result {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && indent.len() + line.len() + 1 + word.len() > width {
            writeln!(out, "{indent}{line}")?;
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        writeln!(out, "{indent}{line}")?;
    }
    Ok(())
}

/// Write the diagnosis section (also used for the console summary).
pub fn write_diagnosis(out: &mut String, report: &Report) -> std::fmt::Result {
    let a = report.analysis();
    writeln!(out, "Diagnosis: {}", a.verdict)?;
    wrap(out, &a.headline, "  ", 78)?;
    for f in &a.findings {
        let tag = match f.confidence {
            Confidence::High => "likely",
            Confidence::Medium => "possible",
            Confidence::Info => "note",
        };
        writeln!(out)?;
        writeln!(out, "  [{tag}] {}", f.title)?;
        wrap(out, &f.detail, "    ", 78)?;
        for sug in &f.suggestions {
            wrap(out, &format!("-> {sug}"), "    ", 78)?;
        }
    }
    Ok(())
}

/// Maximum individual errors listed in the text report.
const MAX_LISTED_ERRORS: usize = 50;

/// Render a report as plain text.
pub fn generate_text_report(report: &Report) -> String {
    let r = &report.result;
    let s = &report.settings;
    let mut out = String::new();
    // Writing to a String cannot fail.
    let _ = (|| -> std::fmt::Result {
        let analysis = report.analysis();
        writeln!(out, "DimmScope Test Report")?;
        writeln!(out, "====================")?;
        writeln!(out)?;
        writeln!(out, "Result:       {}", analysis.verdict)?;
        writeln!(out, "Total errors: {}", r.total_errors)?;
        writeln!(
            out,
            "Duration:     {}",
            format_duration_ms(r.total_duration_ms)
        )?;
        writeln!(out, "Passes:       {}", r.passes_completed)?;
        writeln!(
            out,
            "Patterns run: {} ({} failed)",
            r.patterns_run, r.patterns_failed
        )?;
        writeln!(
            out,
            "Memory:       {}",
            format_bytes(r.memory_size_bytes as u64)
        )?;
        writeln!(out, "Timestamp:    {}", report.timestamp.to_rfc3339())?;
        writeln!(out, "Version:      dimmscope {}", report.dimmscope_version)?;
        writeln!(out)?;

        write_diagnosis(&mut out, report)?;
        writeln!(out)?;

        if analysis.errors_analyzed > 0 {
            writeln!(
                out,
                "Error statistics ({} recorded errors)",
                analysis.errors_analyzed
            )?;
            writeln!(out, "----------------")?;
            let bits: Vec<String> = analysis
                .bit_errors
                .iter()
                .enumerate()
                .filter(|(_, &c)| c > 0)
                .map(|(b, c)| format!("{b}:{c}"))
                .collect();
            wrap(
                &mut out,
                &format!("Failing bits (bit:count): {}", bits.join(" ")),
                "",
                78,
            )?;
            let lanes: Vec<String> = analysis
                .byte_lane_errors
                .iter()
                .enumerate()
                .map(|(l, c)| format!("{l}:{c}"))
                .collect();
            writeln!(out, "Byte lanes (lane:count):  {}", lanes.join(" "))?;
            writeln!(
                out,
                "Flips 0->1: {}   1->0: {}   multi-bit words: {}",
                analysis.flips_to_one, analysis.flips_to_zero, analysis.multi_bit_errors
            )?;
            writeln!(
                out,
                "Addresses: {} distinct, {} failed more than once",
                analysis.unique_addresses, analysis.repeated_addresses
            )?;
            for m in analysis.top_masks.iter().take(3) {
                writeln!(out, "Mask {:#018x} x{}", m.mask, m.count)?;
            }
            writeln!(out)?;
        }

        let hw = &report.hardware_errors;
        if hw.monitored || !hw.note.is_empty() {
            writeln!(out, "Hardware error reports")?;
            writeln!(out, "----------------------")?;
            writeln!(
                out,
                "Source: {}{}",
                hw.source,
                if hw.monitored { "" } else { " (unavailable)" }
            )?;
            if !hw.note.is_empty() {
                wrap(&mut out, &hw.note, "", 78)?;
            }
            writeln!(
                out,
                "Corrected: {}   Uncorrected: {}",
                hw.corrected, hw.uncorrected
            )?;
            for ev in &hw.events {
                writeln!(out, "  {} {} — {}", ev.time, ev.source, ev.description)?;
            }
            writeln!(out)?;
        }

        writeln!(out, "Settings")?;
        writeln!(out, "--------")?;
        writeln!(out, "Patterns:      {}", s.patterns.join(", "))?;
        writeln!(out, "Threads:       {}", s.threads)?;
        writeln!(out, "Min passes:    {}", s.passes)?;
        if let Some(d) = s.min_duration_secs {
            writeln!(out, "Min duration:  {d}s")?;
        }
        writeln!(out, "Stop on error: {}", s.stop_on_error)?;
        writeln!(out, "Cache bypass:  {}", s.cache_bypass)?;
        writeln!(out, "CPU pinning:   {}", s.pinned)?;
        if let Some(b) = s.bit_fade_secs {
            writeln!(out, "Bit fade wait: {b}s per phase")?;
        }
        writeln!(out, "Random seed:   0x{:016x}", s.seed)?;
        writeln!(
            out,
            "Hugepages:     {} (requested: {})",
            s.hugepages_used, s.hugepages_requested
        )?;
        writeln!(
            out,
            "Locked:        {} (requested: {})",
            s.locked, s.lock_requested
        )?;
        writeln!(out)?;

        let h = &report.host;
        writeln!(out, "Host")?;
        writeln!(out, "----")?;
        writeln!(out, "OS:     {}", h.os)?;
        writeln!(
            out,
            "CPU:    {} ({} cores / {} threads)",
            h.cpu, h.physical_cpus, h.logical_cpus
        )?;
        writeln!(out, "Memory: {}", format_bytes(h.total_memory_bytes))?;
        for d in &h.dimms {
            writeln!(out, "  {d}")?;
        }
        for sensor in &h.sensors {
            writeln!(out, "  {sensor}")?;
        }
        writeln!(out)?;

        if !report.warnings.is_empty() {
            writeln!(out, "Warnings")?;
            writeln!(out, "--------")?;
            for w in &report.warnings {
                writeln!(out, "- {w}")?;
            }
            writeln!(out)?;
        }

        writeln!(out, "Pattern results")?;
        writeln!(out, "---------------")?;
        for p in &r.pattern_results {
            writeln!(
                out,
                "pass {:>3}  {:<28} {:<6} errors {:>8}  {}{}",
                p.pass + 1,
                p.pattern,
                if p.passed { "ok" } else { "FAIL" },
                p.error_count,
                format_duration_ms(p.duration_ms),
                p.temperature_c
                    .map(|t| format!("  {t:.0} °C"))
                    .unwrap_or_default()
            )?;
        }

        if r.total_errors > 0 {
            writeln!(out)?;
            writeln!(out, "Errors (first {MAX_LISTED_ERRORS})")?;
            writeln!(out, "------")?;
            writeln!(
                out,
                "{:<28} {:>18} {:>18} {:>18}  classification",
                "pattern", "byte offset", "expected", "actual"
            )?;
            for (p, e) in r.recorded_errors().take(MAX_LISTED_ERRORS) {
                writeln!(
                    out,
                    "{:<28} {:>#18x} {:>#18x} {:>#18x}  {}",
                    p.pattern,
                    e.address * 8,
                    e.expected,
                    e.actual,
                    e.classification
                )?;
            }
        }
        Ok(())
    })();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;

    #[test]
    fn text_report_contains_key_facts() {
        let t = generate_text_report(&sample(true));
        assert!(t.contains("Result:       FAIL"));
        assert!(t.contains("Diagnosis: FAIL"));
        assert!(t.contains("StuckAt1"));
        assert!(t.contains("0x200")); // word 0x40 -> byte offset 0x200
        assert!(t.contains("memory not locked"));
        let t = generate_text_report(&sample(false));
        assert!(t.contains("Result:       PASS"));
        assert!(!t.contains("Errors (first"));
    }
}
