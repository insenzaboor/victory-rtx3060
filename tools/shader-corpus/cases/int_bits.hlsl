//! kind: cs
//! groups: 1 1 1
//! waves: 64
//! variant: base -D THREADS=256
// Integer and bit operations: counts, first bits from either end (of 0 and
// of negatives), reversal, shifts by amounts past 31 (HLSL takes the low
// five bits), rotates, field extracts and inserts of any width (0 and 32
// too), 32x32 high products, 64-bit products and shifts, division and
// remainder by zero and of the signed extremes, absolute values, mixed
// signed and unsigned compares.
#include "../common.hlsli"

// Division by zero as the console computes it: the compiler's reciprocal sequence
// (v_rcp_iflag_f32 of 0 is infinity, the estimate 0xFFFFFFFF, then two correction
// steps that both fire) gives x + 1 (2 for x = 0) and the remainder x; signed, the
// same of |x| with x's sign. D3D's 0xFFFFFFFF is not what the console gives.
#ifdef PC
uint c_udiv(uint x, uint d) { return d != 0 ? x / d : x == 0 ? 2 : x + 1; }
uint c_urem(uint x, uint d) { return d != 0 ? x % d : x; }
int c_sdiv(int x, int d) {
    if (d != 0) return x / d;
    uint neg = uint(x) >> 31, q = c_udiv(neg != 0 ? 0 - uint(x) : uint(x), 0);
    return asint(neg != 0 ? 0 - q : q);
}
int c_srem(int x, int d) { return d != 0 ? x % d : x; }
#else
uint c_udiv(uint x, uint d) { return x / d; }
uint c_urem(uint x, uint d) { return x % d; }
int c_sdiv(int x, int d) { return x / d; }
int c_srem(int x, int d) { return x % d; }
#endif

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex) {
    uint x = t < 16 ? (t < 8 ? 0 : 0xFFFFFFFF << t) : hashed(t), y = hashed(t * 5 + 1);
    int sx = asint(x);
    uint sh = small(t) & 63;
    uint w = small(t * 3) % 33, off = small(t * 5) & 31;
    uint mask = w == 32 ? 0xFFFFFFFF : (1u << w) - 1;
    uint bfe = (x >> off) & mask;
    int sbfe = w == 0 ? 0 : (sx << ((32 - w - off) & 31)) >> ((32 - w) & 31);
    uint bfi = (x & ~(mask << off)) | ((y & mask) << off);
    uint64_t p = uint64_t(x) * uint64_t(y);
    int64_t sp = int64_t(sx) * int64_t(asint(y));
    uint64_t wide = (uint64_t(y) << 32 | x) >> sh;
    uint ub = y >> (t & 31);
    int ib = int(ub) - 7;
    uint o = 32 * t;
    outb.Store4(4 * o, uint4(countbits(x), firstbithigh(x), firstbitlow(x), asuint(firstbithigh(sx))));
    outb.Store4(4 * (o + 4), uint4(reversebits(x), x << sh, x >> sh, asuint(sx >> sh)));
    outb.Store4(4 * (o + 8), uint4((x << (sh & 31)) | (x >> ((32 - sh) & 31)), bfe, asuint(sbfe), bfi));
    outb.Store4(4 * (o + 12), uint4(uint(p), uint(p >> 32), uint(uint64_t(sp) >> 32), uint(wide)));
    outb.Store4(4 * (o + 16), uint4(c_udiv(x, ub), c_urem(x, ub), asuint(c_sdiv(sx, ib)), asuint(c_srem(sx, ib))));
    outb.Store4(4 * (o + 20), uint4(asuint(abs(sx)), min(x, y), asuint(max(sx, asint(y))), (sx < 0) | (x < y) << 1 | (sx < asint(y)) << 2));
    outb.Store4(4 * (o + 24), uint4(x * y + sh, asuint(sx * ib), msad4(x, uint2(y, y >> 8), uint4(t, 2 * t, 3, 4)).x, uint(wide >> 32)));
    outb.Store4(4 * (o + 28), uint4(asuint(float(x)), asuint(float(sx)), asuint(float(uint64_t(p) >> 20)), (x ^ y) & ~(x | sh)));
}
