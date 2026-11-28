//! kind: cs
//! groups: 2 2 1
//! waves: 64 32
//! compare: rel 1e-5
//! variant: base -D THREADS=64
// Texture reads in a compute program: point and linear samples at explicit
// levels (texel centres, edges, outside the texture with clamp and wrap),
// explicit gradients, constant and per-lane offsets, the four gathers, loads
// with offsets and out of range, and sizes. Compared to 1e-5 relative.
#include "../common.hlsli"

[RootSignature(CS_RS)] [numthreads(8, 8, 1)]
void cs(uint t : SV_GroupIndex, uint3 d : SV_DispatchThreadID) {
    uint n = d.y * 16 + d.x;
    float2 centre = (d.xy + 0.5) / 16.0;
    float2 edge = d.xy / 16.0;
    float2 outside = (float2(d.xy) - 4) / 8.0;
    float4 a = tex.SampleLevel(pt, centre, 0);
    float4 b = tex.SampleLevel(lin, edge + 0.25 / 16, 0);
    float4 c = tex.SampleLevel(pt, outside, 0) + tex.SampleLevel(lin, outside, 0) * 2;
    float4 e = tex.SampleGrad(lin, centre, float2(k.w, 0), float2(0, k.w));
    float4 f = tex.SampleLevel(pt, centre, 0, int2(-1, 2));
    int2 po = int2(int(d.x & 7) - 4, int(d.y % 5) - 2);
    float4 gr = tex.GatherRed(pt, centre, po);
    float4 gg = tex.GatherGreen(lin, edge);
    float4 gb = tex.GatherBlue(pt, outside);
    float4 ga = tex.GatherAlpha(pt, centre, int2(1, -1));
    float4 l = tex.Load(int3(d.xy, 0), int2(1, 0)) + tex.Load(int3(int2(d.xy) - 3, 0));
    uint w, h, lv;
    tex.GetDimensions(0, w, h, lv);
    uint o = 48 * n;
    outb.Store4(4 * o, asuint(a));
    outb.Store4(4 * (o + 4), asuint(b));
    outb.Store4(4 * (o + 8), asuint(c));
    outb.Store4(4 * (o + 12), asuint(e));
    outb.Store4(4 * (o + 16), asuint(f));
    outb.Store4(4 * (o + 20), asuint(gr));
    outb.Store4(4 * (o + 24), asuint(gg));
    outb.Store4(4 * (o + 28), asuint(gb));
    outb.Store4(4 * (o + 32), asuint(ga));
    outb.Store4(4 * (o + 36), asuint(l));
    outb.Store4(4 * (o + 40), uint4(w, h, lv, 0));
    // (sums of several reads)
    outb.Store4(4 * (o + 44), asuint(float4(a.x + b.y, c.z - e.w, f.x * gr.y, gg.z + ga.w)));
}
