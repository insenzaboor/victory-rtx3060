//! kind: cs
//! groups: 2 1 1
//! waves: 64 32
//! variant: base -D THREADS=128
// Group shared memory exchanged inside one console wave without a group
// barrier (the console's wave runs in lockstep, so a lane reads what another
// lane of its wave wrote just before: what the translation's loose-LDS form
// is about), in straight code and in a per-lane branch. The PC reference
// puts barriers in, which give the console's values.
#include "../common.hlsli"

groupshared uint sh[THREADS];
groupshared uint sh2[THREADS];

#ifdef PC
#define WAVE_SYNC GroupMemoryBarrierWithGroupSync()
#else
#define WAVE_SYNC GroupMemoryBarrier()
#endif

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex, uint3 g : SV_GroupID) {
    uint n = g.x * THREADS + t;
    uint h = hashed(n * 13 + 5);
    uint base = t / WAVE * WAVE, lane = t % WAVE;
    sh[t] = h;
    WAVE_SYNC;
    // The neighbour lane, and the lane mirrored in the wave.
    uint a = sh[base + (lane ^ 1)];
    uint b = sh[base + (WAVE - 1 - lane)];
    WAVE_SYNC;
    // Scan by doubling within the wave.
    sh2[t] = small(n);
    WAVE_SYNC;
    for (uint s = 1; s < WAVE; s <<= 1) {
        uint v = lane >= s ? sh2[t - s] : 0;
        WAVE_SYNC;
        sh2[t] += v;
        WAVE_SYNC;
    }
    uint scan = sh2[t];
    uint o = 4 * n;
    outb.Store4(4 * o, uint4(a, b, scan, sh2[base + WAVE - 1]));
}
