// `minecraft:spring_feature` (`worldgen/spring.rs`).
struct Spring {
    uint state, fluid_tick, requires_below;
    int rocks, holes;
    uint valid, air;  // sets
};
layout(scalar, binding = 18) readonly buffer Springs { Spring springs[]; };

void place_spring(inout Random r, uint config, ivec3 p) {
    Spring s = springs[config];
    if (!in_set(s.valid, block(p + ivec3(0, 1, 0)))) return;
    if (s.requires_below != 0u && !in_set(s.valid, block(p + ivec3(0, -1, 0)))) return;
    uint state = block(p);
    if (!in_set(s.air, state) && !in_set(s.valid, state)) return;
    const ivec3 NEIGHBOURS[5] = ivec3[](ivec3(-1, 0, 0), ivec3(1, 0, 0), ivec3(0, 0, -1), ivec3(0, 0, 1), ivec3(0, -1, 0));
    int rocks = 0, holes = 0;
    for (int i = 0; i < 5; i++) {
        uint near = block(p + NEIGHBOURS[i]);
        rocks += int(in_set(s.valid, near));
        holes += int(in_set(s.air, near));
    }
    if (rocks != s.rocks || holes != s.holes) return;
    set_block(p, s.state, 2u);
    event(EVENT_FLUID_TICK, p, s.fluid_tick);
}
void run_spring() {
    Random r = item_random();
    PLACE(place_spring);
}
