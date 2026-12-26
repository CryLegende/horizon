// The world a decoration item sees (docs/gpu-chunk-loading.md, "Decoration on the GPU"). A feature kind
// is written against this file alone:
//   block(p), set_block(p, state, flags), height(map, x, z), biome(p), event(type, p, value),
//   Random and its draws, level_next_int, and the block facts and sets.
// Two backends fill in the four that touch blocks: `serial.glsl` writes in place, one item after the
// other; `rounds.glsl` (BACKEND_ROUNDS) runs all items at once and versions their writes.
#extension GL_ARB_gpu_shader_int64 : require
#extension GL_EXT_scalar_block_layout : require
#extension GL_EXT_shader_16bit_storage : require
#extension GL_EXT_shader_explicit_arithmetic_types_int16 : require

const int MIN_Y = -64, MAX_Y = 319;
const uint SECTIONS = 24u, CHUNK_CELLS = 98304u;
// HeightmapType's order.
const uint WORLD_SURFACE_WG = 0u, WORLD_SURFACE = 1u, OCEAN_FLOOR_WG = 2u, OCEAN_FLOOR = 3u, MOTION_BLOCKING = 4u,
    MOTION_BLOCKING_NO_LEAVES = 5u;
// `facts`: a bit per heightmap the state counts for (0-5), then these.
const uint MARKS_SELF = 1u << 8, MARKS_ABOVE = 1u << 9;
const uint EVENT_POSTPROCESS = 0u, EVENT_BLOCK_TICK = 1u, EVENT_FLUID_TICK = 2u;
const uint FAILED_OUTSIDE = 1u, FAILED_FULL_LOG = 2u, FAILED_CHAIN = 4u, FAILED_UNSUPPORTED = 8u;
const uint KIND_REPLAY = 0u, KIND_SPRING = 1u, KIND_SYNTHETIC = 2u, KIND_SIMPLE_BLOCK = 3u, KINDS = 4u;

// One placed feature (or anything replayed) of one centre chunk. Items are in decoration order, and so
// are their logs.
struct Item {
    uint seed_lo, seed_hi;  // set_feature_seed's
    ivec2 centre;           // its chunk
    uint centre_slot;       // in `centres`
    uint feature;           // identity, what `biome` asks for
    uint kind, config;
    uint log_first, log_room, events_first, events_room;
    uint reads_first, reads_room;  // rounds only
};
// What the items of one centre chunk hand on: the region's own random and WorldgenRandom's cached Gaussian.
struct Centre { uvec4 level; double gaussian; uint has_gaussian, unused; };
struct Event { uint type; ivec3 pos; uint value; };

layout(scalar, binding = 0) readonly buffer Level {
    ivec2 area;  // the chunk in slot 0; slots go row by row
    int width;
    uint air, cave_air, void_air;
    uvec2 biome_seed;
    uint set_words, biome_words;
    uint items, chunks;
    uint shaded, replayed;          // items of either sort
    uint fixed_mask, moving_mask;   // the two version tables' sizes less one (rounds)
    uint leaves;                    // the synthetic kind's block
    uint info_table;                // where the biome information noise's permutations start in `data`
} level;
layout(scalar, binding = 1) buffer Atlas { uint16_t atlas[]; };       // CHUNK_CELLS a chunk, (y << 8 | z << 4 | x)
layout(scalar, binding = 2) buffer Counts { uint counts[]; };         // blocks not air, per section
layout(scalar, binding = 3) buffer Heights { int heights[]; };        // 6 maps of 256 first free y per chunk
layout(scalar, binding = 4) readonly buffer Biomes { uint16_t biomes[]; };  // 1536 quarts a chunk, (y << 4 | z << 2 | x)
layout(scalar, binding = 5) readonly buffer Full { uint full_chunks[]; };    // a bit per chunk: writes change nothing
layout(scalar, binding = 6) readonly buffer Facts { uint facts[]; };
layout(scalar, binding = 7) readonly buffer Sets { uint sets[]; };    // `level.set_words` words of state bits a set
layout(scalar, binding = 8) readonly buffer Items { Item items[]; };
layout(scalar, binding = 9) buffer Centres { Centre centres[]; };
layout(scalar, binding = 10) buffer Log { uvec2 log_[]; };            // cell, state | section-only << 16
layout(scalar, binding = 11) buffer LogCounts { uint log_count[]; };
layout(scalar, binding = 12) buffer Events { Event events_[]; };
layout(scalar, binding = 13) buffer EventCounts { uint event_count[]; };
layout(scalar, binding = 14) buffer Failed { uint failed; };
layout(scalar, binding = 15) readonly buffer Data { uint data[]; };  // the tables of every kind (`decor.rs`)
layout(push_constant) uniform Push { uint first, count, spare, other; } push;

uint item;  // the one this invocation runs
// Where its changes and requests go.
uint log_at, log_count_at, events_at, events_count_at;

bool is_air(uint state) { return (facts[state] & 1u << WORLD_SURFACE) == 0u; }
bool counts_for(uint state, uint map) { return (facts[state] & 1u << map) != 0u; }
bool in_set(uint set_, uint state) { return (sets[set_ * level.set_words + (state >> 5)] >> (state & 31u) & 1u) != 0u; }

// ---- WorldgenRandom over xoroshiro128++
struct Random { uint64_t lo, hi; };
uint64_t rotl(uint64_t v, uint n) { return (v << n) | (v >> (64u - n)); }
uint64_t mix(uint64_t v) {
    v = (v ^ (v >> 30)) * 0xbf58476d1ce4e5b9UL;
    v = (v ^ (v >> 27)) * 0x94d049bb133111ebUL;
    return v ^ (v >> 31);
}
Random seeded(uint64_t seed) {
    uint64_t lo = seed ^ 0x6a09e667f3bcc909UL;
    Random r = Random(mix(lo), mix(lo + 0x9e3779b97f4a7c15UL));
    if ((r.lo | r.hi) == 0UL) r = Random(0x9e3779b97f4a7c15UL, 0x6a09e667f3bcc909UL);
    return r;
}
uint bits(inout Random r, uint count) {
    uint64_t lo = r.lo, hi = r.hi ^ r.lo;
    uint64_t result = rotl(r.lo + r.hi, 17u) + lo;
    r.lo = rotl(lo, 49u) ^ hi ^ (hi << 21);
    r.hi = rotl(hi, 28u);
    return uint(result >> 32) >> (32u - count);
}
int next_int(inout Random r, int bound) {
    if ((bound & (bound - 1)) == 0) return int((uint64_t(bound) * uint64_t(bits(r, 31u))) >> 31);
    for (;;) {
        uint draw = bits(r, 31u);
        uint value = draw % uint(bound);
        if (draw - value + uint(bound - 1) < 0x80000000u) return int(value);
    }
}
int next_between(inout Random r, int low, int high) { return next_int(r, high - low + 1) + low; }
float next_float(inout Random r) { return float(bits(r, 24u)) * uintBitsToFloat(0x33800000u); }
double next_double(inout Random r) {
    uint64_t high = uint64_t(bits(r, 26u)) << 27;
    return double(high + uint64_t(bits(r, 27u))) * packDouble2x32(uvec2(0u, 0x3ca00000u));
}
// The random of the running item; a kind started from elsewhere (a structure's piece, a sapling) passes
// its own instead. The Gaussian cache it also survives re-seeding lives in `centres`: a kind that draws
// Gaussians reads and writes it there.
Random item_random() { return seeded(packUint2x32(uvec2(items[item].seed_lo, items[item].seed_hi))); }
// The region's random, shared by the items of a centre chunk.
int level_next_int(int bound) {
#ifdef BACKEND_ROUNDS
    // Its place in the order of a centre's items isn't versioned yet.
    atomicOr(failed, FAILED_UNSUPPORTED);
#endif
    uint c = items[item].centre_slot;
    Random r = Random(packUint2x32(centres[c].level.xy), packUint2x32(centres[c].level.zw));
    int value = next_int(r, bound);
    centres[c].level = uvec4(unpackUint2x32(r.lo), unpackUint2x32(r.hi));
    return value;
}

// ---- places
// The chunk's slot, or -1 outside the atlas (which no item may reach).
int chunk_slot(int x, int z) {
    ivec2 c = ivec2(x >> 4, z >> 4) - level.area;
    if (uint(c.x) >= uint(level.width) || uint(c.y) >= uint(level.width)) {
        atomicOr(failed, FAILED_OUTSIDE);
        return -1;
    }
    return c.y * level.width + c.x;
}
uint cell_of(int chunk, ivec3 p) { return uint(chunk) * CHUNK_CELLS + uint((p.y - MIN_Y) << 8 | (p.z & 15) << 4 | (p.x & 15)); }
uint section_of(uint cell) { return cell / CHUNK_CELLS * SECTIONS + (cell % CHUNK_CELLS >> 12); }
uint column_of(uint chunk, uint map, int x, int z) { return (chunk * 6u + map) * 256u + uint((z & 15) << 4 | (x & 15)); }

void event(uint type, ivec3 p, uint value) {
    uint n = event_count[events_count_at];
    if (n >= items[item].events_room) {
        atomicOr(failed, FAILED_FULL_LOG);
        return;
    }
    events_[events_at + n] = Event(type, p, value);
    event_count[events_count_at] = n + 1u;
}
void log_write(uint cell, uint state) {
    uint n = log_count[log_count_at];
    if (n >= items[item].log_room) {
        atomicOr(failed, FAILED_FULL_LOG);
        return;
    }
    log_[log_at + n] = uvec2(cell, state);
    log_count[log_count_at] = n + 1u;
}
// `WorldGenRegion.setBlock`'s mark, unless UPDATE_KNOWN_SHAPE.
void mark_written(ivec3 p, uint state, uint flags) {
    if ((flags & 16u) != 0u) return;
    if ((facts[state] & MARKS_SELF) != 0u) {
        if (p.y >= MIN_Y && p.y <= MAX_Y) event(EVENT_POSTPROCESS, p, 0u);
    } else if ((facts[state] & MARKS_ABOVE) != 0u) {
        if (p.y + 1 >= MIN_Y && p.y + 1 <= MAX_Y) event(EVENT_POSTPROCESS, p + ivec3(0, 1, 0), 0u);
    }
}
bool can_write(int x, int z) {
    ivec2 d = abs(ivec2(x >> 4, z >> 4) - items[item].centre);
    return d.x <= 1 && d.y <= 1;
}

// ---- BiomeZoom.quart_at_block over the quart biomes
uint quart_biome(ivec3 q) {
    int chunk = chunk_slot(q.x << 2, q.z << 2);
    if (chunk < 0) return 0u;
    return uint(biomes[chunk * 1536 + (clamp(q.y + 16, 0, 95) << 4 | (q.z & 3) << 2 | (q.x & 3))]);
}
int64_t lcg(int64_t m) { return m * (m * 6364136223846793005L + 1442695040888963407L); }
double fiddle(int64_t m) {
    return (double(int((m >> 24) & 1023L)) / 1024.0lf - 0.5lf) * packDouble2x32(uvec2(0xcccccccdu, 0x3feccccc));
}
uint biome(ivec3 p) {
    p.y = clamp(p.y, MIN_Y, MAX_Y);
    ivec3 shifted = p - 2, base = shifted >> 2;
    uint first = quart_biome(base);
    bool same = true;
    for (int c = 1; c < 8 && same; c++) same = quart_biome(base + ivec3(c >> 2, c >> 1 & 1, c & 1)) == first;
    if (same) return first;
    int64_t seed = int64_t(packUint2x32(level.biome_seed));
    ivec3 fraction = shifted & 3;
    ivec3 best = base;
    double nearest = packDouble2x32(uvec2(0u, 0x7ff00000u));
    for (int c = 0; c < 8; c++) {
        ivec3 offset = ivec3(c >> 2, c >> 1 & 1, c & 1), quart = base + offset;
        int64_t m = seed;
        for (int i = 0; i < 6; i++) m = lcg(m) + int64_t(quart[i % 3]);
        dvec3 d = dvec3(fraction) / 4.0lf - dvec3(offset);
        d.x += fiddle(m);
        m = lcg(m) + seed;
        d.y += fiddle(m);
        m = lcg(m) + seed;
        d.z += fiddle(m);
        double distance = d.z * d.z + d.y * d.y + d.x * d.x;
        if (nearest > distance) {
            nearest = distance;
            best = quart;
        }
    }
    return quart_biome(best);
}

#ifdef BACKEND_ROUNDS
#include "rounds.glsl"
#else
#include "serial.glsl"
#endif
