// Shared bindings and helpers of the shader corpus (`gen-corpus.ps1`).
//
// Every case is compiled twice from this one source: by the console
// compiler (`CONSOLE` defined; its binary is what the translator takes) and
// by the PC compiler (`PC` defined; the reference). The harness
// (`crates/victory-shader/src/emit/corpus_tests.rs`) runs both on the host
// GPU with the same bindings and compares what they write.
//
// `WAVE` is the console wave the case is compiled for (64 or 32). The PC
// reference does not use the host's waves at all: its wave operations are
// computed through group shared memory over the threads that make up one
// console wave (flat thread index / WAVE), so the reference gives what the
// console's 64 (or 32) lanes compute whatever the host's wave is. Those
// helpers hold group barriers, so cases call them in code every thread of
// the group runs, and say which threads take part with `on` (a thread with
// `on` false is a lane the console would have switched off in a branch).

#ifndef WAVE
#define WAVE 64
#endif

// Compute: k (root constants), a texture and a raw buffer (SRV table),
// two samplers (table), one raw output buffer (UAV table).
#define CS_RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=2)), DescriptorTable(Sampler(s0, numDescriptors=2)), DescriptorTable(UAV(u0))"
// Draws: k, the texture, the two samplers.
#define GFX_RS "RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0)), DescriptorTable(Sampler(s0, numDescriptors=2))"

// k = (0.75, -1.5, 2.0, 0.125): known to the harness, unknown to the compilers.
cbuffer K : register(b0) { float4 k; };
// 16x16 RGBA32F: texel (x, y) = (x / 16, y / 16, (x ^ y) / 16, 1 - x * y / 256).
Texture2D<float4> tex : register(t0);
// 1024 dwords: [0, 256) special floats (NaN, infinities, zeros, denormals,
// extremes, ordinary values), [256, 512) hashed integers, [512, 768) pairs of
// halves (special ones included), [768, 1024) small integers 0..255.
ByteAddressBuffer raw : register(t1);
SamplerState pt : register(s0);   // point, clamp
SamplerState lin : register(s1);  // linear, wrap
// 16384 dwords, zeroed before the dispatch.
RWByteAddressBuffer outb : register(u0);

uint rd(uint i) { return raw.Load(4 * (i & 1023)); }
float rf(uint i) { return asfloat(rd(i)); }
uint special(uint i) { return rd(i & 255); }
uint hashed(uint i) { return rd(256 + (i & 255)); }
uint halves(uint i) { return rd(512 + (i & 255)); }
uint small(uint i) { return rd(768 + (i & 255)); }

// The console compiler's float choices, which differ from what PC DXIL means (its
// listings show them; the translation follows the console's instructions). Cases that
// test NaN, zero and denormal edges write these where it matters; the console
// compile is plain HLSL, the PC reference the console instruction's result.
// - `x * y`: v_mul_legacy_f32, a zero factor (denormals flushed first) gives +0
//   whatever the other one is (NaN and infinity too).
// - `x / y`: x times v_rcp_f32(y), the same legacy product.
// - `clamp(x, lo, hi)`: v_med3_f32, the median (lo > hi gives lo, not hi); with a
//   NaN input the smallest of the other two (min3 without IEEE mode).
// - `frac(x)`: v_fract_f32, never 1.0 (0x3F7FFFFF at most).
// - `abs(x)`, `-x`: v_and_b32 (bits, a denormal stays), v_sub_f32(0, x) (+0, not -0).
// - `x != y`: v_cmp_lg_f32, ordered (false with a NaN).
#ifdef PC
float c_mul(float x, float y) { return x == 0 || y == 0 ? 0 : x * y; }
float c_div(float x, float y) { return c_mul(x, rcp(y)); }
float c_min3(float a, float b, float c) { return min(min(a, b), c); }
float c_clamp(float x, float lo, float hi) {
    if (isnan(x) || isnan(lo) || isnan(hi)) return c_min3(x, lo, hi);
    return max(min(x, lo), min(max(x, lo), hi));
}
float c_frac(float x) { float f = frac(x); return f >= 1 ? asfloat(0x3F7FFFFFu) : f; }
float c_abs(float x) { return asfloat(asuint(x) & 0x7FFFFFFFu); }
float c_neg(float x) { return x == 0 ? 0 : -x; }
bool c_ne(float x, float y) { return x < y || x > y; }
#else
float c_mul(float x, float y) { return x * y; }
float c_div(float x, float y) { return x / y; }
float c_clamp(float x, float lo, float hi) { return clamp(x, lo, hi); }
float c_frac(float x) { return frac(x); }
float c_abs(float x) { return abs(x); }
float c_neg(float x) { return -x; }
bool c_ne(float x, float y) { return x != y; }
#endif

// - `f32tof16(x)`, `half(x)`: v_cvt_f16_f32 rounds to nearest even (the console's float
//   mode); NVIDIA's own conversion rounds toward zero (65504.5 stays 65504 there, is
//   infinity on the console), so the reference rounds itself. 32-bit denormal inputs
//   are flushed first; NaN is left to the host's conversion.
uint c_f32tof16(float f) {
#ifdef PC
    uint u = asuint(f);
    uint sign = (u >> 16) & 0x8000;
    uint e = (u >> 23) & 0xFF, m = u & 0x7FFFFF;
    if (e == 255 && m != 0) return f32tof16(f);
    if (e == 0) return sign;
    int ex = int(e) - 112;
    uint h, rest, mid;
    if (ex <= 0) {
        if (ex < -10) return sign;
        uint shift = uint(14 - ex);
        uint full = m | 0x800000;
        h = full >> shift;
        rest = full & ((1u << shift) - 1);
        mid = 1u << (shift - 1);
    } else {
        h = (min(uint(ex), 31u) << 10) | (m >> 13);
        rest = m & 0x1FFF;
        mid = 0x1000;
    }
    if (rest > mid || rest == mid && (h & 1) != 0) h++;
    return sign | min(h, 0x7C00u);
#else
    return f32tof16(f);
#endif
}

// The flat thread index in the group, for the wave helpers.
static uint wt;

#ifdef THREADS
#ifdef CONSOLE

uint w_lane() { return WaveGetLaneIndex(); }
uint w_count_lanes() { return WaveGetLaneCount(); }
uint w_sum(bool on, uint v) { uint r = 0; if (on) r = WaveActiveSum(v); return r; }
float w_sumf(bool on, float v) { float r = 0; if (on) r = WaveActiveSum(v); return r; }
uint w_prefix(bool on, uint v) { uint r = 0; if (on) r = WavePrefixSum(v); return r; }
uint w_bits(bool on, bool b) { uint r = 0; if (on) r = WaveActiveCountBits(b); return r; }
uint w_prefix_bits(bool on, bool b) { uint r = 0; if (on) r = WavePrefixCountBits(b); return r; }
uint4 w_ballot(bool on, bool b) { uint4 r = 0; if (on) r = WaveActiveBallot(b); return r; }
uint w_min(bool on, uint v) { uint r = 0; if (on) r = WaveActiveMin(v); return r; }
uint w_max(bool on, uint v) { uint r = 0; if (on) r = WaveActiveMax(v); return r; }
int w_mini(bool on, int v) { int r = 0; if (on) r = WaveActiveMin(v); return r; }
int w_maxi(bool on, int v) { int r = 0; if (on) r = WaveActiveMax(v); return r; }
float w_minf(bool on, float v) { float r = 0; if (on) r = WaveActiveMin(v); return r; }
float w_maxf(bool on, float v) { float r = 0; if (on) r = WaveActiveMax(v); return r; }
uint w_and(bool on, uint v) { uint r = 0; if (on) r = WaveActiveBitAnd(v); return r; }
uint w_or(bool on, uint v) { uint r = 0; if (on) r = WaveActiveBitOr(v); return r; }
uint w_xor(bool on, uint v) { uint r = 0; if (on) r = WaveActiveBitXor(v); return r; }
uint w_any(bool on, bool b) { uint r = 0; if (on) r = WaveActiveAnyTrue(b); return r; }
uint w_all(bool on, bool b) { uint r = 0; if (on) r = WaveActiveAllTrue(b); return r; }
uint w_equal(bool on, uint v) { uint r = 0; if (on) r = WaveActiveAllEqual(v); return r; }
uint w_first(bool on, uint v) { uint r = 0; if (on) r = WaveReadLaneFirst(v); return r; }
uint w_is_first(bool on) { uint r = 0; if (on) r = WaveIsFirstLane(); return r; }
// (lane: uniform, and a lane that is on)
uint w_read(bool on, uint v, uint lane) { uint r = 0; if (on) r = WaveReadLaneAt(v, lane); return r; }
// Quad reads: every lane of the quad on.
uint q_x(uint v) { return QuadReadAcrossX(v); }
uint q_y(uint v) { return QuadReadAcrossY(v); }
uint q_d(uint v) { return QuadReadAcrossDiagonal(v); }
uint q_at(uint v, uint i) { return QuadReadLaneAt(v, i); }

#else // PC: the console wave through group shared memory

groupshared uint w_v[THREADS];
groupshared uint w_on[THREADS];

uint w_base() { return wt / WAVE * WAVE; }
uint w_end() { return min(w_base() + WAVE, THREADS); }
void w_put(bool on, uint v) {
    GroupMemoryBarrierWithGroupSync();
    w_v[wt] = v;
    w_on[wt] = on ? 1 : 0;
    GroupMemoryBarrierWithGroupSync();
}
uint w_lane() { return wt % WAVE; }
uint w_count_lanes() { return WAVE; }
uint w_sum(bool on, uint v) {
    w_put(on, v);
    uint r = 0;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r += w_v[j];
    return on ? r : 0;
}
// (cases sum floats whose sums are exact in any order)
float w_sumf(bool on, float v) {
    w_put(on, asuint(v));
    float r = 0;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r += asfloat(w_v[j]);
    return on ? r : 0;
}
uint w_prefix(bool on, uint v) {
    w_put(on, v);
    uint r = 0;
    for (uint j = w_base(); j < wt; j++) if (w_on[j]) r += w_v[j];
    return on ? r : 0;
}
uint w_bits(bool on, bool b) { return w_sum(on, b ? 1 : 0); }
uint w_prefix_bits(bool on, bool b) { return w_prefix(on, b ? 1 : 0); }
uint4 w_ballot(bool on, bool b) {
    w_put(on, b ? 1 : 0);
    uint4 r = 0;
    for (uint j = w_base(); j < w_end(); j++) {
        uint l = j - w_base();
        if (w_on[j] && w_v[j]) r[l >> 5] |= 1u << (l & 31);
    }
    return on ? r : 0;
}
uint w_min(bool on, uint v) {
    w_put(on, v);
    uint r = 0xFFFFFFFF;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r = min(r, w_v[j]);
    return on ? r : 0;
}
uint w_max(bool on, uint v) {
    w_put(on, v);
    uint r = 0;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r = max(r, w_v[j]);
    return on ? r : 0;
}
int w_mini(bool on, int v) {
    w_put(on, asuint(v));
    int r = 0x7FFFFFFF;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r = min(r, asint(w_v[j]));
    return on ? r : 0;
}
int w_maxi(bool on, int v) {
    w_put(on, asuint(v));
    int r = int(0x80000000);
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r = max(r, asint(w_v[j]));
    return on ? r : 0;
}
float w_minf(bool on, float v) {
    w_put(on, asuint(v));
    float r = asfloat(0x7F800000);
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r = min(r, asfloat(w_v[j]));
    return on ? r : 0;
}
float w_maxf(bool on, float v) {
    w_put(on, asuint(v));
    float r = asfloat(0xFF800000);
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r = max(r, asfloat(w_v[j]));
    return on ? r : 0;
}
uint w_and(bool on, uint v) {
    w_put(on, v);
    uint r = 0xFFFFFFFF;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r &= w_v[j];
    return on ? r : 0;
}
uint w_or(bool on, uint v) {
    w_put(on, v);
    uint r = 0;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r |= w_v[j];
    return on ? r : 0;
}
uint w_xor(bool on, uint v) {
    w_put(on, v);
    uint r = 0;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) r ^= w_v[j];
    return on ? r : 0;
}
uint w_any(bool on, bool b) { return w_or(on, b ? 1 : 0); }
uint w_all(bool on, bool b) { return w_and(on, b ? 1 : 0); }
uint w_first_index() {
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j]) return j;
    return 0;
}
uint w_equal(bool on, uint v) {
    w_put(on, v);
    uint f = w_v[w_first_index()];
    uint r = 1;
    for (uint j = w_base(); j < w_end(); j++) if (w_on[j] && w_v[j] != f) r = 0;
    return on ? r : 0;
}
uint w_first(bool on, uint v) {
    w_put(on, v);
    return on ? w_v[w_first_index()] : 0;
}
uint w_is_first(bool on) {
    w_put(on, 0);
    return on && w_first_index() == wt ? 1 : 0;
}
uint w_read(bool on, uint v, uint lane) {
    w_put(on, v);
    return on ? w_v[w_base() + lane] : 0;
}
uint q_x(uint v) { w_put(true, v); return w_v[wt ^ 1]; }
uint q_y(uint v) { w_put(true, v); return w_v[wt ^ 2]; }
uint q_d(uint v) { w_put(true, v); return w_v[wt ^ 3]; }
uint q_at(uint v, uint i) { w_put(true, v); return w_v[(wt & ~3u) | (i & 3)]; }

#endif
#endif
