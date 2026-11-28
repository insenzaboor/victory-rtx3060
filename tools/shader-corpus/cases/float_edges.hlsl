//! kind: cs
//! groups: 1 1 1
//! waves: 64
//! variant: base -D THREADS=256
// Float edge cases over pairs of special values: NaN, infinities, signed
// zeros, denormals (the console flushes 32-bit ones: its float mode is 192
// whatever -denorm says), the largest and smallest numbers.
// Each word is a bit pattern; compare: exact (any NaN equals any NaN). Where the
// console compiler's instruction means something else than PC DXIL, the reference
// computes the console instruction's result (`c_*` in common.hlsli). (The
// compiler reassociates `(a * k.x) * 4` into `(a * 4) * k.x`: the reference too.)
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex) {
    float a = rf(t), b = rf((t * 37 + 11) & 255), c = rf((t * 101 + 7) & 255);
    uint o = 32 * t;
    outb.Store4(4 * o, asuint(float4(a + b, a - b, c_mul(a, b), mad(a, b, c))));
    outb.Store4(4 * (o + 4), asuint(float4(min(a, b), max(a, b), saturate(a), c_clamp(a, -1, b))));
    outb.Store4(4 * (o + 8), asuint(float4(floor(a), ceil(a), round(a), trunc(a))));
    outb.Store4(4 * (o + 12), asuint(float4(c_frac(a), c_abs(a), c_neg(a), sign(a))));
    outb.Store4(4 * (o + 16), uint4(asuint(int(a)), uint(a), asuint(float(asint(b) >> 8)), asuint(float(asuint(b) >> 8))));
    outb.Store4(4 * (o + 20), uint4(isnan(a) | isinf(a) << 1 | isfinite(a) << 2, a < b | (a == b) << 1 | c_ne(a, b) << 2 | (a >= b) << 3, asuint(a * 1.0), asuint(a + 0.0)));
    outb.Store4(4 * (o + 24), asuint(float4(c_mul(a, 1e-30), c_mul(b, 1e30), c_mul(c_mul(a, 4), k.x), a * 0.5 * 2)));
    outb.Store4(4 * (o + 28), asuint(float4(a < b ? a : b, a > 0 ? a : c, step(a, b), lerp(a, b, k.x))));
}
