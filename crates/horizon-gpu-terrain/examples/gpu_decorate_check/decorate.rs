//! The CPU's side: a square of terrain, its decoration in vanilla's order, the replay of a record
//! and the comparison.
use horizon_core::{nbt::Tag, position::ChunkPos};
use horizon_world::{
    DATA_VERSION,
    registry::BlockRegistry,
    worldgen::{
        decor_record::{DecorEvent, ItemRecord},
        decoration_order::DecorationOrder,
        generator::{GeneratorData, OverworldGenerator, ProtoChunk},
        terrain::PreLightChunkStage,
    },
};
use serde_json::Value;
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

fn tag(value: &Value) -> Tag {
    match value {
        Value::String(value) => Tag::String(value.as_str().into()),
        Value::Number(value) => Tag::Int(value.as_i64().expect("an int") as i32),
        Value::Bool(value) => Tag::Byte(i8::from(*value)),
        Value::Object(values) => Tag::compound(values.iter().map(|(k, v)| (k.as_str(), tag(v)))),
        _ => panic!("invalid registry metadata"),
    }
}
fn registry(resources: &Path) -> &'static BlockRegistry {
    let facts = std::fs::read_to_string(resources.join("facts.json")).expect("facts.json");
    let facts: Value = serde_json::from_str(&facts).expect("facts.json");
    let states = facts["states"].as_array().expect("its states");
    let registry = BlockRegistry::from_nbt(&Tag::compound([
        ("DataVersion", Tag::Int(DATA_VERSION)),
        (
            "states",
            Tag::List(states.iter().map(|v| tag(&v[4])).collect()),
        ),
        ("defaults", tag(&facts["defaults"])),
    ]));
    Box::leak(Box::new(registry.expect("a block registry")))
}

/// The chunks decorated, `side` by `side` from `corner`, and the ring around them their items
/// read and write.
pub struct Square {
    pub corner: [i32; 2],
    pub side: i32,
}
impl Square {
    pub fn new(corner: [i32; 2], side: i32) -> Self {
        Self { corner, side }
    }
    /// Chunks of the region along X and Z.
    pub fn width(&self) -> i32 {
        self.side + 2
    }
    /// The region's chunks: row by row, from one before the corner.
    pub fn chunks(&self) -> Vec<ChunkPos> {
        let width = self.width();
        (0..width * width)
            .map(|i| {
                ChunkPos::new(
                    self.corner[0] - 1 + i % width,
                    self.corner[1] - 1 + i / width,
                )
            })
            .collect()
    }
    /// A chunk's place in the region.
    pub fn slot(&self, pos: ChunkPos) -> Option<usize> {
        let (x, z) = (pos.x - self.corner[0] + 1, pos.z - self.corner[1] + 1);
        (x >= 0 && x < self.width() && z >= 0 && z < self.width())
            .then(|| (z * self.width() + x) as usize)
    }
    /// The decorated chunks in the order vanilla decorates them around a player in the middle.
    pub fn centres(&self) -> Vec<ChunkPos> {
        let [x0, z0] = self.corner;
        let mut order = DecorationOrder::default();
        let middle = (x0 + self.side / 2, z0 + self.side / 2);
        order.reassign(middle, self.side, |_, _| false);
        let mut centres: Vec<(u64, ChunkPos)> = (z0..z0 + self.side)
            .flat_map(|z| (x0..x0 + self.side).map(move |x| (x, z)))
            .map(|(x, z)| (order.rank_or_append(x, z), ChunkPos::new(x, z)))
            .collect();
        centres.sort_unstable_by_key(|c| c.0);
        centres.into_iter().map(|c| c.1).collect()
    }
    /// How many chunks differ, naming the first item that wrote what differs.
    pub fn compare(
        &self,
        expected: &[ProtoChunk],
        got: &[ProtoChunk],
        items: &[ItemRecord],
    ) -> usize {
        let mut wrong = 0;
        for (a, b) in expected.iter().zip(got) {
            let what = a
                .first_difference(b)
                .or_else(|| {
                    differs(
                        "block ticks",
                        a.terrain.block_ticks().pack(0),
                        b.terrain.block_ticks().pack(0),
                    )
                })
                .or_else(|| {
                    differs(
                        "fluid ticks",
                        a.terrain.fluid_ticks().pack(0),
                        b.terrain.fluid_ticks().pack(0),
                    )
                })
                .or_else(|| differs("block entities", &a.block_entities, &b.block_entities))
                .or_else(|| differs("entities", &a.entities, &b.entities));
            let Some(what) = what else {
                continue;
            };
            if wrong == 0 {
                let pos = a.position();
                println!("chunk {} {}: {what}", pos.x, pos.z);
                if let Some(at) = what.strip_prefix("block at ") {
                    let at: Vec<i32> = at
                        .split(' ')
                        .map(|v| v.parse().expect("a number"))
                        .collect();
                    let item = items
                        .iter()
                        .rfind(|i| i.writes.iter().any(|w| w.pos[..] == at[..]));
                    if let Some(item) = item {
                        println!(
                            "last written by {} of chunk {} {}, step {} index {}",
                            item.name, item.center.x, item.center.z, item.step, item.index
                        );
                    }
                }
            }
            wrong += 1;
        }
        wrong
    }
}
fn differs<T: PartialEq + ?Sized>(what: &str, a: &T, b: &T) -> Option<String> {
    (a != b).then(|| what.to_owned())
}

pub struct Level {
    pub generator: OverworldGenerator,
    /// What the synthetic items put.
    pub leaves: horizon_world::registry::BlockStateId,
    pub registry: &'static BlockRegistry,
}
impl Level {
    pub fn open(resources: &str, seed: i64) -> Self {
        let resources = Path::new(resources);
        let registry = registry(resources);
        let data = GeneratorData::load(&resources.join("worldgen"), registry);
        let generator = OverworldGenerator::new(data.expect("worldgen"), seed).expect("a level");
        let leaves = registry
            .default_state("minecraft:oak_leaves")
            .expect("leaves");
        Self {
            generator,
            leaves,
            registry,
        }
    }
    /// The region's terrain, in [`Square::chunks`]' order.
    pub fn terrain(&self, square: &Square) -> Vec<ProtoChunk> {
        let positions = square.chunks();
        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let mut made: Vec<(usize, ProtoChunk)> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        let mut worker = self.generator.worker();
                        let mut made = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Relaxed);
                            let Some(&pos) = positions.get(i) else {
                                break made;
                            };
                            made.push((i, worker.generate_proto(pos).expect("a chunk")));
                        }
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().expect("a worker"))
                .collect()
        });
        made.sort_unstable_by_key(|m| m.0);
        made.into_iter().map(|m| m.1).collect()
    }
    pub fn decorate(&self, square: &Square) -> (Vec<ProtoChunk>, Vec<ItemRecord>) {
        let mut chunks: Vec<Option<ProtoChunk>> =
            self.terrain(square).into_iter().map(Some).collect();
        let mut worker = self.generator.worker();
        worker.record_decoration();
        for centre in square.centres() {
            let slots: [usize; 9] = std::array::from_fn(|i| {
                let (dx, dz) = (i as i32 % 3 - 1, i as i32 / 3 - 1);
                let pos = ChunkPos::new(centre.x + dx, centre.z + dz);
                square.slot(pos).expect("in the region")
            });
            let mut region = slots.map(|s| chunks[s].take().expect("a chunk"));
            worker.decorate(&mut region).expect("decoration");
            for (slot, chunk) in slots.into_iter().zip(region) {
                chunks[slot] = Some(chunk);
            }
        }
        let items = worker.take_decoration_record();
        (chunks.into_iter().flatten().collect(), items)
    }
    /// The terrain again, changed by the record alone.
    pub fn replay(&self, square: &Square, items: &[ItemRecord]) -> Vec<ProtoChunk> {
        let mut chunks = self.terrain(square);
        for item in items {
            apply(square, &mut chunks, item);
        }
        finish(square, &mut chunks);
        chunks
    }
}
/// Makes an item's changes, as the CPU's decoration made them.
pub fn apply(square: &Square, chunks: &mut [ProtoChunk], item: &ItemRecord) {
    let slot = |x: i32, z: i32| {
        square
            .slot(ChunkPos::new(x >> 4, z >> 4))
            .expect("in the region")
    };
    for write in &item.writes {
        let [x, y, z] = write.pos;
        let terrain = &mut chunks[slot(x, z)].terrain;
        if write.raw {
            terrain.set_block_raw(x, y, z, write.state)
        } else {
            terrain.set_block_worldgen(x, y, z, write.state)
        }
        .expect("a block in the chunk");
    }
    for event in &item.events {
        match event {
            DecorEvent::PostProcess([x, y, z]) => {
                chunks[slot(*x, *z)].terrain.mark_postprocessing(*x, *y, *z)
            }
            DecorEvent::BlockTick(tick) => {
                let ticks = chunks[slot(tick.pos.x, tick.pos.z)]
                    .terrain
                    .block_ticks_mut();
                ticks.schedule(tick.unpack(0, 0));
            }
            DecorEvent::FluidTick(tick) => {
                let ticks = chunks[slot(tick.pos.x, tick.pos.z)]
                    .terrain
                    .fluid_ticks_mut();
                ticks.schedule(tick.unpack(0, 0));
            }
            DecorEvent::BlockEntity(pos, nbt) => {
                let list = &mut chunks[slot(pos[0], pos[2])].block_entities;
                list.retain(|(p, _)| p != pos);
                list.push((*pos, nbt.clone()));
            }
            DecorEvent::BlockEntityGone(pos) => {
                chunks[slot(pos[0], pos[2])]
                    .block_entities
                    .retain(|(p, _)| p != pos);
            }
            DecorEvent::Entity(nbt) => {
                let Some(Tag::List(at)) = nbt.get(&"Pos".into()) else {
                    panic!("an entity without a place");
                };
                let at = |i: usize| match at.get(i) {
                    Some(Tag::Double(v)) => f64::from_bits(*v).floor() as i32,
                    _ => panic!("an entity without a place"),
                };
                chunks[slot(at(0), at(2))].entities.push(nbt.clone());
            }
        }
    }
}
/// The stage and mark of a decorated chunk.
pub fn finish(square: &Square, chunks: &mut [ProtoChunk]) {
    for centre in square.centres() {
        let chunk = &mut chunks[square.slot(centre).expect("in the region")];
        chunk
            .terrain
            .set_generation_stage(PreLightChunkStage::Features);
        chunk.set_decorated();
    }
}
