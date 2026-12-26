//! The GPU against the record.
use crate::decorate::{Level, Square};
use horizon_core::position::ChunkPos;
use horizon_gpu_terrain::decor::{
    Backend, Batch, Decorated, Decorator, Item, PROBE_READS, Tables, Work,
};
use horizon_world::{
    heightmap::HeightmapType,
    worldgen::{
        decor_record::{DecorEvent, ItemKind, ItemRecord},
        generator::ProtoChunk,
    },
};
use std::collections::BTreeMap;
use std::{collections::HashSet, path::Path};

const CHUNK_CELLS: u32 = 98_304;

pub struct Options {
    /// Items whose feature's name contains this run in their shader.
    pub kind: String,
    pub backend: Backend,
    /// Leaves the other items out, for timing one sort alone.
    pub only: bool,
    /// The share of centres, in percent, that get an item with a tree's cost.
    pub synthetic: u32,
    /// How often the batch runs for the median time.
    pub runs: usize,
}

/// Whether the item runs in a shader: `--kind` names a shader or part of a feature's name.
pub fn chosen(tables: &Tables, item: &ItemRecord, kind: &str) -> bool {
    matches!(item.kind, ItemKind::Feature(id)
        if tables.runs(id) && (item.name.contains(kind) || tables.shader(id) == kind))
}

/// The features of the items that no shader runs, and why.
fn report_left(tables: &Tables, items: &[ItemRecord]) {
    let mut left = BTreeMap::new();
    for item in items {
        if let ItemKind::Feature(id) = item.kind
            && !tables.runs(id)
        {
            left.entry((tables.why(id), item.name.as_str()))
                .and_modify(|n| *n += 1)
                .or_insert(1);
        }
    }
    for ((why, name), n) in left {
        println!("on the CPU: {name}, {n} items: {why}");
    }
}

/// The batch of a square: its terrain, with the items of the kind for shaders and the rest replayed.
fn batch(
    level: &Level,
    square: &Square,
    tables: &Tables,
    items: &[ItemRecord],
    options: &Options,
    backend: Backend,
) -> (Batch, Vec<bool>, Vec<ProtoChunk>) {
    let chunks = level.terrain(square);
    let first = chunks[0].position();
    let mut batch = Batch::new(backend, tables, first, square.width(), &chunks).expect("an atlas");
    let shaded: Vec<bool> = items
        .iter()
        .map(|item| chosen(tables, item, &options.kind))
        .collect();
    let mut work: Vec<Item<'_>> = Vec::new();
    let mut trees = 0;
    for (i, item) in items.iter().enumerate() {
        if shaded[i] || !options.only {
            work.push(Item {
                centre: item.center,
                step: item.step,
                index: item.index,
                work: match item.kind {
                    ItemKind::Feature(id) if shaded[i] => Work::Feature(id),
                    _ => Work::Replay(&item.writes),
                },
            });
        }
        let last = items
            .get(i + 1)
            .is_none_or(|next| next.center != item.center);
        let chosen = (item.center.x.wrapping_mul(31) ^ item.center.z.wrapping_mul(17))
            .wrapping_mul(0x2545_f491)
            .rem_euclid(100);
        if last && (chosen as u32) < options.synthetic {
            trees += 1;
            work.push(Item {
                centre: item.center,
                step: 10,
                index: 0,
                work: Work::Synthetic(level.leaves),
            });
        }
    }
    batch
        .add(tables, &level.generator, &work)
        .expect("the items");
    println!(
        "{backend:?}: {} items, {} of them in shaders and {trees} synthetic",
        work.len(),
        work.iter()
            .filter(|w| matches!(w.work, Work::Feature(_)))
            .count()
    );
    (batch, shaded, chunks)
}

fn open(
    level: &Level,
    square: &Square,
    items: &[ItemRecord],
    options: &Options,
    backend: Backend,
    cache: &Path,
) -> (Decorator, Batch, Vec<bool>, Vec<ProtoChunk>) {
    let parts = level.generator.decor_parts().expect("a level for the GPU");
    let tables = Tables::new(&parts).expect("tables");
    report_left(&tables, items);
    let (mut batch, shaded, chunks) = batch(level, square, &tables, items, options, backend);
    batch.probe = options.runs > 1;
    let decorator = Decorator::open(cache, tables, &batch).expect("a GPU");
    (decorator, batch, shaded, chunks)
}

/// The median time of `runs` runs, and the rounds' passes of the median one.
fn time(decorator: &mut Decorator, batch: &Batch, runs: usize) {
    let mut all: Vec<Decorated> = (0..runs)
        .map(|_| decorator.run(batch).expect("a run"))
        .collect();
    all.sort_by(|a, b| a.ms.total_cmp(&b.ms));
    let median = &all[runs / 2];
    println!(
        "median of {runs}: {:.2} ms (from {:.2} to {:.2})",
        median.ms,
        all[0].ms,
        all[runs - 1].ms
    );
    let ran = median.rounds.len();
    let passes = &median.passes;
    if passes.is_empty() {
        return;
    }
    let rounds = passes.len() - 2 - if passes.len() > 34 { 4 } else { 0 };
    let empty = &passes[1 + ran..1 + rounds];
    println!(
        "setup {:.2} ms, {ran} rounds {:?} ms, {} empty rounds {:.4} ms each, writing {:.2} ms",
        passes[0],
        passes[1..1 + ran]
            .iter()
            .map(|ms| (ms * 100.0).round() / 100.0)
            .collect::<Vec<_>>(),
        empty.len(),
        empty.iter().sum::<f64>() / empty.len().max(1) as f64,
        passes[1 + rounds]
    );
    for (ms, what) in passes[2 + rounds..].iter().zip([
        "plain, changed cells",
        "versioned, changed cells",
        "plain, random cells",
        "versioned, random cells",
    ]) {
        println!("read {what}: {:.3} ns", ms * 1e6 / f64::from(PROBE_READS));
    }
}

pub fn gpu(
    level: &Level,
    square: &Square,
    decorated: &[ProtoChunk],
    items: &[ItemRecord],
    options: &Options,
    cache: &Path,
) -> usize {
    let (mut decorator, batch, shaded, terrain) =
        open(level, square, items, options, options.backend, cache);
    let got = decorator.run(&batch).expect("a run");
    if options.backend == Backend::Rounds {
        println!("items run per round: {:?}", got.rounds);
    }
    println!("{:.2} ms", got.ms);
    let mut wrong = usize::from(got.failed != 0);
    if wrong > 0 {
        println!("the shaders gave up: {}", got.failed);
    }
    if options.synthetic > 0 {
        // No record has these: the serial backend says what is right.
        if options.backend == Backend::Rounds {
            let (mut serial, batch, ..) =
                open(level, square, items, options, Backend::Serial, cache);
            let want = serial.run(&batch).expect("a run");
            let items = (want.writes.iter().zip(&got.writes))
                .filter(|(a, b)| a != b)
                .count();
            let cells = (want.blocks.iter().zip(&got.blocks))
                .filter(|(a, b)| a != b)
                .count();
            let columns = (want.heights.iter().zip(&got.heights))
                .filter(|(a, b)| a != b)
                .count();
            println!("against serial: {items} items, {cells} cells, {columns} heights differ");
            wrong += usize::from(items + cells + columns + want.failed as usize > 0);
        }
    } else if !options.only {
        wrong += compare_items(square, &terrain, items, &shaded, &got)
            + compare_world(decorated, items, &got);
    }
    if options.runs > 1 {
        time(&mut decorator, &batch, options.runs);
    }
    wrong
}

fn cell(square: &Square, [x, y, z]: [i32; 3]) -> u32 {
    let slot = square
        .slot(ChunkPos::new(x >> 4, z >> 4))
        .expect("in the region");
    slot as u32 * CHUNK_CELLS + ((y + 64) << 8 | (z & 15) << 4 | (x & 15)) as u32
}
fn describe(item: &ItemRecord) -> String {
    format!(
        "{} of chunk {} {}, step {} index {}",
        item.name, item.center.x, item.center.z, item.step, item.index
    )
}

/// An event as both sides say it: type (`world.glsl`'s), position, value.
type Event = (u32, [i32; 3], u32);

fn recorded(event: &DecorEvent) -> Option<Event> {
    match event {
        DecorEvent::PostProcess(pos) => Some((0, *pos, 0)),
        DecorEvent::BlockTick(t) => Some((1, [t.pos.x, t.pos.y, t.pos.z], t.kind.0)),
        DecorEvent::FluidTick(t) => Some((2, [t.pos.x, t.pos.y, t.pos.z], t.kind.0)),
        _ => None,
    }
}

/// How many shader items changed or asked for something else than on the CPU; names the first.
fn compare_items(
    square: &Square,
    terrain: &[ProtoChunk],
    items: &[ItemRecord],
    shaded: &[bool],
    got: &Decorated,
) -> usize {
    // A tick already scheduled at a position is not scheduled again.
    let mut ticks: HashSet<Event> = terrain
        .iter()
        .flat_map(|c| {
            let block = c.terrain.block_ticks().pack(0).iter();
            let fluid = c.terrain.fluid_ticks().pack(0).iter();
            block
                .map(|t| (1, [t.pos.x, t.pos.y, t.pos.z], t.kind.0))
                .chain(fluid.map(|t| (2, [t.pos.x, t.pos.y, t.pos.z], t.kind.0)))
        })
        .collect();
    let mut wrong = 0;
    for (i, item) in items.iter().enumerate() {
        if !shaded[i] {
            ticks.extend(item.events.iter().filter_map(recorded).filter(|e| e.0 != 0));
            continue;
        }
        let slot = |pos: [i32; 3]| cell(square, pos) / CHUNK_CELLS;
        let mut writes: Vec<(u32, u32)> = item
            .writes
            .iter()
            .map(|w| (cell(square, w.pos), w.state.0))
            .collect();
        let mut theirs = got.writes[i].clone();
        // The record has a chunk's changes together.
        writes.sort_by_key(|w| w.0 / CHUNK_CELLS);
        theirs.sort_by_key(|w| w.0 / CHUNK_CELLS);
        let mut events: Vec<Event> = item.events.iter().filter_map(recorded).collect();
        let mut asked: Vec<Event> = got.events[i]
            .iter()
            .copied()
            .filter(|&e| e.0 == 0 || ticks.insert(e))
            .collect();
        events.sort_by_key(|e| (slot(e.1), e.0));
        asked.sort_by_key(|e| (slot(e.1), e.0));
        if writes != theirs || events != asked {
            if wrong == 0 {
                println!(
                    "{}:\n  writes {writes:?}\n  GPU    {theirs:?}\n  events {events:?}\n  GPU    {asked:?}",
                    describe(item)
                );
            }
            wrong += 1;
        }
    }
    println!("{wrong} items differ");
    wrong
}

/// How many chunks end up with other blocks or heightmaps than on the CPU; names the first block.
fn compare_world(decorated: &[ProtoChunk], items: &[ItemRecord], got: &Decorated) -> usize {
    let mut wrong = 0;
    for (slot, chunk) in decorated.iter().enumerate() {
        let pos = chunk.position();
        let cells = slot * CHUNK_CELLS as usize..(slot + 1) * CHUNK_CELLS as usize;
        let block = cells.clone().find_map(|at| {
            let inside = at - cells.start;
            let p = [
                pos.x * 16 + (inside & 15) as i32,
                (inside >> 8) as i32 - 64,
                pos.z * 16 + (inside >> 4 & 15) as i32,
            ];
            let state = chunk.terrain.block(p[0], p[1], p[2]).0;
            (state != u32::from(got.blocks[at])).then_some((p, state, got.blocks[at]))
        });
        let height = HeightmapType::ALL.into_iter().find_map(|kind| {
            let map = chunk.terrain.heightmap(kind).expect("a heightmap");
            (0..256).find_map(|column| {
                let cpu = map
                    .first_available(column & 15, column >> 4)
                    .expect("a column");
                let gpu = got.heights[(slot * 6 + kind as usize) * 256 + column as usize];
                (cpu != gpu).then_some((kind, column & 15, column >> 4, cpu, gpu))
            })
        });
        if block.is_none() && height.is_none() {
            continue;
        }
        if wrong == 0 {
            if let Some((p, cpu, gpu)) = block {
                println!(
                    "chunk {} {}: block at {p:?} is {gpu}, the CPU's {cpu}",
                    pos.x, pos.z
                );
                if let Some(item) = items.iter().rfind(|i| i.writes.iter().any(|w| w.pos == p)) {
                    println!("last written by {}", describe(item));
                }
            }
            if let Some((kind, x, z, cpu, gpu)) = height {
                println!(
                    "chunk {} {}: {kind:?} at column {x} {z} is {gpu}, the CPU's {cpu}",
                    pos.x, pos.z
                );
            }
        }
        wrong += 1;
    }
    println!("{wrong} chunks differ");
    wrong
}
