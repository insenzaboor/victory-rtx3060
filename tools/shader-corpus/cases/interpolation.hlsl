//! kind: draw
//! waves: 64 32
//! compare: rel 2e-3
//! flags: -enable-16bit-types
//! variant: base
// Pixel shader inputs: interpolated floats, 16-bit halves interpolated as
// halves, flat integers, the position, the front face; derivatives
// (coarse and fine) and quad reads of pixels; a sample with implicit
// derivatives. One full-screen triangle into a 16x16 RGBA32F target.
// Compared to 2e-3 relative (halves interpolate to about that).
#include "../common.hlsli"

struct V {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    float4 col : COLOR0;
    half4 h : TEXCOORD1;
    nointerpolation uint id : TEXCOORD2;
    half2 hn : TEXCOORD3;
};

[RootSignature(GFX_RS)]
V vs(float4 p : POSITION, float2 uv : TEXCOORD0, uint vid : SV_VertexID) {
    V o;
    o.pos = p;
    o.uv = uv;
    o.col = float4(uv * k.xy, p.x * k.z, 1 - uv.y);
    o.h = half4(uv.yx * 3 - 1, k.w * 8, p.y * 100);
    o.id = vid * 7 + 3;
    o.hn = half2(uv.x * 1000, -uv.y);
    return o;
}

[RootSignature(GFX_RS)]
float4 ps(V i, bool front : SV_IsFrontFace) : SV_Target {
    uint2 px = uint2(i.pos.xy);
    uint sel = (px.x + px.y * 3) % 6;
    // (every pixel of a quad computes every value: derivatives and quad
    // reads in code the quad runs together)
    float4 r0 = i.col * 2 - float4(i.uv, 0, 0);
    float4 r1 = float4(i.h);
    float4 r2 = float4(i.id, i.pos.zw, front ? 1 : -1);
    float4 r3 = float4(ddx(i.uv.x) * 16, ddy_fine(i.col.y) * 16, ddx_coarse(float(i.h.x)), ddy(float(i.hn.y)));
    float4 r4 = float4(QuadReadAcrossX(i.uv.x), QuadReadAcrossY(i.col.z), QuadReadAcrossDiagonal(float(i.hn.x)), i.pos.x);
    float4 r5 = tex.Sample(lin, i.uv * 2) + tex.Sample(pt, i.uv);
    float4 r = sel == 0 ? r0 : sel == 1 ? r1 : sel == 2 ? r2 : sel == 3 ? r3 : sel == 4 ? r4 : r5;
    return r;
}
