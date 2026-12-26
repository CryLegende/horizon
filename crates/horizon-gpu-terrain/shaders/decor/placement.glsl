// Placed features (`worldgen/placement.rs`, `feature_graph.rs`): the modifier chain, and the selectors that
// choose other placed features. Each position a modifier sends on goes through the rest of the chain before
// the next one. A shader includes the kinds it runs and defines `place_leaf`.
#include "noise.glsl"
#include "predicate.glsl"
#include "values.glsl"

const uint MODIFIER_COUNT = 0u, MODIFIER_RARITY = 1u, MODIFIER_IN_SQUARE = 2u, MODIFIER_HEIGHT_RANGE = 3u,
    MODIFIER_BIOME = 4u, MODIFIER_NOISE_BASED_COUNT = 5u, MODIFIER_NOISE_THRESHOLD_COUNT = 6u, MODIFIER_HEIGHTMAP = 7u,
    MODIFIER_SURFACE_RELATIVE = 8u, MODIFIER_WATER_DEPTH = 9u, MODIFIER_OFFSET = 10u, MODIFIER_RANDOM_CHANCE = 11u,
    MODIFIER_PREDICATE = 12u, MODIFIER_ENVIRONMENT_SCAN = 13u, MODIFIER_RANDOMLY_SELECTED = 14u, MODIFIER_CUBOID = 15u;
const uint MODIFIER_WORDS = 6u;
const int HEIGHT_CONSTANT = 0, HEIGHT_UNIFORM = 1, HEIGHT_TRAPEZOID = 2, HEIGHT_BIASED = 3, HEIGHT_VERY_BIASED = 4;
// `Feature.kind` of a row that chooses other rows; lower ones are `place_leaf`'s.
const uint NODE_NOOP = 16u, NODE_SEQUENCE = 17u, NODE_OVERLAY = 18u, NODE_CHANCE = 19u, NODE_UNIFORM = 20u,
    NODE_BOOLEAN = 21u, NODE_WEIGHTED = 22u;
// `decor.rs` refuses what is deeper.
const uint LEVELS = 40u, CALLS = 5u;
struct Feature { uint first, modifiers, kind, config; };
layout(scalar, binding = 16) readonly buffer Features { Feature features[]; };
layout(scalar, binding = 17) readonly buffer Allowed { uint allowed[]; };  // `level.biome_words` words of feature bits a biome

// Places the feature of `config` at `p`; false where nothing was.
bool place_leaf(inout Random r, uint kind, uint config, ivec3 p);

// What a modifier sends on: `left` times `p`, or a cuboid's positions from it.
struct Sent { ivec3 p; uint left; uint cuboid; };

// `HeightProvider.sample`, the anchors resolved.
int sample_height(inout Random r, int provider, int low, int high, int inner) {
    if (provider == HEIGHT_CONSTANT) return low;
    if (provider == HEIGHT_UNIFORM) return low > high ? low : next_between(r, low, high);
    if (provider == HEIGHT_TRAPEZOID) {
        if (low > high) return low;
        int range = high - low;
        if (inner >= range) return next_between(r, low, high);
        int slope = (range - inner) / 2;
        int left = next_between(r, 0, range - slope);
        return low + left + next_between(r, 0, slope);
    }
    int range = high - low - inner + 1;
    if (range <= 0) return low;
    if (provider == HEIGHT_BIASED) {
        int first = next_int(r, range);
        return next_int(r, first + inner) + low;
    }
    int first = low + inner >= high ? low + inner : next_between(r, low + inner, high);
    int second = low >= first - 1 ? low : next_between(r, low, first - 1);
    int last = second - 1 + inner;
    return low >= last ? low : next_between(r, low, last);
}
// `BiomeInfoNoise` at `x`, `z` over `by`.
double info_noise(ivec3 p, double by) {
    return double(simplex_at(level.info_table, divide_exact(double(p.x), by), divide_exact(double(p.z), by)));
}
Sent modify(inout Random r, uint at, uint feature, ivec3 p) {
    for (;;) {
        uint a = data[at + 1u], b = data[at + 2u], c = data[at + 3u], d = data[at + 4u], e = data[at + 5u];
        Sent one = Sent(p, 1u, 0u), none = Sent(p, 0u, 0u);
        switch (data[at]) {
        case MODIFIER_COUNT: return Sent(p, uint(max(sample_int(r, a), 0)), 0u);
        case MODIFIER_RARITY: return next_float(r) < 1.0 / float(int(a)) ? one : none;
        case MODIFIER_IN_SQUARE: {
            one.p.x += next_int(r, 16);
            one.p.z += next_int(r, 16);
            return one;
        }
        case MODIFIER_HEIGHT_RANGE: one.p.y = sample_height(r, int(a), int(b), int(c), int(d)); return one;
        case MODIFIER_BIOME:
            return (allowed[biome(p) * level.biome_words + (feature >> 5)] >> (feature & 31u) & 1u) != 0u ? one : none;
        case MODIFIER_NOISE_BASED_COUNT: {
            double noise = info_noise(p, packDouble2x32(uvec2(b, c)));
            int count = int(ceil((noise + packDouble2x32(uvec2(d, e))) * double(int(a))));
            return Sent(p, uint(max(count, 0)), 0u);
        }
        case MODIFIER_NOISE_THRESHOLD_COUNT: {
            int count = int(info_noise(p, 200.0lf) < packDouble2x32(uvec2(a, b)) ? c : d);
            return Sent(p, uint(max(count, 0)), 0u);
        }
        case MODIFIER_HEIGHTMAP: {
            one.p.y = height(a, p.x, p.z);
            return one.p.y > MIN_Y ? one : none;
        }
        case MODIFIER_SURFACE_RELATIVE: {
            int surface = height(a, p.x, p.z);
            return surface + int(b) <= p.y && p.y <= surface + int(c) ? one : none;
        }
        case MODIFIER_WATER_DEPTH: {
            int floor_ = height(OCEAN_FLOOR, p.x, p.z);
            return height(WORLD_SURFACE, p.x, p.z) - floor_ <= int(a) ? one : none;
        }
        case MODIFIER_OFFSET: {
            one.p.x += sample_int(r, a);
            one.p.y += sample_int(r, b);
            one.p.z += sample_int(r, c);
            return one;
        }
        case MODIFIER_RANDOM_CHANCE: return next_float(r) < uintBitsToFloat(a) ? one : none;
        case MODIFIER_PREDICATE: return passes(a, p) ? one : none;
        case MODIFIER_ENVIRONMENT_SCAN: {
            if (!passes(c, p)) return none;
            for (int i = 0; i < int(d); i++) {
                if (passes(b, one.p)) return one;
                one.p.y += a != 0u ? 1 : -1;
                if (one.p.y < MIN_Y || one.p.y > MAX_Y) return none;
                if (!passes(c, one.p)) break;
            }
            return passes(b, one.p) ? one : none;
        }
        // Another of its modifiers: `a` of them, listed at `b`.
        case MODIFIER_RANDOMLY_SELECTED: at = data[b + uint(next_int(r, int(a)))]; continue;
        case MODIFIER_CUBOID: {
            int ny = sample_int(r, b);
            int nx = sample_int(r, a);
            int nz = sample_int(r, a);
            if (nx <= 0 || ny <= 0 || nz <= 0) return none;
            return Sent(p, uint(nx * ny * nz), uint(nx | ny << 8 | nz << 16) | c << 24 | d << 25);
        }
        default: atomicOr(failed, FAILED_UNSUPPORTED); return none;
        }
    }
}
// The position `i` of a cuboid's, in x, y, z order; false for one it leaves out.
bool in_cuboid(uint cuboid, uint i, inout ivec3 p) {
    ivec3 n = ivec3(cuboid & 255u, cuboid >> 8 & 255u, cuboid >> 16 & 255u);
    ivec3 at = ivec3(int(i) / (n.y * n.z), int(i) / n.z % n.y, int(i) % n.z);
    bool x = at.x == 0 || at.x == n.x - 1, y = at.y == 0 || at.y == n.y - 1, z = at.z == 0 || at.z == n.z - 1;
    if ((cuboid >> 24 & 1u) == 0u && int(x) + int(y) + int(z) >= 2) return false;
    if ((cuboid >> 25 & 1u) == 0u && !(x || y || z)) return false;
    p += at;
    return true;
}

// The walk's stacks: a level per modifier of every chain open, a call per chain.
Sent walk_levels[LEVELS];
uint walk_total[LEVELS];
struct Call { uint row, base, next; bool any, all; ivec3 p; };
Call calls[CALLS];

// The placed feature of row `root` from `origin`; `identity` is what its biome filters ask for.
bool walk(inout Random r, uint root, uint identity, ivec3 origin) {
    uint c = 0u, top = 0u;
    calls[0] = Call(root, 0u, 0u, false, false, origin);
    walk_levels[0] = Sent(origin, 1u, 0u);
    bool returned = false, result = false;
    for (;;) {
        Feature f = features[calls[c].row];
        uint child = 0u;  // a row to call; 0 is never one
        if (returned) {
            returned = false;
            uint config = f.config;
            if (f.kind == NODE_SEQUENCE) {
                if (result) {
                    if (calls[c].next < data[config]) child = data[config + 1u + calls[c].next++];
                    else calls[c].any = true;
                }
            } else if (f.kind == NODE_OVERLAY) {
                calls[c].all = calls[c].all || result;
                if (calls[c].next < data[config]) child = data[config + 1u + calls[c].next++];
                else calls[c].any = calls[c].any || calls[c].all;
            } else {
                calls[c].any = calls[c].any || result;
            }
            if (child == 0u) continue;
        } else {
            if (walk_levels[top].left == 0u) {
                if (top != calls[c].base) {
                    top--;
                    continue;
                }
                if (c == 0u) return calls[0].any;
                result = calls[c].any;
                returned = true;
                c--;
                top = calls[c].base + features[calls[c].row].modifiers;
                continue;
            }
            uint left = --walk_levels[top].left;
            ivec3 p = walk_levels[top].p;
            if (walk_levels[top].cuboid != 0u && !in_cuboid(walk_levels[top].cuboid, walk_total[top] - 1u - left, p)) continue;
            uint depth = top - calls[c].base;
            if (depth < f.modifiers) {
                Sent sent = modify(r, f.first + depth * MODIFIER_WORDS, identity, p);
                walk_levels[++top] = sent;
                walk_total[top] = sent.left;
                continue;
            }
            if (f.kind < NODE_NOOP) {
                bool placed = place_leaf(r, f.kind, f.config, p);
                calls[c].any = calls[c].any || placed;
                continue;
            }
            uint config = f.config;
            calls[c].p = p;
            calls[c].next = 1u;
            calls[c].all = false;
            switch (f.kind) {
            case NODE_NOOP: calls[c].any = true; break;
            case NODE_SEQUENCE:
            case NODE_OVERLAY:
                if (data[config] > 0u) child = data[config + 1u];
                else if (f.kind == NODE_SEQUENCE) calls[c].any = true;
                break;
            // count, (chance, row) pairs, the fallback
            case NODE_CHANCE: {
                uint count = data[config], i = 0u;
                while (i < count && !(next_float(r) < uintBitsToFloat(data[config + 1u + i * 2u]))) i++;
                child = data[config + (i < count ? 2u + i * 2u : 1u + count * 2u)];
                break;
            }
            case NODE_UNIFORM: child = data[config + 1u + uint(next_int(r, int(data[config])))]; break;
            case NODE_BOOLEAN: child = data[config + (bits(r, 1u) != 0u ? 0u : 1u)]; break;
            case NODE_WEIGHTED:
                if (data[config] > 0u) child = weighted(r, config);
                break;
            default: atomicOr(failed, FAILED_UNSUPPORTED); break;
            }
            if (child == 0u) continue;
        }
        if (c + 1u >= CALLS || top + 8u >= LEVELS) {
            atomicOr(failed, FAILED_CHAIN);
            return false;
        }
        ivec3 p = calls[c].p;
        calls[++c] = Call(child, ++top, 0u, false, false, p);
        walk_levels[top] = Sent(p, 1u, 0u);
    }
}
// The running item's feature, at its chunk's corner.
void run_feature() {
    Random r = item_random();
    Item it = items[item];
    walk(r, it.feature, it.feature, ivec3(it.centre.x << 4, MIN_Y, it.centre.y << 4));
}
