//! kind: cs
//! groups: 1 1 1
//! waves: 64 32
//! flags: -enable-16bit-types
//! variant: base -D THREADS=256
// 16-bit arithmetic: packed pairs (add, multiply, fused multiply-add,
// min/max, negation and absolute value of either half), conversions both
// ways (rounding, overflow to infinity, NaN, denormal halves), 16-bit
// compares and selects, 16-bit integers that wrap, and the byte and word
// pieces of dwords (what the console does with SDWA operand selects and
// sign extension).
#include "../common.hlsli"

half2 h2(uint u) { return half2(asfloat16(uint16_t(u & 0xFFFF)), asfloat16(uint16_t(u >> 16))); }
uint u2(half2 h) { return uint(asuint16(h.x)) | uint(asuint16(h.y)) << 16; }
half h1(uint u) { return asfloat16(uint16_t(u & 0xFFFF)); }
// x * y + z of halves: the console compiler fuses it (v_fmac_f16, one rounding);
// the reference rounds the exact f32 product-sum once, to nearest even.
#ifdef PC
half c_fma16(half x, half y, half z) { return h1(c_f32tof16(mad(float(x), float(y), float(z)))); }
#else
half c_fma16(half x, half y, half z) { return x * y + z; }
#endif

[RootSignature(CS_RS)] [numthreads(THREADS, 1, 1)]
void cs(uint t : SV_GroupIndex) {
    uint x = halves(t), y = halves(t * 7 + 3), z = halves(t * 13 + 1);
    half2 a = h2(x), b = h2(y), c = h2(z);
    half2 sum = a + b, prod = a * b, fma_ = mad(a, b, c);
    half2 mn = min(a, b), mx = max(a, c);
    half2 mods = -abs(a) * b.yx + half2(-c.x, abs(c.y));
    float fx = rf(t), fy = rf(t * 3 + 1);
    // f32 -> f16 (round to nearest even in the console's v_cvt_f16_f32) and back
    uint cvt = c_f32tof16(fx) | c_f32tof16(c_mul(fy, 65504.0)) << 16;
    float back = f16tof32(x) + f16tof32(y >> 16);
    half hs = c_fma16(h1(c_f32tof16(fx)), h1(c_f32tof16(k.x)), a.x);
    bool lt = a.x < b.x, eq = a.y == b.y, un = isnan(a.x);
    half sel = lt ? a.x : b.y;
    uint16_t i16 = uint16_t(x) * uint16_t(y) + uint16_t(z >> 16);
    int16_t s16 = int16_t(x >> 16) >> 3;
    // Bytes and words of a dword, sign-extended and not.
    uint w = hashed(t);
    int sb = int(w << 16) >> 24;      // byte 1, signed
    uint ub = (w >> 16) & 0xFF;       // byte 2
    int sw = int(w) >> 16;            // high word, signed
    uint lw = (w & 0xFFFF) * ((w >> 16) & 0xFFFF);
    uint o = 16 * t;
    outb.Store4(4 * o, uint4(u2(sum), u2(prod), u2(fma_), u2(mn)));
    outb.Store4(4 * (o + 4), uint4(u2(mx), u2(mods), cvt, asuint(back)));
    outb.Store4(4 * (o + 8), uint4(asuint16(hs) | uint(asuint16(sel)) << 16, lt | eq << 1 | un << 2, uint(i16) | uint(asuint16(s16)) << 16, asuint(sb)));
    outb.Store4(4 * (o + 12), uint4(ub, asuint(sw), lw, asuint(float(sb) * 0.5 + float(sw))));
}
