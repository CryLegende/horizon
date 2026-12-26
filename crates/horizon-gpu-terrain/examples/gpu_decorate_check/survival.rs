//! The survival table against the registry it stands for: every state it has a rule for, asked in
//! random neighbourhoods.
use horizon_core::geometry::VoxelShape;
use horizon_world::{
    block_collision::{DynamicCollisionWorld, ShulkerCollisionState},
    block_survival::{BlockSurvivalRegistry, Condition, Conditions, SurvivalWorld},
    dynamic_support::DynamicSupportWorld,
    fluid::{FluidState, FluidStateTable},
    registry::{BlockRegistry, BlockStateId},
};
use std::{collections::HashMap, convert::Infallible};

const POSITION: [i32; 3] = [0, 64, 0];
const TRIALS: u32 = 200;

/// Blocks drawn when first read: half of them ones the condition names.
struct Neighbourhood<'a> {
    blocks: HashMap<[i32; 3], BlockStateId>,
    named: &'a [BlockStateId],
    states: u64,
    seed: u64,
    fluids: &'a FluidStateTable,
}
impl Neighbourhood<'_> {
    fn draw(&mut self) -> u64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed
    }
    fn at(&mut self, position: [i32; 3]) -> BlockStateId {
        if let Some(&state) = self.blocks.get(&position) {
            return state;
        }
        let pick = self.draw();
        let state = match !self.named.is_empty() && pick % 2 == 0 {
            true => self.named[(pick >> 8) as usize % self.named.len()],
            false => BlockStateId(((pick >> 8) % self.states) as u32),
        };
        self.blocks.insert(position, state);
        state
    }
    fn holds(&mut self, condition: &Condition) -> bool {
        match condition {
            Condition::At(offset, states) => {
                let at = std::array::from_fn(|i| POSITION[i] + offset[i]);
                states.contains(&self.at(at))
            }
            Condition::All(all) => all.iter().all(|c| self.holds(c)),
            Condition::Any(any) => any.iter().any(|c| self.holds(c)),
        }
    }
}
impl DynamicSupportWorld for Neighbourhood<'_> {
    type Error = Infallible;
    fn shulker_is_closed(&mut self, _: [i32; 3]) -> Result<Option<bool>, Infallible> {
        Ok(None)
    }
    fn moving_piston_shape(&mut self, _: [i32; 3]) -> Result<Option<VoxelShape>, Infallible> {
        Ok(None)
    }
}
impl DynamicCollisionWorld for Neighbourhood<'_> {
    fn shulker_collision_state(
        &mut self,
        _: [i32; 3],
    ) -> Result<Option<ShulkerCollisionState>, Infallible> {
        Ok(None)
    }
}
impl SurvivalWorld for Neighbourhood<'_> {
    fn fluid_state(&mut self, position: [i32; 3]) -> Result<FluidState, Infallible> {
        let state = self.at(position);
        Ok(self.fluids.get(state).unwrap_or(FluidState::EMPTY))
    }
    fn raw_brightness(&mut self, _: [i32; 3], _: i32) -> Result<i32, Infallible> {
        Ok(0)
    }
    fn block_state(&mut self, position: [i32; 3]) -> Result<BlockStateId, Infallible> {
        Ok(self.at(position))
    }
}

fn named(condition: &Condition, states: &mut Vec<BlockStateId>) {
    match condition {
        Condition::At(_, set) => states.extend(set.iter().copied()),
        Condition::All(all) | Condition::Any(all) => all.iter().for_each(|c| named(c, states)),
    }
}

/// The states whose condition disagrees with the registry.
pub fn check(survival: &BlockSurvivalRegistry<'_>, registry: &BlockRegistry) -> usize {
    let fluids = FluidStateTable::new(registry).expect("fluid states");
    let mut conditions = Conditions::new(survival).expect("conditions");
    let states = registry.len() as u32;
    let [mut ruled, mut wrong, mut survived] = [0; 3];
    for state in (0..states).map(BlockStateId) {
        let Some(condition) = conditions.survival(state) else {
            continue;
        };
        ruled += 1;
        let mut names = Vec::new();
        named(&condition, &mut names);
        for trial in 0..TRIALS {
            let mut world = Neighbourhood {
                blocks: HashMap::new(),
                named: &names,
                states: u64::from(states),
                seed: ((u64::from(state.0) << 32) | (u64::from(trial) + 1))
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15),
                fluids: &fluids,
            };
            let cpu = survival.can_survive(&mut world, state, POSITION);
            let cpu = cpu.expect("a survival answer");
            survived += u32::from(cpu);
            if world.holds(&condition) != cpu {
                wrong += 1;
                println!("survival of state {}: the table says {}", state.0, !cpu);
                break;
            }
        }
    }
    println!(
        "survival: {ruled} of {states} states in the table, {TRIALS} neighbourhoods each, \
         {survived} survivals, {wrong} states wrong"
    );
    wrong as usize
}
