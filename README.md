# DimmScope

A cross-platform memory (RAM) tester written in Rust, for overclockers, system
builders and hardware validators. It runs from the command line or a desktop
GUI on Linux, Windows and macOS, or as a UEFI application before the OS boots.

DimmScope is an independent, clean-room project inspired by
[TestMem5](https://github.com/CoolCmd/TestMem5). It shares no code with it.

> **Status: early (0.1).** The test engine, CLI, reports, GUI and UEFI
> application work and are tested in CI, and `dimmscope self-test` proves
> fault detection on your machine, but DimmScope has not yet been validated
> against known-bad hardware at scale. Don't rely on it as your only
> stability test yet.

## Features

**Finding errors**

- **17 test patterns**, each verified against simulated faults in the test
  suite: March C, C-, LR and SR (word-oriented, 7 data backgrounds), Walking
  1s/0s, Checkerboard, Address-own-address, Block move, seeded Random,
  Butterfly, plus the patterns that catch overclocking faults fastest:
  - **Moving inversions** (fixed backgrounds and random data) for marginal
    timings and voltages,
  - **Modulo-20** for faults that depend on neighbouring writes,
  - **Solid bits**,
  - **Bit fade**: write, leave memory idle (60 s by default), verify. Finds
    refresh and retention problems (tREFI, tRFC, heat),
  - **Row stress**: a row-hammer–style disturbance test that keeps reopening
    distant rows with cache flushes and checks that neighbouring data survives.
  Also the *Bit Rotation* plugin pattern and your own patterns in TOML.
- **Every logical CPU, pinned**: one page-aligned chunk per thread, each
  thread pinned to a CPU (Windows processor groups and Linux), and the
  chunk-to-CPU assignment **rotates every pass** so every region is tested
  through different cores, caches and (on multi-CCD/multi-socket CPUs)
  fabric paths.
- **Real memory accesses**: every read and write is volatile; optional cache
  bypass uses non-temporal stores on x86_64.

**Explaining errors**

- **Diagnosis**: every run ends in **PASS**, **FAIL**, **UNSTABLE** (no wrong
  data, but the hardware corrected errors) or **INCOMPLETE**, with a
  plain-language explanation and next steps. It recognises stuck bits, a
  single failing byte lane / DQ group, address-decoder faults, retention
  (bit-fade) failures, disturbance (row-stress) errors, timing/voltage
  margin, intermittent faults, thermal correlation, and patterns that got
  slower during the run.
- **Hardware error capture**: corrected and uncorrected memory errors the
  hardware reports while the test runs: Windows WHEA events, Linux EDAC
  counters (per DIMM where available), and CPU machine-check banks in the
  pre-boot app. An ECC system that silently corrects errors is flagged as
  UNSTABLE instead of passing.
- **Error statistics**: errors per bit (64-bar chart in HTML and the GUI),
  per byte lane, 0→1 vs 1→0 flips, repeat offenders, most common XOR masks.
- **Temperature** sampled after every pattern, shown per pattern in reports.
- **Self-test** (`dimmscope self-test`): injects known faults (stuck bits,
  aliasing, coupling, retention, intermittent) into simulated memory and into
  a real buffer, and checks they are detected *and diagnosed* correctly,
  so you can trust a PASS on your machine.

**Before the OS boots** (UEFI app, see below): every core via MP Services,
memory modules from SMBIOS, failing address → module, machine-check capture,
bit fade, endless burn-in, reports saved to the USB stick, and the previous
result remembered across reboots.

**Everything else**

- OS page allocation with best-effort locking (`mlock` / `VirtualLock`) and
  hugepages (Linux, Windows large pages, Intel macOS superpages).
- Reports in text, JSON (versioned schema, older files still load) and
  self-contained HTML; `dimmscope report` re-renders any saved JSON, including
  the ones the pre-boot app writes.
- DIMM details from SMBIOS (size, type, speed, rated speed, ranks, voltage,
  serial), sensors where the OS exposes them.
- Adaptive mode (local SQLite history + UCB1 bandit), in-process multi-worker
  runs, opt-in upload to a server you control.
- **No telemetry.** Nothing leaves your machine unless you run
  `dimmscope cloud upload`.

### How it compares

| | DimmScope | Typical Windows OC testers | Typical pre-boot testers |
|---|---|---|---|
| Runs on | Windows, Linux, macOS, UEFI | Windows | UEFI / BIOS |
| Free and open source | GPL-3.0 | varies | varies |
| Overclocking patterns + bit fade + row stress | ✓ | partly | ✓ |
| Threads pinned and rotated between passes | ✓ | varies | n/a |
| Diagnosis in plain language | ✓ | — | — |
| Captures ECC / machine-check errors during the run | ✓ (WHEA, EDAC, MCA) | — | some |
| Failing address → memory module | pre-boot | — | some |
| Proves its own detection (self-test) | ✓ | — | — |
| Scriptable CLI, exit codes, JSON | ✓ | — | — |
| Result remembered across reboots for A/B tuning | pre-boot | — | — |

### Not yet implemented

- Reading memory timings (CL, tRCD, …) and SPD EEPROMs over SMBus: these
  need a kernel driver or chipset-specific code. DIMM data comes from SMBIOS.
- Exact physical-address → DIMM mapping on interleaved systems (needs the
  memory controller's address map, which is CPU-specific).
- Networked multi-node testing (the `distributed` command runs its workers in
  one process).
- Sensors on Windows usually need vendor drivers or admin rights.
- **macOS** builds from the same code but is not tested in CI or maintained
  by the project. If you need it, you are welcome to test and fix it in a
  fork or send a pull request.

See [docs/roadmap.md](docs/roadmap.md).

## Building

Requires Rust **1.89+** ([rustup](https://rustup.rs)).

```bash
cargo build --release              # CLI + GUI  -> target/release/dimmscope, dimmscope-gui
cargo test                         # full test suite
make quality                       # fmt, clippy, tests, docs, UEFI build (needs make)
```

On Linux the GUI needs the usual X11/Wayland development packages, e.g. on
Debian/Ubuntu:
`sudo apt install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libgl1-mesa-dev`.

The UEFI application is built separately:

```bash
rustup target add x86_64-unknown-uefi
cargo build -p dimmscope-boot --target x86_64-unknown-uefi --release
# -> target/x86_64-unknown-uefi/release/dimmscope-boot.efi
```

## Usage

```bash
dimmscope self-test                             # prove fault detection works here
dimmscope info                                  # OS, CPU, DIMMs, sensors, error monitoring
dimmscope patterns                              # list available patterns
dimmscope run --size 4G                         # March C- over 4 GiB (default pattern)
dimmscope run --config configs/overclock.toml   # overclocking stability profile
dimmscope run --size 8G -p moving-inversions-random,modulo-20,row-stress --passes 3
dimmscope run --size 75% --duration 2h --continue-on-error
dimmscope run -p bit-fade --bit-fade-secs 300   # longer retention test
dimmscope run --config configs/karhu.toml --report html --output report.html
dimmscope report result.json --format html -o result.html   # re-render a saved report
dimmscope run --adaptive                        # let past results choose the pattern
dimmscope run --size 1G --plugin configs/plugins/example-stripes.toml
dimmscope distributed --workers 8 --size-per-worker 512M -p march-c-,random
dimmscope config gen --profile quick --output my.toml
dimmscope config validate my.toml
```

`dimmscope run --help` lists all options. Command-line options override values
from `--config`. Progress goes to stderr and the report goes to stdout or
`--output`, so `dimmscope run --report json > result.json` works.

`--duration` takes seconds or units (`90`, `45m`, `1h30m`, `2d`). Threads
default to every logical CPU, pinned and rotated each pass; `--no-pin` turns
pinning off.

The diagnosis is printed to stderr at the end of every run and included in
every report format.

`--size` accepts `K/M/G/T` suffixes (binary units), a percentage of currently
available memory (`75%`), or `0`, which means 90 % of available memory.
Testing more memory than is free makes the OS swap. Memory used by the OS and
other programs is never tested; use the UEFI application for wider coverage.

Press **Ctrl-C** once to stop after the current pattern and still write the
report. Press it twice to abort immediately.

### Exit codes

| Code | Meaning |
|------|---------|
| 0 | PASS: all tests passed |
| 1 | FAIL or UNSTABLE: memory errors were found, or the hardware reported corrected errors |
| 2 | Usage or configuration error |
| 3 | Runtime / OS error (allocation, I/O, network) |
| 130 | INCOMPLETE: interrupted before any error was found |

### Privileges

- **Linux**: locking more than `ulimit -l` needs root or `CAP_IPC_LOCK`.
  Explicit hugepages need `vm.nr_hugepages`. DIMM info needs root.
- **Windows**: large pages need the *Lock pages in memory* user right.
- Without these, DimmScope still runs and lists what it couldn't do in the
  report's warnings.

## Configuration files

Shipped profiles live in [`configs/`](configs/):

| Profile | Run time (minimum) | Size | Patterns |
|---------|--------------------|------|----------|
| `quick.toml` | 2 min | 1 GiB | 5 |
| `default.toml` | 5 min | 1 GiB | 6 |
| `overclock.toml` | 30 min | 85 % of available | 7 overclocking-focused (bit fade optional) |
| `karhu.toml` | 10 min | 2 GiB | 16 (all except bit fade) |
| `anta777-extreme.toml` | 1 h, ≥5 passes | 90 % of available | all 17 |

```toml
[run]
duration = "5m"      # minimum time (seconds or "90s", "45m", "2h"); passes repeat until reached
passes = 2           # minimum passes over the pattern list
threads = 0          # 0 = every logical CPU
stop_on_error = true
# pin_threads = true # pin threads to CPUs and rotate them each pass
# bit_fade_secs = 60 # idle time per bit-fade phase
# cache_bypass = false
# seed = 12345

[memory]
size = "1G"          # "512M", "75%", or "0" (= 90% of available)
hugepages = true
lock = true

[patterns]           # pattern = weight; higher runs first, 0 disables
march-c- = 5
checkerboard = 2

[patterns.custom]    # optional user pattern file, relative to this config
enabled = false
path = ""
```

### User-defined patterns

```toml
name = "stripes"
description = "Byte and half-word stripes"
values = ["0xFFFF_0000_FFFF_0000", "0x00FF_00FF_00FF_00FF", 42]
```

The values are written across the buffer in a repeating cycle and verified,
then the same is done with their complements. Check a file with
`dimmscope plugins check file.toml`, then run it with `--plugin file.toml`.

## GUI

```bash
cargo run --release -p dimmscope-gui
```

Choose a pattern set (the *overclock* preset, *all*, or one pattern), size,
threads, passes and a minimum duration, then press **Run test**. The run
shows live progress, temperature and hardware error reports. When it ends
you get the verdict, the diagnosis, a per-bit error chart and the error list.
**Self-test** proves fault detection works on your machine. Export the result
as HTML or JSON.

## UEFI (pre-boot) testing

`dimmscope-boot.efi` tests memory before any OS is loaded, so it reaches
memory an OS would hold and no OS driver can interfere.

| Key | Mode |
|-----|------|
| 1 | Quick check: 2 patterns over up to 1 GiB, then the boot continues (starts automatically after 10 s) |
| 2 | Overclock stability: the 7 overclocking patterns over all free memory, repeated until Esc (`B` adds bit fade) |
| 3 | Full test: all 17 patterns including bit fade, one pass |
| 4 | Burn-in: all patterns except bit fade, repeated until Esc |
| 5 | System information: CPU, memory modules (SMBIOS), machine-check log |
| C / F / X | Toggle multi-core · change the bit-fade wait (5 s - 10 min) · forget the stored result |
| 0, Esc / R | Continue booting / reboot |

What it adds over a plain pattern loop:

- **All cores**: patterns run on every CPU through the firmware's MP Services
  protocol (falls back to one core, or press `C`).
- **Which module failed**: memory modules are read from SMBIOS and each
  failing physical address is matched to a module via the SMBIOS address
  map. If the memory is interleaved, it says so and tells you how to isolate
  the module.
- **Hardware errors**: the CPU's machine-check banks are read before and
  after the test, so ECC corrections and memory-controller errors count. If
  errors were already logged at start-up (for example a crash before a warm
  reset), they are shown.
- **Diagnosis** on screen, as in the desktop tool.
- **Reports on the stick**: `\dimmscope\<date>-<time>.txt` and `.json` on the
  drive it was started from. Render the JSON on any PC with
  `dimmscope report <file>.json --format html -o report.html`.
- **Memory between boots**: the last result (verdict, errors, size, passes,
  hardware errors) is kept in an NVRAM variable and shown on the next start,
  so you can compare runs after changing timings.

To run it from a USB stick: format the stick as FAT32, copy the file to
`EFI/BOOT/BOOTX64.EFI`, and boot from it. The binary is unsigned, so **Secure
Boot must be disabled**.

> The pre-boot app is built and linted in CI and has been boot-tested in
> QEMU with OVMF (multi-core, all modes, Esc, report files, NVRAM), but not
> yet on a wide range of real firmware. Please report firmware it
> misbehaves on.

## Project layout

```
crates/
  dimmscope-core         patterns, runner, diagnosis, self-test, SMBIOS parsing (no I/O, no_std capable)
  dimmscope-platform     page allocation, locking, hugepages, thread pinning, WHEA/EDAC capture, DIMM info, sensors
  dimmscope-report       text / JSON / HTML reports
  dimmscope-cli          `dimmscope` binary + config parsing
  dimmscope-gui          `dimmscope-gui` desktop app (egui)
  dimmscope-boot         UEFI application (multi-core, MCA, SMBIOS, reports, NVRAM)
  dimmscope-adaptive     SQLite history + UCB1 bandit
  dimmscope-plugins      Bit Rotation + TOML pattern files
  dimmscope-distributed  multi-worker runs
  dimmscope-cloud        opt-in report upload to a self-hosted collector
configs/                shipped profiles and an example pattern file
docs/                   architecture, adaptive testing, cloud API, roadmap
fuzz/                   cargo-fuzz targets: config/size/duration/pattern parsers, SMBIOS tables, reports
```

See [docs/architecture.md](docs/architecture.md) for how the pieces fit together.

## Contributing

See [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md).

## License

GPL-3.0-only. See [LICENSE](LICENSE).
