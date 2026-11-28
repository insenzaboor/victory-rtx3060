//! kind: cs
//! groups: 2 2 1
//! waves: 64 32
//! variant: g8x8 -D TX=8 -D TY=8 -D TZ=1
//! variant: g16x16 -D TX=16 -D TY=16 -D TZ=1
//! variant: g32x2 -D TX=32 -D TY=2 -D TZ=1
//! variant: g4x4x4 -D TX=4 -D TY=4 -D TZ=4
//! variant: g12x10 -D TX=12 -D TY=10 -D TZ=1
// Thread ids of two- and three-dimensional groups, and which console lane
// and wave each thread is: the lanes' prefix count says where in its wave a
// thread is, the lane read of lane 0 which thread starts its wave.
#define THREADS (TX * TY * TZ)
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(TX, TY, TZ)]
void cs(uint t : SV_GroupIndex, uint3 g : SV_GroupID, uint3 l : SV_GroupThreadID, uint3 d : SV_DispatchThreadID) {
    wt = t;
    uint group = g.y * 2 + g.x;
    uint n = group * THREADS + t;
    uint o = 8 * n;
    uint first = w_read(true, t, 0);
    uint pos = w_prefix_bits(true, true);
    uint tid = l.x | l.y << 8 | l.z << 16;
    outb.Store4(4 * o, uint4(tid, d.x | d.y << 16, t, w_lane()));
    outb.Store4(4 * (o + 4), uint4(first, pos, w_sum(true, t), w_bits(true, (l.x & 1) == 0)));
}
