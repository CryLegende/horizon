//! Local-only graphics benchmark workloads driven through the game's control queue.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use horizon_bench::Frames;
use horizon_bench::suggest::{CANDIDATES, NOISE, Plan, Results, Sample, Suggestion, gain};
use serde::{Deserialize, Serialize};

use crate::graphics_ui::change_name;
use crate::lang;

use super::{
    Control, SCENES, SEED, Setup, WORLD, fly, hold_scene, mark_world, near, poll, view_chunks,
    wait_loaded, wait_loaded_with, yaw,
};

/// `suggest`: measure the plan's changes in the benchmark world.
pub const SCENARIO: &str = "suggest";
/// `suggest-world-N`: generate the benchmark world out to render distance N.
pub const WORLD_SCENARIO: &str = "suggest-world-";
/// In the worker's game folder: the changes to measure ([`Plan`]).
pub const PLAN_FILE: &str = "plan.json";
/// Written into the worker's game folder as it works: the fraction done, 0 to 1.
pub const PROGRESS_FILE: &str = "progress.txt";
/// The folder of the worker's game folder holding [`Results`] and their screenshots.
pub const RESULTS_DIR: &str = "results";
pub const RESULTS_FILE: &str = "results.json";
/// Written when the world is saved: a [`WorldGeneration`].
pub const WORLD_GENERATION_FILE: &str = "world-generation.json";
const BASELINE_SHOT: &str = "baseline.png";
/// Each measured flight.
const FLIGHT_SECONDS: f64 = 4.0;
/// How a worker exits when the player stops it from its window.
pub const STOPPED_EXIT: i32 = 3;

static STEP: Mutex<Option<String>> = Mutex::new(None);

/// What a worker is doing, for the panel over its window.
pub fn step() -> Option<String> {
    STEP.lock().unwrap().clone()
}

fn set_step(step: String) {
    *STEP.lock().unwrap() = Some(step);
}

/// After a change, for meshes and textures it rebuilds to start.
const APPLY: Duration = Duration::from_secs(1);
/// Distant terrain is drawn once its tiles and quads have held still this long.
const LOD_QUIET: Duration = Duration::from_secs(2);
/// And given up on when they hold still this long while still short of its target.
const LOD_STALLED: Duration = Duration::from_secs(15);

/// [`wait_loaded`], then the distant terrain too: a flight over tiles still being sampled
/// would measure their generation, and a picture would miss them.
fn wait_scene(control: &Control, near: impl Fn(&serde_json::Value) -> bool) -> Result<(), String> {
    wait_loaded(control, near)?;
    let began = Instant::now();
    let (mut last, mut changed) = (None, Instant::now());
    while began.elapsed() < super::LOAD_LIMIT {
        let status = control.status();
        let lod = &status["lod"];
        if lod["effective_distance"].as_u64().unwrap_or(0) == 0 {
            return Ok(());
        }
        let count = |key: &str| lod[key].as_u64().unwrap_or(0);
        let now = [
            "target_tiles",
            "sampled_target_tiles",
            "refined_target_columns",
            "resident_quads",
        ]
        .map(count);
        if last != Some(now) {
            (last, changed) = (Some(now), Instant::now());
        }
        let done = now[0] > 0 && now[1] >= now[0];
        if changed.elapsed() >= if done { LOD_QUIET } else { LOD_STALLED } {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err("distant terrain did not finish".to_owned())
}

/// What generating the world cost, so a supervisor can project how long a larger one takes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldGeneration {
    pub radius: u32,
    /// Chunks this run generated, not ones it loaded from an earlier save.
    pub chunks: u64,
    pub seconds: f64,
}

/// Opens (or continues) the trials' world and loads it out to `radius` around where the
/// trials fly, so the game saves it on quit. The caller reads [`WORLD_GENERATION_FILE`].
pub(super) fn build_world(
    control: &Control,
    setup: &Setup,
    radius: u32,
) -> Result<PathBuf, String> {
    let generated = |control: &Control| control.status()["generated_chunks"].as_u64().unwrap_or(0);
    let before = generated(control);
    set_step(lang::get("Preparing the test world (one time)"));
    super::check_world_owned(&setup.game_dir)?;
    control.call(&format!("open {WORLD} {SEED} creative"))?;
    mark_world(&setup.game_dir)?;
    let begun = Instant::now();
    // The player spawns once the world opens; teleporting before that has no one to move.
    poll(control, super::LOAD_LIMIT, |status| {
        !status["player"]["position"].is_null() && status["screen"] != "title"
    })?;
    // The game loads out to its own render distance: a world "of radius N" is only built when that is N.
    let active = control.status()["render_distance"].as_u64();
    if active != Some(u64::from(radius)) {
        return Err(format!(
            "the world was requested at radius {radius}, but the game's render distance is {}",
            active.map_or_else(|| "unknown".to_owned(), |d| d.to_string())
        ));
    }
    let need = view_chunks(u64::from(radius)).max(1) as f64;
    let (_, start, end, pitch) = SCENES[1];
    let progress = setup.game_dir.join(PROGRESS_FILE);
    let mut last = Instant::now() - Duration::from_secs(1);
    for (index, spot) in [start, end].into_iter().enumerate() {
        hold_scene(control, spot, spot, pitch)?;
        wait_loaded_with(control, near(spot), &mut |status| {
            if last.elapsed() >= Duration::from_millis(250) {
                let have = status["chunks"].as_u64().unwrap_or(0) as f64;
                let done = (index as f64 + (have / need).min(1.0)) / 2.0;
                let _ = fs::write(&progress, format!("{done:.3}"));
                last = Instant::now();
            }
        })?;
    }
    place_fixtures(control)?;
    let result = WorldGeneration {
        radius,
        chunks: generated(control).saturating_sub(before),
        seconds: begun.elapsed().as_secs_f64(),
    };
    let path = setup.game_dir.join(WORLD_GENERATION_FILE);
    fs::write(
        &path,
        serde_json::to_vec(&result).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(path)
}

/// The benchmark's one scene, mixing what the candidates change: a long view over forest and
/// hills while new chunks load, mobs, block entities, rain and smoke.
fn set_scene(control: &Control) -> Result<(), String> {
    for line in [
        "command gamerule advance_time false",
        "command gamerule advance_weather false",
        "command weather rain",
        "time 6000",
    ] {
        control.call(line)?;
    }
    place_fixtures(control)
}

/// The scene's mobs and block entities, whichever the loaded world doesn't hold yet.
fn place_fixtures(control: &Control) -> Result<(), String> {
    let (_, _, end, pitch) = SCENES[1];
    // Summons and blocks only land in loaded chunks: stand over them while placing.
    let over = [-1100.0, 120.0, -440.0];
    hold_scene(control, over, end, pitch)?;
    wait_loaded(control, near(over))?;
    let status = control.status();
    let has = |key: &str, least: u64| status[key].as_u64().unwrap_or(0) >= least;
    let mut lines = Vec::new();
    if !has("mobs", 150) {
        for row in 0..10_u16 {
            for col in 0..20_u16 {
                let kind =
                    ["pig", "cow", "sheep", "zombie", "armor_stand"][usize::from(row + col) % 5];
                let (x, z) = (
                    -1119.0 + f64::from(col) * 2.0,
                    -485.0 + f64::from(row) * 5.0,
                );
                lines.push(format!("command summon minecraft:{kind} {x} 100 {z} {{NoAI:1b,NoGravity:1b,PersistenceRequired:1b}}"));
            }
        }
    }
    if !has("block_entities", 300) {
        for i in 0..300_usize {
            let (x, z) = (-1130 + (i % 30) as i32 * 2, -434 + (i / 30) as i32 * 3);
            // 120 chests, and 60 each of the other block entities.
            let block = ["chest", "oak_sign", "chest", "bell", "red_banner"][(i + i / 30) % 5];
            lines.push(format!("command setblock {x} 100 {z} minecraft:{block}"));
        }
    }
    // All queued before the first reply: one at a time, each waits for the next tick.
    let replies = lines
        .iter()
        .map(|line| control.send(line))
        .collect::<Result<Vec<_>, _>>()?;
    for (line, reply) in lines.iter().zip(replies) {
        let text = reply
            .recv_timeout(super::LOAD_LIMIT)
            .map_err(|_| format!("{line}: no reply"))?;
        Control::decode(line, &text)?;
    }
    Ok(())
}

/// One flight through the scene, with smoke burst at its start.
fn sample(control: &Control, steady: &mut Vec<(Instant, Instant)>) -> Result<Sample, String> {
    let (name, start, end, pitch) = SCENES[1];
    hold_scene(control, start, end, pitch)?;
    wait_scene(control, near(start))?;
    control.call("benchmark-fixture particle campfire_signal_smoke -1100.5 108 -450 3 1 4 96")?;
    let frames: Frames = fly(control, name, start, end, FLIGHT_SECONDS, pitch, steady)?;
    Ok(Sample::of(&frames))
}

/// A frozen picture from one place, so two differ only by the setting between them.
fn screenshot(control: &Control, path: &std::path::Path) -> Result<(), String> {
    let (_, [x, _, z], end, _) = SCENES[1];
    let at = [x, 112.0, z + 55.0];
    hold_scene(control, at, end, 14.0)?;
    control.call(&format!("look {:.3} 14", yaw(at, end)))?;
    wait_scene(control, near(at))?;
    control.call("command tick freeze")?;
    thread::sleep(Duration::from_millis(500));
    let shot = control.call(&format!("screenshot {}", path.display()));
    control.call("command tick unfreeze")?;
    shot.map(drop)
}

fn apply(control: &Control, key: &str, value: &str) -> Result<(), String> {
    control.call(&format!("options-set {key} {value}"))?;
    thread::sleep(APPLY);
    Ok(())
}

/// The baseline, then each change that helps the side holding the baseline up, measured between
/// two runs of the player's own settings so a drift of the machine doesn't pass for a gain.
pub(super) fn measure(control: &Control, setup: &Setup) -> Result<PathBuf, String> {
    let plan: Plan = serde_json::from_slice(
        &fs::read(setup.game_dir.join(PLAN_FILE)).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    super::check_world_owned(&setup.game_dir)?;
    set_step(lang::get("Loading the test world"));
    control.call(&format!("open {WORLD} {SEED} creative"))?;
    mark_world(&setup.game_dir)?;
    wait_loaded(control, |_| true)?;
    let dir = setup.game_dir.join(RESULTS_DIR);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut steady = Vec::new();
    set_step(lang::get("Building the test scene"));
    set_scene(control)?;
    // Before the first sample: every run is measured without the HUD.
    control.call("key f1 tap")?;
    set_step(lang::get("Measuring your settings"));
    // Thrown away: pipelines, caches and the first load of the scene's assets.
    sample(control, &mut steady)?;
    let mut last = sample(control, &mut steady)?;
    let mut baselines = vec![last];
    let limit = last.limit();
    let changes: Vec<_> = plan
        .changes
        .into_iter()
        .filter(|change| {
            CANDIDATES
                .iter()
                .any(|c| c.key == change.key && c.helps(limit))
        })
        .collect();
    let mut suggestions = Vec::new();
    if !changes.is_empty() {
        screenshot(control, &dir.join(BASELINE_SHOT))?;
    }
    for (index, change) in changes.iter().enumerate() {
        let done = index as f64 / changes.len() as f64;
        let _ = fs::write(setup.game_dir.join(PROGRESS_FILE), format!("{done:.3}"));
        set_step(lang::tr(
            "Testing: %s (%s of %s)",
            &[
                &change_name(&change.key, &change.value),
                &(index + 1).to_string(),
                &changes.len().to_string(),
            ],
        ));
        apply(control, &change.key, &change.value)?;
        let with = sample(control, &mut steady)?;
        // Only a change that looks faster gets its picture and a second run of the
        // player's settings to confirm it.
        let faster = with.avg_fps > last.avg_fps * (1.0 + NOISE);
        let shot = format!("{index}.png");
        if faster {
            screenshot(control, &dir.join(&shot))?;
        }
        apply(control, &change.key, &change.before)?;
        if !faster {
            continue;
        }
        let after = sample(control, &mut steady)?;
        if let Some(gain) = gain(&last, &with, &after, NOISE) {
            suggestions.push(Suggestion {
                change: change.clone(),
                gain,
                screenshot: shot,
            });
        }
        baselines.push(after);
        last = after;
    }
    suggestions.sort_by(|a, b| b.gain.total_cmp(&a.gain));
    let results = Results {
        version: horizon_bench::suggest::RESULTS_VERSION,
        baseline: Sample::mean(&baselines).ok_or("no baseline")?,
        screenshot: BASELINE_SHOT.to_owned(),
        suggestions,
        identity: Default::default(),
    };
    let path = dir.join(RESULTS_FILE);
    fs::write(
        &path,
        serde_json::to_vec(&results).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(path)
}
