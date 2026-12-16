//! DimmScope GUI: an egui front end over the same library the CLI uses.
//!
//! Tests run on a background thread; the UI polls shared state for progress
//! and can cancel the run (it stops after the current pattern finishes).
//! When a run ends, the diagnosis, a per-bit error chart and the hardware
//! error reports are shown. The self-test button proves fault detection
//! works on this machine.

#![warn(missing_docs)]

use dimmscope_core::selftest::{self, SelfTestReport};
use dimmscope_core::{
    canonical_pattern_id, pattern_by_name, run_plan, BitFade, Confidence, PlanEvent, RunConfig,
    TestPattern, TestRunResult, Verdict, BUILTIN_PATTERNS, DEFAULT_BIT_FADE_SECS,
    DEFAULT_RANDOM_SEED,
};
use dimmscope_platform::{
    allocate_memory, logical_cpus, pin_current_thread, pinning_supported, AllocOptions,
    HwErrorMonitor, TemperatureProbe,
};
use dimmscope_report::{
    format_bytes, format_duration_ms, HostInfo, Report, ReportFormat, RunSettings,
};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Pseudo pattern id meaning "run every built-in pattern".
pub const ALL_PATTERNS: &str = "all";
/// Pseudo pattern id for the overclocking stability preset.
pub const OVERCLOCK_PRESET: &str = "overclock";

/// Patterns in the overclocking preset: the ones that catch marginal
/// timings and voltages fastest, then address and disturbance checks.
pub const OVERCLOCK_PATTERNS: &[&str] = &[
    "moving-inversions-random",
    "random",
    "modulo-20",
    "block-move",
    "march-c-",
    "aoa",
    "row-stress",
];

/// User-editable test settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiSettings {
    /// Pattern id, [`ALL_PATTERNS`] or [`OVERCLOCK_PRESET`].
    pub pattern: String,
    /// MiB to test.
    pub size_mib: u64,
    /// Worker threads.
    pub threads: usize,
    /// Minimum passes.
    pub passes: usize,
    /// Minimum duration in minutes (0 = none).
    pub duration_min: u64,
    /// Stop at the first error.
    pub stop_on_error: bool,
    /// Lock the buffer in RAM.
    pub lock: bool,
    /// Pin worker threads to CPUs, rotating every pass.
    pub pin: bool,
    /// Idle seconds per bit-fade phase.
    pub bit_fade_secs: u64,
    /// Let the adaptive bandit choose the pattern.
    pub adaptive: bool,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            pattern: OVERCLOCK_PRESET.into(),
            size_mib: 1024,
            threads: dimmscope_core::default_threads(),
            passes: 1,
            duration_min: 0,
            stop_on_error: true,
            lock: true,
            pin: pinning_supported(),
            bit_fade_secs: DEFAULT_BIT_FADE_SECS,
            adaptive: false,
        }
    }
}

/// State shared between the UI and the worker thread.
#[derive(Debug, Default)]
pub struct RunState {
    /// A run (or self-test) is in progress.
    pub running: bool,
    /// Status line.
    pub status: String,
    /// 0.0 ..= 1.0 (approximate).
    pub progress: f32,
    /// Finished result, if any.
    pub result: Option<TestRunResult>,
    /// Report for the finished run.
    pub report: Option<Report>,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
    /// Fatal error that prevented the run.
    pub error: Option<String>,
    /// Hardware errors reported so far in the current run.
    pub hardware_errors: usize,
    /// Most recent temperature sample.
    pub temperature_c: Option<f32>,
    /// Result of the last self-test.
    pub self_test: Option<SelfTestReport>,
}

fn lock(state: &Mutex<RunState>) -> MutexGuard<'_, RunState> {
    // A panic on the worker thread must not take the UI down with it.
    state.lock().unwrap_or_else(|p| p.into_inner())
}

/// Resolve the settings into the pattern list to run.
pub fn build_patterns(settings: &GuiSettings) -> Vec<Box<dyn TestPattern>> {
    let ids: Vec<&str> = match settings.pattern.as_str() {
        ALL_PATTERNS => BUILTIN_PATTERNS.to_vec(),
        OVERCLOCK_PRESET => OVERCLOCK_PATTERNS.to_vec(),
        one => vec![one],
    };
    ids.into_iter()
        .filter_map(|id| {
            if canonical_pattern_id(id) == Some("bit-fade") {
                Some(Box::new(BitFade::new(settings.bit_fade_secs * 1000)) as Box<dyn TestPattern>)
            } else {
                pattern_by_name(id, DEFAULT_RANDOM_SEED)
            }
        })
        .collect()
}

/// Run a test synchronously, updating `state` as it goes. Used by the
/// background thread and by tests.
pub fn execute(settings: GuiSettings, state: Arc<Mutex<RunState>>, cancel: Arc<AtomicBool>) {
    let mut settings = settings;
    if settings.adaptive {
        let pick = (|| -> Result<String, dimmscope_core::DimmScopeError> {
            let db =
                dimmscope_adaptive::AdaptiveDatabase::open(dimmscope_adaptive::default_db_path())?;
            let sig = dimmscope_adaptive::HardwareSignature::detect()?;
            let candidates: Vec<String> = BUILTIN_PATTERNS.iter().map(|s| s.to_string()).collect();
            Ok(db
                .build_bandit(&sig)?
                .select(&candidates)
                .unwrap_or_else(|| candidates[0].clone()))
        })();
        match pick {
            Ok(id) => settings.pattern = id,
            Err(e) => lock(&state)
                .warnings
                .push(format!("adaptive selection failed: {e}")),
        }
    }

    let patterns = build_patterns(&settings);
    let bytes = settings.size_mib.max(1) as usize * 1024 * 1024;
    {
        let mut s = lock(&state);
        s.status = format!("Allocating {}…", format_bytes(bytes as u64));
    }
    let mut alloc = match allocate_memory(
        bytes,
        AllocOptions {
            lock: settings.lock,
            hugepages: false,
        },
    ) {
        Ok(a) => a,
        Err(e) => {
            let mut s = lock(&state);
            s.error = Some(e.to_string());
            s.status = "Allocation failed".into();
            s.running = false;
            return;
        }
    };
    lock(&state)
        .warnings
        .extend(alloc.warnings().iter().cloned());

    let pin = settings.pin && pinning_supported();
    let run = RunConfig {
        stop_on_error: settings.stop_on_error,
        threads: settings.threads.max(1),
        passes: settings.passes.max(1),
        cache_bypass: false,
        pin: pin.then_some(pin_current_thread as fn(usize) -> bool),
        logical_cpus: logical_cpus(),
        sleep: None,
    };
    let min_duration =
        (settings.duration_min > 0).then(|| Duration::from_secs(settings.duration_min * 60));
    let hw_monitor = HwErrorMonitor::start();
    let mut probe = TemperatureProbe::new();
    let mut temperatures: Vec<Option<f32>> = Vec::new();
    let started = std::time::Instant::now();
    let total_steps = (run.passes * patterns.len()).max(1) as f32;
    let progress_state = state.clone();
    let progress_cancel = cancel.clone();
    let result = run_plan(
        alloc.as_u64_slice_mut(),
        &patterns,
        &run,
        min_duration,
        &mut |event| {
            let finished = matches!(event, PlanEvent::PatternFinished { .. });
            let (temp, hw) = if finished {
                let t = probe.as_mut().and_then(TemperatureProbe::sample);
                temperatures.push(t);
                let hw = hw_monitor.poll();
                (t, Some(hw.corrected + hw.uncorrected))
            } else {
                (None, None)
            };
            let mut s = lock(&progress_state);
            if temp.is_some() {
                s.temperature_c = temp;
            }
            if let Some(hw) = hw {
                s.hardware_errors = hw;
            }
            match event {
                PlanEvent::PassStarted { .. } => {}
                PlanEvent::PatternStarted {
                    pass,
                    index,
                    total,
                    name,
                } => {
                    s.status = format!("Pass {} — {name} ({}/{total})", pass + 1, index + 1);
                    let by_steps = (pass * total + index) as f32 / total_steps;
                    let by_time = min_duration
                        .map_or(0.0, |d| started.elapsed().as_secs_f32() / d.as_secs_f32());
                    s.progress = by_steps.max(by_time).min(0.99);
                }
                PlanEvent::PatternFinished { result, .. } if !result.passed => {
                    s.status = format!("{} error(s) found", result.error_count);
                }
                PlanEvent::PatternFinished { .. } => {}
            }
            !progress_cancel.load(Ordering::SeqCst)
        },
    );
    let mut result = result;
    for (p, t) in result.pattern_results.iter_mut().zip(&temperatures) {
        p.temperature_c = *t;
    }

    let cancelled = cancel.load(Ordering::SeqCst);
    let mut warnings = lock(&state).warnings.clone();
    if cancelled {
        warnings.push("run stopped by user before completion".into());
    }
    let uses_bit_fade = patterns.iter().any(|p| p.name() == "Bit fade");
    let report = Report::new(
        HostInfo::detect(),
        RunSettings {
            patterns: patterns.iter().map(|p| p.name().to_string()).collect(),
            threads: run.threads,
            passes: run.passes,
            min_duration_secs: min_duration.map(|d| d.as_secs()),
            stop_on_error: run.stop_on_error,
            cache_bypass: false,
            seed: DEFAULT_RANDOM_SEED,
            hugepages_requested: false,
            hugepages_used: alloc.hugepages(),
            lock_requested: settings.lock,
            locked: alloc.locked(),
            pinned: pin,
            bit_fade_secs: uses_bit_fade.then_some(settings.bit_fade_secs),
        },
        warnings.clone(),
        result.clone(),
    )
    .with_run_context(hw_monitor.poll(), cancelled);
    drop(alloc);

    if settings.adaptive {
        if let (Ok(mut db), Ok(sig)) = (
            dimmscope_adaptive::AdaptiveDatabase::open(dimmscope_adaptive::default_db_path()),
            dimmscope_adaptive::HardwareSignature::detect(),
        ) {
            for p in &result.pattern_results {
                let _ = db.store_run(&dimmscope_adaptive::RunRecord {
                    id: None,
                    timestamp: chrono::Utc::now(),
                    hardware_signature: sig.clone(),
                    pattern_name: settings.pattern.clone(),
                    passed: p.passed,
                    total_errors: p.error_count,
                    duration_ms: p.duration_ms,
                    config_hash: dimmscope_adaptive::compute_config_hash(
                        &settings.pattern,
                        run.passes,
                        run.threads,
                    ),
                });
            }
        }
    }

    let analysis = report.analysis();
    let mut s = lock(&state);
    s.status = format!(
        "{} — {} ({})",
        analysis.verdict,
        analysis.headline,
        format_duration_ms(result.total_duration_ms)
    );
    s.progress = 1.0;
    s.warnings = warnings;
    s.result = Some(result);
    s.report = Some(report);
    s.running = false;
}

/// Run the self-test (simulated faults plus injection into 16 MiB of real
/// memory) and store the outcome in `state`.
pub fn execute_self_test(state: Arc<Mutex<RunState>>) {
    lock(&state).status = "Self-test: injecting faults…".into();
    let mut report = selftest::run_simulated();
    match allocate_memory(
        16 << 20,
        AllocOptions {
            lock: true,
            hugepages: false,
        },
    ) {
        Ok(mut a) => report
            .checks
            .push(selftest::run_on_buffer(a.as_u64_slice_mut())),
        Err(e) => lock(&state).error = Some(format!("self-test allocation failed: {e}")),
    }
    let mut s = lock(&state);
    s.status = if report.passed() {
        "Self-test passed: injected faults are detected and diagnosed correctly.".into()
    } else {
        "Self-test FAILED — see the checks below.".into()
    };
    s.self_test = Some(report);
    s.progress = 1.0;
    s.running = false;
}

/// The egui application.
pub struct DimmScopeApp {
    settings: GuiSettings,
    state: Arc<Mutex<RunState>>,
    cancel: Arc<AtomicBool>,
    export_message: Option<String>,
}

impl DimmScopeApp {
    /// Create the app.
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        Self {
            settings: GuiSettings::default(),
            state: Arc::new(Mutex::new(RunState {
                status: "Idle".into(),
                ..RunState::default()
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            export_message: None,
        }
    }

    fn spawn(&mut self, job: impl FnOnce(Arc<Mutex<RunState>>) + Send + 'static) {
        {
            let mut s = lock(&self.state);
            if s.running {
                return;
            }
            *s = RunState {
                running: true,
                status: "Starting…".into(),
                ..RunState::default()
            };
        }
        self.export_message = None;
        self.cancel.store(false, Ordering::SeqCst);
        let state = self.state.clone();
        let spawned = std::thread::Builder::new()
            .name("dimmscope-gui-run".into())
            .spawn(move || job(state));
        if let Err(e) = spawned {
            let mut s = lock(&self.state);
            s.running = false;
            s.error = Some(format!("could not start test thread: {e}"));
        }
    }

    fn start(&mut self) {
        let (settings, cancel) = (self.settings.clone(), self.cancel.clone());
        self.spawn(move |state| execute(settings, state, cancel));
    }

    fn export(&mut self, format: ReportFormat, ext: &str) {
        let report = lock(&self.state).report.clone();
        let Some(report) = report else { return };
        let name = format!(
            "dimmscope-report-{}.{ext}",
            report.timestamp.format("%Y%m%d-%H%M%S")
        );
        let path = std::env::current_dir().unwrap_or_default().join(name);
        self.export_message = Some(
            match std::fs::write(&path, dimmscope_report::render(&report, format)) {
                Ok(()) => format!("Saved {}", path.display()),
                Err(e) => format!("Could not save {}: {e}", path.display()),
            },
        );
    }
}

fn pattern_label(id: &str) -> String {
    match id {
        ALL_PATTERNS => "all (every built-in pattern)".into(),
        OVERCLOCK_PRESET => "overclock (stability preset)".into(),
        other => other.into(),
    }
}

/// Draw the 64 bars of the per-bit error histogram.
fn bit_chart(ui: &mut egui::Ui, bits: &[u64]) {
    let max = bits.iter().copied().max().unwrap_or(0).max(1) as f32;
    let width = ui.available_width().min(640.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 80.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let bar_w = rect.width() / 64.0;
    let bad = ui.visuals().error_fg_color;
    let faint = ui.visuals().widgets.noninteractive.bg_stroke.color;
    for (bit, &count) in bits.iter().enumerate() {
        let h = if count == 0 {
            1.0
        } else {
            (count as f32 / max * (rect.height() - 12.0)).max(2.0)
        };
        let x = rect.left() + bit as f32 * bar_w;
        let bar = egui::Rect::from_min_max(
            egui::pos2(x + 0.5, rect.bottom() - 12.0 - h),
            egui::pos2(x + bar_w - 0.5, rect.bottom() - 12.0),
        );
        painter.rect_filled(bar, 0.0, if count == 0 { faint } else { bad });
        if bit % 8 == 0 {
            painter.text(
                egui::pos2(x, rect.bottom()),
                egui::Align2::LEFT_BOTTOM,
                bit.to_string(),
                egui::FontId::proportional(10.0),
                ui.visuals().weak_text_color(),
            );
        }
    }
    if let Some(pos) = response.hover_pos() {
        let bit = (((pos.x - rect.left()) / bar_w) as usize).min(63);
        response.on_hover_text(format!("bit {bit}: {} error(s)", bits[bit]));
    }
}

impl eframe::App for DimmScopeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let running = lock(&self.state).running;
        if running {
            ctx.request_repaint_after(Duration::from_millis(200));
        }

        egui::TopBottomPanel::top("settings").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.heading("DimmScope");
            ui.add_enabled_ui(!running, |ui| {
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Patterns");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_source("pattern")
                                .selected_text(pattern_label(&self.settings.pattern))
                                .show_ui(ui, |ui| {
                                    for id in [OVERCLOCK_PRESET, ALL_PATTERNS]
                                        .into_iter()
                                        .chain(BUILTIN_PATTERNS.iter().copied())
                                    {
                                        ui.selectable_value(
                                            &mut self.settings.pattern,
                                            id.to_string(),
                                            pattern_label(id),
                                        );
                                    }
                                });
                            ui.checkbox(
                                &mut self.settings.adaptive,
                                "Adaptive (choose from history)",
                            );
                        });
                        ui.end_row();

                        ui.label("Memory (MiB)");
                        ui.add(
                            egui::DragValue::new(&mut self.settings.size_mib)
                                .clamp_range(1..=1_048_576)
                                .speed(16),
                        );
                        ui.end_row();

                        ui.label("Threads");
                        ui.add(
                            egui::DragValue::new(&mut self.settings.threads).clamp_range(1..=1024),
                        );
                        ui.end_row();

                        ui.label("Run for at least");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::DragValue::new(&mut self.settings.passes)
                                    .clamp_range(1..=1000)
                                    .suffix(" pass(es)"),
                            );
                            ui.label("and");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.duration_min)
                                    .clamp_range(0..=43_200)
                                    .suffix(" min"),
                            );
                        });
                        ui.end_row();

                        ui.label("Options");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.settings.stop_on_error, "Stop on first error");
                            ui.checkbox(&mut self.settings.lock, "Lock memory");
                            ui.add_enabled(
                                pinning_supported(),
                                egui::Checkbox::new(&mut self.settings.pin, "Pin threads to CPUs"),
                            );
                            ui.label("Bit fade wait");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.bit_fade_secs)
                                    .clamp_range(0..=3600)
                                    .suffix(" s"),
                            );
                        });
                        ui.end_row();
                    });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if running {
                    if ui.button("Stop").clicked() {
                        self.cancel.store(true, Ordering::SeqCst);
                        lock(&self.state).status = "Stopping after the current pattern…".into();
                    }
                } else {
                    if ui.button("Run test").clicked() {
                        self.start();
                    }
                    if ui
                        .button("Self-test")
                        .on_hover_text("Inject known faults and check that they are detected")
                        .clicked()
                    {
                        self.spawn(execute_self_test);
                    }
                }
                let has_report = lock(&self.state).report.is_some();
                ui.add_enabled_ui(has_report && !running, |ui| {
                    if ui.button("Export HTML").clicked() {
                        self.export(ReportFormat::Html, "html");
                    }
                    if ui.button("Export JSON").clicked() {
                        self.export(ReportFormat::Json, "json");
                    }
                });
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let s = lock(&self.state);
            ui.label(egui::RichText::new(&s.status).strong());
            ui.add(egui::ProgressBar::new(s.progress).show_percentage());
            if running {
                let mut live = Vec::new();
                if let Some(t) = s.temperature_c {
                    live.push(format!("{t:.0} °C"));
                }
                if s.hardware_errors > 0 {
                    live.push(format!("{} hardware error report(s)", s.hardware_errors));
                }
                if !live.is_empty() {
                    ui.label(live.join(" · "));
                }
            }
            if let Some(e) = &s.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            for w in &s.warnings {
                ui.colored_label(ui.visuals().warn_fg_color, format!("Note: {w}"));
            }
            if let Some(m) = &self.export_message {
                ui.label(m);
            }

            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some(st) = &s.self_test {
                        ui.separator();
                        for c in &st.checks {
                            let color = if c.passed {
                                ui.visuals().text_color()
                            } else {
                                ui.visuals().error_fg_color
                            };
                            ui.colored_label(
                                color,
                                format!(
                                    "[{}] {}{}",
                                    if c.passed { "ok" } else { "FAIL" },
                                    c.name,
                                    if c.detail.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" — {}", c.detail)
                                    }
                                ),
                            );
                        }
                    }

                    let (Some(r), Some(report)) = (&s.result, &s.report) else {
                        return;
                    };
                    let a = report.analysis();
                    ui.separator();
                    let color = match a.verdict {
                        Verdict::Pass => egui::Color32::from_rgb(34, 160, 80),
                        Verdict::Fail => ui.visuals().error_fg_color,
                        _ => ui.visuals().warn_fg_color,
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(a.verdict.to_string())
                                .strong()
                                .size(20.0)
                                .color(color),
                        );
                        ui.label(&a.headline);
                    });
                    ui.label(format!(
                        "{} tested · {} pass(es) · {} pattern run(s) · {} error(s) · hardware reports: {}",
                        format_bytes(r.memory_size_bytes as u64),
                        r.passes_completed,
                        r.patterns_run,
                        r.total_errors,
                        if report.hardware_errors.monitored {
                            (report.hardware_errors.corrected + report.hardware_errors.uncorrected)
                                .to_string()
                        } else {
                            "not available".into()
                        }
                    ));

                    for f in &a.findings {
                        let tag = match f.confidence {
                            Confidence::High => "likely",
                            Confidence::Medium => "possible",
                            Confidence::Info => "note",
                        };
                        egui::CollapsingHeader::new(format!("[{tag}] {}", f.title))
                            .default_open(f.confidence >= Confidence::Medium)
                            .show(ui, |ui| {
                                ui.label(&f.detail);
                                for sug in &f.suggestions {
                                    ui.label(format!("→ {sug}"));
                                }
                            });
                    }

                    if a.errors_analyzed > 0 {
                        ui.separator();
                        ui.strong("Errors per bit");
                        bit_chart(ui, &a.bit_errors);
                        ui.label(format!(
                            "{} distinct addresses · {} failed more than once · flips 0→1: {} · 1→0: {}",
                            a.unique_addresses, a.repeated_addresses, a.flips_to_one, a.flips_to_zero
                        ));
                        ui.separator();
                        ui.label(format!(
                            "Errors (showing up to {} recorded per pattern):",
                            dimmscope_core::MAX_RECORDED_ERRORS
                        ));
                        egui::Grid::new("errors").striped(true).show(ui, |ui| {
                            for h in [
                                "Pattern",
                                "Byte offset",
                                "Expected",
                                "Actual",
                                "Classification",
                            ] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for (p, e) in r.recorded_errors().take(2000) {
                                ui.label(&p.pattern);
                                ui.monospace(format!("{:#x}", e.address * 8));
                                ui.monospace(format!("{:#018x}", e.expected));
                                ui.monospace(format!("{:#018x}", e.actual));
                                ui.label(e.classification.to_string());
                                ui.end_row();
                            }
                        });
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execute_runs_to_completion() {
        let state = Arc::new(Mutex::new(RunState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        execute(
            GuiSettings {
                pattern: ALL_PATTERNS.into(),
                size_mib: 1,
                threads: 2,
                lock: false,
                bit_fade_secs: 0,
                ..GuiSettings::default()
            },
            state.clone(),
            cancel,
        );
        let s = lock(&state);
        assert!(!s.running);
        let r = s.result.as_ref().unwrap();
        assert!(r.overall_passed);
        assert_eq!(r.patterns_run, BUILTIN_PATTERNS.len());
        assert!(s.report.is_some());
        assert!(s.status.starts_with("PASS"), "{}", s.status);
    }

    #[test]
    fn cancel_stops_early() {
        let state = Arc::new(Mutex::new(RunState::default()));
        let cancel = Arc::new(AtomicBool::new(true));
        execute(
            GuiSettings {
                pattern: ALL_PATTERNS.into(),
                size_mib: 1,
                lock: false,
                ..GuiSettings::default()
            },
            state.clone(),
            cancel,
        );
        let s = lock(&state);
        assert_eq!(s.result.as_ref().unwrap().patterns_run, 0);
        assert!(s.status.starts_with("INCOMPLETE"), "{}", s.status);
    }

    #[test]
    fn self_test_passes() {
        let state = Arc::new(Mutex::new(RunState::default()));
        execute_self_test(state.clone());
        let s = lock(&state);
        assert!(s.self_test.as_ref().unwrap().passed(), "{}", s.status);
    }

    #[test]
    fn every_pattern_choice_resolves() {
        for id in BUILTIN_PATTERNS {
            let s = GuiSettings {
                pattern: id.to_string(),
                ..GuiSettings::default()
            };
            assert_eq!(build_patterns(&s).len(), 1, "{id}");
        }
        let preset = build_patterns(&GuiSettings::default());
        assert_eq!(preset.len(), OVERCLOCK_PATTERNS.len());
    }
}
