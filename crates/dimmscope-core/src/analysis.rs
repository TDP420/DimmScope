//! Turns raw test errors into a diagnosis.
//!
//! [`analyze`] looks at *how* memory failed (which bits, which byte lanes,
//! whether the same cell fails repeatedly, which patterns caught it, when and
//! at what temperature) and produces ranked [`Finding`]s with plain-language
//! explanations and tuning suggestions for overclockers.
//!
//! The rules are heuristics: they point at the most likely cause, they
//! cannot prove it. All statistics are computed from the recorded error
//! sample (up to [`crate::MAX_RECORDED_ERRORS`] per pattern execution).

use crate::errors::FaultClassification;
use crate::result::TestRunResult;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// Overall outcome of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// At least the requested passes ran, no errors of any kind.
    Pass,
    /// Wrong data was read back, or the hardware reported an
    /// uncorrectable error.
    Fail,
    /// No wrong data, but the hardware reported corrected errors during
    /// the run: the configuration is not stable.
    Unstable,
    /// Stopped before the requested passes completed, with no errors so far.
    Incomplete,
}

impl core::fmt::Display for Verdict {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Unstable => "UNSTABLE",
            Verdict::Incomplete => "INCOMPLETE",
        })
    }
}

/// How sure a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Context or a weak hint.
    Info,
    /// Plausible explanation.
    Medium,
    /// Strongly supported by the data.
    High,
}

/// What a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// The same cell fails the same way repeatedly.
    StuckBit,
    /// Errors concentrate in one byte lane (one DQ group / one chip).
    ByteLane,
    /// Data appeared at the wrong address.
    AddressFault,
    /// Errors only after memory was left idle.
    Retention,
    /// Errors after repeated row activation.
    Disturbance,
    /// Random errors across many bits: timings or voltages.
    TimingOrVoltage,
    /// A pattern failed in some passes but not others.
    Intermittent,
    /// Errors correlate with high temperature or appear late.
    Thermal,
    /// The CPU / firmware / OS reported hardware memory errors.
    HardwareReported,
    /// A pattern became markedly slower during the run.
    Slowdown,
    /// Something reduced the test's ability to find errors.
    Coverage,
    /// Which memory module the errors are on (pre-boot tests only, where
    /// physical addresses are known).
    Location,
}

/// One diagnostic conclusion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    /// Category.
    pub kind: FindingKind,
    /// How well the data supports it.
    pub confidence: Confidence,
    /// One-line summary.
    pub title: String,
    /// Explanation of the evidence.
    pub detail: String,
    /// What to try next.
    pub suggestions: Vec<String>,
}

/// Error count of a bit mask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskCount {
    /// XOR of expected and actual value.
    pub mask: u64,
    /// How many recorded errors had exactly this mask.
    pub count: usize,
}

/// Errors per pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternErrors {
    /// Pattern name.
    pub pattern: String,
    /// Times the pattern ran.
    pub executions: usize,
    /// Times it found errors.
    pub failed_executions: usize,
    /// Total errors it found.
    pub errors: usize,
}

/// A pattern that got slower during the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Slowdown {
    /// Pattern name.
    pub pattern: String,
    /// Mean duration of the first quarter of its executions (ms).
    pub early_ms: u64,
    /// Mean duration of the last quarter of its executions (ms).
    pub late_ms: u64,
    /// Increase in percent.
    pub percent: f64,
}

/// Facts about the run that do not come from the pattern results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalysisContext {
    /// Corrected hardware errors reported during the run (WHEA, EDAC, MCA).
    pub hardware_corrected: usize,
    /// Uncorrected / fatal hardware errors reported during the run.
    pub hardware_uncorrected: usize,
    /// Whether the hardware error source could be read at all.
    pub hardware_monitored: bool,
    /// Passes the user asked for.
    pub requested_passes: usize,
    /// The run was stopped early by the user.
    pub interrupted: bool,
    /// Whether the test memory was locked in RAM (`None` = not applicable).
    pub memory_locked: Option<bool>,
}

/// Result of [`analyze`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    /// Overall outcome.
    pub verdict: Verdict,
    /// One-sentence summary.
    pub headline: String,
    /// Recorded errors the statistics are based on.
    pub errors_analyzed: usize,
    /// Errors per bit position 0–63 (a bit counts once per error it flipped in).
    pub bit_errors: Vec<u64>,
    /// Errors per byte lane 0–7 (bits 8n..8n+7).
    pub byte_lane_errors: Vec<u64>,
    /// Bits read as 1 that were written as 0.
    pub flips_to_one: u64,
    /// Bits read as 0 that were written as 1.
    pub flips_to_zero: u64,
    /// Errors with more than one wrong bit in the same word.
    pub multi_bit_errors: usize,
    /// Distinct failing addresses.
    pub unique_addresses: usize,
    /// Addresses that failed in more than one execution.
    pub repeated_addresses: usize,
    /// Most frequent error masks.
    pub top_masks: Vec<MaskCount>,
    /// Errors per pattern.
    pub patterns: Vec<PatternErrors>,
    /// Start of the first failing execution, ms after the run started.
    pub first_error_ms: Option<u64>,
    /// Patterns that slowed down.
    pub slowdowns: Vec<Slowdown>,
    /// Conclusions, most confident first.
    pub findings: Vec<Finding>,
}

fn s(v: &str) -> String {
    v.to_string()
}

fn minutes(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Add a finding ahead of existing findings of the same confidence.
pub fn add_finding(analysis: &mut Analysis, finding: Finding) {
    analysis.findings.insert(0, finding);
    analysis
        .findings
        .sort_by_key(|f| core::cmp::Reverse(f.confidence));
}

/// Analyse a finished run.
pub fn analyze(result: &TestRunResult, ctx: &AnalysisContext) -> Analysis {
    let mut bit_errors = vec![0u64; 64];
    let mut byte_lane_errors = vec![0u64; 8];
    let mut flips_to_one = 0u64;
    let mut flips_to_zero = 0u64;
    let mut multi_bit_errors = 0usize;
    let mut masks: BTreeMap<u64, usize> = BTreeMap::new();
    // address -> (executions it failed in, last execution index seen)
    // Per address: executions it failed in, last execution seen.
    let mut addresses: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    // Per (address, mask): how many reads returned exactly that error.
    let mut cell_hits: BTreeMap<(usize, u64), usize> = BTreeMap::new();
    let mut aliasing = 0usize;
    let mut errors_analyzed = 0usize;

    let mut patterns: Vec<PatternErrors> = Vec::new();
    let mut first_error_ms: Option<u64> = None;

    for (exec, p) in result.pattern_results.iter().enumerate() {
        let entry = match patterns.iter_mut().position(|e| e.pattern == p.pattern) {
            Some(i) => &mut patterns[i],
            None => {
                patterns.push(PatternErrors {
                    pattern: p.pattern.clone(),
                    executions: 0,
                    failed_executions: 0,
                    errors: 0,
                });
                patterns.last_mut().expect("just pushed")
            }
        };
        entry.executions += 1;
        entry.errors += p.error_count;
        if p.error_count > 0 {
            entry.failed_executions += 1;
            first_error_ms = Some(first_error_ms.map_or(p.started_ms, |f| f.min(p.started_ms)));
        }
        for e in &p.errors {
            errors_analyzed += 1;
            let mask = e.expected ^ e.actual;
            for (bit, slot) in bit_errors.iter_mut().enumerate() {
                if mask & (1 << bit) != 0 {
                    *slot += 1;
                }
            }
            for (lane, slot) in byte_lane_errors.iter_mut().enumerate() {
                if (mask >> (lane * 8)) & 0xFF != 0 {
                    *slot += 1;
                }
            }
            flips_to_one += u64::from((mask & e.actual).count_ones());
            flips_to_zero += u64::from((mask & e.expected).count_ones());
            if mask.count_ones() > 1 {
                multi_bit_errors += 1;
            }
            *masks.entry(mask).or_default() += 1;
            *cell_hits.entry((e.address, mask)).or_default() += 1;
            let a = addresses.entry(e.address).or_insert((0, usize::MAX));
            if a.1 != exec {
                a.0 += 1;
                a.1 = exec;
            }
            if matches!(
                e.classification,
                FaultClassification::AddressAliasing { .. }
            ) {
                aliasing += 1;
            }
        }
    }

    let mut top_masks: Vec<MaskCount> = masks
        .iter()
        .map(|(&mask, &count)| MaskCount { mask, count })
        .collect();
    top_masks.sort_by(|a, b| b.count.cmp(&a.count).then(a.mask.cmp(&b.mask)));
    top_masks.truncate(5);

    let unique_addresses = addresses.len();
    let repeated_addresses = addresses.values().filter(|(n, _)| *n >= 2).count();
    let slowdowns = find_slowdowns(result);

    let mut findings = Vec::new();
    let total_errors = result.total_errors;

    if errors_analyzed > 0 {
        let distinct_bits = bit_errors.iter().filter(|&&c| c > 0).count();
        let busy_lanes = byte_lane_errors.iter().filter(|&&c| c > 0).count();
        let top = &top_masks[0];
        let pattern_errors = |name: &str| {
            patterns
                .iter()
                .find(|p| p.pattern == name)
                .map_or(0, |p| p.errors)
        };
        let failing_patterns = patterns.iter().filter(|p| p.errors > 0).count();

        // 1. Same cell, same bit, every time: across test runs, or on
        // several reads within one run (march tests read each cell many
        // times with different expected values).
        let single_bit_top = top.mask.count_ones() == 1;
        let consistent_cells = cell_hits
            .iter()
            .filter(|(&(_, m), &n)| m == top.mask && n >= 3)
            .count();
        if (repeated_addresses > 0 || consistent_cells > 0)
            && single_bit_top
            && top.count * 2 >= errors_analyzed
        {
            let bit = top.mask.trailing_zeros();
            let confidence = if failing_patterns >= 2 {
                Confidence::High
            } else {
                Confidence::Medium
            };
            findings.push(Finding {
                kind: FindingKind::StuckBit,
                confidence,
                title: format!("Bit {bit} fails repeatedly at the same address(es)"),
                detail: format!(
                    "{} {} of {errors_analyzed} recorded errors are the same single-bit error \
                     (mask {:#018x}). A cell that fails the same way every time is usually \
                     a hardware defect rather than marginal tuning.",
                    if repeated_addresses > 0 {
                        format!(
                            "{repeated_addresses} address(es) failed in more than one test run, and"
                        )
                    } else {
                        format!("{consistent_cells} address(es) failed on 3 or more reads, and")
                    },
                    top.count,
                    top.mask
                ),
                suggestions: vec![
                    s("Re-test at stock (JEDEC/XMP-off) settings. If it still fails, the module is faulty."),
                    s("Test modules one at a time to find which one holds the bad cell."),
                ],
            });
        }

        // 2. One byte lane.
        let (lane, lane_count) = byte_lane_errors
            .iter()
            .copied()
            .enumerate()
            .max_by_key(|&(_, c)| c)
            .unwrap_or((0, 0));
        if errors_analyzed >= 3
            && distinct_bits >= 2
            && lane_count as f64 >= 0.85 * errors_analyzed as f64
            && busy_lanes <= 2
        {
            findings.push(Finding {
                kind: FindingKind::ByteLane,
                confidence: Confidence::Medium,
                title: format!(
                    "Errors concentrate in byte lane {lane} (bits {}-{})",
                    lane * 8,
                    lane * 8 + 7
                ),
                detail: format!(
                    "{lane_count} of {errors_analyzed} errors involve byte lane {lane} while \
                     several different bits fail. One byte lane maps to one DRAM chip / DQ \
                     group, which points at signal integrity on that group or one weak chip. \
                     (On DDR5, bits n and n+32 travel on the same data line.)"
                ),
                suggestions: vec![
                    s("Adjust termination: ProcODT, RttNom / RttWr / RttPark (DDR4) or the DDR5 RTT and ODT settings."),
                    s("Adjust DRAM voltages (VDD / VDDQ) and IMC voltage (VSOC on AMD, VCCSA / VDDQ TX on Intel)."),
                    s("If it fails at stock settings, one chip on a module is likely faulty."),
                ],
            });
        }

        // 3. Address faults.
        let aoa = pattern_errors("Address-own-address (AOA)");
        if aliasing > 0 || (aoa > 0 && aoa == total_errors) {
            findings.push(Finding {
                kind: FindingKind::AddressFault,
                confidence: if aliasing > 0 {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
                title: s("Data appeared at the wrong address"),
                detail: format!(
                    "{aliasing} error(s) read back another location's address tag. Address or \
                     command errors usually come from the memory controller or command bus, \
                     not from individual cells."
                ),
                suggestions: vec![
                    s("Use command rate 2T and/or enable Gear Down Mode."),
                    s("Raise the memory-controller voltage (VSOC / VCCSA) a little, or lower the frequency."),
                    s("At stock settings, reseat the modules and test each slot separately."),
                ],
            });
        }

        // 4. Retention.
        let fade = pattern_errors("Bit fade");
        if fade > 0 {
            let only = fade == total_errors;
            findings.push(Finding {
                kind: FindingKind::Retention,
                confidence: if only {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
                title: s("Data faded while memory sat idle"),
                detail: format!(
                    "The bit-fade test found {fade} error(s){}. Cells lost their charge between \
                     refreshes.",
                    if only {
                        " and no other test failed"
                    } else {
                        ""
                    }
                ),
                suggestions: vec![
                    s("Lower tREFI (refresh more often) or raise tRFC."),
                    s("Check DRAM temperature: above about 85 °C refresh must be doubled, and tight DDR5 often fails above 50-60 °C. Improve airflow over the modules."),
                ],
            });
        }

        // 5. Disturbance.
        let rows = pattern_errors("Row stress");
        if rows > 0 && !findings.iter().any(|f| f.kind == FindingKind::StuckBit) {
            findings.push(Finding {
                kind: FindingKind::Disturbance,
                confidence: if rows == total_errors {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
                title: s("Errors after repeated row activation"),
                detail: format!(
                    "The row-stress test found {rows} error(s): re-opening the same rows many \
                     times disturbed nearby data (row-hammer-like behaviour)."
                ),
                suggestions: vec![
                    s("Loosen tRAS / tRC and tRFC, or lower tREFI."),
                    s("On DDR5, keep refresh management (RFM) enabled."),
                    s("At stock settings this indicates modules that are susceptible to row hammer."),
                ],
            });
        }

        // 6. Random errors: timings / voltage.
        let repeat_share = if unique_addresses > 0 {
            repeated_addresses as f64 / unique_addresses as f64
        } else {
            0.0
        };
        if (busy_lanes >= 3 || distinct_bits >= 8)
            && repeat_share < 0.2
            && !findings
                .iter()
                .any(|f| matches!(f.kind, FindingKind::StuckBit | FindingKind::Retention))
        {
            findings.push(Finding {
                kind: FindingKind::TimingOrVoltage,
                confidence: if errors_analyzed >= 10 {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
                title: s("Random errors across many bits: timings or voltage"),
                detail: format!(
                    "Errors hit {distinct_bits} different bits in {busy_lanes} byte lanes and \
                     rarely repeat at the same address. Scattered, non-repeating errors are \
                     the signature of timings that are too tight or voltages that are too low, \
                     not of a bad cell."
                ),
                suggestions: vec![
                    s("Loosen the timing you changed last. Common culprits: tRFC, tRRD_S / tRRD_L, tFAW, tWR, tRTP, tWTR, tCWL."),
                    s("Raise DRAM voltage (VDD / VDDQ) and memory-controller voltage (VSOC / VCCSA / VDDIO) in small steps."),
                    s("Check DRAM temperature under load; many tight settings only fail when warm."),
                ],
            });
        }

        // 7. Intermittent.
        if let Some(p) = patterns
            .iter()
            .filter(|p| p.executions >= 2 && p.failed_executions > 0)
            .find(|p| p.failed_executions < p.executions)
        {
            findings.push(Finding {
                kind: FindingKind::Intermittent,
                confidence: Confidence::Medium,
                title: format!(
                    "Intermittent: {} failed in {} of {} runs",
                    p.pattern, p.failed_executions, p.executions
                ),
                detail: s(
                    "The same test passed at other times, so the failure depends on conditions \
                     (temperature, load, timing margins) rather than on a permanently bad cell.",
                ),
                suggestions: vec![s(
                    "Treat the setting as unstable. After each change, test at least as long as \
                     it took to fail here.",
                )],
            });
        }

        // 8. Thermal / late errors.
        let fail_temps: Vec<f32> = result
            .pattern_results
            .iter()
            .filter(|p| p.error_count > 0)
            .filter_map(|p| p.temperature_c)
            .collect();
        let first = first_error_ms.unwrap_or(0);
        let pass_temps_before: Vec<f32> = result
            .pattern_results
            .iter()
            .filter(|p| p.error_count == 0 && p.started_ms < first)
            .filter_map(|p| p.temperature_c)
            .collect();
        if let (Some(min_fail), Some(max_pass)) = (
            fail_temps.iter().copied().reduce(f32::min),
            pass_temps_before.iter().copied().reduce(f32::max),
        ) {
            if min_fail >= max_pass + 3.0 {
                findings.push(Finding {
                    kind: FindingKind::Thermal,
                    confidence: Confidence::Medium,
                    title: format!("Errors started only once the system reached {min_fail:.0} °C"),
                    detail: format!(
                        "All failing tests ran at {min_fail:.0} °C or more, while the tests \
                         before the first error ran at up to {max_pass:.0} °C."
                    ),
                    suggestions: vec![
                        s("Improve airflow over the memory modules, or add a fan."),
                        s("Settings that only fail when warm need looser timings (often tRFC / tREFI) or a bit more voltage."),
                    ],
                });
            }
        }
        if first >= 10 * 60 * 1000 && first * 2 >= result.total_duration_ms {
            findings.push(Finding {
                kind: FindingKind::Thermal,
                confidence: Confidence::Info,
                title: format!("First error after {}", minutes(first)),
                detail: s(
                    "Short tests would have passed. Errors that need a long run usually depend \
                     on heat soak or on rare timing combinations.",
                ),
                suggestions: vec![s(
                    "When validating a change, run at least this long, ideally several hours.",
                )],
            });
        }
    }

    // 9. Hardware-reported errors.
    if ctx.hardware_corrected > 0 || ctx.hardware_uncorrected > 0 {
        findings.push(Finding {
            kind: FindingKind::HardwareReported,
            confidence: Confidence::High,
            title: format!(
                "Hardware reported {} corrected and {} uncorrected error(s)",
                ctx.hardware_corrected, ctx.hardware_uncorrected
            ),
            detail: s(
                "The CPU, firmware or OS logged machine-check / ECC errors while the test ran. \
                 Corrected errors mean the hardware caught and fixed bad data (ECC) or retried \
                 a transfer; DimmScope cannot see those, but they still mean the configuration \
                 is not stable. On some platforms they can also come from the CPU cache or \
                 interconnect (e.g. Infinity Fabric) rather than from DRAM.",
            ),
            suggestions: vec![
                s("Treat this as a failure for overclocking purposes."),
                s("If the errors name a memory controller or DIMM, start there; if they name the cache or fabric, look at FCLK / UCLK, VSOC or CPU voltage."),
            ],
        });
    }

    // 10. Slowdowns.
    for sd in &slowdowns {
        findings.push(Finding {
            kind: FindingKind::Slowdown,
            confidence: Confidence::Info,
            title: format!(
                "{} became {:.0}% slower during the run",
                sd.pattern, sd.percent
            ),
            detail: format!(
                "Early runs took {} ms on average, late runs {} ms. Possible causes: thermal \
                 throttling of the CPU or memory, background activity, or memory-controller \
                 retries.",
                sd.early_ms, sd.late_ms
            ),
            suggestions: vec![s(
                "Check CPU and DRAM temperatures and close background programs.",
            )],
        });
    }

    // 11. Coverage.
    if ctx.memory_locked == Some(false) {
        findings.push(Finding {
            kind: FindingKind::Coverage,
            confidence: Confidence::Info,
            title: s("Test memory was not locked in RAM"),
            detail: s(
                "The OS may have moved parts of the buffer to disk during the run, so those \
                 parts were not tested in RAM.",
            ),
            suggestions: vec![s(
                "Run as administrator/root, or grant the right to lock memory, and test less \
                 than the free memory.",
            )],
        });
    }

    findings.sort_by_key(|f| core::cmp::Reverse(f.confidence));

    let verdict = if total_errors > 0 || ctx.hardware_uncorrected > 0 {
        Verdict::Fail
    } else if ctx.hardware_corrected > 0 {
        Verdict::Unstable
    } else if ctx.interrupted || result.passes_completed < ctx.requested_passes.max(1) {
        Verdict::Incomplete
    } else {
        Verdict::Pass
    };

    let gib = result.memory_size_bytes as f64 / (1u64 << 30) as f64;
    let duration = minutes(result.total_duration_ms);
    let headline = match verdict {
        Verdict::Pass => format!(
            "No errors in {} pass(es) over {gib:.2} GiB ({duration}).",
            result.passes_completed
        ),
        Verdict::Fail => {
            // Name a cause; where errors happened or that the hardware also
            // noticed them is reported in the findings, not as the cause.
            let cause = findings
                .iter()
                .find(|f| {
                    f.confidence >= Confidence::Medium
                        && !matches!(
                            f.kind,
                            FindingKind::Intermittent
                                | FindingKind::HardwareReported
                                | FindingKind::Location
                        )
                })
                .map(|f| format!(" Most likely: {}.", lower_first(&f.title)))
                .unwrap_or_default();
            format!(
                "{total_errors} error(s) in {} of {} test runs.{cause}",
                result.patterns_failed, result.patterns_run
            )
        }
        Verdict::Unstable => format!(
            "No wrong data was read, but the hardware reported {} corrected error(s).",
            ctx.hardware_corrected
        ),
        Verdict::Incomplete => format!(
            "Stopped after {} of {} pass(es) ({duration}) with no errors so far.",
            result.passes_completed,
            ctx.requested_passes.max(1)
        ),
    };

    Analysis {
        verdict,
        headline,
        errors_analyzed,
        bit_errors,
        byte_lane_errors,
        flips_to_one,
        flips_to_zero,
        multi_bit_errors,
        unique_addresses,
        repeated_addresses,
        top_masks,
        patterns,
        first_error_ms,
        slowdowns,
        findings,
    }
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Patterns whose late executions are ≥10% slower than their early ones.
fn find_slowdowns(result: &TestRunResult) -> Vec<Slowdown> {
    let mut by_pattern: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for p in &result.pattern_results {
        by_pattern
            .entry(&p.pattern)
            .or_default()
            .push(p.duration_ms);
    }
    let mut out = Vec::new();
    for (name, durations) in by_pattern {
        if durations.len() < 4 || durations.iter().any(|&d| d < 200) {
            continue;
        }
        let q = durations.len().div_ceil(4);
        let early = durations[..q].iter().sum::<u64>() / q as u64;
        let late = durations[durations.len() - q..].iter().sum::<u64>() / q as u64;
        if early == 0 {
            continue;
        }
        let percent = (late as f64 - early as f64) * 100.0 / early as f64;
        if percent >= 10.0 {
            out.push(Slowdown {
                pattern: name.to_string(),
                early_ms: early,
                late_ms: late,
                percent,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::{PatternResult, TestError};
    use crate::errors::Severity;

    fn err(address: usize, expected: u64, actual: u64) -> TestError {
        TestError {
            address,
            expected,
            actual,
            severity: Severity::Critical,
            classification: FaultClassification::from_values(expected, actual),
        }
    }

    fn run_with(execs: &[(&str, Vec<TestError>)]) -> TestRunResult {
        let mut r = TestRunResult::new(1 << 30);
        for (i, (name, errors)) in execs.iter().enumerate() {
            r.record(
                i / 2,
                name,
                PatternResult {
                    passed: errors.is_empty(),
                    error_count: errors.len(),
                    errors: errors.clone(),
                    duration_ms: 1000,
                },
            );
        }
        r.passes_completed = 1;
        r
    }

    fn ctx() -> AnalysisContext {
        AnalysisContext {
            requested_passes: 1,
            hardware_monitored: true,
            ..AnalysisContext::default()
        }
    }

    #[test]
    fn clean_run_passes() {
        let r = run_with(&[("March C-", vec![])]);
        let a = analyze(&r, &ctx());
        assert_eq!(a.verdict, Verdict::Pass);
        assert!(a.findings.is_empty());
    }

    #[test]
    fn one_run_reading_a_stuck_cell_many_times_is_a_stuck_bit() {
        let e = vec![err(100, 0, 1 << 5); 17];
        let r = run_with(&[("March C-", e)]);
        let a = analyze(
            &r,
            &AnalysisContext {
                hardware_corrected: 1,
                ..ctx()
            },
        );
        assert!(a.findings.iter().any(|f| f.kind == FindingKind::StuckBit));
        // The cause, not the hardware-error count, leads the headline.
        assert!(a.headline.contains("bit 5"), "{}", a.headline);
    }

    #[test]
    fn repeated_single_bit_is_a_stuck_bit() {
        let e = vec![err(100, 0, 1 << 9)];
        let r = run_with(&[("March C-", e.clone()), ("Checkerboard", e)]);
        let a = analyze(&r, &ctx());
        assert_eq!(a.verdict, Verdict::Fail);
        assert_eq!(a.findings[0].kind, FindingKind::StuckBit);
        assert_eq!(a.findings[0].confidence, Confidence::High);
        assert_eq!(a.bit_errors[9], 2);
        assert_eq!(a.repeated_addresses, 1);
        assert!(a.headline.contains("bit 9"));
    }

    #[test]
    fn scattered_errors_point_at_timings() {
        let e: Vec<TestError> = (0..20)
            .map(|i| err(i * 1000, 0, 1u64 << ((i * 7) % 64)))
            .collect();
        let r = run_with(&[("Random data", e)]);
        let a = analyze(&r, &ctx());
        assert!(a
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::TimingOrVoltage && f.confidence == Confidence::High));
    }

    #[test]
    fn one_lane_errors() {
        let e: Vec<TestError> = (0..10)
            .map(|i| err(i * 64, 0, 1u64 << (16 + (i % 8))))
            .collect();
        let a = analyze(&run_with(&[("Random data", e)]), &ctx());
        assert!(a.findings.iter().any(|f| f.kind == FindingKind::ByteLane));
        assert_eq!(a.byte_lane_errors[2], 10);
    }

    #[test]
    fn bit_fade_only_is_retention() {
        let e = vec![err(5, u64::MAX, u64::MAX ^ 4)];
        let r = run_with(&[("March C-", vec![]), ("Bit fade", e)]);
        let a = analyze(&r, &ctx());
        assert_eq!(a.findings[0].kind, FindingKind::Retention);
        assert_eq!(a.flips_to_zero, 1);
    }

    #[test]
    fn hardware_errors_make_a_clean_run_unstable() {
        let r = run_with(&[("March C-", vec![])]);
        let a = analyze(
            &r,
            &AnalysisContext {
                hardware_corrected: 2,
                ..ctx()
            },
        );
        assert_eq!(a.verdict, Verdict::Unstable);
        assert_eq!(a.findings[0].kind, FindingKind::HardwareReported);
    }

    #[test]
    fn interrupted_clean_run_is_incomplete() {
        let mut r = run_with(&[("March C-", vec![])]);
        r.passes_completed = 0;
        let a = analyze(&r, &ctx());
        assert_eq!(a.verdict, Verdict::Incomplete);
    }

    #[test]
    fn thermal_and_intermittent() {
        let mut r = run_with(&[
            ("Random data", vec![]),
            ("Random data", vec![]),
            ("Random data", vec![err(8, 0, 2)]),
        ]);
        for (i, p) in r.pattern_results.iter_mut().enumerate() {
            p.started_ms = i as u64 * 1000;
            p.temperature_c = Some(50.0 + 10.0 * i as f32);
        }
        let a = analyze(&r, &ctx());
        assert!(a.findings.iter().any(|f| f.kind == FindingKind::Thermal));
        assert!(a
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::Intermittent));
        assert_eq!(a.first_error_ms, Some(2000));
    }

    #[test]
    fn slowdown_detected() {
        let mut r = TestRunResult::new(1024);
        for d in [1000u64, 1000, 1000, 1000, 1300, 1300, 1300, 1300] {
            r.record(
                0,
                "March C-",
                PatternResult {
                    passed: true,
                    duration_ms: d,
                    ..PatternResult::default()
                },
            );
        }
        r.passes_completed = 8;
        let a = analyze(&r, &ctx());
        assert_eq!(a.slowdowns.len(), 1);
        assert!((a.slowdowns[0].percent - 30.0).abs() < 0.01);
        assert_eq!(a.verdict, Verdict::Pass);
    }
}
