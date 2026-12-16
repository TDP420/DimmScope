//! Self-test: proves the detection pipeline works on this machine.
//!
//! [`run_simulated`] injects known faults into [`SimulatedMemory`] and checks
//! that each one is caught by the patterns that are supposed to catch it,
//! and that the analysis names the right cause. [`run_on_buffer`] runs real
//! patterns over a real RAM buffer while flipping bits on chosen reads, which
//! proves the volatile access, error recording and address reporting work
//! with the compiler and CPU actually in use.

use crate::algorithms::{run_builtin_on, Memory, SliceMemory, BUILTIN_PATTERNS};
use crate::analysis::{analyze, AnalysisContext, FindingKind};
use crate::errors::FaultClassification;
use crate::result::TestRunResult;
use crate::sim::SimulatedMemory;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// Outcome of one self-test check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestCheck {
    /// What was checked.
    pub name: String,
    /// Whether it behaved as expected.
    pub passed: bool,
    /// Details (which patterns missed, unexpected errors, ...).
    pub detail: String,
}

/// All self-test checks.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SelfTestReport {
    /// Individual checks.
    pub checks: Vec<SelfTestCheck>,
}

impl SelfTestReport {
    /// Whether every check passed.
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.passed)
    }
}

const SIM_WORDS: usize = 512;

fn check(name: &str, missed: Vec<&str>, extra: &str) -> SelfTestCheck {
    let passed = missed.is_empty();
    let detail = if passed {
        extra.to_string()
    } else {
        format!("not detected by: {}", missed.join(", "))
    };
    SelfTestCheck {
        name: name.to_string(),
        passed,
        detail,
    }
}

/// Patterns in `ids` that do NOT detect the fault set up by `setup`.
fn missed_by<'a>(ids: &[&'a str], setup: impl Fn(&mut SimulatedMemory)) -> Vec<&'a str> {
    ids.iter()
        .copied()
        .filter(|id| {
            let mut m = SimulatedMemory::new(SIM_WORDS);
            setup(&mut m);
            run_builtin_on(id, 1, &mut m, false).is_some_and(|r| r.passed)
        })
        .collect()
}

/// Inject simulated faults and check that they are detected and diagnosed.
pub fn run_simulated() -> SelfTestReport {
    let mut checks = Vec::new();

    let clean: Vec<&str> = BUILTIN_PATTERNS
        .iter()
        .copied()
        .filter(|id| {
            let mut m = SimulatedMemory::new(SIM_WORDS);
            !run_builtin_on(id, 1, &mut m, false).is_some_and(|r| r.passed)
        })
        .collect();
    checks.push(SelfTestCheck {
        name: "No false errors on fault-free memory".to_string(),
        passed: clean.is_empty(),
        detail: if clean.is_empty() {
            format!("{} patterns", BUILTIN_PATTERNS.len())
        } else {
            format!("false errors from: {}", clean.join(", "))
        },
    });

    for (bit, val) in [(0u32, false), (31, true), (63, false)] {
        let missed = missed_by(BUILTIN_PATTERNS, |m| m.stuck.push((200, bit, val)));
        checks.push(check(
            &format!(
                "Stuck-at-{} on bit {bit} is caught by every pattern",
                val as u8
            ),
            missed,
            "",
        ));
    }

    let missed = missed_by(&["march-c", "march-c-", "march-lr", "aoa"], |m| {
        m.alias = Some((300, 301))
    });
    let mut m = SimulatedMemory::new(SIM_WORDS);
    m.alias = Some((300, 301));
    let classified = run_builtin_on("aoa", 1, &mut m, false).is_some_and(|r| {
        r.errors.iter().any(|e| {
            matches!(
                e.classification,
                FaultClassification::AddressAliasing { .. }
            )
        })
    });
    let mut c = check("Address-decoder fault is caught and classified", missed, "");
    if c.passed && !classified {
        c.passed = false;
        c.detail = "AOA did not classify the fault as address aliasing".to_string();
    }
    checks.push(c);

    checks.push(check(
        "Coupling fault between cells is caught",
        missed_by(&["march-c", "march-c-", "moving-inversions"], |m| {
            m.coupling = Some((120, 121, 6))
        }),
        "",
    ));

    checks.push(check(
        "Retention (refresh) fault is caught by bit fade",
        missed_by(&["bit-fade"], |m| m.weak.push((77, 12))),
        "",
    ));

    checks.push(check(
        "Intermittent fault is caught",
        missed_by(&["moving-inversions-random", "march-c-"], |m| {
            m.intermittent = Some((90, 44, 3))
        }),
        "",
    ));

    // The analysis must name a stuck bit as such.
    let mut result = TestRunResult::new(SIM_WORDS * 8);
    for id in ["march-c-", "checkerboard"] {
        let mut m = SimulatedMemory::new(SIM_WORDS);
        m.stuck.push((222, 17, true));
        if let Some(r) = run_builtin_on(id, 1, &mut m, false) {
            result.record(0, id, r);
        }
    }
    result.passes_completed = 1;
    let analysis = analyze(
        &result,
        &AnalysisContext {
            requested_passes: 1,
            ..AnalysisContext::default()
        },
    );
    let named = analysis
        .findings
        .first()
        .is_some_and(|f| f.kind == FindingKind::StuckBit);
    checks.push(SelfTestCheck {
        name: "Diagnosis identifies a stuck bit".to_string(),
        passed: named,
        detail: analysis.headline,
    });

    SelfTestReport { checks }
}

/// Memory wrapper that flips bits on reads of chosen words.
struct Injecting<'a> {
    inner: SliceMemory<'a>,
    faults: &'a [(usize, u32)],
}

impl Memory for Injecting<'_> {
    fn len(&self) -> usize {
        self.inner.len()
    }
    fn read(&mut self, index: usize) -> u64 {
        let mut v = self.inner.read(index);
        for &(i, bit) in self.faults {
            if i == index {
                v ^= 1 << bit;
            }
        }
        v
    }
    fn write(&mut self, index: usize, value: u64) {
        self.inner.write(index, value)
    }
    fn fence(&mut self) {
        self.inner.fence()
    }
    fn base(&self) -> usize {
        self.inner.base()
    }
}

/// Run patterns over a real buffer while injecting bit flips on reads.
///
/// Errors must appear exactly at the injected words. Errors anywhere else
/// are real memory errors and are reported as such. `buffer` should hold at
/// least 4096 words.
pub fn run_on_buffer(buffer: &mut [u64]) -> SelfTestCheck {
    let n = buffer.len();
    let name = "Injected faults are caught in real RAM".to_string();
    if n < 64 {
        return SelfTestCheck {
            name,
            passed: false,
            detail: "buffer too small".to_string(),
        };
    }
    let faults = [(n / 7, 3u32), (n / 2, 33), (n - 5, 63)];
    let mut problems: Vec<String> = Vec::new();
    for id in ["march-c-", "random", "moving-inversions-random"] {
        let mut mem = Injecting {
            inner: SliceMemory::new(buffer, false, 0),
            faults: &faults,
        };
        let Some(r) = run_builtin_on(id, 7, &mut mem, false) else {
            continue;
        };
        for &(addr, _) in &faults {
            if !r.errors.iter().any(|e| e.address == addr) {
                problems.push(format!("{id} missed word {addr}"));
            }
        }
        let unexpected: Vec<usize> = r
            .errors
            .iter()
            .map(|e| e.address)
            .filter(|a| !faults.iter().any(|f| f.0 == *a))
            .collect();
        if !unexpected.is_empty() {
            problems.push(format!(
                "{id} found {} REAL error(s), first at word {} - this memory may be faulty",
                unexpected.len(),
                unexpected[0]
            ));
        }
    }
    SelfTestCheck {
        name,
        passed: problems.is_empty(),
        detail: if problems.is_empty() {
            format!(
                "{} injected flips found in {} KiB",
                faults.len(),
                n * 8 / 1024
            )
        } else {
            problems.join("; ")
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_self_test_passes() {
        let r = run_simulated();
        for c in &r.checks {
            assert!(c.passed, "{}: {}", c.name, c.detail);
        }
        assert!(r.passed());
    }

    #[test]
    fn buffer_self_test_passes() {
        let mut buf = alloc::vec![0u64; 8192];
        let c = run_on_buffer(&mut buf);
        assert!(c.passed, "{}", c.detail);
    }
}
