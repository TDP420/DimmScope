//! Stress patterns aimed at marginal (overclocked or failing) memory.
//!
//! The March tests in [`crate::algorithms`] target classic cell faults. The
//! patterns here target what usually breaks when frequency, timings or
//! voltages are pushed: data-dependent errors under heavy traffic (moving
//! inversions), cache/buffer effects (modulo-20), charge retention / refresh
//! (bit fade) and disturbance between rows (row stress).

use crate::algorithms::{
    fill_verify, mix64, slice_runner, ErrorCollector, Memory, PatternOptions, PatternResult,
    SliceMemory, TestPattern,
};

/// Run one moving-inversions sweep with per-address values `value(i)`:
/// fill ascending; ascending check-and-invert; descending check-and-restore.
/// Returns `true` if the collector asked to stop.
fn moving_inversion<M, F>(mem: &mut M, sink: &mut ErrorCollector, value: F) -> bool
where
    M: Memory + ?Sized,
    F: Fn(usize) -> u64,
{
    let n = mem.len();
    for i in 0..n {
        mem.write(i, value(i));
    }
    mem.fence();
    for i in 0..n {
        if sink.check(mem, i, value(i)) {
            return true;
        }
        mem.write(i, !value(i));
    }
    mem.fence();
    for i in (0..n).rev() {
        if sink.check(mem, i, !value(i)) {
            return true;
        }
        mem.write(i, value(i));
    }
    mem.fence();
    false
}

/// Backgrounds for [`MovingInversions`]: all zeros, alternating bits, and an
/// 8-bit walking one replicated into every byte.
fn moving_inversion_backgrounds() -> impl Iterator<Item = u64> {
    [0u64, 0x5555_5555_5555_5555]
        .into_iter()
        .chain((0..8).map(|k| 0x0101_0101_0101_0101u64 << k))
}

/// Moving inversions with fixed backgrounds (zeros, 0x55…, walking byte).
#[derive(Debug, Clone, Copy, Default)]
pub struct MovingInversions;

impl MovingInversions {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        for bg in moving_inversion_backgrounds() {
            if moving_inversion(mem, &mut sink, |_| bg) {
                break;
            }
        }
        sink.finish()
    }
}

impl TestPattern for MovingInversions {
    fn name(&self) -> &str {
        "Moving inversions"
    }
    fn description(&self) -> &str {
        "Fill, then invert every word ascending and restore it descending (10 backgrounds)"
    }
    slice_runner!();
}

/// Moving inversions with per-word pseudo-random data.
#[derive(Debug, Clone, Copy)]
pub struct MovingInversionsRandom {
    seed: u64,
}

impl MovingInversionsRandom {
    /// Create with a seed; the same seed writes the same data.
    pub fn new(seed: u64) -> Self {
        Self { seed }
    }

    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let base = mem.base() as u64;
        for round in 0..2u64 {
            let seed = mix64(self.seed ^ round.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let value = |i: usize| mix64(seed ^ (base + i as u64));
            if moving_inversion(mem, &mut sink, value) {
                break;
            }
        }
        sink.finish()
    }
}

impl TestPattern for MovingInversionsRandom {
    fn name(&self) -> &str {
        "Moving inversions (random)"
    }
    fn description(&self) -> &str {
        "Moving inversions with seeded random data, which defeats data-dependent luck"
    }
    slice_runner!();
}

/// Modulo-20: one word in every 20 holds a pattern, the rest its complement.
///
/// The complement writes are repeated so that a stale copy in a cache or
/// write buffer cannot mask an error in the pattern words.
#[derive(Debug, Clone, Copy)]
pub struct Modulo20 {
    seed: u64,
}

impl Modulo20 {
    /// Create with a seed for the pattern word.
    pub fn new(seed: u64) -> Self {
        Self { seed }
    }

    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        let base = mem.base();
        let p = mix64(self.seed) | 1;
        for offset in 0..20 {
            let hit = |i: usize| (base + i) % 20 == offset;
            for i in 0..n {
                if hit(i) {
                    mem.write(i, p);
                }
            }
            for _ in 0..2 {
                for i in 0..n {
                    if !hit(i) {
                        mem.write(i, !p);
                    }
                }
            }
            mem.fence();
            for i in 0..n {
                let expected = if hit(i) { p } else { !p };
                if sink.check(mem, i, expected) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl TestPattern for Modulo20 {
    fn name(&self) -> &str {
        "Modulo-20"
    }
    fn description(&self) -> &str {
        "Pattern in every 20th word, complement elsewhere, written twice to beat caching"
    }
    slice_runner!();
}

/// Solid bits: the whole range alternates between all zeros and all ones.
#[derive(Debug, Clone, Copy, Default)]
pub struct SolidBits;

impl SolidBits {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        for k in 0..8u32 {
            let v = if k % 2 == 0 { 0 } else { u64::MAX };
            if fill_verify(mem, &mut sink, |_| v) {
                break;
            }
        }
        sink.finish()
    }
}

impl TestPattern for SolidBits {
    fn name(&self) -> &str {
        "Solid bits"
    }
    fn description(&self) -> &str {
        "Every bit switches together between 0 and 1, the heaviest switching load"
    }
    slice_runner!();
}

/// Default bit-fade wait per phase, in seconds.
pub const DEFAULT_BIT_FADE_SECS: u64 = 60;

/// Bit fade: write all zeros (then all ones), leave memory idle, verify.
///
/// Detects cells that lose their charge before the next refresh: too long a
/// refresh interval (tREFI), too short a refresh cycle (tRFC) or heat.
#[derive(Debug, Clone, Copy)]
pub struct BitFade {
    delay_ms: u64,
}

impl BitFade {
    /// Create with the idle time per phase in milliseconds.
    pub fn new(delay_ms: u64) -> Self {
        Self { delay_ms }
    }

    /// Idle time per phase in milliseconds.
    pub fn delay_ms(&self) -> u64 {
        self.delay_ms
    }

    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        for v in [0u64, u64::MAX] {
            for i in 0..n {
                mem.write(i, v);
            }
            mem.fence();
            mem.idle(self.delay_ms);
            for i in 0..n {
                if sink.check(mem, i, v) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl Default for BitFade {
    fn default() -> Self {
        Self::new(DEFAULT_BIT_FADE_SECS * 1000)
    }
}

impl TestPattern for BitFade {
    fn name(&self) -> &str {
        "Bit fade"
    }
    fn description(&self) -> &str {
        "Write 0s and 1s, leave memory idle, verify: refresh and retention problems"
    }
    slice_runner!();
}

/// Distances between hammered words, in bytes. The physical row size and
/// address mapping are unknown, so several plausible distances are tried.
const ROW_STRIDES_BYTES: [usize; 4] = [8 << 10, 64 << 10, 256 << 10, 1 << 20];
/// Word pairs hammered per stride.
const ROW_PAIRS: usize = 16;
/// Read iterations per pair.
const ROW_HAMMERS: usize = 100_000;

/// Row stress: repeatedly reads pairs of distant words, flushing them from
/// the cache each time so every read re-opens a DRAM row, then checks that
/// the surrounding data survived.
///
/// This is a row-hammer–style disturbance test. Without the memory
/// controller's address map the aggressor rows cannot be placed exactly, so
/// it is an approximation; on CPUs without a cache-flush instruction
/// (non-x86_64) the reads mostly hit the cache.
#[derive(Debug, Clone, Copy, Default)]
pub struct RowStress;

impl RowStress {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        self.run_with(mem, stop_on_error, ROW_HAMMERS)
    }

    fn run_with<M: Memory + ?Sized>(
        &self,
        mem: &mut M,
        stop_on_error: bool,
        hammers: usize,
    ) -> PatternResult {
        const A: u64 = 0x5555_5555_5555_5555;
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        let base = mem.base();
        for invert in [false, true] {
            let value = |i: usize| {
                let v = if (base + i).is_multiple_of(2) { A } else { !A };
                if invert {
                    !v
                } else {
                    v
                }
            };
            for i in 0..n {
                mem.write(i, value(i));
            }
            mem.fence();
            for stride_bytes in ROW_STRIDES_BYTES {
                let stride = stride_bytes / 8;
                if n <= stride {
                    continue;
                }
                let span = n - stride;
                for k in 0..ROW_PAIRS {
                    // Spread the pairs over the range, cache-line aligned.
                    let a = (k * span / ROW_PAIRS) & !7;
                    let b = a + stride;
                    for _ in 0..hammers {
                        let _ = mem.read(a);
                        let _ = mem.read(b);
                        mem.flush(a);
                        mem.flush(b);
                    }
                }
            }
            for i in 0..n {
                if sink.check(mem, i, value(i)) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl TestPattern for RowStress {
    fn name(&self) -> &str {
        "Row stress"
    }
    fn description(&self) -> &str {
        "Row-hammer-style: re-open distant rows 100k times each, then check neighbouring data"
    }
    slice_runner!();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimulatedMemory;

    type RunFn = fn(&mut SimulatedMemory, bool) -> PatternResult;

    fn all() -> [(&'static str, RunFn); 6] {
        [
            ("moving-inversions", |m, s| MovingInversions.run_on(m, s)),
            ("moving-inversions-random", |m, s| {
                MovingInversionsRandom::new(3).run_on(m, s)
            }),
            ("modulo-20", |m, s| Modulo20::new(3).run_on(m, s)),
            ("solid-bits", |m, s| SolidBits.run_on(m, s)),
            ("bit-fade", |m, s| BitFade::new(0).run_on(m, s)),
            ("row-stress", |m, s| RowStress.run_with(m, s, 10)),
        ]
    }

    #[test]
    fn pass_on_good_memory() {
        for (name, run) in all() {
            for n in [0usize, 1, 7, 64, 2000] {
                let mut m = SimulatedMemory::new(n);
                assert!(run(&mut m, false).passed, "{name} n={n}");
            }
        }
    }

    #[test]
    fn detect_stuck_bits() {
        for (name, run) in all() {
            for (bit, val) in [(0u32, true), (40, false), (63, true)] {
                let mut m = SimulatedMemory::new(64);
                m.stuck.push((13, bit, val));
                let r = run(&mut m, false);
                // Bit fade and solid bits write uniform data, so every
                // stuck value is exercised in one of the two phases.
                assert!(!r.passed, "{name} missed stuck bit {bit}={val}");
                assert!(r.errors.iter().any(|e| e.address == 13), "{name}");
            }
        }
    }

    #[test]
    fn bit_fade_detects_retention_loss() {
        let mut m = SimulatedMemory::new(128);
        m.weak.push((77, 5));
        let r = BitFade::new(1).run_on(&mut m, false);
        assert!(!r.passed);
        assert_eq!(r.errors[0].address, 77);
        // Patterns that never pause do not see it.
        let mut m = SimulatedMemory::new(128);
        m.weak.push((77, 5));
        assert!(SolidBits.run_on(&mut m, false).passed);
    }

    #[test]
    fn moving_inversions_detect_coupling() {
        let mut m = SimulatedMemory::new(64);
        m.coupling = Some((10, 11, 3));
        assert!(!MovingInversions.run_on(&mut m, false).passed);
    }

    #[test]
    fn slice_versions_pass_on_real_memory() {
        let mut buf = alloc::vec![0u64; 4096];
        let opts = PatternOptions {
            sleep: Some(|_| {}),
            ..PatternOptions::default()
        };
        for p in [
            &MovingInversions as &dyn TestPattern,
            &MovingInversionsRandom::new(9),
            &Modulo20::new(9),
            &SolidBits,
            &BitFade::new(1),
            &RowStress,
        ] {
            assert!(p.run(&mut buf, &opts).passed, "{}", p.name());
        }
    }
}
