# Chunk loading on the GPU

**GPU Chunk Loading** (Performance, "Chunk loading"; `gpuChunkLoading` in `horizon-graphics.txt`; off by default)
makes new terrain, lights new columns and meshes sections in compute shaders. The results are the CPU's: every block,
biome, heightmap, light level and quad. It applies from the next world load.

| Step | Where | Falls back to the CPU |
| --- | --- | --- |
| Terrain: density, aquifers, ore veins, carvers, biomes, surface rules, heightmaps | `horizon-gpu-terrain` | mods' dimensions, changed worldgen the shaders don't know, chunks next to ones from before 1.18 |
| Structures, features (ores, trees, ...) | CPU | always there |
| Light of whole new columns | `horizon-client-render/src/streaming/gpu_light.rs` | light changes in loaded chunks, columns of more than 24 sections, blocks with a dampening other than 0, 1 and 15 |
| Meshes | `horizon-client-render/src/streaming/gpu_mesh.rs` | settings other than the defaults for smooth light, biome blend, leaves and ice; shader packs, connected textures, Better Grass; mods that change how blocks look; far terrain and Simple Distant Chunks; columns of more than 24 sections; fewer than 256 sections a second, such as blocks that change |

The Overworld, the Nether and the End each have their own shaders, opened when the level first loads.

In single player the server's level makes and lights the chunks, and the client's meshes them.

The shaders write and read sections in the layouts the CPU stores them in (palette and packed indices, block biomes),
so a worker only copies words. A light or mesh job that finds every batch in use waits for one, rather than go to the CPU.

The mesher's program also answers what can be seen through a section that is not drawn yet, unless the section is all
one block, and it writes meshes in the renderer's 12-byte layout. On Linux, where the compute device and the renderer
are the same card and driver, those meshes are written to 32 MB of memory both devices see, and the renderer copies
them into its section buffers without the CPU reading them. Elsewhere, when that memory is full, and in check mode, the
CPU reads them back and uploads them.

## What it needs

`horizon-gpu-compute` opens a Vulkan device of its own, whatever the renderer draws with, and only uses a compute-only
queue, so frames don't wait for it. It takes a discrete GPU with 6 GB or more on Vulkan 1.3 that can do `f32` rounded to
even with signed zeros, infinities and NaN kept, `f64`, 64-bit integers and subgroup arithmetic. Anything else keeps
the CPU, and the log says why. macOS always does.

The first world load compiles the shaders in the background, which takes seconds; the CPU makes the chunks until
they are ready. The driver's cache in `.horizon-cache/gpu` makes later loads quick. After 10 seconds without work the
video memory is given back.

## How it stays right

- **The shaders are exact.** `tools/gpu_shaders.py` forbids contraction in every float operation and fixes the rounding.
  Java's `Math` is done in integers or `f64` where `f32` would differ.
- **A device proves itself.** Until a program has made enough results on this device and driver (512 chunks, 512
  columns, 4096 sections), the CPU makes them too, they are compared, and the CPU's are used. One difference, or three
  starts that ended in a crash, and that program is refused on this device until the shaders or the driver change. After that, one column in 256 is still
  compared, as a data or resource pack can bring something new.
- **Errors go to the CPU.** A lost device, a full list or no memory costs time, never a chunk.
- `HORIZON_CHECK_GPU_CHUNKS=1` compares everything, always.

## Shaders and game data

The `.spv` files beside the shaders hold no game data. `horizon_gpu_compute::spirv::Module` fills in constants,
tables and the bodies of stub functions when a level opens: `horizon-gpu-terrain/src/density.rs` writes the density
functions of the live generator as SPIR-V, `rules.rs` its surface rules, and
`horizon-client-render/src/mesher/gpu_tables.rs` the models. A data pack that changes noise or rules is then either done
right or refused, never guessed.

After a change to a shader:

```sh
python3 tools/gpu_shaders.py            # needs glslc and spirv-tools
python3 tools/gpu_shaders.py --check    # whether each .spv is made of its sources; needs neither
```

## Check and measure

In the real game only. `HORIZON_CHECK_GPU_CHUNKS=1` compares everything the GPU makes with the CPU's and logs what
differs; load times come from the game after a teleport to fresh terrain.

## Decoration (not in the game yet)

`horizon-gpu-terrain/src/decor.rs` runs decoration against an atlas of chunks. An **item** is one placed feature of
one chunk, with its own seed; items run as if one after another, in decoration order. So far springs and `simple_block` (with the selectors that
choose among them) have shaders, and
every other item is replayed from what the CPU did. The game's check mode compares the result with the CPU's.

A feature's source (`shaders/decor/spring.glsl`) sees only `world.glsl`: `block`, `set_block`, `height`, `biome`,
`event`, the random and the per-state facts. It is compiled twice: the **serial** backend runs one item after another;
the **rounds** backend runs all at once, has each read the changes of the items before it (`rounds.glsl`), and runs
again the items that read a 4x4x4 cube, column or empty section that changed since, until none has to.

### Adding a kind

1. **Read the Rust feature** (`horizon-world/src/worldgen/`) for its block reads and writes, the order of its random
   draws, the set-block flags and what else it asks for. Every draw must happen in the same order.
2. **Export its configuration** in `decor/tables.rs`: an arm in `Builder::placed` that packs words into `data` and says
   the most one run changes, asks for and reads (`Bounds`). `Builder::set` makes a state set, `int` an int provider,
   `provider` a state provider, `test` a block predicate and `survives` a state's survival rule. An `Err` keeps the
   feature on the CPU, and the example prints it.
3. **Write `<kind>.glsl`**: `bool place_<kind>(inout Random, config, position)`, with the random from the caller.
4. **A placement modifier it needs** is one case in `placement.glsl` and one arm in `Builder::modifier`.
5. **Dispatch it**: a `KIND_` constant in `world.glsl` and `decor.rs` (count it in `KINDS`), a case in the `place_leaf`
   of `serial.comp`, and a `<kind>.comp` like `simple_block.comp`, whose `place_leaf` names the leaves it may be asked
   for. Add it to `SHADERS` in `decor/tables.rs`, to `ROUNDS_SHADERS` and to its two steps of a round in `decor.rs`
   (the run and `rounds_diff`).
6. **Compile and check**: `python3 tools/gpu_shaders.py`, then the example with `--kind <name>` on both backends and
   on a few seeds and places. Too small a log, or anything a shader gives up on, shows as `failed`.

`placement.glsl` walks selectors and nested placed features with its own stack, down to `place_leaf`. A leaf that
places a feature itself would need a second walk: GLSL has no recursion.

Block survival is `horizon-world/src/block_survival.rs`'s, which is what the generator asks: `Conditions` turns a
state's rule into state sets at offsets. Fire, scaffolding, piston heads and chorus have none, and a mod that hooks
survival leaves every feature that asks on the CPU. Also on the CPU: the unobstructed and biome predicates, Gaussian
int providers (dripstone clusters), and moss carpets, which draw from the level's random.

What the interface already assumes:

- A block read in a section with no block gives `air`, and writing `air` there does nothing, as in the game.
- All six heightmaps must be there when the terrain comes in. The `*_WG` ones stay as they were.
- The random the chunk's features share (`level_next_int`) and the Gaussian cache are kept per centre chunk. Rounds
  don't order the draws yet and refuse them.
- Events (post processing, ticks) come back as a list per item, for the CPU to apply in item order.
