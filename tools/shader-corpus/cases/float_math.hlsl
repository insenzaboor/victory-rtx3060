//! kind: cs
//! groups: 1 1 1
//! waves: 64
//! compare: rel 1e-5
//! variant: base -D THREADS=256
// Division and the transcendental functions over the special values and
// ordinary ones: x / 0, 0 / 0, x / infinity, reciprocals and roots of
// negatives, zeros and denormals, exponentials past the range, logarithms
// of zero, sines and cosines (of angles below 100: past that both sides' angle
// rounding is more than the tolerance). Compared to 1e-5
// relative (or absolute), NaN to any NaN, +0 to -0, an infinity to itself.
// Division is the console's: a legacy product with the reciprocal (`c_div`).
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex) {
    float a = rf(t), b = rf((t * 37 + 11) & 255);
    uint o = 16 * t;
    outb.Store4(4 * o, asuint(float4(c_div(a, b), rcp(a), sqrt(a), rsqrt(a))));
    outb.Store4(4 * (o + 4), asuint(float4(exp2(a), log2(a), c_div(a, k.z), c_div(k.w, a))));
    outb.Store4(4 * (o + 8), asuint(float4(pow(abs(a), 0.5), c_div(a, c_mul(b, b)), 1.0 / sqrt(abs(b)), c_mul(a, b))));
    outb.Store4(4 * (o + 12), asuint(float4(sin(abs(a) < 100 ? a : 0.5), cos(abs(b) < 100 ? b : 2), exp(a * 0.5), log(abs(b)))));
}
