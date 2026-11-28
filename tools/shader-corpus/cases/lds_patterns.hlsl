//! kind: cs
//! groups: 4 1 1
//! waves: 64 32
//! variant: base -D THREADS=256
// Group shared memory: a reduction tree with barriers, reads across console
// waves, a transposed 16x16 tile, LDS atomics (with returned values that do
// not depend on the threads' order), compare-exchange, and 16-bit and
// structure-typed arrays indexed per thread.
#include "../common.hlsli"

groupshared uint tree[THREADS];
groupshared float tile[16][17];
groupshared uint counters[8];
groupshared float2 pairs[THREADS / 2];
groupshared uint bytes_[THREADS / 4];

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex, uint3 g : SV_GroupID) {
    uint n = g.x * THREADS + t;
    uint h = hashed(n * 11 + g.x);
    if (t < 8) counters[t] = t == 2 ? 0xFFFFFFFF : 0;
    if (t < THREADS / 4) bytes_[t] = 0;
    tree[t] = small(n);
    tile[t & 15][t >> 4] = float(h & 0xFFFF) * 0.5;
    GroupMemoryBarrierWithGroupSync();
    // Across waves: the thread 64 and 100 places on.
    uint across = tree[(t + 64) % THREADS] ^ (tree[(t + 100) % THREADS] << 8);
    float tr = tile[t >> 4][t & 15];
    InterlockedAdd(counters[0], small(n));
    InterlockedMax(counters[1], h);
    InterlockedMin(counters[2], h);
    InterlockedOr(counters[3], 1u << (t & 31));
    InterlockedXor(counters[4], h);
    InterlockedAnd(counters[5], 0xFFFFFFFF);
    uint before;
    InterlockedAdd(counters[6], 1, before);
    // Each thread sets its byte (four threads to a dword).
    InterlockedOr(bytes_[t >> 2], (small(n) & 0xFF) << ((t & 3) * 8));
    if (t < THREADS / 2) pairs[t] = float2(h & 255, h >> 24);
    GroupMemoryBarrierWithGroupSync();
    // Tree reduction of tree[] (sum).
    for (uint s = THREADS / 2; s > 0; s >>= 1) {
        if (t < s) tree[t] += tree[t + s];
        GroupMemoryBarrierWithGroupSync();
    }
    // Compare-exchange: only the thread that sees 0 wins (which one depends on the
    // threads' order, so only that someone won is written).
    uint seen;
    InterlockedCompareExchange(counters[7], 0, 1000 + t, seen);
    GroupMemoryBarrierWithGroupSync();
    float2 p = pairs[(t * 7) % (THREADS / 2)];
    uint o = 8 * n;
    outb.Store4(4 * o, uint4(across, asuint(tr), tree[0], bytes_[(t * 3) % (THREADS / 4)]));
    outb.Store4(4 * (o + 4), uint4(counters[t % 7], before < THREADS, asuint(p.x + p.y * 3), counters[7] >= 1000));
}
