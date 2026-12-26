//! What the decoration shaders know of a level: every feature they can run, packed into `data` (the layouts
//! are the shaders'), and why the others are left to the CPU.
use super::{KIND_REPLAY, KIND_SIMPLE_BLOCK, KIND_SPRING, MIN_Y};
use crate::{Error, density::perlin};
use horizon_core::noise::{GradientTable, NoiseStack};
use horizon_world::{
    block_placement::PlacementShape,
    block_support::SupportType,
    block_survival::{Condition, Conditions},
    registry::BlockStateId,
    worldgen::{
        anchor::{VerticalAnchor, WorldGenerationContext},
        biome_temperature::biome_info_table,
        block_predicate::BlockPredicate,
        feature_graph::{FeatureDefinition, PlacedFeatureDefinition},
        generator::decor::DecorParts,
        height_provider::HeightProvider,
        placement::PlacementModifier,
        simple_block::SimpleBlockFeature,
        state_provider::{BlockStateProvider, NoiseChoice, ProviderParts},
        value_provider::IntProvider,
    },
};
use std::collections::{BTreeSet, HashMap};

// `predicate.glsl`
const PASSED: u32 = u32::MAX;
const REFUSED: u32 = u32::MAX - 1;
// `placement.glsl`
const MODIFIER_WORDS: usize = 6;
/// The longest chain and the most chains one in another.
const CHAIN: usize = 8;
const CALLS: u32 = 5;
const NODE_NOOP: u32 = 16;
const NODE_SEQUENCE: u32 = 17;
const NODE_OVERLAY: u32 = 18;
const NODE_CHANCE: u32 = 19;
const NODE_UNIFORM: u32 = 20;
const NODE_BOOLEAN: u32 = 21;
const NODE_WEIGHTED: u32 = 22;

/// The item shaders and the leaf kinds each can place, the smallest first.
const SHADERS: [(u32, u32); 2] = [
    (KIND_SPRING, 1 << KIND_SPRING),
    (KIND_SIMPLE_BLOCK, 1 << KIND_SIMPLE_BLOCK | 1 << KIND_SPRING),
];

/// The most a feature does in one run.
#[derive(Clone, Copy, Default)]
pub(super) struct Bounds {
    pub writes: u64,
    pub events: u64,
    pub reads: u64,
}
impl Bounds {
    fn and(self, other: Self) -> Self {
        Self {
            writes: self.writes.saturating_add(other.writes),
            events: self.events.saturating_add(other.events),
            reads: self.reads.saturating_add(other.reads),
        }
    }
    fn or(self, other: Self) -> Self {
        Self {
            writes: self.writes.max(other.writes),
            events: self.events.max(other.events),
            reads: self.reads.max(other.reads),
        }
    }
    fn times(self, n: u64) -> Self {
        Self {
            writes: self.writes.saturating_mul(n),
            events: self.events.saturating_mul(n),
            reads: self.reads.saturating_mul(n),
        }
    }
}

/// A feature's row: first modifier, modifiers, kind, configuration.
type Row = [u32; 4];
struct Built {
    row: Row,
    /// A bit a leaf kind it can place.
    leaves: u32,
    /// Chains one in another.
    calls: u32,
    bounds: Bounds,
}

/// What the shaders know of a level.
pub struct Tables {
    pub(super) facts: Vec<u32>,
    pub(super) sets: Vec<u32>,
    pub(super) set_words: u32,
    pub(super) data: Vec<u32>,
    /// By identity, then the rows chains choose.
    pub(super) features: Vec<Row>,
    pub(super) allowed: Vec<u32>,
    pub(super) biome_words: u32,
    pub(super) springs: Vec<[u32; 7]>,
    pub(super) info_table: u32,
    /// By identity: the item shader that runs it, and what it may do.
    pub(super) kinds: Vec<u32>,
    pub(super) bounds: Vec<Bounds>,
    /// By identity: why there is no shader for it.
    why: Vec<String>,
    pub(super) air: [u32; 3],
    pub(super) biome_seed: i64,
    pub(super) feature_seed: i64,
    states: usize,
}

struct Builder<'a> {
    parts: &'a DecorParts<'a>,
    context: WorldGenerationContext,
    conditions: Option<Conditions<'a, 'static>>,
    set_ids: HashMap<Vec<u32>, u32>,
    noise_tables: HashMap<[u8; 256], u32>,
    tables: Tables,
}

type Fallible<T> = Result<T, String>;

/// `data`'s offset the next word goes to.
fn here(data: &[u32]) -> u32 {
    data.len() as u32
}
fn double(value: f64) -> [u32; 2] {
    [value.to_bits() as u32, (value.to_bits() >> 32) as u32]
}

impl<'a> Builder<'a> {
    fn push(&mut self, words: impl IntoIterator<Item = u32>) -> u32 {
        let at = here(&self.tables.data);
        self.tables.data.extend(words);
        at
    }
    fn set(&mut self, states: impl Iterator<Item = BlockStateId>) -> u32 {
        let words = self.tables.set_words as usize;
        let mut set = vec![0; words];
        for state in states {
            set[state.0 as usize / 32] |= 1 << (state.0 % 32);
        }
        let next = (self.tables.sets.len() / words) as u32;
        let id = *self.set_ids.entry(set.clone()).or_insert(next);
        if id == next {
            self.tables.sets.extend(set);
        }
        id
    }
    fn states_where(&mut self, keep: impl Fn(BlockStateId) -> bool) -> u32 {
        let states = 0..self.parts.states as u32;
        self.set(states.map(BlockStateId).filter(|&s| keep(s)))
    }
    fn conditions(&mut self) -> Fallible<&mut Conditions<'a, 'static>> {
        self.conditions
            .as_mut()
            .ok_or_else(|| "survival is not the tables' to answer".into())
    }

    // ---- predicates
    fn node(&mut self, op: u32, offset: [i32; 3], arg: u32, yes: u32, no: u32) -> Fallible<u32> {
        if offset.iter().any(|&v| !(-128..128).contains(&v)) {
            return Err("a predicate far off".into());
        }
        let [x, y, z] = offset.map(|v| (v + 128) as u32);
        Ok(self.push([op | x << 8 | y << 16 | z << 24, arg, yes, no]))
    }
    /// Where a test of `condition` at `offset` starts.
    fn condition(
        &mut self,
        condition: &Condition,
        offset: [i32; 3],
        yes: u32,
        no: u32,
    ) -> Fallible<u32> {
        match condition {
            Condition::At(at, states) => {
                let set = self.set(states.iter().copied());
                let offset = std::array::from_fn(|i| offset[i] + at[i]);
                self.node(0, offset, set, yes, no)
            }
            Condition::All(all) => {
                (all.iter().rev()).try_fold(yes, |next, c| self.condition(c, offset, next, no))
            }
            Condition::Any(any) => {
                (any.iter().rev()).try_fold(no, |next, c| self.condition(c, offset, yes, next))
            }
        }
    }
    fn survives(
        &mut self,
        state: BlockStateId,
        offset: [i32; 3],
        yes: u32,
        no: u32,
    ) -> Fallible<u32> {
        let condition = self
            .conditions()?
            .survival(state)
            .ok_or_else(|| format!("no survival rule for state {}", state.0))?;
        self.condition(&condition, offset, yes, no)
    }
    /// Where `predicate`, asked `shift` away, starts; `yes` and `no` follow it.
    fn predicate(
        &mut self,
        predicate: &BlockPredicate,
        shift: [i32; 3],
        yes: u32,
        no: u32,
    ) -> Fallible<u32> {
        let at = |offset: &[i32; 3]| -> [i32; 3] { std::array::from_fn(|i| shift[i] + offset[i]) };
        // These two ask about the position itself.
        let unshifted = || match shift {
            [0, 0, 0] => Ok(()),
            _ => Err("a height predicate in a volume".to_owned()),
        };
        match predicate {
            BlockPredicate::True => Ok(yes),
            BlockPredicate::Not(inner) => self.predicate(inner, shift, no, yes),
            BlockPredicate::All(all) => {
                (all.iter().rev()).try_fold(yes, |next, p| self.predicate(p, shift, next, no))
            }
            BlockPredicate::Any(any) => {
                (any.iter().rev()).try_fold(no, |next, p| self.predicate(p, shift, yes, next))
            }
            BlockPredicate::Volume {
                min,
                max,
                predicate,
            } => {
                let cells: i64 = (0..3).map(|i| i64::from(max[i] - min[i] + 1)).product();
                if cells > 64 {
                    return Err("a large volume predicate".into());
                }
                let mut next = yes;
                for x in (min[0]..=max[0]).rev() {
                    for z in (min[2]..=max[2]).rev() {
                        for y in (min[1]..=max[1]).rev() {
                            next = self.predicate(predicate, at(&[x, y, z]), next, no)?;
                        }
                    }
                }
                Ok(next)
            }
            BlockPredicate::WouldSurvive { state, offset } => {
                self.survives(*state, at(offset), yes, no)
            }
            BlockPredicate::HasSturdyFace { direction, offset } => {
                let states = self.conditions()?.sturdy(*direction, SupportType::Full);
                let set = self.set(states.iter().copied());
                self.node(0, at(offset), set, yes, no)
            }
            BlockPredicate::Property { property, offset } => {
                let set = self.states_where(|s| property.contains(s));
                self.node(0, at(offset), set, yes, no)
            }
            BlockPredicate::MatchingFluids { fluids, offset } => {
                let set = self.states_where(|s| fluids.contains(s));
                self.node(0, at(offset), set, yes, no)
            }
            BlockPredicate::MatchingBlocks { states, offset } => {
                let set = self.set(states.iter().copied());
                self.node(0, at(offset), set, yes, no)
            }
            BlockPredicate::MatchingBlockTag { tag, offset } => {
                let states = self.parts.tags.get(tag.as_str()).cloned();
                let set = self.set(states.iter().flat_map(|s| s.iter().copied()));
                self.node(0, at(offset), set, yes, no)
            }
            BlockPredicate::HeightRange { min, max } => {
                unshifted()?;
                let range = [min, max].map(|a| a.resolve(self.context) as u32);
                let range = self.push(range);
                self.node(1, [0; 3], range, yes, no)
            }
            BlockPredicate::BelowHeightmap(map) => {
                unshifted()?;
                self.node(2, [0; 3], *map as u32, yes, no)
            }
            BlockPredicate::InsideWorldBounds(offset) => self.node(3, at(offset), 0, yes, no),
            BlockPredicate::Unobstructed => Err("the unobstructed predicate".into()),
            BlockPredicate::MatchingBiomes(_) => Err("a biome predicate".into()),
        }
    }
    fn test(&mut self, predicate: &BlockPredicate) -> Fallible<u32> {
        self.predicate(predicate, [0; 3], PASSED, REFUSED)
    }

    // ---- int and state providers
    fn int(&mut self, provider: &IntProvider) -> Fallible<u32> {
        let words = |kind: u32, a: i32, b: i32, c: i32| [kind, a as u32, b as u32, c as u32];
        let words = match provider {
            IntProvider::Constant(value) => words(0, *value, 0, 0),
            IntProvider::Uniform { min, max } => words(1, *min, *max, 0),
            IntProvider::BiasedToBottom { min, max } => words(2, *min, *max, 0),
            IntProvider::VeryBiasedToBottom { min, max } => words(3, *min, *max, 0),
            IntProvider::Trapezoid { min, max, plateau } => words(4, *min, *max, *plateau),
            IntProvider::Weighted(list) => {
                let mut entries = Vec::new();
                let mut total = 0;
                for (inner, weight) in list.entries() {
                    if matches!(inner, IntProvider::Weighted(_)) {
                        return Err("a weighted list of weighted lists".into());
                    }
                    total += *weight;
                    entries.extend([*weight as u32, self.int(inner)?]);
                }
                let head = [5, total as u32, list.entries().len() as u32];
                return Ok(self.push(head.into_iter().chain(entries)));
            }
            IntProvider::Clamped { source, min, max } => {
                if matches!(
                    **source,
                    IntProvider::Weighted(_) | IntProvider::Clamped { .. }
                ) {
                    return Err("a clamp of a list or a clamp".into());
                }
                let source = self.int(source)? as i32;
                words(6, source, *min, *max)
            }
            IntProvider::ClampedNormal { .. } => return Err("a Gaussian int provider".into()),
        };
        Ok(self.push(words))
    }
    fn noise(&mut self, noise: &NoiseStack) -> Fallible<u32> {
        let mut words = Vec::new();
        for layer in noise.layers() {
            let (table, fudge) = perlin(layer.noise.as_ref()).map_err(|e| e.to_string())?;
            if fudge != 0.0 {
                return Err("a smeared noise".into());
            }
            words.extend(double(layer.frequency));
            words.extend(table.offsets().iter().flat_map(|&v| double(v)));
            words.extend([layer.amplitude.to_bits(), self.permutations(table)]);
        }
        let count = [noise.layers().len() as u32];
        Ok(self.push(count.into_iter().chain(words)))
    }
    fn permutations(&mut self, table: &GradientTable) -> u32 {
        let p = *table.permutations();
        if let Some(&at) = self.noise_tables.get(&p) {
            return at;
        }
        let at = self.push((0..256).map(|i| u32::from(p[i]) | u32::from(p[(i + 1) & 255]) << 8));
        self.noise_tables.insert(p, at);
        at
    }
    /// A provider without another inside, and the states it may give.
    fn source(&mut self, provider: &BlockStateProvider) -> Fallible<(u32, BTreeSet<BlockStateId>)> {
        let ids = |states: &[BlockStateId]| states.iter().map(|s| s.0).collect::<Vec<_>>();
        let mut out = BTreeSet::new();
        let words: Vec<u32> = match provider.parts() {
            ProviderParts::Simple(state) => {
                out.insert(state);
                vec![0, state.0]
            }
            ProviderParts::Weighted(entries) => {
                let total: i32 = entries.iter().map(|e| e.1).sum();
                let mut words = vec![1, total as u32, entries.len() as u32];
                for (state, weight) in entries {
                    out.insert(state);
                    words.extend([weight as u32, state.0]);
                }
                words
            }
            ProviderParts::RandomBlock(states) => {
                out.extend(states);
                [vec![2, states.len() as u32], ids(states)].concat()
            }
            ProviderParts::Noise(parts) => {
                let noise = self.noise(parts.noise)?;
                let scale = parts.scale.to_bits();
                match parts.choice {
                    NoiseChoice::States(states) => {
                        out.extend(states);
                        [vec![3, noise, scale, states.len() as u32], ids(states)].concat()
                    }
                    NoiseChoice::Threshold {
                        threshold,
                        chance,
                        default,
                        low,
                        high,
                    } => {
                        out.extend(low.iter().chain(high).copied().chain([default]));
                        let head = vec![
                            4,
                            noise,
                            scale,
                            threshold.to_bits(),
                            chance.to_bits(),
                            default.0,
                            low.len() as u32,
                            high.len() as u32,
                        ];
                        [head, ids(low), ids(high)].concat()
                    }
                    NoiseChoice::Dual {
                        states,
                        variety,
                        slow,
                        scale: slow_scale,
                    } => {
                        out.extend(states);
                        let slow = self.noise(slow)?;
                        let head = vec![
                            5,
                            noise,
                            scale,
                            variety[0] as u32,
                            variety[1] as u32,
                            slow,
                            slow_scale.to_bits(),
                            states.len() as u32,
                        ];
                        [head, ids(states)].concat()
                    }
                }
            }
            _ => return Err("a state provider nested too deep or unknown".into()),
        };
        Ok((self.push(words), out))
    }
    /// A source, or a rotation or random property around one.
    fn wrapped(
        &mut self,
        provider: &BlockStateProvider,
    ) -> Fallible<(u32, BTreeSet<BlockStateId>)> {
        match provider.parts() {
            ProviderParts::Rotated {
                source,
                direction,
                rotations,
            } => {
                let (source, states) = self.source(source)?;
                let mut table = vec![states.len() as u32];
                let mut out = BTreeSet::new();
                for state in states {
                    let turned = rotations.get(state.0 as usize).ok_or("an unknown state")?;
                    match direction {
                        Some(d) => out.extend([turned[d]]),
                        None => out.extend(turned),
                    }
                    table.push(state.0);
                    table.extend(turned.iter().map(|s| s.0));
                }
                let table = self.push(table);
                let direction = direction.map_or(6, |d| d as u32);
                Ok((self.push([6, direction, source, table]), out))
            }
            ProviderParts::RandomizedInt {
                source,
                values,
                set,
            } => {
                let (source, states) = self.source(source)?;
                let [low, high] = values.bounds();
                if !(0..=64).contains(&(high - low)) {
                    return Err("a wide random property".into());
                }
                let width = 3 + (high - low + 1) as u32;
                let mut table = vec![states.len() as u32];
                let mut out = BTreeSet::new();
                for state in states {
                    let draws = set(state, low).is_some();
                    table.extend([state.0, u32::from(draws), low as u32]);
                    for value in low..=high {
                        let with = match draws {
                            true => set(state, value).ok_or("a property value out of range")?,
                            false => state,
                        };
                        out.insert(with);
                        table.push(with.0);
                    }
                }
                drop(set);
                let table = self.push(table);
                let values = self.int(values)?;
                Ok((self.push([7, values, source, table, width]), out))
            }
            _ => self.source(provider),
        }
    }
    fn provider(
        &mut self,
        provider: &BlockStateProvider,
    ) -> Fallible<(u32, BTreeSet<BlockStateId>)> {
        let ProviderParts::RuleBased { fallback, rules } = provider.parts() else {
            return self.wrapped(provider);
        };
        let mut out = BTreeSet::new();
        let mut pairs = Vec::new();
        for (predicate, then) in rules {
            let test = self.test(predicate)?;
            let (then, states) = self.wrapped(then)?;
            pairs.extend([test, then]);
            out.extend(states);
        }
        let fallback = match fallback {
            Some(fallback) => {
                let (at, states) = self.wrapped(fallback)?;
                out.extend(states);
                at
            }
            None => 0,
        };
        let head = [8, rules.len() as u32, fallback];
        Ok((self.push(head.into_iter().chain(pairs)), out))
    }

    // ---- kinds
    /// `simple_block.glsl`'s record of a state the feature may put.
    fn state_record(&mut self, block: &SimpleBlockFeature, state: BlockStateId) -> Fallible<()> {
        if self.tables.data[state.0 as usize] != 0 {
            return Ok(());
        }
        let shape = block.parts().1.shape(state).ok_or("an unknown state")?;
        let survive = self.survives(state, [0; 3], PASSED, REFUSED)?;
        let record = match shape {
            PlacementShape::Single => vec![survive, 1],
            PlacementShape::Double {
                halves,
                waterlogged,
                above,
            } => {
                let above = self.set(above.into_iter());
                let shape = if waterlogged { 3 } else { 2 };
                let mut record = vec![survive, shape, above];
                record.extend(halves.iter().flatten().map(|s| s.0));
                record
            }
            PlacementShape::Moss => return Err("moss carpet draws from the level's random".into()),
        };
        self.tables.data[state.0 as usize] = self.push(record);
        Ok(())
    }
    fn simple_block(&mut self, block: &SimpleBlockFeature) -> Fallible<(u32, Bounds)> {
        let (provider, _, schedule_tick) = block.parts();
        let (provider, states) = self.provider(provider)?;
        for state in states {
            self.state_record(block, state)?;
        }
        let water = self.conditions()?.water();
        let water = self.set(water.iter().copied());
        let defaults = self.parts.states as u32;
        let config = self.push([provider, u32::from(schedule_tick), defaults, water]);
        let bounds = Bounds {
            writes: 2,
            events: 3,
            reads: 12,
        };
        Ok((config, bounds))
    }

    // ---- placement
    /// A modifier's words and the most positions it sends on.
    fn modifier(
        &mut self,
        modifier: &PlacementModifier,
        nested: bool,
    ) -> Fallible<([u32; MODIFIER_WORDS], u64)> {
        let words = |values: &[u32]| {
            let mut words = [0; MODIFIER_WORDS];
            words[..values.len()].copy_from_slice(values);
            words
        };
        let most = |provider: &IntProvider| provider.bounds()[1].max(0) as u64;
        Ok(match modifier {
            PlacementModifier::Count(count) => (words(&[0, self.int(count)?]), most(count)),
            PlacementModifier::Rarity(chance) => (words(&[1, *chance as u32]), 1),
            PlacementModifier::InSquare => (words(&[2]), 1),
            PlacementModifier::HeightRange(height) => {
                let context = self.context;
                let at = |anchor: &VerticalAnchor| anchor.resolve(context);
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
                    HeightProvider::Weighted(_) => return Err("a weighted height".into()),
                };
                let values = [3, provider, min as u32, max as u32, extra as u32];
                (words(&values), 1)
            }
            // Vanilla has no feature to ask about in a chain another chose.
            PlacementModifier::Biome if nested => return Err("a nested biome filter".into()),
            PlacementModifier::Biome => (words(&[4]), 1),
            PlacementModifier::NoiseBasedCount {
                ratio,
                factor,
                offset,
            } => {
                let [a, b] = double(*factor);
                let [c, d] = double(*offset);
                let most = ((1.0 + offset) * f64::from(*ratio)).ceil().max(0.0) as u64;
                (words(&[5, *ratio as u32, a, b, c, d]), most)
            }
            PlacementModifier::NoiseThresholdCount {
                level,
                below,
                above,
            } => {
                let [a, b] = double(*level);
                let most = (*below).max(*above).max(0) as u64;
                (words(&[6, a, b, *below as u32, *above as u32]), most)
            }
            PlacementModifier::Heightmap(map) => (words(&[7, *map as u32]), 1),
            PlacementModifier::SurfaceRelative {
                heightmap,
                min,
                max,
            } => {
                // Kept small enough to add to a height.
                let [min, max] = [min, max].map(|v| (*v).clamp(-100_000, 100_000) as u32);
                (words(&[8, *heightmap as u32, min, max]), 1)
            }
            PlacementModifier::SurfaceWaterDepth(max) => (words(&[9, *max as u32]), 1),
            PlacementModifier::Offset(offsets) => {
                let [x, y, z] = offsets;
                let values = [10, self.int(x)?, self.int(y)?, self.int(z)?];
                (words(&values), 1)
            }
            PlacementModifier::RandomChance(chance) => (words(&[11, chance.to_bits()]), 1),
            PlacementModifier::BlockPredicate(predicate) => {
                (words(&[12, self.test(predicate)?]), 1)
            }
            PlacementModifier::EnvironmentScan {
                upwards,
                target,
                allowed,
                max_steps,
            } => {
                let [target, allowed] = [self.test(target)?, self.test(allowed)?];
                let values = [13, u32::from(*upwards), target, allowed, *max_steps as u32];
                (words(&values), 1)
            }
            PlacementModifier::RandomlySelected(choices) => {
                let mut list = Vec::new();
                let mut most = 0;
                for choice in choices {
                    let (choice, copies) = self.modifier(choice, nested)?;
                    most = most.max(copies);
                    list.push(self.push(choice));
                }
                let count = list.len() as u32;
                let list = self.push(list);
                (words(&[14, count, list]), most)
            }
            PlacementModifier::Cuboid {
                xz_size,
                y_size,
                include_edges,
                include_interior,
            } => {
                let cells = most(xz_size).pow(2) * most(y_size);
                let values = [
                    15,
                    self.int(xz_size)?,
                    self.int(y_size)?,
                    u32::from(*include_edges),
                    u32::from(*include_interior),
                ];
                (words(&values), cells)
            }
            PlacementModifier::CountOnEveryLayer(_) => return Err("count_on_every_layer".into()),
            PlacementModifier::Fixed(_) => return Err("fixed_placement".into()),
            PlacementModifier::Mod(_) => return Err("a mod's modifier".into()),
        })
    }
    /// The row of one of the features a selector chooses among.
    fn choice(
        &mut self,
        placed: &PlacedFeatureDefinition,
        all: &mut Built,
    ) -> Fallible<(u32, Bounds)> {
        let built = self.placed(placed, true)?;
        all.leaves |= built.leaves;
        all.calls = all.calls.max(built.calls + 1);
        let row = self.tables.features.len() as u32;
        self.tables.features.push(built.row);
        Ok((row, built.bounds))
    }
    fn placed(&mut self, placed: &PlacedFeatureDefinition, nested: bool) -> Fallible<Built> {
        if placed.placement.len() > CHAIN {
            return Err("a long placement chain".into());
        }
        let mut modifiers = Vec::new();
        let mut copies = 1u64;
        // What the chain itself asks for, per position it gets.
        let mut asked = 0u64;
        for modifier in &placed.placement {
            let (words, most) = self.modifier(modifier, nested)?;
            modifiers.extend(words);
            asked = asked.saturating_add(copies.saturating_mul(4));
            copies = copies.saturating_mul(most.max(1));
        }
        let first = self.push(modifiers);
        let mut all = Built {
            row: [first, placed.placement.len() as u32, 0, 0],
            leaves: 0,
            calls: 1,
            bounds: Bounds::default(),
        };
        let mut bounds = Bounds::default();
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
                all.leaves |= 1 << KIND_SPRING;
                bounds = Bounds {
                    writes: 1,
                    events: 3,
                    reads: 8,
                };
                (KIND_SPRING, self.tables.springs.len() as u32 - 1)
            }
            FeatureDefinition::SimpleBlock(block) => {
                let (config, most) = self.simple_block(block)?;
                all.leaves |= 1 << KIND_SIMPLE_BLOCK;
                bounds = most;
                (KIND_SIMPLE_BLOCK, config)
            }
            FeatureDefinition::NoOp => (NODE_NOOP, 0),
            FeatureDefinition::Sequence(features) | FeatureDefinition::Overlay(features) => {
                let mut rows = vec![features.len() as u32];
                for feature in features {
                    let (row, most) = self.choice(feature, &mut all)?;
                    rows.push(row);
                    bounds = bounds.and(most);
                }
                let node = match &*placed.feature {
                    FeatureDefinition::Sequence(_) => NODE_SEQUENCE,
                    _ => NODE_OVERLAY,
                };
                (node, self.push(rows))
            }
            FeatureDefinition::RandomChoice(features) => {
                if features.is_empty() {
                    return Err("an empty selector".into());
                }
                let mut rows = vec![features.len() as u32];
                for feature in features {
                    let (row, most) = self.choice(feature, &mut all)?;
                    rows.push(row);
                    bounds = bounds.or(most);
                }
                (NODE_UNIFORM, self.push(rows))
            }
            FeatureDefinition::BooleanChoice(features) => {
                let mut rows = Vec::new();
                for feature in features.iter() {
                    let (row, most) = self.choice(feature, &mut all)?;
                    rows.push(row);
                    bounds = bounds.or(most);
                }
                (NODE_BOOLEAN, self.push(rows))
            }
            FeatureDefinition::ChanceChoice { features, fallback } => {
                let mut rows = vec![features.len() as u32];
                for (chance, feature) in features {
                    let (row, most) = self.choice(feature, &mut all)?;
                    rows.extend([chance.to_bits(), row]);
                    bounds = bounds.or(most);
                }
                let (row, most) = self.choice(fallback, &mut all)?;
                rows.push(row);
                bounds = bounds.or(most);
                (NODE_CHANCE, self.push(rows))
            }
            FeatureDefinition::WeightedChoice(features) => {
                let entries = features.entries();
                let total: i64 = entries.iter().map(|e| i64::from(e.1)).sum();
                let total = i32::try_from(total).map_err(|_| "a heavy weighted list")?;
                let mut rows = vec![total as u32, entries.len() as u32];
                for (feature, weight) in entries {
                    let (row, most) = self.choice(feature, &mut all)?;
                    rows.extend([*weight as u32, row]);
                    bounds = bounds.or(most);
                }
                (NODE_WEIGHTED, self.push(rows))
            }
            _ => return Err("a kind without a shader".into()),
        };
        all.row[2] = kind;
        all.row[3] = config;
        all.bounds = bounds.times(copies).and(Bounds {
            reads: asked,
            ..Bounds::default()
        });
        Ok(all)
    }
    fn root(&mut self, placed: &PlacedFeatureDefinition) -> Fallible<(Built, u32)> {
        let built = self.placed(placed, false)?;
        if built.calls > CALLS {
            return Err("selectors too deep".into());
        }
        let shader = SHADERS
            .iter()
            .find(|(_, leaves)| built.leaves & !leaves == 0 && built.leaves != 0)
            .ok_or("no shader places all it may choose")?
            .0;
        Ok((built, shader))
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
        // `data` starts with each state's record (none yet) and each state's default.
        let mut data = vec![0; parts.states * 2];
        if let Some(blocks) = parts
            .features
            .iter()
            .flatten()
            .find_map(|f| match &*f.feature {
                FeatureDefinition::SimpleBlock(block) => Some(block.parts().1),
                _ => None,
            })
        {
            for state in 0..parts.states {
                data[parts.states + state] = blocks.default_state(BlockStateId(state as u32)).0;
            }
        }
        let conditions = parts
            .survival
            .map(Conditions::new)
            .transpose()
            .map_err(|e| e.to_string())?;
        let count = parts.features.len();
        let mut builder = Builder {
            parts,
            context: WorldGenerationContext::new(MIN_Y, 384, 63),
            conditions,
            set_ids: HashMap::new(),
            noise_tables: HashMap::new(),
            tables: Self {
                facts,
                sets: Vec::new(),
                set_words: (parts.states.div_ceil(32)) as u32,
                data,
                features: vec![[0; 4]; count],
                allowed,
                biome_words: biome_words as u32,
                springs: Vec::new(),
                info_table: 0,
                kinds: vec![KIND_REPLAY; count],
                bounds: vec![Bounds::default(); count],
                why: vec![String::new(); count],
                air,
                biome_seed: parts.biome_seed,
                feature_seed: parts.feature_seed,
                states: parts.states,
            },
        };
        builder.tables.info_table = builder.permutations(biome_info_table());
        for (identity, feature) in parts.features.iter().enumerate() {
            let built = match feature {
                Some(feature) => builder.root(feature),
                None => Err("the CPU has none either".into()),
            };
            match built {
                Ok((built, shader)) => {
                    builder.tables.features[identity] = built.row;
                    builder.tables.kinds[identity] = shader;
                    builder.tables.bounds[identity] = built.bounds;
                }
                Err(why) => builder.tables.why[identity] = why,
            }
        }
        Ok(builder.tables)
    }
    /// Whether a shader runs the feature.
    pub fn runs(&self, identity: u32) -> bool {
        self.kinds
            .get(identity as usize)
            .is_some_and(|&k| k != KIND_REPLAY)
    }
    /// The shader that runs it, as `--kind` names it.
    pub fn shader(&self, identity: u32) -> &'static str {
        match self.kinds.get(identity as usize) {
            Some(&KIND_SPRING) => "spring",
            Some(&KIND_SIMPLE_BLOCK) => "simple_block",
            _ => "replay",
        }
    }
    /// Why the CPU runs it.
    pub fn why(&self, identity: u32) -> &str {
        self.why.get(identity as usize).map_or("", String::as_str)
    }
    pub fn states(&self) -> usize {
        self.states
    }
}
