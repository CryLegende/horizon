// Placement chains (`worldgen/placement.rs`): each position a modifier sends on goes through the rest of
// the chain before the next one. A further modifier is a case of `modify`.
const uint MODIFIER_COUNT = 0u, MODIFIER_RARITY = 1u, MODIFIER_IN_SQUARE = 2u, MODIFIER_HEIGHT_RANGE = 3u,
    MODIFIER_BIOME = 4u;
const int HEIGHT_CONSTANT = 0, HEIGHT_UNIFORM = 1, HEIGHT_TRAPEZOID = 2, HEIGHT_BIASED = 3, HEIGHT_VERY_BIASED = 4;
const uint CHAIN = 8u;  // the longest chain
struct Modifier {
    uint type;
    int a, b, c, d;  // count: min, max; rarity: chance; height_range: provider, min, max, inner or plateau
};
struct Feature { uint first, modifiers, kind, config; };
layout(scalar, binding = 15) readonly buffer Modifiers { Modifier modifiers[]; };
layout(scalar, binding = 16) readonly buffer Features { Feature features[]; };
layout(scalar, binding = 17) readonly buffer Allowed { uint allowed[]; };  // `level.biome_words` words of feature bits a biome

// `HeightProvider.sample`, the anchors resolved.
int sample_height(inout Random r, Modifier m) {
    int provider = m.a, low = m.b, high = m.c;
    if (provider == HEIGHT_CONSTANT) return low;
    if (provider == HEIGHT_UNIFORM) return low > high ? low : next_between(r, low, high);
    if (provider == HEIGHT_TRAPEZOID) {
        if (low > high) return low;
        int range = high - low;
        if (m.d >= range) return next_between(r, low, high);
        int slope = (range - m.d) / 2;
        int left = next_between(r, 0, range - slope);
        return low + left + next_between(r, 0, slope);
    }
    int inner = m.d, range = high - low - inner + 1;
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
// Moves `p` and says how many times the rest of the chain runs from there.
uint modify(inout Random r, Modifier m, uint feature, inout ivec3 p) {
    switch (m.type) {
    case MODIFIER_COUNT: return uint(m.a == m.b ? m.a : next_between(r, m.a, m.b));
    case MODIFIER_RARITY: return next_float(r) < 1.0 / float(m.a) ? 1u : 0u;
    case MODIFIER_IN_SQUARE: {
        int x = p.x + next_int(r, 16);
        int z = p.z + next_int(r, 16);
        p = ivec3(x, p.y, z);
        return 1u;
    }
    case MODIFIER_HEIGHT_RANGE: p.y = sample_height(r, m); return 1u;
    case MODIFIER_BIOME:
        return allowed[biome(p) * level.biome_words + (feature >> 5)] >> (feature & 31u) & 1u;
    default: atomicOr(failed, FAILED_UNSUPPORTED); return 0u;
    }
}
// Runs `place(r, config, p)` at every position the running item's chain sends on.
#define PLACE(place) do { \
    Item it = items[item]; \
    Feature f = features[it.feature]; \
    ivec3 at[CHAIN + 1u]; \
    uint left[CHAIN + 1u]; \
    at[0] = ivec3(it.centre.x << 4, MIN_Y, it.centre.y << 4); \
    left[0] = 1u; \
    uint depth = 0u; \
    for (;;) { \
        if (left[depth] == 0u) { \
            if (depth == 0u) break; \
            depth--; \
            continue; \
        } \
        left[depth]--; \
        ivec3 p = at[depth]; \
        if (depth == f.modifiers) { \
            place(r, it.config, p); \
            continue; \
        } \
        uint copies = modify(r, modifiers[f.first + depth], it.feature, p); \
        depth++; \
        at[depth] = p; \
        left[depth] = copies; \
    } \
} while (false)
