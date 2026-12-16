# DimmScope Roadmap

## Done (0.1)

- [x] Word-oriented March C / C- / LR / SR, Walking 1s/0s, Checkerboard,
      Address-own-address, Block move, Random data, Butterfly
- [x] Overclocking patterns: moving inversions (fixed and random), modulo-20,
      solid bits, bit fade, row stress
- [x] Fault-injection test suite (stuck-at, aliasing, coupling, retention,
      intermittent) and the user-facing `dimmscope self-test`
- [x] Diagnosis engine with verdicts (PASS / FAIL / UNSTABLE / INCOMPLETE)
- [x] Thread pinning with per-pass CPU rotation (Windows processor groups, Linux)
- [x] Hardware error capture: WHEA (Windows), EDAC (Linux), MCA (pre-boot)
- [x] Per-pattern temperature samples
- [x] Volatile and non-temporal (cache-bypass) memory access
- [x] Multi-threaded runner (scoped threads, one chunk per thread)
- [x] OS page allocation, best-effort locking and hugepages (Linux, Windows, macOS)
- [x] Text / JSON / HTML reports
- [x] CLI with TOML configs, minimum duration, Ctrl-C handling, exit codes
- [x] DIMM information from SMBIOS (Windows; Linux as root)
- [x] Temperature sensors via sysinfo
- [x] Adaptive pattern selection (SQLite + UCB1)
- [x] Plugin patterns and user-defined TOML patterns
- [x] Multi-worker runs (in-process)
- [x] Opt-in report upload to a self-hosted collector
- [x] egui GUI with background runs, cancellation and export
- [x] UEFI application: all cores via MP Services, SMBIOS modules and
      address → module mapping, machine-check capture, bit fade, burn-in,
      report files on the boot drive, NVRAM last-run comparison
- [x] CI on Linux and Windows, aarch64 cross-build, UEFI build, fuzzing, cargo-audit

## Next

- [ ] Validate detection against known-faulty DIMMs and publish the results
- [ ] Throughput tuning (SIMD stores, prefetch control) and benchmarks
- [ ] Per-pattern cancellation (stop mid-pattern, not only between patterns)
- [ ] Exact address → module/rank/bank decoding (per-CPU memory controller
      address maps), to aim row stress at real neighbouring rows
- [ ] Machine-check banks of every core in the pre-boot app (only the
      bootstrap processor's view is read today)
- [ ] Mid-pattern Esc in the pre-boot app
- [ ] Memory timings via platform drivers (Linux `amd_smn` / Intel MCHBAR)
- [ ] Direct SPD reads over SMBus (Linux `ee1004` / `spd5118` drivers)
- [ ] Sensor graph in the GUI
- [ ] Networked multi-node mode on top of the serialisable `WorkerConfig` / `NodeResult`
- [ ] Reference collector server for `dimmscope cloud`
- [ ] macOS CI job (removed while GitHub-hosted macOS runners were unavailable)
- [ ] Signed UEFI binary / Secure Boot support; QEMU+OVMF test in CI
- [ ] Release packaging (GitHub releases with prebuilt binaries)
