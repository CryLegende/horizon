// Block predicates and survival, as one kind of program: each node tests one thing and names the next node
// for either answer, so `all_of`, `any_of` and `not` need no stack. A node: what and where (op | x, y, z
// offsets + 128 in the upper bytes), an argument, the next if true, the next if false.
const uint PASSED = 0xffffffffu, REFUSED = 0xfffffffeu;
const uint TEST_SET = 0u, TEST_HEIGHT_RANGE = 1u, TEST_BELOW_HEIGHTMAP = 2u, TEST_INSIDE_WORLD = 3u;

bool passes(uint at, ivec3 position) {
    while (at < REFUSED) {
        uint head = data[at], arg = data[at + 1u];
        ivec3 p = position + ivec3(head >> 8 & 255u, head >> 16 & 255u, head >> 24) - 128;
        bool yes;
        switch (head & 255u) {
        case TEST_SET: yes = in_set(arg, block(p)); break;
        case TEST_HEIGHT_RANGE: yes = position.y >= int(data[arg]) && position.y <= int(data[arg + 1u]); break;
        case TEST_BELOW_HEIGHTMAP: yes = position.y < height(arg, position.x, position.z); break;
        case TEST_INSIDE_WORLD: yes = p.y >= MIN_Y && p.y <= MAX_Y; break;
        default: atomicOr(failed, FAILED_UNSUPPORTED); return false;
        }
        at = data[at + (yes ? 2u : 3u)];
    }
    return at == PASSED;
}
