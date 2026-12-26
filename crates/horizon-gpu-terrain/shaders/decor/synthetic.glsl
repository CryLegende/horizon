// Not a feature of the game: an item that costs what a tree does (about 850 block reads, 250 writes and
// 2,100 draws), for measuring. What it writes depends on what it reads, so overlapping ones order each
// other. The rounds are checked against the serial backend.
void run_synthetic() {
    Random r = item_random();
    ivec2 corner = items[item].centre << 4;
    int x = corner.x + next_int(r, 16), z = corner.y + next_int(r, 16);
    int y = height(OCEAN_FLOOR, x, z);
    int written = 0, drawn = 2;
    for (int i = 0; i < 850; i++) {
        ivec3 p = ivec3(x + next_int(r, 9) - 4, y + next_int(r, 14), z + next_int(r, 9) - 4);
        drawn += 3;
        uint state = block(p);
        if (written < 250 && is_air(state) && set_block(p, level.leaves, 3u)) written++;
    }
    for (; drawn < 2100; drawn++) next_int(r, 100);
}
