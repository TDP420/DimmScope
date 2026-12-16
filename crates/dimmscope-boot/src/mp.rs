//! Running patterns on every CPU core before the OS boots.
//!
//! The firmware's MP Services protocol starts a function on all application
//! processors (APs). Each AP repeatedly takes the next job (a page-aligned
//! slice of a memory block) from a shared counter and runs the pattern on
//! it. APs must not call boot services, so the job code only touches its
//! memory slice and the spin-locked heap (see `heap.rs`).

use alloc::vec::Vec;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicUsize, Ordering};
use dimmscope_core::{PatternOptions, PatternResult, TestPattern, MAX_RECORDED_ERRORS};
use uefi::proto::pi::mp::MpServices;
use uefi::table::boot::{BootServices, ScopedProtocol};

/// Words per job are rounded to 4 KiB.
const ALIGN_WORDS: usize = 512;
/// Jobs per worker, so faster cores pick up more work.
const JOBS_PER_WORKER: usize = 2;

/// The processors available for testing.
pub struct Cpus<'a> {
    mp: Option<ScopedProtocol<'a, MpServices>>,
    /// Enabled processors including the bootstrap processor.
    pub enabled: usize,
    /// Run on the bootstrap processor only.
    pub single: bool,
}

impl<'a> Cpus<'a> {
    /// Find the MP Services protocol. Falls back to one processor.
    pub fn detect(bs: &'a BootServices) -> Self {
        let mp = bs
            .get_handle_for_protocol::<MpServices>()
            .ok()
            .and_then(|h| bs.open_protocol_exclusive::<MpServices>(h).ok());
        let enabled = mp
            .as_ref()
            .and_then(|m| m.get_number_of_processors().ok())
            .map_or(1, |c| c.enabled.max(1));
        Self {
            mp,
            enabled,
            single: false,
        }
    }

    /// Whether more than one processor can be used.
    pub fn multi_capable(&self) -> bool {
        self.mp.is_some() && self.enabled > 1
    }

    /// Processors that will run tests.
    pub fn workers(&self) -> usize {
        if self.single || !self.multi_capable() {
            1
        } else {
            // The bootstrap processor waits while the APs work.
            self.enabled - 1
        }
    }
}

/// A block of memory under test, with the absolute word index (physical
/// address / 8) of its first word.
pub struct Region<'a> {
    words: *mut u64,
    len: usize,
    base_index: usize,
    _borrow: PhantomData<&'a mut [u64]>,
}

impl<'a> Region<'a> {
    /// Borrow `words`, whose first word has absolute index `base_index`.
    pub fn new(words: &'a mut [u64], base_index: usize) -> Self {
        Self {
            words: words.as_mut_ptr(),
            len: words.len(),
            base_index,
            _borrow: PhantomData,
        }
    }

    /// Number of words.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Absolute word index of the first word.
    pub fn base_index(&self) -> usize {
        self.base_index
    }

    /// Pointer to the first word.
    pub fn ptr(&self) -> *mut u64 {
        self.words
    }
}

struct Job {
    words: *mut u64,
    len: usize,
    base_index: usize,
    result: Option<PatternResult>,
}

struct Shared<'p> {
    jobs: *mut Job,
    count: usize,
    next: AtomicUsize,
    pattern: &'p dyn TestPattern,
    opts: PatternOptions,
}

fn work(shared: &Shared<'_>) {
    loop {
        let i = shared.next.fetch_add(1, Ordering::SeqCst);
        if i >= shared.count {
            return;
        }
        // SAFETY: `i` is unique to this processor (atomic counter) and below
        // `count`, so this job and its memory slice are accessed by nobody
        // else; `run` keeps the job array alive until all processors return.
        let job = unsafe { &mut *shared.jobs.add(i) };
        // SAFETY: the slice lies inside a region that `run` borrows
        // mutably for its whole duration and does not overlap other jobs.
        let buf = unsafe { core::slice::from_raw_parts_mut(job.words, job.len) };
        let opts = PatternOptions {
            base_index: job.base_index,
            ..shared.opts
        };
        let mut r = shared.pattern.run(buf, &opts);
        // Error lists are pre-allocated at full size; give the space back.
        r.errors.shrink_to_fit();
        job.result = Some(r);
    }
}

extern "efiapi" fn ap_entry(arg: *mut c_void) {
    // SAFETY: `arg` is the `Shared` passed by `run`, which blocks until every
    // AP has returned.
    let shared = unsafe { &*(arg as *const Shared<'_>) };
    work(shared);
}

/// Run `pattern` over all `regions` on all available processors and merge
/// the results. Error addresses are absolute word indexes (physical / 8).
pub fn run(
    cpus: &Cpus<'_>,
    regions: &mut [Region<'_>],
    pattern: &dyn TestPattern,
    opts: PatternOptions,
) -> PatternResult {
    let workers = cpus.workers();
    let total: usize = regions.iter().map(Region::len).sum();
    let chunk = if workers > 1 {
        let per = total.div_ceil(workers * JOBS_PER_WORKER).max(1);
        per.div_ceil(ALIGN_WORDS) * ALIGN_WORDS
    } else {
        usize::MAX
    };
    let mut jobs: Vec<Job> = Vec::new();
    for r in regions.iter() {
        let mut off = 0;
        while off < r.len {
            let len = chunk.min(r.len - off);
            jobs.push(Job {
                // SAFETY: `off < r.len`, so the pointer stays in the region.
                words: unsafe { r.words.add(off) },
                len,
                base_index: r.base_index + off,
                result: None,
            });
            off += len;
        }
    }
    let shared = Shared {
        jobs: jobs.as_mut_ptr(),
        count: jobs.len(),
        next: AtomicUsize::new(0),
        pattern,
        opts,
    };

    if workers > 1 {
        if let Some(mp) = &cpus.mp {
            // Blocking call: returns when every AP has finished. If it fails
            // (for example no AP could start), the jobs simply remain for
            // the bootstrap processor below.
            let _ = mp.startup_all_aps(
                false,
                ap_entry,
                &shared as *const Shared<'_> as *mut c_void,
                None,
                None,
            );
        }
    }
    // Anything the APs did not take (or everything, single-processor).
    work(&shared);

    let mut merged = PatternResult {
        passed: true,
        ..PatternResult::default()
    };
    for job in jobs {
        if let Some(r) = job.result {
            merged.error_count += r.error_count;
            let room = MAX_RECORDED_ERRORS.saturating_sub(merged.errors.len());
            merged.errors.extend(r.errors.into_iter().take(room));
        }
    }
    merged.errors.sort_by_key(|e| e.address);
    merged.passed = merged.error_count == 0;
    merged
}
