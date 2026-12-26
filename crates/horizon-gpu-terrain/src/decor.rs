//! Decoration on the GPU (`shaders/decor`): the blocks stay in an atlas in video memory, and each
//! item, one placed feature of one chunk, runs as a shader against it. Kinds without a shader are
//! replayed from what the CPU did. Not in the game yet: `examples/gpu_decorate_check` runs it.
use crate::Error;
use horizon_core::{position::ChunkPos, random::XoroshiroRandom};
use horizon_gpu_compute::{Gpu, Groups, Kit, Memory, Program, Step};
use horizon_world::{
    heightmap::HeightmapType,
    registry::BlockStateId,
    worldgen::{
        anchor::WorldGenerationContext,
        feature_graph::{FeatureDefinition, PlacedFeatureDefinition},
        generator::{OverworldGenerator, ProtoChunk, decor::DecorParts},
        height_provider::HeightProvider,
        placement::PlacementModifier,
        terrain::BlockWrite,
        value_provider::IntProvider,
    },
};
use std::{collections::HashMap, path::Path, sync::atomic::Ordering::Relaxed};

const CHUNK_CELLS: usize = 98_304;
const SECTIONS: usize = 24;
const MIN_Y: i32 = -64;
const KIND_REPLAY: u32 = 0;
const KIND_SPRING: u32 = 1;
const KIND_SYNTHETIC: u32 = 2;
const KINDS: usize = 3;
const EVENT_WORDS: usize = 5;
const ITEM_WORDS: usize = 14;
const CENTRE_WORDS: usize = 8;
/// Items a serial dispatch runs at most, weighed by their log entries, to stay well under 50 ms.
const DISPATCH: usize = 40_000;
/// Rounds recorded: one with nothing to run dispatches next to nothing.
const ROUNDS: usize = 32;
/// Words of `rounds.glsl`'s `Args` before its history.
const ARGS_WORDS: usize = 23;

macro_rules! shaders {
    ($($name:literal),*) => {
        [$(($name, include_bytes!(concat!("../shaders/decor/spv/", $name, ".spv")).as_slice())),*]
    };
}
const SERIAL: [(&str, &[u8]); 1] = shaders!["serial"];
const ROUNDS_SHADERS: [(&str, &[u8]); 9] = shaders![
    "rounds_args",
    "spring",
    "synthetic",
    "rounds_clear",
    "rounds_build",
    "rounds_diff",
    "rounds_mark",
    "rounds_apply",
    "rounds_probe"
];
/// Every buffer by its binding (`world.glsl`).
const BIND: [&str; 30] = [
    "level",
    "atlas",
    "counts",
    "heights",
    "biomes",
    "full",
    "facts",
    "sets",
    "items",
    "centres",
    "log",
    "log_counts",
    "events",
    "event_counts",
    "failed",
    "modifiers",
    "features",
    "allowed",
    "springs",
    // The serial backend's end here.
    "reads",
    "read_counts",
    "halves",
    "lists",
    "args",
    "keys",
    "chains",
    "next",
    "cubes",
    "filled",
    "columns",
];
const SERIAL_BINDS: usize = 19;

/// How the items run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    /// One invocation, one item after the other.
    Serial,
    /// All at once, again and again until none reads what another changed since.
    Rounds,
}

/// What the shaders know of a level.
pub struct Tables {
    facts: Vec<u32>,
    sets: Vec<u32>,
    set_words: u32,
    modifiers: Vec<[u32; 5]>,
    /// By identity: first modifier, modifiers, kind, configuration.
    features: Vec<[u32; 4]>,
    allowed: Vec<u32>,
    biome_words: u32,
    springs: Vec<[u32; 7]>,
    /// The most often a feature's chain can run it.
    attempts: Vec<u32>,
    air: [u32; 3],
    biome_seed: i64,
    feature_seed: i64,
    states: usize,
}

struct Builder<'a> {
    parts: &'a DecorParts<'a>,
    context: WorldGenerationContext,
    tables: Tables,
}
impl Builder<'_> {
    fn set(&mut self, states: impl Iterator<Item = BlockStateId>) -> u32 {
        let words = self.tables.set_words as usize;
        let mut set = vec![0; words];
        for state in states {
            set[state.0 as usize / 32] |= 1 << (state.0 % 32);
        }
        let id = self.tables.sets.len() / words;
        self.tables.sets.extend(set);
        id as u32
    }
    /// A modifier's words and how many copies it can send on; `None` without a shader.
    fn modifier(&self, modifier: &PlacementModifier) -> Option<([u32; 5], u32)> {
        let words = |kind: u32, a: i32, b: i32, c: i32, d: i32| {
            [kind, a as u32, b as u32, c as u32, d as u32]
        };
        Some(match modifier {
            PlacementModifier::Count(count) => {
                let (min, max) = match count {
                    IntProvider::Constant(value) => (*value, *value),
                    IntProvider::Uniform { min, max } => (*min, *max),
                    _ => return None,
                };
                (words(0, min, max, 0, 0), u32::try_from(max).ok()?)
            }
            PlacementModifier::Rarity(chance) => (words(1, *chance, 0, 0, 0), 1),
            PlacementModifier::InSquare => (words(2, 0, 0, 0, 0), 1),
            PlacementModifier::HeightRange(height) => {
                let at = |anchor: &horizon_world::worldgen::anchor::VerticalAnchor| {
                    anchor.resolve(self.context)
                };
                let (provider, min, max, extra) = match height {
                    HeightProvider::Constant(value) => (0, at(value), at(value), 0),
                    HeightProvider::Uniform { min, max } => (1, at(min), at(max), 0),
                    HeightProvider::Trapezoid { min, max, plateau } => {
                        (2, at(min), at(max), *plateau)
                    }
                    HeightProvider::BiasedToBottom { min, max, inner } => {
                        (3, at(min), at(max), *inner)
                    }
                    HeightProvider::VeryBiasedToBottom { min, max, inner } => {
                        (4, at(min), at(max), *inner)
                    }
                    HeightProvider::Weighted(_) => return None,
                };
                (words(3, provider, min, max, extra), 1)
            }
            PlacementModifier::Biome => (words(4, 0, 0, 0, 0), 1),
            _ => return None,
        })
    }
    /// A feature's row: its chain and configuration, or left for the CPU.
    fn feature(&mut self, placed: &PlacedFeatureDefinition) -> Option<([u32; 4], u32)> {
        let modifiers: Vec<_> = placed
            .placement
            .iter()
            .map(|m| self.modifier(m))
            .collect::<Option<_>>()?;
        // `CHAIN` in placement.glsl.
        if modifiers.len() > 8 {
            return None;
        }
        let (kind, config) = match &*placed.feature {
            FeatureDefinition::Spring(spring) => {
                let rule = spring.rule();
                let valid = self.set(rule.valid.iter().copied());
                let air = self.set(rule.air.into_iter());
                self.tables.springs.push([
                    rule.state.0,
                    rule.fluid.tick_type_id(),
                    u32::from(rule.requires_below),
                    rule.rocks as u32,
                    rule.holes as u32,
                    valid,
                    air,
                ]);
                (KIND_SPRING, self.tables.springs.len() as u32 - 1)
            }
            _ => return None,
        };
        let first = self.tables.modifiers.len() as u32;
        let attempts = modifiers.iter().map(|m| m.1).product();
        self.tables.modifiers.extend(modifiers.iter().map(|m| m.0));
        Some(([first, modifiers.len() as u32, kind, config], attempts))
    }
}
impl Tables {
    pub fn new(parts: &DecorParts<'_>) -> Result<Self, Error> {
        if parts.states > usize::from(u16::MAX) {
            return Err("more block states than the atlas holds".into());
        }
        let air = [parts.air, parts.cave_air, parts.void_air].map(|s| s.0);
        let facts = (0..parts.states as u32)
            .map(|id| {
                let id = BlockStateId(id);
                let maps = parts.heightmaps(id);
                let mut bits = (0..maps.len()).fold(0, |bits, i| bits | u32::from(maps[i]) << i);
                bits |= u32::from(parts.postprocess_self.contains(&id)) << 8;
                bits |= u32::from(parts.postprocess_above.contains(&id)) << 9;
                bits
            })
            .collect();
        let biome_words = parts.features.len().div_ceil(32).max(1);
        let mut allowed = vec![0; parts.biome_features.len() * biome_words];
        for (biome, bits) in parts.biome_features.iter().enumerate() {
            for (i, &word) in bits.iter().enumerate() {
                for (half, value) in [word as u32, (word >> 32) as u32].into_iter().enumerate() {
                    if value != 0 {
                        allowed[biome * biome_words + i * 2 + half] = value;
                    }
                }
            }
        }
        let mut builder = Builder {
            parts,
            context: WorldGenerationContext::new(MIN_Y, 384, 63),
            tables: Self {
                facts,
                sets: Vec::new(),
                set_words: (parts.states.div_ceil(32)) as u32,
                modifiers: Vec::new(),
                features: Vec::new(),
                allowed,
                biome_words: biome_words as u32,
                springs: Vec::new(),
                attempts: Vec::new(),
                air,
                biome_seed: parts.biome_seed,
                feature_seed: parts.feature_seed,
                states: parts.states,
            },
        };
        for feature in &builder.parts.features {
            let (row, attempts) = feature
                .and_then(|f| builder.feature(f))
                .unwrap_or(([0, 0, KIND_REPLAY, 0], 0));
            builder.tables.features.push(row);
            builder.tables.attempts.push(attempts);
        }
        Ok(builder.tables)
    }
    /// Whether a shader runs the feature.
    pub fn runs(&self, identity: u32) -> bool {
        self.features
            .get(identity as usize)
            .is_some_and(|f| f[2] != KIND_REPLAY)
    }
    pub fn states(&self) -> usize {
        self.states
    }
}

/// An item of the batch, in decoration order.
pub struct Item<'a> {
    pub centre: ChunkPos,
    pub step: u32,
    pub index: u32,
    pub work: Work<'a>,
}
pub enum Work<'a> {
    /// The feature of this identity, in its shader.
    Feature(u32),
    /// These changes, as they were made.
    Replay(&'a [BlockWrite]),
    /// Not a feature: an item with a tree's cost that puts this block (`synthetic.glsl`).
    Synthetic(BlockStateId),
}

/// A square of chunks and the items that change it, packed for the shaders.
pub struct Batch {
    backend: Backend,
    /// Rounds only: also time the four sorts of read of `rounds_probe.comp`, the last four passes.
    pub probe: bool,
    leaves: u32,
    /// Shader items of each kind, and replayed items.
    shaded: [Vec<u32>; KINDS],
    replayed: Vec<u32>,
    replayed_writes: u32,
    shaded_room: u32,
    reads_room: u32,
    area: [i32; 2],
    width: i32,
    atlas: Vec<u32>,
    counts: Vec<u32>,
    heights: Vec<u32>,
    biomes: Vec<u32>,
    items: Vec<u32>,
    centres: Vec<u32>,
    log: Vec<u32>,
    log_counts: Vec<u32>,
    log_room: u32,
    events_room: u32,
    /// Ranges of items small enough for one serial dispatch.
    dispatches: Vec<[u32; 2]>,
    weight: usize,
}

impl Batch {
    /// The atlas of `chunks`, row by row from the one at `area`, `width` wide.
    pub fn new(
        backend: Backend,
        tables: &Tables,
        area: ChunkPos,
        width: i32,
        chunks: &[ProtoChunk],
    ) -> Result<Self, Error> {
        if chunks.len() != (width * width) as usize {
            return Err("the atlas is a square of chunks".into());
        }
        let mut atlas = vec![0; chunks.len() * CHUNK_CELLS / 2];
        let mut counts = vec![0; chunks.len() * SECTIONS];
        let mut heights = vec![0; chunks.len() * 6 * 256];
        let mut biomes = vec![0; chunks.len() * 768];
        for (slot, chunk) in chunks.iter().enumerate() {
            let pos = chunk.position();
            let terrain = &chunk.terrain;
            for cell in 0..CHUNK_CELLS {
                let (x, z, y) = (cell & 15, cell >> 4 & 15, cell >> 8);
                let state = terrain.block(x as i32, MIN_Y + y as i32, z as i32).0;
                let at = slot * CHUNK_CELLS + cell;
                atlas[at / 2] |= state << (at % 2 * 16);
                if tables.facts[state as usize] & 1 << HeightmapType::WorldSurface as u32 != 0 {
                    counts[slot * SECTIONS + (y >> 4)] += 1;
                }
            }
            for kind in HeightmapType::ALL {
                let map = terrain
                    .heightmap(kind)
                    .ok_or("a chunk without a heightmap")?;
                for column in 0..256 {
                    let first = map.first_available(column as i32 & 15, column as i32 >> 4)?;
                    heights[(slot * 6 + kind as usize) * 256 + column] = first as u32;
                }
            }
            for quart in 0..1536 {
                let (x, z, y) = (quart & 3, quart >> 2 & 3, quart as i32 >> 4);
                let biome = chunk.biomes().noise_biome([
                    pos.x * 4 + x as i32,
                    y - 16,
                    pos.z * 4 + z as i32,
                ]);
                biomes[slot * 768 + quart / 2] |= biome.0 << (quart % 2 * 16);
            }
        }
        Ok(Self {
            backend,
            probe: false,
            leaves: 0,
            shaded: Default::default(),
            replayed: Vec::new(),
            replayed_writes: 0,
            shaded_room: 0,
            reads_room: 0,
            area: [area.x, area.z],
            width,
            atlas,
            counts,
            heights,
            biomes,
            items: Vec::new(),
            centres: Vec::new(),
            log: Vec::new(),
            log_counts: Vec::new(),
            log_room: 0,
            events_room: 0,
            dispatches: Vec::new(),
            weight: 0,
        })
    }
    fn cell(&self, [x, y, z]: [i32; 3]) -> u32 {
        let chunk = ((z >> 4) - self.area[1]) * self.width + (x >> 4) - self.area[0];
        chunk as u32 * CHUNK_CELLS as u32 + ((y - MIN_Y) << 8 | (z & 15) << 4 | (x & 15)) as u32
    }
    pub fn items(&self) -> usize {
        self.items.len() / ITEM_WORDS
    }
    /// Adds the items, which are in decoration order, those of one centre together.
    pub fn add(
        &mut self,
        tables: &Tables,
        generator: &OverworldGenerator,
        items: &[Item<'_>],
    ) -> Result<(), Error> {
        let mut centres: HashMap<ChunkPos, u32> = HashMap::new();
        let rounds = self.backend == Backend::Rounds;
        for item in items {
            let index = self.items() as u32;
            let next = centres.len() as u32;
            let slot = *centres.entry(item.centre).or_insert(next);
            if slot == next {
                let mut random = generator.region_random(item.centre);
                let random = random
                    .as_any()
                    .downcast_mut::<XoroshiroRandom>()
                    .ok_or("the region's random is not Xoroshiro")?;
                let (lo, hi) = random.state_words();
                self.centres
                    .extend([lo as u32, (lo >> 32) as u32, hi as u32, (hi >> 32) as u32]);
                self.centres.extend([0; CENTRE_WORDS - 4]);
            }
            let origin = [item.centre.x.wrapping_shl(4), item.centre.z.wrapping_shl(4)];
            let mut random = horizon_core::random::WorldgenRandom::new(XoroshiroRandom::new(0));
            let seed = random.set_decoration_seed(tables.feature_seed, origin[0], origin[1]);
            let seed = seed
                .wrapping_add(i64::from(item.index))
                .wrapping_add(i64::from(item.step.wrapping_mul(10_000) as i32));
            // What it may change, ask for and read; `entries` are the changes it already has.
            let (kind, identity, log_room, events_room, reads_room, entries) = match item.work {
                Work::Feature(identity) => {
                    if !tables.runs(identity) {
                        return Err("a feature without a shader".into());
                    }
                    let room = tables.attempts[identity as usize];
                    let kind = tables.features[identity as usize][2];
                    (kind, identity, room, room, room * 8 + 16, 0)
                }
                Work::Synthetic(leaves) => {
                    self.leaves = leaves.0;
                    (KIND_SYNTHETIC, u32::MAX, 250, 250, 1200, 0)
                }
                Work::Replay(writes) => {
                    for write in writes {
                        self.log.extend([
                            self.cell(write.pos),
                            write.state.0 | u32::from(write.raw) << 16,
                        ]);
                    }
                    let n = writes.len() as u32;
                    (KIND_REPLAY, u32::MAX, n, 0, 0, n)
                }
            };
            self.items.extend([
                seed as u32,
                (seed >> 32) as u32,
                item.centre.x as u32,
                item.centre.z as u32,
                slot,
                identity,
                kind,
                tables.features.get(identity as usize).map_or(0, |f| f[3]),
                self.log_room,
                log_room,
                self.events_room,
                events_room,
                self.reads_room,
                reads_room,
            ]);
            // A shader item's rounds keep this run's changes beside the last one's.
            let halves = if rounds && kind != KIND_REPLAY { 2 } else { 1 };
            self.log
                .resize((self.log_room + log_room * halves) as usize * 2, 0);
            self.log_counts.push(entries);
            if rounds {
                self.log_counts.push(0);
                self.reads_room += reads_room;
            }
            self.log_room += log_room * halves;
            self.events_room += events_room * halves;
            if kind == KIND_REPLAY {
                self.replayed.push(index);
                self.replayed_writes += entries;
            } else {
                self.shaded[kind as usize].push(index);
                self.shaded_room += log_room;
            }
            // A feature costs about as much as 200 replayed changes.
            let weight = match kind {
                KIND_REPLAY => entries as usize,
                KIND_SYNTHETIC => 2000,
                _ => 200,
            };
            match self.dispatches.last_mut() {
                Some(last) if self.weight + weight <= DISPATCH => {
                    last[1] += 1;
                    self.weight += weight;
                }
                _ => {
                    self.dispatches.push([index, 1]);
                    self.weight = weight;
                }
            }
        }
        Ok(())
    }
}

/// Dispatches of the read probe: invocations of 256 reads each.
pub const PROBE_READS: u32 = 1024 * 64 * 256;

/// What the shaders made of a batch.
pub struct Decorated {
    /// The atlas afterwards, a state a cell.
    pub blocks: Vec<u16>,
    pub heights: Vec<i32>,
    /// Each item's changes: cell and new state.
    pub writes: Vec<Vec<(u32, u32)>>,
    /// Each item's requests: type, position, value.
    pub events: Vec<Vec<(u32, [i32; 3], u32)>>,
    /// `world.glsl`'s `FAILED_*`; 16: the rounds did not reach a fixed point.
    pub failed: u32,
    /// The GPU's time for the items alone.
    pub ms: f64,
    /// Rounds only: the time before the first round, each recorded round's, then the writing's.
    pub passes: Vec<f64>,
    /// Rounds only: the items each round ran, up to the last that ran any.
    pub rounds: Vec<u32>,
}

/// The shaders, ready for batches.
pub struct Decorator {
    kit: Kit,
    tables: Tables,
}

impl Decorator {
    /// Opens the kit for one batch: its buffers are exactly as large as that needs.
    pub fn open(folder: &Path, tables: Tables, batch: &Batch) -> Result<Self, Error> {
        let words = |values: &[u32]| values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let size = |values: &[u32]| (values.len() as u64 * 4).max(16);
        let rounds = batch.backend == Backend::Rounds;
        let chunks = (batch.width * batch.width) as u32;
        let items = batch.items() as u32;
        let shaded: u32 = batch.shaded.iter().map(|k| k.len() as u32).sum();
        let replayed = batch.replayed.len() as u32;
        let table = |entries: u32| (entries * 2).next_power_of_two().max(16);
        let (fixed, moving) = (table(batch.replayed_writes), table(batch.shaded_room));
        let level: Vec<u32> = [
            batch.area[0] as u32,
            batch.area[1] as u32,
            batch.width as u32,
        ]
        .into_iter()
        .chain(tables.air)
        .chain([
            tables.biome_seed as u32,
            (tables.biome_seed >> 32) as u32,
            tables.set_words,
            tables.biome_words,
            items,
            chunks,
            shaded,
            replayed,
            fixed - 1,
            moving - 1,
            batch.leaves,
        ])
        .collect();
        let full = vec![0; chunks as usize / 32 + 1];
        let bytes = |n: u32| (u64::from(n) * 4).max(16);
        let events = bytes(batch.events_room * EVENT_WORDS as u32);
        let flat = |v: &[[u32; 5]]| v.iter().flatten().copied().collect::<Vec<_>>();
        let mut buffers = vec![
            ("level", Memory::Table(words(&level))),
            ("full", Memory::Table(words(&full))),
            ("facts", Memory::Table(words(&tables.facts))),
            ("sets", Memory::Table(words(&tables.sets))),
            ("biomes", Memory::Table(words(&batch.biomes))),
            ("items", Memory::Table(words(&batch.items))),
            ("modifiers", Memory::Table(words(&flat(&tables.modifiers)))),
            ("features", Memory::Table(words(&tables.features.concat()))),
            ("allowed", Memory::Table(words(&tables.allowed))),
            ("springs", Memory::Table(words(&tables.springs.concat()))),
            ("events", Memory::Gpu(events)),
            ("event_counts", Memory::Gpu(size(&batch.log_counts))),
            ("failed", Memory::Gpu(16)),
        ];
        let mut inputs = vec![
            ("atlas", size(&batch.atlas)),
            ("counts", size(&batch.counts)),
            ("heights", size(&batch.heights)),
            ("centres", size(&batch.centres)),
            ("log", size(&batch.log)),
            ("log_counts", size(&batch.log_counts)),
        ];
        let mut outputs = vec![
            ("atlas", "atlas_out", size(&batch.atlas)),
            ("counts", "counts_out", size(&batch.counts)),
            ("heights", "heights_out", size(&batch.heights)),
            ("log", "log_out", size(&batch.log)),
            ("log_counts", "log_counts_out", size(&batch.log_counts)),
            ("events", "events_out", events),
            ("event_counts", "event_counts_out", size(&batch.log_counts)),
            ("failed", "failed_out", 16),
        ];
        let mut steps = vec![Step::Fill("event_counts", 0), Step::Fill("failed", 0)];
        let run = |shader, first: u32, count: u32, groups| Step::Run {
            shader,
            push: vec![first, count, 0, 0],
            groups,
        };
        let direct = |n: u32| Groups::Direct([n, 1, 1]);
        if rounds {
            buffers.extend([
                ("reads", Memory::Gpu(bytes(batch.reads_room))),
                ("read_counts", Memory::Gpu(bytes(items))),
                ("halves", Memory::Gpu(bytes(items))),
                ("keys", Memory::Gpu(bytes(fixed + moving))),
                ("chains", Memory::Gpu(bytes(fixed + moving))),
                ("next", Memory::Gpu(bytes(batch.log_room))),
                ("cubes", Memory::Gpu(bytes(chunks * 1536 * 3))),
                ("filled", Memory::Gpu(bytes(chunks * SECTIONS as u32 * 3))),
                ("columns", Memory::Gpu(bytes(chunks * 256 * 3))),
            ]);
            inputs.extend([
                ("lists", bytes(items * (KINDS as u32 + 1))),
                ("args", bytes((ARGS_WORDS + ROUNDS) as u32)),
            ]);
            outputs.extend([
                ("halves", "halves_out", bytes(items)),
                ("args", "args_out", bytes((ARGS_WORDS + ROUNDS) as u32)),
            ]);
            let most = (chunks * 1536).max(fixed).max(moving);
            let indirect = |word: u32| Groups::Indirect("args", word);
            steps.extend([
                Step::Fill("halves", 0),
                Step::Fill("read_counts", 0),
                Step::Time,
                run("rounds_clear", 0, 0, direct(most.div_ceil(256))),
                run("rounds_build", 0, 0, direct(replayed.div_ceil(32))),
                Step::Time,
            ]);
            for round in 0..ROUNDS as u32 {
                steps.extend([
                    run("rounds_args", round, 0, direct(1)),
                    run("spring", 0, 0, indirect(4 * KIND_SPRING)),
                    run("synthetic", 0, 0, indirect(4 * KIND_SYNTHETIC)),
                    run("rounds_clear", 1, 0, indirect(16)),
                    run("rounds_diff", KIND_SPRING, 0, indirect(4 * KIND_SPRING)),
                    run(
                        "rounds_diff",
                        KIND_SYNTHETIC,
                        0,
                        indirect(4 * KIND_SYNTHETIC),
                    ),
                    run("rounds_build", 1, 0, indirect(12)),
                    run("rounds_mark", 0, 0, indirect(12)),
                    Step::Time,
                ]);
            }
            steps.extend([
                run("rounds_args", 0, 1, direct(1)),
                run("rounds_apply", 0, 0, direct(items.div_ceil(32))),
                run("rounds_apply", 1, 0, direct((chunks * 256).div_ceil(32))),
                Step::Time,
            ]);
            if batch.probe && replayed > 0 {
                for mode in 0..4 {
                    steps.extend([
                        run(
                            "rounds_probe",
                            mode,
                            replayed,
                            direct(PROBE_READS / 64 / 256),
                        ),
                        Step::Time,
                    ]);
                }
            }
        } else {
            steps.push(Step::Time);
            steps.extend(
                (batch.dispatches.iter())
                    .map(|&[first, count]| run("serial", first, count, direct(1))),
            );
            steps.push(Step::Time);
        }
        buffers.extend(inputs.into_iter().map(|(n, size)| (n, Memory::Input(size))));
        buffers.extend(
            outputs
                .iter()
                .map(|&(_, n, size)| (n, Memory::Output(size))),
        );
        steps.extend(outputs.iter().map(|&(from, to, _)| Step::Copy(from, to)));
        let shaders: &[(&str, &[u8])] = if rounds { &ROUNDS_SHADERS } else { &SERIAL };
        let binds = if rounds { BIND.len() } else { SERIAL_BINDS };
        let program = Program {
            shaders: shaders
                .iter()
                .map(|&(name, bytes)| {
                    let words = bytes.as_chunks::<4>().0.iter();
                    let words = words.map(|&w| u32::from_le_bytes(w));
                    (name, words.collect())
                })
                .collect(),
            buffers,
            bind: BIND[..binds].to_vec(),
            steps,
            frames: 1,
        };
        let gpu = Gpu::get(folder)?;
        let kit = Kit::open(&gpu, program)?;
        Ok(Self { kit, tables })
    }
    pub fn tables(&self) -> &Tables {
        &self.tables
    }
    /// Runs the batch the kit was opened for.
    pub fn run(&mut self, batch: &Batch) -> Result<Decorated, Error> {
        let frame = self.kit.wake()?.into_iter().next().ok_or("no frame")?;
        let rounds = batch.backend == Backend::Rounds;
        let mut inputs = vec![
            ("atlas", &batch.atlas),
            ("counts", &batch.counts),
            ("heights", &batch.heights),
            ("centres", &batch.centres),
            ("log", &batch.log),
            ("log_counts", &batch.log_counts),
        ];
        // The first round runs every shader item.
        let mut lists = vec![0; batch.items() * (KINDS + 1)];
        let mut args = vec![0; ARGS_WORDS + ROUNDS];
        let mut at = batch.items() * KINDS;
        for (kind, items) in batch.shaded.iter().enumerate() {
            lists[kind * batch.items()..][..items.len()].copy_from_slice(items);
            args[20 + kind] = items.len() as u32;
            lists[at..at + items.len()].copy_from_slice(items);
            at += items.len();
        }
        lists[at..at + batch.replayed.len()].copy_from_slice(&batch.replayed);
        if rounds {
            inputs.extend([("lists", &lists), ("args", &args)]);
        }
        let mut used = Vec::new();
        for (name, values) in inputs {
            for (to, &from) in frame.words(name).iter().zip(values) {
                to.store(from, Relaxed);
            }
            used.push((name, values.len() as u64 * 4));
        }
        self.kit.run(&frame, &used)?;
        let read = |name: &str, len: usize| -> Vec<u32> {
            frame.words(name)[..len]
                .iter()
                .map(|w| w.load(Relaxed))
                .collect()
        };
        let atlas = read("atlas_out", batch.atlas.len());
        let counts = read("counts_out", batch.counts.len());
        let log = read("log_out", batch.log.len());
        let log_counts = read("log_counts_out", batch.log_counts.len());
        let event_counts = read("event_counts_out", batch.log_counts.len());
        let events = read("events_out", batch.events_room as usize * EVENT_WORDS);
        let halves = if rounds {
            read("halves_out", batch.items())
        } else {
            vec![0; batch.items()]
        };
        // An item's count, and where its changes and requests start.
        let item = |i: usize| {
            let words = &batch.items[i * ITEM_WORDS..][..ITEM_WORDS];
            let half = halves[i] as usize;
            (
                if rounds { i * 2 + half } else { i },
                words[8] as usize + half * words[9] as usize,
                words[10] as usize + half * words[11] as usize,
            )
        };
        let mut failed = read("failed_out", 1)[0];
        // The serial backend has live section counts; the rounds take a section with blocks to keep some.
        if rounds
            && counts
                .iter()
                .zip(&batch.counts)
                .any(|(&now, &was)| now == 0 && was != 0)
        {
            failed |= 8;
        }
        let times = self.kit.times();
        let probes = if batch.probe && rounds && !batch.replayed.is_empty() {
            4
        } else {
            0
        };
        let history = if rounds {
            let mut history = read("args_out", args.len()).split_off(ARGS_WORDS);
            let ran = history.iter().rposition(|&n| n != 0).map_or(0, |i| i + 1);
            history.truncate(ran);
            history
        } else {
            Vec::new()
        };
        Ok(Decorated {
            blocks: atlas
                .iter()
                .flat_map(|&w| [w as u16, (w >> 16) as u16])
                .collect(),
            heights: read("heights_out", batch.heights.len())
                .into_iter()
                .map(|v| v as i32)
                .collect(),
            writes: (0..batch.items())
                .map(|i| {
                    let (count, first, _) = item(i);
                    log[first * 2..(first + log_counts[count] as usize) * 2]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|w| (w[0], w[1] & 0xffff))
                        .collect()
                })
                .collect(),
            events: (0..batch.items())
                .map(|i| {
                    let (count, _, first) = item(i);
                    events[first * EVENT_WORDS..][..event_counts[count] as usize * EVENT_WORDS]
                        .as_chunks::<EVENT_WORDS>()
                        .0
                        .iter()
                        .map(|w| (w[0], [w[1] as i32, w[2] as i32, w[3] as i32], w[4]))
                        .collect()
                })
                .collect(),
            failed,
            ms: times.iter().take(times.len() - probes).sum(),
            passes: if rounds { times } else { Vec::new() },
            rounds: history,
        })
    }
}
