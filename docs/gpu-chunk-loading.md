# Chunk loading on the GPU

**GPU Chunk Loading** (Performance, "Chunk loading"; `gpuChunkLoading` in `horizon-graphics.txt`; off by default)
makes new terrain, lights new columns and meshes sections in compute shaders. The results are the CPU's: every block,
biome, heightmap, light level and quad. It applies from the next world load.

| Step | Where | Falls back to the CPU |
| --- | --- | --- |
| Terrain: density, aquifers, ore veins, carvers, biomes, surface rules, heightmaps | `horizon-gpu-terrain` | mods' dimensions, changed worldgen the shaders don't know, chunks next to ones from before 1.18 |
| Structures and features (ores, trees, ...): decoration | CPU | always there |
| Light of whole new columns | `horizon-client-render/src/streaming/gpu_light.rs` | light changes in loaded chunks, columns of more than 24 sections, blocks with a dampening other than 0, 1 and 15 |
| Saving: zlib of chunk records, in batches of up to 128 | `horizon-gpu-deflate`, fed by `horizon-client/src/save/batched.rs` | dedicated servers, other `region-file-compression` values, batches of fewer than 8 chunks, entities and points of interest, while the shaders compile |
| Meshes | `horizon-client-render/src/streaming/gpu_mesh.rs` | settings other than the defaults for smooth light, biome blend, leaves and ice; shader packs, connected textures, Better Grass; mods that change how blocks look; far terrain and Simple Distant Chunks; columns of more than 24 sections; fewer than 256 sections a second, such as blocks that change |

The Overworld, the Nether and the End each have their own shaders, opened when the level first loads.

In single player the server's level makes and lights the chunks, and the client's meshes them.

The shaders write and read sections in the layouts the CPU stores them in (palette and packed indices, block biomes),
so a worker only copies words. A light or mesh job that finds every batch in use waits for one, rather than go to the CPU.

What can be seen through a section that is not drawn yet is found on the CPU. The mesher's program writes meshes in
the renderer's 12-byte layout. On Linux, where the compute device and the renderer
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
