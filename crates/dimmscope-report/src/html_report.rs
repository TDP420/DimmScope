//! Self-contained HTML report rendering.

use crate::{format_bytes, format_duration_ms, Report};
use dimmscope_core::{Confidence, Verdict};
use std::fmt::Write;

/// Maximum individual errors listed in the HTML report.
const MAX_LISTED_ERRORS: usize = 500;

/// Escape text for safe inclusion in HTML element content and attributes.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

const STYLE: &str = r#"
:root { color-scheme: light dark; --fg:#1e293b; --muted:#64748b; --bg:#f8fafc; --card:#fff; --line:#e2e8f0;
        --ok:#166534; --okbg:#dcfce7; --bad:#991b1b; --badbg:#fee2e2; }
@media (prefers-color-scheme: dark) { :root { --fg:#e2e8f0; --muted:#94a3b8; --bg:#0f172a; --card:#1e293b;
        --line:#334155; --ok:#86efac; --okbg:#14532d; --bad:#fca5a5; --badbg:#7f1d1d; } }
body { font-family: system-ui, -apple-system, "Segoe UI", sans-serif; margin: 0; padding: 2rem; background: var(--bg); color: var(--fg); }
main { max-width: 1100px; margin: 0 auto; }
h1 { font-size: 1.5rem; margin: 0 0 1rem; }
h2 { font-size: 1.1rem; margin: 0 0 .75rem; }
.card { background: var(--card); border: 1px solid var(--line); border-radius: .75rem; padding: 1.25rem 1.5rem; margin-bottom: 1rem; }
.status { font-size: 1.25rem; font-weight: 700; padding: .5rem 1.25rem; border-radius: .5rem; display: inline-block; }
.passed { background: var(--okbg); color: var(--ok); }
.failed { background: var(--badbg); color: var(--bad); }
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: .75rem; margin-top: 1rem; }
.stat span { display: block; color: var(--muted); font-size: .8rem; }
.stat b { font-size: 1.1rem; font-variant-numeric: tabular-nums; }
table { width: 100%; border-collapse: collapse; }
th, td { text-align: left; padding: .45rem .6rem; border-bottom: 1px solid var(--line); vertical-align: top; }
th { color: var(--muted); font-weight: 600; font-size: .85rem; }
td.num, th.num { text-align: right; font-variant-numeric: tabular-nums; }
.mono { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: .85rem; }
.ok { color: var(--ok); } .bad { color: var(--bad); font-weight: 600; }
ul.warn { margin: 0; padding-left: 1.25rem; }
.warnst { background: #fef3c7; color: #92400e; }
@media (prefers-color-scheme: dark) { .warnst { background: #78350f; color: #fde68a; } }
.headline { margin: .75rem 0 0; font-size: 1.05rem; }
.finding { border-left: 4px solid var(--line); padding: .25rem 0 .25rem 1rem; margin: 1rem 0; }
.finding.high { border-color: var(--bad); } .finding.medium { border-color: #d97706; }
.finding h3 { font-size: 1rem; margin: 0 0 .25rem; }
.finding p { margin: .25rem 0; } .finding ul { margin: .25rem 0; padding-left: 1.25rem; }
.tag { font-size: .7rem; text-transform: uppercase; letter-spacing: .05em; color: var(--muted); margin-right: .5rem; }
.bits { display: grid; grid-template-columns: repeat(64, 1fr); gap: 2px; align-items: end; height: 90px; margin-top: .5rem; }
.bits div { background: var(--bad); min-height: 1px; border-radius: 1px 1px 0 0; }
.bits div.zero { background: var(--line); }
.bitaxis { display: grid; grid-template-columns: repeat(8, 1fr); color: var(--muted); font-size: .75rem; border-top: 1px solid var(--line); margin-top: 2px; }
.bitaxis span { border-left: 1px solid var(--line); padding-left: 3px; }
footer { color: var(--muted); font-size: .8rem; margin-top: 1.5rem; }
"#;

/// Render a report as a standalone HTML document.
pub fn generate_html_report(report: &Report) -> String {
    let r = &report.result;
    let s = &report.settings;
    let h = &report.host;
    let e = escape_html;
    let mut out = String::new();
    // Writing to a String cannot fail.
    let _ = (|| -> std::fmt::Result {
        writeln!(
            out,
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">"
        )?;
        writeln!(
            out,
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
        )?;
        let analysis = report.analysis();
        writeln!(out, "<title>DimmScope report: {}</title>", analysis.verdict)?;
        writeln!(out, "<style>{STYLE}</style>\n</head>\n<body>\n<main>")?;
        writeln!(out, "<h1>DimmScope Test Report</h1>")?;

        let cls = match analysis.verdict {
            Verdict::Pass => "passed",
            Verdict::Fail => "failed",
            Verdict::Unstable | Verdict::Incomplete => "warnst",
        };
        writeln!(
            out,
            "<section class=\"card\"><div class=\"status {cls}\">{}</div>",
            analysis.verdict
        )?;
        writeln!(out, "<p class=\"headline\">{}</p>", e(&analysis.headline))?;
        writeln!(out, "<div class=\"stats\">")?;
        let stat = |out: &mut String, k: &str, v: &str| {
            writeln!(
                out,
                "<div class=\"stat\"><span>{}</span><b>{}</b></div>",
                e(k),
                e(v)
            )
        };
        stat(&mut out, "Total errors", &r.total_errors.to_string())?;
        stat(
            &mut out,
            "Memory tested",
            &format_bytes(r.memory_size_bytes as u64),
        )?;
        stat(
            &mut out,
            "Duration",
            &format_duration_ms(r.total_duration_ms),
        )?;
        stat(
            &mut out,
            "Passes completed",
            &r.passes_completed.to_string(),
        )?;
        stat(
            &mut out,
            "Patterns run / failed",
            &format!("{} / {}", r.patterns_run, r.patterns_failed),
        )?;
        stat(&mut out, "Threads", &s.threads.to_string())?;
        stat(
            &mut out,
            "Hardware errors",
            &if report.hardware_errors.monitored {
                format!(
                    "{} corrected / {} uncorrected",
                    report.hardware_errors.corrected, report.hardware_errors.uncorrected
                )
            } else {
                "not monitored".to_string()
            },
        )?;
        writeln!(out, "</div></section>")?;

        if !analysis.findings.is_empty() {
            writeln!(out, "<section class=\"card\"><h2>Diagnosis</h2>")?;
            for f in &analysis.findings {
                let (c, tag) = match f.confidence {
                    Confidence::High => ("high", "likely"),
                    Confidence::Medium => ("medium", "possible"),
                    Confidence::Info => ("info", "note"),
                };
                writeln!(
                    out,
                    "<div class=\"finding {c}\"><h3><span class=\"tag\">{tag}</span>{}</h3><p>{}</p>",
                    e(&f.title),
                    e(&f.detail)
                )?;
                if !f.suggestions.is_empty() {
                    writeln!(out, "<ul>")?;
                    for sug in &f.suggestions {
                        writeln!(out, "<li>{}</li>", e(sug))?;
                    }
                    writeln!(out, "</ul>")?;
                }
                writeln!(out, "</div>")?;
            }
            writeln!(out, "</section>")?;
        }

        if analysis.errors_analyzed > 0 {
            let max = analysis
                .bit_errors
                .iter()
                .copied()
                .max()
                .unwrap_or(0)
                .max(1);
            writeln!(
                out,
                "<section class=\"card\"><h2>Errors per bit</h2><div class=\"bits\">"
            )?;
            for (bit, &c) in analysis.bit_errors.iter().enumerate() {
                let pct = c * 100 / max;
                writeln!(
                    out,
                    "<div class=\"{}\" style=\"height:{}%\" title=\"bit {bit}: {c} error(s)\"></div>",
                    if c == 0 { "zero" } else { "" },
                    pct.max(1)
                )?;
            }
            writeln!(out, "</div><div class=\"bitaxis\">")?;
            for lane in 0..8 {
                writeln!(
                    out,
                    "<span>lane {lane} ({})</span>",
                    analysis.byte_lane_errors[lane]
                )?;
            }
            writeln!(out, "</div>")?;
            writeln!(
                out,
                "<p class=\"mono\">{} recorded errors · {} distinct addresses · {} failed more than once · flips 0→1: {} · 1→0: {} · multi-bit words: {}</p></section>",
                analysis.errors_analyzed,
                analysis.unique_addresses,
                analysis.repeated_addresses,
                analysis.flips_to_one,
                analysis.flips_to_zero,
                analysis.multi_bit_errors
            )?;
        }

        let hw = &report.hardware_errors;
        if !hw.events.is_empty() || !hw.note.is_empty() {
            writeln!(
                out,
                "<section class=\"card\"><h2>Hardware error reports ({})</h2>",
                e(&hw.source)
            )?;
            if !hw.note.is_empty() {
                writeln!(out, "<p>{}</p>", e(&hw.note))?;
            }
            if !hw.events.is_empty() {
                writeln!(
                    out,
                    "<table><tr><th>Time</th><th>Source</th><th>Description</th></tr>"
                )?;
                for ev in &hw.events {
                    writeln!(
                        out,
                        "<tr><td class=\"mono\">{}</td><td>{}</td><td>{}</td></tr>",
                        e(&ev.time),
                        e(&ev.source),
                        e(&ev.description)
                    )?;
                }
                writeln!(out, "</table>")?;
            }
            writeln!(out, "</section>")?;
        }

        if !report.warnings.is_empty() {
            writeln!(
                out,
                "<section class=\"card\"><h2>Warnings</h2><ul class=\"warn\">"
            )?;
            for w in &report.warnings {
                writeln!(out, "<li>{}</li>", e(w))?;
            }
            writeln!(out, "</ul></section>")?;
        }

        writeln!(
            out,
            "<section class=\"card\"><h2>Pattern results</h2><table>"
        )?;
        writeln!(
            out,
            "<tr><th>Pass</th><th>Pattern</th><th>Result</th><th class=\"num\">Errors</th><th class=\"num\">Duration</th><th class=\"num\">Temp.</th></tr>"
        )?;
        for p in &r.pattern_results {
            writeln!(
                out,
                "<tr><td>{}</td><td>{}</td><td class=\"{}\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
                p.pass + 1,
                e(&p.pattern),
                if p.passed { "ok" } else { "bad" },
                if p.passed { "ok" } else { "FAIL" },
                p.error_count,
                format_duration_ms(p.duration_ms),
                p.temperature_c
                    .map(|t| format!("{t:.0} °C"))
                    .unwrap_or_else(|| "–".to_string())
            )?;
        }
        writeln!(out, "</table></section>")?;

        if r.total_errors > 0 {
            let listed = r.recorded_errors().count().min(MAX_LISTED_ERRORS);
            writeln!(
                out,
                "<section class=\"card\"><h2>Errors ({listed} of {} shown)</h2><table class=\"mono\">",
                r.total_errors
            )?;
            writeln!(
                out,
                "<tr><th>Pattern</th><th class=\"num\">Byte offset</th><th class=\"num\">Expected</th><th class=\"num\">Actual</th><th class=\"num\">Diff bits</th><th>Classification</th></tr>"
            )?;
            for (p, err) in r.recorded_errors().take(MAX_LISTED_ERRORS) {
                writeln!(
                    out,
                    "<tr><td>{}</td><td class=\"num\">{:#x}</td><td class=\"num\">{:#018x}</td><td class=\"num\">{:#018x}</td><td class=\"num\">{:#018x}</td><td>{}</td></tr>",
                    e(&p.pattern),
                    err.address * 8,
                    err.expected,
                    err.actual,
                    err.expected ^ err.actual,
                    e(&err.classification.to_string())
                )?;
            }
            writeln!(out, "</table></section>")?;
        }

        writeln!(out, "<section class=\"card\"><h2>Settings</h2><table>")?;
        let row = |out: &mut String, k: &str, v: &str| {
            writeln!(out, "<tr><th>{}</th><td>{}</td></tr>", e(k), e(v))
        };
        row(&mut out, "Patterns", &s.patterns.join(", "))?;
        row(&mut out, "Minimum passes", &s.passes.to_string())?;
        if let Some(d) = s.min_duration_secs {
            row(&mut out, "Minimum duration", &format!("{d}s"))?;
        }
        row(&mut out, "Stop on error", &s.stop_on_error.to_string())?;
        row(&mut out, "Cache bypass", &s.cache_bypass.to_string())?;
        row(&mut out, "CPU pinning", &s.pinned.to_string())?;
        if let Some(b) = s.bit_fade_secs {
            row(&mut out, "Bit fade wait", &format!("{b}s per phase"))?;
        }
        row(&mut out, "Random seed", &format!("0x{:016x}", s.seed))?;
        row(
            &mut out,
            "Hugepages",
            &format!(
                "{} (requested: {})",
                s.hugepages_used, s.hugepages_requested
            ),
        )?;
        row(
            &mut out,
            "Memory locked",
            &format!("{} (requested: {})", s.locked, s.lock_requested),
        )?;
        writeln!(out, "</table></section>")?;

        writeln!(out, "<section class=\"card\"><h2>Host</h2><table>")?;
        row(&mut out, "OS", &h.os)?;
        row(
            &mut out,
            "CPU",
            &format!(
                "{} ({} cores / {} threads)",
                h.cpu, h.physical_cpus, h.logical_cpus
            ),
        )?;
        row(
            &mut out,
            "Installed memory",
            &format_bytes(h.total_memory_bytes),
        )?;
        for d in &h.dimms {
            row(&mut out, "Module", &d.to_string())?;
        }
        for sensor in &h.sensors {
            row(&mut out, "Sensor", &sensor.to_string())?;
        }
        writeln!(out, "</table></section>")?;

        writeln!(
            out,
            "<footer>Generated by DimmScope {} at {}</footer>",
            e(&report.dimmscope_version),
            e(&report.timestamp.to_rfc3339())
        )?;
        writeln!(out, "</main>\n</body>\n</html>")?;
        Ok(())
    })();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;

    #[test]
    fn escapes_untrusted_text() {
        assert_eq!(
            escape_html("<a href='x'>&\"</a>"),
            "&lt;a href=&#39;x&#39;&gt;&amp;&quot;&lt;/a&gt;"
        );
        let html = generate_html_report(&sample(true));
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("March &lt;C&gt;&amp;&quot;"));
    }

    #[test]
    fn html_is_self_contained_and_reports_status() {
        let html = generate_html_report(&sample(true));
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains(">FAIL<"));
        assert!(html.contains("Errors per bit"));
        assert!(html.contains("StuckAt1"));
        assert!(!html.contains("http://") && !html.contains("https://"));
        assert!(generate_html_report(&sample(false)).contains(">PASS<"));
    }
}
