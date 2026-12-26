//! What a level's decoration is made of, for the GPU decorator (`horizon-gpu-terrain`).
use super::super::{block_feature::BoundTags, feature_graph::PlacedFeatureDefinition};
use super::*;
use crate::block_survival::BlockSurvivalRegistry;

/// The Overworld's: the only level whose decoration the GPU knows.
const MIN_Y: i32 = -64;
const HEIGHT: i32 = 384;

pub struct DecorParts<'a> {
    pub seed: i64,
    /// The seed features are placed with (the level's, salted).
    pub feature_seed: i64,
    /// The seed of the biome zoom.
    pub biome_seed: i64,
    /// The placed features by identity; `None` where the CPU can't run one either.
    pub features: Vec<Option<&'a PlacedFeatureDefinition>>,
    /// A bit per identity, by biome: what the `biome` filter lets through.
    pub biome_features: &'a [Vec<u64>],
    /// Block states whose writes mark their own position, or the one above, for post-processing.
    pub postprocess_self: &'a [BlockStateId],
    pub postprocess_above: &'a [BlockStateId],
    pub air: BlockStateId,
    pub cave_air: BlockStateId,
    pub void_air: BlockStateId,
    pub states: usize,
    pub data: &'a GeneratorData,
    /// The block tags predicates name.
    pub tags: &'a BoundTags,
    /// `None` when survival is not the tables' to answer: a mod hooks it, or
    /// there are none.
    pub survival: Option<&'a BlockSurvivalRegistry<'static>>,
}
impl DecorParts<'_> {
    /// Whether a block counts for each of [`HeightmapType::ALL`].
    pub fn heightmaps(&self, id: BlockStateId) -> [bool; 6] {
        let state = self.data.states.get(id);
        HeightmapType::ALL.map(|kind| kind.is_opaque(state))
    }
}

impl<R: RandomSource + 'static> Pipeline<R>
where
    R::Positional: Clone + Send + Sync,
{
    pub(super) fn decor_level(&self) -> Result<DecorParts<'_>, String> {
        let settings = &self.settings;
        if self.flat.is_some()
            || self.mod_terrain.is_some()
            || self.coordinate_map.is_some()
            || settings.legacy
            || [settings.noise_min_y, settings.level_min_y] != [MIN_Y; 2]
            || [settings.noise_height, settings.level_height] != [HEIGHT; 2]
        {
            return Err("it is not the Overworld".into());
        }
        let decoration = self.decoration.as_ref().ok_or("it has no features")?;
        let salt = self
            .feature_seed_salt
            .load(std::sync::atomic::Ordering::Relaxed);
        let block = |name| {
            self.data
                .registry
                .default_state(name)
                .ok_or_else(|| format!("no {name}"))
        };
        let (features, biome_features, postprocess_self, postprocess_above) =
            decoration.gpu_features();
        Ok(DecorParts {
            seed: self.seed,
            feature_seed: self.seed ^ salt,
            biome_seed: horizon_core::biome::obfuscate_seed(self.seed),
            features,
            biome_features,
            postprocess_self,
            postprocess_above,
            air: block("minecraft:air")?,
            cave_air: block("minecraft:cave_air")?,
            void_air: block("minecraft:void_air")?,
            states: self.data.registry.len(),
            data: &self.data,
            tags: decoration.gpu_tags(),
            survival: self
                .data
                .feature_resources
                .as_ref()
                .and_then(|r| r.blocks.as_ref())
                .map(|blocks| &blocks.survival)
                .filter(|_| !crate::native_worldgen_hooks::survival_hooked()),
        })
    }
}
impl OverworldGenerator {
    /// What this level's decoration is made of, or why only the CPU can do it.
    pub fn decor_parts(&self) -> Result<DecorParts<'_>, String> {
        self.pipeline.decor_parts()
    }
}
