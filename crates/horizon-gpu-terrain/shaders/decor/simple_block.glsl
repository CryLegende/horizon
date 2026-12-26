// `minecraft:simple_block` (`worldgen/simple_block.rs`, `block_placement.rs`). A config: the provider, whether
// a tick follows, where each state's default is listed, and the set of water.
//
// What the tables know of a state the provider may give is at `data[state]`: its survival test, 1 for one block
// or 2 for a double plant (3 where its halves take the water), the states the cell above may hold, and the
// halves, lower dry, lower wet, upper dry, upper wet.
bool place_simple_block(inout Random r, uint config, ivec3 p) {
    uint state = provide(r, data[config], p);
    if (state == NO_STATE) return false;
    uint known = data[state];
    if (known == 0u) {
        atomicOr(failed, FAILED_UNSUPPORTED);
        return false;
    }
    if (!passes(data[known], p)) return false;
    uint shape = data[known + 1u];
    if (shape == 1u) {
        set_block(p, state, 2u);
    } else {
        if (!in_set(data[known + 2u], block(p + ivec3(0, 1, 0)))) return false;
        for (uint part = 0u; part < 2u; part++) {
            ivec3 at = p + ivec3(0, part, 0);
            uint wet = shape == 3u && in_set(data[config + 3u], block(at)) ? 1u : 0u;
            set_block(at, data[known + 3u + part * 2u + wet], 2u);
        }
    }
    if (data[config + 1u] != 0u) event(EVENT_BLOCK_TICK, p, data[data[config + 2u] + block(p)]);
    return true;
}
