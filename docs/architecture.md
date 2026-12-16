# DimmScope Architecture

## Crates

```text
                      dimmscope-core  (algorithms, results; no I/O; no_std + alloc capable)
                     /      |       \
     dimmscope-platform   dimmscope-plugins   dimmscope-boot (UEFI, no_std)
        /      |    \
 dimmscope-report | dimmscope-distributed
        |        dimmscope-adaptive
 dimmscope-cloud
        \________________________________
                 dimmscope-cli, dimmscope-gui   (front ends)
```

| Crate | Responsibility |
|-------|----------------|
| `dimmscope-core` | `Memory` trait, `SliceMemory` (volatile / non-temporal access, cache flush, idle), `TestPattern` and the 17 built-in patterns (`algorithms.rs`, `stress.rs`), `ErrorCollector`, `Runner` (scoped threads, chunking, pinning hook, per-pass CPU rotation), `run_plan`, `TestRunResult`, fault classification, the diagnosis engine (`analysis.rs`), fault simulation (`sim.rs`), the self-test (`selftest.rs`) and the SMBIOS type 17/20 parser (`smbios.rs`, shared with the UEFI app). |
| `dimmscope-platform` | `allocate_memory` → owning `Allocation` (mmap / VirtualAlloc, lock, hugepages); thread pinning across Windows processor groups and Linux (`affinity.rs`); hardware error capture from WHEA and EDAC (`hwerrors.rs`); DIMM info; sensors and the per-pattern `TemperatureProbe`. |
| `dimmscope-report` | `Report` (host info, settings, warnings, result, hardware errors, diagnosis), rendered as JSON (schema v2; v1 still loads), text or self-contained HTML. |
| `dimmscope-plugins` | `Plugin`, `PluginRegistry`, the Bit Rotation pattern, and the TOML user-pattern loader. |
| `dimmscope-adaptive` | SQLite run history keyed by a stable hardware signature, and a UCB1 bandit. |
| `dimmscope-distributed` | `Coordinator` / `Worker`: N threads, each with its own allocation, aggregated results. |
| `dimmscope-cloud` | Blocking HTTPS client that uploads reports to a user-supplied collector. |
| `dimmscope-cli` | `dimmscope` binary; its library half holds config and size parsing (fuzzed). |
| `dimmscope-gui` | egui app; runs tests on a background thread. |
| `dimmscope-boot` | UEFI application reusing `dimmscope-core` without `std`: MP Services multi-core runner (`mp.rs`), spin-locked heap usable from all cores (`heap.rs`), CPUID/TSC clock/machine-check banks (`cpu.rs`), report files (`report.rs`), NVRAM last-run record (`lastrun.rs`). |

## Data flow of `dimmscope run`

1. Parse the CLI arguments and an optional TOML config (CLI values win).
2. Resolve the pattern list (weights, `--pattern`, `--plugin`, adaptive pick).
3. `dimmscope_platform::allocate_memory` maps a page-aligned, zeroed buffer
   and tries to lock it and back it with hugepages, collecting warnings for
   anything that fails.
4. `dimmscope_core::run_plan` runs passes over the pattern list until both
   the minimum pass count and the minimum duration are reached, the run is
   stopped by an error, or it is cancelled (Ctrl-C). Each pattern runs through
   `Runner`, which splits the buffer into page-aligned chunks, one per scoped
   thread. Each thread pins itself to a CPU; the chunk-to-CPU assignment
   moves by about half the CPU count every pass (`rotated_cpu`), so over
   several passes each chunk is tested from distant cores.
5. Meanwhile an `HwErrorMonitor` watches WHEA / EDAC, and a temperature
   sample is taken after each pattern.
6. Results go into a `TestRunResult`; `Report::new(...).with_run_context(...)`
   adds hardware errors and runs `analyze`, and the report is rendered.

## Diagnosis

`dimmscope_core::analyze` looks only at data in the result, so it works the
same for live runs, saved reports and the pre-boot app. It tallies errors
per bit, byte lane, XOR mask, address and pattern, then applies independent
heuristics, each producing a `Finding` with a confidence:

| Finding | Evidence |
|---------|----------|
| Stuck bit | one single-bit mask dominates and the same cell fails in several runs or on several reads |
| Byte lane | multi-bit errors confined to one of the 8 byte lanes (one DQ group / chip) |
| Address fault | address-own-address failures or aliasing classifications |
| Retention | errors only in bit fade |
| Disturbance | errors only (or mostly) in row stress |
| Timing / voltage | scattered, non-repeating addresses with random-data patterns failing |
| Intermittent | the same cell does not fail every run |
| Thermal | errors start only after the temperature climbed |
| Hardware reported | WHEA / EDAC / MCA reports during the run |
| Slowdown | a pattern got ≥10 % slower over the run (throttling, retries) |
| Coverage | memory not locked, run interrupted early |
| Location | (pre-boot) the module the failing addresses map to |

The verdict is FAIL if any data was wrong, UNSTABLE if only the hardware
reported corrected errors, INCOMPLETE if stopped before the first pass ended,
otherwise PASS.

## Pre-boot app

The UEFI app allocates free memory in blocks of up to 1 GiB (keeping 64 MiB
for the firmware) and runs each pattern over all blocks at once: jobs of
equal size are handed to the application processors through
`EFI_MP_SERVICES_PROTOCOL.StartupAllAPs`; the bootstrap processor takes any
left over. APs may not call boot services, so all heap allocations go to a
spin-locked 32 MiB heap reserved at start-up, and the error collector is
pre-allocated. Bit fade runs on the bootstrap processor over all blocks at
once, so the whole of memory sits idle at the same time and Esc still works.
Machine-check banks (`IA32_MCG_CAP`, `IA32_MCi_STATUS/ADDR`) are read on the
bootstrap processor before and after a run.

## Key design decisions

- **Algorithms are written against `Memory`, not slices.** Production runs use
  `SliceMemory`. Unit tests use a simulated memory with injectable stuck bits,
  aliased addresses and coupling faults, which proves each pattern detects the
  faults it claims to.
- **Every access is volatile.** Without this, an optimising compiler can
  reuse the value it just wrote instead of reading memory back, and the test
  silently tests nothing.
- **March tests are word-oriented.** Each bit-level March algorithm runs once
  per data background (`0x00…`, `0x55…`, `0x33…`, `0x0F…`, `0x00FF…`,
  `0x0000FFFF…`, `0x00000000FFFFFFFF`) to expose coupling between bits within
  a word.
- **Bounded error storage.** A failing DIMM can produce millions of
  mismatches, so only the first 1024 per pattern are stored, though all are
  counted.
- **Locking and hugepages are best effort.** Failing to lock memory is not a
  reason to refuse to test it. The report records what was actually granted.
- **Chunked parallelism.** Parallel runs split the buffer, so address-decoder
  faults between chunks are only detected within each chunk. Use `--threads 1`
  for whole-buffer address coverage.
- **Prove detection, don't assume it.** `dimmscope self-test` injects faults
  through the same code paths as a real run (including a real allocated
  buffer) and checks both detection and diagnosis.

## Error handling

Library crates return `Result<_, DimmScopeError>` (or crate-specific error
enums) and do not call `unwrap()` on fallible operations. The CLI maps errors
to exit codes: 2 for configuration errors, 3 for runtime errors.
