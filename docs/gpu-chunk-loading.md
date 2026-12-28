# Chunk loading on the GPU

**GPU Chunk Loading** (Performance, "Chunk loading"; `gpuChunkLoading` in `horizon-graphics.txt`; off by default)
makes new terrain, lights new columns, meshes sections and compresses saved chunks in compute shaders. The results are
the CPU's: every block, biome, heightmap, light level and quad. Saved chunks hold the same data in other bytes: any
zlib reader opens them, and the files are about 2% bigger. It applies from the next world load.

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
the renderer's 12-byte layout. A 32 MB pool in host memory lets finished meshes wait for upload while the next
batch runs. When the pool is full, workers copy the meshes from the batch buffer. In both cases the CPU uploads
the bytes through the renderer's staging buffers after the compute fence completes.

Terrain is made in tiles, two at a time: a tile's passes wait for each other, so one alone leaves the GPU partly idle.
The second has buffers and a queue of its own (`Kit::twin`). Without memory for it, tiles are made one at a time.

## Saving

With the setting on, an encoder thread in front of the region writer makes the chunks' NBT on the save pool and sends it
to the deflate thread in batches. The shaders find the matches and count the symbols, the CPU makes each stream's Huffman
codes, and the shaders write the bits. The writer still gets every save in the order it was made, and compresses on the CPU
whatever came back without a result. The levels of a world share one deflater.

Up to 4,096 chunk writes may be under way (512 without batches) before the server waits for them.

## What it needs

`horizon-gpu-compute` opens a Vulkan device of its own, whatever the renderer draws with, and only uses a compute-only
queue, so frames don't wait for it. It takes a discrete GPU with 6 GB or more on Vulkan 1.3 that can do `f32` rounded to
even with signed zeros, infinities and NaN kept, `f64`, 64-bit integers and subgroup arithmetic. Anything else keeps
the CPU, and the log says why. macOS always does.

The first world load compiles the shaders in the background, which takes seconds; the CPU makes the chunks until
they are ready. The driver's cache in `.horizon-cache/gpu` makes later loads quick. After 10 seconds without work the
video memory is given back.

The deflater takes about 140 MB of video memory and the second terrain tile 140 to 212 MB.

## How it stays right

- **The shaders are exact.** `tools/gpu_shaders.py` forbids contraction in every float operation and fixes the rounding.
  Java's `Math` is done in integers or `f64` where `f32` would differ.
- **A device proves itself.** Until a program has made enough results on this device and driver (512 chunks, 512
  columns, 4096 sections), the CPU makes them too, they are compared, and the CPU's are used. After that, one column
  in 256 is still compared, as a data or resource pack can bring something new. The CPU always fills its own biome
  cache so a rejected GPU result cannot affect a later comparison.
- **A mismatch disables the program.** Even a comparison that finishes after a world closes records a separate
  `.refused` file for that program and driver. Another worker finishing its checks cannot clear it. Three starts
  that ended in a crash also disable the program until the shaders or driver change.
- **Every compressed chunk is verified.** Before the writer can replace a saved chunk, the CPU inflates the
  complete GPU stream, checks its checksum and compares every byte with the original NBT. A mismatch sends
  the whole batch to CPU compression and disables the GPU deflater on this device and driver.
- **Errors go to the CPU.** A full list or a long run of tied biomes sends the tile back to the CPU. If waiting
  for a Vulkan fence fails or takes more than five seconds, GPU chunk loading stops for the rest of the process.
  The game keeps the compute allocations until exit because the driver may still be using them.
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

When two saves differ, repeat the run with GPU Chunk Loading off. For example, on seed `1234` after
`/pregen start 400 square 50000 50000` in the Overworld, the air block at `50175 13 49951` sometimes saved with
block light 1 and sometimes 0. This happened on CPU-only main (`5b9b9158449`) with the same blocks and light 0
at all six neighbours. Compare the light at generation time as well as the saved chunks. The cause is still unknown.

For throughput, run [`/pregen`](pregeneration.md) and look at two rates. The one it reports counts chunks *made*; the
last ones are still on their way to the disk then, so also count until the last region write. Take turns between the two
builds, with nothing else running: one other busy core costs about 7%. A log line that says "on the CPU" or "one terrain
tile at a time" means the GPU didn't do its share.

Measured on 2026-12-28 (commit `73f5be97c7c`, Ryzen 5 5600X, RTX 4060, Linux; `/pregen start 1600`, 40,401 Overworld
chunks, medians of 10 runs): 5,663 chunks a second made and 5,317 saved, with 64 CPU seconds a run. "Saved" is when the
system had the bytes, not when the disk did.

After merging main, the `fast` build at `45a49e33a29` ran the same 40,401-chunk workload with the setting off and
on. These are medians of three runs each, alternating the order, on the same machine with a 60 FPS cap. Compare
the two rows within this build because the earlier measurements used the release profile. These measurements
predate verification of every compressed stream and the switch to staged mesh uploads.

| GPU Chunk Loading | Generated chunks/s | Saved chunks/s | CPU seconds through the last write |
| --- | ---: | ---: | ---: |
| Off | 1,827 | 1,800 | 221.1 |
| On | 5,377 | 5,004 | 67.1 |

## What limits it

The CPU. Of the workers' 49 CPU seconds in the release profile, 39 are decoration: ores 11, trees 9, the rest spread thin. The GPU is
busy about 80% of the time.

Tried in the real game and left out:

- **Decoration on the GPU.** Correct, but many times slower: features depend on the ones before them, so little of it runs
  side by side. Ores alone took 0.37 ms of GPU time a chunk at best.
- **More workers, or a wider band.** No gain: the cores are full.
- **Deflate shaders with less work.** 35% shorter by the GPU's clock, yet the game was 4% slower. Judge a shader by the
  game's rate: its clock misleads while programs overlap.
- **Small changes to decoration, full LTO and a higher inline limit.** None improved saved throughput consistently.

## What to measure next

These are leads from the 40,401-chunk Overworld run above and earlier profiles on the same machine. The stages
overlap, so time saved in one stage may leave the final write just as late. Compare alternating runs with the same
seed, area, worker count and frame limit. Record both rates, CPU time, peak memory and any GPU fallbacks.

1. **Save compression.** The deflate thread was busy 89% of the time in one trace. The last writes followed generation
   by 0.3–0.5 seconds. Trace the queue depth and time spent waiting for batches, GPU results and region writes.
   Distinguish a full queue that stalls generation from a short queue that drains after generation finishes.
2. **Idle workers.** Line up gaps in the server's scheduling passes with post-processing, other tick work and the
   return of finished jobs. Check whether ready work waits behind the decoration limit (64 chunks per worker,
   including results the server hasn't collected). Shorter post-processing slices reduced long gaps in one trial
   without a clear gain in saved throughput. Check player join latency too, since joining players share the chunk pump.
3. **Ores.** Profile repeated block lookups and placement tests in CPU decoration first. Ores cost about 11 CPU
   seconds per run. Keep the order of random draws and writes, including across chunk boundaries.
4. **Tree edges and placement.** Count redundant neighbour checks and repeated height and block queries. A check
   that leaves a block unchanged can still schedule a fluid tick. Compare saved blocks and scheduled block and
   fluid ticks by position, type and priority, including waterlogged trees in a mangrove swamp.
5. **Direct mesh copies.** Revisit transfers between Vulkan devices with explicit queue ownership transfers in
   both directions and synchronization before reusing each range. Check the renderer's readbacks on multiple
   drivers and measure frame times while moving through new terrain.
