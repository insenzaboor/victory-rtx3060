//! kind: cs
//! groups: 2 1 1
//! waves: 64 32
//! variant: base -D THREADS=128
// Lane reads at uniform lanes (in the lower half, across into the upper half
// of a wave of 64, the last lane), first-lane reads, and quad reads.
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex, uint3 g : SV_GroupID) {
    wt = t;
    uint n = g.x * THREADS + t;
    uint h = hashed(n * 7 + 3);
    // Uniform lanes from k: 5, 37 (31 on a wave of 32) and the last.
    uint l5 = uint(k.z * 2.5), l37 = (uint(k.z * 18.5)) % WAVE, last = WAVE - 1;
    uint o = 16 * n;
    outb.Store4(4 * o, uint4(w_read(true, h, l5), w_read(true, h, l37), w_read(true, n, last), w_first(true, h ^ n)));
    outb.Store4(4 * (o + 4), uint4(q_x(h), q_y(h), q_d(h), q_at(h, 2)));
    outb.Store4(4 * (o + 8), uint4(q_at(n * 3, 0), q_at(h + n, 3), q_x(q_y(n)), w_lane()));
    // A float through the lanes.
    float f = asfloat(special(n));
    outb.Store4(4 * (o + 12), uint4(w_read(true, asuint(f * 2), l37), q_x(asuint(f)), w_read(true, asuint(f), 0), w_count_lanes()));
}
