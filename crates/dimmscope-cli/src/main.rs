//! DimmScope command-line interface.
//!
//! Exit codes: 0 = passed, 1 = memory errors found (or the hardware reported
//! errors during the run), 2 = usage/configuration error, 3 = runtime/OS
//! error, 130 = interrupted before any error was found.

use clap::{Args, Parser, Subcommand};
use dimmscope_cli::{parse_duration, parse_size, FileConfig, MemorySize};
use dimmscope_core::{
    canonical_pattern_id, pattern_by_name, run_plan, BitFade, DimmScopeError, PlanEvent, RunConfig,
    TestPattern, Verdict, BUILTIN_PATTERNS, DEFAULT_BIT_FADE_SECS, DEFAULT_RANDOM_SEED,
};
use dimmscope_platform::{
    allocate_memory, logical_cpus, pin_current_thread, pinning_supported, AllocOptions,
    HwErrorMonitor, TemperatureProbe,
};
use dimmscope_plugins::PluginRegistry;
use dimmscope_report::{
    format_bytes, format_duration_ms, HostInfo, Report, ReportFormat, RunSettings,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(name = "dimmscope", version, about = "A cross-platform memory (RAM) tester", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Log level for diagnostic output (error, warn, info, debug, trace)
    #[arg(long, global = true, default_value = "warn")]
    log_level: String,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run memory tests
    Run(RunArgs),
    /// Show system, DIMM and sensor information
    Info {
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// List available test patterns
    Patterns,
    /// Prove that fault detection works on this machine (injects faults)
    SelfTest {
        /// Real memory to run the injection test on
        #[arg(short, long, default_value = "64M")]
        size: String,
        /// Print machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Re-render a saved JSON report (also reports from the UEFI app)
    Report {
        /// JSON report file
        file: PathBuf,
        /// Output format: text, json or html
        #[arg(short, long, default_value = "text")]
        format: String,
        /// Write to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Print the version
    Version,
    /// Validate or generate configuration files
    #[command(subcommand)]
    Config(ConfigCommands),
    /// Manage pattern plugins
    #[command(subcommand)]
    Plugins(PluginCommands),
    /// Run several isolated workers, each testing its own allocation
    Distributed(DistributedArgs),
    /// Upload reports to a self-hosted collector (opt-in)
    #[command(subcommand)]
    Cloud(CloudCommands),
}

#[derive(Args, Debug)]
struct RunArgs {
    /// TOML configuration file; command-line options override it
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Memory to test: e.g. 512M, 4G, 75% (of available), 0 (= 90% of available)
    #[arg(short, long)]
    size: Option<String>,

    /// Pattern(s) to run, comma separated (see `dimmscope patterns`)
    #[arg(short, long, value_delimiter = ',')]
    pattern: Vec<String>,

    /// Add a user-defined pattern from a TOML file (repeatable)
    #[arg(long = "plugin", value_name = "FILE")]
    plugins: Vec<PathBuf>,

    /// Worker threads (default: every logical CPU)
    #[arg(short, long)]
    threads: Option<usize>,

    /// Do not pin worker threads to CPUs
    #[arg(long)]
    no_pin: bool,

    /// Idle time per bit-fade phase in seconds (default 60)
    #[arg(long, value_name = "SECS")]
    bit_fade_secs: Option<u64>,

    /// Minimum number of passes over the pattern list
    #[arg(short = 'n', long)]
    passes: Option<usize>,

    /// Keep running passes until at least this long: seconds or e.g. 30m, 8h, 1h30m
    #[arg(short, long, value_name = "TIME")]
    duration: Option<String>,

    /// Stop at the first error (default)
    #[arg(long, conflicts_with = "continue_on_error")]
    stop_on_error: bool,

    /// Keep testing after errors are found
    #[arg(long)]
    continue_on_error: bool,

    /// Report format: text, json, html or none
    #[arg(short, long, default_value = "text")]
    report: String,

    /// Write the report to this file instead of stdout
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Do not request hugepages / large pages
    #[arg(long)]
    no_hugepages: bool,

    /// Do not lock the test buffer in RAM
    #[arg(long)]
    no_lock: bool,

    /// Use non-temporal stores so writes bypass the CPU cache (x86_64)
    #[arg(long)]
    cache_bypass: bool,

    /// Seed for the random pattern
    #[arg(long)]
    seed: Option<u64>,

    /// Let the adaptive bandit choose the pattern from past runs on this machine
    #[arg(long, conflicts_with = "pattern")]
    adaptive: bool,

    /// Adaptive history database (default: ~/.dimmscope/runs.db)
    #[arg(long)]
    db_path: Option<PathBuf>,

    /// Suppress progress output
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Subcommand, Debug)]
enum ConfigCommands {
    /// Validate a configuration file
    Validate {
        /// Path to the config file
        path: PathBuf,
    },
    /// Print a shipped profile (default, quick, karhu, overclock, anta777-extreme)
    Gen {
        /// Profile name
        #[arg(long)]
        profile: String,
        /// Write to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum PluginCommands {
    /// List built-in plugin patterns
    List,
    /// Validate a user-defined pattern file
    Check {
        /// Pattern TOML file
        file: PathBuf,
    },
}

#[derive(Args, Debug)]
struct DistributedArgs {
    /// Number of workers
    #[arg(short, long, default_value_t = 4)]
    workers: usize,
    /// Memory each worker allocates and tests
    #[arg(short, long, default_value = "64M")]
    size_per_worker: String,
    /// Pattern(s), comma separated
    #[arg(short, long, value_delimiter = ',', default_value = "march-c-")]
    pattern: Vec<String>,
    /// Passes per worker
    #[arg(short = 'n', long, default_value_t = 1)]
    passes: usize,
    /// Keep testing after errors are found
    #[arg(long)]
    continue_on_error: bool,
    /// Use non-temporal stores (x86_64)
    #[arg(long)]
    cache_bypass: bool,
    /// Base seed for the random pattern (varied per worker)
    #[arg(long)]
    seed: Option<u64>,
    /// Write the JSON result to this file
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum CloudCommands {
    /// Upload a JSON report written by `dimmscope run --report json`
    Upload {
        /// Report file
        report: PathBuf,
        /// Collector base URL (https://...)
        #[arg(long)]
        server: String,
        /// API key (prefer the DIMMSCOPE_API_KEY environment variable)
        #[arg(long, env = "DIMMSCOPE_API_KEY", hide_env_values = true)]
        api_key: Option<String>,
        /// Organisation identifier
        #[arg(long)]
        org: Option<String>,
    },
}

/// Outcome of a command, mapped to the process exit code.
enum Outcome {
    Ok,
    TestsFailed,
    Interrupted,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&cli.log_level)),
        )
        .try_init();

    match dispatch(cli.command) {
        Ok(Outcome::Ok) => ExitCode::SUCCESS,
        Ok(Outcome::TestsFailed) => ExitCode::from(1),
        Ok(Outcome::Interrupted) => ExitCode::from(130),
        Err(e) => {
            eprintln!("error: {e}");
            match e {
                DimmScopeError::ConfigError(_) => ExitCode::from(2),
                DimmScopeError::AlgorithmError(_) => ExitCode::from(1),
                _ => ExitCode::from(3),
            }
        }
    }
}

fn dispatch(cmd: Commands) -> Result<Outcome, DimmScopeError> {
    match cmd {
        Commands::Run(args) => run_command(args),
        Commands::Info { json } => info_command(json).map(|_| Outcome::Ok),
        Commands::Patterns => {
            patterns_command();
            Ok(Outcome::Ok)
        }
        Commands::SelfTest { size, json } => self_test_command(&size, json),
        Commands::Report {
            file,
            format,
            output,
        } => report_command(&file, &format, output.as_deref()).map(|_| Outcome::Ok),
        Commands::Version => {
            println!("dimmscope {}", env!("CARGO_PKG_VERSION"));
            Ok(Outcome::Ok)
        }
        Commands::Config(ConfigCommands::Validate { path }) => {
            validate_config(&path).map(|_| Outcome::Ok)
        }
        Commands::Config(ConfigCommands::Gen { profile, output }) => {
            gen_config(&profile, output.as_deref()).map(|_| Outcome::Ok)
        }
        Commands::Plugins(PluginCommands::List) => {
            for p in PluginRegistry::with_builtins().plugins() {
                println!("{:<16} {} (v{})", p.name(), p.description(), p.version());
            }
            Ok(Outcome::Ok)
        }
        Commands::Plugins(PluginCommands::Check { file }) => {
            let p = dimmscope_plugins::load_pattern_file(&file)?;
            println!(
                "'{}' is a valid pattern file: {} (v{})",
                p.name(),
                p.description(),
                p.version()
            );
            Ok(Outcome::Ok)
        }
        Commands::Distributed(args) => distributed_command(args),
        Commands::Cloud(CloudCommands::Upload {
            report,
            server,
            api_key,
            org,
        }) => cloud_upload(&report, server, api_key, org).map(|_| Outcome::Ok),
    }
}

fn io_err(path: &Path, e: std::io::Error) -> DimmScopeError {
    DimmScopeError::IoError(format!("{}: {e}", path.display()))
}

fn write_output(path: &Path, content: &str) -> Result<(), DimmScopeError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
    }
    std::fs::write(path, content).map_err(|e| io_err(path, e))
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

/// Construct a pattern by id: core built-ins first, then plugin built-ins.
fn build_pattern(
    id: &str,
    seed: u64,
    bit_fade_secs: u64,
) -> Result<Box<dyn TestPattern>, DimmScopeError> {
    if canonical_pattern_id(id) == Some("bit-fade") {
        return Ok(Box::new(BitFade::new(bit_fade_secs * 1000)));
    }
    if let Some(p) = pattern_by_name(id, seed) {
        return Ok(p);
    }
    PluginRegistry::with_builtins()
        .take(id)
        .map(|p| p.into_pattern())
        .ok_or_else(|| {
            DimmScopeError::ConfigError(format!(
                "unknown pattern '{id}' (run `dimmscope patterns` for the list)"
            ))
        })
}

fn available_memory() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.available_memory()
}

struct Progress {
    quiet: bool,
}

impl Progress {
    fn line(&self, msg: impl AsRef<str>) {
        if !self.quiet {
            eprintln!("{}", msg.as_ref());
        }
    }
}

fn run_command(args: RunArgs) -> Result<Outcome, DimmScopeError> {
    let progress = Progress { quiet: args.quiet };

    // --- Merge config file and command line -------------------------------
    let file = match &args.config {
        Some(p) => FileConfig::load(p)?,
        None => FileConfig::default(),
    };
    let config_dir = args
        .config
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_default();

    let report_format = match args.report.to_ascii_lowercase().as_str() {
        "none" => None,
        other => Some(
            other
                .parse::<ReportFormat>()
                .map_err(DimmScopeError::ConfigError)?,
        ),
    };
    let size = match &args.size {
        Some(s) => parse_size(s)?,
        None => file.memory_size()?.unwrap_or(MemorySize::Bytes(1 << 30)),
    };
    let threads = match args.threads.unwrap_or(file.run.threads) {
        0 => dimmscope_core::default_threads(),
        n => n,
    };
    let pin = !args.no_pin && file.run.pin_threads.unwrap_or(true) && pinning_supported();
    let bit_fade_secs = args
        .bit_fade_secs
        .or(file.run.bit_fade_secs)
        .unwrap_or(DEFAULT_BIT_FADE_SECS);
    if bit_fade_secs > 3600 {
        return Err(DimmScopeError::ConfigError(
            "--bit-fade-secs must be at most 3600".into(),
        ));
    }
    let passes = args.passes.or(file.run.passes).unwrap_or(1);
    if passes == 0 {
        return Err(DimmScopeError::ConfigError(
            "--passes must be at least 1".into(),
        ));
    }
    let duration = match &args.duration {
        Some(d) => parse_duration(d)?,
        None => file.run.duration.seconds()?,
    };
    let duration = Some(duration).filter(|d| *d > 0);
    let stop_on_error = if args.continue_on_error {
        false
    } else if args.stop_on_error {
        true
    } else {
        file.run.stop_on_error.unwrap_or(true)
    };
    let cache_bypass = args.cache_bypass || file.run.cache_bypass.unwrap_or(false);
    let hugepages = !args.no_hugepages && file.memory.hugepages.unwrap_or(true);
    let lock = !args.no_lock && file.memory.lock.unwrap_or(true);
    let seed = args.seed.or(file.run.seed).unwrap_or(DEFAULT_RANDOM_SEED);

    // --- Pattern plan -----------------------------------------------------
    let mut ids: Vec<String> = if !args.pattern.is_empty() {
        args.pattern
            .iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect()
    } else {
        file.pattern_ids()
    };

    let mut adaptive_db = None;
    if args.adaptive {
        let db_path = args
            .db_path
            .clone()
            .unwrap_or_else(dimmscope_adaptive::default_db_path);
        let db = dimmscope_adaptive::AdaptiveDatabase::open(&db_path)?;
        let signature = dimmscope_adaptive::HardwareSignature::detect()?;
        let bandit = db.build_bandit(&signature)?;
        let candidates: Vec<String> = if ids.is_empty() {
            BUILTIN_PATTERNS.iter().map(|s| s.to_string()).collect()
        } else {
            ids.clone()
        };
        let chosen = bandit
            .select(&candidates)
            .unwrap_or_else(|| candidates[0].clone());
        progress.line(format!(
            "Adaptive: selected '{chosen}' from {} candidates ({} past runs on this hardware)",
            candidates.len(),
            bandit.stats().values().map(|s| s.pulls).sum::<u64>()
        ));
        ids = vec![chosen];
        adaptive_db = Some((db, signature, db_path));
    }
    if ids.is_empty() && args.plugins.is_empty() && file.custom_pattern_path(&config_dir).is_none()
    {
        ids.push("march-c-".to_string());
    }

    // Canonicalise ids, dedupe, keep order.
    let mut canonical: Vec<String> = Vec::new();
    for id in &ids {
        let c = canonical_pattern_id(id)
            .map(str::to_string)
            .unwrap_or_else(|| id.to_ascii_lowercase());
        if !canonical.contains(&c) {
            canonical.push(c);
        }
    }
    let mut patterns: Vec<Box<dyn TestPattern>> = canonical
        .iter()
        .map(|id| build_pattern(id, seed, bit_fade_secs))
        .collect::<Result<_, _>>()?;
    let mut plan_ids = canonical.clone();
    let custom_files = file
        .custom_pattern_path(&config_dir)
        .into_iter()
        .chain(args.plugins.iter().cloned());
    for path in custom_files {
        let plugin = dimmscope_plugins::load_pattern_file(&path)?;
        plan_ids.push(format!("plugin:{}", plugin.name()));
        patterns.push(plugin.into_pattern());
    }

    // --- Allocate ---------------------------------------------------------
    let available = available_memory();
    let size_bytes = size.resolve(available);
    if size_bytes < 8 {
        return Err(DimmScopeError::ConfigError(format!(
            "{size} resolves to {size_bytes} bytes, which is too small"
        )));
    }
    if available > 0 && size_bytes > available {
        progress.line(format!(
            "warning: testing {} but only {} is available; the system may swap",
            format_bytes(size_bytes),
            format_bytes(available)
        ));
    }
    let size_usize = usize::try_from(size_bytes)
        .map_err(|_| DimmScopeError::ConfigError("size exceeds the address space".into()))?;

    progress.line(format!(
        "DimmScope {} — testing {} with {} thread(s){}",
        env!("CARGO_PKG_VERSION"),
        format_bytes(size_bytes),
        threads,
        if pin {
            ", pinned and rotating across CPUs each pass"
        } else {
            ""
        }
    ));
    let names: Vec<&str> = patterns.iter().map(|p| p.name()).collect();
    progress.line(format!("  patterns: {}", names.join(", ")));
    progress.line(format!(
        "  passes: {passes}{}  stop on error: {stop_on_error}  cache bypass: {cache_bypass}  seed: {seed:#x}",
        duration.map(|d| format!(" (min {d}s)")).unwrap_or_default()
    ));

    let uses_bit_fade = canonical.iter().any(|id| id == "bit-fade");
    if uses_bit_fade {
        progress.line(format!(
            "  bit fade waits {bit_fade_secs}s twice per pass (change with --bit-fade-secs)"
        ));
    }

    let mut alloc = allocate_memory(size_usize, AllocOptions { lock, hugepages })?;
    let mut warnings: Vec<String> = alloc.warnings().to_vec();
    if !args.no_pin && !pinning_supported() {
        warnings.push("thread pinning is not supported on this OS".into());
    }
    for w in &warnings {
        progress.line(format!("  note: {w}"));
    }

    // Hardware error reports and temperatures during the run.
    let hw_monitor = HwErrorMonitor::start();
    let hw_initial = hw_monitor.poll();
    if !hw_initial.monitored {
        progress.line(format!(
            "  note: hardware error reports unavailable: {}",
            hw_initial.note
        ));
    }
    let mut probe = TemperatureProbe::new();
    if let Some(p) = &probe {
        progress.line(format!(
            "  recording {} temperature after every pattern",
            if p.measures_memory() { "memory" } else { "CPU" }
        ));
    }
    let mut temperatures: Vec<Option<f32>> = Vec::new();
    let mut hw_seen = 0usize;

    // --- Ctrl-C: finish the current pattern, then write the report --------
    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let flag = interrupted.clone();
        let quiet = args.quiet;
        let _ = ctrlc::set_handler(move || {
            if flag.swap(true, Ordering::SeqCst) {
                std::process::exit(130);
            }
            if !quiet {
                eprintln!("\nInterrupted: stopping after the current pattern (press Ctrl-C again to abort).");
            }
        });
    }

    // --- Run --------------------------------------------------------------
    let run = RunConfig {
        stop_on_error,
        threads,
        passes,
        cache_bypass,
        pin: pin.then_some(pin_current_thread as fn(usize) -> bool),
        logical_cpus: logical_cpus(),
        sleep: None,
    };
    let quiet = args.quiet;
    let stop_flag = interrupted.clone();
    let result = run_plan(
        alloc.as_u64_slice_mut(),
        &patterns,
        &run,
        duration.map(Duration::from_secs),
        &mut |event| {
            if !quiet {
                match event {
                    PlanEvent::PassStarted { pass } => eprintln!("Pass {}", pass + 1),
                    PlanEvent::PatternStarted {
                        index, total, name, ..
                    } => eprint!("  [{}/{}] {:<28} ", index + 1, total, name),
                    PlanEvent::PatternFinished { result, .. } => {
                        if result.passed {
                            eprint!("ok    {}", format_duration_ms(result.duration_ms));
                        } else {
                            eprint!(
                                "FAIL  {} error(s)  {}",
                                result.error_count,
                                format_duration_ms(result.duration_ms)
                            );
                        }
                    }
                }
            }
            if let PlanEvent::PatternFinished { .. } = event {
                let t = probe.as_mut().and_then(TemperatureProbe::sample);
                temperatures.push(t);
                if !quiet {
                    match t {
                        Some(t) => eprintln!("  {t:.0} °C"),
                        None => eprintln!(),
                    }
                }
                let hw = hw_monitor.poll();
                let total = hw.corrected + hw.uncorrected;
                if total > hw_seen {
                    hw_seen = total;
                    if !quiet {
                        eprintln!(
                            "  ! hardware reported {} corrected / {} uncorrected error(s) so far",
                            hw.corrected, hw.uncorrected
                        );
                    }
                }
            }
            !stop_flag.load(Ordering::SeqCst)
        },
    );
    let mut result = result;
    for (summary, t) in result.pattern_results.iter_mut().zip(&temperatures) {
        summary.temperature_c = *t;
    }
    let hardware_errors = hw_monitor.poll();
    let was_interrupted = interrupted.load(Ordering::SeqCst);
    if was_interrupted {
        warnings.push("run interrupted by user before completion".into());
    }

    // --- Adaptive history -------------------------------------------------
    if let Some((mut db, signature, db_path)) = adaptive_db {
        let config_hash =
            dimmscope_adaptive::compute_config_hash(&plan_ids.join(","), passes, threads);
        for (i, summary) in result.pattern_results.iter().enumerate() {
            let record = dimmscope_adaptive::RunRecord {
                id: None,
                timestamp: jiff::Timestamp::now(),
                hardware_signature: signature.clone(),
                pattern_name: plan_ids[i % plan_ids.len()].clone(),
                passed: summary.passed,
                total_errors: summary.error_count,
                duration_ms: summary.duration_ms,
                config_hash: config_hash.clone(),
            };
            if let Err(e) = db.store_run(&record) {
                warnings.push(format!("could not store adaptive history: {e}"));
                break;
            }
        }
        progress.line(format!("Adaptive history updated: {}", db_path.display()));
    }

    // --- Diagnosis and report --------------------------------------------
    let settings = RunSettings {
        patterns: names.iter().map(|s| s.to_string()).collect(),
        threads,
        passes,
        min_duration_secs: duration,
        stop_on_error,
        cache_bypass,
        seed,
        hugepages_requested: hugepages,
        hugepages_used: alloc.hugepages(),
        lock_requested: lock,
        locked: alloc.locked(),
        pinned: pin,
        bit_fade_secs: uses_bit_fade.then_some(bit_fade_secs),
    };
    drop(alloc);
    let report = Report::new(HostInfo::detect(), settings, warnings, result)
        .with_run_context(hardware_errors, was_interrupted);
    let verdict = report.analysis().verdict;
    if !args.quiet {
        let mut summary = String::new();
        let _ = dimmscope_report::write_diagnosis(&mut summary, &report);
        eprintln!();
        eprint!("{summary}");
        eprintln!();
    }
    if let Some(format) = report_format {
        let text = dimmscope_report::render(&report, format);
        match &args.output {
            Some(path) => {
                write_output(path, &text)?;
                progress.line(format!("Report written to {}", path.display()));
            }
            None => print!("{text}"),
        }
    }

    Ok(match verdict {
        Verdict::Fail | Verdict::Unstable => Outcome::TestsFailed,
        Verdict::Incomplete if was_interrupted => Outcome::Interrupted,
        _ => Outcome::Ok,
    })
}

// ---------------------------------------------------------------------------
// self-test / report
// ---------------------------------------------------------------------------

fn self_test_command(size: &str, json: bool) -> Result<Outcome, DimmScopeError> {
    let bytes = match parse_size(size)? {
        MemorySize::Bytes(b) => usize::try_from(b)
            .map_err(|_| DimmScopeError::ConfigError("size exceeds the address space".into()))?,
        MemorySize::PercentAvailable(_) => {
            return Err(DimmScopeError::ConfigError(
                "--size must be an absolute size such as 64M".into(),
            ))
        }
    };
    let mut report = dimmscope_core::selftest::run_simulated();
    let mut alloc = allocate_memory(
        bytes.max(32 * 1024),
        AllocOptions {
            lock: true,
            hugepages: false,
        },
    )?;
    report.checks.push(dimmscope_core::selftest::run_on_buffer(
        alloc.as_u64_slice_mut(),
    ));
    drop(alloc);
    let passed = report.passed();
    if json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|e| DimmScopeError::IoError(e.to_string()))?;
        println!("{text}");
    } else {
        println!("DimmScope {} self-test", env!("CARGO_PKG_VERSION"));
        println!();
        for c in &report.checks {
            println!(
                "  [{}] {}{}",
                if c.passed { " ok " } else { "FAIL" },
                c.name,
                if c.detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", c.detail)
                }
            );
        }
        println!();
        println!(
            "{}",
            if passed {
                "Self-test passed: injected faults are detected and diagnosed correctly."
            } else {
                "Self-test FAILED: see the checks above."
            }
        );
    }
    Ok(if passed {
        Outcome::Ok
    } else {
        Outcome::TestsFailed
    })
}

fn report_command(file: &Path, format: &str, output: Option<&Path>) -> Result<(), DimmScopeError> {
    let format: ReportFormat = format.parse().map_err(DimmScopeError::ConfigError)?;
    let json = std::fs::read_to_string(file).map_err(|e| io_err(file, e))?;
    let report = Report::from_json(&json)
        .map_err(|e| DimmScopeError::ConfigError(format!("{}: {e}", file.display())))?;
    let text = dimmscope_report::render(&report, format);
    match output {
        Some(path) => {
            write_output(path, &text)?;
            eprintln!("Report written to {}", path.display());
        }
        None => print!("{text}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// info / patterns / config
// ---------------------------------------------------------------------------

fn info_command(json: bool) -> Result<(), DimmScopeError> {
    let host = HostInfo::detect();
    if json {
        let text = serde_json::to_string_pretty(&host)
            .map_err(|e| DimmScopeError::IoError(e.to_string()))?;
        println!("{text}");
        return Ok(());
    }
    println!(
        "DimmScope {} — system information",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("OS:      {}", host.os);
    println!(
        "CPU:     {} ({} cores / {} threads)",
        host.cpu, host.physical_cpus, host.logical_cpus
    );
    println!(
        "Memory:  {} installed, {} available",
        format_bytes(host.total_memory_bytes),
        format_bytes(available_memory())
    );
    println!();
    println!("Modules (SMBIOS):");
    if host.dimms.is_empty() {
        println!("  (not available — on Linux this needs root)");
    }
    for d in &host.dimms {
        println!("  {d}");
    }
    println!();
    println!(
        "Threads: {} logical CPU(s); pinning {}",
        logical_cpus(),
        if pinning_supported() {
            "supported"
        } else {
            "not supported on this OS"
        }
    );
    let hw = HwErrorMonitor::start().poll();
    println!(
        "Hardware error reports: {}",
        if hw.monitored {
            hw.source.clone()
        } else {
            format!("unavailable ({})", hw.note)
        }
    );
    println!();
    println!("Timings:");
    println!("{}", dimmscope_platform::read_timings());
    println!();
    println!("Sensors:");
    if host.sensors.is_empty() {
        println!("  (none exposed by the OS)");
    }
    for s in &host.sensors {
        println!("  {s}");
    }
    Ok(())
}

fn patterns_command() {
    println!("Built-in patterns:");
    for id in BUILTIN_PATTERNS {
        if let Some(p) = pattern_by_name(id, DEFAULT_RANDOM_SEED) {
            println!("  {:<26} {}", id, p.description());
        }
    }
    println!();
    println!("Plugin patterns:");
    for p in PluginRegistry::with_builtins().plugins() {
        println!("  {:<26} {}", p.name(), p.description());
    }
    println!();
    println!(
        "User-defined patterns: dimmscope run --plugin <file.toml>  (see `dimmscope plugins check`)"
    );
}

fn validate_config(path: &Path) -> Result<(), DimmScopeError> {
    let cfg = FileConfig::load(path)?;
    let dir = path.parent().unwrap_or(Path::new(""));
    if let Some(custom) = cfg.custom_pattern_path(dir) {
        dimmscope_plugins::load_pattern_file(&custom)?;
    }
    for id in cfg.pattern_ids() {
        build_pattern(&id, DEFAULT_RANDOM_SEED, DEFAULT_BIT_FADE_SECS)?;
    }
    println!("Configuration '{}' is valid.", path.display());
    Ok(())
}

const PROFILES: &[(&str, &str)] = &[
    ("default", include_str!("../../../configs/default.toml")),
    ("quick", include_str!("../../../configs/quick.toml")),
    ("karhu", include_str!("../../../configs/karhu.toml")),
    ("overclock", include_str!("../../../configs/overclock.toml")),
    (
        "anta777-extreme",
        include_str!("../../../configs/anta777-extreme.toml"),
    ),
];

fn gen_config(profile: &str, output: Option<&Path>) -> Result<(), DimmScopeError> {
    let text = PROFILES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(profile))
        .map(|(_, t)| *t)
        .ok_or_else(|| {
            let names: Vec<&str> = PROFILES.iter().map(|(n, _)| *n).collect();
            DimmScopeError::ConfigError(format!(
                "unknown profile '{profile}' (available: {})",
                names.join(", ")
            ))
        })?;
    match output {
        Some(path) => {
            write_output(path, text)?;
            println!("Config written to {}", path.display());
        }
        None => print!("{text}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// distributed / cloud
// ---------------------------------------------------------------------------

fn distributed_command(args: DistributedArgs) -> Result<Outcome, DimmScopeError> {
    let bytes = match parse_size(&args.size_per_worker)? {
        MemorySize::Bytes(b) => usize::try_from(b)
            .map_err(|_| DimmScopeError::ConfigError("size exceeds the address space".into()))?,
        MemorySize::PercentAvailable(_) => {
            return Err(DimmScopeError::ConfigError(
                "--size-per-worker must be an absolute size such as 256M".into(),
            ))
        }
    };
    for p in &args.pattern {
        if canonical_pattern_id(p).is_none() {
            return Err(DimmScopeError::ConfigError(format!(
                "unknown pattern '{p}' (distributed runs support built-in patterns)"
            )));
        }
    }
    let config = dimmscope_distributed::CoordinatorConfig {
        num_workers: args.workers,
        worker: dimmscope_distributed::WorkerConfig {
            node_id: String::new(),
            bytes,
            patterns: args.pattern.clone(),
            passes: args.passes,
            stop_on_error: !args.continue_on_error,
            cache_bypass: args.cache_bypass,
            seed: args.seed.unwrap_or(DEFAULT_RANDOM_SEED),
            lock: false,
        },
    };
    eprintln!(
        "DimmScope multi-worker run: {} worker(s) x {}, patterns: {}",
        args.workers,
        format_bytes(bytes as u64),
        args.pattern.join(", ")
    );
    let result = dimmscope_distributed::Coordinator::new(config)
        .run()
        .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;

    for n in &result.node_results {
        let status = match (&n.failure, n.passed) {
            (Some(f), _) => format!("ERROR  {f}"),
            (None, true) => "ok".to_string(),
            (None, false) => format!("FAIL   {} error(s)", n.errors),
        };
        eprintln!(
            "  {:<10} {:>10}  {:>10}  {status}",
            n.node_id,
            format_bytes(n.bytes_tested as u64),
            format_duration_ms(n.duration_ms)
        );
    }
    eprintln!(
        "Result: {}  ({} passed, {} failed, {} error(s), {})",
        if result.all_passed {
            "PASSED"
        } else {
            "FAILED"
        },
        result.nodes_passed,
        result.nodes_failed,
        result.total_errors,
        format_duration_ms(result.duration_ms)
    );
    if let Some(path) = &args.output {
        let json = serde_json::to_string_pretty(&result)
            .map_err(|e| DimmScopeError::IoError(e.to_string()))?;
        write_output(path, &json)?;
        eprintln!("Result written to {}", path.display());
    }
    let worker_failed = result.node_results.iter().any(|n| n.failure.is_some());
    if worker_failed && result.total_errors == 0 {
        return Err(DimmScopeError::AllocFailed(
            "one or more workers could not run".into(),
        ));
    }
    Ok(if result.all_passed {
        Outcome::Ok
    } else {
        Outcome::TestsFailed
    })
}

fn cloud_upload(
    report: &Path,
    server: String,
    api_key: Option<String>,
    org: Option<String>,
) -> Result<(), DimmScopeError> {
    let json = std::fs::read_to_string(report).map_err(|e| io_err(report, e))?;
    let client = dimmscope_cloud::CloudClient::new(dimmscope_cloud::CloudClientConfig {
        api_key,
        organization_id: org,
        ..dimmscope_cloud::CloudClientConfig::new(server)
    })
    .map_err(|e| DimmScopeError::ConfigError(e.to_string()))?;
    let r = client.upload_report_json(&json).map_err(|e| match e {
        dimmscope_cloud::CloudError::Config(m) | dimmscope_cloud::CloudError::Serialization(m) => {
            DimmScopeError::ConfigError(m)
        }
        other => DimmScopeError::IoError(other.to_string()),
    })?;
    println!(
        "Uploaded {} to {} (HTTP {}{})",
        report.display(),
        client.base_url(),
        r.status,
        if r.upload_id.is_empty() {
            String::new()
        } else {
            format!(", id {}", r.upload_id)
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use dimmscope_cli::config::PLUGIN_BUILTIN_PATTERNS;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn every_listed_plugin_builtin_resolves() {
        for id in PLUGIN_BUILTIN_PATTERNS {
            assert!(build_pattern(id, 1, 0).is_ok(), "{id}");
        }
        for id in BUILTIN_PATTERNS {
            assert!(build_pattern(id, 1, 0).is_ok(), "{id}");
        }
        assert!(build_pattern("nope", 1, 0).is_err());
    }
}
