//! Memory test algorithms for DimmScope.
//!
//! Every algorithm is written against the [`Memory`] trait so the exact same
//! code runs on real buffers ([`SliceMemory`]) and on simulated faulty memory
//! in the unit tests. [`TestPattern`] is the object-safe interface used by
//! front ends; it always runs on a `&mut [u64]` buffer.

use crate::errors::{FaultClassification, Severity};
use crate::result::TestRunResult;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr;
use serde::{Deserialize, Serialize};

/// Maximum number of individual errors recorded per pattern execution.
/// Every mismatch is still counted in [`PatternResult::error_count`].
pub const MAX_RECORDED_ERRORS: usize = 1024;

/// Default seed for [`RandomData`] when none is supplied.
pub const DEFAULT_RANDOM_SEED: u64 = 0x00DE_ADBE_EFCA_FE00;

// ---------------------------------------------------------------------------
// Memory abstraction
// ---------------------------------------------------------------------------

/// Word-addressed memory that test algorithms read and write.
pub trait Memory {
    /// Number of 64-bit words.
    fn len(&self) -> usize;

    /// Whether the memory has no words.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Read the word at `index`. Must really access memory (no caching).
    fn read(&mut self, index: usize) -> u64;

    /// Write `value` to the word at `index`.
    fn write(&mut self, index: usize, value: u64);

    /// Make all previous writes globally visible (needed after
    /// non-temporal stores). No-op by default.
    fn fence(&mut self) {}

    /// Absolute word index of element 0. Used when a buffer is split into
    /// chunks so reported addresses refer to the whole buffer.
    fn base(&self) -> usize {
        0
    }

    /// Evict the cache line holding `index` so the next access goes to DRAM.
    /// Used by the row-stress test. No-op by default.
    fn flush(&mut self, _index: usize) {}

    /// Leave the memory untouched for `ms` milliseconds (bit-fade test).
    /// No-op by default.
    fn idle(&mut self, _ms: u64) {}
}

/// Sleeps for the given number of milliseconds. Supplied by the host so the
/// `no_std` build can use firmware timers.
pub type SleepFn = fn(u64);

/// Default sleep function: `std::thread::sleep` with `std`, none otherwise.
pub fn default_sleep() -> Option<SleepFn> {
    #[cfg(feature = "std")]
    {
        Some(|ms| std::thread::sleep(std::time::Duration::from_millis(ms)))
    }
    #[cfg(not(feature = "std"))]
    {
        None
    }
}

/// [`Memory`] over a `&mut [u64]` using volatile or non-temporal accesses.
#[derive(Debug)]
pub struct SliceMemory<'a> {
    buf: &'a mut [u64],
    // Non-temporal stores are only implemented on x86_64; elsewhere cache
    // bypass falls back to volatile stores.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    cache_bypass: bool,
    base: usize,
    sleep: Option<SleepFn>,
}

impl<'a> SliceMemory<'a> {
    /// Wrap `buf`. `base` is the absolute word index of `buf[0]`.
    pub fn new(buf: &'a mut [u64], cache_bypass: bool, base: usize) -> Self {
        Self {
            buf,
            cache_bypass,
            base,
            sleep: default_sleep(),
        }
    }

    /// Use `sleep` for [`Memory::idle`] (overrides the default).
    pub fn with_sleep(mut self, sleep: Option<SleepFn>) -> Self {
        if sleep.is_some() {
            self.sleep = sleep;
        }
        self
    }
}

impl Memory for SliceMemory<'_> {
    #[inline(always)]
    fn len(&self) -> usize {
        self.buf.len()
    }

    #[inline(always)]
    fn read(&mut self, index: usize) -> u64 {
        let p: *const u64 = &self.buf[index];
        // SAFETY: `p` comes from a live, aligned reference into the slice.
        // A volatile read stops the compiler from reusing a previously
        // written value instead of actually loading from memory.
        unsafe { ptr::read_volatile(p) }
    }

    #[inline(always)]
    fn write(&mut self, index: usize, value: u64) {
        let p: *mut u64 = &mut self.buf[index];
        #[cfg(target_arch = "x86_64")]
        if self.cache_bypass {
            // SAFETY: `p` is a live, 8-byte aligned pointer into the slice.
            // SSE2 is part of the x86_64 baseline, so the intrinsic is
            // always available. The store bypasses the cache hierarchy.
            unsafe { core::arch::x86_64::_mm_stream_si64(p as *mut i64, value as i64) };
            return;
        }
        // SAFETY: `p` comes from a live, aligned mutable reference.
        // Volatile prevents the compiler from eliding or merging the store.
        unsafe { ptr::write_volatile(p, value) }
    }

    #[inline(always)]
    fn fence(&mut self) {
        #[cfg(target_arch = "x86_64")]
        if self.cache_bypass {
            // SAFETY: `sfence` has no memory-safety preconditions.
            unsafe { core::arch::x86_64::_mm_sfence() };
        }
    }

    fn base(&self) -> usize {
        self.base
    }

    #[inline(always)]
    fn flush(&mut self, index: usize) {
        #[cfg(target_arch = "x86_64")]
        {
            let p: *const u64 = &self.buf[index];
            // SAFETY: `p` points into the live slice; `clflush` only evicts
            // the line and is part of the x86_64 baseline (SSE2).
            unsafe { core::arch::x86_64::_mm_clflush(p as *const u8) };
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = index;
    }

    fn idle(&mut self, ms: u64) {
        if let Some(sleep) = self.sleep {
            sleep(ms);
        }
    }
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/// A single mismatch found during testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestError {
    /// Word index (into the tested buffer) of the mismatch.
    pub address: usize,
    /// Value that was written.
    pub expected: u64,
    /// Value that was read back.
    pub actual: u64,
    /// Severity of the error.
    pub severity: Severity,
    /// Best-effort fault classification.
    pub classification: FaultClassification,
}

/// Result of a single pattern execution.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatternResult {
    /// Whether the pattern found no mismatches.
    pub passed: bool,
    /// Total number of mismatches (including ones not recorded in `errors`).
    pub error_count: usize,
    /// The first [`MAX_RECORDED_ERRORS`] mismatches.
    pub errors: Vec<TestError>,
    /// Wall-clock duration in milliseconds (0 when not measured).
    pub duration_ms: u64,
}

/// Collects mismatches for one pattern execution.
///
/// Public so that patterns defined outside this crate (plugins) can report
/// errors with the same capping and classification as the built-ins.
pub struct ErrorCollector {
    base: usize,
    stop_on_error: bool,
    count: usize,
    errors: Vec<TestError>,
}

impl ErrorCollector {
    /// Create a collector. `base` is the absolute index of word 0.
    pub fn new(base: usize, stop_on_error: bool) -> Self {
        Self {
            base,
            stop_on_error,
            count: 0,
            // Pre-allocated so recording an error never allocates. This
            // keeps patterns usable on UEFI application processors, which
            // must not call the firmware allocator.
            errors: Vec::with_capacity(MAX_RECORDED_ERRORS),
        }
    }

    /// Record a mismatch; returns `true` if the pattern should stop now.
    pub fn report(
        &mut self,
        index: usize,
        expected: u64,
        actual: u64,
        classification: FaultClassification,
    ) -> bool {
        self.count += 1;
        if self.errors.len() < MAX_RECORDED_ERRORS {
            self.errors.push(TestError {
                address: self.base + index,
                expected,
                actual,
                severity: Severity::Critical,
                classification,
            });
        }
        self.stop_on_error
    }

    /// Read `index` and compare with `expected`; returns `true` to stop.
    #[inline(always)]
    pub fn check<M: Memory + ?Sized>(&mut self, mem: &mut M, index: usize, expected: u64) -> bool {
        let actual = mem.read(index);
        if actual == expected {
            return false;
        }
        self.report(
            index,
            expected,
            actual,
            FaultClassification::from_values(expected, actual),
        )
    }

    /// Finish and produce the [`PatternResult`].
    pub fn finish(self) -> PatternResult {
        PatternResult {
            passed: self.count == 0,
            error_count: self.count,
            errors: self.errors,
            duration_ms: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Pattern trait and run configuration
// ---------------------------------------------------------------------------

/// Options passed to a single [`TestPattern::run`] call.
#[derive(Debug, Clone, Copy, Default)]
pub struct PatternOptions {
    /// Stop at the first mismatch.
    pub stop_on_error: bool,
    /// Use non-temporal stores so data goes to DRAM rather than cache.
    pub cache_bypass: bool,
    /// Absolute word index of `buffer[0]` (non-zero for parallel chunks).
    pub base_index: usize,
    /// Sleep function for the bit-fade test (`None` = the default).
    pub sleep: Option<SleepFn>,
}

/// A pluggable memory test pattern.
///
/// Implementations must be `Send + Sync` so they can run on a thread pool.
/// Implementations should access the buffer through [`SliceMemory`] so that
/// reads and writes really reach memory.
pub trait TestPattern: Send + Sync {
    /// Human-readable name of the pattern.
    fn name(&self) -> &str;

    /// One-line description of what the pattern does.
    fn description(&self) -> &str {
        ""
    }

    /// Execute the pattern on `buffer`.
    fn run(&self, buffer: &mut [u64], opts: &PatternOptions) -> PatternResult;
}

/// Implement [`TestPattern::run`] by running `run_on` over a [`SliceMemory`].
macro_rules! slice_runner {
    () => {
        fn run(&self, buffer: &mut [u64], opts: &PatternOptions) -> PatternResult {
            let mut mem =
                SliceMemory::new(buffer, opts.cache_bypass, opts.base_index).with_sleep(opts.sleep);
            self.run_on(&mut mem, opts.stop_on_error)
        }
    };
}
pub(crate) use slice_runner;

/// Pins the calling thread to the logical CPU with the given index
/// (0-based, counted across all processor groups). Returns `false` when
/// pinning failed. Supplied by the platform layer.
pub type PinFn = fn(usize) -> bool;

/// Run-time settings shared by all patterns in a run.
#[derive(Debug, Clone)]
pub struct RunConfig {
    /// Stop on the first error.
    pub stop_on_error: bool,
    /// Number of worker threads (1 = single-threaded).
    pub threads: usize,
    /// Number of complete passes.
    pub passes: usize,
    /// Use non-temporal (cache-bypass) stores.
    pub cache_bypass: bool,
    /// Pin each worker thread to a logical CPU. Each pass the chunk → CPU
    /// assignment rotates so every chunk is exercised by different cores
    /// (and, on multi-die CPUs, different dies).
    pub pin: Option<PinFn>,
    /// Number of logical CPUs workers may be pinned to (0 = detect).
    pub logical_cpus: usize,
    /// Sleep function for the bit-fade test (`None` = the default).
    pub sleep: Option<SleepFn>,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            stop_on_error: true,
            threads: default_threads(),
            passes: 1,
            cache_bypass: false,
            pin: None,
            logical_cpus: 0,
            sleep: None,
        }
    }
}

/// Default worker thread count: every logical CPU with `std` (memory
/// controller stress is highest with all hardware threads issuing
/// requests), otherwise 1.
pub fn default_threads() -> usize {
    #[cfg(feature = "std")]
    {
        num_cpus::get().max(1)
    }
    #[cfg(not(feature = "std"))]
    {
        1
    }
}

/// A single pattern together with its run settings.
pub struct TestConfig {
    /// The test pattern to execute.
    pub pattern: Box<dyn TestPattern>,
    /// Run-time settings.
    pub run: RunConfig,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            pattern: Box::new(MarchCMinus),
            run: RunConfig::default(),
        }
    }
}

impl core::fmt::Debug for TestConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TestConfig")
            .field("pattern", &self.pattern.name())
            .field("run", &self.run)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// March tests (word-oriented)
// ---------------------------------------------------------------------------

/// Address order of a March element. "Either order" elements use `Up`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Ascending addresses (⇑, or ⇕ when order does not matter).
    Up,
    /// Descending addresses (⇓).
    Down,
}

/// One operation within a March element. `0` is the data background and
/// `1` its bitwise complement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarchOp {
    /// Read and expect the background.
    R0,
    /// Read and expect the inverted background.
    R1,
    /// Write the background.
    W0,
    /// Write the inverted background.
    W1,
}

/// One March element: a sequence of operations applied at every address.
#[derive(Debug, Clone, Copy)]
pub struct MarchElement {
    /// Address order.
    pub order: Order,
    /// Operations applied at each address.
    pub ops: &'static [MarchOp],
}

use MarchOp::{R0, R1, W0, W1};
use Order::{Down, Up};

const fn el(order: Order, ops: &'static [MarchOp]) -> MarchElement {
    MarchElement { order, ops }
}

/// Data backgrounds for word-oriented March tests. Running the bit-oriented
/// algorithm once per background also exposes coupling between bits of the
/// same word (log2(64) + 1 backgrounds).
pub const WORD_BACKGROUNDS: [u64; 7] = [
    0x0000_0000_0000_0000,
    0x5555_5555_5555_5555,
    0x3333_3333_3333_3333,
    0x0F0F_0F0F_0F0F_0F0F,
    0x00FF_00FF_00FF_00FF,
    0x0000_FFFF_0000_FFFF,
    0x0000_0000_FFFF_FFFF,
];

/// March C: {⇕(w0); ⇑(r0,w1); ⇑(r1,w0); ⇕(r0); ⇓(r0,w1); ⇓(r1,w0); ⇕(r0)}
pub const MARCH_C: &[MarchElement] = &[
    el(Up, &[W0]),
    el(Up, &[R0, W1]),
    el(Up, &[R1, W0]),
    el(Up, &[R0]),
    el(Down, &[R0, W1]),
    el(Down, &[R1, W0]),
    el(Up, &[R0]),
];

/// March C-: {⇕(w0); ⇑(r0,w1); ⇑(r1,w0); ⇓(r0,w1); ⇓(r1,w0); ⇕(r0)}
pub const MARCH_C_MINUS: &[MarchElement] = &[
    el(Up, &[W0]),
    el(Up, &[R0, W1]),
    el(Up, &[R1, W0]),
    el(Down, &[R0, W1]),
    el(Down, &[R1, W0]),
    el(Up, &[R0]),
];

/// March LR: {⇕(w0); ⇓(r0,w1); ⇑(r1,w0,r0,w1); ⇑(r1,w0); ⇑(r0,w1,r1,w0); ⇕(r0)}
pub const MARCH_LR: &[MarchElement] = &[
    el(Up, &[W0]),
    el(Down, &[R0, W1]),
    el(Up, &[R1, W0, R0, W1]),
    el(Up, &[R1, W0]),
    el(Up, &[R0, W1, R1, W0]),
    el(Up, &[R0]),
];

/// March SR: {⇓(w0); ⇑(r0,w1,r1,w0); ⇑(r0,r0); ⇑(w1); ⇓(r1,w0,r0,w1); ⇓(r1,r1)}
pub const MARCH_SR: &[MarchElement] = &[
    el(Down, &[W0]),
    el(Up, &[R0, W1, R1, W0]),
    el(Up, &[R0, R0]),
    el(Up, &[W1]),
    el(Down, &[R1, W0, R0, W1]),
    el(Down, &[R1, R1]),
];

/// Run a March algorithm once per entry of [`WORD_BACKGROUNDS`].
pub fn run_march<M: Memory + ?Sized>(
    mem: &mut M,
    elements: &[MarchElement],
    stop_on_error: bool,
) -> PatternResult {
    let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
    let n = mem.len();
    for &bg in WORD_BACKGROUNDS.iter() {
        let inv = !bg;
        for element in elements {
            for k in 0..n {
                let i = match element.order {
                    Up => k,
                    Down => n - 1 - k,
                };
                for op in element.ops {
                    let stop = match op {
                        W0 => {
                            mem.write(i, bg);
                            false
                        }
                        W1 => {
                            mem.write(i, inv);
                            false
                        }
                        R0 => sink.check(mem, i, bg),
                        R1 => sink.check(mem, i, inv),
                    };
                    if stop {
                        return sink.finish();
                    }
                }
            }
            mem.fence();
        }
    }
    sink.finish()
}

macro_rules! march_pattern {
    ($(#[$doc:meta])* $ty:ident, $name:literal, $desc:literal, $elements:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default)]
        pub struct $ty;

        impl $ty {
            /// Run on any [`Memory`] implementation.
            pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
                run_march(mem, $elements, stop_on_error)
            }
        }

        impl TestPattern for $ty {
            fn name(&self) -> &str {
                $name
            }
            fn description(&self) -> &str {
                $desc
            }
            slice_runner!();
        }
    };
}

march_pattern!(
    /// March C (Marinescu): 11N per background; detects stuck-at, transition,
    /// address-decoder and unlinked coupling faults.
    MarchC,
    "March C",
    "11N March test: stuck-at, transition, address decoder and coupling faults",
    MARCH_C
);
march_pattern!(
    /// March C- (van de Goor): March C without the redundant middle read, 10N.
    MarchCMinus,
    "March C-",
    "10N March test: same fault coverage as March C with one element fewer",
    MARCH_C_MINUS
);
march_pattern!(
    /// March LR (van de Goor, 1996): 14N; adds realistic linked faults.
    MarchLR,
    "March LR",
    "14N March test targeting realistic linked faults",
    MARCH_LR
);
march_pattern!(
    /// March SR (Hamdioui): 14N; targets simple realistic faults including
    /// read-disturb and deceptive read-destructive faults.
    MarchSR,
    "March SR",
    "14N March test targeting read-disturb and simple realistic faults",
    MARCH_SR
);

// ---------------------------------------------------------------------------
// Walking 1s / 0s
// ---------------------------------------------------------------------------

fn run_walking<M: Memory + ?Sized>(
    mem: &mut M,
    invert: bool,
    stop_on_error: bool,
) -> PatternResult {
    let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
    let n = mem.len();
    for bit in 0..64 {
        let mut pattern = 1u64 << bit;
        if invert {
            pattern = !pattern;
        }
        // Alternate address order per bit so both directions are exercised.
        let down = bit % 2 == 1;
        for k in 0..n {
            let i = if down { n - 1 - k } else { k };
            mem.write(i, pattern);
        }
        mem.fence();
        for k in 0..n {
            let i = if down { n - 1 - k } else { k };
            if sink.check(mem, i, pattern) {
                return sink.finish();
            }
        }
    }
    sink.finish()
}

/// Walking 1s: a single 1 bit walks through all 64 bit positions of every word.
#[derive(Debug, Clone, Copy, Default)]
pub struct WalkingOnes;

impl WalkingOnes {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        run_walking(mem, false, stop_on_error)
    }
}

impl TestPattern for WalkingOnes {
    fn name(&self) -> &str {
        "Walking 1s"
    }
    fn description(&self) -> &str {
        "A single set bit walks through every bit position of every word"
    }
    slice_runner!();
}

/// Walking 0s: a single 0 bit walks through an all-ones word.
#[derive(Debug, Clone, Copy, Default)]
pub struct WalkingZeros;

impl WalkingZeros {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        run_walking(mem, true, stop_on_error)
    }
}

impl TestPattern for WalkingZeros {
    fn name(&self) -> &str {
        "Walking 0s"
    }
    fn description(&self) -> &str {
        "A single cleared bit walks through every bit position of every word"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Fill-and-verify helpers
// ---------------------------------------------------------------------------

/// Write `value(i)` to every word, then verify every word.
pub(crate) fn fill_verify<M, F>(mem: &mut M, sink: &mut ErrorCollector, value: F) -> bool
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
    }
    false
}

// ---------------------------------------------------------------------------
// Checkerboard
// ---------------------------------------------------------------------------

/// Checkerboard: alternating 0x55…/0xAA… words, then the inverse.
#[derive(Debug, Clone, Copy, Default)]
pub struct Checkerboard;

impl Checkerboard {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        const A: u64 = 0x5555_5555_5555_5555;
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let base = mem.base();
        for phase in 0..2usize {
            let stop = fill_verify(mem, &mut sink, |i| {
                if (base + i + phase).is_multiple_of(2) {
                    A
                } else {
                    !A
                }
            });
            if stop {
                break;
            }
        }
        sink.finish()
    }
}

impl TestPattern for Checkerboard {
    fn name(&self) -> &str {
        "Checkerboard"
    }
    fn description(&self) -> &str {
        "Alternating 0x55/0xAA words, then inverted"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Address-own-address
// ---------------------------------------------------------------------------

/// Address-own-address: every word holds its own index, then the complement.
/// Reports [`FaultClassification::AddressAliasing`] when a word holds the
/// index of another word in the tested range.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddressOwnAddress;

impl AddressOwnAddress {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        let base = mem.base();
        for invert in [false, true] {
            let tag = |i: usize| {
                let t = (base + i) as u64;
                if invert {
                    !t
                } else {
                    t
                }
            };
            for i in 0..n {
                mem.write(i, tag(i));
            }
            mem.fence();
            for i in 0..n {
                let expected = tag(i);
                let actual = mem.read(i);
                if actual == expected {
                    continue;
                }
                let raw = if invert { !actual } else { actual };
                let in_range = raw >= base as u64 && raw < (base + n) as u64;
                let classification = if in_range {
                    FaultClassification::AddressAliasing {
                        aliased_to: raw as usize,
                    }
                } else {
                    FaultClassification::from_values(expected, actual)
                };
                if sink.report(i, expected, actual, classification) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl TestPattern for AddressOwnAddress {
    fn name(&self) -> &str {
        "Address-own-address (AOA)"
    }
    fn description(&self) -> &str {
        "Each word stores its own address (and its complement) to catch decoder faults"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Block move
// ---------------------------------------------------------------------------

/// SplitMix64 finaliser: a cheap bijective mixing function.
#[inline]
pub(crate) fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Block move: fills the first half, copies it word by word to the second
/// half, verifies both halves, then repeats with the complement.
#[derive(Debug, Clone, Copy, Default)]
pub struct BlockMove;

impl BlockMove {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        let half = n / 2;
        if half == 0 {
            // A single word: just fill and verify both polarities.
            for v in [0u64, u64::MAX] {
                if fill_verify(mem, &mut sink, |_| v) {
                    break;
                }
            }
            return sink.finish();
        }
        let base = mem.base() as u64;
        for invert in [false, true] {
            let value = |i: usize| {
                let v = mix64(base + i as u64);
                if invert {
                    !v
                } else {
                    v
                }
            };
            for i in 0..half {
                mem.write(i, value(i));
            }
            mem.fence();
            for i in 0..half {
                let v = mem.read(i);
                mem.write(half + i, v);
            }
            mem.fence();
            for i in 0..half {
                if sink.check(mem, i, value(i)) || sink.check(mem, half + i, value(i)) {
                    return sink.finish();
                }
            }
            // Odd length: the last word is tested with a plain fill.
            if n % 2 == 1 {
                let last = n - 1;
                let v = value(last);
                mem.write(last, v);
                mem.fence();
                if sink.check(mem, last, v) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl TestPattern for BlockMove {
    fn name(&self) -> &str {
        "Block move"
    }
    fn description(&self) -> &str {
        "Copies a pseudo-random half of the buffer onto the other half and verifies both"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Random data
// ---------------------------------------------------------------------------

/// Random data fill: seeded xorshift64* data, then its complement.
#[derive(Debug, Clone)]
pub struct RandomData {
    /// PRNG seed; log it so failing runs can be reproduced.
    pub seed: u64,
}

impl RandomData {
    /// Create a new `RandomData` pattern with the given seed.
    pub fn new(seed: u64) -> Self {
        Self { seed }
    }

    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        // Mix the seed with the chunk base so parallel chunks differ.
        let start = mix64(self.seed ^ mix64(mem.base() as u64)) | 1;
        for invert in [false, true] {
            let mut state = start;
            for i in 0..n {
                let v = xorshift64star(&mut state);
                mem.write(i, if invert { !v } else { v });
            }
            mem.fence();
            let mut state = start;
            for i in 0..n {
                let v = xorshift64star(&mut state);
                if sink.check(mem, i, if invert { !v } else { v }) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl Default for RandomData {
    fn default() -> Self {
        Self::new(DEFAULT_RANDOM_SEED)
    }
}

#[inline]
fn xorshift64star(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

impl TestPattern for RandomData {
    fn name(&self) -> &str {
        "Random data"
    }
    fn description(&self) -> &str {
        "Seeded pseudo-random data and its complement"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Butterfly
// ---------------------------------------------------------------------------

/// Butterfly: visits addresses from both ends towards the middle
/// (0, n-1, 1, n-2, …), writing a unique per-address value, then verifies in
/// the same order. Stresses address lines that toggle many bits at once.
#[derive(Debug, Clone, Copy, Default)]
pub struct Butterfly;

impl Butterfly {
    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        let n = mem.len();
        let base = mem.base() as u64;
        let order = |k: usize| {
            if k.is_multiple_of(2) {
                k / 2
            } else {
                n - 1 - k / 2
            }
        };
        for invert in [false, true] {
            let value = |i: usize| {
                let v = (base + i as u64).rotate_left(17) ^ 0xA5A5_A5A5_A5A5_A5A5;
                if invert {
                    !v
                } else {
                    v
                }
            };
            for k in 0..n {
                let i = order(k);
                mem.write(i, value(i));
            }
            mem.fence();
            for k in 0..n {
                let i = order(k);
                if sink.check(mem, i, value(i)) {
                    return sink.finish();
                }
            }
        }
        sink.finish()
    }
}

impl TestPattern for Butterfly {
    fn name(&self) -> &str {
        "Butterfly"
    }
    fn description(&self) -> &str {
        "Alternates between low and high addresses with unique per-address values"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Custom data pattern
// ---------------------------------------------------------------------------

/// User-defined pattern: repeats a list of words across the buffer, then
/// their complements. Loaded from a TOML file by `dimmscope-plugins`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomPattern {
    /// Display name.
    pub name: String,
    /// Words written cyclically across the buffer (must not be empty).
    pub values: Vec<u64>,
}

impl CustomPattern {
    /// Create a custom pattern.
    pub fn new(name: impl Into<String>, values: Vec<u64>) -> Self {
        Self {
            name: name.into(),
            values,
        }
    }

    /// Run on any [`Memory`] implementation.
    pub fn run_on<M: Memory + ?Sized>(&self, mem: &mut M, stop_on_error: bool) -> PatternResult {
        let mut sink = ErrorCollector::new(mem.base(), stop_on_error);
        if self.values.is_empty() {
            return sink.finish();
        }
        let base = mem.base();
        let k = self.values.len();
        for invert in [false, true] {
            let value = |i: usize| {
                let v = self.values[(base + i) % k];
                if invert {
                    !v
                } else {
                    v
                }
            };
            if fill_verify(mem, &mut sink, value) {
                break;
            }
        }
        sink.finish()
    }
}

impl TestPattern for CustomPattern {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "User-defined repeating data pattern"
    }
    slice_runner!();
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// Identifiers of the built-in patterns, as accepted by [`pattern_by_name`].
pub const BUILTIN_PATTERNS: &[&str] = &[
    "march-c",
    "march-c-",
    "march-lr",
    "march-sr",
    "walking-ones",
    "walking-zeros",
    "checkerboard",
    "aoa",
    "block-move",
    "random",
    "butterfly",
    "moving-inversions",
    "moving-inversions-random",
    "modulo-20",
    "solid-bits",
    "row-stress",
    "bit-fade",
];

/// Normalise a pattern identifier (case-insensitive, accepts aliases).
pub fn canonical_pattern_id(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    let id = match lower.as_str() {
        "march-c" | "marchc" => "march-c",
        "march-c-" | "marchc-" | "march-c-minus" | "marchcminus" => "march-c-",
        "march-lr" | "marchlr" => "march-lr",
        "march-sr" | "marchsr" => "march-sr",
        "walking-ones" | "walkingones" | "walking-1s" => "walking-ones",
        "walking-zeros" | "walkingzeros" | "walking-0s" => "walking-zeros",
        "checkerboard" => "checkerboard",
        "aoa" | "address-own-address" => "aoa",
        "block-move" | "blockmove" => "block-move",
        "random" | "random-data" => "random",
        "butterfly" => "butterfly",
        "moving-inversions" | "movinginversions" | "mov-inv" => "moving-inversions",
        "moving-inversions-random" | "movinginversionsrandom" | "mov-inv-random" => {
            "moving-inversions-random"
        }
        "modulo-20" | "modulo20" | "mod20" => "modulo-20",
        "solid-bits" | "solidbits" => "solid-bits",
        "row-stress" | "rowstress" | "row-hammer" | "rowhammer" => "row-stress",
        "bit-fade" | "bitfade" => "bit-fade",
        _ => return None,
    };
    Some(id)
}

/// Construct a built-in pattern by identifier. `seed` is used by the
/// patterns with random data. `bit-fade` uses the default idle time
/// ([`crate::stress::DEFAULT_BIT_FADE_SECS`] per phase).
pub fn pattern_by_name(name: &str, seed: u64) -> Option<Box<dyn TestPattern>> {
    let p: Box<dyn TestPattern> = match canonical_pattern_id(name)? {
        "march-c" => Box::new(MarchC),
        "march-c-" => Box::new(MarchCMinus),
        "march-lr" => Box::new(MarchLR),
        "march-sr" => Box::new(MarchSR),
        "walking-ones" => Box::new(WalkingOnes),
        "walking-zeros" => Box::new(WalkingZeros),
        "checkerboard" => Box::new(Checkerboard),
        "aoa" => Box::new(AddressOwnAddress),
        "block-move" => Box::new(BlockMove),
        "random" => Box::new(RandomData::new(seed)),
        "butterfly" => Box::new(Butterfly),
        "moving-inversions" => Box::new(crate::stress::MovingInversions),
        "moving-inversions-random" => Box::new(crate::stress::MovingInversionsRandom::new(seed)),
        "modulo-20" => Box::new(crate::stress::Modulo20::new(seed)),
        "solid-bits" => Box::new(crate::stress::SolidBits),
        "row-stress" => Box::new(crate::stress::RowStress),
        "bit-fade" => Box::new(crate::stress::BitFade::default()),
        _ => return None,
    };
    Some(p)
}

/// Run a built-in pattern on any [`Memory`] implementation (simulated
/// memory, firmware buffers, wrappers). Returns `None` for unknown ids.
/// `bit-fade` waits through [`Memory::idle`] with the default delay.
pub fn run_builtin_on<M: Memory + ?Sized>(
    id: &str,
    seed: u64,
    mem: &mut M,
    stop_on_error: bool,
) -> Option<PatternResult> {
    use crate::stress::*;
    let s = stop_on_error;
    Some(match canonical_pattern_id(id)? {
        "march-c" => MarchC.run_on(mem, s),
        "march-c-" => MarchCMinus.run_on(mem, s),
        "march-lr" => MarchLR.run_on(mem, s),
        "march-sr" => MarchSR.run_on(mem, s),
        "walking-ones" => WalkingOnes.run_on(mem, s),
        "walking-zeros" => WalkingZeros.run_on(mem, s),
        "checkerboard" => Checkerboard.run_on(mem, s),
        "aoa" => AddressOwnAddress.run_on(mem, s),
        "block-move" => BlockMove.run_on(mem, s),
        "random" => RandomData::new(seed).run_on(mem, s),
        "butterfly" => Butterfly.run_on(mem, s),
        "moving-inversions" => MovingInversions.run_on(mem, s),
        "moving-inversions-random" => MovingInversionsRandom::new(seed).run_on(mem, s),
        "modulo-20" => Modulo20::new(seed).run_on(mem, s),
        "solid-bits" => SolidBits.run_on(mem, s),
        "row-stress" => RowStress.run_on(mem, s),
        "bit-fade" => BitFade::default().run_on(mem, s),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

/// Words per parallel chunk are rounded to 4 KiB so chunks are page aligned.
#[cfg(feature = "std")]
const CHUNK_ALIGN_WORDS: usize = 512;

/// Executes patterns with a fixed number of worker threads.
pub struct Runner {
    config: RunConfig,
    #[cfg(feature = "std")]
    logical_cpus: usize,
}

impl Runner {
    /// Create a runner.
    pub fn new(config: RunConfig) -> Self {
        #[cfg(feature = "std")]
        let logical_cpus = if config.logical_cpus > 0 {
            config.logical_cpus
        } else {
            num_cpus::get().max(1)
        };
        Self {
            config,
            #[cfg(feature = "std")]
            logical_cpus,
        }
    }

    /// The run configuration.
    pub fn config(&self) -> &RunConfig {
        &self.config
    }

    fn options(&self) -> PatternOptions {
        PatternOptions {
            stop_on_error: self.config.stop_on_error,
            cache_bypass: self.config.cache_bypass,
            base_index: 0,
            sleep: self.config.sleep,
        }
    }

    /// Run one pattern over `buffer` (pass 0). See [`Runner::run_pattern_in_pass`].
    pub fn run_pattern(&self, buffer: &mut [u64], pattern: &dyn TestPattern) -> PatternResult {
        self.run_pattern_in_pass(buffer, pattern, 0)
    }

    /// Run one pattern over `buffer`, splitting it into one page-aligned
    /// chunk per worker thread. With pinning enabled, worker `t` runs on
    /// logical CPU `(t + pass * step) % cpus`, so each pass moves every
    /// chunk to a different core. Reported addresses are absolute.
    pub fn run_pattern_in_pass(
        &self,
        buffer: &mut [u64],
        pattern: &dyn TestPattern,
        pass: usize,
    ) -> PatternResult {
        #[cfg(feature = "std")]
        let start = std::time::Instant::now();
        let opts = self.options();

        #[cfg(feature = "std")]
        let mut result =
            if self.config.threads > 1 && buffer.len() >= self.config.threads * CHUNK_ALIGN_WORDS {
                self.run_parallel(buffer, pattern, opts, pass)
            } else {
                if let Some(pin) = self.config.pin {
                    pin(rotated_cpu(0, pass, self.logical_cpus));
                }
                pattern.run(buffer, &opts)
            };
        #[cfg(not(feature = "std"))]
        let mut result = {
            let _ = pass;
            pattern.run(buffer, &opts)
        };

        #[cfg(feature = "std")]
        {
            result.duration_ms = start.elapsed().as_millis() as u64;
        }
        result.passed = result.error_count == 0;
        result
    }

    #[cfg(feature = "std")]
    fn run_parallel(
        &self,
        buffer: &mut [u64],
        pattern: &dyn TestPattern,
        opts: PatternOptions,
        pass: usize,
    ) -> PatternResult {
        let threads = self.config.threads;
        let per_thread = buffer.len().div_ceil(threads);
        let chunk = per_thread.div_ceil(CHUNK_ALIGN_WORDS) * CHUNK_ALIGN_WORDS;
        let pin = self.config.pin;
        let cpus = self.logical_cpus;

        let results: Vec<PatternResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = buffer
                .chunks_mut(chunk)
                .enumerate()
                .map(|(idx, part)| {
                    let chunk_opts = PatternOptions {
                        base_index: opts.base_index + idx * chunk,
                        ..opts
                    };
                    std::thread::Builder::new()
                        .name(alloc::format!("dimmscope-worker-{idx}"))
                        .spawn_scoped(scope, move || {
                            if let Some(pin) = pin {
                                pin(rotated_cpu(idx, pass, cpus));
                            }
                            pattern.run(part, &chunk_opts)
                        })
                        .expect("spawning a worker thread")
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect()
        });

        let mut merged = PatternResult {
            passed: true,
            ..PatternResult::default()
        };
        for r in results {
            merged.error_count += r.error_count;
            let room = MAX_RECORDED_ERRORS.saturating_sub(merged.errors.len());
            merged.errors.extend(r.errors.into_iter().take(room));
        }
        merged.errors.sort_by_key(|e| e.address);
        merged.passed = merged.error_count == 0;
        merged
    }
}

/// Logical CPU for worker `worker` in pass `pass`.
///
/// The per-pass shift is the smallest number above half the CPU count that
/// is coprime with it: consecutive passes move a chunk far away (typically
/// onto another physical core or die rather than its SMT sibling), and over
/// `cpus` passes every chunk visits every CPU.
pub fn rotated_cpu(worker: usize, pass: usize, cpus: usize) -> usize {
    if cpus <= 1 {
        return 0;
    }
    let mut step = cpus / 2 + 1;
    while gcd(step, cpus) != 1 {
        step += 1;
    }
    (worker + pass.wrapping_mul(step)) % cpus
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Run a single pattern for `config.run.passes` passes.
pub fn run_passes(buffer: &mut [u64], config: &TestConfig) -> TestRunResult {
    let runner = Runner::new(config.run.clone());
    let mut out = TestRunResult::new(core::mem::size_of_val(buffer));
    #[cfg(feature = "std")]
    let start = std::time::Instant::now();
    for pass in 0..config.run.passes {
        let r = runner.run_pattern_in_pass(buffer, &*config.pattern, pass);
        let failed = !r.passed;
        out.record(pass, config.pattern.name(), r);
        out.passes_completed = pass + 1;
        if failed && config.run.stop_on_error {
            break;
        }
    }
    #[cfg(feature = "std")]
    out.set_duration(start.elapsed().as_millis() as u64);
    out
}

/// Progress events emitted by [`run_plan`].
#[derive(Debug)]
pub enum PlanEvent<'a> {
    /// A new pass is about to start.
    PassStarted {
        /// Zero-based pass index.
        pass: usize,
    },
    /// A pattern is about to run.
    PatternStarted {
        /// Zero-based pass index.
        pass: usize,
        /// Index of the pattern within the plan.
        index: usize,
        /// Number of patterns in the plan.
        total: usize,
        /// Pattern name.
        name: &'a str,
    },
    /// A pattern finished.
    PatternFinished {
        /// Zero-based pass index.
        pass: usize,
        /// Pattern name.
        name: &'a str,
        /// Its result.
        result: &'a PatternResult,
    },
}

/// Run a list of patterns repeatedly.
///
/// Passes continue until at least `run.passes` passes are complete **and**
/// `min_duration` (if any) has elapsed. With `stop_on_error`, the run ends at
/// the first failing pattern. `observer` receives progress events and can
/// cancel the run by returning `false`.
#[cfg(feature = "std")]
pub fn run_plan(
    buffer: &mut [u64],
    patterns: &[Box<dyn TestPattern>],
    run: &RunConfig,
    min_duration: Option<std::time::Duration>,
    observer: &mut dyn FnMut(PlanEvent<'_>) -> bool,
) -> TestRunResult {
    let runner = Runner::new(run.clone());
    let mut out = TestRunResult::new(core::mem::size_of_val(buffer));
    let start = std::time::Instant::now();
    if patterns.is_empty() {
        return out;
    }

    let mut pass = 0usize;
    'passes: loop {
        let need_passes = pass < run.passes.max(1);
        let need_time = min_duration.is_some_and(|d| start.elapsed() < d);
        if !need_passes && !need_time {
            break;
        }
        if !observer(PlanEvent::PassStarted { pass }) {
            break;
        }
        for (index, pattern) in patterns.iter().enumerate() {
            let name = pattern.name();
            if !observer(PlanEvent::PatternStarted {
                pass,
                index,
                total: patterns.len(),
                name,
            }) {
                break 'passes;
            }
            let started_ms = start.elapsed().as_millis() as u64;
            let r = runner.run_pattern_in_pass(buffer, pattern.as_ref(), pass);
            let keep_going = observer(PlanEvent::PatternFinished {
                pass,
                name,
                result: &r,
            });
            let failed = !r.passed;
            out.record(pass, name, r);
            if let Some(last) = out.pattern_results.last_mut() {
                last.started_ms = started_ms;
            }
            if (failed && run.stop_on_error) || !keep_going {
                break 'passes;
            }
        }
        pass += 1;
        out.passes_completed = pass;
    }
    out.set_duration(start.elapsed().as_millis() as u64);
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    use crate::sim::SimulatedMemory as FaultyMemory;

    type RunFn = fn(&mut FaultyMemory, bool) -> PatternResult;

    fn all_patterns() -> Vec<(&'static str, RunFn)> {
        vec![
            ("march-c", |m, s| MarchC.run_on(m, s)),
            ("march-c-", |m, s| MarchCMinus.run_on(m, s)),
            ("march-lr", |m, s| MarchLR.run_on(m, s)),
            ("march-sr", |m, s| MarchSR.run_on(m, s)),
            ("walking-ones", |m, s| WalkingOnes.run_on(m, s)),
            ("walking-zeros", |m, s| WalkingZeros.run_on(m, s)),
            ("checkerboard", |m, s| Checkerboard.run_on(m, s)),
            ("aoa", |m, s| AddressOwnAddress.run_on(m, s)),
            ("block-move", |m, s| BlockMove.run_on(m, s)),
            ("random", |m, s| RandomData::new(7).run_on(m, s)),
            ("butterfly", |m, s| Butterfly.run_on(m, s)),
            ("custom", |m, s| {
                CustomPattern::new("t", vec![0xDEAD_BEEF, 0x1234_5678_9ABC_DEF0]).run_on(m, s)
            }),
        ]
    }

    #[test]
    fn every_pattern_passes_on_good_memory() {
        for (name, run) in all_patterns() {
            for n in [0usize, 1, 2, 3, 64, 257] {
                let mut m = FaultyMemory::new(n);
                let r = run(&mut m, false);
                assert!(r.passed, "{name} failed on fault-free memory of {n} words");
                assert_eq!(r.error_count, 0);
            }
        }
    }

    #[test]
    fn every_pattern_detects_stuck_at_0_and_1() {
        for (name, run) in all_patterns() {
            for bit in [0u32, 17, 63] {
                for val in [false, true] {
                    let mut m = FaultyMemory::new(64);
                    m.stuck.push((21, bit, val));
                    let r = run(&mut m, false);
                    assert!(
                        !r.passed,
                        "{name} missed stuck-at-{} on bit {bit}",
                        val as u8
                    );
                    // Block move legitimately propagates the bad word into its copy.
                    assert!(r.errors.iter().any(|e| e.address == 21), "{name}");
                    let want = if val {
                        FaultClassification::StuckAt1
                    } else {
                        FaultClassification::StuckAt0
                    };
                    assert!(
                        r.errors.iter().any(|e| e.classification == want
                            || matches!(
                                e.classification,
                                FaultClassification::AddressAliasing { .. }
                            )),
                        "{name} misclassified stuck-at-{}",
                        val as u8
                    );
                }
            }
        }
    }

    #[test]
    fn address_patterns_detect_aliasing() {
        for (name, run) in all_patterns() {
            // March SR is designed for realistic cell faults and does not
            // meet the March conditions for full address-decoder coverage.
            if !matches!(
                name,
                "march-c" | "march-c-" | "march-lr" | "aoa" | "butterfly"
            ) {
                continue;
            }
            for (from, to) in [(3usize, 40usize), (40, 3)] {
                let mut m = FaultyMemory::new(64);
                m.alias = Some((from, to));
                let r = run(&mut m, false);
                assert!(!r.passed, "{name} missed aliasing {from}->{to}");
            }
        }
    }

    #[test]
    fn aoa_classifies_aliasing() {
        let mut m = FaultyMemory::new(64);
        m.alias = Some((5, 9));
        let r = AddressOwnAddress.run_on(&mut m, false);
        assert!(r.errors.iter().any(|e| e.address == 5
            && e.classification == FaultClassification::AddressAliasing { aliased_to: 9 }
            || e.address == 9
                && e.classification == FaultClassification::AddressAliasing { aliased_to: 5 }));
    }

    #[test]
    fn march_tests_detect_inversion_coupling() {
        for (name, run) in all_patterns() {
            if !name.starts_with("march") {
                continue;
            }
            for (agg, victim) in [(10usize, 30usize), (30, 10)] {
                for bit in [0u32, 33] {
                    let mut m = FaultyMemory::new(64);
                    m.coupling = Some((agg, victim, bit));
                    let r = run(&mut m, false);
                    assert!(
                        !r.passed,
                        "{name} missed coupling {agg}->{victim} bit {bit}"
                    );
                }
            }
        }
    }

    #[test]
    fn stop_on_error_stops_at_first_mismatch() {
        let mut m = FaultyMemory::new(64);
        m.stuck.push((3, 0, true));
        m.stuck.push((50, 0, true));
        let r = MarchCMinus.run_on(&mut m, true);
        assert_eq!(r.error_count, 1);
        let mut m = FaultyMemory::new(64);
        m.stuck.push((3, 0, true));
        m.stuck.push((50, 0, true));
        let r = MarchCMinus.run_on(&mut m, false);
        assert!(r.error_count > 1);
        assert!(r.errors.iter().any(|e| e.address == 50));
    }

    #[test]
    fn recorded_errors_are_capped_but_counted() {
        let mut m = FaultyMemory::new(4096);
        for i in 0..4096 {
            m.stuck.push((i, 0, true));
        }
        let r = Checkerboard.run_on(&mut m, false);
        assert_eq!(r.errors.len(), MAX_RECORDED_ERRORS);
        assert!(r.error_count > MAX_RECORDED_ERRORS);
    }

    #[test]
    fn slice_patterns_pass_on_real_memory() {
        for id in BUILTIN_PATTERNS {
            let p = pattern_by_name(id, 42).expect("registered");
            let mut buf = vec![0u64; 1000];
            for bypass in [false, true] {
                let r = p.run(
                    &mut buf,
                    &PatternOptions {
                        stop_on_error: false,
                        cache_bypass: bypass,
                        base_index: 0,
                        sleep: Some(|_| {}),
                    },
                );
                assert!(r.passed, "{id} (cache_bypass={bypass})");
            }
        }
    }

    #[test]
    fn registry_accepts_aliases_and_rejects_unknown() {
        assert_eq!(canonical_pattern_id("MarchCMinus"), Some("march-c-"));
        assert_eq!(canonical_pattern_id(" AOA "), Some("aoa"));
        assert!(pattern_by_name("nope", 0).is_none());
        for id in BUILTIN_PATTERNS {
            assert_eq!(canonical_pattern_id(id), Some(*id));
        }
    }

    #[test]
    fn random_data_is_reproducible() {
        let mut a = vec![0u64; 256];
        let mut b = vec![0u64; 256];
        let opts = PatternOptions::default();
        RandomData::new(42).run(&mut a, &opts);
        RandomData::new(42).run(&mut b, &opts);
        assert_eq!(a, b);
        let mut c = vec![0u64; 256];
        RandomData::new(43).run(&mut c, &opts);
        assert_ne!(a, c);
    }

    #[test]
    fn run_passes_aggregates() {
        let mut buf = vec![0u64; 4096];
        let config = TestConfig {
            pattern: Box::new(MarchC),
            run: RunConfig {
                passes: 3,
                stop_on_error: true,
                threads: 1,
                ..RunConfig::default()
            },
        };
        let result = run_passes(&mut buf, &config);
        assert!(result.overall_passed);
        assert_eq!(result.passes_completed, 3);
        assert_eq!(result.patterns_run, 3);
        assert_eq!(result.total_errors, 0);
        assert_eq!(result.memory_size_bytes, 4096 * 8);
        assert_eq!(result.pattern_results[0].pattern, "March C");
    }

    #[test]
    fn parallel_runner_matches_single_threaded() {
        let mut buf = vec![0u64; 64 * 1024];
        for threads in [1usize, 2, 3, 8] {
            let runner = Runner::new(RunConfig {
                threads,
                sleep: Some(|_| {}),
                ..RunConfig::default()
            });
            for id in BUILTIN_PATTERNS {
                let p = pattern_by_name(id, 1).unwrap();
                let r = runner.run_pattern(&mut buf, p.as_ref());
                assert!(r.passed, "{id} with {threads} threads");
            }
        }
    }

    #[test]
    fn cpu_rotation_visits_every_cpu_and_moves_far() {
        for cpus in [1usize, 2, 6, 16, 32] {
            let mut seen = vec![false; cpus];
            for pass in 0..cpus {
                seen[rotated_cpu(0, pass, cpus)] = true;
            }
            assert!(seen.iter().all(|&v| v), "cpus={cpus}");
        }
        // 32 logical CPUs: the next pass lands on the other half (other die).
        assert_eq!(rotated_cpu(0, 1, 32), 17);
        assert_eq!(rotated_cpu(3, 0, 32), 3);
    }

    #[test]
    fn pinning_hook_is_called_per_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let runner = Runner::new(RunConfig {
            threads: 4,
            pin: Some(|_| {
                CALLS.fetch_add(1, Ordering::SeqCst);
                true
            }),
            logical_cpus: 8,
            ..RunConfig::default()
        });
        let mut buf = vec![0u64; 16 * 1024];
        assert!(runner.run_pattern(&mut buf, &Checkerboard).passed);
        assert_eq!(CALLS.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn run_plan_honours_passes_and_cancellation() {
        let mut buf = vec![0u64; 2048];
        let patterns: Vec<Box<dyn TestPattern>> =
            vec![Box::new(MarchCMinus), Box::new(Checkerboard)];
        let run = RunConfig {
            passes: 2,
            threads: 1,
            ..RunConfig::default()
        };
        let mut events = 0;
        let r = run_plan(&mut buf, &patterns, &run, None, &mut |_| {
            events += 1;
            true
        });
        assert_eq!(r.passes_completed, 2);
        assert_eq!(r.patterns_run, 4);
        assert!(events > 0);

        // Cancel before the second pattern of the first pass.
        let r = run_plan(&mut buf, &patterns, &run, None, &mut |e| {
            !matches!(e, PlanEvent::PatternStarted { index: 1, .. })
        });
        assert_eq!(r.patterns_run, 1);
        assert_eq!(r.passes_completed, 0);
    }

    #[test]
    fn run_plan_runs_until_min_duration() {
        let mut buf = vec![0u64; 512];
        let patterns: Vec<Box<dyn TestPattern>> = vec![Box::new(Checkerboard)];
        let run = RunConfig {
            passes: 1,
            threads: 1,
            ..RunConfig::default()
        };
        let d = std::time::Duration::from_millis(30);
        let start = std::time::Instant::now();
        let r = run_plan(&mut buf, &patterns, &run, Some(d), &mut |_| true);
        assert!(start.elapsed() >= d);
        assert!(r.passes_completed > 1);
    }

    #[test]
    fn test_error_serializes() {
        let e = TestError {
            address: 1,
            expected: 2,
            actual: 3,
            severity: Severity::Critical,
            classification: FaultClassification::AddressAliasing { aliased_to: 4 },
        };
        let s = serde_json::to_string(&e).unwrap();
        let back: TestError = serde_json::from_str(&s).unwrap();
        assert_eq!(e, back);
    }

    proptest::proptest! {
        #[test]
        fn prop_clean_buffer_always_passes(idx in 0usize..11, len in 0usize..300, seed in proptest::num::u64::ANY) {
            let p = pattern_by_name(BUILTIN_PATTERNS[idx], seed).unwrap();
            let mut buf = vec![0u64; len];
            let r = p.run(&mut buf, &PatternOptions::default());
            proptest::prop_assert!(r.passed);
        }

        #[test]
        fn prop_single_stuck_bit_always_detected(
            idx in 0usize..11, cell in 0usize..64, bit in 0u32..64, val in proptest::bool::ANY
        ) {
            let (name, run) = all_patterns()[idx];
            let mut m = FaultyMemory::new(64);
            m.stuck.push((cell, bit, val));
            let r = run(&mut m, true);
            proptest::prop_assert!(!r.passed, "{} missed", name);
            proptest::prop_assert_eq!(r.errors[0].address, cell);
        }
    }
}
