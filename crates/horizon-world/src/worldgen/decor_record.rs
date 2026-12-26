//! What every item of a decoration does: one placed feature, or one step's structure of one
//! type, in one chunk. The GPU decorator's tests compare against it, and replay what has no
//! shader yet (`horizon-gpu-terrain/examples/gpu_decorate_check.rs`).
use super::terrain::BlockWrite;
use horizon_core::{nbt::Compound, position::ChunkPos, ticks::SavedTick};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    /// The placed feature's identity, the one `biome` filters ask for.
    Feature(u32),
    Structure,
}

/// What an item leaves besides blocks.
#[derive(Clone, Debug, PartialEq)]
pub enum DecorEvent {
    PostProcess([i32; 3]),
    BlockTick(SavedTick),
    FluidTick(SavedTick),
    BlockEntity([i32; 3], Compound),
    BlockEntityGone([i32; 3]),
    Entity(Compound),
}

#[derive(Clone, Debug)]
pub struct ItemRecord {
    /// The chunk being decorated.
    pub center: ChunkPos,
    pub step: u32,
    /// Its index in the step, as `set_feature_seed` mixes it in.
    pub index: u32,
    pub kind: ItemKind,
    pub name: String,
    /// The changes of blocks, a chunk's in the order made.
    pub writes: Vec<BlockWrite>,
    pub events: Vec<DecorEvent>,
}

/// How long each list of the region was when the item began.
pub(super) struct Before {
    pub(super) postprocessing: [Vec<usize>; 9],
    pub(super) ticks: [[usize; 2]; 9],
    pub(super) block_entities: Vec<([i32; 3], Compound)>,
    pub(super) entities: usize,
}
