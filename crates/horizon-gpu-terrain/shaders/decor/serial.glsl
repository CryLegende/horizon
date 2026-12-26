// The serial backend: one item after the other, each writing the atlas in place. For tests, and the
// measure the rounds backend is held against.

uint block(ivec3 p) {
    if (p.y < MIN_Y || p.y > MAX_Y) return level.void_air;
    int chunk = chunk_slot(p.x, p.z);
    if (chunk < 0) return level.void_air;
    uint cell = cell_of(chunk, p);
    // A section with nothing but air answers `air`, whatever air it holds.
    return counts[section_of(cell)] == 0u ? level.air : uint(atlas[cell]);
}
// The first free y. Every map is there: the atlas only takes chunks with all six primed.
int height(uint map, int x, int z) {
    int chunk = chunk_slot(x, z);
    return chunk < 0 ? MIN_Y : heights[column_of(uint(chunk), map, x, z)];
}
// `Heightmap.update`
void update_height(uint chunk, uint map, ivec3 p, uint state) {
    uint at = column_of(chunk, map, p.x, p.z);
    int first = heights[at];
    if (p.y <= first - 2) return;
    if (counts_for(state, map)) {
        if (p.y >= first) heights[at] = p.y + 1;
    } else if (p.y == first - 1) {
        int y = p.y - 1;
        while (y >= MIN_Y && !counts_for(uint(atlas[cell_of(int(chunk), ivec3(p.x, y, p.z))]), map)) y--;
        heights[at] = y + 1;
    }
}
// The change itself: the section and its count, and the heightmaps unless the write is to the section alone.
// Returns what was there.
uint put(uint cell, ivec3 p, uint state, bool raw) {
    uint old = uint(atlas[cell]);
    if (old != state) {
        atlas[cell] = uint16_t(state);
        counts[section_of(cell)] += uint(is_air(old)) - uint(is_air(state));
    }
    if (!raw) {
        uint chunk = cell / CHUNK_CELLS;
        update_height(chunk, WORLD_SURFACE, p, state);
        update_height(chunk, OCEAN_FLOOR, p, state);
        update_height(chunk, MOTION_BLOCKING, p, state);
        update_height(chunk, MOTION_BLOCKING_NO_LEAVES, p, state);
    }
    return old;
}
void begin_item() {
    log_at = items[item].log_first;
    log_count_at = item;
    events_at = items[item].events_first;
    events_count_at = item;
}
// `WorldGenRegion.setBlock`: false outside the 3x3 the item may write.
bool set_block(ivec3 p, uint state, uint flags) {
    if (!can_write(p.x, p.z)) return false;
    int chunk = chunk_slot(p.x, p.z);
    if (chunk < 0) return false;
    if ((full_chunks[chunk >> 5] >> (chunk & 31) & 1u) != 0u) return true;
    if (p.y >= MIN_Y && p.y <= MAX_Y) {
        uint cell = cell_of(chunk, p);
        // `ProtoChunk.setBlockState` leaves air written into an empty section alone.
        if (!(counts[section_of(cell)] == 0u && state == level.air) && put(cell, p, state, false) != state)
            log_write(cell, state);
    }
    mark_written(p, state, flags);
    return true;
}
// An item without a shader: its changes as they were recorded.
void replay() {
    uint end = items[item].log_first + log_count[item];
    for (uint i = items[item].log_first; i < end; i++) {
        uint cell = log_[i].x, inside = cell % CHUNK_CELLS;
        uint chunk = cell / CHUNK_CELLS;
        ivec2 corner = (level.area + ivec2(int(chunk) % level.width, int(chunk) / level.width)) << 4;
        ivec3 p = ivec3(corner.x + int(inside & 15u), MIN_Y + int(inside >> 8), corner.y + int(inside >> 4 & 15u));
        put(cell, p, log_[i].y & 0xffffu, log_[i].y >> 16 != 0u);
    }
}
