// The noises placement and state providers sample, from `data` (`decor.rs` writes them).
#define PERMUTATION(i) data[i]
#include "../perlin.glsl"

double data_double(uint at) { return packDouble2x32(uvec2(data[at], data[at + 1u])); }
// `NoiseStack::get3`: a count, then ten words a layer: frequency, the table's three offsets, amplitude, its
// permutations.
float noise3(uint at, dvec3 p) {
    float value = 0.0;
    for (uint i = 0u; i < data[at]; i++) {
        uint layer = at + 1u + i * 10u;
        double frequency = data_double(layer);
        value += uintBitsToFloat(data[layer + 8u]) * perlin(data[layer + 9u],
            coordinate(p.x * frequency, data_double(layer + 2u), 0.0lf),
            coordinate(p.y * frequency, data_double(layer + 4u), 0.0lf),
            coordinate(p.z * frequency, data_double(layer + 6u), 0.0lf));
    }
    return value;
}
// `a / b`, rounded as the CPU does: a double division may be off by an ulp.
double divide_exact(double a, double b) {
    double q = a / b;
    return q + fma(-q, b, a) / b;
}
