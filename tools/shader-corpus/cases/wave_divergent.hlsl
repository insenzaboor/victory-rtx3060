//! kind: cs
//! groups: 2 1 1
//! waves: 64 32
//! variant: half -D THREADS=128 -D SEL=1
//! variant: sparse -D THREADS=128 -D SEL=2
//! variant: upper -D THREADS=128 -D SEL=3
// Wave operations in a branch: only some lanes on. `half`: one lane in two
// by data; `sparse`: about one lane in eight; `upper`: only lanes in the
// upper half of a console wave of 64 (none of the lower 32).
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex, uint3 g : SV_GroupID) {
    wt = t;
    uint n = g.x * THREADS + t;
    uint h = hashed(n * 5 + 2);
    uint s = small(n * 3);
    bool on = SEL == 1 ? (h & 1) != 0 : SEL == 2 ? (h & 7) == 3 : (t % 64) >= 32 && (h & 3) != 0;
    uint4 b = w_ballot(on, (s & 1) != 0);
    uint o = 16 * n;
    outb.Store4(4 * o, uint4(w_sum(on, s), w_prefix(on, s), w_bits(on, s > 100), w_prefix_bits(on, (h & 0x30) != 0)));
    outb.Store4(4 * (o + 4), b);
    outb.Store4(4 * (o + 8), uint4(w_min(on, h), w_max(on, s), w_and(on, h | 0x8001), w_or(on, h & 0xF00F)));
    outb.Store4(4 * (o + 12), uint4(w_first(on, h), w_is_first(on), w_any(on, s == 7), w_all(on, s < 250) + 2 * w_equal(on, s >> 7)));
}
