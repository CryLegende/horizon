// Int providers, height providers and state providers, all from `data`, each drawing as the CPU does.
const uint INT_CONSTANT = 0u, INT_UNIFORM = 1u, INT_BIASED = 2u, INT_VERY_BIASED = 3u, INT_TRAPEZOID = 4u,
    INT_WEIGHTED = 5u, INT_CLAMPED = 6u;

// `IntProvider::sample` of all but a weighted list or a clamp.
int sample_plain(inout Random r, uint at) {
    uint type = data[at];
    int a = int(data[at + 1u]), b = int(data[at + 2u]), c = int(data[at + 3u]);
    if (type == INT_UNIFORM) return next_between(r, a, b);
    if (type == INT_BIASED || type == INT_VERY_BIASED) {
        int value = next_int(r, b - a + 1);
        value = next_int(r, value + 1);
        if (type == INT_VERY_BIASED) value = next_int(r, value + 1);
        return a + value;
    }
    if (type == INT_TRAPEZOID) {
        if (c == 0 && b == -a) {
            int left = next_int(r, b + 1);
            return left - next_int(r, b + 1);
        }
        int range = b - a;
        if (c == range) return next_between(r, a, b);
        int slope = (range - c) / 2;
        int left = next_between(r, 0, range - slope);
        return a + left + next_between(r, 0, slope);
    }
    return a;
}
// A weighted list: the total, the count, then (weight, value) pairs. Says which value.
uint weighted(inout Random r, uint at) {
    int left = next_int(r, int(data[at]));
    uint entry = at + 2u;
    while (left >= int(data[entry])) {
        left -= int(data[entry]);
        entry += 2u;
    }
    return data[entry + 1u];
}
int sample_int(inout Random r, uint at) {
    if (data[at] == INT_WEIGHTED) at = weighted(r, at + 1u);
    if (data[at] != INT_CLAMPED) return sample_plain(r, at);
    int value = sample_plain(r, data[at + 1u]);
    int low = int(data[at + 2u]), high = int(data[at + 3u]);
    return value < low ? low : min(value, high);
}

const uint NO_STATE = 0xffffffffu;
const uint STATE_SIMPLE = 0u, STATE_WEIGHTED = 1u, STATE_RANDOM_BLOCK = 2u, STATE_NOISE = 3u, STATE_THRESHOLD = 4u,
    STATE_DUAL = 5u, STATE_ROTATED = 6u, STATE_RANDOMIZED = 7u, STATE_RULES = 8u;

// Which of `count` a noise picks (`state_provider/noise.rs`).
uint noise_index(float noise, uint count) {
    return uint(clamp((1.0 + noise) / 2.0, 0.0, uintBitsToFloat(0x3f7ff972u)) * float(count));
}
// A provider that draws from no other.
uint provide_source(inout Random r, uint at, ivec3 p) {
    switch (data[at]) {
    case STATE_SIMPLE: return data[at + 1u];
    case STATE_WEIGHTED: return weighted(r, at + 1u);
    case STATE_RANDOM_BLOCK: {
        uint count = data[at + 1u];
        return count == 0u ? NO_STATE : data[at + 2u + uint(next_int(r, int(count)))];
    }
    // noise, scale, count, states
    case STATE_NOISE: {
        double scale = double(uintBitsToFloat(data[at + 2u]));
        float noise = noise3(data[at + 1u], dvec3(p) * scale);
        return data[at + 4u + noise_index(noise, data[at + 3u])];
    }
    // noise, scale, threshold, chance, default, low count, high count, low, high
    case STATE_THRESHOLD: {
        double scale = double(uintBitsToFloat(data[at + 2u]));
        uint low = data[at + 6u], high = data[at + 7u];
        if (noise3(data[at + 1u], dvec3(p) * scale) < uintBitsToFloat(data[at + 3u]))
            return data[at + 8u + uint(next_int(r, int(low)))];
        if (next_float(r) < uintBitsToFloat(data[at + 4u])) return data[at + 8u + low + uint(next_int(r, int(high)))];
        return data[at + 5u];
    }
    // noise, scale, variety low and high, slow noise, slow scale, count, states
    case STATE_DUAL: {
        float slow_scale = uintBitsToFloat(data[at + 6u]);
        // The slow path multiplies at float precision.
        vec3 slow = vec3(p) * slow_scale;
        double fraction = (double(noise3(data[at + 5u], dvec3(slow))) - -1.0lf) / 2.0lf;
        double low = double(int(data[at + 3u])), high = double(int(data[at + 4u]) + 1);
        int count = int(fraction < 0.0lf ? low : fraction > 1.0lf ? high : low + fraction * (high - low));
        if (count <= 0) break;
        double scale = double(uintBitsToFloat(data[at + 2u]));
        uint selected = noise_index(noise3(data[at + 1u], dvec3(p) * scale), uint(count));
        ivec3 offset = ivec3(p.x + int(selected) * 54545, p.y, p.z + int(selected) * 34234);
        vec3 there = vec3(offset) * slow_scale;
        return data[at + 8u + noise_index(noise3(data[at + 5u], dvec3(there)), data[at + 7u])];
    }
    }
    atomicOr(failed, FAILED_UNSUPPORTED);
    return NO_STATE;
}
// The value a table (a count, then records of `width` words that start with a state, in order) has for `state`.
uint record_of(uint table, uint width, uint state) {
    uint low = 0u, high = data[table];
    while (low < high) {
        uint mid = (low + high) / 2u;
        if (data[table + 1u + mid * width] < state) low = mid + 1u;
        else high = mid;
    }
    return table + 1u + low * width;
}
// A rotation or a random property around a source.
uint provide_wrapped(inout Random r, uint at, ivec3 p) {
    uint type = data[at];
    // direction (6: drawn), source, table of each state's six turns
    if (type == STATE_ROTATED) {
        uint direction = data[at + 1u];
        if (direction == 6u) direction = uint(next_int(r, 6));
        uint state = provide_source(r, data[at + 2u], p);
        return data[record_of(data[at + 3u], 7u, state) + 1u + direction];
    }
    // values, source, table, width: of each state whether it draws, the lowest value and the state for each
    if (type == STATE_RANDOMIZED) {
        uint state = provide_source(r, data[at + 2u], p);
        uint record = record_of(data[at + 3u], data[at + 4u], state);
        if (data[record + 1u] == 0u) return state;
        int value = sample_int(r, data[at + 1u]);
        return data[record + 3u + uint(value - int(data[record + 2u]))];
    }
    return provide_source(r, at, p);
}
// `get_optional_state`: a rule based provider is a count, the fallback (0: none) and (predicate, provider) pairs.
uint provide(inout Random r, uint at, ivec3 p) {
    if (data[at] != STATE_RULES) return provide_wrapped(r, at, p);
    for (uint i = 0u; i < data[at + 1u]; i++) {
        if (!passes(data[at + 3u + i * 2u], p)) continue;
        uint state = provide_wrapped(r, data[at + 4u + i * 2u], p);
        if (state != NO_STATE) return state;
    }
    return data[at + 2u] == 0u ? NO_STATE : provide_wrapped(r, data[at + 2u], p);
}
