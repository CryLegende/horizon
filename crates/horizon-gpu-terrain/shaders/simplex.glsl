// SimplexNoise.getValue(x, z) of a table whose offsets are skipped. Its permutation is `table`'s.
const ivec3 SIMPLEX[12] = ivec3[](ivec3(1, 1, 0), ivec3(-1, 1, 0), ivec3(1, -1, 0), ivec3(-1, -1, 0), ivec3(1, 0, 1), ivec3(-1, 0, 1),
    ivec3(1, 0, -1), ivec3(-1, 0, -1), ivec3(0, 1, 1), ivec3(0, -1, 1), ivec3(0, 1, -1), ivec3(0, -1, -1));
double simplex_corner(uint table, int i, int j, dvec2 at) {
    double left = 0.5lf - at.x * at.x - at.y * at.y;
    if (left < 0.0lf) return 0.0lf;
    uint inner = permutation[table * 256u + uint(j & 255)] & 255u;
    ivec3 g = SIMPLEX[(permutation[table * 256u + ((uint(i & 255) + inner) & 255u)] & 255u) % 12u];
    double squared = left * left;
    return squared * squared * (double(g.x) * at.x + double(g.y) * at.y);
}
float simplex(uint table, double x, double y) {
    double shift = (x + y) * SKEW;
    int i = floor_i32(x + shift), j = floor_i32(y + shift);
    shift = double(i + j) * UNSKEW;
    double dx = x - (double(i) - shift), dy = y - (double(j) - shift);
    int a = dx > dy ? 1 : 0, b = 1 - a;
    double first = simplex_corner(table, i, j, dvec2(dx, dy));
    double second = simplex_corner(table, i + a, j + b, dvec2(dx - double(a) + UNSKEW, dy - double(b) + UNSKEW));
    double third = simplex_corner(table, i + 1, j + 1, dvec2(dx - 1.0lf + 2.0lf * UNSKEW, dy - 1.0lf + 2.0lf * UNSKEW));
    return float(70.0lf * (first + second + third));
}
