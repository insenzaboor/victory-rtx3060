//! kind: cs
//! groups: 2 1 1
//! waves: 64 32
//! variant: full -D THREADS=128
//! variant: odd -D THREADS=96
//! variant: short -D THREADS=32
// Whole-wave reductions with every lane on, over two or more console waves
// per group, a group of one and a half waves and a group of half a wave
// (the console's lanes past the group are off).
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex, uint3 g : SV_GroupID) {
    wt = t;
    uint n = g.x * THREADS + t;
    uint h = hashed(n * 3 + 1);
    uint s = small(n);
    float f = float(s) * 0.25 - 16;
    uint4 b = w_ballot(true, (h & 5) != 0);
    uint o = 16 * n;
    outb.Store4(4 * o, uint4(w_sum(true, s), w_prefix(true, s), w_bits(true, (h & 3) == 1), w_prefix_bits(true, h > 0x80000000)));
    outb.Store4(4 * (o + 4), b);
    outb.Store4(4 * (o + 8), uint4(w_min(true, h), w_max(true, h), asuint(w_mini(true, int(h))), asuint(w_maxi(true, int(h)))));
    outb.Store4(4 * (o + 12), uint4(w_and(true, h | 0x10101), w_or(true, h & 0x0F0F00FF), w_xor(true, h), asuint(w_sumf(true, f))));
    // (one more word set past the per-thread block: lane facts)
    outb.Store4(4 * (THREADS * 32 + 4 * n), uint4(w_lane(), w_count_lanes(), asuint(w_minf(true, f)), asuint(w_maxf(true, f))));
}
