//! DimmScope UEFI application: test RAM before the operating system boots.
//!
//! Build:  cargo build -p dimmscope-boot --target x86_64-unknown-uefi --release
//! Output: target/x86_64-unknown-uefi/release/dimmscope-boot.efi
//!
//! What it does beyond a plain pattern loop:
//! - runs patterns on every CPU core (UEFI MP Services), with a
//!   single-core fallback and a menu switch to force it;
//! - reads the memory modules from SMBIOS and names the module a failing
//!   physical address belongs to (when the memory is not interleaved);
//! - reads the CPU's machine-check banks before and after the test, so
//!   ECC corrections and memory-controller errors are reported, and errors
//!   left from a crash before a warm reset are shown;
//! - includes bit fade (refresh/retention) and row stress (disturbance);
//! - diagnoses the result (stuck bits, byte lanes, timing/voltage...);
//! - writes `\dimmscope\<time>.txt` and `.json` to the drive it was started
//!   from; the JSON renders on a PC with `dimmscope report`;
//! - remembers the last result in NVRAM and shows it on the next boot, so
//!   overclockers can compare runs between setting changes.
//!
//! Esc stops a running test after the current pattern.

#![no_std]
#![no_main]

extern crate alloc;

mod cpu;
mod heap;
mod lastrun;
mod mp;
mod report;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};
use cpu::{Clock, McaError};
use dimmscope_core::smbios::{self, SmbiosMemory};
use dimmscope_core::{
    add_finding, analyze, canonical_pattern_id, pattern_by_name, AnalysisContext, BitFade, Memory,
    PatternOptions, PatternResult, TestRunResult, Verdict, BUILTIN_PATTERNS, DEFAULT_BIT_FADE_SECS,
};
use lastrun::LastRun;
use mp::{Cpus, Region};
use report::{BootRun, McaSummary};
use uefi::prelude::*;
use uefi::proto::console::text::{Key, ScanCode};
use uefi::table::boot::{AllocateType, MemoryType};
use uefi::table::cfg::{SMBIOS3_GUID, SMBIOS_GUID};
use uefi::table::runtime::ResetType;
use uefi::CString16;

const PAGE: usize = 4096;
const MIB: usize = 1024 * 1024;
const MENU_TIMEOUT_MS: u64 = 10_000;
const QUICK_LIMIT: usize = 1024 * MIB;
const FULL_FIRST_CHUNK: usize = 1024 * MIB;
const MIN_CHUNK: usize = 16 * MIB;
/// Memory handed back to the firmware after allocating everything.
const FIRMWARE_HEADROOM: usize = 64 * MIB;
/// Seed for the random patterns.
pub const RANDOM_SEED: u64 = 0x00DE_ADBE_EFCA_FE00;
/// Screen width used for wrapping.
const SCREEN: usize = 78;

/// Patterns that find marginal timings and voltages fastest.
const OVERCLOCK: &[&str] = &[
    "moving-inversions-random",
    "random",
    "modulo-20",
    "block-move",
    "march-c-",
    "aoa",
    "row-stress",
];
const QUICK: &[&str] = &["march-c-", "moving-inversions-random"];

/// Set by the bit-fade wait when Esc is pressed.
static ESC_DURING_WAIT: AtomicBool = AtomicBool::new(false);

/// A block of physical memory obtained from boot services.
struct Chunk {
    addr: u64,
    pages: usize,
}

impl Chunk {
    fn bytes(&self) -> usize {
        self.pages * PAGE
    }

    fn words(&mut self) -> &mut [u64] {
        // SAFETY: the pages were allocated for us by `allocate_pages`, are
        // identity mapped while boot services are active, page aligned, and
        // not referenced by anything else until `free_pages`.
        unsafe { core::slice::from_raw_parts_mut(self.addr as *mut u64, self.bytes() / 8) }
    }
}

/// Firmware text consoles often lack glyphs beyond ASCII.
fn ascii(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{2014}' | '\u{2013}' => o.push('-'),
            '\u{2192}' => o.push_str("->"),
            '\u{00d7}' => o.push('x'),
            '\u{00b0}' => o.push_str(" deg"),
            '\u{2026}' => o.push_str("..."),
            '\u{2018}' | '\u{2019}' => o.push('\''),
            '\u{201c}' | '\u{201d}' => o.push('"'),
            '\u{2264}' => o.push_str("<="),
            '\u{2265}' => o.push_str(">="),
            c if c.is_ascii() => o.push(c),
            _ => o.push('?'),
        }
    }
    o
}

macro_rules! out {
    ($st:expr, $($arg:tt)*) => {{
        let s = ascii(&format!($($arg)*));
        let _ = $st.stdout().write_str(&s);
    }};
}

macro_rules! outln {
    ($st:expr) => {{
        let _ = $st.stdout().write_str("\n");
    }};
    ($st:expr, $($arg:tt)*) => {{
        let s = ascii(&format!($($arg)*));
        let _ = $st.stdout().write_str(&s);
        let _ = $st.stdout().write_str("\n");
    }};
}

/// Poll for a key, giving up after `timeout_ms` (None = wait forever).
fn read_key(st: &mut SystemTable<Boot>, timeout_ms: Option<u64>) -> Option<Key> {
    let mut waited = 0u64;
    loop {
        if let Ok(Some(key)) = st.stdin().read_key() {
            return Some(key);
        }
        if timeout_ms.is_some_and(|t| waited >= t) {
            return None;
        }
        st.boot_services().stall(10_000); // 10 ms
        waited += 10;
    }
}

fn esc_pressed(st: &mut SystemTable<Boot>) -> bool {
    let mut esc = false;
    // Drain the buffer so a held key does not stop later tests.
    while let Ok(Some(k)) = st.stdin().read_key() {
        esc |= matches!(k, Key::Special(ScanCode::ESCAPE));
    }
    esc
}

fn allocate(st: &SystemTable<Boot>, bytes: usize) -> Option<Chunk> {
    let pages = bytes / PAGE;
    st.boot_services()
        .allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, pages)
        .ok()
        .map(|addr| Chunk { addr, pages })
}

fn free(st: &SystemTable<Boot>, chunk: Chunk) {
    // SAFETY: the chunk came from `allocate_pages` and its slice borrow has ended.
    let _ = unsafe { st.boot_services().free_pages(chunk.addr, chunk.pages) };
}

/// Allocate up to `limit` bytes in blocks of at most 1 GiB, keeping
/// `headroom` free for the firmware.
fn allocate_up_to(st: &SystemTable<Boot>, limit: usize, headroom: usize) -> Vec<Chunk> {
    // Hold the firmware's share first, so exactly that much is left free
    // afterwards (releasing whole test chunks at the end overshoots).
    let reserve = if headroom >= PAGE {
        allocate(st, headroom)
    } else {
        None
    };
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut size = FULL_FIRST_CHUNK.min(limit);
    let mut total = 0usize;
    while size >= MIN_CHUNK && total < limit {
        let want = size.min(limit - total) / PAGE * PAGE;
        if want < MIN_CHUNK {
            break;
        }
        match allocate(st, want) {
            Some(c) => {
                total += c.bytes();
                chunks.push(c);
            }
            None => size /= 2,
        }
    }
    match reserve {
        Some(r) => free(st, r),
        None if headroom > 0 => {
            // Could not reserve up front (very little memory): give the
            // smallest chunks back instead.
            chunks.sort_by_key(|c| core::cmp::Reverse(c.bytes()));
            let mut released = 0;
            while released < headroom {
                match chunks.pop() {
                    Some(c) => {
                        released += c.bytes();
                        free(st, c);
                    }
                    None => break,
                }
            }
        }
        None => {}
    }
    chunks.sort_by_key(|c| c.addr);
    chunks
}

/// Find and parse the SMBIOS tables published by the firmware.
fn read_smbios(st: &SystemTable<Boot>) -> SmbiosMemory {
    for guid in [SMBIOS3_GUID, SMBIOS_GUID] {
        let Some(entry) = st.config_table().iter().find(|e| e.guid == guid) else {
            continue;
        };
        // SAFETY: the firmware publishes a valid entry point structure at
        // this address (at most 0x20 bytes for both formats).
        let ep = unsafe { core::slice::from_raw_parts(entry.address as *const u8, 0x20) };
        if let Some((addr, len)) = smbios::table_location(ep) {
            if addr == 0 || len == 0 || len > 16 * MIB {
                continue;
            }
            // SAFETY: the entry point gives the table's address and maximum
            // length; firmware memory is identity mapped during boot.
            let table = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
            let mem = smbios::parse_memory(table);
            if !mem.dimms.is_empty() {
                return mem;
            }
        }
    }
    SmbiosMemory::default()
}

fn firmware_string(st: &SystemTable<Boot>) -> String {
    let rev = st.firmware_revision();
    format!(
        "{} rev {}.{}",
        st.firmware_vendor(),
        rev >> 16,
        rev & 0xFFFF
    )
}

/// RFC 3339 timestamp and the parts stored in NVRAM.
fn now(st: &SystemTable<Boot>) -> (String, (u16, u8, u8, u8, u8)) {
    match st.runtime_services().get_time() {
        Ok(t) => (
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                t.year(),
                t.month(),
                t.day(),
                t.hour(),
                t.minute(),
                t.second()
            ),
            (t.year(), t.month(), t.day(), t.hour(), t.minute()),
        ),
        Err(_) => ("1970-01-01T00:00:00Z".into(), (0, 0, 0, 0, 0)),
    }
}

fn file_stamp(ts: &str) -> String {
    // "2026-12-15T10:20:30Z" -> "20261215-102030"
    let digits: String = ts.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 14 {
        format!("{}-{}", &digits[..8], &digits[8..14])
    } else {
        "report".into()
    }
}

/// All tested regions seen as one memory, for the bit-fade test, which
/// must leave all memory idle at the same time. Runs on the bootstrap
/// processor so the wait can watch for Esc.
struct Concat<'r, 'a> {
    regions: &'r [Region<'a>],
    starts: Vec<usize>,
    total: usize,
    cur: usize,
}

impl<'r, 'a> Concat<'r, 'a> {
    fn new(regions: &'r [Region<'a>]) -> Self {
        let mut starts = Vec::with_capacity(regions.len());
        let mut total = 0;
        for r in regions {
            starts.push(total);
            total += r.len();
        }
        Self {
            regions,
            starts,
            total,
            cur: 0,
        }
    }

    fn locate(&mut self, index: usize) -> *mut u64 {
        let c = self.cur;
        if !(self.starts[c] <= index && index < self.starts[c] + self.regions[c].len()) {
            self.cur = self.starts.partition_point(|&s| s <= index) - 1;
        }
        let r = &self.regions[self.cur];
        // SAFETY: `index` is below `total`, so it lies inside region `cur`.
        unsafe { r.ptr().add(index - self.starts[self.cur]) }
    }

    /// Physical word index of a concatenated index.
    fn absolute(&self, index: usize) -> usize {
        let i = self.starts.partition_point(|&s| s <= index) - 1;
        self.regions[i].base_index() + (index - self.starts[i])
    }
}

impl Memory for Concat<'_, '_> {
    fn len(&self) -> usize {
        self.total
    }
    fn read(&mut self, index: usize) -> u64 {
        // SAFETY: see `locate`; the regions are exclusively borrowed.
        unsafe { core::ptr::read_volatile(self.locate(index)) }
    }
    fn write(&mut self, index: usize, value: u64) {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(self.locate(index), value) }
    }
    fn idle(&mut self, ms: u64) {
        let Some(mut st) = uefi::table::system_table_boot() else {
            return;
        };
        let mut left = ms;
        while left > 0 {
            let step = left.min(100);
            st.boot_services().stall(step as usize * 1000);
            left -= step;
            if esc_pressed(&mut st) {
                ESC_DURING_WAIT.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

fn run_bit_fade(regions: &[Region<'_>], secs: u64) -> PatternResult {
    let mut mem = Concat::new(regions);
    let mut r = BitFade::new(secs * 1000).run_on(&mut mem, false);
    for e in &mut r.errors {
        e.address = mem.absolute(e.address);
    }
    r
}

/// A test mode chosen from the menu.
struct Mode {
    key: u8,
    name: &'static str,
    patterns: Vec<&'static str>,
    limit: Option<usize>,
    repeat: bool,
    then_boot: bool,
}

fn mode_for(key: char, bit_fade: bool) -> Option<Mode> {
    let all_but_fade: Vec<&'static str> = BUILTIN_PATTERNS
        .iter()
        .copied()
        .filter(|p| *p != "bit-fade")
        .collect();
    Some(match key {
        '1' => Mode {
            key: 1,
            name: "Quick check",
            patterns: QUICK.to_vec(),
            limit: Some(QUICK_LIMIT),
            repeat: false,
            then_boot: true,
        },
        '2' => Mode {
            key: 2,
            name: "Overclock stability (repeats until Esc)",
            patterns: {
                let mut p = OVERCLOCK.to_vec();
                if bit_fade {
                    p.push("bit-fade");
                }
                p
            },
            limit: None,
            repeat: true,
            then_boot: false,
        },
        '3' => Mode {
            key: 3,
            name: "Full test",
            patterns: BUILTIN_PATTERNS.to_vec(),
            limit: None,
            repeat: false,
            then_boot: false,
        },
        '4' => Mode {
            key: 4,
            name: "Burn-in (repeats until Esc)",
            patterns: all_but_fade,
            limit: None,
            repeat: true,
            then_boot: false,
        },
        _ => return None,
    })
}

fn show_last_run(st: &mut SystemTable<Boot>, label: &str, last: &LastRun) {
    let (y, mo, d, h, mi) = last.when;
    outln!(
        st,
        "{label} ({y:04}-{mo:02}-{d:02} {h:02}:{mi:02}, mode {}): {} - {} error(s) in {} MiB, {} pass(es){}",
        last.mode,
        last.verdict,
        last.errors,
        last.bytes >> 20,
        last.passes,
        if last.mca_corrected + last.mca_uncorrected > 0 {
            format!(
                ", {} machine-check error(s)",
                last.mca_corrected + last.mca_uncorrected
            )
        } else {
            String::new()
        }
    );
}

fn show_info(st: &mut SystemTable<Boot>, smbios_mem: &SmbiosMemory, cpus: &Cpus<'_>) {
    outln!(
        st,
        "CPU:      {} ({} logical enabled)",
        cpu::brand(),
        cpus.enabled
    );
    outln!(st, "Firmware: {}", firmware_string(st));
    outln!(
        st,
        "Memory:   {} MiB installed in {} module(s)",
        report::installed_bytes(smbios_mem) >> 20,
        smbios_mem.dimms.len()
    );
    for d in &smbios_mem.dimms {
        outln!(st, "  {}", d);
    }
    let interleaved = smbios_mem.ranges.iter().any(|r| r.interleaved_depth > 1);
    outln!(
        st,
        "Address map: {} range(s){}",
        smbios_mem.ranges.len(),
        if interleaved {
            " (interleaved: errors map to a group of modules)"
        } else {
            ""
        }
    );
    if cpu::mca_supported() {
        let logged = cpu::mca_snapshot();
        if logged.is_empty() {
            outln!(st, "Machine-check log: empty");
        } else {
            outln!(st, "Machine-check log ({} entries):", logged.len());
            for e in &logged {
                outln!(st, "  {}", report::describe_mca(e));
            }
        }
    } else {
        outln!(st, "Machine-check log: not supported");
    }
}

struct Outcome {
    verdict: Verdict,
    errors: usize,
}

#[allow(clippy::too_many_arguments)]
fn run_mode(
    st: &mut SystemTable<Boot>,
    image: Handle,
    mode: &Mode,
    cpus: &Cpus<'_>,
    smbios_mem: &SmbiosMemory,
    clock: &Clock,
    bit_fade_secs: u64,
    mca_at_start: &[McaError],
) -> Outcome {
    let limit = mode.limit.unwrap_or(usize::MAX);
    let headroom = if mode.limit.is_some() {
        0
    } else {
        FIRMWARE_HEADROOM
    };
    outln!(st, "{}: allocating memory...", mode.name);
    let mut chunks = allocate_up_to(st, limit, headroom);
    if chunks.is_empty() {
        outln!(st, "Could not allocate any memory to test.");
        return Outcome {
            verdict: Verdict::Incomplete,
            errors: 0,
        };
    }
    let bytes: usize = chunks.iter().map(Chunk::bytes).sum();
    let installed = report::installed_bytes(smbios_mem);
    outln!(
        st,
        "Testing {} MiB in {} block(s){} on {} processor(s). Esc stops after the current pattern.",
        bytes / MIB,
        chunks.len(),
        (bytes as u64 * 100)
            .checked_div(installed)
            .map(|pct| format!(" ({}% of installed)", pct.min(100)))
            .unwrap_or_default(),
        cpus.workers()
    );

    let mut regions: Vec<Region<'_>> = chunks
        .iter_mut()
        .map(|c| {
            let base = (c.addr / 8) as usize;
            Region::new(c.words(), base)
        })
        .collect();

    let opts = PatternOptions::default();
    let mut result = TestRunResult::new(bytes);
    let started = clock.now_ms();
    let mut interrupted = false;
    let mut pass = 0usize;
    let mut names: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    ESC_DURING_WAIT.store(false, Ordering::SeqCst);
    'passes: loop {
        outln!(st);
        outln!(
            st,
            "Pass {}   (elapsed {})",
            pass + 1,
            report_time(clock.now_ms() - started)
        );
        for id in &mode.patterns {
            let t0 = clock.now_ms();
            let (name, r) = if canonical_pattern_id(id) == Some("bit-fade") {
                out!(
                    st,
                    "  {:<28} ",
                    format!("Bit fade ({bit_fade_secs} s idle x2)")
                );
                (
                    "Bit fade".to_string(),
                    run_bit_fade(&regions, bit_fade_secs),
                )
            } else {
                let Some(p) = pattern_by_name(id, RANDOM_SEED.wrapping_add(pass as u64)) else {
                    continue;
                };
                out!(st, "  {:<28} ", p.name());
                let r = mp::run(cpus, &mut regions, p.as_ref(), opts);
                (p.name().to_string(), r)
            };
            let elapsed = clock.now_ms() - t0;
            if r.passed {
                outln!(st, "ok    {}", report_time(elapsed));
            } else {
                outln!(
                    st,
                    "FAIL  {} error(s)  {}",
                    r.error_count,
                    report_time(elapsed)
                );
                for e in r.errors.iter().take(3) {
                    let phys = e.address as u64 * 8;
                    outln!(
                        st,
                        "      {:#x} [{}]: wrote {:#018x} read {:#018x}",
                        phys,
                        report::dimm_label(smbios_mem, phys),
                        e.expected,
                        e.actual
                    );
                }
            }
            if !names.contains(&name) {
                names.push(name.clone());
            }
            result.record(
                pass,
                &name,
                PatternResult {
                    duration_ms: elapsed,
                    ..r
                },
            );
            if let Some(last) = result.pattern_results.last_mut() {
                last.started_ms = t0 - started;
            }
            if ESC_DURING_WAIT.load(Ordering::SeqCst) || esc_pressed(st) {
                interrupted = true;
                break 'passes;
            }
        }
        pass += 1;
        result.passes_completed = pass;
        if !mode.repeat {
            break;
        }
        // Repeating modes keep a running total visible.
        outln!(
            st,
            "  -- {} pass(es) done, {} error(s) so far",
            pass,
            result.total_errors
        );
    }
    result.set_duration(clock.now_ms() - started);
    drop(regions);
    for c in chunks {
        free(st, c);
    }

    // Hardware errors: what the machine-check banks gained during the test.
    let mca_after = cpu::mca_snapshot();
    let mca = McaSummary {
        supported: cpu::mca_supported(),
        new: mca_after
            .iter()
            .filter(|e| !mca_at_start.contains(e))
            .copied()
            .collect(),
        earlier: mca_at_start.to_vec(),
    };

    if cpus.workers() == 1 && cpus.multi_capable() {
        warnings.push("Multi-core testing was switched off for this run.".into());
    } else if !cpus.multi_capable() {
        warnings.push("The firmware offers no multi-processor support; one core tested.".into());
    }
    if installed > 0 && (bytes as u64) < installed / 2 && mode.limit.is_none() {
        warnings.push(format!(
            "Only {} MiB of {} MiB could be allocated; the rest is in use by the firmware.",
            bytes / MIB,
            installed >> 20
        ));
    }
    let ctx = AnalysisContext {
        hardware_corrected: mca.new.iter().filter(|e| !e.uncorrected()).count(),
        hardware_uncorrected: mca.new.iter().filter(|e| e.uncorrected()).count(),
        hardware_monitored: mca.supported,
        requested_passes: 1,
        interrupted: interrupted && (!mode.repeat || pass == 0),
        memory_locked: Some(true),
    };
    let mut analysis = analyze(&result, &ctx);
    if let Some(f) = report::locate_errors(&result, smbios_mem) {
        add_finding(&mut analysis, f);
    }

    let (timestamp, when) = now(st);
    let run = BootRun {
        timestamp,
        mode: mode.name,
        cpu: cpu::brand(),
        firmware: firmware_string(st),
        cpus: cpus.enabled,
        workers: cpus.workers(),
        smbios: smbios_mem,
        patterns: names,
        passes_requested: if mode.repeat { 0 } else { 1 },
        bit_fade_secs: mode.patterns.contains(&"bit-fade").then_some(bit_fade_secs),
        warnings,
        result: &result,
        interrupted,
        mca: &mca,
        analysis: &analysis,
    };

    // Verdict screen.
    let _ = st.stdout().clear();
    let mut text = String::new();
    report::diagnosis_text(&mut text, &analysis, SCREEN);
    outln!(
        st,
        "=============================================================="
    );
    outln!(
        st,
        " DimmScope {} - {} MiB, {} pass(es), {}{}",
        mode.name,
        bytes / MIB,
        result.passes_completed,
        report_time(result.total_duration_ms),
        if interrupted { ", stopped" } else { "" }
    );
    outln!(
        st,
        "=============================================================="
    );
    for line in text.lines() {
        outln!(st, "{line}");
    }
    for e in &mca.earlier {
        outln!(st, "Logged before the test: {}", report::describe_mca(e));
    }
    outln!(st);

    // Report files.
    let stamp = file_stamp(&run.timestamp);
    match save_reports(st, image, &stamp, &run) {
        Ok(dir) => outln!(
            st,
            "Report saved to \\{dir}{stamp}.txt and .json on the boot drive."
        ),
        Err(e) => outln!(st, "Could not save the report to the boot drive: {e}"),
    }

    let summary = LastRun {
        verdict: analysis.verdict,
        errors: result.total_errors as u64,
        bytes: bytes as u64,
        passes: result.passes_completed as u32,
        mca_corrected: ctx.hardware_corrected as u32,
        mca_uncorrected: ctx.hardware_uncorrected as u32,
        when,
        mode: mode.key,
    };
    if let Some(prev) = lastrun::load(st.runtime_services()) {
        show_last_run(st, "Previous run", &prev);
    }
    if !lastrun::store(st.runtime_services(), &summary) {
        outln!(
            st,
            "(The result could not be stored in NVRAM for the next boot.)"
        );
    }
    Outcome {
        verdict: analysis.verdict,
        errors: result.total_errors,
    }
}

fn report_time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}.{}s", s, (ms % 1000) / 100)
    }
}

fn save_reports(
    st: &SystemTable<Boot>,
    image: Handle,
    stamp: &str,
    run: &BootRun<'_>,
) -> Result<&'static str, String> {
    // uefi::fs paths are absolute and must not start with a separator.
    let dir = "dimmscope\\";
    let proto = st
        .boot_services()
        .get_image_file_system(image)
        .map_err(|e| format!("no file system ({:?})", e.status()))?;
    let mut fs = uefi::fs::FileSystem::new(proto);
    let dir16 = CString16::try_from("dimmscope").map_err(|_| "bad path".to_string())?;
    fs.create_dir_all(dir16.as_ref())
        .map_err(|e| format!("{e:?}"))?;
    for (ext, body) in [
        ("txt", report::to_text(run)),
        ("json", report::to_json(run)),
    ] {
        let path = CString16::try_from(format!("{dir}{stamp}.{ext}").as_str())
            .map_err(|_| "bad path".to_string())?;
        // Windows-friendly line endings for the text file.
        let body = if ext == "txt" {
            body.replace('\n', "\r\n")
        } else {
            body
        };
        fs.write(path.as_ref(), body.as_bytes())
            .map_err(|e| format!("{e:?}"))?;
    }
    Ok(dir)
}

fn print_menu(st: &mut SystemTable<Boot>, cpus: &Cpus<'_>, bit_fade_secs: u64, bit_fade_oc: bool) {
    outln!(
        st,
        "  1  Quick check (2 patterns, up to {} MiB), then continue booting",
        QUICK_LIMIT / MIB
    );
    outln!(
        st,
        "  2  Overclock stability: {} timing/voltage patterns{}, all free memory, until Esc",
        OVERCLOCK.len(),
        if bit_fade_oc { " + bit fade" } else { "" }
    );
    outln!(
        st,
        "  3  Full test: all {} patterns incl. {} s bit fade, one pass",
        BUILTIN_PATTERNS.len(),
        bit_fade_secs
    );
    outln!(st, "  4  Burn-in: all patterns except bit fade, until Esc");
    outln!(
        st,
        "  5  System information (CPU, memory modules, machine-check log)"
    );
    outln!(
        st,
        "  C  Multi-core: {}",
        if !cpus.multi_capable() {
            "not available (one core)".to_string()
        } else if cpus.single {
            format!("OFF (press C to use {} cores)", cpus.enabled)
        } else {
            format!("ON, {} cores test (press C for one core)", cpus.workers())
        }
    );
    outln!(
        st,
        "  F  Bit-fade wait: {} s per phase (press F to change)   B  Bit fade in mode 2: {}",
        bit_fade_secs,
        if bit_fade_oc { "on" } else { "off" }
    );
    outln!(st, "  X  Forget the stored last result");
    outln!(st, "  0 / Esc  Continue booting      R  Reboot");
}

#[entry]
fn main(image: Handle, mut st: SystemTable<Boot>) -> Status {
    if !heap::init(st.boot_services()) {
        return Status::OUT_OF_RESOURCES;
    }
    if uefi::helpers::init(&mut st).is_err() {
        return Status::ABORTED;
    }
    // Firmware arms a 5-minute watchdog for boot applications; a memory
    // test can legitimately take longer, so disable it.
    let _ = st.boot_services().set_watchdog_timer(0, 0x10000, None);
    let _ = st.stdout().clear();

    // A second handle on the system table for long-lived protocol borrows
    // while `st` is used mutably for console output.
    let Some(bst) = uefi::table::system_table_boot() else {
        return Status::ABORTED;
    };
    let mut cpus = Cpus::detect(bst.boot_services());
    let mca_at_start = cpu::mca_snapshot();
    let smbios_mem = read_smbios(&st);
    let clock = Clock::calibrate(|us| bst.boot_services().stall(us));
    let mut bit_fade_secs = DEFAULT_BIT_FADE_SECS;
    let mut bit_fade_oc = false;
    let mut first = true;

    loop {
        outln!(
            st,
            "DimmScope {} - pre-boot memory test and diagnosis",
            env!("CARGO_PKG_VERSION")
        );
        outln!(
            st,
            "{} | {} MiB in {} module(s) | {} CPU(s)",
            cpu::brand(),
            report::installed_bytes(&smbios_mem) >> 20,
            smbios_mem.dimms.len(),
            cpus.enabled
        );
        if let Some(last) = lastrun::load(st.runtime_services()) {
            show_last_run(&mut st, "Last run", &last);
        }
        if !mca_at_start.is_empty() {
            outln!(
                st,
                "Note: {} machine-check error(s) were logged before DimmScope started (see 5).",
                mca_at_start.len()
            );
        }
        outln!(st);
        print_menu(&mut st, &cpus, bit_fade_secs, bit_fade_oc);
        outln!(st);
        let timeout = if first { Some(MENU_TIMEOUT_MS) } else { None };
        if first {
            outln!(
                st,
                "Choose (the quick check starts in {} s): ",
                MENU_TIMEOUT_MS / 1000
            );
        } else {
            outln!(st, "Choose: ");
        }
        let key = read_key(&mut st, timeout);
        let choice = match key {
            Some(Key::Printable(c)) => char::from(c).to_ascii_uppercase(),
            Some(Key::Special(ScanCode::ESCAPE)) => '0',
            None if first => '1',
            _ => '?',
        };
        first = false;
        let _ = st.stdout().clear();

        match choice {
            '0' => return Status::SUCCESS,
            'R' => st
                .runtime_services()
                .reset(ResetType::COLD, Status::SUCCESS, None),
            'C' => cpus.single = !cpus.single,
            'B' => bit_fade_oc = !bit_fade_oc,
            'F' => {
                bit_fade_secs = match bit_fade_secs {
                    0..=29 => 30,
                    30..=59 => 60,
                    60..=179 => 180,
                    180..=599 => 600,
                    _ => 5,
                }
            }
            'X' => {
                lastrun::clear(st.runtime_services());
            }
            '5' => {
                show_info(&mut st, &smbios_mem, &cpus);
                outln!(st);
                outln!(st, "Press any key to return to the menu.");
                read_key(&mut st, None);
                let _ = st.stdout().clear();
            }
            c => {
                let Some(mode) = mode_for(c, bit_fade_oc) else {
                    continue;
                };
                let outcome = run_mode(
                    &mut st,
                    image,
                    &mode,
                    &cpus,
                    &smbios_mem,
                    &clock,
                    bit_fade_secs,
                    &mca_at_start,
                );
                if mode.then_boot && outcome.verdict == Verdict::Pass {
                    outln!(st, "Continuing to boot...");
                    st.boot_services().stall(3_000_000);
                    return Status::SUCCESS;
                }
                outln!(st);
                outln!(
                    st,
                    "Press M for the menu, R to reboot, any other key to continue booting."
                );
                match read_key(&mut st, None) {
                    Some(Key::Printable(c)) if matches!(char::from(c), 'r' | 'R') => st
                        .runtime_services()
                        .reset(ResetType::COLD, Status::SUCCESS, None),
                    Some(Key::Printable(c)) if matches!(char::from(c), 'm' | 'M') => {
                        let _ = st.stdout().clear();
                    }
                    _ => {
                        return if outcome.errors == 0 {
                            Status::SUCCESS
                        } else {
                            Status::DEVICE_ERROR
                        }
                    }
                }
            }
        }
    }
}
