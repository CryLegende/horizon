// The rounds backend: every item runs at once and reads "the state of the cell as the last item before
// me left it"; its changes go to its log. Then an item runs again if a 4x4x4 cube (or column) it read was
// changed, against the round before, by an item before it, until none has to. What is left is what one
// item after the other would have done. The atlas stays as it was until the end.
//
// A change's place in the log buffer orders it: items' logs lie in item order, so "before me" is "below my
// first". Shader items have two halves (this run's and the one before).
layout(scalar, binding = 19) buffer Reads { uint reads[]; };            // what each item's last run read
layout(scalar, binding = 20) buffer ReadCounts { uint read_count[]; };
layout(scalar, binding = 21) buffer Halves { uint half_[]; };            // which side of its log is current
layout(scalar, binding = 22) buffer Lists { uint lists[]; };             // items to run, by kind; then all shader items, then replayed
layout(scalar, binding = 23) buffer Args {
    uvec4 run[3];      // indirect sizes, a kind; w: items
    uvec4 shaded_args; // all shader items
    uvec4 clear_args;  // the moving tables
    uint dirty[3];     // items the next round runs
    uint history[];    // items run, per round
} args;
layout(scalar, binding = 24) buffer Keys { uint keys[]; };    // the fixed table (replayed items), then the moving one
layout(scalar, binding = 25) buffer Chains { uint chains[]; };  // a key's last change + 1
layout(scalar, binding = 26) buffer Next { uint next_[]; };   // per change: the one linked before it + 1
// per cube: has fixed changes, has moving ones, the lowest item whose changes in it differ
layout(scalar, binding = 27) buffer Cubes { uint cubes[]; };
// per section: the first change that puts a block there (fixed, moving), the lowest item that changed that
layout(scalar, binding = 28) buffer Filled { uint filled[]; };
// per column: the highest y + 65 written with heightmaps (fixed, moving), the lowest item whose changes differ
layout(scalar, binding = 29) buffer Columns { uint columns[]; };

const uint CUBES = 1536u, READ_COLUMN = 1u << 30, READ_SECTION = 1u << 31, NONE = 0xffffffffu;

uint64_t own_cubes;  // of this run's changes, a bit for a cube's number modulo 64
uint reads_n;

uint cube_of(uint cell) {
    uint inside = cell % CHUNK_CELLS;
    return cell / CHUNK_CELLS * CUBES + ((inside >> 10) << 4 | (inside >> 6 & 3u) << 2 | (inside >> 2 & 3u));
}
uint column_at(uint cell) { return cell / CHUNK_CELLS * 256u + (cell & 255u); }
uint hash_of(uint cell) { return cell * 0x9e3779b1u ^ cell >> 15; }
void version_insert(uint base, uint mask, uint node) {
    uint key = log_[node].x + 1u, h = hash_of(log_[node].x) & mask;
    for (;;) {
        uint was = atomicCompSwap(keys[base + h], 0u, key);
        if (was == 0u || was == key) break;
        h = (h + 1u) & mask;
    }
    next_[node] = atomicExchange(chains[base + h], node + 1u);
}
// The highest change of `cell` below `bound`, as its place + 1.
void version_find(uint base, uint mask, uint cell, uint bound, inout uint best) {
    uint h = hash_of(cell) & mask;
    for (;;) {
        uint key = keys[base + h];
        if (key == 0u) return;
        if (key == cell + 1u) break;
        h = (h + 1u) & mask;
    }
    for (uint n = chains[base + h]; n != 0u; n = next_[n - 1u])
        if (n - 1u < bound && n > best) best = n;
}
uint latest(uint cell, uint bound) {
    uint best = 0u;
    version_find(0u, level.fixed_mask, cell, bound, best);
    version_find(level.fixed_mask + 1u, level.moving_mask, cell, bound, best);
    return best;
}

uint noted[64];  // what was read lately, so each is listed about once
void note_read(uint what) {
    uint at = items[item].reads_first, lately = (what ^ what >> 6) & 63u;
    if (noted[lately] == what) return;
    noted[lately] = what;
    if (reads_n >= items[item].reads_room) {
        atomicOr(failed, FAILED_FULL_LOG);
        return;
    }
    reads[at + reads_n++] = what;
}
// The state at `cell` as the items before, and this one so far, left it.
uint state_at(uint cell) {
    uint cube = cube_of(cell);
    note_read(cube);
    if ((own_cubes >> (cube & 63u) & 1UL) != 0UL)
        for (uint i = log_count[log_count_at]; i > 0u; i--)
            if (log_[log_at + i - 1u].x == cell) return log_[log_at + i - 1u].y & 0xffffu;
    if ((cubes[cube * 3u] | cubes[cube * 3u + 1u]) != 0u) {
        uint best = latest(cell, items[item].log_first);
        if (best != 0u) return log_[best - 1u].y & 0xffffu;
    }
    return uint(atlas[cell]);
}
// Whether the section has a block, which a change before this item's may have put there.
bool section_filled(uint section) {
    if (counts[section] != 0u) return true;
    note_read(section | READ_SECTION);
    uint bound = items[item].log_first;
    if (filled[section * 3u] < bound || filled[section * 3u + 1u] < bound) return true;
    for (uint i = 0u; i < log_count[log_count_at]; i++)
        if (section_of(log_[log_at + i].x) == section && !is_air(log_[log_at + i].y & 0xffffu)) return true;
    return false;
}
uint block(ivec3 p) {
    if (p.y < MIN_Y || p.y > MAX_Y) return level.void_air;
    int chunk = chunk_slot(p.x, p.z);
    if (chunk < 0) return level.void_air;
    uint cell = cell_of(chunk, p), state = state_at(cell);
    return is_air(state) && !section_filled(section_of(cell)) ? level.air : state;
}
// Base heights, unless a column has changes: then down from the higher of the two.
int height(uint map, int x, int z) {
    int chunk = chunk_slot(x, z);
    if (chunk < 0) return MIN_Y;
    uint at = column_of(uint(chunk), map, x, z);
    int first = heights[at];
    if (map == WORLD_SURFACE_WG || map == OCEAN_FLOOR_WG) return first;
    uint column = uint(chunk) * 256u + uint((z & 15) << 4 | (x & 15));
    note_read(column | READ_COLUMN);
    uint top = max(columns[column * 3u], columns[column * 3u + 1u]);
    uint own = 0u;
    for (uint i = 0u; i < log_count[log_count_at]; i++) {
        uint cell = log_[log_at + i].x;
        if (column_at(cell) == column) own = max(own, (cell % CHUNK_CELLS >> 8) + 1u);
    }
    top = max(top, own);
    if (top == 0u) return first;
    int y = max(first - 1, int(top) - 65);
    while (y >= MIN_Y && !counts_for(state_at(cell_of(chunk, ivec3(x, y, z))), map)) y--;
    return y + 1;
}
bool set_block(ivec3 p, uint state, uint flags) {
    if (!can_write(p.x, p.z)) return false;
    int chunk = chunk_slot(p.x, p.z);
    if (chunk < 0) return false;
    if ((full_chunks[chunk >> 5] >> (chunk & 31) & 1u) != 0u) return true;
    if (p.y >= MIN_Y && p.y <= MAX_Y) {
        uint cell = cell_of(chunk, p), old = state_at(cell);
        if (old != state && !(state == level.air && !section_filled(section_of(cell)))) {
            log_write(cell, state);
            own_cubes |= 1UL << (cube_of(cell) & 63u);
        }
    }
    mark_written(p, state, flags);
    return true;
}
// Into the half that isn't current.
void begin_item() {
    uint side = half_[item] ^ 1u;
    log_at = items[item].log_first + side * items[item].log_room;
    log_count_at = item * 2u + side;
    events_at = items[item].events_first + side * items[item].events_room;
    events_count_at = item * 2u + side;
    log_count[log_count_at] = 0u;
    event_count[events_count_at] = 0u;
    own_cubes = 0UL;
    reads_n = 0u;
    for (int i = 0; i < 64; i++) noted[i] = NONE;
}
void end_item() { read_count[item] = reads_n; }
