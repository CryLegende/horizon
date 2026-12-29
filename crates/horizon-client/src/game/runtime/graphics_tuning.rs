//! Supervises graphics benchmark workers, which run the player's settings on copies in a scratch
//! game folder, and turns what they measured into the changes the player can switch on.
use horizon_bench::Gpu;
use horizon_bench::suggest::{
    API_KEY, API_NOISE, CANDIDATES, Change, Identity, Limit, Plan, RESULTS_VERSION, Results,
    Suggestion, gain,
};
use horizon_client::benchmark::{
    PLAN_FILE, PROGRESS_FILE, RESULTS_DIR, RESULTS_FILE, STOPPED_EXIT, SUGGEST_SCENARIO, WORLD,
    WORLD_GENERATION_FILE, WORLD_SCENARIO, WorldGeneration,
};
use horizon_client::graphics::GraphicsApi;
use horizon_client::graphics_ui::{
    BenchmarkLimit, BenchmarkSuggestion, BenchmarkSummary, BenchmarkView,
};
use horizon_client::settings::Settings;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "graphics_tuning/world.rs"]
mod world;

const STATE_DIR: &str = "graphics-benchmark";
/// A world generation that takes longer than this is abandoned.
const GENERATION_LIMIT: Duration = Duration::from_secs(20 * 60);
/// The run with every change in it, and one measuring only another graphics API.
const RUN_LIMIT: Duration = Duration::from_secs(20 * 60);
const API_LIMIT: Duration = Duration::from_secs(5 * 60);
const WORKER_ENV: &str = "HORIZON_GRAPHICS_BENCHMARK_WORKER";
/// The player stopped the run, from this window or a worker's.
static STOP: AtomicBool = AtomicBool::new(false);

fn stopped() -> io::Error {
    io::Error::other("stopped")
}

/// What a run is made from: the player's setup as it was when they started it.
struct Run {
    dir: PathBuf,
    /// Read at the start, for every worker, the world's too.
    files: Files,
    resources: PathBuf,
    identity: Identity,
    render_distance: u32,
    /// The window's logical size, for a windowed worker the same size.
    window: [u32; 2],
    changes: Vec<Change>,
    /// The API setting and the other APIs to measure.
    api: String,
    other_apis: Vec<&'static str>,
}

/// A setting's value as `options-set` takes it.
fn value_of(settings: &Settings, key: &str) -> Option<String> {
    if horizon_client::options_file::keys().contains(&key) {
        let value = settings.to_file().describe(key)?["value"].take();
        return Some(match value {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        });
    }
    settings.horizon.serialize().lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name == key).then(|| value.to_owned())
    })
}

/// The candidates that would draw less than the player's settings do.
fn changes(settings: &Settings) -> Vec<Change> {
    CANDIDATES
        .iter()
        .filter_map(|c| {
            let before = value_of(settings, c.key)?;
            c.cuts(&before).then(|| Change {
                key: c.key.to_owned(),
                value: c.value.to_owned(),
                before,
            })
        })
        .collect()
}

/// The player's options and graphics files, read once: every worker of a run measures the same
/// settings, whatever is changed meanwhile.
struct Files {
    options: String,
    graphics: String,
}

fn read_settings(options_path: &Path) -> io::Result<Files> {
    let read = |path: &Path| match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    };
    let dir = options_path.parent().unwrap_or_else(|| Path::new("."));
    Ok(Files {
        options: read(options_path)?,
        graphics: read(&dir.join(horizon_client::graphics::FILE))?,
    })
}

/// The player's settings for a worker: as they are, but for what would hide a gain (VSync, a
/// frame limit, a resolution that moves to hold a frame rate) or pause it.
fn prepare_worker(dir: &Path, run: &Run, api: Option<&str>) -> io::Result<()> {
    let replace = |text: &str, lines: &[(&str, &str)]| {
        let mut out: String = text
            .lines()
            .filter(|line| {
                line.split_once(':')
                    .is_none_or(|(key, _)| lines.iter().all(|(k, _)| *k != key))
            })
            .map(|line| format!("{line}\n"))
            .collect();
        for (key, value) in lines {
            out.push_str(&format!("{key}:{value}\n"));
        }
        out
    };
    fs::write(
        dir.join("options.txt"),
        replace(
            &run.files.options,
            &[
                ("enableVsync", "false"),
                ("maxFps", "260"),
                ("pauseOnLostFocus", "false"),
            ],
        ),
    )?;
    // Pictures at twice the window's size, to zoom into.
    let mut graphics = vec![
        ("presentMode", "auto"),
        ("dynamicResolution", "false"),
        ("screenshotQuality", "2"),
    ];
    if let Some(api) = api {
        graphics.push((API_KEY, api));
    }
    fs::write(
        dir.join(horizon_client::graphics::FILE),
        replace(&run.files.graphics, &graphics),
    )?;
    for folder in ["resourcepacks", "shaderpacks"] {
        let from = run.dir.join(folder);
        if from.is_dir() {
            link_dir(&from, &dir.join(folder))?;
        }
    }
    Ok(())
}

/// Scratch folders are removed with `remove_dir_all`, which removes a link, not what it names.
#[cfg(unix)]
fn link_dir(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}

/// Windows lets few accounts make links, so the packs are copied.
#[cfg(not(unix))]
fn link_dir(from: &Path, to: &Path) -> io::Result<()> {
    world::copy_tree(from, to, &|_, _| true)
}

/// Start before entering graphics initialization, which may hang in the driver. Keeping the
/// pipe open is the only work the parent must do to keep its specific child alive.
pub(crate) fn exit_if_supervisor_is_gone() {
    if std::env::var_os(WORKER_ENV).as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    std::thread::spawn(|| {
        use std::io::Read;
        let mut input = io::stdin().lock();
        let mut buffer = [0_u8; 1];
        loop {
            match input.read(&mut buffer) {
                Ok(0) => std::process::exit(1),
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => std::process::exit(1),
            }
        }
    });
}

fn wait_for_worker(mut worker: Worker, limit: Duration, tick: &mut dyn FnMut()) -> io::Result<()> {
    let start = Instant::now();
    loop {
        tick();
        if STOP.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        match worker.0.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) if status.code() == Some(STOPPED_EXIT) => {
                STOP.store(true, Ordering::Relaxed);
                return Err(stopped());
            }
            Some(status) => return Err(io::Error::other(format!("the worker ended: {status}"))),
            None if start.elapsed() >= limit => {
                return Err(io::Error::other("the worker took too long"));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn read_progress(dir: &Path) -> Option<f64> {
    let text = fs::read_to_string(dir.join(PROGRESS_FILE)).ok()?;
    Some(text.trim().parse::<f64>().ok()?.clamp(0.0, 1.0))
}

/// Runs one worker over `plan` in a scratch folder and returns it with what it measured.
fn measure(
    run: &Run,
    world: &world::Cache,
    plan: &Plan,
    api: Option<&str>,
    limit: Duration,
    progress: &mut dyn FnMut(f64),
) -> io::Result<(Scratch, Results)> {
    let scratch = Scratch::new(&run.dir.join(STATE_DIR))?;
    prepare_worker(&scratch.0, run, api)?;
    world.copy_to(&scratch.0.join("saves").join(WORLD), run.render_distance)?;
    write_json(&scratch.0.join(PLAN_FILE), plan)?;
    let worker = spawn_worker(&scratch.0, run, SUGGEST_SCENARIO)?;
    let waited = wait_for_worker(worker, limit, &mut || {
        if let Some(done) = read_progress(&scratch.0) {
            progress(done);
        }
    });
    let results = waited.and_then(|()| {
        read_json::<Results>(&scratch.0.join(RESULTS_DIR).join(RESULTS_FILE))?
            .ok_or_else(|| io::Error::other("the worker wrote no results"))
    });
    match results {
        Ok(results) => Ok((scratch, results)),
        Err(error) => {
            log_worker_tail(&scratch.0);
            Err(error)
        }
    }
}

/// Generates the world out to `radius` in a worker and leaves it in `staging`, which holds the
/// previous world when this extends one. `progress` gets the fraction done.
fn generate_world(
    run: &Run,
    radius: u32,
    staging: &Path,
    progress: &mut dyn FnMut(f64),
) -> io::Result<WorldGeneration> {
    let scratch = Scratch::new(&run.dir.join(STATE_DIR))?;
    prepare_worker(&scratch.0, run, None)?;
    let world = scratch.0.join("saves").join(WORLD);
    fs::create_dir_all(world.parent().unwrap_or(&scratch.0))?;
    if staging.is_dir() {
        fs::rename(staging, &world)?;
    }
    let worker = spawn_worker(&scratch.0, run, &format!("{WORLD_SCENARIO}{radius}"))?;
    let waited = wait_for_worker(worker, GENERATION_LIMIT, &mut || {
        if let Some(done) = read_progress(&scratch.0) {
            progress(done);
        }
    });
    if let Err(error) = waited {
        log_worker_tail(&scratch.0);
        return Err(error);
    }
    let generation: WorldGeneration = read_json(&scratch.0.join(WORLD_GENERATION_FILE))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no world generation result"))?;
    fs::rename(&world, staging)?;
    Ok(generation)
}

fn spawn_worker(dir: &Path, run: &Run, scenario: &str) -> io::Result<Worker> {
    let log = File::create(dir.join("worker.log"))?;
    let stderr = log.try_clone()?;
    let [width, height] = run.window.map(|v| v.to_string());
    Command::new(std::env::current_exe()?)
        .current_dir(dir)
        .arg("--game-dir")
        .arg(dir)
        .arg("--resources")
        .arg(&run.resources)
        .args(["--benchmark", scenario, "--no-pause"])
        .args(["--width", &width, "--height", &height])
        .env(WORKER_ENV, "1")
        .env("HORIZON_HOME", dir.join("home"))
        .env("HORIZON_LAUNCHER_HOME", dir.join("launcher"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("HORIZON_LAUNCHER_TRASH", dir.join("trash"))
        .env("HORIZON_LAUNCHER_CLIPBOARD", dir.join("clipboard"))
        .env("HORIZON_LAUNCHER_DESKTOP", dir.join("desktop"))
        .env("HORIZON_LAUNCHER_NO_SELF_UPDATE", "1")
        .env("HORIZON_NO_AUDIO", "1")
        .env_remove("HORIZON_GRAPHICS_API")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map(Worker)
}

/// Keep both driver failures and benchmark validation errors visible after cleanup.
fn log_worker_tail(dir: &Path) {
    if let Ok(output) = fs::read_to_string(dir.join("worker.log")) {
        let lines: Vec<&str> = output.lines().collect();
        for line in &lines[lines.len().saturating_sub(12)..] {
            log::warn!("Horizon graphics benchmark worker: {line}");
        }
    }
}

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new(parent: &Path) -> io::Result<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = parent.join(format!("trial-{}-{now}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            log::warn!("Horizon graphics benchmark: couldn't remove its trial folder: {error}");
        }
    }
}

/// A single writer per instance. The lock is released by the OS if the supervisor dies.
fn lock(state: &Path) -> io::Result<File> {
    fs::create_dir_all(state)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(state.join("session.lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    reclaim_abandoned_trials(state);
    Ok(lock)
}

fn reclaim_abandoned_trials(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_trial = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("trial-"));
        if is_trial
            && entry.path().is_dir()
            && let Err(error) = fs::remove_dir_all(entry.path())
        {
            log::warn!(
                "Horizon graphics benchmark: couldn't reclaim abandoned trial folder {}: {error}",
                entry.path().display()
            );
        }
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match File::open(path) {
        Ok(file) => serde_json::from_reader(file)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let temporary = path.with_extension("new");
    let mut file = File::create(&temporary)?;
    serde_json::to_writer(&mut file, value).map_err(io::Error::other)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    fs::rename(temporary, path)
}

/// The whole benchmark: the world, the player's settings with each change, then the other APIs.
/// The results and their screenshots replace the last run's.
fn benchmark(run: &Run, progress: &mut dyn FnMut(Stage, f64)) -> Result<Results, Failed> {
    let state = run.dir.join(STATE_DIR);
    let _lock = lock(&state).map_err(Failed::Run)?;
    let world = world::Cache::new(&state, &run.identity.game_build);
    progress(Stage::World, 0.0);
    world
        .ensure(run.render_distance, &mut |radius, staging| {
            generate_world(run, radius, staging, &mut |done| {
                progress(Stage::World, done)
            })
        })
        .map_err(Failed::World)?;
    progress(Stage::Settings, 0.0);
    let plan = Plan {
        changes: run.changes.clone(),
    };
    let (scratch, mut results) = measure(run, &world, &plan, None, RUN_LIMIT, &mut |done| {
        progress(Stage::Settings, done)
    })
    .map_err(Failed::Run)?;
    for (index, api) in run.other_apis.iter().enumerate() {
        progress(Stage::Apis, index as f64 / run.other_apis.len() as f64);
        let other = measure(
            run,
            &world,
            &Plan::default(),
            Some(api),
            API_LIMIT,
            &mut |_| {},
        );
        if STOP.load(Ordering::Relaxed) {
            return Err(Failed::Run(stopped()));
        }
        match other {
            // An API this computer can't run is just not suggested.
            Err(error) => log::info!("Horizon graphics benchmark: {api} didn't run: {error}"),
            Ok((_, other)) => {
                if let Some(gain) = gain(
                    &results.baseline,
                    &other.baseline,
                    &results.baseline,
                    API_NOISE,
                ) {
                    results.suggestions.push(Suggestion {
                        change: Change {
                            key: API_KEY.to_owned(),
                            value: (*api).to_owned(),
                            before: run.api.clone(),
                        },
                        gain,
                        screenshot: String::new(),
                    });
                }
            }
        }
    }
    results
        .suggestions
        .sort_by(|a, b| b.gain.total_cmp(&a.gain));
    results.identity = run.identity.clone();
    let kept = state.join(RESULTS_DIR);
    let publish = || -> io::Result<()> {
        write_json(&scratch.0.join(RESULTS_DIR).join(RESULTS_FILE), &results)?;
        match fs::remove_dir_all(&kept) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        fs::rename(scratch.0.join(RESULTS_DIR), &kept)
    };
    publish().map_err(Failed::Run)?;
    Ok(results)
}

enum Failed {
    World(io::Error),
    Run(io::Error),
}

#[derive(Clone, Copy)]
enum Stage {
    World,
    Settings,
    Apis,
}

impl Stage {
    fn status(self) -> &'static str {
        match self {
            Self::World => "Preparing the world (one time)",
            Self::Settings => "Testing settings in the second window",
            Self::Apis => "Testing graphics APIs in the second window",
        }
    }
}

static TUNING: OnceLock<Mutex<Tuning>> = OnceLock::new();

struct Tuning {
    dir: PathBuf,
    options_path: PathBuf,
    resources: PathBuf,
    identity: Identity,
    backend: String,
    results: Option<Results>,
    /// The values the player's settings have for the results' suggestions.
    current: Vec<Option<String>>,
    previous_hardware: bool,
    running: Option<(Stage, u32)>,
    next_title_frame: Instant,
    error: Option<&'static str>,
    view: Arc<BenchmarkView>,
    /// The view the screen was last given: what a click's row index names.
    shown: Arc<BenchmarkView>,
}

fn resolve_resources(dir: &Path, resources: PathBuf) -> PathBuf {
    let absolute = if resources.is_relative() {
        std::env::current_dir().map_or_else(|_| dir.join(&resources), |cwd| cwd.join(&resources))
    } else {
        resources
    };
    fs::canonicalize(&absolute).unwrap_or(absolute)
}

impl Tuning {
    fn open(dir: PathBuf, options_path: PathBuf, resources: PathBuf) -> Option<Self> {
        let resources = resolve_resources(&dir, resources);
        let adapter = horizon_client::gfx::adapter()?;
        let build = option_env!("HORIZON_COMMIT").map_or_else(
            || {
                // Source builds may have no embedded revision. An executable's metadata changes
                // on rebuild, but not on restart.
                let stamp = std::env::current_exe()
                    .ok()
                    .and_then(|p| fs::metadata(p).ok())
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                format!("{}:{stamp:?}", env!("CARGO_PKG_VERSION"))
            },
            str::to_owned,
        );
        let mut backend = adapter.backend.to_ascii_lowercase();
        if backend == "gl" {
            backend = "opengl".into();
        }
        let gpu = Gpu {
            name: adapter.name,
            vendor: adapter.vendor,
            driver: adapter.driver,
            backend: adapter.backend,
            kind: adapter.kind,
            vram_mb: None,
        };
        let identity = Identity::new(&gpu, build);
        let saved = read_json::<Results>(&dir.join(STATE_DIR).join(RESULTS_DIR).join(RESULTS_FILE))
            .unwrap_or_else(|error| {
                log::warn!("Horizon graphics benchmark: couldn't read saved results: {error}");
                None
            });
        let previous_hardware = saved.as_ref().is_some_and(|r| r.identity != identity);
        let results = saved.filter(|r| r.version == RESULTS_VERSION && r.identity == identity);
        let mut tuning = Self {
            dir,
            options_path,
            resources,
            identity,
            backend,
            results,
            current: Vec::new(),
            previous_hardware,
            running: None,
            next_title_frame: Instant::now(),
            error: None,
            view: Arc::default(),
            shown: Arc::default(),
        };
        tuning.refresh();
        Some(tuning)
    }

    fn read_current(&self, settings: &Settings) -> Vec<Option<String>> {
        self.results
            .iter()
            .flat_map(|r| &r.suggestions)
            .map(|s| value_of(settings, &s.change.key))
            .collect()
    }

    fn refresh(&mut self) {
        let status = if let Some(error) = self.error {
            error
        } else if let Some((stage, _)) = self.running {
            stage.status()
        } else if let Some(results) = &self.results {
            if results.suggestions.is_empty() {
                "Done. No change made a measurable difference."
            } else {
                "Done. Each gain is measured on its own."
            }
        } else if self.previous_hardware {
            "Outdated results. Run a new benchmark."
        } else {
            "No benchmark has run yet."
        };
        let results = self.results.as_ref();
        let shots = self.dir.join(STATE_DIR).join(RESULTS_DIR);
        self.view = Arc::new(BenchmarkView {
            status,
            progress: self.running.map(|(_, percent)| percent),
            can_start: self.running.is_none(),
            summary: results.map(|r| BenchmarkSummary {
                average: r.baseline.avg_fps.round() as u32,
                low: r.baseline.low_1pct_fps.round() as u32,
                stutters: r.baseline.stutters,
                limit: match r.baseline.limit() {
                    Limit::Cpu => BenchmarkLimit::Cpu,
                    Limit::Gpu => BenchmarkLimit::Gpu,
                    Limit::Even => BenchmarkLimit::Even,
                    Limit::Unknown => BenchmarkLimit::Unknown,
                },
            }),
            // None while a run is going: its end replaces the list, and a click on a row drawn
            // from the old one would reach another suggestion.
            suggestions: results
                .filter(|_| self.running.is_none())
                .into_iter()
                .flat_map(|r| r.suggestions.iter().map(move |s| (r, s)))
                .enumerate()
                .map(|(i, (r, s))| BenchmarkSuggestion {
                    key: s.change.key.clone(),
                    value: s.change.value.clone(),
                    gain: (s.gain * 100.0).round() as u32,
                    on: self.current.get(i).and_then(Option::as_ref) == Some(&s.change.value),
                    pictures: (!s.screenshot.is_empty())
                        .then(|| [shots.join(&r.screenshot), shots.join(&s.screenshot)]),
                })
                .collect(),
        });
    }
}

pub(super) fn worker() -> bool {
    std::env::var_os(WORKER_ENV).as_deref() == Some(std::ffi::OsStr::new("1"))
}

pub(super) fn running() -> bool {
    TUNING
        .get()
        .is_some_and(|state| state.lock().unwrap().running.is_some())
}

/// Limit the idle title panorama while a separate process measures the GPU.
pub(super) fn title_redraw() -> Option<(bool, Instant)> {
    let mut tuning = TUNING.get()?.lock().unwrap();
    tuning.running?;
    let now = Instant::now();
    let redraw = now >= tuning.next_title_frame;
    if redraw {
        tuning.next_title_frame = now + Duration::from_millis(125);
    }
    Some((redraw, tuning.next_title_frame))
}

/// Called once a normal title-screen renderer has selected an adapter.
pub(super) fn ready_at_title(resources: &Path) {
    if TUNING.get().is_some()
        || !cfg!(feature = "horizon-extras")
        || worker()
        || std::env::var_os("HORIZON_GRAPHICS_API").is_some()
    {
        return;
    }
    if let Some(tuning) = Tuning::open(
        super::Game::game_dir(),
        super::Game::options_path(),
        resources.to_owned(),
    ) {
        let _ = TUNING.set(Mutex::new(tuning));
    }
}

pub(super) fn view(settings: &Settings) -> Option<Arc<BenchmarkView>> {
    let mut tuning = TUNING.get()?.lock().unwrap();
    let current = tuning.read_current(settings);
    if current != tuning.current {
        tuning.current = current;
        tuning.refresh();
    }
    tuning.shown = Arc::clone(&tuning.view);
    Some(Arc::clone(&tuning.shown))
}

/// The view a click was made on.
pub(super) fn shown() -> Option<Arc<BenchmarkView>> {
    Some(Arc::clone(&TUNING.get()?.lock().unwrap().shown))
}

/// The setting and value a suggestion's toggle moves to: the suggested one, or back.
pub(super) fn toggle(settings: &Settings, index: usize) -> Option<(String, String)> {
    let tuning = TUNING.get()?.lock().unwrap();
    let row = tuning.shown.suggestions.get(index)?;
    let change = &tuning
        .results
        .as_ref()?
        .suggestions
        .iter()
        .find(|s| s.change.key == row.key && s.change.value == row.value)?
        .change;
    let on = value_of(settings, &change.key).as_ref() == Some(&change.value);
    let value = if on { &change.before } else { &change.value };
    Some((change.key.clone(), value.clone()))
}

pub(super) fn stop() {
    STOP.store(true, Ordering::Relaxed);
}

/// Only the title may start a benchmark: a loaded world would compete with the worker.
pub(super) fn start(settings: &Settings, window: [u32; 2]) {
    let Some(state) = TUNING.get() else {
        return;
    };
    let mut tuning = state.lock().unwrap();
    if tuning.running.is_some() {
        return;
    }
    let files = match read_settings(&tuning.options_path) {
        Ok(files) => files,
        Err(error) => {
            log::warn!("Horizon graphics benchmark: couldn't read the settings: {error}");
            tuning.error = Some("The benchmark didn't finish. Try again.");
            tuning.refresh();
            return;
        }
    };
    let api = settings.horizon.api.name();
    let run = Run {
        dir: tuning.dir.clone(),
        files,
        resources: tuning.resources.clone(),
        identity: tuning.identity.clone(),
        render_distance: settings.render_distance.max(2) as u32,
        window,
        changes: changes(settings),
        api: api.to_owned(),
        other_apis: GraphicsApi::choices()
            .iter()
            .filter(|&&choice| choice != GraphicsApi::Auto)
            .map(|choice| choice.name())
            .filter(|&name| name != api && name != tuning.backend)
            .collect(),
    };
    STOP.store(false, Ordering::Relaxed);
    tuning.running = Some((Stage::World, 0));
    tuning.error = None;
    tuning.previous_hardware = false;
    tuning.refresh();
    let spawned = std::thread::Builder::new()
        .name("Graphics benchmark".into())
        .spawn(move || {
            let outcome = benchmark(&run, &mut |stage, done| {
                let mut tuning = TUNING.get().unwrap().lock().unwrap();
                tuning.running = Some((stage, (done * 100.0).round() as u32));
                tuning.refresh();
            });
            let mut tuning = TUNING.get().unwrap().lock().unwrap();
            tuning.running = None;
            match outcome {
                Err(_) if STOP.load(Ordering::Relaxed) => tuning.error = Some("Stopped."),
                Ok(results) => {
                    tuning.results = Some(results);
                    tuning.current.clear();
                }
                Err(Failed::World(error)) => {
                    log::warn!("Horizon graphics benchmark: couldn't prepare the world: {error}");
                    tuning.error = Some("Couldn't prepare the world. Try again.");
                }
                Err(Failed::Run(error)) => {
                    log::warn!("Horizon graphics benchmark failed: {error}");
                    tuning.error = Some("The benchmark didn't finish. Try again.");
                }
            }
            tuning.refresh();
        });
    if let Err(error) = spawned {
        log::warn!("Horizon graphics benchmark: couldn't start supervisor: {error}");
        tuning.running = None;
        tuning.error = Some("The benchmark didn't finish. Try again.");
        tuning.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::graphics::Graphics;

    #[test]
    fn a_worker_runs_the_players_settings_without_what_would_hide_a_gain() {
        let root = tempfile::tempdir().unwrap();
        let (game, scratch) = (root.path().join("game"), root.path().join("scratch"));
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(
            game.join("options.txt"),
            "renderDistance:24\nenableVsync:true\n",
        )
        .unwrap();
        fs::write(
            game.join(horizon_client::graphics::FILE),
            "lodDistance:128\ndynamicResolution:true\n",
        )
        .unwrap();
        let run = Run {
            dir: game.clone(),
            files: read_settings(&game.join("options.txt")).unwrap(),
            resources: PathBuf::new(),
            identity: Identity::default(),
            render_distance: 24,
            window: [1280, 720],
            changes: Vec::new(),
            api: "auto".into(),
            other_apis: Vec::new(),
        };
        // A change made during the run reaches no worker.
        fs::write(game.join("options.txt"), "renderDistance:2\n").unwrap();
        prepare_worker(&scratch, &run, Some("vulkan")).unwrap();
        let options = fs::read_to_string(scratch.join("options.txt")).unwrap();
        assert_eq!(
            options,
            "renderDistance:24\nenableVsync:false\nmaxFps:260\npauseOnLostFocus:false\n"
        );
        let graphics = Graphics::load(&scratch);
        assert_eq!(graphics.lod_distance, 128);
        assert!(!graphics.dynamic_resolution);
        assert_eq!(graphics.api, GraphicsApi::Vulkan);
    }
}
